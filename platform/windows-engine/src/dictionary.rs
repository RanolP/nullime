//! `nullime-ja.dict`, compiled into the engine DLL (`build.rs`) and shared by
//! every engine the DLL creates (docs/architecture.md "일본어 사전 애셋").
//! The bytes are part of the DLL image, so no file stays open or locked.

use std::sync::OnceLock;

use nullime_engine::ja_asset::JaAsset;
use nullime_engine::Engine;
use serde_json::{json, Value};

static ASSET: OnceLock<(Option<JaAsset>, Value)> = OnceLock::new();

/// An engine using the compiled-in dictionary, or the built-in sample when the
/// DLL was built without one, and what it was built from (recorded in the
/// trace so replay loads the same dictionary; an `error` says why the sample).
pub fn engine() -> (Engine, Value) {
    let (asset, describe) = ASSET.get_or_init(load);
    let engine = match asset {
        Some(asset) => Engine::with_ja_dictionary(asset.clone()),
        None => Engine::new(),
    };
    (engine, describe.clone())
}

#[cfg(nullime_dict)]
fn load() -> (Option<JaAsset>, Value) {
    const PATH: &str = env!("NULLIME_DICT_PATH");
    static BYTES: &[u8] = include_bytes!(env!("NULLIME_DICT_PATH"));
    match JaAsset::new(BYTES) {
        Ok(asset) => {
            let describe = json!({ "path": PATH, "entries": asset.entry_count() });
            (Some(asset), describe)
        }
        Err(e) => (None, json!({ "sample": true, "error": format!("{PATH}: {e}") })),
    }
}

#[cfg(not(nullime_dict))]
fn load() -> (Option<JaAsset>, Value) {
    (None, json!({ "sample": true, "error": "built without a dictionary" }))
}

#[cfg(all(test, nullime_dict))]
mod tests {
    use nullime_engine::{Key, KeyEvent};

    // The user's fn+Alt showed no Hanja because the engine loaded a v1
    // dictionary without the `hanja` section; the compiled-in one must have it.
    #[test]
    fn compiled_dictionary_converts_hanja() {
        let (mut engine, _) = super::engine();
        for c in "gkrry".bytes() {
            engine.key(KeyEvent::new(Key::Char(c)));
        }
        let preedit = engine.key(KeyEvent::new(Key::Hanja)).preedit.unwrap();
        let shown: String = preedit.segments.iter().map(|s| s.candidates[s.selected].text.as_str()).collect();
        assert_eq!(shown, "學校");
    }
}
