//! The NullIME engine as a DLL the Windows host loads at runtime, so a rebuilt
//! engine reaches running apps without restarting them (docs/architecture.md
//! "엔진 핫 리로드").
//!
//! The ABI is C functions over an opaque engine pointer. Keys go in and
//! `Response`s come out as JSON, so the two sides share no Rust layout and
//! each keeps its own allocator: output is lent to the caller's `Sink` for the
//! duration of the call. Every entry point catches panics; a `false` or null
//! return means the call panicked and the engine should be dropped.
//! Bump `ABI_VERSION` on any change to these signatures or their JSON.

mod dictionary;

use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};

use nullime_engine::{Engine, KeyEvent};

pub const ABI_VERSION: u32 = 1;

/// Receives one UTF-8 JSON value; the bytes live only for the call.
pub type Sink = extern "C" fn(ctx: *mut c_void, ptr: *const u8, len: usize);

fn send(sink: Sink, ctx: *mut c_void, value: &impl serde::Serialize) {
    let json = serde_json::to_vec(value).expect("engine types serialize");
    sink(ctx, json.as_ptr(), json.len());
}

#[unsafe(no_mangle)]
pub extern "C" fn nullime_abi_version() -> u32 {
    ABI_VERSION
}

/// `dict` is ignored: the dictionary is compiled into this DLL. The parameter
/// stays so hosts built against ABI 1 keep loading new engines; drop it and
/// bump `ABI_VERSION` with the next host rebuild. Sends what the
/// engine was built from (`{"path","entries"}` or `{"sample":true,"error"?}`).
///
/// # Safety
/// `ctx` is valid for `sink`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nullime_engine_new(_dict: *const u16, _dict_len: usize, sink: Sink, ctx: *mut c_void) -> *mut c_void {
    catch_unwind(AssertUnwindSafe(|| {
        let (engine, describe) = dictionary::engine();
        send(sink, ctx, &describe);
        Box::into_raw(Box::new(engine)) as *mut c_void
    }))
    .unwrap_or(std::ptr::null_mut())
}

/// # Safety
/// `engine` came from `nullime_engine_new` and is not used afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nullime_engine_free(engine: *mut c_void) {
    if !engine.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(engine as *mut Engine) })));
    }
}

/// `event` is a JSON `KeyEvent`; sends the JSON `Response`.
///
/// # Safety
/// `engine` came from `nullime_engine_new`; `event` points to `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nullime_engine_key(engine: *mut c_void, event: *const u8, len: usize, sink: Sink, ctx: *mut c_void) -> bool {
    let engine = unsafe { &mut *(engine as *mut Engine) };
    let bytes = unsafe { std::slice::from_raw_parts(event, len) };
    catch_unwind(AssertUnwindSafe(|| {
        let Ok(ev) = serde_json::from_slice::<KeyEvent>(bytes) else { return false };
        send(sink, ctx, &engine.key(ev));
        true
    }))
    .unwrap_or(false)
}

/// Sends the JSON `Response` of committing whatever is composing.
///
/// # Safety
/// `engine` came from `nullime_engine_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nullime_engine_reset(engine: *mut c_void, sink: Sink, ctx: *mut c_void) -> bool {
    let engine = unsafe { &mut *(engine as *mut Engine) };
    catch_unwind(AssertUnwindSafe(|| send(sink, ctx, &engine.reset()))).is_ok()
}

/// `text` is the UTF-8 text before the cursor.
///
/// # Safety
/// `engine` came from `nullime_engine_new`; `text` points to `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nullime_engine_set_context(engine: *mut c_void, text: *const u8, len: usize) -> bool {
    let engine = unsafe { &mut *(engine as *mut Engine) };
    let text = String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(text, len) });
    catch_unwind(AssertUnwindSafe(|| engine.set_context(&text))).is_ok()
}
