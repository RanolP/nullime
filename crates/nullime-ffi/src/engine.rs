use std::ffi::c_void;
use std::ffi::{c_char, CStr, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

unsafe extern "C" {
    fn dlopen(path: *const c_char, mode: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    fn dlerror() -> *const c_char;
    fn dlclose(handle: *mut c_void) -> i32;
    fn syslog(priority: i32, format: *const c_char, ...);
}

/// An input method's stderr is /dev/null; syslog reaches the unified log
/// (`log show --predicate 'process == "NullIME"'`) with the text readable.
fn log(message: &str) {
    const LOG_NOTICE: i32 = 5;
    let text = format!("NullIME: {message}").replace('\0', " ");
    if let Ok(text) = CString::new(text) {
        unsafe { syslog(LOG_NOTICE, c"%s".as_ptr(), text.as_ptr()) };
    }
}

use nullime_engine_host::{Host, Platform};
pub struct Mac;
pub type EngineHandle = nullime_engine_host::EngineHandle<Mac>;
static HOST: Host = Host::new();
pub fn status() -> String {
    HOST.status()
}
const SOURCE_NAME: &str = "libnullime_windows_engine.dylib";
fn source() -> Result<PathBuf, String> {
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("HOME unset")?);
    let installed = home
        .join("Library/Application Support/NullIME")
        .join(SOURCE_NAME);
    if installed.exists() {
        return Ok(installed);
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    Ok(exe
        .parent()
        .and_then(Path::parent)
        .ok_or("bundle path unknown")?
        .join("Frameworks")
        .join(SOURCE_NAME))
}

unsafe impl Platform for Mac {
    fn host() -> &'static Host {
        &HOST
    }
    fn source() -> Result<PathBuf, String> {
        source()
    }
    fn cache() -> Result<PathBuf, String> {
        Ok(PathBuf::from(std::env::var_os("HOME").ok_or("HOME unset")?)
            .join("Library/Caches/NullIME/engine"))
    }
    fn log(message: &str) {
        log(message)
    }
    fn open(path: &Path) -> Result<usize, String> {
        let cpath = CString::new(path.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
        let module = unsafe { dlopen(cpath.as_ptr(), 2) };
        if module.is_null() {
            let error = unsafe { dlerror() };
            return Err(format!(
                "dlopen {}: {}",
                path.display(),
                if error.is_null() {
                    "unknown".into()
                } else {
                    unsafe { CStr::from_ptr(error) }.to_string_lossy()
                }
            ));
        }
        Ok(module as usize)
    }
    unsafe fn symbol(module: usize, name: &CStr) -> Result<*mut c_void, String> {
        let ptr = dlsym(module as *mut c_void, name.as_ptr());
        if ptr.is_null() {
            Err(format!("missing {name:?}"))
        } else {
            Ok(ptr)
        }
    }
    unsafe fn close(module: usize) {
        let _ = dlclose(module as *mut c_void);
    }
}
