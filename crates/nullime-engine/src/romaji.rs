//! Romaji (Hepburn + Kunrei common table) to kana, plus the Japanese
//! interpreter that converts each reading to kanji (`ja_convert`).

use crate::ja_convert::convert;
use crate::kanji::{Connection, Dictionary};
use crate::{Candidate, Interpreter, Lang, Stroke};

const TABLE: &[(&str, &str)] = &[
    ("a", "あ"), ("i", "い"), ("u", "う"), ("e", "え"), ("o", "お"),
    ("ka", "か"), ("ki", "き"), ("ku", "く"), ("ke", "け"), ("ko", "こ"),
    ("kya", "きゃ"), ("kyu", "きゅ"), ("kyo", "きょ"),
    ("sa", "さ"), ("si", "し"), ("shi", "し"), ("su", "す"), ("se", "せ"), ("so", "そ"),
    ("sha", "しゃ"), ("shu", "しゅ"), ("sho", "しょ"), ("sya", "しゃ"), ("syu", "しゅ"), ("syo", "しょ"),
    ("ta", "た"), ("ti", "ち"), ("chi", "ち"), ("tu", "つ"), ("tsu", "つ"), ("te", "て"), ("to", "と"),
    ("cha", "ちゃ"), ("chu", "ちゅ"), ("cho", "ちょ"), ("tya", "ちゃ"), ("tyu", "ちゅ"), ("tyo", "ちょ"),
    ("na", "な"), ("ni", "に"), ("nu", "ぬ"), ("ne", "ね"), ("no", "の"),
    ("nya", "にゃ"), ("nyu", "にゅ"), ("nyo", "にょ"),
    ("ha", "は"), ("hi", "ひ"), ("hu", "ふ"), ("fu", "ふ"), ("he", "へ"), ("ho", "ほ"),
    ("hya", "ひゃ"), ("hyu", "ひゅ"), ("hyo", "ひょ"),
    ("fa", "ふぁ"), ("fi", "ふぃ"), ("fe", "ふぇ"), ("fo", "ふぉ"),
    ("ma", "ま"), ("mi", "み"), ("mu", "む"), ("me", "め"), ("mo", "も"),
    ("mya", "みゃ"), ("myu", "みゅ"), ("myo", "みょ"),
    ("ya", "や"), ("yu", "ゆ"), ("yo", "よ"),
    ("ra", "ら"), ("ri", "り"), ("ru", "る"), ("re", "れ"), ("ro", "ろ"),
    ("rya", "りゃ"), ("ryu", "りゅ"), ("ryo", "りょ"),
    ("wa", "わ"), ("wo", "を"),
    ("ga", "が"), ("gi", "ぎ"), ("gu", "ぐ"), ("ge", "げ"), ("go", "ご"),
    ("gya", "ぎゃ"), ("gyu", "ぎゅ"), ("gyo", "ぎょ"),
    ("za", "ざ"), ("zi", "じ"), ("ji", "じ"), ("zu", "ず"), ("ze", "ぜ"), ("zo", "ぞ"),
    ("ja", "じゃ"), ("ju", "じゅ"), ("jo", "じょ"), ("zya", "じゃ"), ("zyu", "じゅ"), ("zyo", "じょ"),
    ("jya", "じゃ"), ("jyu", "じゅ"), ("jyo", "じょ"),
    ("da", "だ"), ("di", "ぢ"), ("du", "づ"), ("de", "で"), ("do", "ど"),
    ("ba", "ば"), ("bi", "び"), ("bu", "ぶ"), ("be", "べ"), ("bo", "ぼ"),
    ("bya", "びゃ"), ("byu", "びゅ"), ("byo", "びょ"),
    ("pa", "ぱ"), ("pi", "ぴ"), ("pu", "ぷ"), ("pe", "ぺ"), ("po", "ぽ"),
    ("pya", "ぴゃ"), ("pyu", "ぴゅ"), ("pyo", "ぴょ"),
    ("xa", "ぁ"), ("xi", "ぃ"), ("xu", "ぅ"), ("xe", "ぇ"), ("xo", "ぉ"),
    ("xya", "ゃ"), ("xyu", "ゅ"), ("xyo", "ょ"), ("xtu", "っ"), ("xtsu", "っ"),
    ("nn", "ん"),
];

/// Upper bound on distinct parses kept per span; ambiguity only comes from `n`.
const MAX_PARSES: usize = 8;

fn is_vowel(b: u8) -> bool {
    matches!(b, b'a' | b'i' | b'u' | b'e' | b'o')
}

/// Every way to read `s[i..]` as one token: (consumed bytes, kana).
fn tokens_at(s: &[u8], i: usize) -> Vec<(usize, &'static str)> {
    let rest = &s[i..];
    let mut out: Vec<(usize, &'static str)> = TABLE
        .iter()
        .filter(|(r, _)| rest.starts_with(r.as_bytes()))
        .map(|&(r, k)| (r.len(), k))
        .collect();
    let c = rest[0];
    // D22: `-` right after a kana that ends in a vowel is the long vowel.
    // `xtu`/`xtsu` end in a vowel letter but read っ.
    if c == b'-' && i > 0 && is_vowel(s[i - 1]) && !s[..i].ends_with(b"xtu") && !s[..i].ends_with(b"xtsu") {
        out.push((1, "ー"));
        return out;
    }
    if !c.is_ascii_lowercase() {
        out.push((1, literal(c)));
        return out;
    }
    let next = rest.get(1).copied();
    // Single n is ん before a non-vowel non-y, or at the end of the span.
    if c == b'n' && next.is_none_or(|n| !is_vowel(n) && n != b'y') {
        out.push((1, "ん"));
    }
    // Doubled consonant (and t before ch) is っ.
    if c != b'n' && !is_vowel(c) && (next == Some(c) || (c == b't' && rest.starts_with(b"tch"))) {
        out.push((1, "っ"));
    }
    out
}

fn literal(c: u8) -> &'static str {
    const ASCII: &str = "!\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~";
    let i = (c - b'!') as usize;
    &ASCII[i..i + 1]
}

/// All full readings of `s` as hiragana, best first. Empty when `s` cannot
/// be consumed completely.
pub fn to_hiragana(s: &str) -> Vec<String> {
    let s = s.as_bytes();
    let n = s.len();
    if n == 0 {
        return Vec::new();
    }
    // completes[i]: s[i..] has at least one full parse. Prunes the search so
    // long runs of `n` cannot blow up.
    let mut completes = vec![false; n + 1];
    completes[n] = true;
    for i in (0..n).rev() {
        completes[i] = tokens_at(s, i).iter().any(|&(len, _)| completes[i + len]);
    }
    if !completes[0] {
        return Vec::new();
    }
    let mut parses = Vec::new();
    collect(s, 0, &completes, &mut Vec::new(), &mut parses);
    // Fewer tokens first (ほん over ほんん), then fewer ん+vowel (こんにちは over
    // こんいちは, since nn+vowel is usually a typed n before na/ni/...).
    parses.sort_by_key(|tokens: &Vec<&str>| {
        let text: String = tokens.concat();
        (tokens.len(), awkward_n(&text))
    });
    let mut out: Vec<String> = Vec::new();
    for tokens in parses {
        let text = tokens.concat();
        if !out.contains(&text) {
            out.push(text);
        }
    }
    out
}

fn collect(
    s: &[u8],
    i: usize,
    completes: &[bool],
    path: &mut Vec<&'static str>,
    out: &mut Vec<Vec<&'static str>>,
) {
    if out.len() >= MAX_PARSES {
        return;
    }
    if i == s.len() {
        out.push(path.clone());
        return;
    }
    for (len, kana) in tokens_at(s, i) {
        if completes[i + len] {
            path.push(kana);
            collect(s, i + len, completes, path, out);
            path.pop();
        }
    }
}

fn awkward_n(text: &str) -> usize {
    let chars: Vec<char> = text.chars().collect();
    chars
        .windows(2)
        .filter(|w| w[0] == 'ん' && "あいうえおやゆよ".contains(w[1]))
        .count()
}

pub fn to_katakana(hiragana: &str) -> String {
    hiragana
        .chars()
        .map(|c| match c {
            '\u{3041}'..='\u{3096}' => char::from_u32(c as u32 + 0x60).unwrap(),
            _ => c,
        })
        .collect()
}

/// D30: Japanese written phonetically in Hangul (`이키마스`) as romaji
/// (`ikimasu`). Plain onsets read voiced (가 = ga) and aspirated ones
/// voiceless (카 = ka); a final ㄴ/ㅁ/ㅇ is ん and a final ㄱ/ㄷ/ㅂ/ㅅ/ㅆ
/// is っ. None for anything else, including a syllable with no kana.
pub fn hangul_to_romaji(s: &str) -> Option<String> {
    const ONSET: [&str; 19] =
        ["g", "k", "n", "d", "t", "r", "m", "b", "p", "s", "s", "", "z", "ch", "ch", "k", "t", "p", "h"];
    const VOWEL: [Option<&str>; 21] = [
        Some("a"), Some("e"), Some("ya"), None, Some("o"), Some("e"), Some("yo"), None, Some("o"), Some("wa"),
        None, None, Some("yo"), Some("u"), Some("wo"), None, None, Some("yu"), Some("u"), Some("i"), Some("i"),
    ];
    let mut out = String::new();
    for c in s.chars() {
        let code = (c as u32).checked_sub(0xAC00).filter(|&code| code < 11172)?;
        let (o, v, coda) = ((code / 588) as usize, (code % 588 / 28) as usize, code % 28);
        let mut onset = ONSET[o];
        let mut vowel = VOWEL[v]?;
        // ㅡ after ㅆ/ㅉ/ㅊ is the u of つ (쓰, 츠 = tsu).
        if v == 18 && matches!(o, 10 | 13 | 14) {
            onset = "ts";
        }
        // ㅈ reads j before i and the y-vowels (지 = ji, 쥬 = ju), z elsewhere.
        if o == 12 && matches!(vowel, "i" | "ya" | "yu" | "yo") {
            onset = "j";
        }
        if matches!(onset, "j" | "ch") && vowel.starts_with('y') {
            vowel = &vowel[1..];
        }
        // Only ㅇ takes ㅘ/ㅝ (와 = wa, 워 = wo); 과 has no kana.
        if vowel.starts_with('w') && !onset.is_empty() {
            return None;
        }
        out.push_str(onset);
        out.push_str(vowel);
        match coda {
            0 => {}
            4 | 16 | 21 => out.push_str("nn"),
            1 | 7 | 17 | 19 | 20 => out.push_str("xtu"),
            _ => return None,
        }
    }
    Some(out)
}

pub struct JapaneseInterpreter<D> {
    pub dictionary: D,
}

/// Conversions kept for the first reading; other readings (only `n`
/// ambiguity produces them) get fewer, since they rarely win.
const N_BEST: usize = 8;
const N_BEST_ALT: usize = 2;

impl<D: Dictionary + Connection> Interpreter for JapaneseInterpreter<D> {
    /// Conversions of every reading by path cost, then any hiragana reading
    /// and the katakana not already among them. Every candidate carries a
    /// cost so the scorer can rank them against other languages.
    fn interpret(&self, strokes: &[Stroke]) -> Vec<Candidate> {
        let romaji: String = strokes.iter().map(|s| s.ch as char).collect();
        let readings = to_hiragana(&romaji);
        let mut out: Vec<Candidate> = Vec::new();
        for (i, reading) in readings.iter().enumerate() {
            let n = if i == 0 { N_BEST } else { N_BEST_ALT };
            out.extend(convert(&self.dictionary, reading, n).into_iter().map(|c| Candidate {
                text: c.surface,
                lang: Lang::Ja,
                cost: Some(c.cost),
            }));
        }
        out.sort_by_key(|c| c.cost);
        let mut worst = out.last().and_then(|c| c.cost).unwrap_or(0);
        let kana = readings.iter().cloned().chain(readings.iter().map(|r| to_katakana(r)));
        for text in kana {
            worst += 1;
            out.push(Candidate { text, lang: Lang::Ja, cost: Some(worst) });
        }
        let mut seen = std::collections::HashSet::new();
        out.retain(|c| seen.insert(c.text.clone()));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Catches the basic table or full-consumption rule breaking.
    #[test]
    fn basic_readings() {
        assert_eq!(to_hiragana("sake")[0], "さけ");
        assert_eq!(to_hiragana("shitsu")[0], "しつ");
        assert_eq!(to_hiragana("situ")[0], "しつ");
        assert!(to_hiragana("hello").is_empty());
        assert!(to_hiragana("k").is_empty());
    }

    // Catches doubled-consonant っ handling.
    #[test]
    fn small_tsu() {
        assert_eq!(to_hiragana("kitte")[0], "きって");
        assert_eq!(to_hiragana("matcha")[0], "まっちゃ");
    }

    // Catches ん rules: nn, n before consonant, trailing n, and the nn+vowel preference.
    #[test]
    fn syllabic_n() {
        assert_eq!(to_hiragana("konnichiha")[0], "こんにちは");
        assert_eq!(to_hiragana("hon")[0], "ほん");
        assert_eq!(to_hiragana("honn")[0], "ほん");
        assert_eq!(to_hiragana("kanji")[0], "かんじ");
        assert_eq!(to_hiragana("konna")[0], "こんな");
        assert_eq!(to_hiragana("kyou")[0], "きょう");
    }

    // Catches katakana offset errors.
    #[test]
    fn katakana() {
        assert_eq!(to_katakana("きって"), "キッテ");
    }

    // Catches D22: `-` after a vowel is ー, anywhere else it stays literal (D13).
    #[test]
    fn long_vowel_mark() {
        assert_eq!(to_hiragana("ki-bo-do")[0], "きーぼーど");
        assert_eq!(to_hiragana("ra-men")[0], "らーめん");
        assert_eq!(to_hiragana("n-")[0], "ん-");
        assert_eq!(to_hiragana("ka-n")[0], "かーん");
        assert!(to_hiragana("-ka").iter().all(|r| r.starts_with('-')));
    }

    // Catches D30 transliteration breaking: aspirated onsets, a final ㅅ as
    // っ, ㅡ as the u of す/つ, and a non-kana syllable rejecting the word.
    #[test]
    fn hangul_reads_as_kana() {
        let kana = |s: &str| to_hiragana(&hangul_to_romaji(s).unwrap()).remove(0);
        assert_eq!(kana("이키마스"), "いきます");
        assert_eq!(kana("니"), "に");
        assert_eq!(kana("킷테"), "きって");
        assert_eq!(kana("츠쿠에"), "つくえ");
        assert_eq!(kana("곤니치와"), "ごんにちわ");
        assert_eq!(kana("쥬스"), "じゅす");
        assert_eq!(hangul_to_romaji("과"), None);
        assert_eq!(hangul_to_romaji("ka"), None);
    }

    // Catches D13 regressions: digits/punctuation pass through romaji literally.
    #[test]
    fn literals_pass_through() {
        assert_eq!(to_hiragana("ka1")[0], "か1");
    }
}
