//! UniFFI surface of the NullIME engine for the macOS input method
//! (platform/macos). The engine crate stays free of UniFFI; these are mirrors.

use std::sync::{Mutex, OnceLock};

use nullime_engine::ja_asset::JaAsset;
use nullime_engine::{Candidate, Engine, Key, KeyEvent, Lang, Preedit, Response, Segment};

uniffi::setup_scaffolding!();

/// Loaded once per process: the IMK input method is one process for every app.
static ASSET: OnceLock<JaAsset> = OnceLock::new();

/// Reads the Japanese dictionary asset at `path` into memory once. Returns a
/// status line for logging; on failure engines fall back to the sample dictionary.
#[uniffi::export]
pub fn load_dictionary(path: String) -> String {
    if let Some(asset) = ASSET.get() {
        return format!("dictionary already loaded: {} entries", asset.entry_count());
    }
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => return format!("sample dictionary: cannot read {path}: {e}"),
    };
    let len = bytes.len();
    match JaAsset::new(bytes) {
        Ok(asset) => {
            let entries = asset.entry_count();
            let _ = ASSET.set(asset);
            format!("dictionary loaded: {path} ({len} bytes, {entries} entries)")
        }
        Err(e) => format!("sample dictionary: invalid asset {path}: {e:?}"),
    }
}

#[derive(uniffi::Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum FfiLang {
    En,
    Ko,
    Ja,
}

#[derive(uniffi::Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum FfiKey {
    /// US-QWERTY ASCII code (letters lowercase, digits/punctuation pre-shifted).
    Char { code: u8 },
    Space,
    Enter,
    Backspace,
    Left,
    Right,
    Up,
    Down,
    Tab,
    Hanja,
    Other,
}

#[derive(uniffi::Record, Debug, Clone, Copy, PartialEq, Eq)]
pub struct FfiKeyEvent {
    pub key: FfiKey,
    pub shift: bool,
    pub modifier: bool,
}

#[derive(uniffi::Record, Debug, Clone)]
pub struct FfiCandidate {
    pub text: String,
    pub lang: FfiLang,
    pub cost: Option<i32>,
}

#[derive(uniffi::Record, Debug, Clone)]
pub struct FfiSegment {
    pub text: String,
    pub lang: FfiLang,
    pub candidates: Vec<FfiCandidate>,
    pub selected: u32,
}

#[derive(uniffi::Record, Debug, Clone)]
pub struct FfiPreedit {
    pub segments: Vec<FfiSegment>,
    pub focused: u32,
    /// Caret as a char (Unicode scalar) offset into the concatenated segment texts.
    pub cursor: u32,
    pub expanded: Option<u32>,
}

#[derive(uniffi::Record, Debug, Clone)]
pub struct FfiResponse {
    pub handled: bool,
    pub commit: String,
    pub preedit: Option<FfiPreedit>,
}

impl From<Lang> for FfiLang {
    fn from(l: Lang) -> Self {
        match l {
            Lang::En => FfiLang::En,
            Lang::Ko => FfiLang::Ko,
            Lang::Ja => FfiLang::Ja,
        }
    }
}

impl From<FfiKey> for Key {
    fn from(k: FfiKey) -> Self {
        match k {
            FfiKey::Char { code } => Key::Char(code),
            FfiKey::Space => Key::Space,
            FfiKey::Enter => Key::Enter,
            FfiKey::Backspace => Key::Backspace,
            FfiKey::Left => Key::Left,
            FfiKey::Right => Key::Right,
            FfiKey::Up => Key::Up,
            FfiKey::Down => Key::Down,
            FfiKey::Tab => Key::Tab,
            FfiKey::Hanja => Key::Hanja,
            FfiKey::Other => Key::Other,
        }
    }
}

impl From<Key> for FfiKey {
    fn from(k: Key) -> Self {
        match k {
            Key::Char(code) => FfiKey::Char { code },
            Key::Space => FfiKey::Space,
            Key::Enter => FfiKey::Enter,
            Key::Backspace => FfiKey::Backspace,
            Key::Left => FfiKey::Left,
            Key::Right => FfiKey::Right,
            Key::Up => FfiKey::Up,
            Key::Down => FfiKey::Down,
            Key::Tab => FfiKey::Tab,
            Key::Hanja => FfiKey::Hanja,
            Key::Other => FfiKey::Other,
        }
    }
}

impl From<FfiKeyEvent> for KeyEvent {
    fn from(e: FfiKeyEvent) -> Self {
        KeyEvent { key: e.key.into(), shift: e.shift, modifier: e.modifier }
    }
}

impl From<KeyEvent> for FfiKeyEvent {
    fn from(e: KeyEvent) -> Self {
        FfiKeyEvent { key: e.key.into(), shift: e.shift, modifier: e.modifier }
    }
}

impl From<Candidate> for FfiCandidate {
    fn from(c: Candidate) -> Self {
        FfiCandidate { text: c.text, lang: c.lang.into(), cost: c.cost }
    }
}

impl From<Segment> for FfiSegment {
    fn from(s: Segment) -> Self {
        FfiSegment {
            text: s.text,
            lang: s.lang.into(),
            candidates: s.candidates.into_iter().map(Into::into).collect(),
            selected: s.selected as u32,
        }
    }
}

impl From<Preedit> for FfiPreedit {
    fn from(p: Preedit) -> Self {
        FfiPreedit {
            segments: p.segments.into_iter().map(Into::into).collect(),
            focused: p.focused as u32,
            cursor: p.cursor as u32,
            expanded: p.expanded.map(|e| e as u32),
        }
    }
}

impl From<Response> for FfiResponse {
    fn from(r: Response) -> Self {
        FfiResponse { handled: r.handled, commit: r.commit, preedit: r.preedit.map(Into::into) }
    }
}

/// One engine per text-input client; all share the process-wide dictionary.
#[derive(uniffi::Object)]
pub struct NullEngine {
    engine: Mutex<OwnedEngine>,
}

/// `Engine` holds `Box<dyn Interpreter>` without a `Send` bound. The engine crate has
/// no Rc, thread-local or other shared non-atomic state (the dictionary is an Arc),
/// and this wrapper is only reached through the Mutex, so moving it between threads is sound.
struct OwnedEngine(Engine);
unsafe impl Send for OwnedEngine {}

#[uniffi::export]
impl NullEngine {
    /// Uses the dictionary from `load_dictionary` when it succeeded, else the sample one.
    #[uniffi::constructor]
    pub fn new() -> Self {
        let engine = match ASSET.get() {
            Some(asset) => Engine::with_ja_dictionary(asset.clone()),
            None => Engine::new(),
        };
        NullEngine { engine: Mutex::new(OwnedEngine(engine)) }
    }

    pub fn key(&self, ev: FfiKeyEvent) -> FfiResponse {
        self.lock().0.key(ev.into()).into()
    }

    pub fn reset(&self) -> FfiResponse {
        self.lock().0.reset().into()
    }

    pub fn set_context(&self, before_cursor: String) {
        self.lock().0.set_context(&before_cursor);
    }
}

impl NullEngine {
    fn lock(&self) -> std::sync::MutexGuard<'_, OwnedEngine> {
        self.engine.lock().unwrap_or_else(|p| p.into_inner())
    }
}

// macOS virtual key codes (HIToolbox Events.h, kVK_*).
const KVK_RETURN: u16 = 0x24;
const KVK_TAB: u16 = 0x30;
const KVK_SPACE: u16 = 0x31;
const KVK_DELETE: u16 = 0x33;
const KVK_KEYPAD_ENTER: u16 = 0x4C;
const KVK_LEFT: u16 = 0x7B;
const KVK_RIGHT: u16 = 0x7C;
const KVK_DOWN: u16 = 0x7D;
const KVK_UP: u16 = 0x7E;

/// Bare modifier keys: Command, Shift, CapsLock, Option, Control (left/right), Fn.
const MODIFIER_KEYS: [u16; 9] = [0x37, 0x36, 0x38, 0x3C, 0x39, 0x3A, 0x3D, 0x3B, 0x3E];
const KVK_FUNCTION: u16 = 0x3F;

/// kVK_ANSI_* codes to US-QWERTY `[unshifted, shifted]`.
const ANSI: [(u16, [u8; 2]); 47] = [
    (0x00, *b"aa"), (0x0B, *b"bb"), (0x08, *b"cc"), (0x02, *b"dd"), (0x0E, *b"ee"), (0x03, *b"ff"),
    (0x05, *b"gg"), (0x04, *b"hh"), (0x22, *b"ii"), (0x26, *b"jj"), (0x28, *b"kk"), (0x25, *b"ll"),
    (0x2E, *b"mm"), (0x2D, *b"nn"), (0x1F, *b"oo"), (0x23, *b"pp"), (0x0C, *b"qq"), (0x0F, *b"rr"),
    (0x01, *b"ss"), (0x11, *b"tt"), (0x20, *b"uu"), (0x09, *b"vv"), (0x0D, *b"ww"), (0x07, *b"xx"),
    (0x10, *b"yy"), (0x06, *b"zz"),
    (0x1D, *b"0)"), (0x12, *b"1!"), (0x13, *b"2@"), (0x14, *b"3#"), (0x15, *b"4$"), (0x17, *b"5%"),
    (0x16, *b"6^"), (0x1A, *b"7&"), (0x1C, *b"8*"), (0x19, *b"9("),
    (0x29, *b";:"), (0x18, *b"=+"), (0x2B, *b",<"), (0x1B, *b"-_"), (0x2F, *b".>"), (0x2C, *b"/?"),
    (0x32, *b"`~"), (0x21, *b"[{"), (0x2A, *b"\\|"), (0x1E, *b"]}"), (0x27, *b"'\""),
];

/// macOS virtual key code to an engine key, independent of the active layout.
/// `None` for a bare modifier key (see platform/windows/src/keymap.rs).
#[uniffi::export]
pub fn map_keycode(keycode: u16, shift: bool, control: bool, option: bool, command: bool) -> Option<FfiKeyEvent> {
    Some(map_key(keycode, shift, control, option, command)?.into())
}

fn map_key(code: u16, shift: bool, control: bool, option: bool, command: bool) -> Option<KeyEvent> {
    if MODIFIER_KEYS.contains(&code) || code == KVK_FUNCTION {
        return None;
    }
    let key = match code {
        KVK_SPACE => Key::Space,
        KVK_RETURN | KVK_KEYPAD_ENTER => Key::Enter,
        KVK_DELETE => Key::Backspace,
        KVK_LEFT => Key::Left,
        KVK_RIGHT => Key::Right,
        KVK_DOWN => Key::Down,
        KVK_UP => Key::Up,
        KVK_TAB => Key::Tab,
        _ => match ANSI.iter().find(|(c, _)| *c == code) {
            Some((_, pair)) => {
                // Letters stay lowercase; Shift travels in the flag.
                let is_letter = pair[0].is_ascii_lowercase();
                Key::Char(pair[(shift && !is_letter) as usize])
            }
            None => Key::Other,
        },
    };
    Some(KeyEvent { key, shift, modifier: control || option || command })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Catches a layout table that hands the engine the unshifted digit or an
    // uppercase letter, which would break 두벌식 쌍자음 and D13 passthrough.
    #[test]
    fn maps_keycodes_to_us_qwerty_engine_keys() {
        let ev = |key, shift, modifier| Some(KeyEvent { key, shift, modifier });
        assert_eq!(map_key(0x12, true, false, false, false), ev(Key::Char(b'!'), true, false));
        assert_eq!(map_key(0x12, false, false, false, false), ev(Key::Char(b'1'), false, false));
        assert_eq!(map_key(0x0C, true, false, false, false), ev(Key::Char(b'q'), true, false));
        assert_eq!(map_key(0x2F, false, false, false, false), ev(Key::Char(b'.'), false, false));
        assert_eq!(map_key(0x27, true, false, false, false), ev(Key::Char(b'"'), true, false));
        assert_eq!(map_key(0x08, false, false, false, true), ev(Key::Char(b'c'), false, true));
        assert_eq!(map_key(KVK_SPACE, false, false, false, false), ev(Key::Space, false, false));
        assert_eq!(map_key(KVK_LEFT, false, false, false, false), ev(Key::Left, false, false));
        assert_eq!(map_key(KVK_KEYPAD_ENTER, false, false, false, false), ev(Key::Enter, false, false));
        assert_eq!(map_key(KVK_TAB, false, false, false, false), ev(Key::Tab, false, false));
        assert_eq!(map_key(0x38, true, false, false, false), None); // Shift
    }
}
