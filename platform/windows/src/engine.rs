//! The engine lives in `nullime_windows_engine.dll` next to this DLL and is
//! hot-reloaded (docs/architecture.md "엔진 핫 리로드"). The host loads a
//! shadow copy from `%LOCALAPPDATA%\nullime\engine`, so the build output stays
//! writable, and swaps in a rebuilt engine the next time a service is idle.
//! Old copies stay loaded: an engine from them may still be alive in another
//! service, and unloading would race it.

use std::ffi::c_void;
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nullime_types::{Key, KeyEvent, Response};
use serde_json::{json, Value};
use windows::core::{s, HSTRING, PCSTR};
use windows::Win32::Foundation::FreeLibrary;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

use crate::log;

const ABI_VERSION: u32 = 1;
const SOURCE_NAME: &str = "nullime_windows_engine.dll";
const DICT_NAME: &str = "nullime-ja.dict";
/// How often an idle key may stat the source DLL.
#[cfg_attr(test, allow(dead_code))]
const CHECK_EVERY: Duration = Duration::from_millis(500);
/// A source this fresh may still be mid-write by the linker; wait it out.
const SETTLE: Duration = Duration::from_secs(1);
/// Enough text for the engine to judge the context language after a reload.
const TAIL_CHARS: usize = 64;

type Proc = unsafe extern "system" fn() -> isize;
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
}

/// Source DLL identity: modification time and length.
type Stamp = (u128, u64);

#[derive(Default)]
#[cfg_attr(test, allow(dead_code))]
struct Loader {
    current: Option<&'static Api>,
    stamp: Option<Stamp>,
    checked: Option<Instant>,
    /// Last problem logged, so a missing DLL is reported once, not per key.
    reported: Option<String>,
}

#[cfg_attr(test, allow(dead_code))]
static LOADER: Mutex<Loader> = Mutex::new(Loader { current: None, stamp: None, checked: None, reported: None });

fn host_dir() -> Option<PathBuf> {
    let dll = PathBuf::from(OsString::from_wide(&crate::registration::dll_path().ok()?));
    Some(dll.parent()?.to_path_buf())
}

fn stamp(path: &Path) -> std::io::Result<(Stamp, SystemTime)> {
    let meta = std::fs::metadata(path)?;
    let modified = meta.modified()?;
    let nanos = modified.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    Ok(((nanos, meta.len()), modified))
}

/// The newest engine DLL that loads, checking the source at most every
/// `CHECK_EVERY`. `None` until one has loaded.
#[cfg(not(test))]
fn latest() -> Option<&'static Api> {
    let mut l = LOADER.lock().unwrap_or_else(|e| e.into_inner());
    if l.checked.is_some_and(|t| t.elapsed() < CHECK_EVERY) {
        return l.current;
    }
    l.checked = Some(Instant::now());
    match check(&l) {
        Ok(Some((api, stamp))) => {
            log(&format!("engine: loaded {}", api.path));
            l.current = Some(api);
            l.stamp = Some(stamp);
            l.reported = None;
        }
        Ok(None) => {}
        Err(e) => {
            if l.reported.as_deref() != Some(&e) {
                log(&format!("engine: {e}"));
                l.reported = Some(e);
            }
        }
    }
    l.current
}

#[cfg(test)]
fn latest() -> Option<&'static Api> {
    static LINKED: Api = Api {
        new: nullime_windows_engine::nullime_engine_new,
        free: nullime_windows_engine::nullime_engine_free,
        key: nullime_windows_engine::nullime_engine_key,
        reset: nullime_windows_engine::nullime_engine_reset,
        set_context: nullime_windows_engine::nullime_engine_set_context,
        path: String::new(),
    };
    Some(&LINKED)
}

/// A newly loaded API when the source changed since the last load.
fn check(l: &Loader) -> Result<Option<(&'static Api, Stamp)>, String> {
    let dir = host_dir().ok_or("host DLL path unknown")?;
    let source = dir.join(SOURCE_NAME);
    let (stamp, modified) = stamp(&source).map_err(|e| format!("{}: {e}", source.display()))?;
    if l.stamp == Some(stamp) || modified.elapsed().is_ok_and(|age| age < SETTLE) {
        return Ok(None);
    }
    let shadow = shadow_copy(&source, stamp)?;
    let api = load(&shadow)?;
    Ok(Some((api, stamp)))
}

/// Copies `source` to `%LOCALAPPDATA%\nullime\engine\engine-<stamp>.dll`
/// unless another process already did, and deletes older copies no process
/// has loaded (a loaded image refuses deletion).
fn shadow_copy(source: &Path, (nanos, len): Stamp) -> Result<PathBuf, String> {
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA unset")?).join("nullime").join("engine");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let name = format!("engine-{nanos:x}-{len:x}.dll");
    let target = dir.join(&name);
    if !target.exists() {
        let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
        std::fs::copy(source, &tmp).map_err(|e| format!("copy {} -> {}: {e}", source.display(), tmp.display()))?;
        // Another process may have renamed its copy into place first.
        if let Err(e) = std::fs::rename(&tmp, &target) {
            let _ = std::fs::remove_file(&tmp);
            if !target.exists() {
                return Err(format!("rename {} -> {}: {e}", tmp.display(), target.display()));
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let file = entry.file_name().to_string_lossy().into_owned();
            if file.starts_with("engine-") && file.ends_with(".dll") && file != name {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    Ok(target)
}

fn load(path: &Path) -> Result<&'static Api, String> {
    let module = unsafe { LoadLibraryW(&HSTRING::from(path.as_os_str())) }.map_err(|e| format!("LoadLibrary {}: {e}", path.display()))?;
    let get = |name: PCSTR| unsafe { GetProcAddress(module, name) }.ok_or_else(|| format!("{}: missing {}", path.display(), unsafe { name.display() }));
    // SAFETY: each symbol is the engine crate's function of that signature
    // (platform/windows-engine/src/lib.rs), checked by ABI_VERSION first.
    let api = (|| unsafe {
        let found = std::mem::transmute::<Proc, AbiVersionFn>(get(s!("nullime_abi_version"))?)();
        if found != ABI_VERSION {
            return Err(format!("{}: ABI {found}, host wants {ABI_VERSION}; rebuild nullime-windows too", path.display()));
        }
        Ok(Api {
            new: std::mem::transmute::<Proc, NewFn>(get(s!("nullime_engine_new"))?),
            free: std::mem::transmute::<Proc, FreeFn>(get(s!("nullime_engine_free"))?),
            key: std::mem::transmute::<Proc, KeyFn>(get(s!("nullime_engine_key"))?),
            reset: std::mem::transmute::<Proc, ResetFn>(get(s!("nullime_engine_reset"))?),
            set_context: std::mem::transmute::<Proc, SetContextFn>(get(s!("nullime_engine_set_context"))?),
            path: path.display().to_string(),
        })
    })();
    match api {
        Ok(api) => Ok(Box::leak(Box::new(api))),
        Err(e) => {
            let _ = unsafe { FreeLibrary(module) };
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
pub struct EngineHandle {
    api: Option<&'static Api>,
    ptr: *mut c_void,
    /// What the engine was built from, for the trace's engine_new.
    describe: Value,
    /// The text before the cursor as far as the engine knows it (contexts set,
    /// its commits, keys it passed to the app), handed to a reloaded engine.
    tail: String,
}

impl EngineHandle {
    pub fn new() -> EngineHandle {
        let mut handle = EngineHandle { api: None, ptr: std::ptr::null_mut(), describe: json!({ "sample": true }), tail: String::new() };
        handle.attach(latest());
        handle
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
        let latest = latest();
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
        let dict: Vec<u16> = host_dir().map(|d| d.join(DICT_NAME).as_os_str().encode_wide().collect()).unwrap_or_default();
        let mut out = Vec::new();
        self.ptr = unsafe { (api.new)(dict.as_ptr(), dict.len(), collect, &mut out as *mut _ as *mut c_void) };
        if self.ptr.is_null() {
            log("engine: nullime_engine_new panicked; keys go to the app");
            return;
        }
        self.describe = serde_json::from_slice(&out).unwrap_or(json!({ "sample": true }));
        if let Some(e) = self.describe.get("error").and_then(Value::as_str) {
            log(&format!("dictionary: {e}; using the sample dictionary"));
        }
    }

    fn release(&mut self) {
        if let (Some(api), false) = (self.api, self.ptr.is_null()) {
            unsafe { (api.free)(self.ptr) };
        }
        self.ptr = std::ptr::null_mut();
    }

    /// Runs one call; a panic inside the engine drops it for a fresh one.
    fn call(&mut self, what: &str, f: impl FnOnce(&Api, *mut c_void, &mut Vec<u8>) -> bool) -> Option<Response> {
        let api = self.api.filter(|_| !self.ptr.is_null())?;
        let mut out = Vec::new();
        if !f(api, self.ptr, &mut out) {
            log(&format!("engine: {what} failed; starting a fresh engine"));
            self.attach(Some(api));
            return None;
        }
        match serde_json::from_slice(&out) {
            Ok(resp) => Some(resp),
            Err(e) => {
                log(&format!("engine: {what}: bad Response JSON: {e}"));
                None
            }
        }
    }

    pub fn key(&mut self, ev: KeyEvent) -> Response {
        let input = serde_json::to_vec(&ev).expect("KeyEvent serializes");
        let resp = self
            .call("key", |api, ptr, out| unsafe { (api.key)(ptr, input.as_ptr(), input.len(), collect, out as *mut _ as *mut c_void) })
            .unwrap_or_default();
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
        let resp = self.call("reset", |api, ptr, out| unsafe { (api.reset)(ptr, collect, out as *mut _ as *mut c_void) }).unwrap_or_default();
        self.push_tail(&resp.commit);
        resp
    }

    pub fn set_context(&mut self, text: &str) {
        self.tail.clear();
        self.push_tail(text);
        if let (Some(api), false) = (self.api, self.ptr.is_null()) {
            if !unsafe { (api.set_context)(self.ptr, text.as_ptr(), text.len()) } {
                log("engine: set_context failed; starting a fresh engine");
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

impl Drop for EngineHandle {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Catches the host losing the text before the cursor across a reload: a
    // reloaded engine starts from `tail`, so it must follow contexts and keys
    // passed to the app, and stay bounded.
    #[test]
    fn tail_follows_context_commits_and_passed_keys() {
        let mut e = EngineHandle::new();
        e.set_context("sudo");
        e.key(KeyEvent::new(Key::Space));
        assert_eq!(e.tail, "sudo ");
        e.push_tail(&"x".repeat(100));
        assert_eq!(e.tail.chars().count(), TAIL_CHARS);
    }

    // Catches drift between the host and the real engine DLL that the linked
    // tests cannot see: a renamed export, a changed signature or Response
    // JSON. `cargo test` builds the cdylib next to the test binary, which is
    // where `check` looks for it.
    #[test]
    fn loads_the_built_engine_dll_through_a_shadow_copy() {
        let local = std::env::temp_dir().join(format!("nullime-engine-test-{}", std::process::id()));
        unsafe { std::env::set_var("LOCALAPPDATA", &local) };
        let mut loaded = check(&Loader::default()).unwrap();
        if loaded.is_none() {
            std::thread::sleep(SETTLE); // built under a second ago
            loaded = check(&Loader::default()).unwrap();
        }
        let (api, _) = loaded.expect("engine DLL loads");
        assert!(api.path.starts_with(&*local.to_string_lossy()));

        let mut e = EngineHandle { api: None, ptr: std::ptr::null_mut(), describe: Value::Null, tail: String::new() };
        e.attach(Some(api));
        assert!(e.key(KeyEvent::new(Key::Char(b'd'))).preedit.is_some());
        e.key(KeyEvent::new(Key::Char(b'k')));
        assert_eq!(e.reset().commit, "아");
    }
}
