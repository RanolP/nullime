//! NullIME engine: turns a stream of QWERTY keystrokes into the most probable
//! mix of English, Korean (두벌식) and Japanese (Romaji + kanji) text.
//! The contract with platform frontends is `docs/architecture.md`.

pub mod decode;
pub mod engine;
pub mod english;
pub mod hangul;
pub mod ja_asset;
pub mod ja_convert;
pub mod kanji;
pub mod lm;
pub mod romaji;
pub mod scorer;

pub use engine::{CandidateExplanation, Engine, Explanation, SegmentExplanation};

pub use nullime_types::{Candidate, Key, KeyEvent, Lang, Preedit, Response, Segment};

/// One composing keystroke as the interpreters see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stroke {
    /// Lowercase for letters; any other printable ASCII is passed through
    /// literally by every interpreter (D13).
    pub ch: u8,
    pub shift: bool,
}

/// Produces candidates for one span of keystrokes in one language.
pub trait Interpreter {
    /// Candidates in this interpreter's own preference order; empty when the
    /// span is not a valid input in this language.
    fn interpret(&self, strokes: &[Stroke]) -> Vec<Candidate>;
}
