use crate::log;
#[cfg(test)]
use nullime_engine_host::Api;
use nullime_engine_host::{Host, Platform};
use std::ffi::{c_void, CStr, OsString};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use windows::core::{HSTRING, PCSTR};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
pub struct Windows;
pub type EngineHandle = nullime_engine_host::EngineHandle<Windows>;
static HOST: Host = Host::new();
const SOURCE_NAME: &str = "nullime_windows_engine.dll";
fn host_dir() -> Option<PathBuf> {
    let dll = PathBuf::from(OsString::from_wide(&crate::registration::dll_path().ok()?));
    Some(dll.parent()?.to_path_buf())
}

unsafe impl Platform for Windows {
    const AUTO_REFRESH: bool = false;
    fn host() -> &'static Host {
        &HOST
    }
    fn source() -> Result<PathBuf, String> {
        Ok(host_dir().ok_or("host DLL path unknown")?.join(SOURCE_NAME))
    }
    fn cache() -> Result<PathBuf, String> {
        Ok(
            PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA unset")?)
                .join("nullime")
                .join("engine"),
        )
    }
    fn log(message: &str) {
        log(message)
    }
    fn open(path: &Path) -> Result<usize, String> {
        unsafe { LoadLibraryW(&HSTRING::from(path.as_os_str())) }
            .map(|m| m.0 as usize)
            .map_err(|e| format!("LoadLibrary {}: {e}", path.display()))
    }
    unsafe fn symbol(module: usize, name: &CStr) -> Result<*mut c_void, String> {
        GetProcAddress(HMODULE(module as *mut c_void), PCSTR(name.as_ptr().cast()))
            .map(|p| p as *const () as *mut c_void)
            .ok_or_else(|| format!("missing {name:?}"))
    }
    unsafe fn close(module: usize) {
        let _ = FreeLibrary(HMODULE(module as *mut c_void));
    }
    #[cfg(test)]
    fn latest() -> Option<&'static Api> {
        static LINKED: Api = unsafe {
            Api::linked(
                nullime_windows_engine::nullime_engine_new,
                nullime_windows_engine::nullime_engine_free,
                nullime_windows_engine::nullime_engine_key,
                nullime_windows_engine::nullime_engine_reset,
                nullime_windows_engine::nullime_engine_set_context,
            )
        };
        Some(&LINKED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nullime_types::{Key, KeyEvent};

    fn built_engine() -> PathBuf {
        let out = std::process::Command::new(env!("CARGO"))
            .args([
                "build",
                "--release",
                "-p",
                "nullime-windows-engine",
                "--message-format=json",
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|m| {
                m["reason"] == "compiler-artifact" && m["target"]["name"] == "nullime_windows_engine"
            })
            .flat_map(|m| m["filenames"].as_array().cloned().unwrap_or_default())
            .filter_map(|f| f.as_str().map(PathBuf::from))
            .find(|f| f.extension().is_some_and(|e| e == "dll"))
            .expect("cargo reported the engine dll")
    }

    // Catches drift between the host and the real engine DLL that the linked
    // tests cannot see: a renamed export, a changed signature or Response
    // JSON. The test builds the cdylib itself and reads its path from cargo.
    #[test]
    fn loads_the_built_engine_dll_through_a_shadow_copy() {
        let source = built_engine();
        let local = std::env::temp_dir().join(format!("nullime-engine-test-{}", std::process::id()));
        let load = || nullime_engine_host::load_shadow_copy::<Windows>(&source, &local).unwrap();
        let api = load()
            .or_else(|| {
                std::thread::sleep(std::time::Duration::from_millis(1100)); // built just now
                load()
            })
            .expect("engine DLL loads");
        assert!(api.path().starts_with(&*local.to_string_lossy()));

        let mut e = EngineHandle::with_api(api);
        assert!(e.key(KeyEvent::new(Key::Char(b'd'))).preedit.is_some());
        e.key(KeyEvent::new(Key::Char(b'k')));
        assert_eq!(e.reset().commit, "아");
        let _ = std::fs::remove_dir_all(local);
    }
}
