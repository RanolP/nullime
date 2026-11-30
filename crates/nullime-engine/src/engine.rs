//! Per-key state machine (docs/architecture.md "키별 동작").

use crate::decode::{self, Lattice};
use crate::english::EnglishInterpreter;
use crate::hangul::HangulInterpreter;
use crate::ja_asset::JaAsset;
use crate::kanji::{Connection, Dictionary, SampleDictionary};
use crate::romaji::JapaneseInterpreter;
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
}

pub struct Engine {
    /// Every composing keystroke so far; Backspace pops one (D9).
    strokes: Vec<Stroke>,
    segs: Vec<Seg>,
    focused: usize,
    /// DP over `strokes[lattice_from..]`, the part after the last pinned
    /// segment; kept across keys so a keystroke only decodes the spans that
    /// end at it.
    lattice: Lattice,
    lattice_from: usize,
    interpreters: Vec<Box<dyn Interpreter>>,
    scorer: Box<dyn Scorer>,
    /// Language of the text before the cursor (`set_context`); the next
    /// composition starts its lattice with it.
    context: Option<Lang>,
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
        Engine::with_ja_model(asset)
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
            focused: 0,
            lattice: Lattice::default(),
            lattice_from: 0,
            interpreters,
            scorer,
            context: None,
        }
    }

    /// Tells the engine the text before the cursor, so the first word of the
    /// next composition leans toward its language: `cmd` reads 층 after
    /// Korean text and stays `cmd` after English. Only the language of its
    /// last letter counts. The engine follows its own commits, so call it
    /// when the cursor moves or the app's text changes; a composition in
    /// progress keeps the context it started with.
    pub fn set_context(&mut self, before_cursor: &str) {
        self.context = text_lang(before_cursor);
    }

    pub fn key(&mut self, ev: KeyEvent) -> Response {
        if ev.modifier {
            return self.finish();
        }
        let composing = !self.strokes.is_empty();
        match ev.key {
            Key::Char(ch) => match normalize(ch, ev.shift) {
                Some(stroke) => {
                    self.strokes.push(stroke);
                    self.redecode(true);
                    self.composing_response()
                }
                None => self.finish(),
            },
            Key::Space | Key::Enter | Key::Other => self.finish(),
            _ if !composing => pass(),
            Key::Backspace => {
                self.strokes.pop();
                let len = self.strokes.len();
                self.segs.retain(|s| s.end <= len);
                self.lattice.truncate(len.saturating_sub(self.lattice_from));
                if len == 0 {
                    self.focused = 0;
                    return Response { handled: true, commit: String::new(), preedit: None };
                }
                self.redecode(true);
                self.composing_response()
            }
            Key::Left => {
                self.focused = self.focused.saturating_sub(1);
                self.composing_response()
            }
            Key::Right => {
                self.focused = (self.focused + 1).min(self.segs.len() - 1);
                self.composing_response()
            }
            Key::Up | Key::Down => {
                let seg = &mut self.segs[self.focused];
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
                let context = if k == 0 { self.lattice.context } else { None };
                let open = !seg.pinned && seg.end == self.strokes.len();
                let candidates = seg
                    .candidates
                    .iter()
                    .map(|c| {
                        let (_, score, rank) =
                            scored.iter().find(|s| s.0.text == c.text).expect("segment candidates come from this span");
                        let terms = match rank {
                            Some(rank) => scorer.explain(strokes, c, *rank),
                            None => vec![Term { name: "unread", value: *score }],
                        };
                        let switch = match (prev, context) {
                            (Some(p), _) => scorer.mid_word_switch_penalty(p, strokes, c),
                            (None, Some(ctx)) => scorer.context_switch_penalty(ctx, c),
                            (None, None) => 0.0,
                        };
                        let unfinished = if open { scorer.unfinished_bonus(strokes, c) } else { 0.0 };
                        CandidateExplanation {
                            text: c.text.clone(),
                            lang: c.lang,
                            score: *score,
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
        // The word is done now, so the last segment is read as a finished
        // word; while typing it was read as one that may go on.
        if self.segs.last().is_some_and(|s| !s.pinned) {
            self.redecode(false);
        }
        let commit: String = self.segments().iter().map(|s| s.text.as_str()).collect();
        self.context = text_lang(&commit).or(self.context);
        self.strokes.clear();
        self.segs.clear();
        self.focused = 0;
        self.lattice = Lattice::default();
        self.lattice_from = 0;
        Response { handled: false, commit, preedit: None }
    }

    /// Re-reads everything after the last pinned segment, the last segment as
    /// a word still being typed when `unfinished` (`Lattice::spans`).
    fn redecode(&mut self, unfinished: bool) {
        let keep = self.segs.iter().rposition(|s| s.pinned).map_or(0, |i| i + 1);
        self.segs.truncate(keep);
        let from = self.segs.last().map_or(0, |s| s.end);
        // A new composition starts its lattice from the context it begins in.
        if from != self.lattice_from || self.lattice.is_empty() {
            self.lattice = Lattice::new(if from == 0 { self.context } else { None });
            self.lattice_from = from;
        }
        let tail = &self.strokes[from..];
        self.lattice.truncate(self.lattice.len().min(tail.len()));
        self.lattice.extend(tail, &self.interpreters, self.scorer.as_ref());
        let spans = self.lattice.spans(unfinished);
        self.segs.extend(spans.into_iter().map(|span| Seg {
            start: from + span.start,
            end: from + span.end,
            candidates: span.candidates,
            selected: 0,
            pinned: false,
        }));
        self.focused = self.segs.len().saturating_sub(1);
    }

    fn segments(&self) -> Vec<Segment> {
        self.segs
            .iter()
            .map(|s| {
                let top = &s.candidates[s.selected];
                Segment {
                    text: top.text.clone(),
                    lang: top.lang,
                    candidates: s.candidates.clone(),
                    selected: s.selected,
                }
            })
            .collect()
    }

    fn composing_response(&self) -> Response {
        debug_assert!(self.segs.iter().all(|s| s.start < s.end));
        Response {
            handled: true,
            commit: String::new(),
            preedit: Some(Preedit { segments: self.segments(), focused: self.focused }),
        }
    }
}

fn keys(strokes: &[Stroke]) -> String {
    strokes.iter().map(|s| if s.shift { s.ch.to_ascii_uppercase() } else { s.ch } as char).collect()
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

    // Catches D13 regressions: digits/punctuation join the composition next to Hangul.
    #[test]
    fn digits_units_and_korean_commit_together() {
        let mut e = Engine::new();
        let r = type_str(&mut e, "0.1mmwjdeh");
        assert_eq!(preedit_text(&r), "0.1mm정도");
        let r = press(&mut e, Key::Space);
        assert_eq!(r.commit, "0.1mm정도");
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

    // Catches D8 regressions: Left/Right moves focus across segments and Up/Down follows it.
    #[test]
    fn left_right_move_focus() {
        let mut e = Engine::new();
        let r = type_str(&mut e, "0.1mmwjdeh");
        assert!(r.preedit.as_ref().unwrap().segments.len() >= 2);
        assert_eq!(r.preedit.unwrap().focused, 1);
        let r = press(&mut e, Key::Left);
        assert_eq!(r.preedit.as_ref().unwrap().focused, 0);
        let r = press(&mut e, Key::Down);
        let p = r.preedit.unwrap();
        assert_eq!(p.segments[0].selected, 1);
        assert_eq!(p.segments[1].selected, 0);
        let r = press(&mut e, Key::Right);
        assert_eq!(r.preedit.unwrap().focused, 1);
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
    // ので, `tokyo` -> と木ょ. Real romaji must still convert. Checks the
    // commit: while typing, `node` may still show no|で, as the start of a
    // longer word.
    #[test]
    fn romaji_nonwords_stay_english() {
        for (w, want) in [("api", "api"), ("node", "node"), ("tokyo", "tokyo"), ("engine", "engine"), ("watashi", "私"), ("kitte", "切手"), ("toukyou", "とうきょう")] {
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

    // Without context every word read the same anywhere: `sudo` became 녀애
    // after English text and `go` stayed English after Korean.
    #[test]
    fn context_leans_first_word_toward_its_language() {
        let commit = |context: &str, keys: &str| {
            let mut e = Engine::new();
            e.set_context(context);
            type_str(&mut e, keys);
            press(&mut e, Key::Space).commit
        };
        assert_eq!(commit("", "sudo"), "녀애");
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

    // The web testbed shows `explain` as the reason for a reading and exports
    // its `keys` as a mixed.tsv input, so both must match what the decoder did
    // and what was typed.
    #[test]
    fn explain_matches_the_decoder() {
        for w in ["Rustfmf", "rustno", "Signing", "konnichiha", "0.1mmwjdeh", "dkssudgktpdy", "Qk"] {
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
}
