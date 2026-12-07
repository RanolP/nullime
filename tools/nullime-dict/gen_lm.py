"""Builds the engine's embedded language-model tables (docs/architecture.md "언어 모델").

    uv run python tools/nullime-dict/gen_lm.py --cache <dir>

Downloads the corpora into <dir> (kept out of the repository) unless they are
already there, prints their SHA-256, and writes
crates/nullime-engine/data/ko_bigram.bin, ko_syllable.bin, ko_particle.txt,
en_trigram.bin and ja_bigram.bin.
Standard library only.
"""

import argparse
import bz2
import collections
import hashlib
import math
import pathlib
import re
import tarfile
import urllib.request
import zipfile

SOURCES = {
    "kor_sentences.tsv.bz2": "https://downloads.tatoeba.org/exports/per_language/kor/kor_sentences.tsv.bz2",
    "eng_sentences.tsv.bz2": "https://downloads.tatoeba.org/exports/per_language/eng/eng_sentences.tsv.bz2",
    # 국립국어원 「현대 국어 사용 빈도 조사」 결과 파일(텍스트 파일), 2002.
    "nikl_freq_2002.zip": "https://www.korean.go.kr/common/download.do?file_path=etcData"
    "&c_file_name=0907a2ca-3391-47e8-8216-8867c22add5a_0.zip&o_file_name=freq.zip",
    # Leipzig Corpora Collection, Korean web text 2020 (1M sentences): web
    # text holds the syllables outside KS X 1001 people do write (똠, 햏).
    "kor-kr_web_2020_1M.tar.gz": "https://downloads.wortschatz-leipzig.de/corpora/kor-kr_web_2020_1M.tar.gz",
}
# Mozc OSS dictionary at the commit tools/nullime-dict builds the assets from
# (MOZC_COMMIT in src/main.rs); only the readings are used.
MOZC_COMMIT = "a4541df29db443b49f81cf54665873b68fde9efa"
MOZC_FILES = [f"dictionary{i:02}.txt" for i in range(10)]
for _f in MOZC_FILES:
    SOURCES[f"mozc_{_f}"] = f"https://raw.githubusercontent.com/google/mozc/{MOZC_COMMIT}/src/data/dictionary_oss/{_f}"

# SHA-256 of the downloads the committed tables were built from. Tatoeba
# re-exports weekly, so a fresh download differs; pass --update to accept it.
EXPECTED = {
    "kor_sentences.tsv.bz2": "453d31fcd3e0b70b113f18048d143352dc2582a5aeb5981c50eb2f0246ef652c",
    "eng_sentences.tsv.bz2": "3b5b3ecfcac5037b09f81ef048fa16fedc4d24838db5b6fbeedca1dfab374cbf",
    "kor-kr_web_2020_1M.tar.gz": "d195fbb5652d0755da01141fe465c4514b319aa90c035073bb3febe428c50ebb",
    "nikl_freq_2002.zip": "fde8b3b47979b7f1273fa423cfe4bfb3298715d831d651ad9fae320e94193d4a",
    "mozc_dictionary00.txt": "9e07ce292932c4fff327ed8cb06274c09acca556bd8bdf7c7ef1f6173eae3b61",
    "mozc_dictionary01.txt": "836fd5fd8399510de0d8ef7b33be913cca6bbaee7b712cc8045fba03f4c75a89",
    "mozc_dictionary02.txt": "93943858d0cfd092b849a78def6901eaf228177e1ac5663544e865a3a1e45a9e",
    "mozc_dictionary03.txt": "cb9f1b0b4a7550d682d86244a021cd17e0b15366328819e69135b5f183a1a24b",
    "mozc_dictionary04.txt": "9fdc4e3948d03463de13ab5782adffbc11dd06e934cb80138c5920029cd3d2f6",
    "mozc_dictionary05.txt": "199e3b0f050b691823ae7ba943090d437f51af6436b27c5f3dc69cafa12000e4",
    "mozc_dictionary06.txt": "b95b14f7770ae2a824bc8e9fad8b03c1bc45c504f93a36554b8b56daa0368d2a",
    "mozc_dictionary07.txt": "7f53649b529d4c8c495d3a8dd9c4d489dfe7696080f7423107ff01331174be48",
    "mozc_dictionary08.txt": "50a31bb5fc1646721b00be371a5695dffab1292bda143e1e59cc70cbbdd8643f",
    "mozc_dictionary09.txt": "4e5fcd4cbfbf11395166a37b506f547fc54d20edc0884f5184ecd3fc705f0d9a",
}

OUT = pathlib.Path(__file__).resolve().parents[2] / "crates/nullime-engine/data"

# Costs are stored as round(-ln p * SCALE) in one byte; the engine divides back.
SCALE = 8.0
# Share of probability mass spread evenly over all 2350 syllables, so ones
# neither corpus saw still beat a syllable outside KS X 1001.
KO_UNIFORM = 0.001
BOUNDARY = 26  # symbol index of the word boundary; a-z are 0..25


def fetch(cache, update):
    cache.mkdir(parents=True, exist_ok=True)
    for name, url in SOURCES.items():
        path = cache / name
        if not path.exists():
            print(f"fetch {url}")
            with urllib.request.urlopen(url) as r:
                path.write_bytes(r.read())
        sha = hashlib.sha256(path.read_bytes()).hexdigest()
        print(f"{name} sha256 {sha}")
        if sha != EXPECTED[name] and not update:
            raise SystemExit(f"{path}: sha256 {sha}, expected {EXPECTED[name]}; "
                             "rerun with --update to build from this download and update EXPECTED")


def tatoeba_text(path):
    with bz2.open(path, "rt", encoding="utf-8") as f:
        for line in f:
            yield line.rstrip("\n").split("\t", 2)[2]


def is_syllable(c):
    return "가" <= c <= "힣"


def ks_syllables():
    # A syllable is in KS X 1001 when Python's euc_kr codec encodes it, the
    # same test the engine's hangul::KS_X_1001 bitmap was generated with.
    return [chr(c) for c in range(0xAC00, 0xD7A4) if len(chr(c).encode("euc_kr", "ignore")) == 2]


def particles(path):
    """Particle unigram from the survey's 조사 list, one `particle\\tcost`
    line each, most frequent first. Homographs (이 주격, 이 보격) merge;
    contracted jamo particles (ㄴ, ㄹ) are dropped, a span after English
    never reads as one."""
    counts = collections.Counter()
    with zipfile.ZipFile(path) as z:
        for info in z.infolist():
            if "조사_빈도" not in info.filename.encode("cp437").decode("cp949"):
                continue
            for line in z.read(info).decode("cp949", "replace").splitlines()[1:]:
                p = line.split("\t")
                if len(p) > 3 and p[1] and all(is_syllable(c) for c in p[1]):
                    counts[p[1]] += int(p[3].strip().replace(",", ""))
    total = sum(counts.values())
    lines = [f"{w}\t{min(255, round(-math.log(k / total) * SCALE))}" for w, k in counts.most_common()]
    print(f"particles: {len(counts)} from {total} tokens")
    return ("\n".join(lines) + "\n").encode("utf-8")


def nikl_words(path):
    """(word, frequency) from the 2002 survey's word, particle, ending and
    proper-noun lists, one Hangul-only word each. The lists hold lemmas, so a
    verb or adjective is the stem (하다 -> 하); endings are counted apart."""
    wanted = {"단어_빈도": 4, "조사_빈도": 3, "어미_빈도": 3, "고유명사_빈도": 2}
    with zipfile.ZipFile(path) as z:
        for info in z.infolist():
            name = info.filename.encode("cp437").decode("cp949")
            col = next((c for k, c in wanted.items() if k in name), None)
            if col is None:
                continue
            for i, line in enumerate(z.read(info).decode("cp949", "replace").splitlines()):
                p = line.split("\t")
                if i == 0 or len(p) <= col:
                    continue
                try:
                    n = int(p[col].strip().replace(",", ""))
                except ValueError:
                    continue
                word = re.sub(r"\d+$", "", p[1])
                if "단어" in name and p[3] in ("동", "형", "보") and word.endswith("다"):
                    word = word[:-1]
                if word and all(is_syllable(c) for c in word):
                    yield word, n


def tatoeba_words(path):
    """Maximal runs of Hangul syllables in the sentences: surface words."""
    for s in tatoeba_text(path):
        yield from re.findall("[가-힣]+", s)


# The bigram table (ko_bigram.bin). Symbols are the 2350 KS X 1001 syllables
# (code point order) and the word boundary, 2350; a word is ^ s1 .. sn $.
# Interpolated Witten-Bell with the unigram as the lower order. Layout, all
# little-endian: KO_SYMBOLS unigram costs (u8; the last is P($)), KO_SYMBOLS
# backoff costs (u8; -ln of T/(c+T), the mass a context leaves to the
# unigram), KO_SYMBOLS+1 u32 offsets into the entry list, then entries
# (u16 next symbol, u8 cost) sorted by symbol within a context. A pair not
# listed costs backoff(a) + unigram(b).
KO_SYMBOLS = 2351
# Pairs seen fewer than this many times (weight in the mixture, see
# korean_bigram) are dropped; 0 keeps all of them, 192 KB. Pruning to 1 would
# halve the table but costs about a fifth of the F detection on held-out words.
KO_BIGRAM_MIN = 0.0


def korean_bigram(cache, tatoeba=None, nikl=None, min_weight=None):
    ks = ks_syllables()
    assert len(ks) == 2350
    index = {c: i for i, c in enumerate(ks)}
    end = 2350
    if tatoeba is None:
        tatoeba = list(tatoeba_words(cache / "kor_sentences.tsv.bz2"))
    if nikl is None:
        nikl = list(nikl_words(cache / "nikl_freq_2002.zip"))
    min_weight = KO_BIGRAM_MIN if min_weight is None else min_weight

    def pairs(word):
        s = [index[c] for c in word if c in index]
        if len(s) != len(word):
            return  # a syllable outside KS X 1001: no pairs, like the unigram
        s = [end] + s + [end]
        yield from zip(s, s[1:])

    tat = collections.Counter(p for w in tatoeba for p in pairs(w))
    nik = collections.Counter()
    for w, n in nikl:
        for p in pairs(w):
            nik[p] += n
    tat_n, nik_n = sum(tat.values()), sum(nik.values())
    # Equal-weight mixture as for the unigram (Tatoeba is surface text but
    # small, the survey lists lemmas), in units of Tatoeba tokens.
    scale = tat_n
    weight = collections.Counter()
    for p, k in tat.items():
        weight[p] += 0.5 * k
    for p, k in nik.items():
        weight[p] += 0.5 * k * scale / nik_n
    uni_c = collections.Counter()
    for (a, b), k in weight.items():
        uni_c[b] += k
    uni_n = sum(uni_c.values())
    uni = [(1 - KO_UNIFORM) * uni_c[b] / uni_n + KO_UNIFORM / KO_SYMBOLS for b in range(KO_SYMBOLS)]

    kept = {p: k for p, k in weight.items() if k >= min_weight * 0.5}
    ctx_total = collections.Counter()
    ctx_types = collections.Counter()
    for (a, b), k in kept.items():
        ctx_total[a] += k
        ctx_types[a] += 1
    clamp = lambda p: min(255, max(0, round(-math.log(p) * SCALE)))
    rows = [[] for _ in range(KO_SYMBOLS)]
    for (a, b), k in sorted(kept.items()):
        t, c = ctx_types[a], ctx_total[a]
        rows[a].append((b, clamp((k + t * uni[b]) / (c + t))))
    out = bytearray(clamp(p) for p in uni)
    out += bytes(clamp(ctx_types[a] / (ctx_total[a] + ctx_types[a])) if ctx_total[a] else 0 for a in range(KO_SYMBOLS))
    offsets, n = [], 0
    for r in rows:
        offsets.append(n)
        n += len(r)
    offsets.append(n)
    for o in offsets:
        out += o.to_bytes(4, "little")
    for r in rows:
        for b, cost in r:
            out += b.to_bytes(2, "little") + bytes([cost])
    print(f"ko bigram: {len(kept)} of {len(weight)} pairs kept, {len(out)} bytes")
    return bytes(out)


# The syllable unigram (ko_syllable.bin): one cost byte per syllable 가..힣,
# KO_SYLLABLE_UNSEEN for one seen fewer than KO_SYLLABLE_MIN times, since a
# web corpus holds a few typos of any shape: of the 337 syllables outside
# KS X 1001 in it, 217 appear once and are mostly mojibake (괣, 퐙), while
# 똠 and 뷁 appear twice. Leipzig alone, so the table has one pinned source.
KO_SYLLABLE_UNSEEN = 255
KO_SYLLABLE_MIN = 2


def leipzig_words(path):
    """(word, frequency) for each Hangul run of the corpus's word list."""
    with tarfile.open(path) as t:
        member = next(m for m in t.getmembers() if m.name.endswith("-words.txt"))
        for line in t.extractfile(member).read().decode("utf-8", "replace").splitlines():
            p = line.split("\t")
            if len(p) >= 3 and p[2].isdigit():
                for w in re.findall("[가-힣]+", p[1]):
                    yield w, int(p[2])


def korean_syllables(cache):
    counts = collections.Counter()
    for w, n in leipzig_words(cache / "kor-kr_web_2020_1M.tar.gz"):
        for c in w:
            counts[c] += n
    total = sum(counts.values())
    out = bytearray()
    for code in range(0xAC00, 0xD7A4):
        k = counts[chr(code)]
        out.append(min(KO_SYLLABLE_UNSEEN - 1, round(-math.log(k / total) * SCALE)) if k >= max(1, KO_SYLLABLE_MIN) else KO_SYLLABLE_UNSEEN)
    seen = sum(1 for b in out if b != KO_SYLLABLE_UNSEEN)
    print(f"ko syllables: {seen} of 11172 seen, {total} tokens")
    return bytes(out)


def witten_bell(counts, ctx_of, lower):
    # Interpolated Witten-Bell: P = (c(h,w) + T(h) P_lower(w)) / (c(h) + T(h)).
    ctx_total = collections.Counter()
    ctx_types = collections.Counter()
    for key, k in counts.items():
        ctx_total[ctx_of(key)] += k
        ctx_types[ctx_of(key)] += 1

    def p(key):
        h = ctx_of(key)
        t, c = ctx_types[h], ctx_total[h]
        if c == 0:
            return lower(key)
        return (counts[key] + t * lower(key)) / (c + t)

    return p


def english(cache):
    words = collections.Counter()
    for s in tatoeba_text(cache / "eng_sentences.tsv.bz2"):
        words.update(re.findall(r"[a-z]+", s.lower()))
    # A word weighs 1 + ln(count): the model judges whether an unseen word
    # looks English, and raw token counts would make it a model of "the",
    # while counting each word once leaves `no` no likelier than a typo.
    n = 27
    tri = collections.Counter()
    for w, count in words.items():
        seq = [BOUNDARY, BOUNDARY] + [ord(c) - 97 for c in w] + [BOUNDARY]
        for i in range(2, len(seq)):
            tri[(seq[i - 2], seq[i - 1], seq[i])] += 1 + math.log(count)
    bi = collections.Counter()
    uni = collections.Counter()
    for (a, b, c), k in tri.items():
        bi[(b, c)] += k
        uni[c] += k
    total = sum(uni.values())

    def p_uni(key):
        return (uni[key[-1]] + 1) / (total + n)

    p_bi = witten_bell(bi, lambda k: k[0], p_uni)
    p_tri = witten_bell(tri, lambda k: k[:2], lambda k: p_bi(k[1:]))
    out = bytearray()
    for a in range(n):
        for b in range(n):
            for c in range(n):
                out.append(min(255, round(-math.log(p_tri((a, b, c))) * SCALE)))
    print(f"en: {len(words)} distinct words, {sum(tri.values()):.0f} weighted trigrams")
    return bytes(out)


def japanese(cache):
    """Kana bigram over the distinct readings of the Mozc dictionary.

    Symbols are the hiragana block ぁ..ん (U+3041..U+3093) and the word
    boundary. Readings holding anything else (ー, ゔ, digits) are skipped: the
    romaji interpreter never produces those. Each reading counts once, like an
    English word type; Mozc costs are not frequencies."""
    first, last = 0x3041, 0x3093
    boundary = last - first + 1
    n = boundary + 1
    readings = set()
    for name in MOZC_FILES:
        with open(cache / f"mozc_{name}", encoding="utf-8") as f:
            for line in f:
                r = line.split("\t", 1)[0]
                if r and all(first <= ord(c) <= last for c in r):
                    readings.add(r)
    bi = collections.Counter()
    uni = collections.Counter()
    for r in readings:
        seq = [boundary] + [ord(c) - first for c in r] + [boundary]
        for a, b in zip(seq, seq[1:]):
            bi[(a, b)] += 1
            uni[b] += 1
    total = sum(uni.values())

    def p_uni(key):
        return (uni[key[-1]] + 1) / (total + n)

    p_bi = witten_bell(bi, lambda k: k[0], p_uni)
    out = bytearray()
    for a in range(n):
        for b in range(n):
            out.append(min(255, round(-math.log(p_bi((a, b))) * SCALE)))
    print(f"ja: {len(readings)} distinct readings, {total} bigrams")
    return bytes(out)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--cache", type=pathlib.Path, required=True)
    ap.add_argument("--update", action="store_true", help="accept downloads whose SHA-256 differs from EXPECTED")
    args = ap.parse_args()
    fetch(args.cache, args.update)
    OUT.mkdir(parents=True, exist_ok=True)
    tables = [
        ("ko_bigram.bin", korean_bigram(args.cache)),
        ("ko_syllable.bin", korean_syllables(args.cache)),
        ("ko_particle.txt", particles(args.cache / "nikl_freq_2002.zip")),
        ("en_trigram.bin", english(args.cache)),
        ("ja_bigram.bin", japanese(args.cache)),
    ]
    for name, data in tables:
        (OUT / name).write_bytes(data)
        print(f"wrote {OUT / name} ({len(data)} bytes)")


if __name__ == "__main__":
    main()
