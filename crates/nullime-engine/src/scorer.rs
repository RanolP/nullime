//! Candidate scoring. Pluggable (D7): the decoder only sees `Scorer`.

use std::collections::HashSet;

use crate::{decode, english, hangul, lm, romaji, Candidate, Lang, Stroke};

/// Higher is better; scores of the segments on a path are summed.
pub trait Scorer {
    /// `rank` is the candidate's position in its interpreter's own output.
    fn score(&self, strokes: &[Stroke], candidate: &Candidate, rank: usize) -> f32;
    /// Subtracted once per segment, so fewer segments win ties.
    fn segment_penalty(&self) -> f32;
    /// Subtracted when a span boundary falls between two letters, i.e. inside
    /// what was typed as one word, and the path reads `prev` then `next`.
    /// May be negative: it can re-score `next` under a model for what follows
    /// a word (a particle) in place of its `score`. `strokes` is `next`'s span.
    fn mid_word_switch_penalty(&self, prev: Lang, strokes: &[Stroke], next: &Candidate) -> f32;
    /// `mid_word_switch_penalty` for a boundary the decoder knows the whole
    /// typed run for: `run` holds the letters and digits before `strokes`
    /// (the run's start up to `next`). Defaults to ignoring it.
    fn mid_word_switch_after(&self, prev: Lang, run: &[Stroke], strokes: &[Stroke], next: &Candidate) -> f32 {
        let _ = run;
        self.mid_word_switch_penalty(prev, strokes, next)
    }
    /// Subtracted from a composition's first segment when the text before the
    /// cursor (`Engine::set_context`) is in `context`: how much less likely
    /// `next` is to follow it. May be negative, for a reading the context
    /// makes likelier (a shell command after English). The default is 0.
    fn context_switch_penalty(&self, _context: Lang, _next: &Candidate) -> f32 {
        0.0
    }
    /// `context_switch_penalty` for a first span whose keys are known (`span`).
    /// Defaults to ignoring them.
    fn context_switch_after(&self, context: Lang, span: &[Stroke], next: &Candidate) -> f32 {
        let _ = span;
        self.context_switch_penalty(context, next)
    }
    /// Subtracted from a composition's first segment when the text before the
    /// cursor ends in ASCII punctuation, which attaches the word to a symbol
    /// (`:wq`, `./configure`); replaces `context_switch_penalty` then.
    /// The default is 0.
    fn symbol_switch_penalty(&self, _next: &Candidate) -> f32 {
        0.0
    }
    /// `symbol_switch_penalty` when the text before the cursor ends in a
    /// closing mark (`)`, `]`, a quote): a particle may follow it. The
    /// default is the symbol penalty.
    fn closing_switch_penalty(&self, next: &Candidate) -> f32 {
        self.symbol_switch_penalty(next)
    }
    /// Subtracted from a Korean span that leaves a lone jamo next to a digit
    /// (`ㅍ4`, `5ㅎ`). The default is 0.
    fn jamo_digit_penalty(&self) -> f32 {
        0.0
    }
    /// Subtracted instead of `mid_word_switch_penalty` when the boundary cuts
    /// an identifier with a digit inside (`slf|4j`), whatever the languages.
    fn identifier_switch_penalty(&self, prev: Lang, strokes: &[Stroke], next: &Candidate) -> f32 {
        self.mid_word_switch_penalty(prev, strokes, next)
    }
    /// Added to `score` when the span ends at the last keystroke and that is a
    /// letter, so the word may still go on: how much likelier the candidate
    /// is as the start of a word than as a whole one. Scoring the word being
    /// typed as finished flips the reading at every key (`wor` -> 재기 ->
    /// `world`). The default is 0.
    fn unfinished_bonus(&self, _strokes: &[Stroke], _candidate: &Candidate) -> f32 {
        0.0
    }
    /// True when the lowercase letters `word` are a listed English word. A run
    /// that is one makes the decoder prefer it whole over a reading with no
    /// complete Hangul syllable (`npx` is not ㅞㅌ). The default is false.
    fn known_word(&self, _word: &str) -> bool {
        false
    }
    /// True when `word` is a registered dictionary word (a developer term
    /// such as `tmux`). A run that is exactly one is read whole as English
    /// over any split or other-language reading. The default is false.
    fn registered_word(&self, _word: &str) -> bool {
        false
    }
    /// `score` split into named terms that sum to it, for display
    /// (`Engine::explain`). The default is the score as one term.
    fn explain(&self, strokes: &[Stroke], candidate: &Candidate, rank: usize) -> Vec<Term> {
        vec![Term { name: "score", value: self.score(strokes, candidate, rank) }]
    }
}

/// One named part of a score.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Term {
    pub name: &'static str,
    pub value: f32,
}

/// Every score `BaselineScorer` gives is the sum of at most this many terms,
/// besides the identifier and case terms.
const TERMS: usize = 4;
type Terms = [(&'static str, f32); TERMS];

/// Korean and English spans score as how much likelier their language model
/// makes the text than random keys would (docs/architecture.md "점수").
/// Romaji that does not fully consume its span never reaches the scorer,
/// because the Japanese interpreter emits nothing for it.
pub struct BaselineScorer {
    en_words: HashSet<&'static str>,
    /// english::KNOWN_WORDS: what an English reading may be before a particle.
    en_known: HashSet<&'static str>,
}

/// ln 26: what a letter costs if keys were random. Adding it per letter turns
/// a language model's ln P into a log-likelihood ratio, so a Korean and an
/// English reading of the same keys compare directly.
const RANDOM_KEY: f32 = 3.2580965;
/// ln P of a syllable outside KS X 1001's 2350, below every syllable in the
/// table (the rarest is about -14.7).
const KO_RARE_SYLLABLE: f32 = -15.0;
/// Floor of a syllable inside the 2350 after its context: the bigram runs to
/// -17 and -18.5 for loanword syllables like 챠, below a syllable outside the
/// table, so the floor is the lone-jamo cost.
const KO_RARE_PAIR: f32 = -12.0;
/// ln P of a lone jamo, a key that joined no syllable.
const KO_LONE_JAMO: f32 = -12.0;
/// ln P of a whole candidate of 2+ identical lone jamo (ㅋㅋㅋ, ㅠㅠ): typed on
/// purpose, so one token, not one lone jamo per key.
const KO_JAMO_RUN: f32 = -6.0;
/// How much of the bigram's word-end cost a Korean word pays. The end is the
/// least informative part of the bigram (many words end on any syllable) and a
/// full charge puts a one-syllable word about 1.5 below the unigram it
/// replaced, enough to lose to a short English word.
const KO_END_WEIGHT: f32 = 0.5;
/// Paid per registered 조사, dependent noun or ending (lm::ko_dict) that follows
/// another syllable of the same Korean text: they never stand alone, so a lone
/// `수` earns nothing and `할 수` does.
const KO_DICT_BONUS: f32 = 3.0;
/// Same for a one-syllable word, which many ordinary words end in.
const KO_DICT_BONUS_ONE: f32 = 2.0;
/// ln P of a registered dependent noun or ending right after English or a
/// number (`10cm정도`), where it is read like a particle.
const KO_DICT_AFTER_WORD: f32 = -6.0;
const EN_WORD_BONUS: f32 = 3.0;
/// Bonus for a word of 6+ letters in en_words.txt (not just SAMPLE_WORDS):
/// a long listed word is almost never a Korean or Japanese reading, while
/// the letter trigram alone lets kana (`metadata` -> メタだた) or a rare Korean
/// syllable (`audit` -> 며얏) win. Short listed words get none (`anime`, `TTS`).
const EN_LONG_WORD_BONUS: f32 = 6.0;
const EN_LONG_WORD_LETTERS: usize = 6;
/// Charged per lowercase English word of 2+ letters that is in no word list
/// (en_words.txt, SAMPLE_WORDS, DEV_WORDS, JS_STEMS). The letter trigram
/// scores such a word like `cirk` +11.2 over a Korean reading that has to pay
/// for a rare syllable (`가챠가`, `챠가`), so English won the keys of 가챠가.
const EN_UNKNOWN_MIN_LETTERS: usize = 3;
const EN_UNKNOWN_WORD: f32 = 6.0;
/// Only words up to this long pay it: a 4-letter run like `cirk` or `coth` is
/// as often a Korean word typed on the English layout, while a plausible
/// unknown word of 5+ letters (`spawn`, `claude`, `width`) is almost always
/// English, and its Korean reading (넴주, 치명ㄷ) is a rare-syllable accident.
const EN_UNKNOWN_MAX_LETTERS: usize = 4;
/// JavaScript projects named `<stem>js` (`nextjs`, `vuejs`). The letter
/// trigram charges the `js` tail 7.9 (`next` -0.72, `nextjs` -8.58 against
/// random keys), enough for `nex|선` (-9.23, with the 선 non-particle charge
/// of 6.9) to beat the whole word and for the pure Korean 펴던 (+0.29) to beat
/// `vuejs` (-12.08). A closed list, since `js` in general is the Korean
/// `ㅓㄴ` (`anejs` is 무던, +3.92, English +6.7 if `js` were free):
/// only these stems read as the name, with `js` free in the model.
const JS_STEMS: &[&str] = &["next", "node", "react", "vue", "three", "nest", "express", "angular", "nuxt", "ember", "backbone", "meteor"];
const PER_LETTER: f32 = 0.3;
const JA_RANK_STEP: f32 = 0.05;
// Japanese: the kana bigram's ln P of the best reading, like the other two
// languages, plus dictionary evidence: a path cheaper than JA_COST_PER_LETTER
// per typed letter earns (that much - cost) / JA_COST_SCALE, a dearer path
// earns nothing: one with an unknown-word node, but also a short word in the
// sample dictionary (の is 4300 for two letters). JA_PRIOR is what a Japanese
// span pays to exist, and is what keeps a plausible non-word (`tokyo` ->
// ときょ) English. Tuned on the 194-word labelled list against both
// dictionaries (docs/architecture.md "점수").
const JA_PRIOR: f32 = -6.0;
const JA_COST_PER_LETTER: f32 = 1800.0;
const JA_COST_SCALE: f32 = 500.0;
// After English inside one run of letters a Japanese span is read as a
// particle, like Korean: this share is any Japanese, the rest is uniform over
// JA_PARTICLES. A particle's score is then that model's alone, without
// JA_PRIOR or dictionary evidence, so it does not hang on what the loaded
// dictionary charges for の (sample 4300, Mozc 1601). The switch pays
// MID_WORD_PARTICLE on top: below 4.9 `node` -> no|で, above 5.4
// `GitHubni` stays English.
const JA_NON_PARTICLE: f32 = 0.001;
const MID_WORD_PARTICLE: f32 = 5.0;
const JA_PARTICLES: &[&str] = &["は", "が", "を", "に", "へ", "と", "で", "も", "の", "から", "まで", "より", "や", "か"];
// Must outweigh short high-scoring pieces (the one-letter word "i"), or
// `konnichiha` splits into こん|i|초|i|は.
const SEGMENT_PENALTY: f32 = 1.5;
// Charged when a span boundary falls inside one run of letters. The only
// common real switch there is English followed by a Korean or Japanese
// particle (`Rustfmf` -> Rust를); Hangul and kana also split freely because
// the split changes how syllables compose. Any other boundary carves a typed
// word into pieces that each score well alone: `Signing` -> 냐후|in|g,
// `sushi` -> s|us|hi, `Testing` -> Test|in|g.
const MID_WORD_SWITCH: f32 = 5.0;
// An English run shorter than this many keys keeps the cheap particle switch
// without being a known word: a lone letter is no evidence either way, and the
// engine starts a new composition after digits, so `30mWma` (30m쯤) reaches the
// scorer as `m`. Longer runs must pass `BaselineScorer::believable_english`.
const EN_BELIEVABLE_MIN_KEYS: usize = 2;
// Korean after English inside one run of letters is read as a particle
// (Kotlin|를), so it is scored as a mixture: this share of such spans is any
// Korean text, the rest is a 조사 (lm::ko_particle). Without it a common
// syllable peels off a weak English word (`http` -> ht|세) or an
// English-looking prefix off a Korean word (`Ehaqkdrkrgk` -> Eha|방각하).
const KO_NON_PARTICLE: f32 = 0.001;
// Charged when a composition's first segment is in another language than the
// text before the cursor (`Engine::set_context`).
const CONTEXT_SWITCH: f32 = 3.0;
// Charged when a composition's first segment is not English and the text
// before the cursor ends in ASCII punctuation (`:q`, `./configure`).
const SYMBOL_SWITCH: f32 = 7.0;
// Added to a word of english::CLI_WORDS as the first segment after English
// text. Must beat the 두벌식 reading less CONTEXT_SWITCH: `cmd` trails 층 by
// 11.1, so below 8.1 `open cmd` -> open 층.
const CLI_AFTER_ENGLISH: f32 = 10.0;
// Charged to a Korean or Japanese span that holds a digit run with a letter on
// each side (`slf4j`, `k8s`), and to a boundary that cuts one: such a token is
// an identifier, which no syllable model reads. `3cmd` and `0.1mm` have no
// letter before the digit, so they are untouched.
const IDENTIFIER_NON_ENGLISH: f32 = 8.0;
/// Paid by a Korean span with a lone jamo next to a digit (`v4` as ㅍ4, `5g` as
/// 5ㅎ): always English. Above any margin measured for those lines (< 2).
const JAMO_DIGIT: f32 = 12.0;
// Charged to a Korean or Japanese span that covers a letter typed with Shift
// on a key whose shifted 두벌식 jamo is the same as unshifted (every letter but
// q w e r t o p): a Korean writer has no reason to hold Shift there, so it
// marks an acronym or a name (`SNS` is not 눈). Japanese romaji is not typed
// with Shift either. `SNS` flips to English at 4.5 and `SNSdp` (SNS에) at 5;
// 8 leaves a margin of 3, and nothing in mixed.tsv breaks up to 14.
const SHIFT_NON_KOREAN: f32 = 8.0;
// Charged to an English word that opens with one lowercase letter other than
// `i` and then a capital (`dO`, `dOr`). camelCase breaks after a lowercase part
// of 2+ letters (`getElementById`, `macOS`, `GitHub`), and `iPhone`/`iOS` are the
// one-letter prefix everyone knows, so a lone letter then a shifted qwertop
// key is ㅒ ㅖ ㅃ ㅉ ㄸ ㄲ ㅆ (`dOrldi` = 얘기야 flickered to `dO`, `dOr`).
// Measured before: `dO` English led Korean by 6.75, `dOr` by 0.47. 8 clears the
// first with 1.25 to spare.
const MID_WORD_CAPITAL: f32 = 8.0;

impl Default for BaselineScorer {
    fn default() -> Self {
        BaselineScorer {
            en_words: english::SAMPLE_WORDS.iter().copied().collect(),
            en_known: english::known_words().collect(),
        }
    }
}

impl BaselineScorer {
    /// True when `run` (typed letters and digits) can be an English word or
    /// name: it has a shifted key or a digit (an acronym, a name, an
    /// identifier, `30m`), or it is a known word. Anything else (`doch`) is
    /// as likely the start of a Korean word (애초에).
    fn believable_english(&self, run: &[Stroke]) -> bool {
        run.len() < EN_BELIEVABLE_MIN_KEYS
            || run.iter().any(|s| s.shift || s.ch.is_ascii_digit())
            || self.en_known.contains(String::from_utf8_lossy(&run.iter().map(|s| s.ch).collect::<Vec<u8>>()).as_ref())
    }

    /// A lowercase word of `EN_UNKNOWN_MIN_LETTERS`+ letters in no word list.
    fn unknown_word(&self, w: &str) -> bool {
        w.len() >= EN_UNKNOWN_MIN_LETTERS
            && w.len() <= EN_UNKNOWN_MAX_LETTERS
            && w.bytes().all(|c| c.is_ascii_lowercase())
            && js_stem(w).is_none()
            && !self.en_words.contains(w)
            && !english::DEV_WORDS.contains(&w)
            && !self.en_known.contains(w)
    }

    fn english(&self, text: &str) -> Terms {
        // Digits and punctuation are literal in every language, so they
        // score 0 and only letter runs decide.
        let (mut logp, mut keys, mut bonus) = (0.0, 0.0, 0.0);
        let capitals = lone_lowercase_capitals(text) as f32;
        for w in text.split(|c: char| !c.is_ascii_alphabetic()).filter(|w| !w.is_empty()) {
            logp += lm::en_word(js_stem(w).unwrap_or(w));
            keys += RANDOM_KEY * w.len() as f32;
            let lower = w.to_ascii_lowercase();
            if self.en_words.contains(lower.as_str()) || english::DEV_WORDS.contains(&lower.as_str()) {
                bonus += EN_WORD_BONUS;
            } else if !text.bytes().any(|c| c.is_ascii_digit()) && self.unknown_word(w) {
                bonus -= EN_UNKNOWN_WORD;
            } else if w.len() >= EN_LONG_WORD_LETTERS && !text.bytes().any(|c| c.is_ascii_digit()) && self.en_known.contains(lower.as_str()) {
                bonus += EN_LONG_WORD_BONUS;
            }
        }
        [("lm", logp), ("random_keys", keys), ("word_list", bonus), ("mid_word_capital", -MID_WORD_CAPITAL * capitals)]
    }

    fn korean(&self, strokes: &[Stroke], text: &str, letters: f32) -> Terms {
        // A listed English word or unit (mm after 0.1) outranks a jamo run.
        let keys: String = strokes.iter().map(|s| s.ch as char).collect();
        let lm = if is_jamo_run(text) && !self.en_words.contains(keys.as_str()) { KO_JAMO_RUN } else { korean_logp(text) };
        [("lm", lm), ("random_keys", RANDOM_KEY * letters), ("", 0.0), ("", 0.0)]
    }

    /// How much less likely `text` is right after English letters than
    /// `korean` scored it: ln P_general - ln P_after_word.
    fn korean_after_word(&self, text: &str) -> f32 {
        let general = korean_logp(text);
        let word = text.trim_end_matches(|c: char| c.is_ascii());
        // A content noun ('w') after English is an ordinary switch, not a bound word.
        let after = match lm::ko_particle(word).or_else(|| lm::ko_dict(word).filter(|&c| c != 'w').map(|_| KO_DICT_AFTER_WORD)) {
            Some(p) => ((1.0 - KO_NON_PARTICLE) * p.exp() + KO_NON_PARTICLE * general.exp()).ln(),
            None => KO_NON_PARTICLE.ln() + general,
        };
        general - after
    }

    fn japanese(&self, strokes: &[Stroke], cost: i32, letters: f32) -> Terms {
        let romaji: String = strokes.iter().map(|s| s.ch as char).collect();
        let reading = romaji::to_hiragana(&romaji).iter().map(|r| lm::ja_reading(r)).fold(f32::MIN, f32::max);
        [
            ("lm", reading),
            // A `-` read as ー (D22) is a key the reading explains too; the
            // other languages leave it literal at 0.
            ("random_keys", RANDOM_KEY * (letters + long_marks(strokes))),
            ("prior", JA_PRIOR),
            ("dictionary", (JA_COST_PER_LETTER * letters - cost as f32).max(0.0) / JA_COST_SCALE),
        ]
    }

    fn terms(&self, strokes: &[Stroke], candidate: &Candidate, rank: usize) -> [(&'static str, f32); TERMS + 2] {
        let [a, b, c, d] = self.base_terms(strokes, candidate, rank);
        let non_en = candidate.lang != Lang::En;
        let ident = if non_en && decode::identifier_inside(strokes) { -IDENTIFIER_NON_ENGLISH } else { 0.0 };
        let case = if non_en && strokes.iter().any(|s| s.shift && has_no_shifted_jamo(s.ch)) { -SHIFT_NON_KOREAN } else { 0.0 };
        [a, b, c, d, ("identifier", ident), ("case", case)]
    }

    fn base_terms(&self, strokes: &[Stroke], candidate: &Candidate, rank: usize) -> Terms {
        let letters = letters(strokes);
        match candidate.lang {
            Lang::En => self.english(&candidate.text),
            Lang::Ko => self.korean(strokes, &candidate.text, letters),
            Lang::Ja => match candidate.cost {
                Some(cost) => self.japanese(strokes, cost, letters),
                None => [("per_letter", PER_LETTER * letters), ("rank", -JA_RANK_STEP * rank as f32), ("", 0.0), ("", 0.0)],
            },
        }
    }

    /// `korean_after_word` for Japanese: the span's `score` minus its score
    /// as a particle. Particles are hiragana, so the candidate's text is its
    /// reading.
    fn japanese_after_word(&self, strokes: &[Stroke], next: &Candidate) -> f32 {
        if !JA_PARTICLES.contains(&next.text.as_str()) {
            return MID_WORD_PARTICLE - JA_NON_PARTICLE.ln();
        }
        let general = lm::ja_reading(&next.text);
        let particle = (1.0 - JA_NON_PARTICLE) / JA_PARTICLES.len() as f32;
        let after = (particle + JA_NON_PARTICLE * general.exp()).ln() + RANDOM_KEY * letters(strokes);
        self.score(strokes, next, 0) - after + MID_WORD_PARTICLE
    }
}

/// The stem of a listed `<stem>js` name, case ignored.
fn js_stem(word: &str) -> Option<&str> {
    let stem = &word[..word.len().checked_sub(2)?];
    (word[stem.len()..].eq_ignore_ascii_case("js") && JS_STEMS.contains(&stem.to_ascii_lowercase().as_str())).then_some(stem)
}

/// Words that start with one lowercase letter (not `i`) and then a capital.
fn lone_lowercase_capitals(text: &str) -> usize {
    let b = text.as_bytes();
    (0..b.len().saturating_sub(1))
        .filter(|&i| {
            (i == 0 || !b[i - 1].is_ascii_alphabetic()) && b[i].is_ascii_lowercase() && b[i] != b'i' && b[i + 1].is_ascii_uppercase()
        })
        .count()
}

/// A letter key whose 두벌식 Shift jamo is its plain jamo (all but q w e r t o p).
fn has_no_shifted_jamo(ch: u8) -> bool {
    decode::has_no_shifted_jamo(ch)
}

fn letters(strokes: &[Stroke]) -> f32 {
    strokes.iter().filter(|s| s.ch.is_ascii_lowercase()).count() as f32
}

/// `-` strokes right after a vowel key: what romaji reads as ー.
fn long_marks(strokes: &[Stroke]) -> f32 {
    strokes.windows(2).filter(|w| w[1].ch == b'-' && matches!(w[0].ch, b'a' | b'i' | b'u' | b'e' | b'o')).count() as f32
}

/// Common Korean 초성 abbreviations (ㅇㅋ = 오케이), typed as a word of their
/// own: scored like a jamo run. A closed list, since any two jamo are not a word.
/// Left out: ㅅㄱ (`tr`) and ㄹㅇ (`fd`) are shell commands; ㄴㄴ ㅇㅇ ㄷㄷ ㅂㅂ are
/// identical runs already.
const JAMO_ABBREVIATIONS: [&str; 6] = ["ㅇㅋ", "ㄱㅅ", "ㅈㅅ", "ㅊㅋ", "ㅎㅇ", "ㅇㅈ"];

/// Wholly 2+ identical lone jamo, or a listed 초성 abbreviation.
fn is_jamo_run(text: &str) -> bool {
    let first = text.chars().next();
    JAMO_ABBREVIATIONS.contains(&text)
        || (text.chars().count() > 1 && first.is_some_and(|f| hangul::is_lone_jamo(f) && text.chars().all(|c| c == f)))
}

/// ln P of one Hangul character after `prev` (the syllable before it in the
/// same run, `None` at a word start): the bigram inside KS X 1001's 2350,
/// a flat cost for other syllables and for lone jamo, 0 for anything else.
fn korean_char_logp(prev: Option<char>, c: char) -> f32 {
    match c {
        '가'..='힣' => lm::ko_pair(prev, Some(c)).map_or(KO_RARE_SYLLABLE, |p| p.max(KO_RARE_PAIR)),
        _ if hangul::is_lone_jamo(c) => KO_LONE_JAMO,
        _ => 0.0,
    }
}

/// ln P of the text as words: each run of Hangul syllables is scored from the
/// word boundary through the bigram to the boundary again. Digits, spaces and
/// punctuation end a run and cost 0; a syllable outside the 2350 or a lone jamo
/// costs a flat amount and also ends it.
fn korean_logp(text: &str) -> f32 {
    let mut total = 0.0;
    let mut prev: Option<char> = None;
    let close = |prev: Option<char>| prev.map_or(0.0, |p| KO_END_WEIGHT * lm::ko_pair(Some(p), None).unwrap_or(0.0));
    for c in text.chars() {
        total += korean_char_logp(prev, c);
        if lm::ko_pair(None, Some(c)).is_some() {
            prev = Some(c);
        } else {
            total += close(prev);
            prev = None;
        }
    }
    total + close(prev) + dict_bonus(text)
}

/// The most bonus registered words can earn side by side in
/// `text`. A bound word (n, e) counts only when a
/// syllable of the same text comes before it; a content noun (w) counts anywhere (spaces and punctuation do not
/// reset that, so `할 수` counts 수).
fn dict_bonus(text: &str) -> f32 {
    let chars: Vec<char> = text.chars().collect();
    let is_syl = |c: char| lm::ko_pair(None, Some(c)).is_some();
    // best[i]: most words within chars[..i].
    let mut best = vec![0.0f32; chars.len() + 1];
    let mut seen = false;
    for i in 0..chars.len() {
        best[i + 1] = best[i + 1].max(best[i]);
        if !is_syl(chars[i]) {
            continue;
        }
        for len in 1..=lm::KO_DICT_MAX.min(chars.len() - i) {
            let word = &chars[i..i + len];
            if !word.iter().all(|&c| is_syl(c)) {
                break;
            }
            // 조사 are left out: 가, 이, 은 inside a run are mostly plain
            // syllables (나가|ㄹ must not gain from 가), and a 조사 after
            // English is scored by `korean_after_word`.
            // A content noun ('w') is free-standing, so it earns the bonus
            // at the start of a run too.
            if lm::ko_dict(&word.iter().collect::<String>()).is_some_and(|c| c == 'w' || (seen && c != 'p')) {
                best[i + len] = best[i + len].max(best[i] + if len == 1 { KO_DICT_BONUS_ONE } else { KO_DICT_BONUS });
            }
        }
        seen = true;
    }
    best[chars.len()]
}

impl Scorer for BaselineScorer {
    fn score(&self, strokes: &[Stroke], candidate: &Candidate, rank: usize) -> f32 {
        self.terms(strokes, candidate, rank).iter().map(|t| t.1).sum()
    }

    fn explain(&self, strokes: &[Stroke], candidate: &Candidate, rank: usize) -> Vec<Term> {
        let terms = self.terms(strokes, candidate, rank);
        terms.iter().filter(|t| !t.0.is_empty()).map(|&(name, value)| Term { name, value }).collect()
    }

    fn segment_penalty(&self) -> f32 {
        SEGMENT_PENALTY
    }

    fn known_word(&self, word: &str) -> bool {
        self.en_known.contains(word)
    }

    fn registered_word(&self, word: &str) -> bool {
        english::DEV_WORDS.contains(&word)
    }

    fn unfinished_bonus(&self, strokes: &[Stroke], candidate: &Candidate) -> f32 {
        if !strokes.last().is_some_and(|s| s.ch.is_ascii_lowercase()) {
            return 0.0;
        }
        let text = &candidate.text;
        match candidate.lang {
            Lang::En => {
                let word = &text[text.rfind(|c: char| !c.is_ascii_alphabetic()).map_or(0, |i| i + 1)..];
                // An unknown word may only be the start of a known one (`wor`).
                let lower = word.to_ascii_lowercase();
                let refund = if self.unknown_word(word) && self.en_known.iter().any(|k| k.starts_with(lower.as_str())) { EN_UNKNOWN_WORD } else { 0.0 };
                lm::en_prefix(word) - lm::en_word(word) + refund
            }
            Lang::Ko => {
                let last = text.chars().next_back().expect("a span reads as some text");
                let before = text.chars().rev().nth(1).filter(|&c| lm::ko_pair(None, Some(c)).is_some());
                let whole = korean_char_logp(before, last);
                let prefix = if hangul::is_lone_jamo(last) { lm::ko_jamo_prefix(last) } else { lm::ko_prefix(before, last) };
                prefix.map_or(0.0, |p| (p - whole).max(0.0))
            }
            Lang::Ja if candidate.cost.is_some() => {
                let romaji: String = strokes.iter().map(|s| s.ch as char).collect();
                let readings = romaji::to_hiragana(&romaji);
                let best = |f: fn(&str) -> f32| readings.iter().map(|r| f(r)).fold(f32::MIN, f32::max);
                best(lm::ja_prefix) - best(lm::ja_reading)
            }
            Lang::Ja => 0.0,
        }
    }

    fn jamo_digit_penalty(&self) -> f32 {
        JAMO_DIGIT
    }

    fn identifier_switch_penalty(&self, prev: Lang, strokes: &[Stroke], next: &Candidate) -> f32 {
        // English, a digit run, then a particle (`v4|로`) is the same switch as
        // `Rust|를`: only a non-particle reading of the cut (`slf|4ㅓ`) pays.
        let particle = match next.lang {
            Lang::Ko => {
                let word = next.text.trim_end_matches(|c: char| c.is_ascii());
                lm::ko_particle(word).is_some()
            }
            Lang::Ja => JA_PARTICLES.contains(&next.text.as_str()),
            Lang::En => false,
        };
        if prev == Lang::En && particle {
            self.mid_word_switch_penalty(prev, strokes, next)
        } else {
            IDENTIFIER_NON_ENGLISH
        }
    }

    fn mid_word_switch_after(&self, prev: Lang, run: &[Stroke], strokes: &[Stroke], next: &Candidate) -> f32 {
        let base = self.mid_word_switch_penalty(prev, strokes, next);
        // The particle discount (base < 0) is for a particle after a real word.
        // After letters that are no English word the same keys are as likely
        // the start of a Korean word, so the switch costs what any other does.
        if prev == Lang::En && next.lang == Lang::Ko && base < 0.0 && !self.believable_english(run) {
            MID_WORD_SWITCH
        } else {
            base
        }
    }

    fn mid_word_switch_penalty(&self, prev: Lang, strokes: &[Stroke], next: &Candidate) -> f32 {
        match (prev, next.lang) {
            (Lang::En, Lang::Ko) => self.korean_after_word(&next.text),
            (Lang::En, Lang::Ja) => self.japanese_after_word(strokes, next),
            // A jamo run is one token only as a word of its own; glued to a
            // syllable (아|ㄴㄴ for 안ㄴ) it costs what scattered jamo do.
            (Lang::Ko, Lang::Ko) if is_jamo_run(&next.text) => KO_JAMO_RUN - KO_LONE_JAMO * next.text.chars().count() as f32,
            (Lang::Ko, Lang::Ko) | (Lang::Ja, Lang::Ja) => 0.0,
            _ => MID_WORD_SWITCH,
        }
    }

    fn closing_switch_penalty(&self, next: &Candidate) -> f32 {
        // A registered particle or word (`)로`, `"를`) reads as after a
        // word, like after English; any other Korean pays the symbol switch.
        let word = next.text.trim_end_matches(|c: char| c.is_ascii());
        if next.lang == Lang::Ko && (lm::ko_particle(word).is_some() || lm::ko_dict(word).is_some_and(|c| c != 'w')) {
            self.korean_after_word(&next.text).min(SYMBOL_SWITCH)
        } else {
            self.symbol_switch_penalty(next)
        }
    }

    fn symbol_switch_penalty(&self, next: &Candidate) -> f32 {
        if next.lang == Lang::En {
            0.0
        } else {
            SYMBOL_SWITCH
        }
    }

    fn context_switch_after(&self, context: Lang, span: &[Stroke], next: &Candidate) -> f32 {
        // English context leans toward English only for keys that can be an
        // English word; `zhem` is no word, so it stays free to be 코드.
        if context == Lang::En && next.lang == Lang::Ko && !self.believable_english(span) {
            0.0
        } else {
            self.context_switch_penalty(context, next)
        }
    }

    fn context_switch_penalty(&self, context: Lang, next: &Candidate) -> f32 {
        match (context, next.lang) {
            (Lang::En, Lang::En) if english::CLI_WORDS.contains(&next.text.to_ascii_lowercase().as_str()) => -CLI_AFTER_ENGLISH,
            (c, n) if c == n => 0.0,
            _ => CONTEXT_SWITCH,
        }
    }
}
