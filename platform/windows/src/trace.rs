//! Record-and-replay trace (docs/architecture.md "진단 로그").
//!
//! One JSON Lines file per process, written only when config.json has
//! {"trace":{"enabled":true}} at the first ActivateEx (see config.rs).
//! The file holds typed text in full, which is why it is off by default. Every line is flushed so a
//! crashing host app still leaves the trail.
//!
//! Line shape: {"seq":n,"t":unix_ms,"us":since_open_us,"tid":thread,"ev":kind,...fields}.
//! Engine events (engine_new / engine_key / engine_reset / engine_set_context)
//! carry the exact input and Response, so tools/nullime-replay can re-run them.

use std::ffi::c_void;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use nullime_types::{KeyEvent, Response};

use crate::engine::EngineHandle;
use serde_json::{json, Map, Value};
use windows::core::{w, PCWSTR};
use windows::core::HRESULT;
use windows::Win32::Foundation::{ERROR_SUCCESS, HMODULE};
use windows::Win32::System::Diagnostics::Debug::{OutputDebugStringW, RtlCaptureStackBackTrace};
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::{GetAwarenessFromDpiAwarenessContext, GetDpiForSystem, GetThreadDpiAwarenessContext};
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayout;

const MAX_FRAMES: usize = 48;

static ENABLED: AtomicBool = AtomicBool::new(false);
static OPEN_FAILED: AtomicBool = AtomicBool::new(false);
static SINK: Mutex<Option<Sink>> = Mutex::new(None);

struct Sink {
    file: File,
    seq: u64,
    start: Instant,
}

/// Straight to the debugger: trace.rs must not call crate::log, which emits a
/// trace event and would re-enter the sink lock.
fn debug_out(msg: &str) {
    unsafe { OutputDebugStringW(&windows::core::HSTRING::from(format!("[nullime] trace: {msg}\n"))) };
}

fn reg_value(root: HKEY, subkey: PCWSTR, name: PCWSTR) -> Option<u32> {
    let (mut data, mut size) = (0u32, 4u32);
    let r = unsafe { RegGetValueW(root, subkey, name, RRF_RT_REG_DWORD, None, Some(&mut data as *mut u32 as *mut c_void), Some(&mut size)) };
    (r == ERROR_SUCCESS).then_some(data)
}

fn reg_string(root: HKEY, subkey: PCWSTR, name: PCWSTR) -> Option<String> {
    let mut buf = [0u16; 128];
    let mut size = size_of_val(&buf) as u32;
    let r = unsafe { RegGetValueW(root, subkey, name, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut c_void), Some(&mut size)) };
    (r == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)]))
}

static CHECKED: AtomicBool = AtomicBool::new(false);

fn trace_dir() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("nullime").join("trace"))
}

/// Reads `trace.enabled` from config.json on the first call per process and
/// keeps the answer.
pub fn refresh() {
    if !CHECKED.swap(true, Ordering::Relaxed) {
        ENABLED.store(crate::config::get().trace.enabled, Ordering::Relaxed);
    }
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub fn hr(code: HRESULT) -> String {
    format!("0x{:08X}", code.0 as u32)
}

pub fn err(e: &windows::core::Error) -> Value {
    json!({ "hr": hr(e.code()), "msg": e.message() })
}

/// Appends one event; `fields` is only built when tracing is on.
pub fn emit(kind: &str, fields: impl FnOnce() -> Value) {
    if !enabled() {
        return;
    }
    let fields = fields();
    let mut guard = SINK.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        if OPEN_FAILED.load(Ordering::Relaxed) {
            return;
        }
        match open_default() {
            Ok(sink) => *guard = Some(sink),
            Err(e) => {
                OPEN_FAILED.store(true, Ordering::Relaxed);
                debug_out(&format!("cannot open trace file: {e}"));
                return;
            }
        }
        if let Some(sink) = guard.as_mut() {
            put(sink, "header", header());
        }
    }
    if let Some(sink) = guard.as_mut() {
        put(sink, kind, fields);
    }
}

/// Runs a TSF call's result through the trace: its HRESULT, `detail` (given
/// the Ok value) and, on failure, a call stack. Returns the result unchanged.
pub fn tsf<T>(call: &str, r: windows::core::Result<T>, detail: impl FnOnce(Option<&T>) -> Value) -> windows::core::Result<T> {
    emit("tsf", || {
        let mut m = Map::new();
        m.insert("call".into(), call.into());
        if let Value::Object(d) = detail(r.as_ref().ok()) {
            m.extend(d);
        }
        match &r {
            Ok(_) => m.insert("hr".into(), "S_OK".into()),
            Err(e) => {
                m.insert("hr".into(), hr(e.code()).into());
                m.insert("msg".into(), e.message().into());
                m.insert("stack".into(), stack().into())
            }
        };
        Value::Object(m)
    });
    r
}

fn put(sink: &mut Sink, kind: &str, fields: Value) {
    sink.seq += 1;
    let t = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let us = sink.start.elapsed().as_micros();
    let tid = unsafe { GetCurrentThreadId() };
    let mut line = format!(r#"{{"seq":{},"t":{t},"us":{us},"tid":{tid},"ev":{}"#, sink.seq, Value::from(kind));
    match serde_json::to_string(&fields) {
        Ok(s) if s.len() > 2 && s.starts_with('{') => {
            line.push(',');
            line.push_str(&s[1..]);
        }
        Ok(s) if s != "null" && s != "{}" => line.push_str(&format!(r#","data":{s}}}"#)),
        _ => line.push('}'),
    }
    line.push('\n');
    if let Err(e) = sink.file.write_all(line.as_bytes()).and_then(|_| sink.file.flush()) {
        debug_out(&format!("write failed: {e}"));
    }
}

fn exe_path() -> String {
    let mut buf = vec![0u16; 1024];
    let len = unsafe { GetModuleFileNameW(None, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..len.min(buf.len())])
}

fn open_default() -> std::io::Result<Sink> {
    let dir = trace_dir().ok_or_else(|| std::io::Error::other("LOCALAPPDATA unset"))?;
    std::fs::create_dir_all(&dir)?;
    let exe = exe_path();
    let stem = exe.rsplit('\\').next().unwrap_or("unknown");
    let stem = stem.strip_suffix(".exe").unwrap_or(stem);
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    open_at(&dir.join(format!("{stem}-{}-{ms}.jsonl", std::process::id())))
}

fn open_at(path: &std::path::Path) -> std::io::Result<Sink> {
    Ok(Sink { file: File::create(path)?, seq: 0, start: Instant::now() })
}

fn header() -> Value {
    let dll = crate::registration::dll_path().map(|p| String::from_utf16_lossy(&p)).unwrap_or_default();
    let built = std::fs::metadata(&dll).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64);
    let nt = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    let ubr = reg_value(HKEY_LOCAL_MACHINE, nt, w!("UBR"));
    let awareness = unsafe { GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext()) }.0;
    let hkl = unsafe { GetKeyboardLayout(0) }.0 as usize;
    json!({
        "exe": exe_path(),
        "pid": std::process::id(),
        "dll": dll,
        "dll_version": env!("CARGO_PKG_VERSION"),
        "dll_modified_unix_ms": built,
        "os_build": reg_string(HKEY_LOCAL_MACHINE, nt, w!("CurrentBuildNumber")),
        "os_ubr": ubr,
        "hkl": format!("{hkl:#010x}"),
        "dpi_awareness": awareness,
        "system_dpi": unsafe { GetDpiForSystem() },
        "format": 1,
    })
}

/// Module file name + offset for each frame, innermost first.
pub fn stack_frames() -> Vec<(String, usize)> {
    let mut frames = [std::ptr::null_mut::<c_void>(); MAX_FRAMES];
    let n = unsafe { RtlCaptureStackBackTrace(1, &mut frames, None) } as usize;
    frames[..n.min(MAX_FRAMES)].iter().map(|&addr| symbolize(addr as usize)).collect()
}

fn symbolize(addr: usize) -> (String, usize) {
    let mut module = HMODULE::default();
    let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    if unsafe { GetModuleHandleExW(flags, PCWSTR(addr as *const u16), &mut module) }.is_err() {
        return ("?".into(), addr);
    }
    let mut buf = vec![0u16; 520];
    let len = unsafe { GetModuleFileNameW(Some(module), &mut buf) } as usize;
    let path = String::from_utf16_lossy(&buf[..len.min(buf.len())]);
    (path.rsplit('\\').next().unwrap_or("?").to_string(), addr.wrapping_sub(module.0 as usize))
}

/// ["Qt6Gui.dll+0x1a2b3", ...]
pub fn stack() -> Vec<String> {
    stack_frames().into_iter().map(|(m, off)| format!("{m}+{off:#x}")).collect()
}

/// Module names only, consecutive repeats folded: no offsets, no user text, so
/// it is safe to send to OutputDebugString with tracing off.
pub fn stack_modules() -> String {
    let mut names: Vec<String> = Vec::new();
    for (m, _) in stack_frames() {
        if names.last() != Some(&m) {
            names.push(m);
        }
    }
    names.join(" < ")
}

pub fn engine_new(id: usize, dict: Value) {
    emit("engine_new", || json!({ "eng": id, "dict": dict }));
}

/// A rebuilt engine replaces this one: replay starts a fresh engine on the
/// same id and gives it the same context.
pub fn engine_refresh(id: usize, engine: &mut EngineHandle) {
    if let Some(text) = engine.refresh() {
        engine_new(id, engine.describe());
        emit("engine_set_context", || json!({ "eng": id, "text": text }));
    }
}

pub fn engine_key(id: usize, engine: &mut EngineHandle, ev: KeyEvent) -> Response {
    let resp = engine.key(ev);
    emit("engine_key", || json!({ "eng": id, "input": ev, "resp": resp }));
    resp
}

pub fn engine_reset(id: usize, engine: &mut EngineHandle, why: &str) -> Response {
    let resp = engine.reset();
    emit("engine_reset", || json!({ "eng": id, "why": why, "resp": resp }));
    resp
}

pub fn engine_set_context(id: usize, engine: &mut EngineHandle, text: &str) {
    engine.set_context(text);
    emit("engine_set_context", || json!({ "eng": id, "text": text }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use nullime_types::Key;

    // Catches serialization drift between the DLL's trace writer and the
    // replay tool's reader: a field renamed on one side makes the recorded
    // Response differ from the fresh engine's, and replay reports a divergence.
    #[test]
    fn recorded_engine_session_replays_without_divergence() {
        let path = std::env::temp_dir().join(format!("nullime-trace-test-{}.jsonl", std::process::id()));
        *SINK.lock().unwrap() = Some(open_at(&path).unwrap());
        ENABLED.store(true, Ordering::Relaxed);

        // Tests link the engine crate in place of the DLL (engine::latest).
        let mut engine = EngineHandle::new();
        let id = &engine as *const EngineHandle as usize;
        engine_new(id, engine.describe());
        engine_set_context(id, &mut engine, "");
        for b in "dkssudgktpdy".bytes() {
            engine_key(id, &mut engine, KeyEvent::new(Key::Char(b)));
        }
        engine_key(id, &mut engine, KeyEvent::new(Key::Space));
        engine_reset(id, &mut engine, "test");

        ENABLED.store(false, Ordering::Relaxed);
        *SINK.lock().unwrap() = None;
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(&path).unwrap();

        let report = nullime_replay::replay(&text, None).unwrap();
        assert_eq!(report.divergence, None);
        assert_eq!(report.inputs, 15);
    }
}
