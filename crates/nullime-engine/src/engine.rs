//! Per-key state machine (docs/architecture.md "키별 동작").

use crate::decode::{self, Context, Lattice};
use crate::english::EnglishInterpreter;
use crate::hangul::HangulInterpreter;
use crate::ja_asset::JaAsset;
use crate::kanji::{Connection, Dictionary, SampleDictionary};
use crate::ja_convert::convert;
use crate::romaji::{hangul_to_romaji, to_hiragana, to_katakana, JapaneseInterpreter};
use crate::scorer::{BaselineScorer, Scorer, Term};
use crate::{Interpreter, Key, KeyEvent, Lang, Preedit, Response, Segment, Stroke};

#[cfg(feature = "serde")]
use serde::Serialize;

/// Why the composition reads as it does (`Engine::explain`), for the web
/// testbed. Path score = sum of the selected candidates' `net`.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize))]
pub struct Explanation {
    /// Every composing key, letters typed with Shift in uppercase: the input
    /// column of `tools/nullime-dict/mixed.tsv`.
    pub keys: String,
    /// Charged once per segment.
    pub segment_penalty: f32,
    pub segments: Vec<SegmentExplanation>,
}

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize))]
pub struct SegmentExplanation {
    pub keys: String,
    pub pinned: bool,
    /// Same order as `Segment::candidates`.
    pub candidates: Vec<CandidateExplanation>,
}

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize))]
pub struct CandidateExplanation {
    pub text: String,
    pub lang: Lang,
    pub score: f32,
    /// `score` split into the scorer's terms (`Scorer::explain`).
    pub terms: Vec<Term>,
    /// What the decoder charges for this reading after the previous segment's
    /// selected one (`Scorer::mid_word_switch_penalty`); 0 when the boundary
    /// does not cut a word.
    pub switch: f32,
    /// Added to the last segment's score while its word may still go on
    /// (`Scorer::unfinished_bonus`); 0 for the other segments.
    pub unfinished: f32,
    /// `score + unfinished - segment_penalty - switch`: what choosing it adds
    /// to the path.
    pub net: f32,
}

struct Seg {
    start: usize,
    end: usize,
    candidates: Vec<crate::Candidate>,
    selected: usize,
    /// Chosen with Up/Down; later keystrokes leave it alone.
    pinned: bool,
    /// Showing the Hanja candidates of the Hanja key (D27): the key again
    /// steps to the next one.
    hanja: bool,
}

pub struct Engine {
    /// Every composing keystroke so far; Backspace pops one (D9).
    strokes: Vec<Stroke>,
    segs: Vec<Seg>,
    /// Insertion point among `strokes`, 0..=strokes.len(). Left/Right move it
    /// and typing inserts there (D8); it follows appends while at the end.
    caret: usize,
    /// DP over `strokes[lattice_from..]`, the part after the last pinned
    /// segment; kept across keys so a keystroke only decodes the spans that
    /// end at it.
    lattice: Lattice,
    lattice_from: usize,
    interpreters: Vec<Box<dyn Interpreter>>,
    scorer: Box<dyn Scorer>,
    /// The text before the cursor (`set_context`, the engine's own commits and
    /// the punctuation it passed to the app); the next
    /// composition starts its lattice with it.
    context: Context,
    /// Source of the Hanja key (D27); only an engine built from a
    /// `nullime-ja.dict` has one.
    hanja: Option<JaAsset>,
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine {
    /// Japanese uses the built-in `SampleDictionary`; see `with_ja_dictionary`.
    pub fn new() -> Engine {
        Engine::with_ja_model(SampleDictionary)
    }

    /// Japanese conversion from a loaded `nullime-ja.dict` (D15). The engine
    /// keeps the asset, which shares its bytes (docs/architecture.md
    /// "일본어 사전 애셋").
    pub fn with_ja_dictionary(asset: JaAsset) -> Engine {
        let hanja = asset.clone();
        let mut engine = Engine::with_ja_model(asset);
        engine.hanja = Some(hanja);
        engine
    }

    fn with_ja_model(model: impl Dictionary + Connection + 'static) -> Engine {
        Engine::with_parts(
            vec![
                Box::new(EnglishInterpreter),
                Box::new(HangulInterpreter),
                Box::new(JapaneseInterpreter { dictionary: model }),
            ],
            Box::new(BaselineScorer::default()),
        )
    }

    /// Swap in other interpreters or a different scorer (D7).
    pub fn with_parts(interpreters: Vec<Box<dyn Interpreter>>, scorer: Box<dyn Scorer>) -> Engine {
        Engine {
            strokes: Vec::new(),
            segs: Vec::new(),
            caret: 0,
            lattice: Lattice::default(),
            lattice_from: 0,
            interpreters,
            scorer,
            context: Context::default(),
            hanja: None,
        }
    }

    /// Tells the engine the text before the cursor, so the first word of the
    /// next composition leans toward its language: `cmd` reads 층 after
    /// Korean text and stays `cmd` after English. Only the language of its
    /// last letter counts. The engine follows its own commits, so call it
    /// when the cursor moves or the app's text changes; a composition in
    /// progress keeps the context it started with.
    pub fn set_context(&mut self, before_cursor: &str) {
        self.context = text_context(before_cursor);
    }

    pub fn key(&mut self, ev: KeyEvent) -> Response {
        if ev.modifier {
            return self.finish();
        }
        let composing = !self.strokes.is_empty();
        match ev.key {
            Key::Char(ch) => match normalize(ch, ev.shift) {
                // Digits and punctuation only join a composition already
                // under way (D13); alone they go straight to the app.
                Some(_) if !composing && !ch.is_ascii_alphabetic() => {
                    // The app now holds this character: a symbol attaches the
                    // next word to it (`:q`), a digit does not.
                    let c = &self.context;
                    let opening = is_opening_mark(ch) || is_quote(ch) && !(c.glued || c.closing || c.digit || c.symbol);
                    let closing = is_closing_mark(ch) && !opening;
                    self.context.symbol = ch.is_ascii_punctuation() && !closing && !opening;
                    self.context.closing = closing;
                    self.context.digit = ch.is_ascii_digit();
                    self.context.glued = false;
                    pass()
                }
                Some(stroke) => {
                    self.edit_at(self.caret);
                    self.strokes.insert(self.caret, stroke);
                    self.caret += 1;
                    self.redecode();
                    self.composing_response()
                }
                None => self.finish(),
            },
            Key::Space | Key::Enter => {
                // The space or newline follows the commit, so no symbol is attached.
                let r = self.finish();
                self.context.symbol = false;
                self.context.closing = false;
                self.context.digit = false;
                self.context.glued = false;
                r
            }
            Key::Other => self.finish(),
            _ if !composing => pass(),
            Key::Hanja => {
                self.convert_hanja();
                self.composing_response()
            }
            Key::Backspace => {
                // D9: cancels the keystroke just before the caret.
                if self.caret == 0 {
                    return self.composing_response();
                }
                self.caret -= 1;
                self.edit_at(self.caret);
                self.strokes.remove(self.caret);
                if self.strokes.is_empty() {
                    self.segs.clear();
                    self.lattice = Lattice::default();
                    self.lattice_from = 0;
                    return Response { handled: true, commit: String::new(), preedit: None };
                }
                self.redecode();
                self.composing_response()
            }
            Key::Left => {
                // Left at the start leaves the composition the same way Right
                // at the end does.
                if self.caret == 0 {
                    return Response { handled: true, ..self.finish() };
                }
                self.caret -= 1;
                self.composing_response()
            }
            Key::Right => {
                // Right at the end leaves the composition, like reset(); the
                // key stays consumed so the app caret does not move on.
                if self.caret == self.strokes.len() {
                    return Response { handled: true, ..self.finish() };
                }
                self.caret += 1;
                self.composing_response()
            }
            Key::Tab => {
                self.switch_language();
                self.composing_response()
            }
            Key::Up | Key::Down => {
                let focused = self.focused();
                let seg = &mut self.segs[focused];
                let n = seg.candidates.len();
                seg.selected = if ev.key == Key::Down {
                    (seg.selected + 1) % n
                } else {
                    (seg.selected + n - 1) % n
                };
                seg.pinned = true;
                self.composing_response()
            }
        }
    }

    /// D26: shows the next language's top candidate for the focused segment
    /// (Ja -> En -> Ko -> Ja from the language now shown), skipping a language
    /// without a reading. English always exists: the keys as typed. The segment
    /// is pinned like an Up/Down pick, so the choice holds while the user keeps
    /// typing (new keys make a new segment); an edit inside its keys unpins it
    /// and the decoder chooses again. A segment with no Japanese reading of
    /// its keys gets one from the sound of its Hangul (D30), so 이키마스
    /// reaches 行きます.
    fn switch_language(&mut self) {
        let focused = self.focused();
        let typed = keys(&self.strokes[self.segs[focused].start..self.segs[focused].end]);
        let seg = &self.segs[focused];
        let mut phonetic = match &self.hanja {
            Some(asset) if !seg.candidates.iter().any(|c| c.lang == Lang::Ja) => {
                let shown = &seg.candidates[seg.selected];
                let ko = Some(shown).filter(|c| c.lang == Lang::Ko);
                let ko = ko.or_else(|| seg.candidates.iter().find(|c| c.lang == Lang::Ko));
                ko.map(|c| phonetic_ja(asset, &c.text)).unwrap_or_default()
            }
            _ => Vec::new(),
        };
        let seg = &mut self.segs[focused];
        let mut lang = seg.candidates[seg.selected].lang;
        for _ in 0..3 {
            lang = match lang {
                Lang::Ja => Lang::En,
                Lang::En => Lang::Ko,
                Lang::Ko => Lang::Ja,
            };
            let found = seg.candidates.iter().position(|c| c.lang == lang);
            let found = match (found, lang) {
                (None, Lang::En) => {
                    seg.candidates.push(crate::Candidate { text: typed.clone(), lang, cost: None });
                    Some(seg.candidates.len() - 1)
                }
                (None, Lang::Ja) if !phonetic.is_empty() => {
                    let first = seg.candidates.len();
                    seg.candidates.append(&mut phonetic);
                    Some(first)
                }
                (found, _) => found,
            };
            if let Some(i) = found {
                seg.selected = i;
                seg.pinned = true;
                return;
            }
        }
    }

    /// D27: offers Hanja for the focused segment shown as Korean. For each
    /// prefix of its Hangul, longest first, every Hanja of that reading
    /// followed by the unchanged rest; the Hangul stays first in the list and
    /// the first Hanja is shown, and the Japanese kanji of those readings
    /// follow (D29). The segment is pinned like an Up/Down pick.
    /// Pressed again on its own candidates it steps to the next one. With no
    /// asset, no entry or a segment not shown as Korean nothing changes.
    fn convert_hanja(&mut self) {
        let focused = self.focused();
        let seg = &mut self.segs[focused];
        if seg.hanja {
            seg.selected = (seg.selected + 1) % seg.candidates.len();
            return;
        }
        let Some(asset) = &self.hanja else { return };
        let shown = &seg.candidates[seg.selected];
        if shown.lang != Lang::Ko {
            return;
        }
        let hangul = shown.text.clone();
        let chars: Vec<(usize, char)> = hangul.char_indices().collect();
        let mut list = vec![crate::Candidate { text: hangul.clone(), lang: Lang::Ko, cost: None }];
        for n in (1..=chars.len()).rev() {
            let cut = chars.get(n).map_or(hangul.len(), |&(i, _)| i);
            let (head, rest) = hangul.split_at(cut);
            for hanja in asset.hanja(head) {
                list.push(crate::Candidate { text: format!("{hanja}{rest}"), lang: Lang::Ko, cost: None });
            }
        }
        // D29: the Japanese kanji of the same readings follow every Korean
        // Hanja, so 학교 reaches 学校 after 學校. D30: a rest that reads as
        // kana comes as kana first, so 학교니 also reaches 学校に.
        for n in (1..=chars.len()).rev() {
            let cut = chars.get(n).map_or(hangul.len(), |&(i, _)| i);
            let (head, rest) = hangul.split_at(cut);
            let kana = Some(rest).filter(|r| !r.is_empty()).and_then(hangul_kana);
            for kanji in asset.hanja_ja(head) {
                for rest in kana.as_deref().into_iter().chain([rest]) {
                    let text = format!("{kanji}{rest}");
                    if !list.iter().any(|c| c.text == text) {
                        list.push(crate::Candidate { text, lang: Lang::Ja, cost: None });
                    }
                }
            }
        }
        if list.len() == 1 {
            return;
        }
        seg.candidates = list;
        seg.selected = 1;
        seg.pinned = true;
        seg.hanja = true;
    }

    /// Re-scores every segment's candidates as the decoder saw them. Costs
    /// one more decode of each segment's span, so call it for display only.
    pub fn explain(&self) -> Explanation {
        let scorer = self.scorer.as_ref();
        let penalty = scorer.segment_penalty();
        let segments = self
            .segs
            .iter()
            .enumerate()
            .map(|(k, seg)| {
                let strokes = &self.strokes[seg.start..seg.end];
                let scored = decode::candidates(strokes, &self.interpreters, scorer);
                // The lattice after the last pinned segment starts fresh, so
                // its first span pays no switch against the pinned one. The
                // first segment pays one against the context instead.
                let prev = (k > 0 && seg.start != self.lattice_from && decode::mid_word(&self.strokes, seg.start))
                    .then(|| self.segs[k - 1].candidates[self.segs[k - 1].selected].lang);
                let context = if k == 0 { Some(self.lattice.context) } else { None };
                let open = !seg.pinned && seg.end == self.strokes.len();
                let candidates = seg
                    .candidates
                    .iter()
                    .map(|c| {
                        // A Tab-made English reading (D26) may be outside the decoded list.
                        let (score, terms) = match scored.iter().find(|s| s.0.text == c.text) {
                            Some((_, score, Some(rank))) => (*score, scorer.explain(strokes, c, *rank)),
                            Some((_, score, None)) => (*score, vec![Term { name: "unread", value: *score }]),
                            None => (0.0, vec![Term { name: "forced", value: 0.0 }]),
                        };
                        let switch = match (prev, context) {
                            (Some(p), _) if decode::identifier_boundary(&self.strokes, seg.start) => {
                                scorer.identifier_switch_penalty(p, strokes, c)
                            }
                            (Some(p), _) => {
                                let run0 = decode::run_start(&self.strokes, seg.start);
                                let run = &self.strokes[run0..seg.start];
                                let shown = run0 >= self.lattice_from
                                    && self.lattice.shown_english(run0 - self.lattice_from, seg.start - self.lattice_from);
                                if shown {
                                    scorer.shown_word_switch(p, run, strokes, c)
                                } else {
                                    scorer.mid_word_switch_after(p, run, strokes, c)
                                }
                            }
                            (None, Some(ctx)) => ctx.switch(scorer, strokes, c),
                            (None, None) => 0.0,
                        };
                        // As in the decoder: a second span takes back the context
                        // bonus the lattice's first span got.
                        let switch = if k == 1 && self.segs[0].start == self.lattice_from {
                            let first = &self.segs[0];
                            let before = &self.strokes[first.start..first.end];
                            switch + (-self.lattice.context.switch(scorer, before, &first.candidates[first.selected])).max(0.0)
                        } else {
                            switch
                        };
                        let switch = if c.lang == Lang::Ko && decode::jamo_digit(&self.strokes, seg.start, seg.end, &c.text) {
                            switch + scorer.jamo_digit_penalty()
                        } else {
                            switch
                        };
                        let unfinished = if open { scorer.unfinished_bonus(strokes, c) } else { 0.0 };
                        CandidateExplanation {
                            text: c.text.clone(),
                            lang: c.lang,
                            score,
                            terms,
                            switch,
                            unfinished,
                            net: score + unfinished - penalty - switch,
                        }
                    })
                    .collect();
                SegmentExplanation { keys: keys(strokes), pinned: seg.pinned, candidates }
            })
            .collect();
        Explanation { keys: keys(&self.strokes), segment_penalty: penalty, segments }
    }

    /// Commits whatever is composing and closes the composition window.
    pub fn reset(&mut self) -> Response {
        self.finish()
    }

    fn finish(&mut self) -> Response {
        // D23: the commit is the preview as last shown; the last segment is
        // not re-picked as a finished word.
        let commit: String = self.segments(None).iter().map(|s| s.text.as_str()).collect();
        if !commit.is_empty() {
            let c = text_context(&commit);
            self.context = Context { lang: c.lang.or(self.context.lang), symbol: c.symbol, closing: c.closing, digit: c.digit, glued: c.glued };
        }
        self.strokes.clear();
        self.segs.clear();
        self.caret = 0;
        self.lattice = Lattice::default();
        self.lattice_from = 0;
        Response { handled: false, commit, preedit: None }
    }

    /// Re-reads everything after the last pinned segment, the last segment as
    /// a word still being typed (`Lattice::spans`).
    fn redecode(&mut self) {
        let keep = self.segs.iter().rposition(|s| s.pinned).map_or(0, |i| i + 1);
        self.segs.truncate(keep);
        let from = self.segs.last().map_or(0, |s| s.end);
        // A new composition starts its lattice from the context it begins in.
        if from != self.lattice_from || self.lattice.is_empty() {
            self.lattice = Lattice::new(if from == 0 { self.context } else { Context::default() });
            self.lattice_from = from;
        }
        let tail = &self.strokes[from..];
        self.lattice.truncate(self.lattice.len().min(tail.len()));
        self.lattice.extend(tail, &self.interpreters, self.scorer.as_ref());
        let spans = self.lattice.spans(true);
        self.segs.extend(spans.into_iter().map(|span| Seg {
            start: from + span.start,
            end: from + span.end,
            candidates: span.candidates,
            selected: 0,
            pinned: false,
            hanja: false,
        }));
    }

    /// Prepares an edit of `strokes[i]` (insert before it or remove it): the
    /// segments reaching past `i` are read again, so they lose their pin, and
    /// the lattice keeps only the positions before `i`.
    fn edit_at(&mut self, i: usize) {
        for s in self.segs.iter_mut().filter(|s| s.end > i) {
            s.pinned = false;
        }
        self.lattice.truncate(i.saturating_sub(self.lattice_from));
    }

    /// The segment showing the caret as raw keystrokes (D8); none while the
    /// caret is at the end. Rule: the first segment with `caret <= end`, so at
    /// a boundary the segment to the caret's LEFT opens (moving left from the
    /// end of 単価|さん opens 単価 at its last key; typing there extends it),
    /// and at 0 the first segment opens.
    fn expanded(&self) -> Option<usize> {
        if self.caret >= self.strokes.len() {
            return None;
        }
        self.segs.iter().position(|s| self.caret <= s.end)
    }

    /// The segment Up/Down act on.
    fn focused(&self) -> usize {
        self.expanded().unwrap_or(self.segs.len() - 1)
    }

    /// Segments as shown; `raw` is the index of the one displayed as typed.
    fn segments(&self, raw: Option<usize>) -> Vec<Segment> {
        self.segs
            .iter()
            .enumerate()
            .map(|(k, s)| {
                let top = &s.candidates[s.selected];
                Segment {
                    text: if raw == Some(k) { keys(&self.strokes[s.start..s.end]) } else { top.text.clone() },
                    lang: top.lang,
                    candidates: s.candidates.clone(),
                    selected: s.selected,
                }
            })
            .collect()
    }

    fn composing_response(&self) -> Response {
        debug_assert!(self.segs.iter().all(|s| s.start < s.end));
        let expanded = self.expanded();
        let segments = self.segments(expanded);
        let cursor = match expanded {
            Some(k) => {
                let before: usize = segments[..k].iter().map(|s| s.text.chars().count()).sum();
                before + self.caret - self.segs[k].start
            }
            None => segments.iter().map(|s| s.text.chars().count()).sum(),
        };
        Response {
            handled: true,
            commit: String::new(),
            preedit: Some(Preedit { segments, focused: self.focused(), cursor, expanded }),
        }
    }
}

fn keys(strokes: &[Stroke]) -> String {
    strokes.iter().map(|s| if s.shift { s.ch.to_ascii_uppercase() } else { s.ch } as char).collect()
}

/// Hiragana for Hangul written as Japanese sound, 이키마스 → いきます; `None`
/// when a syllable has no kana spelling.
fn hangul_kana(hangul: &str) -> Option<String> {
    let kana = to_hiragana(&hangul_to_romaji(hangul)?).into_iter().next()?;
    Some(kana).filter(|k| !k.is_empty() && !k.is_ascii())
}

/// D30: Japanese readings of Hangul written as Japanese sound. A Korean
/// Hanja word with a kana tail comes first (학교니 → 学校に), then the
/// conversions of the whole sound (이키마스 → 行きます) and its plain kana.
fn phonetic_ja(asset: &JaAsset, hangul: &str) -> Vec<crate::Candidate> {
    let mut texts: Vec<String> = Vec::new();
    let chars: Vec<(usize, char)> = hangul.char_indices().collect();
    for n in (2..=chars.len()).rev() {
        let (head, rest) = hangul.split_at(chars.get(n).map_or(hangul.len(), |&(i, _)| i));
        let Some(tail) = (if rest.is_empty() { Some(String::new()) } else { hangul_kana(rest) }) else {
            continue;
        };
        texts.extend(asset.hanja_ja(head).into_iter().map(|kanji| format!("{kanji}{tail}")));
    }
    if let Some(reading) = hangul_kana(hangul) {
        texts.extend(convert(asset, &reading, 8).into_iter().map(|c| c.surface));
        texts.push(reading.clone());
        texts.push(to_katakana(&reading));
    }
    let mut list: Vec<crate::Candidate> = Vec::new();
    for text in texts {
        if !list.iter().any(|c| c.text == text) {
            list.push(crate::Candidate { text, lang: Lang::Ja, cost: None });
        }
    }
    list
}

/// Language of the last letter in `text`: Latin letters are English, Hangul
/// Korean, kana and CJK ideographs Japanese; `None` without any of them.
fn text_lang(text: &str) -> Option<Lang> {
    text.chars().rev().find_map(|c| match c {
        'a'..='z' | 'A'..='Z' => Some(Lang::En),
        '가'..='힣' => Some(Lang::Ko),
        _ if crate::hangul::is_lone_jamo(c) => Some(Lang::Ko),
        '\u{3041}'..='\u{30FF}' | '\u{4E00}'..='\u{9FFF}' => Some(Lang::Ja),
        _ => None,
    })
}

fn text_context(text: &str) -> Context {
    let mut back = text.chars().rev();
    let (last, before) = (back.next(), back.next());
    let opening = last.is_some_and(|c| is_opening_mark(c) || is_quote(c) && before.is_none_or(|b| b.is_whitespace() || is_opening_mark(b)));
    let closing = last.is_some_and(is_closing_mark) && !opening;
    Context { lang: text_lang(text), symbol: text.chars().next_back().is_some_and(|c| c.is_ascii_punctuation()) && !closing && !opening, closing, digit: text.chars().next_back().is_some_and(|c| c.is_ascii_digit()), glued: text.chars().next_back().is_some_and(|c| c.is_alphabetic()) }
}

/// An opening bracket starts a phrase in any language, as a space does
/// (`(봄`, `(qは` before); the text before it still leans the word. A quote
/// opens the same way at the start or after a space (`"생략`), and closes
/// after a word (`"s"로`).
fn is_opening_mark(c: impl Into<u32>) -> bool {
    matches!(char::from_u32(c.into()), Some('(' | '[' | '{'))
}

fn is_quote(c: impl Into<u32>) -> bool {
    matches!(char::from_u32(c.into()), Some('"' | '\''))
}

/// A mark that closes something (`f(x)`, `[1]`, `"s"`, `100%`): a Korean
/// particle may follow it directly (`100%에`).
fn is_closing_mark(c: impl Into<u32>) -> bool {
    matches!(char::from_u32(c.into()), Some(')' | ']' | '}' | '"' | '\'' | '%'))
}

fn pass() -> Response {
    Response { handled: false, commit: String::new(), preedit: None }
}

/// Uppercase letters are folded to lowercase + Shift so frontends that send
/// either form behave the same.
fn normalize(ch: u8, shift: bool) -> Option<Stroke> {
    match ch {
        b'A'..=b'Z' => Some(Stroke { ch: ch.to_ascii_lowercase(), shift: true }),
        0x21..=0x7E => Some(Stroke { ch, shift }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Lang;

    fn press(e: &mut Engine, key: Key) -> Response {
        e.key(KeyEvent::new(key))
    }

    fn type_str(e: &mut Engine, s: &str) -> Response {
        let mut last = None;
        for b in s.bytes() {
            last = Some(match b {
                b' ' => press(e, Key::Space),
                b'A'..=b'Z' => e.key(KeyEvent {
                    key: Key::Char(b.to_ascii_lowercase()),
                    shift: true,
                    modifier: false,
                }),
                _ => press(e, Key::Char(b)),
            });
        }
        last.unwrap()
    }

    fn preedit_text(r: &Response) -> String {
        r.preedit.as_ref().unwrap().segments.iter().map(|s| s.text.as_str()).collect()
    }

    fn all_candidates(r: &Response) -> Vec<String> {
        let p = r.preedit.as_ref().unwrap();
        p.segments.iter().flat_map(|s| s.candidates.iter().map(|c| c.text.clone())).collect()
    }

    // Catches Korean losing to the literal English reading of 두벌식 keys.
    #[test]
    fn dkssud_reads_as_korean_with_english_candidate() {
        let r = type_str(&mut Engine::new(), "dkssud");
        let p = r.preedit.unwrap();
        assert_eq!(p.segments.len(), 1);
        assert_eq!(p.segments[0].text, "안녕");
        assert_eq!(p.segments[0].lang, Lang::Ko);
        assert!(p.segments[0].candidates.iter().any(|c| c.text == "dkssud" && c.lang == Lang::En));
    }

    // Catches English words being split or read as Hangul/Romaji.
    #[test]
    fn hello_reads_as_english() {
        let r = type_str(&mut Engine::new(), "hello");
        let p = r.preedit.unwrap();
        assert_eq!(p.segments[0].text, "hello");
        assert_eq!(p.segments[0].lang, Lang::En);
    }

    // Catches the dictionary and jamo-next-to-digit regressions: a lone
    // jamo beside a digit (v4 -> ㅍ4, 5g -> 5ㅎ) must lose to English, while
    // 10cmwjdeh must still split as 10cm + 정도 (dictionary after-word rule).
    #[test]
    fn digit_jamo_and_dictionary_after_word() {
        let mut e = Engine::new();
        assert_eq!(preedit_text(&type_str(&mut e, "v4")), "v4");
        let mut e = Engine::new();
        // The leading digits pass through to the app (D13), so only the rest is shown.
        assert_eq!(preedit_text(&type_str(&mut e, "10cmwjdeh")), "cm정도");
    }

    // Catches Japanese readings or sample-dictionary kanji missing from candidates.
    #[test]
    fn japanese_readings_reachable() {
        let c = all_candidates(&type_str(&mut Engine::new(), "sake"));
        assert!(c.contains(&"さけ".to_string()));
        assert!(c.contains(&"酒".to_string()));
        assert!(all_candidates(&type_str(&mut Engine::new(), "kitte")).contains(&"きって".into()));
        let c = all_candidates(&type_str(&mut Engine::new(), "konnichiha"));
        assert!(c.contains(&"こんにちは".to_string()));
    }

    // Catches D9 regressions: Backspace must undo one keystroke, not a whole syllable.
    #[test]
    fn backspace_undoes_last_keystroke() {
        let mut e = Engine::new();
        type_str(&mut e, "rksk");
        let r = press(&mut e, Key::Backspace);
        assert_eq!(preedit_text(&r), "간");
        assert!(r.handled);
    }

    // Catches Backspace on the last keystroke leaving an empty window open, or D10 being handled.
    #[test]
    fn backspace_to_empty_then_idle() {
        let mut e = Engine::new();
        type_str(&mut e, "r");
        let r = press(&mut e, Key::Backspace);
        assert!(r.handled && r.preedit.is_none());
        assert!(!press(&mut e, Key::Backspace).handled);
    }

    // Catches D5 regressions: Space commits the top reading and still reaches the app.
    #[test]
    fn space_commits_and_passes_through() {
        let mut e = Engine::new();
        type_str(&mut e, "dkssud");
        let r = press(&mut e, Key::Space);
        assert_eq!(r, Response { handled: false, commit: "안녕".into(), preedit: None });
        let r = press(&mut e, Key::Space);
        assert_eq!(r, Response { handled: false, commit: String::new(), preedit: None });
    }

    // Catches a lone digit/punctuation opening a composition (user: "선행 버퍼가 없는
    // 상태로 숫자/특수문자만 입력하는 경우, 즉시 입력 처리"): it must reach the app
    // untouched, and a letter after it starts a fresh composition.
    #[test]
    fn idle_digit_and_punctuation_pass_through() {
        let mut e = Engine::new();
        // Ends in a digit: a symbol before the word would lean it English.
        for b in [b'-', b'.', b'0'] {
            let r = e.key(KeyEvent::new(Key::Char(b)));
            assert_eq!(r, Response { handled: false, commit: String::new(), preedit: None });
        }
        assert_eq!(preedit_text(&type_str(&mut e, "rk")), "가");
    }

    // Catches repeated lone jamo losing to English (user: "zzzzz 는 ㅋㅋㅋㅋㅋ 임").
    #[test]
    fn repeated_lone_jamo_win_as_korean() {
        for (keys, want) in [("zzzzz", "ㅋㅋㅋㅋㅋ"), ("gggg", "ㅎㅎㅎㅎ"), ("bb", "ㅠㅠ")] {
            let r = type_str(&mut Engine::new(), keys);
            assert_eq!(preedit_text(&r), want, "{keys}");
        }
    }

    // Regression: user typed `dz` and got `dz` instead of ㅇㅋ; only identical-jamo
    // runs scored as a token, so a mixed 초성 abbreviation lost to English.
    // `tr` (a shell command) stays English: it is not on the list.
    #[test]
    fn jamo_abbreviation_reads_as_korean() {
        for (keys, want) in [("dz", "ㅇㅋ"), ("tr", "tr")] {
            assert_eq!(preedit_text(&type_str(&mut Engine::new(), keys)), want, "{keys}");
        }
        let mut e = Engine::new();
        type_str(&mut e, "dkssud ");
        assert_eq!(preedit_text(&type_str(&mut e, "dz")), "ㅇㅋ");
        assert_eq!(press(&mut e, Key::Space).commit, "ㅇㅋ");
    }

    // Catches D13 regressions: digits/punctuation join the composition next to Hangul.
    // Starts with a letter so the digits are mid-composition, not idle.
    #[test]
    fn digits_units_and_korean_commit_together() {
        let mut e = Engine::new();
        let r = type_str(&mut e, "rk0.1mmwjdeh");
        assert_eq!(preedit_text(&r), "가0.1mm정도");
        let r = press(&mut e, Key::Space);
        assert_eq!(r.commit, "가0.1mm정도");
        assert!(!r.handled);
    }

    // Catches D8 regressions: Up/Down cycles candidates of the focused segment.
    #[test]
    fn up_down_change_selected_candidate() {
        let mut e = Engine::new();
        type_str(&mut e, "dkssud");
        let r = press(&mut e, Key::Down);
        let seg = &r.preedit.as_ref().unwrap().segments[0];
        assert_eq!(seg.selected, 1);
        assert_eq!(seg.text, seg.candidates[1].text);
        let r = press(&mut e, Key::Up);
        assert_eq!(r.preedit.unwrap().segments[0].selected, 0);
    }

    // Catches D26 regressions: Tab must cycle the focused segment Ja -> En -> Ko
    // -> Ja and Space must commit the text shown after Tab (D23).
    #[test]
    fn tab_cycles_focused_segment_language_and_space_commits_shown_text() {
        let mut e = Engine::new();
        let shown = |r: &Response| {
            let s = &r.preedit.as_ref().unwrap().segments;
            (s[0].text.clone(), s[0].lang)
        };
        let r = type_str(&mut e, "tanka");
        let start = shown(&r);
        let next = |l: Lang| match l {
            Lang::Ja => Lang::En,
            Lang::En => Lang::Ko,
            Lang::Ko => Lang::Ja,
        };
        let mut seen = vec![start.clone()];
        for _ in 0..3 {
            let r = press(&mut e, Key::Tab);
            let cur = shown(&r);
            seen.push(cur);
        }
        // Three Tabs come back to where they started, visiting every language.
        assert_eq!(seen[3], start);
        let langs: Vec<_> = seen.iter().map(|s| s.1).collect();
        assert!(langs.contains(&Lang::Ja) && langs.contains(&Lang::En) && langs.contains(&Lang::Ko), "{seen:?}");
        // Cycle order Ja -> En -> Ko -> Ja, English is the typed keys.
        for w in seen.windows(2) {
            assert_eq!(w[1].1, next(w[0].1), "{seen:?}");
        }
        let en = seen.iter().find(|s| s.1 == Lang::En).unwrap();
        assert_eq!(en.0, "tanka");
        let r = press(&mut e, Key::Tab);
        let shown_now = shown(&r);
        let r = press(&mut e, Key::Space);
        assert_eq!(r.commit, shown_now.0);
        // Idle Tab belongs to the app.
        assert!(!press(&mut e, Key::Tab).handled);
    }

    /// The built asset at the repo root; `None` (test skipped) when it was
    /// never built.
    fn real_ja_engine() -> Option<Engine> {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../nullime-ja.dict");
        let bytes = std::fs::read(path).ok()?;
        Some(Engine::with_ja_dictionary(JaAsset::from_bytes(&bytes).unwrap()))
    }

    // Catches Japanese typed by sound in Hangul (D30) staying Korean on Tab:
    // 이키마스 has no Japanese reading of its keys, so Tab had nowhere to go.
    #[test]
    fn tab_reads_hangul_sound_as_japanese() {
        let Some(mut e) = real_ja_engine() else { return };
        type_str(&mut e, "dlzlaktm");
        let r = press(&mut e, Key::Tab);
        // Ranked like typing ikimasu: いきます first, 行きます one Down away.
        assert_eq!(preedit_text(&r), "いきます", "{:?}", all_candidates(&r));
        assert!(all_candidates(&r).contains(&"行きます".to_string()));

        let Some(mut e) = real_ja_engine() else { return };
        type_str(&mut e, "gkrrysl");
        let r = press(&mut e, Key::Tab);
        assert_eq!(preedit_text(&r), "学校に", "{:?}", all_candidates(&r));
    }

    // Catches the Hanja key offering only 学校니 for 학교니 (D29 kept the
    // Hangul tail) once the tail reads as kana (D30).
    #[test]
    fn hanja_key_reads_hangul_tail_as_kana() {
        let Some(mut e) = real_ja_engine() else { return };
        type_str(&mut e, "gkrrysl");
        let r = press(&mut e, Key::Hanja);
        assert!(all_candidates(&r).contains(&"学校に".to_string()), "{:?}", all_candidates(&r));
    }

    fn strokes_of(e: &Engine) -> String {
        keys(&e.strokes)
    }

    // Catches Left/Right still hopping between segments: D8 moves the caret one
    // keystroke, expands the segment it sits in, and Up/Down follow that segment.
    #[test]
    fn left_right_move_caret_and_expand_segment() {
        let mut e = Engine::new();
        let r = type_str(&mut e, "0.1mmwjdeh");
        let p = r.preedit.unwrap();
        assert!(p.segments.len() >= 2);
        assert_eq!((p.focused, p.expanded), (p.segments.len() - 1, None));
        let converted: String = p.segments.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(p.cursor, converted.chars().count());
        let r = press(&mut e, Key::Left);
        let p = r.preedit.unwrap();
        // Caret before the last key: the last segment shows what was typed.
        assert_eq!(p.expanded, Some(p.segments.len() - 1));
        assert_eq!(p.segments.last().unwrap().text, keys(&e.strokes[e.segs.last().unwrap().start..]));
        let r = press(&mut e, Key::Down);
        let p = r.preedit.unwrap();
        assert_eq!(p.segments.last().unwrap().selected, 1);
        assert_eq!(p.segments[0].selected, 0);
        let r = press(&mut e, Key::Right);
        let p = r.preedit.unwrap();
        assert_eq!((p.expanded, p.focused), (None, p.segments.len() - 1));
    }

    // Catches the user's case: 単価さん typed where 田中さん was meant; an a
    // inserted between "tan" and "ka" must re-read as 田中 (here: any reading
    // change), with the caret after the new key and the typed order kept.
    #[test]
    fn insert_mid_composition_rereads_and_keeps_caret() {
        let mut e = Engine::new();
        type_str(&mut e, "tankasann");
        for _ in 0..6 {
            press(&mut e, Key::Left);
        }
        assert_eq!(e.caret, 3);
        let r = press(&mut e, Key::Char(b'a'));
        assert_eq!(strokes_of(&e), "tanakasann");
        assert_eq!(e.caret, 4);
        let p = r.preedit.unwrap();
        let expanded = p.expanded.unwrap();
        assert_eq!(p.segments[expanded].text.get(..4), Some("tana"));
        assert_eq!(p.cursor, 4);
        let r = press(&mut e, Key::Space);
        assert!(!r.commit.contains("tana"), "commit is converted text, not raw: {}", r.commit);
    }

    // Catches Left at the left end or Right at the right end stepping the app
    // caret instead of ending the composition.
    #[test]
    fn left_at_start_and_right_at_end_commit() {
        let mut e = Engine::new();
        type_str(&mut e, "dkssud");
        for _ in 0..6 {
            press(&mut e, Key::Left);
        }
        assert_eq!(e.caret, 0);
        let r = press(&mut e, Key::Left);
        assert_eq!(r, Response { handled: true, commit: "안녕".into(), preedit: None });
        assert!(!press(&mut e, Key::Left).handled);

        type_str(&mut e, "dkssud");
        for _ in 0..6 {
            press(&mut e, Key::Left);
        }
        let p = press(&mut e, Key::Right).preedit.unwrap();
        assert_eq!(p.cursor, 1);
        for _ in 0..5 {
            let r = press(&mut e, Key::Right);
            assert!(r.handled && r.commit.is_empty() && r.preedit.is_some());
        }
        assert_eq!(e.caret, 6);
        let r = press(&mut e, Key::Right);
        assert_eq!(r, Response { handled: true, commit: "안녕".into(), preedit: None });
        assert!(e.strokes.is_empty());
        // Idle again: Right goes to the app.
        assert!(!press(&mut e, Key::Right).handled);
    }

    // Catches Right at the end committing differently from reset(): both must
    // give the preview's text (D23).
    #[test]
    fn right_at_end_commits_like_reset() {
        for keys in ["sudo", "tokyo", "Rustfmf", "dkssud"] {
            let (mut a, mut b) = (Engine::new(), Engine::new());
            type_str(&mut a, keys);
            type_str(&mut b, keys);
            let (r, want) = (press(&mut a, Key::Right), b.reset());
            assert_eq!((r.handled, r.commit, r.preedit), (true, want.commit, None), "{keys}");
        }
    }

    // Catches the commit differing from the preview (D23): the user saw `sudo`
    // in the preview and got 녀애 (the last word re-picked as finished); `qt`
    // previewed ㅂㅅ but committed qt. Also with an Up/Down pick.
    #[test]
    fn commit_equals_preview() {
        let shown = |p: &Preedit| p.segments.iter().map(|s| s.text.as_str()).collect::<String>();
        for keys in ["sudo", "qt", "tokyo", "dkssud", "GitHubni"] {
            let mut e = Engine::new();
            let p = type_str(&mut e, keys).preedit.unwrap();
            assert_eq!(e.reset().commit, shown(&p), "{keys}");
            let mut e = Engine::new();
            let p = type_str(&mut e, keys).preedit.unwrap();
            assert_eq!(press(&mut e, Key::Space).commit, shown(&p), "{keys}");
        }
        let mut e = Engine::new();
        type_str(&mut e, "sudo");
        let p = press(&mut e, Key::Down).preedit.unwrap();
        assert_eq!(press(&mut e, Key::Right).commit, shown(&p));
    }

    // Catches D9 drift: Backspace removes the key before the caret, not the last one,
    // and is a handled no-op at the start.
    #[test]
    fn backspace_mid_removes_stroke_before_caret() {
        let mut e = Engine::new();
        type_str(&mut e, "abcdef");
        for _ in 0..3 {
            press(&mut e, Key::Left);
        }
        press(&mut e, Key::Backspace);
        assert_eq!((strokes_of(&e).as_str(), e.caret), ("abdef", 2));
        press(&mut e, Key::Left);
        press(&mut e, Key::Left);
        let r = press(&mut e, Key::Backspace);
        assert!(r.handled && r.preedit.is_some());
        assert_eq!(strokes_of(&e), "abdef");
    }

    // Catches an insert in the middle landing at the end, and pinned
    // segments surviving an edit that touches them.
    #[test]
    fn insert_mid_korean_keeps_key_order_and_unpins() {
        let mut e = Engine::new();
        type_str(&mut e, "dkssudgktpdy");
        press(&mut e, Key::Down);
        for _ in 0..3 {
            press(&mut e, Key::Left);
        }
        press(&mut e, Key::Char(b'r'));
        assert_eq!(strokes_of(&e), "dkssudgktrpdy");
        assert_eq!(e.caret, 10);
        assert!(e.segs.iter().all(|s| !s.pinned || s.end <= 3));
        let full = crate::decode::decode(&e.strokes, &e.interpreters, e.scorer.as_ref());
        let got: Vec<_> = e.segs.iter().map(|s| (s.start, s.end)).collect();
        let want: Vec<_> = full.into_iter().map(|s| (s.start, s.end)).collect();
        assert_eq!(got, want);
    }

    // Catches a pinned segment being re-read by later keystrokes, or staying pinned after Backspace enters it.
    #[test]
    fn pinned_segment_survives_typing_until_backspaced() {
        let mut e = Engine::new();
        type_str(&mut e, "dkssud");
        let picked = press(&mut e, Key::Down).preedit.unwrap().segments[0].text.clone();
        let r = type_str(&mut e, "gk");
        let p = r.preedit.unwrap();
        assert_eq!(p.segments[0].text, picked);
        assert_eq!(p.segments.last().unwrap().text, "하");
        press(&mut e, Key::Backspace);
        press(&mut e, Key::Backspace);
        let r = press(&mut e, Key::Backspace);
        let p = r.preedit.unwrap();
        assert_eq!(p.segments[0].selected, 0);
        assert_eq!(preedit_text_of(&p), "안녀");
    }

    // Catches the incremental lattice drifting from a fresh decode after edits and Backspace.
    #[test]
    fn incremental_matches_full_decode() {
        let mut e = Engine::new();
        type_str(&mut e, "0.1mmwjdehkonnichiha");
        for _ in 0..4 {
            press(&mut e, Key::Backspace);
        }
        type_str(&mut e, "sakedkssud");
        press(&mut e, Key::Backspace);
        type_str(&mut e, "Qk");
        let full = crate::decode::decode(&e.strokes, &e.interpreters, e.scorer.as_ref());
        let got: Vec<_> = e.segs.iter().map(|s| (s.start, s.end, s.candidates.clone())).collect();
        let want: Vec<_> = full.into_iter().map(|s| (s.start, s.end, s.candidates)).collect();
        assert_eq!(got, want);
    }

    // Catches a panic (host app abort) when no interpreter reads a span.
    #[test]
    fn unreadable_span_falls_back_to_literal() {
        let mut e = Engine::with_parts(
            vec![Box::new(JapaneseInterpreter { dictionary: SampleDictionary })],
            Box::new(BaselineScorer::default()),
        );
        let r = press(&mut e, Key::Char(b'k'));
        assert_eq!(preedit_text(&r), "k");
        press(&mut e, Key::Down);
        let r = press(&mut e, Key::Up);
        assert_eq!(preedit_text(&r), "k");
    }

    fn preedit_text_of(p: &Preedit) -> String {
        p.segments.iter().map(|s| s.text.as_str()).collect()
    }

    // Catches modifier/Other keys not committing the composition before passing through.
    #[test]
    fn modifier_commits() {
        let mut e = Engine::new();
        type_str(&mut e, "hello");
        let r = e.key(KeyEvent { key: Key::Char(b'c'), shift: false, modifier: true });
        assert_eq!(r, Response { handled: false, commit: "hello".into(), preedit: None });
    }

    // Catches a clean Hangul or kana prefix carving up an English word the
    // word list lacks: `Signing` came out as 냐후|in|g, `foo` as 래ㅐ, and
    // `authorized` as 며쇄걐ㄷㅇ.
    #[test]
    fn signing_stays_english() {
        for w in ["Signing", "signing", "Design", "Singing", "foo", "bar", "authorized"] {
            let p = type_str(&mut Engine::new(), w).preedit.unwrap();
            let segs: Vec<_> = p.segments.iter().map(|s| (s.text.as_str(), s.lang)).collect();
            assert_eq!(segs, [(w, Lang::En)], "{w}");
        }
    }

    // Words outside the English list read as Korean keys (`author` -> 며쇅,
    // `git` -> 햣) and an unlisted word kept its particle as letters
    // (`Kotlinfmf`), until the letter trigram scored them; a common syllable
    // then peeled off a weak English word (`http` -> ht|세) until Korean after
    // English letters was scored as a particle.
    #[test]
    fn unlisted_english_stays_english_and_splits_its_particle() {
        let e = Engine::new;
        for w in ["author", "authorization", "authorize", "optimize", "git", "npm", "vim", "rust", "cargo", "json", "http", "https", "behind", "hardly", "parking", "deadline"] {
            let p = type_str(&mut e(), w).preedit.unwrap();
            let segs: Vec<_> = p.segments.iter().map(|s| (s.text.as_str(), s.lang)).collect();
            assert_eq!(segs, [(w, Lang::En)], "{w}");
        }
        for (w, en, ko) in [("Kotlinfmf", "Kotlin", "를"), ("Pythondms", "Python", "은")] {
            let p = type_str(&mut e(), w).preedit.unwrap();
            let segs: Vec<_> = p.segments.iter().map(|s| (s.text.as_str(), s.lang)).collect();
            assert_eq!(segs, [(en, Lang::En), (ko, Lang::Ko)], "{w}");
        }
    }

    // Japanese scored a flat gain per letter minus the path cost, so any kana
    // reading of an unlisted English word beat it: `api` -> あぴ, `node` ->
    // ので, `tokyo` -> と木ょ. Real romaji must still convert. The commit is
    // the preview (D23), so `node`, which previews no|で as the start of a
    // longer word, and `tokyo` (previews と木ょ) are not listed: they commit what the
    // preview showed (known misses in mixed.tsv, to be fixed in the preview).
    #[test]
    fn romaji_nonwords_stay_english() {
        for (w, want) in [("api", "api"), ("engine", "engine"), ("watashi", "私"), ("kitte", "切手"), ("toukyou", "とうきょう")] {
            let mut e = Engine::new();
            type_str(&mut e, w);
            assert_eq!(press(&mut e, Key::Space).commit, want, "{w}");
        }
    }

    // Scoring the word being typed as if it ended at every key flipped its
    // language back and forth: `world` showed w, 재, wor, 재기, world.
    #[test]
    fn word_being_typed_keeps_its_language() {
        for (w, lang) in [("world", Lang::En), ("the", Lang::En), ("quick", Lang::En), ("dkssud", Lang::Ko), ("gksrmf", Lang::Ko)] {
            let mut e = Engine::new();
            for k in 1..=w.len() {
                let r = press(&mut e, Key::Char(w.as_bytes()[k - 1]));
                let langs: Vec<_> = r.preedit.unwrap().segments.iter().map(|s| s.lang).collect();
                if k >= 2 {
                    assert_eq!(langs, [lang], "{w} after {}", &w[..k]);
                }
            }
        }
    }

    // The sample dictionary charges a particle more than a 2-letter span
    // earns as dictionary evidence, so while a particle still paid JA_PRIOR
    // `rustno` -> rust|no and `rustha` -> 견솜.
    #[test]
    fn particle_after_english_on_sample_dictionary() {
        for (w, en, ja) in [("rustno", "rust", "の"), ("rustto", "rust", "と"), ("rustha", "rust", "は"), ("reactha", "react", "は")] {
            let p = type_str(&mut Engine::new(), w).preedit.unwrap();
            let segs: Vec<_> = p.segments.iter().map(|s| (s.text.as_str(), s.lang)).collect();
            assert_eq!(segs, [(en, Lang::En), (ja, Lang::Ja)], "{w}");
        }
    }

    // Without context every word read the same anywhere: `sudo` read 녀애
    // after English text and `go` stayed English after Korean.
    #[test]
    fn context_leans_first_word_toward_its_language() {
        let commit = |context: &str, keys: &str| {
            let mut e = Engine::new();
            e.set_context(context);
            type_str(&mut e, keys);
            press(&mut e, Key::Space).commit
        };
        assert_eq!(commit("", "sudo"), "sudo");
        assert_eq!(commit("Then use ", "sudo"), "sudo");
        assert_eq!(commit("", "go"), "go");
        assert_eq!(commit("이제 ", "go"), "해");
        // Shell commands the letter model reads as random keys.
        assert_eq!(commit("", "cmd"), "층");
        assert_eq!(commit("아파트 ", "cmd"), "층");
        assert_eq!(commit("open ", "cmd"), "cmd");
        assert_eq!(commit("then ", "rm"), "rm");
        assert_eq!(commit("then ", "rmfjsep"), "그런데");
        // The engine's own commit is context for the next word, and `explain`
        // charges the switch on the first segment.
        let mut e = Engine::new();
        type_str(&mut e, "dlwp go");
        let x = e.explain();
        let first = &x.segments[0].candidates;
        assert_eq!((first[0].text.as_str(), first[0].switch), ("해", 0.0));
        assert!(first.iter().any(|c| c.text == "go" && c.switch > 0.0));
        assert_eq!(press(&mut e, Key::Space).commit, "해");
    }

    // vim `:q` showed `:ㅂ`: the idle `:` went to the app and the next letters
    // began a composition with no English lean. A symbol before the word
    // attaches it (`:wq`, `./configure`); a space or digit detaches it.
    #[test]
    fn word_after_ascii_symbol_leans_english() {
        for (before, keys, shown) in [(":", "q", "q"), (":", "wq", "wq"), ("", "dkssud", "안녕")] {
            let mut e = Engine::new();
            for b in before.bytes() {
                assert!(!press(&mut e, Key::Char(b)).handled, "idle punctuation goes to the app (D13)");
            }
            assert_eq!(preedit_text(&type_str(&mut e, keys)), shown, "{before}{keys}");
        }
        let mut e = Engine::new();
        type_str(&mut e, ":");
        assert_eq!(preedit_text(&press(&mut e, Key::Char(b'q'))), "q");
        let mut e = Engine::new();
        e.set_context("vim ./");
        assert_eq!(preedit_text(&type_str(&mut e, "wq")), "wq");
        // Space and digits detach the word from the symbol.
        // (After a digit a lone-jamo reading is also JAMO_DIGIT-penalised, so
        // the digit case uses a real word instead of the jamo-only `wq`.)
        for (before, keys, shown) in [(": ", "wq", "ㅈㅂ"), (":1", "dkssud", "안녕")] {
            let mut e = Engine::new();
            for b in before.bytes() {
                press(&mut e, if b == b' ' { Key::Space } else { Key::Char(b) });
            }
            assert_eq!(preedit_text(&type_str(&mut e, keys)), shown, "{before:?}");
        }
        // The engine's own commit of a word ending in a symbol counts, until a space.
        let mut e = Engine::new();
        type_str(&mut e, "dkssud)");
        press(&mut e, Key::Space);
        assert_eq!(preedit_text(&type_str(&mut e, "wq")), "ㅈㅂ");
    }

    // `)fh` stayed English: the idle `)` made the next word a symbol-bound
    // one. After a closing mark a registered particle reads Korean (`f(x)로`);
    // English and Japanese words keep their reading.
    #[test]
    fn particle_after_closing_mark_reads_korean() {
        for (before, keys, shown) in [(")", "fh", "로"), ("]", "fh", "로"), ("\"", "fh", "로"), (")", "for", "for"), (")", "the", "the"), (":", "fh", "fh")] {
            let mut e = Engine::new();
            for b in before.bytes() {
                press(&mut e, Key::Char(b));
            }
            assert_eq!(preedit_text(&type_str(&mut e, keys)), shown, "{before}{keys}");
        }
        let mut e = Engine::new();
        e.set_context("f(x)");
        assert_eq!(preedit_text(&type_str(&mut e, "fh")), "로");
    }

    // User typed 코드 (`zhem`) after English text and got `zhem`: the context
    // lean toward English charged the Korean reading 3.0, so English won by 1.14.
    // Keys that are no believable English word (`zhem`) skip the lean; known
    // words (`sudo`, `npm`) keep it.
    #[test]
    fn english_context_keeps_unbelievable_english_korean() {
        for before in ["the ", "source ", "vs ", "this is "] {
            let mut e = Engine::new();
            e.set_context(before);
            assert_eq!(preedit_text(&type_str(&mut e, "zhem")), "코드", "{before:?}");
        }
        for (before, keys) in [("use ", "sudo"), ("run ", "npm")] {
            let mut e = Engine::new();
            e.set_context(before);
            assert_eq!(preedit_text(&type_str(&mut e, keys)), keys, "{before:?}");
        }
    }

    // User typed 어려운 (`djfudns`) and sometimes got 어려dns: the editor ended
    // the composition after 어려, and the new one read `dns` as the registered
    // developer term. Keys glued to a letter continue that word, so the
    // whole-word pick does not apply; after a space `dns` stays English.
    // 마이그레이션 came out 마이그레이tus the same way: the first span pays the
    // mid-word switch, not the lighter context one.
    #[test]
    fn keys_glued_to_a_word_continue_it() {
        for (before, keys, shown) in [("어려", "dns", "운"), ("마이그레이", "tus", "션"), ("API", "rk", "가"), ("kube", "ctl", "ctl")] {
            let mut e = Engine::new();
            e.set_context(before);
            assert_eq!(preedit_text(&type_str(&mut e, keys)), shown, "{before}{keys}");
        }
        let mut e = Engine::new();
        e.set_context("the ");
        assert_eq!(preedit_text(&type_str(&mut e, "dns")), "dns");
    }

    // User typed `slf4j` and got 닐4ㅓ: the letters around the digit split from
    // it and `slf` read as Korean, then the commit re-read `j` as ㅓ. A digit
    // run with a letter on each side is one identifier (`3cmd` stays 3층, see mixed.tsv).
    #[test]
    fn identifier_with_digit_stays_english() {
        for w in ["slf4j", "log4j", "k8s", "i18n"] {
            let mut e = Engine::new();
            assert_eq!(preedit_text(&type_str(&mut e, w)), w, "shown {w}");
            assert_eq!(press(&mut e, Key::Space).commit, w, "committed {w}");
        }
    }

    // User typed `v4로` (v4fh) and got `v4fh`: the cut after the digit paid the
    // identifier charge even for a particle. A 조사 after a letter+digit token is
    // the same switch as after a word (`Rust를`); `slf4j` still stays English.
    #[test]
    fn particle_after_identifier_with_digit() {
        for (keys, shown) in [("v4fh", "v4로"), ("ec2fh", "ec2로"), ("s3dp", "s3에"), ("v4rk", "v4가"), ("k8sfmf", "k8s를"), ("slf4jfmf", "slf4j를"), ("slf4j", "slf4j"), ("k8s", "k8s")] {
            let mut e = Engine::new();
            assert_eq!(preedit_text(&type_str(&mut e, keys)), shown, "shown {keys}");
        }
    }

    // User typed `애초에` (dochdp) and got `doch에`: an unknown English-looking run
    // is no word, so the particle after it is not cheap. Known words (git, api)
    // and Shift/digit runs keep `X에`.
    #[test]
    fn korean_noun_beats_unknown_english_before_particle() {
        for (keys, shown) in [("dochdp", "애초에"), ("chrhksms", "초과는"), ("gitdp", "git에"), ("apidp", "api에"), ("jsondp", "json에"), ("Rustfmf", "Rust를")] {
            let mut e = Engine::new();
            assert_eq!(preedit_text(&type_str(&mut e, keys)), shown, "shown {keys}");
        }
    }

    // User typed `SNS` and got 눈: Shift on s and n types the same jamo as without
    // it, so a Shifted letter outside q w e r t o p marks a non-Korean word.
    // Shifted q w e r t o p are real jamo (ㅃ ㅉ ㄸ ㄲ ㅆ) and stay Korean.
    #[test]
    fn shifted_letters_without_shift_jamo_are_not_korean() {
        for (keys, shown) in [("SNS", "SNS"), ("SNSdp", "SNS에"), ("API", "API"), ("URLdmf", "URL을"), ("iOS", "iOS"), ("dkTek", "았다"), ("Qkffl", "빨리")] {
            let mut e = Engine::new();
            assert_eq!(preedit_text(&type_str(&mut e, keys)), shown, "shown {keys}");
        }
    }

    // User typed `nextjs` and got nex선: the trigram charges the `js` tail 7.9, so
    // `nex|선` (-9.23) beat the whole word (-10.08 with the segment penalty) and
    // 선 passed as a particle. Listed `<stem>js` names are English; `anejs`
    // (무던) is not on the list and stays Korean.
    #[test]
    fn js_framework_names_stay_english() {
        for w in ["nextjs", "nodejs", "reactjs", "vuejs", "threejs", "nestjs"] {
            let mut e = Engine::new();
            assert_eq!(preedit_text(&type_str(&mut e, w)), w, "shown {w}");
            assert_eq!(press(&mut e, Key::Space).commit, w, "committed {w}");
        }
        assert_eq!(preedit_text(&type_str(&mut Engine::new(), "anejs")), "무던");
    }

    // The web testbed shows `explain` as the reason for a reading and exports
    // its `keys` as a mixed.tsv input, so both must match what the decoder did
    // and what was typed.

    // User typed `얘기야` (dOrldi) and the preview flickered: `dO` and `dOr` showed
    // as English, then `dOrl` turned Korean again. A capital after one lowercase
    // letter is not English camelCase (`iPhone` and `macOS` still are), so every
    // prefix stays Korean.
    #[test]
    fn shifted_prefix_of_korean_word_does_not_flicker_to_english() {
        let mut e = Engine::new();
        for (k, want) in "dOrldi".chars().zip(["ㅇ", "얘", "얙", "얘기", "얘깅", "얘기야"]) {
            assert_eq!(preedit_text(&type_str(&mut e, &k.to_string())), want, "after {k}");
        }
        for w in ["iPhone", "macOS", "GitHub", "getElementById", "JavaScript"] {
            assert_eq!(preedit_text(&type_str(&mut Engine::new(), w)), w);
        }
    }

    #[test]
    fn explain_matches_the_decoder() {
        for w in ["Rustfmf", "rustno", "Signing", "konnichiha", "rk0.1mmwjdeh", "dkssudgktpdy", "Qk", "oteleh"] {
            let mut e = Engine::new();
            let p = type_str(&mut e, w).preedit.unwrap();
            let x = e.explain();
            assert_eq!(x.keys, w);
            assert_eq!(x.segments.iter().map(|s| s.keys.as_str()).collect::<String>(), w);
            assert_eq!(x.segments.len(), p.segments.len(), "{w}");
            for (seg, shown) in x.segments.iter().zip(&p.segments) {
                let texts: Vec<_> = seg.candidates.iter().map(|c| c.text.as_str()).collect();
                let shown: Vec<_> = shown.candidates.iter().map(|c| c.text.as_str()).collect();
                assert_eq!(texts, shown, "{w}");
                for c in &seg.candidates {
                    let sum: f32 = c.terms.iter().map(|t| t.value).sum();
                    assert!((sum - c.score).abs() < 1e-4, "{w} {}: terms {sum} != score {}", c.text, c.score);
                }
            }
            // The last segment's reading beats every other language's best
            // reading of the same span after the same previous segment.
            let last = &x.segments.last().unwrap().candidates;
            for other in last.iter().skip(1).filter(|c| c.lang != last[0].lang) {
                assert!(last[0].net >= other.net, "{w}: {} ({}) < {} ({})", last[0].text, last[0].net, other.text, other.net);
            }
        }
        // `Rust|를`: the boundary cuts a word, and 를 is re-scored as a particle.
        let mut e = Engine::new();
        type_str(&mut e, "Rustfmf");
        let x = e.explain();
        assert!(x.segments[1].candidates[0].switch < 0.0);
        assert_eq!(x.segments[0].candidates[0].switch, 0.0);
    }

    // Catches the user typing 롱 (fhd) and seeing 로ㅇ: two Korean spans must
    // read like the joined keys, so the 받침 joins the syllable before it.
    #[test]
    fn ko_spans_join_final_consonant() {
        for (keys, want) in [("fhd", "롱"), ("rkd", "강"), ("gksfhd", "한롱"), ("fhdfhd", "롱롱"), ("dlfhd", "이롱")] {
            let r = type_str(&mut Engine::new(), keys);
            assert_eq!(preedit_text(&r), want, "{keys}");
            let p = r.preedit.unwrap();
            assert_eq!(p.segments.len(), 1, "{keys}");
            assert_eq!(crate::hangul::compose(&crate::hangul::strokes(keys)), want);
        }
    }
}
