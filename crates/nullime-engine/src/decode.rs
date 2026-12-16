//! Lattice decoding: split the keystrokes into spans and pick the best-scoring
//! path, where every span is read in whichever language scores best.

use crate::english::EnglishInterpreter;
use crate::scorer::Scorer;
use crate::{Candidate, Interpreter, Lang, Stroke};

/// Longest span one segment may cover. Bounds decoding to O(n * MAX_SPAN)
/// spans; longer input simply becomes several segments.
pub const MAX_SPAN: usize = 32;

/// Score of the literal fallback per stroke, for spans no interpreter reads.
/// Low enough that any real reading wins.
const FALLBACK_PER_STROKE: f32 = -10.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    /// Stroke range relative to the slice given to `decode`.
    pub start: usize,
    pub end: usize,
    /// Every language's candidates for this span: the path's reading first, the rest best first; never empty.
    pub candidates: Vec<Candidate>,
}

/// All candidates for one span with their score and their rank in their
/// interpreter's output (`None` for the literal fallback), best first, duplicates (same text) keeping the higher
/// score. Never empty: when no interpreter reads the span, the keys as typed
/// come back as a low-scoring literal.
pub fn candidates(
    strokes: &[Stroke],
    interpreters: &[Box<dyn Interpreter>],
    scorer: &dyn Scorer,
) -> Vec<(Candidate, f32, Option<usize>)> {
    let mut scored: Vec<(Candidate, f32, Option<usize>)> = interpreters
        .iter()
        .flat_map(|interp| {
            interp
                .interpret(strokes)
                .into_iter()
                .enumerate()
                .map(|(rank, c)| {
                    let s = scorer.score(strokes, &c, rank);
                    (c, s, Some(rank))
                })
        })
        .collect();
    if scored.is_empty() {
        let literal = EnglishInterpreter.interpret(strokes).remove(0);
        return vec![(literal, FALLBACK_PER_STROKE * strokes.len() as f32, None)];
    }
    // Stable, so ties keep interpreter order.
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut out: Vec<(Candidate, f32, Option<usize>)> = Vec::with_capacity(scored.len());
    for (c, s, r) in scored {
        if !out.iter().any(|(o, _, _)| o.text == c.text) {
            out.push((c, s, r));
        }
    }
    out
}

/// Best path ending at one stroke position whose last span reads as `lang`.
struct Node {
    best: f32,
    /// Start of the last span on that path, and that span's candidates with
    /// the one this path reads first.
    start: usize,
    candidates: Vec<Candidate>,
    /// Language of the last span; `None` only for the empty path at 0.
    lang: Option<Lang>,
    /// `lang` of the node at `start` this path came from.
    prev: Option<Lang>,
    /// `best` was lifted over every other reading for a registered word,
    /// which already covers any switch into it.
    forced: bool,
}

/// Incremental DP over a growing stroke sequence. The best path to position
/// `j` depends only on `strokes[..j]`, so appending a stroke computes one new
/// position (at most `MAX_SPAN` spans) and Backspace just drops the last one.
/// Each position keeps the best path per last-span language, because the
/// cost of the next span depends on the language it switches from.
pub struct Lattice {
    /// The text before the first stroke (`Engine::set_context`); the first
    /// span pays `context_switch` against it.
    pub context: Context,
    /// `nodes[j]` holds the best paths covering `strokes[..j]`, at most one
    /// per language; `nodes[0]` is the empty path.
    nodes: Vec<Vec<Node>>,
    /// `open[j]` is the same with the last span scored as a word still being
    /// typed (`Scorer::unfinished_bonus`); only the last position's is read,
    /// and its paths continue through `nodes`.
    open: Vec<Vec<Node>>,
}

/// What the text before the cursor says about the next word.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Context {
    /// Language of its last letter.
    pub lang: Option<Lang>,
    /// It ends in ASCII punctuation, so the next word is attached to a symbol
    /// (vim `:wq`, `./configure`); `lang` is then beside the point.
    pub symbol: bool,
    /// It ends in a closing mark (`)`, `]`, `}`, a quote): the next word may
    /// be a particle bound to what the mark closes (`f(x)로`). `symbol` is
    /// false then, and only a Korean reading is treated differently.
    pub closing: bool,
    /// It ends in a digit: a Korean reading of the next word must not open
    /// with a lone jamo (`5g` stays English).
    pub digit: bool,
    /// It ends in a letter with nothing after it: the app took the word
    /// under way (an editor ended the composition, `어려|dns`), so the next
    /// keys continue that word rather than start one.
    pub glued: bool,
}

impl Context {
    /// What a composition's first span `next` pays for starting here.
    pub fn switch(self, scorer: &dyn Scorer, span: &[Stroke], next: &Candidate) -> f32 {
        let digit = if self.digit && next.lang == Lang::Ko && next.text.chars().next().is_some_and(|c| ('\u{3131}'..='\u{3163}').contains(&c)) {
            scorer.jamo_digit_penalty()
        } else {
            0.0
        };
        digit
            + if self.closing {
                scorer.closing_switch_penalty(next)
            } else if self.symbol {
                scorer.symbol_switch_penalty(next)
            } else if self.glued {
                // The first span continues the word before the cursor
                // (`마이그레이|tus` for 션), so it switches mid-word.
                self.lang.filter(|&c| c != next.lang).map_or(0.0, |c| scorer.mid_word_switch_penalty(c, span, next))
            } else {
                self.lang.map_or(0.0, |c| scorer.context_switch_after(c, span, next))
            }
    }
}

impl Default for Lattice {
    fn default() -> Self {
        Lattice::new(Context::default())
    }
}

/// Keeps `node` in `best` if it beats the path there with the same last-span
/// language.
fn keep_best(best: &mut Vec<Node>, node: Node) {
    match best.iter().position(|n| n.lang == node.lang) {
        Some(k) if node.best > best[k].best => best[k] = node,
        Some(_) => {}
        None => best.push(node),
    }
}

/// True when a span starting at `at` would cut a run of letters, i.e. split
/// what is typed as one word, or cut an identifier with digits in its middle
/// (`slf4j`, `k8s`: letters on both sides of a digit run, see `in_identifier`).
pub fn mid_word(strokes: &[Stroke], at: usize) -> bool {
    if at == 0 {
        return false;
    }
    let (a, b) = (strokes[at - 1].ch, strokes[at].ch);
    // A joiner between letters makes one token: a compound word (`kube-proxy`),
    // a file name or member (`sqlc.yaml`, `process.env`), a name (`user_id`),
    // a path (`src/main`).
    // The cut may fall on either side of the joiner: `env|_config` read 둪_config.
    let joiner = |c: u8| matches!(c, b'-' | b'.' | b'_' | b'/');
    let joined = joiner(a) && b.is_ascii_alphabetic() && at >= 2 && strokes[at - 2].ch.is_ascii_alphabetic();
    let joining = joiner(b) && a.is_ascii_alphabetic() && strokes.get(at + 1).is_some_and(|s| s.ch.is_ascii_alphabetic());
    (a.is_ascii_lowercase() && b.is_ascii_lowercase()) || joined || joining || identifier_boundary(strokes, at)
}

/// Start of the run of letters and digits that ends just before `at`.
pub fn run_start(strokes: &[Stroke], at: usize) -> usize {
    strokes[..at].iter().rposition(|s| !s.ch.is_ascii_alphanumeric()).map_or(0, |i| i + 1)
}

/// True when two Korean spans `strokes[a..b]`, `strokes[b..c]` may sit side by
/// side: the cut falls on a syllable boundary of the joined keys, so composing
/// the whole gives the same text as composing the halves (`롱` is not
/// `로` + `ㅇ`; the 받침 joins the syllable before it).
pub fn ko_join(strokes: &[Stroke], a: usize, b: usize, c: usize) -> bool {
    use crate::hangul::compose;
    let mut left = compose(&strokes[a..b]);
    left.push_str(&compose(&strokes[b..c]));
    left == compose(&strokes[a..c])
}

/// True when the boundary at `at` cuts an identifier with a digit inside, or
/// an all-caps acronym (`acronym_boundary`).
pub fn identifier_boundary(strokes: &[Stroke], at: usize) -> bool {
    at > 0
        && ((strokes[at - 1].ch.is_ascii_alphanumeric() && strokes[at].ch.is_ascii_alphanumeric() && in_identifier(strokes, at))
            || acronym_boundary(strokes, at))
}

/// True when the Korean reading `text` of `strokes[start..end]` leaves a lone
/// jamo directly next to a digit, inside the text or at either edge of the
/// span (`ㅍ4`, `5ㅎ`): `v4`, `5g` are English.
pub fn jamo_digit(strokes: &[Stroke], start: usize, end: usize, text: &str) -> bool {
    let jamo = |c: char| ('\u{3131}'..='\u{3163}').contains(&c);
    let cs: Vec<char> = text.chars().collect();
    let (Some(&first), Some(&last)) = (cs.first(), cs.last()) else { return false };
    (jamo(first) && start > 0 && strokes[start - 1].ch.is_ascii_digit())
        || (jamo(last) && end < strokes.len() && strokes[end].ch.is_ascii_digit())
        || cs.windows(2).any(|w| (jamo(w[0]) && w[1].is_ascii_digit()) || (w[0].is_ascii_digit() && jamo(w[1])))
}

/// A letter key whose 두벌식 Shift jamo is its plain jamo (all but q w e r t o p).
pub fn has_no_shifted_jamo(ch: u8) -> bool {
    ch.is_ascii_lowercase() && !matches!(ch, b'q' | b'w' | b'e' | b'r' | b't' | b'o' | b'p')
}

/// Stroke `i` was typed with Shift on a key with no shifted jamo for its own
/// sake, not as Shift still held from the double consonant before it: `RJ`
/// is 꺼 typed with a slow Shift release, a vowel right after ㄲ ㄸ ㅃ ㅆ ㅉ.
/// A consonant after one stays deliberate (`QA`).
pub fn foreign_shift(strokes: &[Stroke], i: usize) -> bool {
    let s = strokes[i];
    let vowel = matches!(s.ch, b'y' | b'u' | b'i' | b'h' | b'j' | b'k' | b'l' | b'b' | b'n' | b'm');
    let held = i > 0 && strokes[i - 1].shift && matches!(strokes[i - 1].ch, b'q' | b'w' | b'e' | b'r' | b't');
    s.shift && has_no_shifted_jamo(s.ch) && !(vowel && held)
}

/// True when the boundary at `at` falls inside a run of two or more letters
/// typed with Shift in which some key has no shifted jamo: `SNS`, `TTS`, `QA`
/// are acronyms, while `TT` (ㅆㅆ) is not, and a Korean reading must not take
/// `TT` of `TTS` for itself.
pub fn acronym_boundary(strokes: &[Stroke], at: usize) -> bool {
    let caps = |i: usize| strokes[i].shift && strokes[i].ch.is_ascii_lowercase();
    if at == 0 || at >= strokes.len() || !caps(at - 1) || !caps(at) {
        return false;
    }
    let (mut lo, mut hi) = (at - 1, at + 1);
    while lo > 0 && caps(lo - 1) {
        lo -= 1;
    }
    while hi < strokes.len() && caps(hi) {
        hi += 1;
    }
    (lo..hi).any(|i| foreign_shift(strokes, i))
}

/// True when the strokes hold a digit run with a lowercase letter directly
/// before and after it.
pub fn identifier_inside(strokes: &[Stroke]) -> bool {
    (1..strokes.len()).any(|at| strokes[at - 1].ch.is_ascii_lowercase() && strokes[at].ch.is_ascii_digit() && in_identifier(strokes, at))
}

/// True when the boundary at `at` touches a digit run with a lowercase letter
/// directly before and after it. `3cmd` (digit first) and `0.1mm` (a dot
/// before the digit) are not, so a number followed by a word still splits.
fn in_identifier(strokes: &[Stroke], at: usize) -> bool {
    let digit = |i: usize| strokes[i].ch.is_ascii_digit();
    if !digit(at - 1) && !digit(at) {
        return false;
    }
    let mut lo = if digit(at) { at } else { at - 1 };
    while lo > 0 && digit(lo - 1) {
        lo -= 1;
    }
    let mut hi = lo;
    while hi < strokes.len() && digit(hi) {
        hi += 1;
    }
    lo > 0 && hi < strokes.len() && strokes[lo - 1].ch.is_ascii_lowercase() && strokes[hi].ch.is_ascii_lowercase()
}

impl Lattice {
    pub fn new(context: Context) -> Self {
        let empty = || Node { best: 0.0, start: 0, candidates: Vec::new(), lang: None, prev: None, forced: false };
        Lattice { context, nodes: vec![vec![empty()]], open: vec![vec![empty()]] }
    }

    /// Number of strokes covered.
    pub fn len(&self) -> usize {
        self.nodes.len() - 1
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn truncate(&mut self, len: usize) {
        self.nodes.truncate(len + 1);
        self.open.truncate(len + 1);
    }

    /// Extends the lattice to cover all of `strokes`, whose first `self.len()`
    /// strokes must be the ones already covered.
    pub fn extend(
        &mut self,
        strokes: &[Stroke],
        interpreters: &[Box<dyn Interpreter>],
        scorer: &dyn Scorer,
    ) {
        for end in self.len() + 1..=strokes.len() {
            let (mut best, mut open): (Vec<Node>, Vec<Node>) = (Vec::new(), Vec::new());
            // The whole run typed so far, when it is a listed English word.
            let run0 = run_start(strokes, end);
            let run_text = String::from_utf8_lossy(&strokes[run0..end].iter().map(|s| s.ch).collect::<Vec<u8>>()).into_owned();
            let word_start = run0 > 0 || !self.context.glued;
            let letter_run = word_start && end - run0 >= 2 && strokes[run0..end].iter().all(|s| s.ch.is_ascii_lowercase());
            let lower_run = letter_run && strokes[run0..end].iter().all(|s| !s.shift);
            // A registered word beats any other reading; a known one only a jamo-only path.
            let registered = lower_run && scorer.registered_word(&run_text);
            let whole_word = lower_run && (registered || scorer.known_word(&run_text));
            // Best path reading that word whole: (total, unfinished, span candidates, prev lang).
            let mut whole: Option<(f32, f32, Vec<Candidate>, Option<Lang>)> = None;
            for start in end.saturating_sub(MAX_SPAN)..end {
                let span = &strokes[start..end];
                let cands = candidates(span, interpreters, scorer);
                let mid = mid_word(strokes, start);
                let ident = identifier_boundary(strokes, start);
                for (i, (cand, score, _)) in cands.iter().enumerate() {
                    // Only each language's best candidate can start a best path.
                    if cands[..i].iter().any(|(c, _, _)| c.lang == cand.lang) {
                        continue;
                    }
                    let unfinished = scorer.unfinished_bonus(span, cand);
                    let digit = if cand.lang == Lang::Ko && jamo_digit(strokes, start, end, &cand.text) { scorer.jamo_digit_penalty() } else { 0.0 };
                    for prev in &self.nodes[start] {
                        // A lone key cannot be English right after Korean it could
                        // have completed (`v4로|d` for `v4롱`): Korean text was typed.
                        let tail = cand.lang == Lang::En && mid && end - start == 1 && !strokes[start].shift;
                        if prev.lang == Some(Lang::Ko) && (cand.lang == Lang::Ko || tail) && !ko_join(strokes, prev.start, start, end) {
                            continue;
                        }
                        let switch = match prev.lang {
                            Some(p) if ident => scorer.identifier_switch_penalty(p, span, cand),
                            Some(p) if mid => {
                                let run0 = run_start(strokes, start);
                                if self.shown_english(run0, start) {
                                    scorer.shown_word_switch(p, &strokes[run0..start], span, cand)
                                } else {
                                    scorer.mid_word_switch_after(p, &strokes[run0..start], span, cand)
                                }
                            }
                            Some(_) => 0.0,
                            None => self.context.switch(scorer, span, cand),
                        };
                        // A Korean word glued after an English word's 조사 is still
                        // glued to that word, so it pays what it would right after
                        // it: else `db|의|미하게` beat 유의미하게 on db's forced lead.
                        // An ending goes on (`slop|해|짐`), so only a 조사 ends it.
                        let after_particle = prev.candidates.first().is_some_and(|c| crate::lm::ko_particle(&c.text).is_some());
                        let switch = if mid && !ident && after_particle && prev.lang == Some(Lang::Ko) && prev.prev == Some(Lang::En) && cand.lang == Lang::Ko && mid_word(strokes, prev.start) {
                            switch.max(scorer.mid_word_switch_penalty(Lang::En, span, cand))
                        } else {
                            switch
                        };
                        // A context bonus for the first span (a shell command after
                        // English, `file du`) reads it as a space-delimited token, and
                        // Space commits the composition. A second span means the token
                        // went on (`du|는` for 여는), so the first is scored as with no
                        // context. The other way, a first span that left the
                        // context's language and takes a particle back into it
                        // (`언어 go|는`) is a word embedded in that language's
                        // sentence, so its switch out is refunded too.
                        // A forced registered word (`이게 db|의`) never paid that switch:
                        // its lift over 유 already skipped it, so no refund.
                        // Nor does a first span no likelier than random keys: it is
                        // no word to embed (`한 po|가` beat `한 pork` on the refund).
                        let refund = if prev.start == 0 && prev.lang.is_some() && !prev.forced {
                            prev.candidates.first().map_or(0.0, |c| {
                                let first = self.context.switch(scorer, &strokes[..start], c);
                                let embedded = switch < 0.0 && self.context.lang == Some(cand.lang) && scorer.score(&strokes[..start], c, 0) > 0.0;
                                if first > 0.0 && embedded { -first } else { (-first).max(0.0) }
                            })
                        } else {
                            0.0
                        };
                        let switch = switch + refund;
                        // A first span that leaves the context's language must win as
                        // a finished word, not as the start of a longer one: after
                        // `이건`, `rid` showed over 걍 only by the English words
                        // starting with it (ride, ridge), which Space then committed.
                        // An unlisted word keeps its refund (`이건 slop`, not 니op).
                        // So must a span that leaves the language of the span
                        // before it inside one word: after `너무`, `소|in` beat
                        // `thin` only by the words starting with `in`.
                        let leaves = prev.lang.is_none() || (mid && !ident && prev.lang != Some(cand.lang));
                        let unfinished = if leaves && switch > 0.0 { scorer.unlisted_refund(span, cand).min(unfinished) } else { unfinished };
                        // The window showed a listed word as English only through
                        // its may-go-on bonus (`env` over 둪 by it): a 조사 after it
                        // (a switch below 0) ends the word as shown, so it builds on
                        // the shown score. From 3 letters, as `shown_word_switch`.
                        let shown_word = || {
                            let run0 = run_start(strokes, start);
                            let word: String = strokes[run0..start].iter().map(|s| s.ch as char).collect();
                            start - run0 >= 3 && scorer.known_word(&word) && self.shown_english(run0, start)
                        };
                        let base = if mid && !ident && switch < 0.0 && prev.lang == Some(Lang::En) && cand.lang != Lang::En && shown_word() {
                            self.open[start].iter().map(|n| n.best).fold(prev.best, f32::max)
                        } else {
                            prev.best
                        };
                        let total = base + score - scorer.segment_penalty() - switch - digit;
                        let beats = |best: &[Node], total: f32| {
                            best.iter().find(|n| n.lang == Some(cand.lang)).is_none_or(|n| total > n.best)
                        };
                        let is_whole = letter_run && start == run0 && cand.lang == Lang::En;
                        if !is_whole && !beats(&best, total) && !beats(&open, total + unfinished) {
                            continue;
                        }
                        // The path's reading goes first; the rest keep score order.
                        let mut ordered: Vec<Candidate> = cands.iter().map(|(c, _, _)| c.clone()).collect();
                        ordered[..=i].rotate_right(1);
                        if is_whole && whole.as_ref().is_none_or(|w| total + unfinished > w.0 + w.1) {
                            whole = Some((total, unfinished, ordered.clone(), prev.lang));
                        }
                        let node = |best| Node {
                            best,
                            start,
                            candidates: ordered.clone(),
                            lang: Some(cand.lang),
                            prev: prev.lang,
                            forced: false,
                        };
                        keep_best(&mut open, node(total + unfinished));
                        keep_best(&mut best, node(total));
                    }
                }
            }
            if let Some((total, unfinished, ordered, prev)) = whole {
                let force = |nodes: &mut Vec<Node>, own: f32, prior: &[Vec<Node>]| {
                    // A known word beats a reading of bare jamo; any run beats
                    // bare jamo glued to Latin letters or kana (`ㅏ|st` for kst,
                    // `ㅆㅆ|S` for TTS), which nobody types on purpose.
                    let jamo = self.jamo_only(nodes, prior, run0, end);
                    if registered || jamo.is_some_and(|latin| whole_word || latin) {
                        let top = nodes.iter().map(|n| n.best).fold(f32::MIN, f32::max);
                        let node = Node { best: top.max(own) + 1.0, start: run0, candidates: ordered.clone(), lang: Some(Lang::En), prev, forced: registered };
                        nodes.retain(|n| n.lang != Some(Lang::En));
                        nodes.push(node);
                    }
                };
                force(&mut best, total, &self.nodes);
                force(&mut open, total + unfinished, &self.nodes);
            }
            // A non-letter key ends the run before it as the window showed it:
            // shown English (`sqlc` by its may-go-on bonus) stays English once
            // `.` ends it, rather than turn to `ㄴ빛.`.
            // `-` is no end: romaji reads it as ー (`ko-hi-`).
            let last = end - 1;
            let ends = !strokes[last].ch.is_ascii_alphanumeric() && strokes[last].ch != b'-';
            if last >= 2 && ends && strokes[last - 1].ch.is_ascii_alphabetic() {
                let r0 = run_start(strokes, last);
                let prev = self.nodes[last].iter().find(|n| n.lang == Some(Lang::En) && self.reads_english(n, r0, last));
                if let Some(prev) = prev.filter(|_| last - r0 >= 2 && self.shown_english(r0, last)) {
                    let cands = candidates(&strokes[last..end], interpreters, scorer);
                    if let Some((cand, score, _)) = cands.first() {
                        let node = || Node {
                            best: prev.best + score - scorer.segment_penalty(),
                            start: last,
                            candidates: cands.iter().map(|(c, _, _)| c.clone()).collect(),
                            lang: Some(cand.lang),
                            prev: prev.lang,
                            forced: false,
                        };
                        best = vec![node()];
                        open = vec![node()];
                    }
                }
            }
            assert!(!best.is_empty(), "end > start and candidates are never empty");
            self.nodes.push(best);
            self.open.push(open);
        }
    }

    /// True when the path ending in `node` reads `run0..last` as English.
    fn reads_english(&self, node: &Node, run0: usize, last: usize) -> bool {
        let mut n = node;
        loop {
            if n.start < last && n.lang != Some(Lang::En) {
                return false;
            }
            if n.start <= run0 {
                return true;
            }
            let Some(p) = self.nodes[n.start].iter().find(|p| p.lang == n.prev) else { return false };
            n = p;
        }
    }

    /// True when the composition window showed `run0..end` as English when
    /// `end` was the last stroke (the best of `open[end]`): one span or
    /// several (`dev|mock` for devmock), every one English.
    pub fn shown_english(&self, run0: usize, end: usize) -> bool {
        let Some(mut node) = self.open[end].iter().reduce(|a, b| if b.best > a.best { b } else { a }) else { return false };
        loop {
            if node.lang != Some(Lang::En) {
                return false;
            }
            // A span from before the run (`vibe-infra` for the run `infra`)
            // showed the whole run as English too.
            if node.start <= run0 {
                return true;
            }
            let Some(p) = self.nodes[node.start].iter().find(|n| n.lang == node.prev) else { return false };
            node = p;
        }
    }

    /// `Some(latin)` when the best of `last` (the paths ending at `end`) reads
    /// `run0..end` with no complete Hangul syllable, at least one bare jamo;
    /// `latin` when Latin letters or kana sit among them. A path of
    /// one English span has no jamo, so is `None`.
    fn jamo_only(&self, last: &[Node], prior: &[Vec<Node>], run0: usize, end: usize) -> Option<bool> {
        let mut node = last.iter().reduce(|a, b| if b.best > a.best { b } else { a })?;
        let (mut at, mut jamo, mut latin) = (end, false, false);
        while at > run0 {
            if node.start < run0 {
                return None;
            }
            let text = &node.candidates.first()?.text;
            for c in text.chars() {
                if ('\u{3131}'..='\u{3163}').contains(&c) {
                    jamo = true;
                } else if ('\u{AC00}'..='\u{D7A3}').contains(&c) {
                    return None;
                } else if c.is_ascii_alphabetic() || !c.is_ascii() {
                    // Kana glue the same way: `ハンド|ㄹㄹ` for handoff.
                    latin = true;
                }
            }
            at = node.start;
            node = prior[at].iter().find(|n| n.lang == node.prev)?;
        }
        jamo.then_some(latin)
    }

    /// The best path's spans, in order. With `unfinished` the last span is
    /// read as a word that may still go on, for display while typing; without
    /// it, as a finished word, for commit.
    pub fn spans(&self, unfinished: bool) -> Vec<Span> {
        let mut spans = Vec::new();
        let mut end = self.len();
        let last = if unfinished { &self.open[end] } else { &self.nodes[end] };
        // First of equals, so ties keep the order nodes were found in.
        let Some(mut node) = last.iter().reduce(|a, b| if b.best > a.best { b } else { a })
        else {
            return spans;
        };
        while end > 0 {
            spans.push(Span { start: node.start, end, candidates: node.candidates.clone() });
            end = node.start;
            let prev = node.prev;
            node = self.nodes[end].iter().find(|n| n.lang == prev).expect("path's previous node");
        }
        spans.reverse();
        spans
    }
}

/// One-shot decode of a whole stroke sequence.
pub fn decode(
    strokes: &[Stroke],
    interpreters: &[Box<dyn Interpreter>],
    scorer: &dyn Scorer,
) -> Vec<Span> {
    let mut lattice = Lattice::default();
    lattice.extend(strokes, interpreters, scorer);
    lattice.spans(false)
}
