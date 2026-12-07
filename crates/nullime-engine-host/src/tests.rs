use super::*;
use std::ffi::{c_char, CString};
use std::os::unix::ffi::OsStrExt;

unsafe extern "C" {
    fn dlopen(path: *const c_char, mode: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> i32;
}

const SOURCE_NAME: &str = "libnullime_windows_engine.dylib";

fn test_dir() -> PathBuf {
    std::env::temp_dir().join(format!("nullime-host-test-{}", std::process::id()))
}

/// Test-only platform: real dlopen, but every path stays under a per-process
/// temp dir. `$source` false makes `source()` fail, so auto-refresh can never
/// load anything from a real user path.
macro_rules! test_platform {
    ($name:ident, $host:ident, $source:expr) => {
        struct $name;
        static $host: Host = Host::new();
        unsafe impl Platform for $name {
            fn host() -> &'static Host {
                &$host
            }
            fn source() -> Result<PathBuf, String> {
                if $source {
                    Ok(test_dir().join(SOURCE_NAME))
                } else {
                    Err("no source in tests".into())
                }
            }
            fn cache() -> Result<PathBuf, String> {
                Ok(test_dir().join("cache"))
            }
            fn log(message: &str) {
                eprintln!("NullIME test: {message}");
            }
            fn open(path: &Path) -> Result<usize, String> {
                let cpath = CString::new(path.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
                let module = unsafe { dlopen(cpath.as_ptr(), 2) };
                if module.is_null() {
                    Err(format!("dlopen {}", path.display()))
                } else {
                    Ok(module as usize)
                }
            }
            unsafe fn symbol(module: usize, name: &CStr) -> Result<*mut c_void, String> {
                let ptr = unsafe { dlsym(module as *mut c_void, name.as_ptr()) };
                if ptr.is_null() {
                    Err(format!("missing {name:?}"))
                } else {
                    Ok(ptr)
                }
            }
            unsafe fn close(module: usize) {
                let _ = unsafe { dlclose(module as *mut c_void) };
            }
        }
    };
}
test_platform!(Offline, OFFLINE_HOST, false);
test_platform!(Shadow, SHADOW_HOST, true);

static TEST_LOCK: Mutex<()> = Mutex::new(());

// Catches the host losing the text before the cursor across a reload: a
// reloaded engine starts from `tail`, so it must follow contexts and keys
// passed to the app, and stay bounded.
#[test]
fn tail_follows_context_commits_and_passed_keys() {
    let _guard = TEST_LOCK.lock().unwrap();
    let mut e = EngineHandle::<Offline> {
        platform: PhantomData,
        describe: Value::Null,
        api: None,
        ptr: std::ptr::null_mut(),
        tail: String::new(),
        composing: false,
    };
    e.set_context("sudo");
    e.key(KeyEvent::new(Key::Space));
    assert_eq!(e.tail, "sudo ");
    e.push_tail(&"x".repeat(100));
    assert_eq!(e.tail.chars().count(), TAIL_CHARS);
}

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
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|m| m["reason"] == "compiler-artifact" && m["target"]["name"] == "nullime_windows_engine")
        .flat_map(|m| m["filenames"].as_array().cloned().unwrap_or_default())
        .filter_map(|f| f.as_str().map(PathBuf::from))
        .find(|f| f.extension().is_some_and(|e| e == "dylib"))
        .expect("cargo reported the engine dylib")
}

// Proves distinct dyld images and context replay after an idle reload.
#[test]
fn loads_and_reloads_built_engine_through_shadow_copies() {
    let _guard = TEST_LOCK.lock().unwrap();
    let root = built_engine();
    let dir = test_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join(SOURCE_NAME);
    std::fs::copy(root, &source).unwrap();
    let old = SystemTime::now() - Duration::from_secs(5);
    std::fs::File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_modified(old)
        .unwrap();
    let (a, stamp) = check_source::<Shadow>(&Loader::default(), &source, &dir.join("cache"))
        .unwrap()
        .unwrap();
    let mut e = EngineHandle::<Shadow> {
        platform: PhantomData,
        describe: Value::Null,
        api: None,
        ptr: std::ptr::null_mut(),
        tail: String::new(),
        composing: false,
    };
    {
        let mut l = Shadow::host().state.lock().unwrap();
        l.current = Some(a);
        l.checked = Some(Instant::now());
    }
    e.attach(Some(a));
    e.set_context("sudo ");
    assert!(e.key(KeyEvent::new(Key::Char(b'd'))).preedit.is_some());
    e.reset();
    e.set_context(":");
    std::fs::File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_modified(old - Duration::from_secs(2))
        .unwrap();
    let (b, _) = check_source::<Shadow>(
        &Loader {
            stamp: Some(stamp),
            ..Loader::default()
        },
        &source,
        &dir.join("cache"),
    )
    .unwrap()
    .unwrap();
    assert_ne!(
        a.module, b.module,
        "dyld must load distinct images with the same install name"
    );
    // Feed the isolated loader result to the same refresh path used on idle keys.
    let mut l = Shadow::host().state.lock().unwrap();
    l.current = Some(b);
    l.checked = Some(Instant::now());
    drop(l);
    let tail = e.tail.clone();
    e.key(KeyEvent::new(Key::Other));
    assert!(std::ptr::eq(e.api.unwrap(), b));
    assert_eq!(e.tail, tail);
    let response = e.key(KeyEvent::new(Key::Char(b'q')));
    let shown: String = response
        .preedit
        .unwrap()
        .segments
        .iter()
        .map(|s| s.text.as_str())
        .collect();
    assert_eq!(
        shown, "q",
        "new engine must receive the colon context, otherwise q reads ㅂ"
    );
    eprintln!(
        "distinct dyld handles: {} -> {}; replayed tail: {:?}",
        a.module, b.module, tail
    );
    std::fs::remove_dir_all(dir).unwrap();
}
