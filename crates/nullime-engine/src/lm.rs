//! Embedded language models that make Korean, English and Japanese spans
//! comparable: a Hangul syllable bigram, a Korean particle unigram, an
//! English letter trigram and a kana bigram, all natural-log probabilities.
//! Tables come from `tools/nullime-dict/gen_lm.py`; sources and licenses are
//! in docs/architecture.md "언어 모델" and NOTICE.

use crate::hangul;

/// Table bytes are `round(-ln p * SCALE)`.
const SCALE: f32 = 8.0;

/// Korean syllable bigram, interpolated Witten-Bell (layout in gen_lm.py).
/// Symbols are the KS X 1001 syllables in code point order, then the word
/// boundary (2350): unigram costs, backoff costs, entry offsets, then
/// `(u16 next, u8 cost)` entries sorted by next within a context.
static KO_BIGRAM: &[u8] = include_bytes!("../data/ko_bigram.bin");
const KO_BOUNDARY: usize = 2350;
const KO_SYMBOLS: usize = KO_BOUNDARY + 1;
const KO_UNIGRAM: usize = 0;
const KO_BACKOFF: usize = KO_SYMBOLS;
const KO_OFFSETS: usize = 2 * KO_SYMBOLS;
const KO_ENTRIES: usize = KO_OFFSETS + 4 * (KO_SYMBOLS + 1);
/// Unigram cost of every Hangul syllable, `KO_SYLLABLE[c - '가']`, counted over
/// all 11172 so a syllable outside the 2350 that people do write (똠) is told
/// apart from one nobody writes (먛). `KO_UNSEEN` marks a syllable the corpora
/// never held often enough to trust.
static KO_SYLLABLE: &[u8; 11172] = include_bytes!("../data/ko_syllable.bin");
const KO_UNSEEN: u8 = 255;
/// `EN_TRIGRAM[(a * 27 + b) * 27 + c]` is P(c | a b) over a-z and the word
/// boundary (26).
static EN_TRIGRAM: &[u8; 19683] = include_bytes!("../data/en_trigram.bin");

/// `particle\tcost` lines: the 조사 unigram over whole particle strings.
static KO_PARTICLE: &str = include_str!("../data/ko_particle.txt");
/// Hand-picked dependent nouns (n) and endings (e), `word<TAB>class`.
static KO_DICT: &str = include_str!("../data/ko_dict.txt");

/// The class of `s` if it is a registered word that never stands alone: 'p'
/// for a 조사 from ko_particle.txt, 'n' for a dependent noun and 'e' for an
/// ending, both from ko_dict.txt. 'w' is a free-standing content noun (loanword
/// such as 가챠): it earns the dictionary bonus anywhere in a run and gets no
/// `KO_DICT_AFTER_WORD` discount after English. 'a' is a dependent noun that
/// follows only an adnominal ending (할 수, 아는 체): no noun, so no English
/// word, takes it, and `acp` is no a|체.
pub fn ko_dict(s: &str) -> Option<char> {
    static WORDS: std::sync::OnceLock<std::collections::HashMap<&'static str, char>> = std::sync::OnceLock::new();
    WORDS
        .get_or_init(|| {
            let particles = KO_PARTICLE.lines().filter_map(|l| l.split_once('\t').map(|(w, _)| (w, 'p')));
            let words = KO_DICT.lines().filter_map(|l| l.split_once('\t').map(|(w, c)| (w, c.chars().next().unwrap_or('n'))));
            particles.chain(words).collect()
        })
        .get(s)
        .copied()
}

/// Longest word in syllables that `ko_dict` may hold.
pub const KO_DICT_MAX: usize = 6;

const BOUNDARY: usize = 26;

/// Kana symbols are ぁ..ん (U+3041..U+3093), then the word boundary.
const KANA_FIRST: u32 = 0x3041;
const KANA_BOUNDARY: usize = 0x3093 - 0x3041 + 1;
const KANA_SYMBOLS: usize = KANA_BOUNDARY + 1;
/// `JA_BIGRAM[a * KANA_SYMBOLS + b]` is P(b | a).
static JA_BIGRAM: &[u8; KANA_SYMBOLS * KANA_SYMBOLS] = include_bytes!("../data/ja_bigram.bin");

fn one_particle(s: &str, after_vowel: bool) -> Option<f32> {
    let listed = |s: &str| {
        KO_PARTICLE.lines().find_map(|l| {
            let (p, cost) = l.split_once('\t')?;
            (p == s).then(|| -cost.parse::<f32>().unwrap_or(255.0) / SCALE)
        })
    };
    // ko_particle.txt lists the copula 이다 but none of its conjugations, so
    // `given|였다` paid a content word's switch. They bind as 이다 does.
    // Casual writing drops the 이 of 이네 after any word, a consonant-final
    // one too (`waitlist네`), so 네 binds as 이네 does.
    let copula = copula_forms().contains(s) || s == "네" || after_vowel && vowel_copula_forms().contains(s);
    // Casual writing spells the polite 요 as 여 (`kst여`); the table prices 여
    // as the rare vocative (그대여), and `kstdu` stayed English.
    let s = if s == "여" { "요" } else { s };
    listed(s).or_else(|| copula.then(|| listed("이다")).flatten())
}

/// Conjugations of the copula 이다 (서술격 조사), full (이었다) and
/// contracted after a vowel (였다, 예요).
fn copula_forms() -> &'static std::collections::HashSet<String> {
    static FORMS: std::sync::OnceLock<std::collections::HashSet<String>> = std::sync::OnceLock::new();
    FORMS.get_or_init(|| {
        // 이 = ㅇ+ㅣ, 여 = ㅇ+ㅕ, 예 = ㅇ+ㅖ; T is a final consonant index.
        let syl = |v: u32, t: u32| char::from_u32(0xAC00 + (11 * 21 + v) * 28 + t).unwrap();
        let (i, yeo, ye) = (20, 6, 7);
        let (n, l, m, b, ss) = (4, 8, 16, 17, 20);
        const PLAIN: &[&str] = &["다", "고", "야", "지", "지만", "죠", "지요", "라", "라고", "라서", "라면", "라는", "래", "면", "며", "네", "니", "냐", "니까", "든지", "거나", "던", "었"];
        const PAST: &[&str] = &["다", "어", "어요", "고", "는데", "지만", "지", "죠", "던", "으니", "으니까", "으면", "을", "습니다", "나", "네", "는지"];
        let mut forms = std::collections::HashSet::new();
        for e in PLAIN {
            forms.insert(format!("{}{e}", syl(i, 0)));
        }
        for e in ["야", "서", "도", "요"] {
            forms.insert(format!("{}{}{e}", syl(i, 0), syl(4, 0)));
        }
        for e in PAST {
            forms.insert(format!("{}{}{e}", syl(i, 0), syl(4, ss)));
            forms.insert(format!("{}{e}", syl(yeo, ss)));
        }
        for e in ["", "데", "지", "가", "데요"] {
            forms.insert(format!("{}{e}", syl(i, n)));
        }
        for e in ["", "까", "지도"] {
            forms.insert(format!("{}{e}", syl(i, l)));
        }
        forms.insert(syl(i, m).to_string());
        for e in ["니다", "니까"] {
            forms.insert(format!("{}{e}", syl(i, b)));
        }
        for e in ["요"] {
            forms.insert(format!("{}{}{e}", syl(i, 0), syl(5, 0)));
            forms.insert(format!("{}{e}", syl(ye, 0)));
        }
        forms
    })
}

/// Copula forms whose 이 dropped after a vowel (`code야`, `data라서`), the
/// 어 forms contracted to 여 (`infra여야`, as 였다 does). They bind only
/// after a vowel-final word: after `Rk` the 지만 of 까지만 is no copula.
/// Single syllables stay out: 다 고 지 would let any English word ending in
/// their keys borrow a particle.
fn vowel_copula_forms() -> &'static std::collections::HashSet<String> {
    static FORMS: std::sync::OnceLock<std::collections::HashSet<String>> = std::sync::OnceLock::new();
    FORMS.get_or_init(|| {
        let yeo = char::from_u32(0xAC00 + (11 * 21 + 6) * 28).unwrap();
        const PLAIN: &[&str] = &["야", "라", "지만", "지요", "라고", "라서", "라면", "라는", "니까", "든지", "거나"];
        let plain = PLAIN.iter().map(|e| e.to_string());
        plain.chain(["야", "서", "도", "요"].iter().map(|e| format!("{yeo}{e}"))).collect()
    })
}

/// ln P of `s` as a particle after a vowel-final word, or two particles in
/// a row (에서+는); `None` when it is neither.
pub fn ko_particle(s: &str) -> Option<f32> {
    ko_particle_after(s, true)
}

/// `ko_particle` after a word whose last sound is a vowel or not.
pub fn ko_particle_after(s: &str, after_vowel: bool) -> Option<f32> {
    let two = s.char_indices().skip(1).filter_map(|(i, _)| Some(one_particle(&s[..i], after_vowel)? + one_particle(&s[i..], false)?));
    one_particle(s, after_vowel).into_iter().chain(two).reduce(f32::max)
}

fn ko_symbol(c: Option<char>) -> Option<usize> {
    c.map_or(Some(KO_BOUNDARY), hangul::ks_x_1001_index)
}

fn ko_offset(context: usize) -> usize {
    let at = KO_OFFSETS + 4 * context;
    u32::from_le_bytes(KO_BIGRAM[at..at + 4].try_into().unwrap()) as usize
}

/// Cost (-ln p * SCALE) of symbol `b` after symbol `a`.
fn ko_cost(a: usize, b: usize) -> u32 {
    let (from, to) = (ko_offset(a), ko_offset(a + 1));
    let entry = |i: usize| KO_ENTRIES + 3 * i;
    let (mut lo, mut hi) = (from, to);
    while lo < hi {
        let mid = (lo + hi) / 2;
        let at = entry(mid);
        let found = u16::from_le_bytes([KO_BIGRAM[at], KO_BIGRAM[at + 1]]) as usize;
        match found.cmp(&b) {
            std::cmp::Ordering::Equal => return KO_BIGRAM[at + 2] as u32,
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
        }
    }
    KO_BIGRAM[KO_BACKOFF + a] as u32 + KO_BIGRAM[KO_UNIGRAM + b] as u32
}

/// ln P(`c` | `prev`) for Hangul syllables, `None` standing for the word
/// boundary on either side (so `(None, Some(c))` starts a word and
/// `(Some(c), None)` ends one); `None` result when a syllable is outside
/// KS X 1001's 2350.
pub fn ko_pair(prev: Option<char>, c: Option<char>) -> Option<f32> {
    Some(-(ko_cost(ko_symbol(prev)?, ko_symbol(c)?) as f32) / SCALE)
}

/// ln P of the syllable `c` on its own, over every syllable people write;
/// `None` for a syllable the corpora did not hold (or for a non-syllable).
pub fn ko_syllable(c: char) -> Option<f32> {
    let i = (c as u32).checked_sub('가' as u32)? as usize;
    let cost = *KO_SYLLABLE.get(i)?;
    (cost != KO_UNSEEN).then(|| -(cost as f32) / SCALE)
}

/// ln P that Korean text goes on from `c`, its last character so far, after
/// `prev` (`None` at the start of a word), summed over what `c` can still
/// become (`hangul::continuations`); `None` when it cannot grow or every
/// continuation is outside KS X 1001.
pub fn ko_prefix(prev: Option<char>, c: char) -> Option<f32> {
    let p = |from: Option<char>, s: &char| ko_pair(from, Some(*s)).map_or(0.0, f32::exp);
    let (grown, moved) = hangul::continuations(c);
    let mut mass: f32 = grown.iter().map(|s| p(prev, s)).sum();
    if let Some((left, initial)) = moved {
        mass += p(prev, &left) * hangul::continuations(initial).0.iter().map(|s| p(Some(left), s)).sum::<f32>();
    }
    (mass > 0.0).then(|| mass.ln())
}

/// ln P that a syllable starting with the lone jamo `c` comes next, from the
/// syllable unigram alone: a jamo that joined no syllable has no context to
/// condition on, and the word-start row of the bigram would make a lone ㅂ
/// worth more than the same key typed as a Latin letter.
pub fn ko_jamo_prefix(c: char) -> Option<f32> {
    let mass: f32 = hangul::continuations(c).0.iter().filter_map(|&s| Some(-(KO_BIGRAM[KO_UNIGRAM + hangul::ks_x_1001_index(s)?] as f32) / SCALE)).map(f32::exp).sum();
    (mass > 0.0).then(|| mass.ln())
}

/// ln P of one word of ASCII letters (case ignored), boundaries included.
pub fn en_word(word: &str) -> f32 {
    en_letters(word, true)
}

/// ln P that a word starts with `prefix`: `en_word` without the closing boundary.
pub fn en_prefix(prefix: &str) -> f32 {
    en_letters(prefix, false)
}

fn en_letters(word: &str, closed: bool) -> f32 {
    let (mut a, mut b) = (BOUNDARY, BOUNDARY);
    let mut cost = 0u32;
    let end = closed.then_some(BOUNDARY);
    for c in word.bytes().map(|c| (c.to_ascii_lowercase() - b'a') as usize).chain(end) {
        cost += EN_TRIGRAM[(a * 27 + b) * 27 + c] as u32;
        (a, b) = (b, c);
    }
    -(cost as f32) / SCALE
}

/// ln P of a hiragana reading, boundaries included. Runs of other characters
/// (the digits and punctuation romaji passes through) split it into words
/// and score 0, as in `en_word`'s callers.
pub fn ja_reading(reading: &str) -> f32 {
    kana(reading, true)
}

/// ln P that a reading starts with `prefix`: `ja_reading` without the closing
/// boundary.
pub fn ja_prefix(prefix: &str) -> f32 {
    kana(prefix, false)
}

fn kana(reading: &str, closed: bool) -> f32 {
    let mut cost = 0u32;
    let mut prev = None;
    let end = closed.then_some(None);
    // ー is skipped: it repeats the vowel before it and the bigram table
    // covers ぁ..ん only, so scoring it as "other" would cut き-ぼ in two words.
    for c in reading.chars().filter(|&c| c != 'ー').map(|c| (c as u32).checked_sub(KANA_FIRST).filter(|&i| (i as usize) < KANA_BOUNDARY)).chain(end) {
        match (prev, c) {
            (None, None) => {}
            (p, c) => cost += JA_BIGRAM[p.map_or(KANA_BOUNDARY, |p| p as usize) * KANA_SYMBOLS + c.map_or(KANA_BOUNDARY, |c| c as usize)] as u32,
        }
        prev = c;
    }
    -(cost as f32) / SCALE
}
