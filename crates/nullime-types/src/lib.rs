//! Types the engine and its frontends exchange: keys in, `Response` out.
//! A crate of their own so a frontend can hold them without linking the
//! engine: the Windows host loads the engine as a separate DLL and passes
//! these across as JSON (docs/architecture.md "엔진 핫 리로드").

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum Key {
    /// Printable US-QWERTY ASCII `0x21..=0x7E`. Letters arrive lowercase with
    /// Shift in `KeyEvent::shift`; digits and punctuation arrive already
    /// shifted (Shift+1 is `b'!'`).
    Char(u8),
    Space,
    Enter,
    Backspace,
    Left,
    Right,
    Up,
    Down,
    /// Switches the focused segment's language (D26).
    Tab,
    /// Converts the focused Korean segment to Hanja (D27).
    Hanja,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct KeyEvent {
    pub key: Key,
    pub shift: bool,
    /// Ctrl, Alt or Cmd held.
    pub modifier: bool,
}

impl KeyEvent {
    pub fn new(key: Key) -> Self {
        KeyEvent { key, shift: false, modifier: false }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum Lang {
    En,
    Ko,
    Ja,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Candidate {
    pub text: String,
    pub lang: Lang,
    /// Conversion path cost (lower is better) when the interpreter has one;
    /// only Japanese does today. The scorer maps it to a score.
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub cost: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Segment {
    pub text: String,
    pub lang: Lang,
    pub candidates: Vec<Candidate>,
    pub selected: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Preedit {
    pub segments: Vec<Segment>,
    /// The segment Up/Down act on: the one holding the caret, the last one
    /// while the caret is at the end.
    pub focused: usize,
    /// Caret position as a char offset into the concatenated segment texts.
    pub cursor: usize,
    /// The segment shown as its raw keystrokes because the caret is inside it
    /// (D8); its `candidates` stay the converted readings.
    pub expanded: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Response {
    pub handled: bool,
    pub commit: String,
    pub preedit: Option<Preedit>,
}
