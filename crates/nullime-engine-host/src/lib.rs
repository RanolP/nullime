extern crate self as nullime_engine_host;
use nullime_types::{Key, KeyEvent, Response};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::ffi::{c_void, CStr};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Platform library operations. Successful images remain loaded for process lifetime.
///
/// # Safety
/// `open` and `symbol` must return valid native handles and C ABI symbols.
pub unsafe trait Platform: Sized + 'static {
    const AUTO_REFRESH: bool = true;
    fn host() -> &'static Host;
    fn source() -> Result<PathBuf, String>;
    fn cache() -> Result<PathBuf, String>;
    fn log(message: &str);
    fn open(path: &Path) -> Result<usize, String>;
    unsafe fn symbol(module: usize, name: &CStr) -> Result<*mut c_void, String>;
    unsafe fn close(module: usize);
    fn latest() -> Option<&'static Api> {
        Self::host().latest::<Self>()
    }
}

pub struct Host {
    state: Mutex<Loader>,
}
impl Host {
    pub const fn new() -> Self {
        Self {
            state: Mutex::new(Loader {
                current: None,
                stamp: None,
                checked: None,
                reported: None,
            }),
        }
    }
    pub fn status(&self) -> String {
        let l = self.state.lock().unwrap_or_else(|e| e.into_inner());
        l.reported.clone().unwrap_or_else(|| {
            l.current.map_or("engine not loaded".into(), |a| {
                format!("engine: {}", a.path)
            })
        })
    }
    fn latest<P: Platform>(&self) -> Option<&'static Api> {
        let mut l = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if l.checked.is_some_and(|t| t.elapsed() < CHECK_EVERY) {
            return l.current;
        }
        l.checked = Some(Instant::now());
        match (|| check_source::<P>(&l, &P::source()?, &P::cache()?))() {
            Ok(Some((api, stamp))) => {
                P::log(&format!("engine: loaded {}", api.path));
                l.current = Some(api);
                l.stamp = Some(stamp);
                l.reported = None;
            }
            Ok(None) => {}
            Err(e) => {
                if l.reported.as_deref() != Some(&e) {
                    P::log(&format!("engine: {e}"));
                    l.reported = Some(e);
                }
            }
        }
        l.current
    }
}
const ABI_VERSION: u32 = 1;

/// How often an idle key may stat the source DLL.
const CHECK_EVERY: Duration = Duration::from_millis(500);
/// A source this fresh may still be mid-write by the linker; wait it out.
const SETTLE: Duration = Duration::from_secs(1);
/// Enough text for the engine to judge the context language after a reload.
const TAIL_CHARS: usize = 64;

type Sink = extern "C" fn(ctx: *mut c_void, ptr: *const u8, len: usize);
type AbiVersionFn = extern "C" fn() -> u32;
type NewFn = unsafe extern "C" fn(*const u16, usize, Sink, *mut c_void) -> *mut c_void;
type FreeFn = unsafe extern "C" fn(*mut c_void);
type KeyFn = unsafe extern "C" fn(*mut c_void, *const u8, usize, Sink, *mut c_void) -> bool;
type ResetFn = unsafe extern "C" fn(*mut c_void, Sink, *mut c_void) -> bool;
type SetContextFn = unsafe extern "C" fn(*mut c_void, *const u8, usize) -> bool;

/// One loaded engine DLL; leaked, so `&'static`.
pub struct Api {
    new: NewFn,
    free: FreeFn,
    key: KeyFn,
    reset: ResetFn,
    set_context: SetContextFn,
    /// The shadow copy, recorded in the trace as the engine build.
    path: String,
    #[allow(dead_code)]
    module: usize,
}

impl Api {
    /// Build an API from the linked engine used by host tests.
    ///
    /// # Safety
    /// All functions must implement engine ABI version 1.
    pub const unsafe fn linked(
        new: NewFn,
        free: FreeFn,
        key: KeyFn,
        reset: ResetFn,
        set_context: SetContextFn,
    ) -> Self {
        Self {
            new,
            free,
            key,
            reset,
            set_context,
            path: String::new(),
            module: 0,
        }
    }
}

impl Api {
    /// The shadow copy this engine was loaded from; empty for a linked engine.
    pub fn path(&self) -> &str {
        &self.path
    }
}

/// Shadow-copies `source` into `dir` and loads it, for host tests that must
/// exercise the real DLL. `None` when the file is younger than `SETTLE`.
#[doc(hidden)]
pub fn load_shadow_copy<P: Platform>(
    source: &Path,
    dir: &Path,
) -> Result<Option<&'static Api>, String> {
    Ok(check_source::<P>(&Loader::default(), source, dir)?.map(|(api, _)| api))
}

/// Source DLL identity: modification time and length.
type Stamp = (u128, u64);

#[derive(Default)]
struct Loader {
    current: Option<&'static Api>,
    stamp: Option<Stamp>,
    checked: Option<Instant>,
    /// Last problem logged, so a missing DLL is reported once, not per key.
    reported: Option<String>,
}

fn stamp(path: &Path) -> std::io::Result<(Stamp, SystemTime)> {
    let meta = std::fs::metadata(path)?;
    let modified = meta.modified()?;
    let nanos = modified
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    Ok(((nanos, meta.len()), modified))
}

fn check_source<P: Platform>(
    l: &Loader,
    source: &Path,
    dir: &Path,
) -> Result<Option<(&'static Api, Stamp)>, String> {
    let (stamp, modified) = stamp(&source).map_err(|e| format!("{}: {e}", source.display()))?;
    if l.stamp == Some(stamp) || modified.elapsed().is_ok_and(|age| age < SETTLE) {
        return Ok(None);
    }
    let shadow = shadow_copy(source, stamp, dir)?;
    let api = load::<P>(&shadow)?;
    Ok(Some((api, stamp)))
}

/// Loaded images stay on disk for this process; remove only unused old copies.
fn shadow_copy(source: &Path, (nanos, len): Stamp, dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let extension = source.extension().and_then(|s| s.to_str()).unwrap_or("dll");
    let name = format!("engine-{nanos:x}-{len:x}.{extension}");
    let target = dir.join(&name);
    if !target.exists() {
        let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
        std::fs::copy(source, &tmp)
            .map_err(|e| format!("copy {} -> {}: {e}", source.display(), tmp.display()))?;
        // Another process may have renamed its copy into place first.
        if let Err(e) = std::fs::rename(&tmp, &target) {
            let _ = std::fs::remove_file(&tmp);
            if !target.exists() {
                return Err(format!(
                    "rename {} -> {}: {e}",
                    tmp.display(),
                    target.display()
                ));
            }
        }
    }
    static LOADED: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);
    let mut loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    let loaded = loaded.get_or_insert_with(HashSet::new);
    loaded.insert(target.clone());
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let file = entry.file_name().to_string_lossy().into_owned();
            if file.starts_with("engine-")
                && entry.path().extension() == source.extension()
                && file != name
                && !loaded.contains(&entry.path())
            {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    Ok(target)
}

fn load<P: Platform>(path: &Path) -> Result<&'static Api, String> {
    let module = P::open(path)?;
    let get = |name: &CStr| unsafe { P::symbol(module, name) };
    // SAFETY: each symbol is the engine crate's function of that signature
    // (platform/windows-engine/src/lib.rs), checked by ABI_VERSION first.
    let api = (|| unsafe {
        let found =
            std::mem::transmute::<*mut c_void, AbiVersionFn>(get(c"nullime_abi_version")?)();
        if found != ABI_VERSION {
            return Err(format!(
                "{}: ABI {found}, host wants {ABI_VERSION}; rebuild the host too",
                path.display()
            ));
        }
        Ok(Api {
            new: std::mem::transmute::<*mut c_void, NewFn>(get(c"nullime_engine_new")?),
            free: std::mem::transmute::<*mut c_void, FreeFn>(get(c"nullime_engine_free")?),
            key: std::mem::transmute::<*mut c_void, KeyFn>(get(c"nullime_engine_key")?),
            reset: std::mem::transmute::<*mut c_void, ResetFn>(get(c"nullime_engine_reset")?),
            set_context: std::mem::transmute::<*mut c_void, SetContextFn>(get(
                c"nullime_engine_set_context",
            )?),
            path: path.display().to_string(),
            module: module as usize,
        })
    })();
    match api {
        Ok(api) => Ok(Box::leak(Box::new(api))),
        Err(e) => {
            let _ = unsafe { P::close(module) };
            Err(e)
        }
    }
}

extern "C" fn collect(ctx: *mut c_void, ptr: *const u8, len: usize) {
    let out = unsafe { &mut *(ctx as *mut Vec<u8>) };
    out.extend_from_slice(unsafe { std::slice::from_raw_parts(ptr, len) });
}

/// One text service's engine. Without a loadable engine DLL it hands every
/// key to the app.
pub struct EngineHandle<P: Platform> {
    platform: PhantomData<P>,
    describe: Value,
    api: Option<&'static Api>,
    ptr: *mut c_void,
    /// The text before the cursor as far as the engine knows it (contexts set,
    /// its commits, keys it passed to the app), handed to a reloaded engine.
    tail: String,
    composing: bool,
}

impl<P: Platform> EngineHandle<P> {
    pub fn new() -> Self {
        let mut handle = EngineHandle {
            platform: PhantomData,
            describe: json!({ "sample": true }),
            api: None,
            ptr: std::ptr::null_mut(),
            tail: String::new(),
            composing: false,
        };
        handle.attach(P::latest());
        handle
    }

    /// A handle bound to `api`, for host tests.
    #[doc(hidden)]
    pub fn with_api(api: &'static Api) -> Self {
        let mut handle = Self::new_detached();
        handle.attach(Some(api));
        handle
    }

    fn new_detached() -> Self {
        EngineHandle {
            platform: PhantomData,
            describe: json!({ "sample": true }),
            api: None,
            ptr: std::ptr::null_mut(),
            tail: String::new(),
            composing: false,
        }
    }

    /// For the trace's engine_new: the dictionary (replay reads `path`) and the engine build.
    pub fn describe(&self) -> Value {
        let mut d = self.describe.clone();
        if let (Value::Object(map), Some(api)) = (&mut d, self.api) {
            map.insert("engine".into(), json!(api.path));
        }
        d
    }

    /// Call only while idle (nothing composing). Swaps in a rebuilt engine and
    /// returns the context it was given; `None` when nothing changed.
    pub fn refresh(&mut self) -> Option<String> {
        if self.composing {
            return None;
        }
        let latest = P::latest();
        if latest.map(|a| a as *const Api) == self.api.map(|a| a as *const Api) {
            return None;
        }
        self.attach(latest);
        let tail = self.tail.clone();
        self.set_context(&tail);
        Some(tail)
    }

    fn attach(&mut self, api: Option<&'static Api>) {
        self.release();
        self.api = api;
        let Some(api) = api else { return };
        let mut out = Vec::new();
        self.ptr = unsafe {
            (api.new)(
                std::ptr::null(),
                0,
                collect,
                &mut out as *mut _ as *mut c_void,
            )
        };
        if self.ptr.is_null() {
            P::log("engine: nullime_engine_new panicked; keys go to the app");
            return;
        }
        self.describe = serde_json::from_slice(&out).unwrap_or(json!({ "sample": true }));
        if let Some(e) = self.describe.get("error").and_then(Value::as_str) {
            P::log(&format!("dictionary: {e}; using the sample dictionary"));
        }
    }

    fn release(&mut self) {
        if let (Some(api), false) = (self.api, self.ptr.is_null()) {
            unsafe { (api.free)(self.ptr) };
        }
        self.ptr = std::ptr::null_mut();
    }

    /// Runs one call; a panic inside the engine drops it for a fresh one.
    fn call(
        &mut self,
        what: &str,
        f: impl FnOnce(&Api, *mut c_void, &mut Vec<u8>) -> bool,
    ) -> Option<Response> {
        let api = self.api.filter(|_| !self.ptr.is_null())?;
        let mut out = Vec::new();
        if !f(api, self.ptr, &mut out) {
            P::log(&format!("engine: {what} failed; starting a fresh engine"));
            self.attach(Some(api));
            return None;
        }
        match serde_json::from_slice(&out) {
            Ok(resp) => Some(resp),
            Err(e) => {
                P::log(&format!("engine: {what}: bad Response JSON: {e}"));
                None
            }
        }
    }

    pub fn key(&mut self, ev: KeyEvent) -> Response {
        if P::AUTO_REFRESH && !self.composing {
            self.refresh();
        }
        let input = serde_json::to_vec(&ev).expect("KeyEvent serializes");
        let resp = self
            .call("key", |api, ptr, out| unsafe {
                (api.key)(
                    ptr,
                    input.as_ptr(),
                    input.len(),
                    collect,
                    out as *mut _ as *mut c_void,
                )
            })
            .unwrap_or_default();
        self.composing = resp.preedit.is_some();
        self.push_tail(&resp.commit);
        if !resp.handled && resp.preedit.is_none() && !ev.modifier {
            let passed = match ev.key {
                Key::Char(c) if ev.shift => Some((c as char).to_ascii_uppercase()),
                Key::Char(c) => Some(c as char),
                Key::Space => Some(' '),
                Key::Enter => Some('\n'),
                _ => None,
            };
            if let Some(c) = passed {
                self.push_tail(&c.to_string());
            }
        }
        resp
    }

    pub fn reset(&mut self) -> Response {
        let resp = self
            .call("reset", |api, ptr, out| unsafe {
                (api.reset)(ptr, collect, out as *mut _ as *mut c_void)
            })
            .unwrap_or_default();
        self.composing = resp.preedit.is_some();
        self.push_tail(&resp.commit);
        resp
    }

    pub fn set_context(&mut self, text: &str) {
        self.tail.clear();
        self.push_tail(text);
        if let (Some(api), false) = (self.api, self.ptr.is_null()) {
            if !unsafe { (api.set_context)(self.ptr, text.as_ptr(), text.len()) } {
                P::log("engine: set_context failed; starting a fresh engine");
                self.attach(Some(api));
            }
        }
    }

    fn push_tail(&mut self, text: &str) {
        self.tail.push_str(text);
        let extra = self.tail.chars().count().saturating_sub(TAIL_CHARS);
        if extra > 0 {
            let cut = self.tail.char_indices().nth(extra).map_or(0, |(i, _)| i);
            self.tail.drain(..cut);
        }
    }
}

// The engine is accessed exclusively through NullEngine's mutex.
unsafe impl<P: Platform> Send for EngineHandle<P> {}

impl<P: Platform> Drop for EngineHandle<P> {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests;
