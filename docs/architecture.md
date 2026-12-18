# NullIME 구조

스펙은 `docs/spec.md`에 있다. 이 문서는 엔진과 플랫폼 구현 사이의 경계를 정한다.

## 디렉터리

```
Cargo.toml                 workspace
crates/nullime-engine      순수 Rust 엔진. 플랫폼 코드 없음.
crates/nullime-types       엔진과 프런트엔드가 주고받는 타입(키, `Response`). 엔진을 링크하지 않는 Windows 호스트가 쓴다.
crates/nullime-wasm        wasm-bindgen 바인딩. 웹 데모가 쓴다.
web/                       웹 데모. 정적 HTML + wasm-bindgen 산출물
platform/windows           TSF 텍스트 서비스 DLL (Rust, `windows` 크레이트). 엔진은 실행 중에 엔진 DLL에서 읽는다.
platform/windows-engine    Windows 호스트가 읽는 엔진 DLL. 엔진을 C 함수로 내보낸다.
crates/nullime-ffi         UniFFI 바인딩(proc-macro). macOS 입력기가 쓴다.
platform/macos             InputMethodKit 입력기 NullIME.app의 Swift 소스와 Info.plist. Cargo 크레이트가 아니다.
scripts/build-macos.sh     cargo + swiftc로 target/macos/NullIME.app을 만든다.
tools/nullime-dict         일본어 사전 애셋 변환기와 정확도·지연 측정 도구. 배포물에 들어가지 않는다.
```

macOS 입력기(InputMethodKit)는 UniFFI 바인딩으로 엔진을 쓴다 (D21). 아래 "macOS".

## 키 모델

플랫폼은 물리 키를 US QWERTY 기준 문자로 바꿔서 엔진에 넘긴다. OS 자판 배열과 무관하게 같은 키는 같은 값이 된다.

```rust
pub enum Key { Char(u8), Space, Enter, Backspace, Left, Right, Up, Down, Tab, Other }
pub struct KeyEvent { pub key: Key, pub shift: bool, pub modifier: bool /* Ctrl/Alt/Cmd */ }
```

`Char`는 US QWERTY의 인쇄 가능 ASCII(0x21..=0x7E)다. 영문자는 소문자로 넘기고 Shift는 `shift`로 전달한다 (두벌식 쌍자음 때문). 숫자·문장부호는 Shift가 적용된 결과 문자로 넘긴다 (예: Shift+1 → `!`). 그 밖의 키는 `Key::Other`로 넘긴다.

숫자·문장부호도 키 입력열에 들어간다 (D13). 모든 언어 해석은 그 문자를 그대로 출력한다.

## 엔진 응답

```rust
pub struct Response {
    pub handled: bool,      // false면 플랫폼이 원래 키를 앱에 그대로 넘긴다
    pub commit: String,     // 앱에 삽입할 확정 텍스트 (비어 있을 수 있음)
    pub preedit: Option<Preedit>, // None이면 조합 창을 닫는다
}
pub struct Preedit {
    pub segments: Vec<Segment>, // 칸 목록. 이어 붙이면 조합 창 텍스트
    pub focused: usize,         // 좌우 화살표로 움직이는 칸
}
pub struct Segment {
    pub text: String,
    pub lang: Lang,                 // En | Ko | Ja
    pub candidates: Vec<Candidate>, // 상하 화살표 대상
    pub selected: usize,
}
pub struct Candidate {
    pub text: String,
    pub lang: Lang,
    pub cost: Option<i32>, // 일본어 변환 비용(낮을수록 그럴듯함). 그 밖의 후보는 None
}
```

serde로 내보낼 때 `cost`가 `None`이면 필드를 생략한다.

키별 동작:

- `Char`: 키 입력열에 추가하고 다시 해석한다 (D4). `handled = true`.
- `Space`, `Enter`: 조합 중이면 마지막 칸을 끝난 단어로 다시 고른 뒤(아래 "해석") 각 칸의 선택 후보를 이어 붙여 `commit`으로 내고 `handled = false` (D5: 키 자체는 앱이 받는다). 조합 중이 아니면 `handled = false`.
- `Backspace`: 조합 중이면 마지막 키 입력을 취소한다 (D9). 비면 조합을 끝낸다. 조합 중이 아니면 `handled = false` (D10).
- `Left`/`Right`: 조합 중이면 `focused` 이동 (D8). 아니면 `handled = false`. 캐럿이 맨 끝일 때의 `Right`는 조합을 끝낸다(아래).
- `Up`/`Down`: 조합 중이면 포커스된 칸의 `selected` 이동 (D8). 아니면 `handled = false`.
- `Tab` (D26): 조합 중이면 포커스된 칸의 언어를 일본어 → 영어 → 한국어 → 일본어 순으로 바꾸고 그 언어의 1순위 후보를 `selected`로 한다. 읽기가 없는 언어는 건너뛴다. 영어는 후보에 없으면 친 키 그대로를 후보로 덧붙인다. 칸은 Up/Down처럼 고정되어, 이어서 치는 키는 새 칸이 되고 고른 언어가 유지된다. 그 칸의 키 사이에 키를 넣거나 지우면 고정이 풀려 디코더가 다시 고른다. Space/Enter 확정은 보이는 텍스트 그대로다 (D23). 조합 중이 아니면 `handled = false`.
- `Other` 또는 `modifier = true`: 조합 중이면 확정 텍스트를 내고 `handled = false`.

구현에서 정한 세부 (엔진 구현 시 추가):

- `Char`로 대문자 `A`-`Z`가 오면 소문자 + `shift = true`로 바꿔 받는다.
- `Left`는 왼쪽 끝에서 멈춘다. 칸이 하나여도 조합 중이면 `handled = true`다 (앱 커서가 움직이지 않게). 캐럿이 오른쪽 끝일 때의 `Right`는 `reset()`처럼 확정한다(마지막 칸을 끝난 단어로 다시 고른 뒤 `commit`). 응답은 `handled = true`, `preedit = None`이다. 키를 먹으므로 앱 커서는 확정 텍스트 뒤에 그대로 있다.
- `Up`/`Down`은 후보 목록의 끝에서 반대쪽 끝으로 돌아간다. `Down`이 다음 후보다.
- 백스페이스로 조합이 비면 `Response { handled: true, commit: "", preedit: None }`이다.
- `reset()`의 응답은 `handled = false`이고 `commit`에 확정 텍스트를 담는다. 조합 중이 아니면 `commit`은 빈 문자열이다.
- 키 입력 뒤에는 `focused`가 마지막 칸으로 간다.

## 해석 (lattice)

- 키 입력열 `keys[0..n]`의 모든 구간 `keys[i..j]`에 대해 각 `Interpreter`(영어, 두벌식, Romaji+한자)가 후보를 낸다.
- `Scorer` 트레이트가 후보 점수를 매긴다 (D7: 교체 가능). MVP scorer `BaselineScorer`는 아래 "점수"의 언어 모델을 쓴다.
- 동적 계획법으로 최고 점수 경로를 고른다. 그 경로의 구간들이 칸이 된다. 칸이 늘수록 벌점을 준다.
- 칸 경계가 한 단어 안(영문자 키와 영문자 키 사이)에 떨어지면, 앞뒤 칸의 언어에 따라 벌점을 준다 (`Scorer::mid_word_switch_penalty`).
  - 이 벌점이 없으면 단어 목록에 없는 영어 단어가 따로따로 점수가 높은 한글·가나 조각으로 쪼개진다 (`Signing` → `냐후|in|g`).
  - 한 글자 run 안에서 한국어와 일본어가 붙으면(어느 쪽이 먼저든) `KO_JA_GLUED`(10)를 낸다. 두 문자를 띄어 쓰지 않고 붙여 치는 사람은 없다. 다른 전환처럼 5를 받을 때, 한국어 문맥(`지난 `) 뒤 `audio-to-midi`가 `명|異オートーみぢ`로 나와 영어를 0.3 앞섰다. 일본어 읽기는 하이픈을 장음 `ー`로 읽어 하이픈 복합어 전체를 한 칸으로 삼킨다. `mixed.tsv`의 `## hyphen-compound`가 잰다.
  - 벌점이 앞 칸의 언어에 달려 있으므로, 위치마다 최고 경로 하나가 아니라 마지막 칸의 언어별로 최고 경로를 하나씩 둔다.
  - `BaselineScorer`는 한국어 → 한국어, 일본어 → 일본어를 벌점 없이 둔다. 같은 문자 체계 안에서는 끊는 위치에 따라 음절 조합이 달라지기 때문이다. 영어 뒤 한국어(`Rustfmf` → `Rust를`)와 일본어(`Rustwo` → `Rust|を`)는 조사로 보고 그 칸을 다시 매긴다. 한국어 칸의 확률을 `0.999 × P_조사(칸) + 0.001 × P_음절(칸)`으로 바꾸고, 벌점은 그 로그 차이다 (아래 "점수"). 조사가 아닌 한국어는 ln 0.001 ≈ -6.9를 더 치른다. 이것이 없으면 흔한 음절이 약한 영어 단어에서 떨어져 나가고(`http` → `ht|세`), 영어처럼 보이는 앞부분이 한국어 단어에서 떨어져 나간다(`Ehaqkdrkrgk` → `Eha|방각하`). 영어 뒤 일본어도 같은 꼴이다. 조사 모델은 조사 14개(`は が を に へ と で も の から まで より や か`)에 고르게 나눈 확률이다. 조사 칸의 점수는 `ln(0.999 / 14 + 0.001 × P_가나(칸))` + 키 수 × ln 26 하나뿐이고, 일본어 칸의 -6과 사전 증거는 받지 않는다. 그래서 조사 점수가 사전의 조사 비용에 달리지 않는다 (`の`의 경로 비용: 표본 사전 4300, Mozc 1601). 대신 벌점 5를 더 받는다. 4.9보다 작으면 `node`가 `no|で`가 되고, 5.4보다 크면 `GitHubni`가 영어로 남는다. 조사가 아닌 일본어의 벌점은 -ln 0.001 + 5 ≈ 11.9다. 영어 → 영어(`Testing` → `Test|in|g`)를 포함한 나머지는 벌점 5를 준다.
  - 영어 뒤 조사 할인은 앞 영어 run이 영어로 믿을 만할 때만 준다 (`Scorer::mid_word_switch_after`, `BaselineScorer::believable_english`). run은 칸 시작 바로 앞의 영문자·숫자 키 연속이다(`decode::run_start`). 믿을 만함은 Shift 키나 숫자가 있거나, 키가 `EN_BELIEVABLE_MIN_KEYS`(2)개 미만이거나, 단어 목록 `data/en_words.txt`에 있을 때다. 아니면 조사 할인 대신 `MID_WORD_SWITCH`(5)를 낸다. 사용자가 `애초에`(`dochdp`)를 쳤는데 `doch에`가 나왔다. `doch`+`에`(1.55)가 `애초에`(0.80)를 0.75 이겼고(`에`가 조사로 4.14), 벌점 5에서 `애초에`가 약 6 앞선다. 영어 언어 모델 점수로는 못 가른다(`doch` +0.41이 `git` -1.98, `api` -2.85, `node` -0.47보다 높다). 한 글자 run은 늘 믿는다(`30mWma` → `30m쯤`에서 `m`). 두 글자 `ch`는 목록에 없어 `chrhksms`가 `초과는`이다. Shift 걸린 ㅂㅈㄷㄱㅅ 키(`Q W E R T`) 하나에 모음 키 하나인 두 글자 run(`tense_syllable`)은 된소리 한 음절이므로 Shift와 목록 검사를 건너뛰고, 목록 보너스도 받지 않는다. `Emsms`가 `Em는`으로 나왔다(`em`이 단위로 목록에 있고 Shift가 있어서였다). 이제 `뜨는`이 나오고, `Gosms` → `Go는`, `Qtsms` → `Qt는`은 그대로다. `mixed.tsv`의 `## tense-syllable`이 잰다. 숫자 식별자 경계(`identifier_switch_penalty`)는 이 규칙을 안 탄다. 단어 목록은 Tatoeba 영어 문장 상위 10000단어와 3글자 이상 5회 이상 나온 단어(CC BY 2.0 FR, `NOTICE`)에 `SAMPLE_WORDS`, `CLI_WORDS`와 손으로 적은 소문자 개발 용어(`api json git node` 등)를 합친 소문자 한 줄 한 단어 파일이다(275,925 바이트, 32,583단어). 알려진 한계: 목록에 든 일반 영어 단어와 겹치는 한국어는 그대로 졌던 쪽이다(`dochfmf` → `애초를`은 `doch를`이 아니다). 다만 영어 run과 조사 키를 이어 읽은 것이 한국어 사전(`ko_dict.txt`) 단어이면 조사 할인을 주지 않는다(`reads_as_ko_dict_word`). `IPA로 goeh`가 `IPA로 go도`로 나왔다. `go`는 목록 단어이고 `도`는 조사라 할인을 받았다. 사전 가산은 활용형(`e`)을 단어 맨 앞에서 세지 않으므로 `해도`는 그 할인을 못 이겼다. `gosms`는 `해는`이 사전에 없어 그대로 `go는`이다. `mixed.tsv`의 `## ko-vs-en-particle`이 잰다. 두벌식으로 읽을 때 초성 없는 모음 낱자모가 나오는 run도 믿는다(`has_lone_vowel`). 한국어를 쓰는 사람은 그런 글자를 치지 않기 때문이다. `idleioaus`가 `idleio`(`ㅑ이댜ㅐ`)+`면`이어야 하는데 전체가 영어 한 칸(-7.80)으로 남았다. `면`·`이면`이 조사 표와 사전에 없어 할인이 없었고, 할인이 있어도 `idleio`가 믿을 만하지 않아 `MID_WORD_SWITCH`로 바뀌었다. 끝 낱자음은 다음 음절에 붙으므로 보지 않고, `doch`(`애초`)는 모음 낱자모가 없어 `애초에`가 그대로다. `면`·`이면`은 `ko_dict.txt`에 어미로 올렸다. `mixed.tsv`의 `## en+ko-conditional`이 잰다. 명사로 쓰지 않는 영어 기능어(`english::FUNCTION_WORDS`: so too to do does did the an than but of at by) 뒤에도 조사 할인을 주지 않는다(`function_word`). 조사는 명사에 붙는데 이 단어들은 목록에 있어 믿을 만한 영어로 통과했다. `내에서`(`sodptj`)가 `so에서`로 나왔고 `애에게`(`dodprp`)는 `do에게`, `새에서`(`todptj`)는 `to에서`였다. 한국어 글에서 키워드·필드·스위치 이름으로 명사처럼 쓰는 단어(`if문`, `for문`, `on으로`, `from절`, `this가`)는 목록에 넣지 않는다. `mixed.tsv`의 `## function-word`가 잰다.
  - 개발 약어 보너스: 글자 삼중음절 점수가 무작위 키로 읽는 `gpt`(→ 헷), `xml`(→ 틔)은 단어 목록 보너스(`EN_WORD_BONUS` 3.0)를 못 받아 두벌식 읽기가 이겼다. `english::DEV_WORDS`(닫힌 목록: api gpt xml json html sql 등)를 `SAMPLE_WORDS`와 같이 보너스 대상으로 한다. `en_words.txt` 전체에 보너스를 주면 `anime`, `TTS`가 뒤집혀서 닫힌 목록만 쓴다. `xmldp` → `xml에`, `gpt` → `gpt`.
  - 긴 목록 단어 보너스: `audit`(→ 며얏), `metadata`(→ メタだた), `zucchini`(→ づっちに)처럼 목록 밖이거나 보너스가 없는 긴 영어 단어가 희귀 음절·가나 읽기에 졌다. 한국어 쪽 벌점은 `KO_RARE_PAIR` 바닥(-12)이 상한이고 영어 쪽은 목록 단어에 보너스가 없어서였다. 한국어에 희귀 음절 벌점을 더 주는 방법(`KO_RARE_EXTRA` 1.5·3.0)은 `v4fhd`, `cirk`를 깨뜨려 버렸다(롱·챠 같은 외래어 음절이 정당하다). 대신 `en_words.txt` 단어가 6글자 이상이면 `EN_LONG_WORD_BONUS`(6.0)를 준다(`SAMPLE_WORDS`·`DEV_WORDS`가 받는 `EN_WORD_BONUS`와 따로 더한다). 짧은 단어에는 주지 않아 `anime`, `TTS`는 그대로다. 3.0·4.0은 `zucchini`가 남고 6.0에서 `en_regress.tsv` 674/674다. `en_regress.tsv`의 `## en-extra`(목록 밖 단어 272개)가 잰다. `docs`는 짧아서 `DEV_WORDS`에 넣었다. 목록 단어는 3~5글자도 `en_words.txt`에 들어 있어야 영어 뒤 조사 할인(`believable_english`)을 받는다: `auditfmf`(audit+를)가 `며얏를`이었던 까닭은 5글자 `audit`가 목록에 없어서였다. 짧은 단어는 보너스를 안 받는다. `en_regress.tsv`의 `## en+particle`(30줄)이 잰다. 한국어 쪽: `tmffor`는 `슬`+`for`(0.17)가 `슬랙`(-5.0)을 이겼다(`for` +3 목록 보너스와 lm -7.5, `랙` lm -12.6; 전환 벌점 5는 부과됐지만 모자랐다). 외래어는 `ko_dict.txt`에 `w`로 적는다. 영어 동사 + 하다 활용(`killgodi` = kill해야, push했다, deploy하고)은 영어 단어가 `killgodi` 통째로 읽혀 이겼다. 어미 사전(품사 e)에 해·해야·해도·해줘·했·했다·했어·하려고·할게·할까·함 등 30여 형을 더해, 믿을 만한 영어 단어 뒤에서 조사처럼 `KO_DICT_AFTER_WORD` 할인을 받게 했다(새 코드 없음). `cargo`, `logo`, `ago`, `go`는 `believable_english`가 앞 영어 조각을 검사하므로 영어로 남는다. `en_regress.tsv`의 `## en+hada`(24줄)가 잰다. `gogo`는 `해해`로 읽는 쪽이 맞아 뺐다.
  - 숫자 식별자 뒤 한 키 영어 꼬리 금지: 한글 칸 바로 뒤에 `mid`(단어 중간)로 붙는 한 키 소문자 영어 칸은, 그 한 키를 앞 한글 칸에 합쳐도 한글이 같게 조합될 때(`decode::ko_join`) 쓰지 않는다. `v4fhd` → `v4로d`가 아니라 `v4롱`. 새 상수는 없다.
  - 글자 run 안에서 영어 → 한국어로 끊는 위치가 영어 단어인지는 점수로 가를 수 없다. 앞 칸의 영어 점수가 `GitHub` -2.08, `PR` -3.36(조사로 끊는 정상 사례)과 `nex` -2.85, `nod` -1.48(`nextjs` → `nex|선`, `nodejs` → `nod|던`)에서 겹친다. 조사 칸의 벌점도 `를` -1.87, `은` -1.25, `가` -1.12와 `선`·`던`(조사가 아니라 ln 0.001 = 6.9)로 이미 갈린다. 그런데 `nextjs` 전체를 영어로 읽는 점수가 -8.58이라(`next` -0.72, 글자 trigram이 `js` 꼬리에 7.9를 물린다) 조사가 아닌 칸을 치르고도 `nex|선`(-9.23, 칸 벌점 포함 전체 -10.08 대 -9.23)이 이긴다. `vuejs`는 한국어 한 단어 `펴던`(+0.29)이 영어(-12.08)를 이기고, `threejs`는 `속ㄷ던`(-2.69)이 영어(-6.32)를 이긴다. 그래서 `BaselineScorer`는 `<이름>js`를 영어 목록으로 둔다(`scorer::JS_STEMS`: next node react vue three nest express angular nuxt ember backbone meteor). 목록의 이름은 `js` 꼬리를 trigram에 묻지 않고 이름 부분만 점수 매긴다(`nextjs` -8.58 → +5.8, `vuejs` -12.08 → +6.4). 목록이 닫혀 있는 까닭은 `js`가 한국어 `ㅓㄴ`이기 때문이다. 아무 `js` 꼬리를 공짜로 두면 `anejs`(무던, +3.92)가 영어(+6.7)로 읽힌다. `mixed.tsv`의 `## js` 그룹이 이것을 잰다.
- 각 칸의 후보 목록은 같은 구간에 대한 모든 언어의 후보를 담는다. 맨 앞은 경로가 고른 후보다. 언어 전환 벌점 때문에 이 후보가 구간 안에서 점수가 가장 높지 않을 수 있다. 나머지는 점수순이다.
- 사용자가 상하 화살표로 고른 칸은 고정된다. 이후 키 입력은 마지막 고정 칸 뒤 구간만 다시 해석한다. 백스페이스가 고정 칸 안으로 들어가면 그 칸의 고정을 푼다.
- 마지막 고정 칸 앞에 있는 고정되지 않은 칸도 다시 해석하지 않는다. 마지막 고정 칸까지가 통째로 굳는다.
- 한 칸은 최대 32 키 입력이다 (`decode::MAX_SPAN`).
- 마지막 칸은 아직 치는 중인 단어다. 조합 창에 보일 경로를 고를 때는 그 칸 점수에 `Scorer::unfinished_bonus`를 더한다. 그 단어로 끝날 확률 대신 그 단어로 시작할 확률로 매기는 것이다. 이것이 없으면 키마다 단어가 거기서 끝난다고 보고 매겨서, 치는 동안 언어가 오락가락한다 (`world`: `w` → `재` → `wor` → `재기` → `world`). 확정(스페이스, 엔터, 그 밖의 확정 키, 오른쪽 끝, `reset()`)은 미리보기 그대로다(D23). 마지막 칸을 끝난 단어로 다시 고르지 않는다. 사용자가 상하 화살표로 고른 후보도 그대로 확정된다. 그래서 `sudo`는 미리보기와 확정이 모두 `sudo`다(전에는 확정이 `녀애`였다). 대신 전에 다시 고르기로 맞던 `tokyo`(미리보기 `ときょ`)와 `GitHubni`(미리보기 `GitHubni`, 바라는 값 `GitHubに`)는 `mixed.tsv`에서 틀린다. 이 둘은 미리보기를 고쳐야 하며 따로 할 일이다.
  - lattice는 위치마다 끝난 단어로 본 최고 경로(`nodes`)와, 마지막 칸만 치는 중으로 본 최고 경로(`open`)를 언어별로 둔다. `open` 경로도 그 앞은 `nodes`를 따른다.
  - `mixed.tsv`에서 앞서 친 키의 언어를 바꾼 키는 551개 중 147개(표본 사전)·155개(Mozc)에서 100개·102개로 줄었고, 정확도는 그대로다(Mozc 49/54). 남은 것은 주로 끝에 남은 로마자 자음이다 (`私はh`가 `私は|h` 영어 칸이 된다).
- 문맥: `Engine::set_context(커서 앞 텍스트)`가 그 텍스트의 마지막 글자의 언어(라틴 문자 En, 한글 Ko, 가나·한자 Ja)를 기억한다. 다음 조합의 첫 칸이 그 언어와 다르면 `Scorer::context_switch_penalty`를 뺀다(`BaselineScorer`는 3). 엔진은 자기가 확정한 텍스트로 문맥을 갱신한다. 조합 중에는 시작할 때의 문맥을 쓴다. 그래서 `sudo`는 영어 뒤에서 `sudo`, `go`는 한국어 뒤에서 `해`가 된다. 영어 문맥 뒤 한국어 읽기는 첫 칸의 키가 믿을 만한 영어가 아니면(`believable_english`) 이 벌점을 안 낸다(`Scorer::context_switch_after`). `the zhem`이 `the zhem`으로 나왔다(코드 -3.48 대 영어 -2.34). 벌점을 빼면 코드가 1.86 앞선다. 단어 목록에 든 `sudo`, `npm`, `git`은 그대로 영어다. 반대로 한국어 문맥 뒤 영어 읽기는 첫 칸의 두벌식 읽기에 말뭉치에 없는 음절(`ko_syllable.bin`에 없는 KS X 1001 밖 음절)이 있으면 이 벌점을 안 낸다(`has_unseen_syllable`). 한국어를 쓰는 사람은 그 음절에서 끝내지 않기 때문이다. `지난 vox`가 `지난 퍁`으로 나왔다. `퍁`은 받침이 다음 음절로 넘어갈 치는 중 보너스 7.8을 받아 `vox`보다 0.7 뒤졌는데, 벌점 3이 이것을 뒤집었다. `vox`에 모음을 더 치면 그대로 `패턴`이 된다. 웹 데모는 조합을 시작하는 키마다 캐럿 앞 텍스트를 넘긴다. Windows와 macOS는 조합이 시작될 때 앱에서 읽은 캐럿 앞 텍스트를 넘긴다(아래 각 절). Windows는 문서 포커스가 바뀌면 문맥을 비운다. 벌점이 4 이상이면 `npm install gndp`의 `후에`가 `gn에`로 무너진다. 첫 칸이 문맥 언어를 떠났다가 다음 칸에서 조사 할인(전환 비용 0 미만)으로 문맥 언어로 돌아오면, 그 첫 칸은 문장 안에 박힌 단어라 이 벌점을 돌려준다(`Lattice` 의 `refund`). `언어 gosms`가 `언어 해는`이었다: `go는`이 문맥 없이 이기는 차이(약 2.4)를 벌점 3이 뒤집었다. 반대 방향(문맥이 준 가산을 둘째 칸에서 되돌림)과 같은 자리에서 처리한다. `mixed.tsv`의 `## embedded-word`가 잰다.
  - 기호 뒤 단어: 커서 바로 앞이 ASCII 문장부호(공백·숫자·문자가 아닌 것)면 다음 단어는 기호에 붙은 단어로 본다(vim `:wq`, `./configure`, `--force`). 이때 문맥의 언어는 쓰지 않고, 첫 칸이 영어가 아니면 `Scorer::symbol_switch_penalty`를 뺀다(`BaselineScorer`는 7). 엔진은 빈 상태에서 앱에 넘긴 문자(D13)로도 문맥을 갱신한다: 문장부호면 기호 문맥이 되고 숫자는 기호 문맥을 푼다. 스페이스·엔터는 빈 상태든 조합 중이든 기호 문맥을 푼다. 닫는 표시(`) ] }` `"` `'` `%`)는 기호 문맥이 아니라 `Context::closing`을 켠다. 한국어 첫 칸이 등록된 조사나 사전 단어(`ko_particle`, 명사 'w' 제외)면 `Scorer::closing_switch_penalty`가 영어 뒤와 같은 `korean_after_word`(최대 7)를 빼서 `)fh`가 `)로`가 된다. 그 밖의 읽기는 기호 벌점 그대로라 `)for`, `)the`, `)desu`는 안 바뀐다. 여는 표시 `( [ {`는 스페이스처럼 기호 문맥을 풀고, 그 앞 텍스트의 언어 문맥만 남긴다: 괄호 안은 어느 언어로든 새 구절을 연다(`(qha`는 `(봄`, `(fh`는 `(로`, `print(dkssud`는 `print(안녕`). 기호 문맥이던 때는 `(qha`가 `(qは`였다. `mixed.tsv`의 `## after-opening-mark`가 잰다. 따옴표 `"` `'`는 줄 처음이나 공백·여는 괄호 뒤면 여는 표시이고(`"todfir`는 `"생략`), 단어 뒤면 닫는 표시다(`"test"fh`는 `"test"로`). `%`는 숫자를 단위처럼 닫아 조사가 붙는다(`100%dp`는 `100%에`). `mixed.tsv`의 `## quote-and-percent`가 잰다. `mixed`·`ko_regress.tsv`의 `## after-closing-mark`가 잰다. 조합 중이면 먼저 확정 텍스트의 문맥을 만든다(공백이 뒤따르므로). 이것이 없으면 `:`가 앱으로 간 뒤 `q`가 `ㅂ`으로 시작해 `:q`가 `:ㅂ`로 보였다. 7은 `:wq`의 조합 창이 영어로 보이는 최소값이다(한국어 칸 대 영어 칸의 우위: `:q` 2.0, `:w` 1.1, `:wq` 6.8(조합 창) / 1.5(확정)). 위쪽 한계는 가드 `"dkssud"`(한국어 우위 18.3 + 4)와 `(dlwp)`(21.8 + 4)로 22 근처다. `mixed.tsv`의 `## symbol` 그룹이 이 둘을 잰다.
  - 셸 명령어: 영어 문맥 뒤 첫 칸이 `english::CLI_WORDS`(`cmd`, `rm`, `dir`, `cp`, `du` 같은 명령어와 인자, 대소문자 무시)와 같은 영어 후보면 벌점 대신 10을 더 준다(값이 음수인 벌점). 글자 trigram은 이 단어들을 아무 키나 친 것으로 보아 두벌식 읽기(`층`, `그`, `약`, `체`, `여`)가 이긴다. `cmd`는 `층`보다 11.1 낮아서 8.1보다 작으면 `open cmd`가 `open 층`이 된다. 문맥이 없거나 한국어면 주지 않으므로 `아파트 cmd`는 `아파트 층`이다.
  - 숫자가 낀 식별자: 숫자 덩어리 앞뒤에 모두 소문자 영문자가 붙어 있으면(`slf4j`, `log4j`, `k8s`, `i18n`) 그 영문자·숫자는 한 토큰이다(`decode::identifier_boundary`, `identifier_inside`). 한국어·일본어 칸이 그런 구간을 통째로 덮으면 `Scorer`의 `identifier` 항으로 8을 빼고, 그 토큰 안의 경계도 언어 조합과 관계없이 `Scorer::identifier_switch_penalty`(`BaselineScorer`는 8)를 뺀다. 한국어 → 한국어는 단어 안 경계 벌점이 0이라 `slf|4ㅓ`를 막지 못하기 때문이다. 단, 영어 뒤 경계에서 다음 칸이 조사로 읽히면(`v4|로`, `ec2|로`, `s3|에`, `k8s|를`) 8을 빼지 않고 `Rust|를`과 같은 영어 → 조사 전환 벌점(`mid_word_switch_penalty`)만 낸다. 조사가 아닌 읽기(`slf|4ㅓ`)는 그대로 8이다. `mixed.tsv`의 `## alnum-particle`이 잰다. 이것이 없으면 `slf4j`는 `닐4ㅓ`로 확정됐다(조합 창은 `닐|4j`). 8은 `slf4j`가 영어로 남는 최소값 6 근처의 여유다(5에서는 `닐4ㅓ`, 6에서 `slf4j`). 숫자 앞에 문자가 없는 `3cmd`(→ `3층`)와 숫자 뒤가 문자가 아닌 `rk0.1mm`, 숫자로 끝나는 `mp3`·`h264`·`utf8`은 건드리지 않는다. `mixed.tsv`의 `## alnum` 그룹이 이를 잰다. 남은 한계: `10cmwjdeh`(→ `10츠정도`)는 숫자 앞에 문자가 없어 이 규칙 밖이다.
  - 통째 영어 단어: 칸의 키(마지막 영문·숫자가 아닌 키 뒤부터)가 모두 소문자이고 2글자 이상일 때 `Lattice::extend`가 그 전체를 한 영어 칸으로 읽은 경로를 따로 둔다. `en_known`(목록의 영어 단어, `npx`)이면 최고 경로가 완성 음절 없는 낱자모 경로일 때만 그 경로를 +1로 앞세운다(`Scorer::known_word`, `jamo_only`). `english::DEV_WORDS`에 등록된 단어(`rustfmt`, `tmux`, `monorepo`)이면 `Scorer::registered_word`가 참이라 어떤 분할·다른 언어 읽기보다도 앞선다(+1, `jamo_only` 검사 없음). 둘 다 칸이 그 단어와 정확히 같을 때만이라, 키가 더 들어와 `restart`처럼 길어지면 영향이 없다.
  - 대소문자: 한글에서 Shift가 다른 자모를 내지 않는 글자(qwertop 밖)를 Shift로 치면 그 키는 한국어 글자가 아니라는 증거다(`SNS` → `눈`이 아니다). 한국어·일본어 칸이 그런 키를 덮으면 `Scorer`의 `case` 항으로 `SHIFT_NON_KOREAN`(8)을 뺀다. 일본어 로마자는 Shift 키가 아예 없으므로 일본어 칸은 qwertop을 포함해 Shift로 친 글자가 하나라도 있으면 물고, 그 칸은 조사 할인(`japanese_after_word`)도 받지 않는다. 조사 할인이 조사로 읽은 점수와의 차이라서 `case` 벌점을 도로 돌려주었기 때문이다: `scrollTo`가 `scroll|と`였다(`と`의 switch가 -1.6에서 -9.6이 되어 벌점 8을 상쇄). `mixed.tsv`의 `## shift-ko` 끝 camelCase 가드가 잰다. qwertop은 ㅃㅉㄸㄲㅆㅒㅖ가 되므로 중립이다(`dkTek` → 았다, `Qkffl` → 빨리). 4.5에서 `SNS`가, 5에서 `SNSdp`(SNS에)가 영어로 뒤집히고 14까지 다른 줄은 깨지지 않는다. 8은 그 위의 여유 3이다. `mixed.tsv`의 `## case` 그룹이 이를 잰다. 전부 Shift로 친 약어가 한국어 명사에 붙는 `DJzkwm`(DJ카즈)은 `어카즈`로 읽혔다. `어카즈`가 -12.83, `DJ|카즈`가 -14.74로 1.9 졌는데, 비조사 한국어가 영어 뒤에서 내는 switch(`-ln KO_NON_PARTICLE` ≈ 6.9)가 단어 경계의 `CONTEXT_SWITCH`(3.0)보다 3.9 비쌌기 때문이다. 약어(`acronym_run`: Shift로 친 2글자 이상, Shift 자모 없는 키 포함, `RJ` 같은 된소리 제외) 뒤의 비조사 한국어는 `mid_word_switch_after`에서 switch를 3.0으로 깎아 `DJ카즈`가 -10.84로 약 2 앞선다(`## acronym-then-korean-noun`). 반대쪽도 있다. 영어 칸이 소문자 한 글자(`i` 제외) 바로 뒤에 대문자가 오는 단어로 시작하면(`dO`, `dOr`) `mid_word_capital` 항으로 `MID_WORD_CAPITAL`(8)을 뺀다. 영어 camelCase는 소문자 2글자 이상 부분 뒤에서 끊고(`getElementById`, `macOS`, `GitHub`) `iPhone`·`iOS`는 `i` 접두사라서, 한 글자 뒤의 Shift qwertop 키는 ㅒ·ㅖ·쌍자음이다. 벌점 전에는 `dO`에서 영어가 한국어를 6.75, `dOr`에서 0.47 앞서서 `얘기야`를 치는 동안 미리보기가 `dO`, `dOr`로 깜빡였다. 벌점 후 `dO`는 한국어가 1.25, `dOr`는 7.53 앞선다. `mixed.tsv`의 `## shift-ko` 그룹이 접두사별로 잰다.
- 해석은 점진적이다 (`decode::Lattice`). 위치 j까지의 최고 경로는 `keys[..j]`에만 달려 있으므로, 키 하나를 더하면 그 키에서 끝나는 구간(최대 32개)만 계산하고 백스페이스는 마지막 노드를 버린다. 고정 칸이 바뀌어 다시 해석할 시작점이 달라지면 그 뒤를 새로 계산한다. 결과는 매번 처음부터 해석한 것과 같다.
- 어떤 해석기도 읽지 못한 구간은 키를 입력한 그대로(`En`) 낮은 점수(키당 -10)의 후보 하나로 둔다. 그래서 모든 칸은 후보가 하나 이상이다.
- 교체 지점: `Interpreter`(구간 → 후보, 언어별 선호 순서), `Scorer`(`score(strokes, candidate, rank)`는 높을수록 좋은 점수, `explain(strokes, candidate, rank)`는 그 점수를 합이 같은 이름 붙은 항으로 나눈 것이고(기본은 항 하나), `unfinished_bonus(strokes, candidate)`는 마지막 키 입력에서 끝나는 칸이 영문자 키로 끝날 때 조합 창 경로에만 더하는 값(기본 0)이며, `segment_penalty()`와 `mid_word_switch_penalty(prev, strokes, next)`는 경로 점수에서 빼는 벌점이며 뒤의 것은 단어 안 경계에서만 불린다. `next`는 뒤 칸의 후보, `strokes`는 그 칸의 키 입력이고, 그 칸을 다시 매기는 경우 음수일 수 있다), `kanji::Dictionary`·`kanji::Connection`(아래 "일본어 변환"). `Engine::with_parts(interpreters, scorer)`로 갈아 끼운다.

### 점수

- 한국어와 영어 후보는 같은 눈금을 쓴다. 언어 모델의 자연로그 확률에 영문자 키마다 ln 26을 더한 값, 곧 "아무 키나 친 것"보다 몇 배 그럴듯한지의 로그다. 그래서 같은 키의 한국어 읽기와 영어 읽기를 바로 비교한다.
- 한국어 칸끼리의 경계(`decode::ko_join`): 한국어 → 한국어 경계는 벌점이 없지만, 두 칸을 따로 조합한 글자를 이어 붙인 것이 합친 키를 조합한 것과 같을 때만 놓을 수 있다. 아니면 받침이 앞 음절에서 떨어져 나가 `fhd`가 `롱`이 아니라 `로ㅇ`이 된다. 그런 경계는 격자에서 막는다(`## ko-join` 그룹, `ko_spans_join_final_consonant`). 알려진 한계: `v4fhd`는 `v4로d`다(`v4|롱`은 식별자 경계의 비조사 한국어라 8을 내고, `v4|로`는 조사라 싸다. 경계 점수 차 2.19로 진다).
- 한국어: 음절마다 ln P(음절 | 앞 음절)의 합 + 키 수 × ln 26 + 사전 가산 (D25). P는 KS X 1001 완성형 2350자의 음절 bigram이다 (`lm::ko_pair`, 문두·문말 경계 포함). 2350자 밖의 음절은 -15, 음절이 되지 못한 낱자모는 -12다. 2350자 안의 음절은 bigram이 -17, -18.5까지 내려가도(`챠`) `KO_RARE_PAIR`(-12)보다 낮게 치르지 않는다. 또 단어 목록(`en_words.txt`, `SAMPLE_WORDS`, `DEV_WORDS`)에 없는 소문자 영어 단어(3글자 이상, 숫자가 든 후보 제외, `JS_STEMS` 제외)는 `EN_UNKNOWN_WORD`(6)를 더 치른다. `cirk`가 trigram으로 +11.2라서 `가챠가`(`rkcirk`)와 `챠가`를 영어가 이겼다. 식별자(`slf4j`)와 두 글자(`vs`, `fd`)는 제외한다. 한 칸이 끝날 때 문말 경계 비용은 `KO_END_WEIGHT`(0.5)배만 낸다. 입력이 아직 끝난 것이 아니라서, 1.0이면 `dlwp go`(이제 그)의 `그`가 영어에 진다. 사전은 `data/ko_dict.txt`(조사·의존 명사·자주 쓰는 어미·자립 명사 62개, `단어\t품사`: n 의존 명사, a 관형형 뒤에만 오는 의존 명사(수·체·척·듯 등), e 어미, w 자립 명사·외래어)다. 한 칸 안에서 앞에 다른 조각이 있는 사전 조각은 가산을 받는다(한 음절 `KO_DICT_BONUS_ONE` 2, 그 이상 `KO_DICT_BONUS` 3). 자립 명사(품사 w, `가챠`, `슬랙`)는 칸 맨 앞에서도 같은 가산을 받고(`rkcirk`의 `가챠가` +3), 두 음절 이상의 하다 활용형 어미(`해도`, `해서`, `했다`)도 칸 맨 앞에서 가산을 받는다(`goeh`가 `go`+`도` 3.13에 `해도` 약 1.5로 졌다. 한 음절 `해`는 빼서 `go`는 영어로 남는다). 자립 명사는 영어 뒤에서도 `KO_DICT_AFTER_WORD` 할인 없이 보통 전환 비용을 낸다. 조사(품사 p)는 칸 안에서 가산을 받지 않는다. 받으면 `skrkf xjdlek`이 `나가ㄹ`이 된다(`ㄹ`+`터`가 조사처럼 읽힌다). 사전의 `터이다` 같은 풀이는 `터`+`이다`로 갈라 읽으므로 따로 올리지 않는다. 사전은 영어 뒤 칸(`10cm|정도`)에서도 `KO_DICT_AFTER_WORD`(-6)로 조사 표 대신 쓰인다. 한계: Space가 조합을 끝내므로 공백 앞뒤로는 사전이 앞 칸을 못 본다(공백 뒤 의존 명사는 칸 안 규칙으로 못 올린다). 같은 낱자모 2개 이상의 묶음(`ㅋㅋㅋ`)과 흔한 초성 줄임말 목록(`ㅇㅋ ㄱㅅ ㅈㅅ ㅊㅋ ㅎㅇ ㅇㅈ ㅁㅊ ㅅㅂ ㅅㄲ ㅈㄹ ㅁㅊㄴ ㅆㄹㄱ`, `scorer.rs`의 `JAMO_ABBREVIATIONS`)으로 빈틈없이 나뉘는 후보(`ㅋㅋㅅㅂㅁㅊㅅㄲ`)는 낱자모마다가 아니라 한 토큰으로 -6이다. 목록이 닫혀 있어서 자음 키로만 된 영어(`svcgen`)는 영어로 남는다. 대가로 `ac`로 시작하는 영어 단어는 두 번째 키에서 잠깐 `ㅁㅊ`로 보인다(미리보기가 곧 확정값이라 미리보기만 따로 낮출 수 없다). 관형형 뒤에만 오는 의존 명사(품사 a)는 영어 뒤 할인을 받지 않는다: `acp`가 `a`+`체`였다. 이 후보는 따로 친 단어일 때만 그렇고, 음절 뒤에 붙으면(`아|ㄴㄴ`) 낱자모 값을 치른다. 단어 목록의 희귀 고유명사는 영어 증거가 아니다. `shem`(성경 인명)이 목록에 있어 영어 +0.91이 `노드`(Ko -1.34)를 이겼으므로(`shem`이 그대로 나왔다) 목록에서 지웠다. 목록에 없으면 `EN_UNKNOWN_WORD`(6)를 낸다(`mixed.tsv`의 `## rare-en-word-vs-ko`). 목록에서 뺀 것: `ㅅㄱ`(`tr`)과 `ㄹㅇ`(`fd`)는 셸 명령이다. `ㄴㄴ ㅇㅇ ㄷㄷ ㅂㅂ`는 같은 낱자모라 이미 된다.
- 영어 뒤 한국어 조사: P_조사는 조사 문자열 전체의 unigram이다 (`lm::ko_particle`). 조사 둘이 이어진 것(`에서는` = `에서` + `는`)은 두 확률의 곱이다. 칸 끝의 숫자·구두점(ASCII)은 떼고 찾는다. 낱자모는 떼지 않으므로 `도ㅑㅜㅇ`은 조사가 아니다.
- 영어: 영문자 덩어리마다 ln P(단어) + 글자 수 × ln 26. P는 a-z와 단어 경계 27기호의 글자 trigram이다 (`lm::en_word`, 앞에 경계 둘, 뒤에 경계 하나). 대소문자는 무시한다. 숫자·구두점은 0점이다. 단어 목록 `english::SAMPLE_WORDS`에 든 단어는 3을 더 받는다.
- 일본어: 가장 그럴듯한 히라가나 읽기의 ln P + 키 수 × ln 26 + 사전 증거 - 6. P는 ぁ..ん 83자와 경계의 가나 bigram이다 (`lm::ja_reading`). 사전 증거는 변환 경로 비용이 키당 1800보다 싼 만큼을 500으로 나눈 값이다. 그보다 비싼 경로는 0이다. 미등록 노드가 섞인 경로가 그렇고, 표본 사전의 짧은 단어도 그렇다(`の`는 두 키에 4300). -6은 일본어 칸이 있으려면 치르는 값이다. 장음(D22): Romaji는 모음 키 바로 뒤의 `-`를 `ー`로 읽는다(`ki-bo-do` → きーぼーど, 사전 읽기에도 `ー`가 있다). 가나 bigram은 `ー`를 건너뛴다(표가 ぁ..ん뿐이고, 경계로 치면 `きーぼ`가 두 단어로 갈린다). `ー`로 읽은 `-`는 일본어 칸의 키 수 × ln 26에 하나로 센다(안 세면 `ko-hi-`가 영어 `ko-hi-`에 1.3 진다: 일본어 -3.10, 영어 -1.84. 세면 3.4 대 -1.84). 영어·한국어 읽기에서 `-`는 그대로다.
- 가나 bigram만으로는 언어를 가르지 못한다. ln P_가나 - ln P_영어는 `kitte`가 0.3이고 `tokyo`(ときょ)가 5.9다. 그래서 사전 단어인 `kitte`(경로 비용: 표본 사전 3700, Mozc 5728)는 사전 증거로 이기고, 사전 단어가 아닌 `tokyo`는 -6에 져서 영어로 남는다. 상수는 194개 표본 단어를 두 사전에서 돌려 맞췄다.
- 이전 공식 `글자 수 × 1.0 - cost / 2500`에서는 미등록 노드뿐인 읽기도 3~4글자면 영어 trigram보다 점수가 높았다. 그래서 `api` → `あぴ`, `node` → `ので`, Mozc에서 `engine` → `演技値`가 됐다.
- 남은 문제: Mozc에서 `node`는 여전히 `ので`다. `ので`는 비용 0인 사전 단어이고 경로 비용 3109가 `kitte`(5728)·`sushi`(5586)보다 싸다. 그래서 일본어 점수만으로는 `kitte`를 지키면서 `node`를 영어로 둘 수 없다. `sudo`는 `녀애`(한국어 -0.97)가 영어(-1.47)를 이긴다. 한국어와 영어 사이의 문제다.
- 치는 중인 단어(`unfinished_bonus`): 영어는 단어 끝 경계 확률을 빼고(`lm::en_prefix`), 일본어는 가나 bigram의 끝 경계를 뺀다(`lm::ja_prefix`, 사전 증거는 그대로). 한국어는 마지막 글자를 그 글자가 키를 더 쳐서 될 수 있는 음절들의 확률 합으로 바꾼다(`lm::ko_prefix`, `hangul::continuations`). 낱자모로 끝나는 칸은 bigram 문맥이 없어 `lm::ko_jamo_prefix`(앞 음절에 그 자모가 붙어 이어지는 음절들의 합)를 쓴다. 이것이 없으면 `:wq`가 `ㅉㅂ`로 읽힌다. 낱자음은 그 자음을 초성으로 가진 모든 음절, 받침 없는 음절은 받침이나 겹모음이 붙은 음절, 받침 있는 음절은 겹받침이 된 음절과 받침이 다음 음절로 넘어간 경우(`잭` → `재` + `ㄱ`으로 시작하는 음절)다. 그래서 첫 키 `d`가 영어 `d`가 아니라 `ㅇ`으로 보인다. 0보다 작으면 0이다.
- 짧은 단어는 경계 확률을 치르므로 한 음절 한국어와 가깝다. `git`은 영어(-2.0)가 `햣`(2350자 밖, -5.2)을 이긴다. `cm`(단어 목록 덕에 -2.2)과 `츠`(-2.5)는 거의 같아서, `10cmwjdeh`는 칸 하나인 `10츠정도`가 `10cm|정도`를 이긴다. `정도`는 조사가 아니라 명사이므로 위 조사 모델로는 고칠 수 없다.

### 언어 모델

- 표 여섯 개를 엔진에 넣는다. `crates/nullime-engine/data/ko_bigram.bin`(191,929 바이트, 음절 쌍 59,273개, KS X 1001 음절과 경계), `ko_syllable.bin`(11172 바이트, 가..힣 음절마다 unigram 비용 1바이트, 255는 본 적 없음), `ko_dict.txt`(477 바이트, 사전 61개), `ko_particle.txt`(1551 바이트, 조사 155개, 한 줄에 `조사\t비용`), `en_trigram.bin`(19683 바이트, `[(a×27+b)×27+c]`), `ja_bigram.bin`(7056 바이트, ぁ..ん 83자와 경계의 84기호, `[a×84+b]`). 비용은 `round(-ln p × 8)`이다.
- 조사 표는 빈도 조사의 조사 목록에서 만든다. 품사가 다른 동형어(주격 `이`, 보격 `이`)는 합치고, 낱자모 조사(`ㄴ`, `ㄹ`)는 뺀다.
- `tools/nullime-dict/gen_lm.py`가 만든다: `uv run python tools/nullime-dict/gen_lm.py --cache <dir>`. 원 자료는 `<dir>`에 내려받고 저장소에는 넣지 않는다. 표준 라이브러리만 쓴다. 내려받은 파일의 SHA-256이 스크립트의 `EXPECTED`와 다르면 멈추고, `--update`를 주면 그 파일로 만든다. Tatoeba는 매주 다시 내보내므로 새로 받으면 값이 달라진다. 지금 표는 2026-11-16(KST)에 내려받은 Tatoeba 내보내기로 만들었다. 파일 안에 내보낸 날짜가 없어서 받은 날짜와 SHA-256으로 판을 구분한다.
- 숫자 옆 낱자모(`JAMO_DIGIT`): 한국어 칸의 낱자모가 숫자와 붙으면(`v4` → `ㅍ4`, `5g` → `5ㅎ`) `JAMO_DIGIT`(12, `IDENTIFIER_NON_ENGLISH` 바로 옆)을 뺀다. 잰 어떤 차보다 크다. 칸 안, 칸 가장자리의 키 숫자, 숫자 뒤 조합 시작(`Context.digit`) 세 경로로 낸다. `3cmd` → `3층`, `0.1mmwjdeh` → `0.1mm정도`는 그대로다. `mixed.tsv`의 `## alnum-jamo`가 잰다.
- 한국어 출처: Tatoeba 한국어 문장(CC BY 2.0 FR)과 국립국어원 「현대 국어 사용 빈도 조사」(2002) 결과 파일(공공누리 제1유형, 출처표시). 둘의 음절 확률을 반씩 섞고, 확률 질량 0.1%를 2350자에 고르게 나눠 두 자료에 없던 음절도 2350자 밖보다 높게 둔다. 빈도 조사는 표제어 단위라(`하다` → `하`), 동사·형용사의 `다`를 떼고 센다.
- 2350자 밖 음절(`ko_syllable.bin`): 전에는 KS X 1001 2350자 밖 음절이 모두 `KO_RARE_SYLLABLE`(-15) 하나였다. 그래서 아무도 쓰지 않는 `먛`이 실제로 쓰는 `똠`과 같은 점수를 받아 `aigw`가 `먛ㅈ`이었다(한국어가 4.6 앞섬, 모르는 4글자 영어 벌점 6 때문). 고정값만 내리면 `똠방각하`가 -18부터 `Eha방각하`로 깨졌다. Tatoeba와 빈도 조사에는 2350자 밖 음절이 각각 11번, 8번뿐이라 `똠`도 없다. 그래서 Leipzig 한국어 웹 말뭉치 `kor-kr_web_2020_1M`(CC BY, 단어 빈도 목록, 4925만 음절)에서 음절마다 unigram을 세어 11172자 전부에 비용을 둔다. 2350자 밖에 337종이 나오고 그중 217종은 1번뿐이며 대부분 깨진 글자라 2번 이상(`KO_SYLLABLE_MIN`)만 본 것으로 친다(`똠`·`뷁` 2번, `됬` 86번, `먛`·`햏` 0번). 2350자 안은 bigram을 그대로 쓰고, 밖은 이 표의 값을 쓰되 -15를 넘지 못하게 하며(`됬`이 2350자 쌍을 앞서지 않게), 본 적 없는 음절은 `KO_UNSEEN_SYLLABLE`(-22)이다. -20에서 `aigw`가 뒤집히고 -22는 여유 2다. `mixed.tsv`의 `## rare-syllable`이 잰다.
- 영어 출처: Tatoeba 영어 문장. 서로 다른 단어마다 `1 + ln(빈도)`의 무게로 trigram을 세고 interpolated Witten-Bell로 평활한다. 빈도를 그대로 쓰면 `the`의 모델이 되고, 단어마다 1로 세면 `no`가 오타만큼 드물어진다.
- 일본어 출처: Mozc OSS 사전의 읽기(`src/data/dictionary_oss/dictionary00.txt`~`dictionary09.txt`, 커밋 `a4541df29db443b49f81cf54665873b68fde9efa`, BSD-3 + IPAdic + 오키나와 사전 Public Domain). 히라가나로만 된 서로 다른 읽기(618072개)마다 한 번씩 bigram을 센다. 덧셈 평활한 unigram 위에 Witten-Bell로 평활한다. Tatoeba 일본어 문장은 가나 읽기가 없어서 쓰지 않았다. trigram은 `kitte`와 `tokyo`를 가르는 힘이 bigram과 비슷한데 표가 531 KB라 쓰지 않았다.
- 라이선스 조건: GPL·CC BY-SA 파생 자료는 쓰지 않는다. 출처와 표시 문구는 `NOTICE`에 있다. 국립국어원 「모두의 말뭉치」는 승인과 약정서가 있어야 내려받을 수 있고 결과물 공개에 사전 승인이 필요해 쓰지 않았다.

### 일본어 변환

Romaji 구간은 먼저 히라가나 읽기(여럿일 수 있음)가 되고, 읽기마다 형태소 lattice로 변환한다 (`ja_convert::convert`).

- `kanji::Dictionary::common_prefix(text, f)`는 `text`의 앞부분과 같은 읽기를 가진 모든 항목을 `(읽기 바이트 길이, Entry { surface, lid, rid, cost })`로 넘긴다. `surface`는 사전에서 빌린 문자열이거나 "읽기 그대로"·"읽기의 가타카나" 표시다. `unknown_id()`는 미등록 구간에 붙일 품사 id다.
- `kanji::Connection::cost(rid, lid)`는 앞 단어의 오른쪽 품사와 뒤 단어의 왼쪽 품사 사이 연접 비용이다. 문장 시작과 끝은 품사 id `bos_eos()`(기본 0)다.
- 구현은 둘이다. `SampleDictionary`는 엔진에 든 소량 사전과 5×5 연접표로, 테스트와 사전 없는 실행에 쓴다. `JaAsset`은 아래 "일본어 사전 애셋" 파일을 읽는다.
- lattice의 노드는 사전 항목과 미등록 노드다. 미등록 노드는 읽기 그대로(히라가나)와 가타카나 두 가지이고, 비용은 9000 + 글자당 400(가타카나는 600 더)이다. 1글자 노드는 모든 위치에 둔다. 2~8글자 노드는 그 위치에서 시작하는 사전 단어가 없을 때만 둔다. 그래서 어떤 읽기든 경로가 있다.
- Viterbi로 위치마다 최소 비용을 구하고, 뒤에서부터 A* 탐색으로 표기가 서로 다른 N-best를 비용순으로 낸다(탐색 큐에서 최대 4096번 꺼낸다). 노드 비용은 단어 비용 + 연접 비용의 합이다.
- 첫 읽기는 8개, 나머지 읽기는 2개까지 변환 후보를 낸다. 그 뒤에 히라가나 읽기와 가타카나를 가장 나쁜 변환 비용보다 1씩 큰 비용으로 붙이고, 같은 표기는 하나만 남긴다.
- `BaselineScorer`는 비용이 있는 일본어 후보를 위 "점수"의 일본어 공식(가나 bigram + 사전 증거)으로 점수 매긴다. 비용이 없는 후보는 이전 순위 공식을 쓴다.
- 문맥(앞서 확정한 텍스트)은 아직 쓰지 않는다.

## 일본어 사전 애셋

D15대로 사전은 엔진 밖의 파일 `nullime-ja.dict`다. 저장소에 넣지 않고(`.gitignore`) `tools/nullime-dict`로 Mozc OSS 사전(커밋 `a4541df29db443b49f81cf54665873b68fde9efa`의 `src/data/dictionary_oss`, 신자체 표 `src/data/single_kanji/variant_rule.txt`)와 libhangul `hanja.txt`에서 빌드한다. 라이선스 고지는 저장소 루트 `NOTICE`에 있고, 애셋 자체도 `license` 구역에 Mozc 사전 `README.txt`의 고지를 그대로 싣는다.

```sh
cargo run --release -p nullime-dict -- fetch --out <dir>
```

```sh
cargo run --release -p nullime-dict -- build --mozc <dir> --out nullime-ja.dict [--max-cost <n>]
```

```sh
cargo run --release -p nullime-dict -- eval --asset nullime-ja.dict --tsv <dir>/evaluation.tsv --ajimee <evaluation_items.json>
```

```sh
cargo run --release -p nullime-dict -- eval --asset nullime-ja.dict --mixed tools/nullime-dict/mixed.tsv
```

```sh
cargo run --release -p nullime-dict -- bench --asset nullime-ja.dict
```

- `build`는 쓴 파일을 다시 `JaAsset`으로 읽어 모든 연접 비용과 모든 항목을 확인한다. `--max-cost n`은 Mozc 비용이 n보다 큰(드문) 단어를 뺀다. 웹 데모의 작은 사전(`nullime-ja.small.dict`)은 `--max-cost 6000`이다.
- `eval`은 엔진의 `convert`를 직접 불러 1순위가 정답인지 센다 (D19). AJIMEE-Bench 파일은 저장소에 없고 경로로 받는다. AJIMEE의 `context_text`는 쓰지 않는다.
- `--mixed`는 언어 판정을 잰다. `tools/nullime-dict/mixed.tsv`의 줄마다 새 `Engine`에 키를 치고(공백은 스페이스 키라 확정한다), 앱에 남는 텍스트가 허용 답 중 하나인지 센다. 열은 `키 입력열\t답[\t다른 답…]`이고, `## 이름` 줄이 묶음을 시작한다. 묶음별·전체 정확도와 틀린 줄의 확정 텍스트, 확정 직전 조합 창의 칸(`[text Lang]`)을 낸다. 위 두 평가셋과 달리 저장소에 있다.
- 상시 회귀 게이트: `tools/nullime-dict/en_regress.tsv`(`## en-common`, 개발자가 치는 흔한 영어 단어 401개가 영어로 남아야 함)와 `tools/nullime-dict/ko_regress.tsv`(`## ko-common`, 흔한 한국어 단어 307개의 두벌식 키가 한국어로 남아야 함)는 `mixed.tsv`와 같은 꼴이다. 커밋 전에 셋을 모두 돌린다: `for f in mixed en_regress ko_regress; do cargo run --release -q -p nullime-dict -- eval --asset nullime-ja.dict --mixed tools/nullime-dict/$f.tsv; done`. 알려진 틀림: ko_regress의 `cor`(→ 책이어야 하나 `cor`: 영어 `core`의 접두사 보너스 8.12가 한국어 `책` 1.11을 앞선다). 알 수 없는 영어 단어는 4글자 이하일 때만 `EN_UNKNOWN_WORD`(6)를 문다(`EN_UNKNOWN_MAX_LETTERS`): `cirk`·`coth`는 한국어 오타일 때가 많고, `spawn`·`claude`·`width`는 거의 영어다. 목록에 없어도 4글자가 목록 단어 2개 이상의 앞 4글자이면 줄임말로 보고 이 벌점을 물지 않는다(`BaselineScorer::en_clippings`). `auth`가 `며소`에 졌다: 영어 lm은 -11.6으로 `며소`의 -17.0보다 높았지만 벌점 6에 뒤집혔다. `auth`(author·authority), `repo`(report·repository), `util`이 영어가 되고, `cirk`·`coth`는 어느 목록 단어의 앞도 아니라 그대로 벌점을 문다. `mixed.tsv`의 `## clipping`이 잰다.
- 사용자가 직접 빌드한 같은 형식의 파일도 그대로 꽂힌다 (D17). 로더는 Mozc 전용 가정을 하지 않는다.

형식 (버전 3, 모든 정수는 little-endian. 읽기는 버전 1~3을 모두 받는다. 버전 1은 헤더 80바이트에 구역 8개로 `hanja`가 없고, 버전 2는 88바이트에 구역 9개로 `hanja_ja`가 없다):

- 헤더 96바이트: 매직 `NULLIMEJ`, 버전 u32, 미등록 품사 id u16, 예약 u16, 그 뒤 10개 구역의 (오프셋 u32, 길이 u32). 구역은 8바이트 정렬이다.
- `license`: UTF-8 고지 텍스트.
- `charmap`: 자주 쓰는 읽기 글자 최대 254개의 코드 포인트(u32, 정렬). 트라이 키에서 이 글자는 1바이트(1부터 시작하는 순번)이고, 나머지 글자는 `0xFF` + UTF-8 바이트다.
- `trie`: yada 더블 배열. 키는 인코딩한 읽기, 값은 그룹 번호다.
- `groups`: 그룹 수 + 1개의 u32. 그룹 g의 항목은 `entries[groups[g]..groups[g+1]]`이고 비용순이다.
- `entries`: 항목당 8바이트 (surface_ref u32, 품사 u16, 비용 i16). surface_ref의 위 2비트가 0이면 `surfaces`의 오프셋(아래 30비트), 1이면 읽기 그대로, 2이면 읽기의 가타카나다.
- `pos`: (lid u16, rid u16) 쌍의 표. 항목의 품사 u16은 이 표의 순번이다.
- `surfaces`: (길이 u8, UTF-8 바이트)의 연속. 같은 표기는 한 번만 싣는다.
- `connection`: n u32, 행 기본값 n×i16, 행별 예외 시작 n×u32, 비트맵 n×⌈n/64⌉×u64, 블록마다 행 안에서 그 블록 앞의 예외 수 n×⌈n/64⌉×u16, 예외 비용 i16. 행(rid)마다 가장 흔한 값을 기본값으로 두고 다른 칸만 예외로 싣는다.
- `hanja`: libhangul `hanja.txt`(D27). u32 개수, 개수 × u32 오프셋(구역 안), 그 뒤 레코드 (읽기 길이 u8, 읽기 UTF-8, 한자 수 u8, 한자 수 × (길이 u8, UTF-8)). 읽기는 완성형 한글만이고 바이트순으로 정렬해 이진 탐색한다. 파일 순서가 순위이고 중복은 버린다. 읽기·한자·개수는 각각 255 이하다. 압축하지 않은 UTF-8로 약 6.5 MB다.
- `hanja_ja`: 한자 키의 일본 표기(D29). 레이아웃은 `hanja`와 같다. `hanja`의 표기를 Mozc `src/data/single_kanji/variant_rule.txt`의 旧字体 구역으로 글자마다 신자체로 바꾸고, Mozc 사전에 단어로 있는 표기만 남긴다. Mozc 최소 비용순이고, 같은 읽기의 `hanja` 목록에 이미 있는 표기는 뺀다. 약 0.35 MB다.

소유와 수명:

- `JaAsset`은 바이트 소유자를 `Arc`로 들고, 트라이와 표는 그 안을 가리킨다. 그래서 `Vec<u8>`이든 메모리 맵이든 복사 없이 쓰고, `JaAsset`을 복제해도 바이트는 공유한다.
- `JaAsset::new`는 `unsafe trait StableBytes`를 구현한 소유자만 받는다. 수명 내내 같은 바이트를 돌려준다는 약속이다. yada 트라이는 불러올 때 한 번 검사한 뒤 경계 검사 없이 읽기 때문이다. `Vec<u8>`, `Box<[u8]>`, `Arc<[u8]>`, `&'static [u8]`는 엔진이 구현해 두었다. 메모리 맵은 감싸는 쪽(Windows `MappedFile`)이 구현하고, 바이트가 바뀌지 않게 하는 책임도 그쪽이 진다.
- `JaAsset::new`는 헤더, 구역 경계, 표 크기, 트라이(yada 검사와 루트가 잎 노드가 아닌지)를 검사하고, 실패하면 `AssetError`를 돌려준다. 그 뒤 다른 표는 모두 경계 검사와 넘침 검사를 한 산술로 읽으므로, 검사를 통과한 손상 파일도 패닉하거나 범위 밖을 읽지 않는다. 잘못된 값은 항목을 건너뛰거나 연접 비용을 최대로 둔다. 읽기 하나가 내는 항목은 최대 512개다. 그룹이 비용순이라 잘라도 좋은 항목이 남는다. 손상 파일이 키 하나에 드는 일을 이렇게 묶는다. `JaAsset::from_bytes(&[u8])`는 복사해서 만든다.
- 웹은 `fetch`로 받은 바이트를 wasm 메모리로 옮겨 `Engine.withDictionary(bytes)`에 넘긴다. 엔진을 바꾸면 이전 엔진은 `free()`로 해제한다.
- Windows는 사전을 컴파일할 때 엔진 DLL에 넣는다. `platform/windows-engine/build.rs`가 `NULLIME_DICT`(없으면 저장소 루트의 `nullime-ja.dict`)를 고르고 `include_bytes!`로 싣는다. 사전 바이트는 DLL 이미지의 일부라 열어 두는 파일이 없고, 엔진 DLL이 만든 모든 엔진이 그 `JaAsset`을 공유한다. 사전을 바꾸려면 사전을 다시 빌드한 뒤 엔진 DLL을 다시 빌드한다. 엔진 핫 리로드로 앱을 다시 시작하지 않고 들어간다. 사전 없이 빌드하면 경고를 내고 샘플 사전으로 동작한다. 엔진 DLL은 사전만큼 커진다(전체 사전으로 약 43MB). 예전에는 빌드 폴더의 사전을 읽기 공유만 허용하는 모드로 메모리 맵했다. 그래서 입력기를 쓰는 앱이 하나라도 살아 있으면 사전을 덮어쓸 수 없었고, 한자 구역을 넣은 사전으로 바꿀 때 탐색기·Telegram 등 옛 프로세스가 끝날 때까지 막혔다(2026-12-07). 엔진 ABI의 `nullime_engine_new`는 사전 경로 인자를 그대로 받지만 쓰지 않는다. ABI 1로 빌드된 호스트가 새 엔진을 계속 읽게 하려는 것이다. 다음에 호스트를 다시 빌드할 때 이 인자를 빼고 `ABI_VERSION`을 2로 올린다(호스트 `platform/windows/src/engine.rs`의 `NewFn`과 `attach`도 함께).

## 엔진 API

```rust
impl Engine {
    pub fn new() -> Engine; // 일본어는 내장 SampleDictionary
    pub fn with_ja_dictionary(asset: JaAsset) -> Engine;
    pub fn key(&mut self, ev: KeyEvent) -> Response;
    pub fn reset(&mut self) -> Response; // 포커스 이동 등에서 조합을 확정하고 닫는다
    pub fn set_context(&mut self, before_cursor: &str); // 다음 조합의 첫 칸이 기울 언어
    pub fn explain(&self) -> Explanation; // 표시용: 지금 조합의 점수 분석
}
```

`explain`은 칸마다 그 구간을 다시 해석해 후보별 점수, 점수의 항(`Scorer::explain`), 마지막 칸의 `unfinished`(고정되지 않은 마지막 칸만, 나머지는 0), 앞 칸의 선택 후보 뒤에서 치르는 전환 벌점, 경로 기여(점수 + unfinished - 칸 벌점 - 전환 벌점)를 낸다. 고른 후보의 경로 기여를 더하면 경로 점수다. 마지막 고정 칸 바로 뒤 칸은 lattice가 새로 시작하므로 전환 벌점이 없다. `keys`는 키 입력열이고 Shift를 누른 영문자는 대문자다. `mixed.tsv`의 첫 열과 같은 꼴이다. 칸 수만큼 해석을 더 하므로 표시할 때만 부른다.

## 바인딩

플랫폼마다 표준 바인딩 도구를 쓴다. C ABI를 손으로 짜지 않는다.

- 웹: `crates/nullime-wasm`이 wasm-bindgen으로 `Engine`을 JS 클래스로 내보낸다. `Response`는 serde로 JS 객체가 된다. 필드 이름은 Rust 그대로(snake_case)이고, `lang`은 문자열 `"En"`/`"Ko"`/`"Ja"`, `preedit`가 없으면 `null`이다 (`serde_wasm_bindgen::Serializer::json_compatible`). JS 쪽 API는 `new Engine()`, `Engine.withDictionary(bytes)`(`Uint8Array`, 잘못된 파일이면 예외), `engine.dictionaryEntries`(사전 항목 수, 샘플 사전이면 `undefined`), `engine.key(key, ch, shift, modifier)`(key: 0=Other 1=Char 2=Space 3=Enter 4=Backspace 5=Left 6=Right 7=Up 8=Down, ch: key가 1일 때 ASCII 코드), `engine.reset()`, `engine.setContext(text)`(캐럿 앞 텍스트), `engine.explain()`(`Explanation`을 같은 방식으로 JS 객체로)이다. 빌드는 `cargo build --target wasm32-unknown-unknown` 후 `wasm-bindgen --target web`이다.
- Windows: `platform/windows`가 `nullime-engine`을 Rust 의존성으로 직접 쓴다.
- macOS: `crates/nullime-ffi`가 UniFFI proc-macro로 Swift 바인딩을 낸다. 아래 "macOS".

## Windows

`platform/windows`(패키지 `nullime-windows`)는 TSF 텍스트 입력 처리기(TIP) DLL이다. 엔진은 링크하지 않고 실행 중에 엔진 DLL에서 읽는다(아래 "엔진 핫 리로드"). 이 DLL은 ja-JP(LANGID 0x0411) 입력 프로필 하나로 등록된다(아래 "프로필 언어").

- 모듈은 도메인별로 나눈다: `engine`(엔진 DLL 읽기와 다시 읽기, 아래 "엔진 핫 리로드"), `server`(클래스 팩토리, `DllGetClassObject`/`DllCanUnloadNow`), `registration`(`DllRegisterServer`/`DllUnregisterServer`, CLSID·프로필 GUID), `keymap`(가상 키 → 엔진 키, 순수 함수), `service`(TSF 연결: 활성화, 키 이벤트, 포커스 변경), `composition`(편집 세션에서 `Response`를 문서에 반영), `display_attribute`(입력 밑줄, 포커스된 칸 굵은 밑줄), `candidate_window`(후보 창), `config`(`%APPDATA%\nullime\config.json`), `trace`(진단 로그, 아래 "진단 로그").
- `OnTestKeyDown`은 엔진의 조합을 건드리지 않고 먹을지 예측한다. 조합 중이면 모든 키, 아니면 수식키 없는 영문자 `Char`만 먹겠다고 답한다. 조합 중이 아닐 때 친 숫자·문장부호는 앱이 바로 받는다. `OnKeyDown`이 엔진을 부르고, 동기 편집 세션(`TF_ES_SYNC`)으로 확정·조합을 반영한 뒤 `Response.handled`를 그대로 돌려준다. 그래서 확정 뒤의 엔터는 앱이 받는다 (D5). 스페이스는 예외로 확정 텍스트 뒤에 공백을 붙여 한 번에 넣고 키는 먹는다. 확정과 키를 따로 보내면 Firefox의 Twitter 편집기에서 공백이 빠졌다. 동기 세션이 거절되면 비동기로 넘긴다.
- 조합 중이 아닐 때 앱으로 가는 수식키 없는 `Char`·Space·Enter도 엔진에 넘겨 문맥(기호 문맥)을 갱신한다(macOS와 같다). TSF는 `OnTestKeyDown`이 거절한 키로 `OnKeyDown`을 부르지 않으므로 `OnTestKeyDown`에서 넘긴다. 같은 키를 두 번 넘겨도 문맥은 같다.
- 조합 중이 아닐 때 문맥의 compartment `GUID_COMPARTMENT_KEYBOARD_DISABLED`나 `GUID_COMPARTMENT_EMPTYCONTEXT`가 0이 아니면 키를 먹지 않는다. 브라우저는 포커스가 입력란 밖에 있거나 비밀번호 칸에 있을 때 이렇게 표시한다. 전에는 이런 문맥에서도 조합을 시작해 Gmail의 `j`/`k` 같은 수식키 없는 단축키가 앱에 가지 않았다.
- 조합을 시작하는 키의 `OnKeyDown`은 동기 읽기 편집 세션(`TF_ES_READ | TF_ES_SYNC`)으로 선택 영역의 입력 범위와 그 앞 최대 32 UTF-16 단위를 읽는다. 읽기 세션이 실패하거나 선택 영역이 없으면 `false`를 돌려줘 앱이 키를 그대로 받는다. 2026-12-12까지의 trace에서 읽기가 실패한 경우(Firefox, Discord, T3 Code)는 모두 이어지는 쓰기 세션도 거절당했고 키가 사라졌다. 입력 범위는 앱이 소유한 속성이라 `ITfContext::GetAppProperty(GUID_PROP_INPUTSCOPE)`로 읽는다. `GetProperty`로 읽던 때는 모든 앱에서 `E_FAIL`이 나 비밀번호 칸을 한 번도 감지하지 못했다. 입력 범위가 `IS_PASSWORD`, `IS_NUMERIC_PASSWORD`, `IS_NUMERIC_PIN`, `IS_ALPHANUMERIC_PIN`, `IS_ALPHANUMERIC_PIN_SET` 중 하나면 엔진에 넘기지 않고 `false`를 돌려줘 앱이 키를 그대로 받는다(macOS의 보안 입력과 같은 역할). 아니면 읽은 텍스트를 `set_context`로 넘긴다. 텍스트가 비었으면 엔진이 스스로 만든 문맥을 그대로 둔다: 터미널이나 CUAS 뒤의 IMM32 앱은 텍스트를 내주지 않는다. 직전 키를 위처럼 엔진에 넘겼는데 읽은 텍스트가 그 글자로 끝나지 않으면 건너뛴다. 앱이 그 키가 들어가기 전 텍스트를 준 것이다(macOS에서 `:q`가 `:ㅂ`로 보인 경우).
- Shift, Ctrl, Alt, Win, Caps Lock 키 자체를 누른 것은 엔진에 넘기지 않는다. 넘기면 `Other`가 되어 Shift+Q를 치기 전에 조합이 확정된다.
- 문서 포커스가 바뀌면 `engine.reset()`의 확정 텍스트로 조합을 끝낸다. 앱이 조합을 먼저 끝내면(`OnCompositionTerminated`) 조합 창에 친 알파벳이 펼쳐져 있을 수 있으므로 엔진의 확정 텍스트로 덮어쓰고 엔진을 비운다.
- 후보 창은 포커스를 가져가지 않는 자체 Win32 팝업(`WS_POPUP`, `WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE`)이다. `ITfContextView::GetTextExt`로 얻은 포커스된 칸 아래에 뜨고, 그 칸의 후보와 언어 태그를 보여주며 선택 후보를 강조한다.

### 설치

빌드는 `cargo build -p nullime-windows -p nullime-windows-engine --release`다. 산출물은 `target\release\nullime_windows.dll`(호스트, 64비트)과 `target\release\nullime_windows_engine.dll`(엔진)이고, 둘은 같은 폴더에 있어야 한다. 등록하는 것은 호스트다. 등록은 레지스트리를 쓰므로 사용자가 관리자 권한 명령 프롬프트에서 저장소 루트로 이동해 직접 한다.

```
regsvr32 "%CD%\target\release\nullime_windows.dll"
```

엔진만 바꿨으면 `cargo build -p nullime-windows-engine --release`만 한다. 켜져 있는 앱이 다음 조합부터 새 엔진을 쓴다(아래 "엔진 핫 리로드"). 호스트(`platform/windows`, `crates/nullime-types`)를 바꿨으면 다음과 같다. 해제는 아래 명령이다. 호스트 DLL을 다시 빌드하기 전에도 해제하거나, 입력기를 쓰는 앱을 모두 닫는다 (로드된 DLL은 덮어쓸 수 없다). 앱을 닫지 않으려면 로드된 DLL의 이름을 바꾼 뒤(이름 바꾸기는 허용된다) 빌드한다. 레지스트리 경로가 같아서 다시 등록할 필요는 없다. 다시 시작한 앱부터 새 DLL을 읽는다. 빌드 실패(`failed to remove file ... Access is denied`)를 놓치면 옛 DLL이 그대로 쓰인다.

```
regsvr32 /u "%CD%\target\release\nullime_windows.dll"
```

등록 뒤 설정 > 시간 및 언어 > 언어 및 지역에서 일본어의 언어 옵션을 열고 키보드 추가에서 NullIME을 고른다. 일본어가 목록에 없으면 먼저 언어 추가로 일본어를 넣는다. 입력할 때는 Win+Space로 NullIME을 고른다.

### 엔진 핫 리로드

`crates/nullime-engine-host`가 Windows와 macOS 호스트의 엔진 로더를 공유한다. 각 호스트는 라이브러리 열기, 심볼 조회, 원본·캐시·사전 경로, 로그만 제공한다. 사본 정리에서는 현재 프로세스가 읽은 이미지를 보존한다.

TSF가 쥔 COM 객체(텍스트 서비스, 후보 창)는 앱이 살아 있는 동안 바꿀 수 없다. 그래서 TSF를 다루는 호스트(`nullime_windows.dll`)와 엔진(`nullime_windows_engine.dll`, `platform/windows-engine`)을 나누고, 엔진만 실행 중에 바꾼다.

- 경계는 C 함수다: `nullime_abi_version`, `nullime_engine_new`(사전 경로를 받고 사전 설명을 돌려준다), `nullime_engine_key`, `nullime_engine_reset`, `nullime_engine_set_context`, `nullime_engine_free`. `KeyEvent`와 `Response`는 JSON(`crates/nullime-types`의 serde 형식)으로 넘긴다. 출력은 호출자가 준 콜백에 호출 동안만 빌려준다. 그래서 두 DLL은 Rust 레이아웃도 할당자도 공유하지 않는다. 함수 모양이나 JSON이 바뀌면 `ABI_VERSION`을 올린다. 버전이 다른 엔진 DLL은 읽지 않고 이유를 로그에 남긴다.
- 호스트는 엔진 DLL을 직접 읽지 않고 `%LOCALAPPDATA%\nullime\engine\engine-<수정 시각>-<크기>.dll`로 복사한 사본을 `LoadLibrary`로 읽는다. 그래서 `target\release`의 원본은 늘 덮어쓸 수 있다. 여러 프로세스가 같은 사본을 나눠 쓰고, 어느 프로세스도 읽지 않은 옛 사본은 지운다.
- 조합 중이 아닐 때 엔진에 키를 넘기기 직전, 원본의 수정 시각과 크기를 본다(500 ms에 한 번까지). 바뀌었고 수정된 지 1초가 지났으면 새 사본을 읽는다. 링커가 아직 쓰는 중인 파일을 피하려는 것이다. 그 텍스트 서비스는 새 엔진을 만들고 옛 엔진을 해제한다. 옛 DLL은 해제하지 않는다. 다른 텍스트 서비스의 엔진이 아직 쓰고 있을 수 있어서다. 교체마다 엔진 DLL 하나만큼 메모리가 남는다.
- 새 엔진은 문맥이 비어 있다. 호스트는 엔진이 아는 커서 앞 텍스트의 끝 64글자(`set_context`로 넘긴 텍스트, 엔진의 확정 텍스트, 엔진이 앱에 넘긴 키)를 따로 들고 있다가 새 엔진에 `set_context`로 넘긴다. 진단 로그에는 같은 엔진 id로 `engine_new`(`dict.engine`에 사본 경로)와 `engine_set_context`가 남는다. replay는 그 지점에서 새 엔진을 만든다.
- 엔진 DLL이 없거나 읽히지 않으면 호스트는 모든 키를 앱에 넘긴다. 엔진 함수가 패닉하면 그 엔진을 버리고 새로 만든다. 둘 다 `OutputDebugString`에 이유가 남는다.

### 프로필 언어

NullIME은 한국어를 주로 치지만 일본어(ja-JP) 프로필로 등록한다. IMM32 앱(Telegram의 Qt, Minecraft의 SDL)은 TSF를 직접 쓰지 않는다. 이런 앱에서는 Windows의 번역 계층(CUAS)이 TSF 조합을 IMM32 조합 문자열로 옮긴다. CUAS는 키를 처리할 때마다 입력기 프로필의 언어를 보고 조합을 유지할지 정한다(MSCTF `CTextEventSinkCallBack::TextEventSinkCallback`). 한국어 프로필이면 선택 영역이 임시 글자(`fInterimChar`) 한 글자가 아닌 조합을 바로 확정하고 끝낸다. 이것이 MS 한국어 입력기의 한 글자 조합 모델이다. NullIME은 문장 단위로 조합하므로 한국어 프로필에서는 키마다 조합이 끊겨 `안녕하세요`가 `ㅇkssudgktpddy`처럼 들어갔다. 일본어 프로필이면 조합 중이라는 사실만으로 조합을 유지한다. 이 판단은 Microsoft 공개 심볼로 MSCTF.dll을 디스어셈블해 읽은 것이고, 일본어로 다시 등록한 뒤 Telegram과 Minecraft에서 증상이 사라진 것으로 확인했다.

### 진단 로그

앱 호환 문제를 로그 한 파일로 진단하려고 TIP이 입력 과정을 JSON Lines로 남긴다. 기본은 꺼져 있다. 파일에 사용자가 친 글자가 그대로 들어가기 때문이다.

켜려면 `%APPDATA%\nullime\config.json`에 다음을 쓴다. DLL은 이 파일을 읽기만 하고 쓰지 않는다. 없는 키는 기본값이고 모르는 키는 무시한다. 파일이 깨져 있으면 기본값(꺼짐)으로 돌아가고 OutputDebugString에 경로와 줄·열이 남는다.

```json
{"trace": {"enabled": true}}
```

설정은 프로세스마다 첫 `ActivateEx`에서 한 번 읽는다. 바꾸면 앱을 다시 시작한다. 끄려면 `enabled`를 `false`로 하거나 파일을 지우고 앱을 다시 시작한다.

로그는 `%LOCALAPPDATA%\nullime\trace\<exe>-<pid>-<unix_ms>.jsonl`에 프로세스마다 하나씩 생긴다. 디렉터리는 켜져 있을 때 DLL이 만든다. 줄마다 `seq`, `t`(unix ms), `us`(파일을 연 뒤 마이크로초), `tid`, `ev`(종류)가 있고 줄마다 바로 flush한다. 첫 줄 `header`에 exe, pid, DLL 경로·버전, OS 빌드, 키보드 레이아웃, DPI가 있다.

기록하는 것은 활성화·비활성화, 포커스 변경(창 클래스 이름 포함), 키 이벤트 전부(vk, lparam, 수식키, 먹을지 여부와 그 이유), 컴파트먼트 값, 엔진 입력과 `Response` 전체, 편집 세션 요청과 TSF 호출마다의 HRESULT, 후보 창 표시·숨김, `OnCompositionTerminated`다. 실패한 TSF 호출과 `OnCompositionTerminated`에는 호출 스택(`모듈.dll+0x오프셋`)이 붙는다. 로그를 꺼도 `OnCompositionTerminated`의 모듈 이름 스택은 OutputDebugString에 나온다.

`tools/nullime-replay`는 엔진 입력(`engine_new`, `engine_key`, `engine_reset`, `engine_set_context`)을 새 엔진에 순서대로 넣고 기록된 `Response`와 비교한다. 처음 어긋난 곳의 seq, 입력, 기대값, 실제값을 출력하고 종료 코드 1로 끝난다. 사전은 로그에 기록된 경로를 쓰고, `--dict <path>`로 바꾼다.

```
cargo run -p nullime-replay -- <trace.jsonl> [--dict <path>]
```

`--timeline`은 모든 이벤트를 한 줄씩(이전 이벤트와의 간격 ms 포함) 보여준다. `OnCompositionTerminated`는 `!!`, 실패한 HRESULT는 `!`로 표시한다.

```
cargo run -p nullime-replay -- <trace.jsonl> --timeline
```

## macOS

`platform/macos`는 InputMethodKit 입력기 `NullIME.app`(번들 ID `dev.ranolp.inputmethod.NullIME`, 연결 이름 `dev.ranolp.inputmethod.NullIME_Connection`)이다. 호스트는 `crates/nullime-ffi`가 UniFFI로 내보낸다. 엔진은 `platform/windows-engine`의 C ABI를 통해 동적으로 읽는다. Windows 포트와 같은 동작을 낸다.

- `crates/nullime-ffi`는 `NullEngine`(Mutex로 감싼 동적 엔진: `key`, `reset`, `set_context`), `engine_status()`, `map_keycode(...)`와 `Response`·`KeyEvent`의 미러 타입을 내보낸다. 엔진 크레이트에는 UniFFI를 넣지 않는다.
- 모듈: `main.swift`(`IMKServer` 시작), `InputController.swift`(`IMKInputController` 하위 클래스: 키 처리와 `Response` 반영), `CandidatePanel.swift`(후보 창).
- 키는 글자가 아니라 가상 키 코드(`kVK_ANSI_*`)로 `map_keycode`에 넘겨 US QWERTY 키로 바꾼다. 그래서 OS 자판 배열과 무관하다. 규칙은 Windows 키맵과 같다: 영문자는 소문자 + `shift`, 숫자·문장부호는 Shift가 적용된 문자, Shift·Ctrl·Option·Command·Caps Lock·Fn만 누른 것은 `None`, 모르는 키는 `Key::Other`, `modifier`는 Control, Option, Command 중 하나다.
- 보안 입력(`IsSecureEventInputEnabled`, 비밀번호 칸)이 켜져 있으면 조합하지 않고 키를 그대로 앱에 넘긴다. NullIME은 `Latn`을 포함해 ASCII 입력 가능 소스라서 macOS가 비밀번호 칸에서도 바꾸지 않는다. 보안 입력은 시스템 전체 상태라 터미널의 "보안 키보드 입력"을 켜 두면 그동안 모든 앱에서 조합이 꺼진다.
- 조합 중이 아니면 수식키 없는 영문자만 엔진에 넘기고 나머지는 앱이 받는다(`false` 반환). 앱으로 가는 수식키 없는 Char·Space·Enter도 엔진에 넘겨 문맥(기호 문맥)을 갱신한다. Space는 확정 텍스트 뒤에 공백을 붙여 `insertText` 한 번으로 넣고 키는 먹는다. Enter 등은 확정한 뒤 `false`를 돌려줘 앱이 키를 받는다 (D5).
- 조합 창은 `setMarkedText`로 그린다. 칸마다 밑줄을 긋고 포커스된 칸은 굵게 긋는다. 캐럿은 `preedit.cursor`(글자 수)를 UTF-16 오프셋으로 바꾼 값이다. 캐럿이 조합 중간에 있으면 그 자리에 `│`를 조합 창 글자로 넣어 보여 준다(확정 텍스트에는 들어가지 않는다): Firefox와 Rex(Ghostty 렌더러)는 `selectionRange` 캐럿을 그리지 않고 조합 끝에 커서를 둔다. 조합이 시작될 때 `selectedRange` 앞 최대 32 UTF-16 단위를 `set_context`로 넘긴다. 직전 키를 그렇게 엔진에 넘겼고 캐럿이 그 자리(또는 한 칸 뒤)에 있으면 건너뛴다: 앱이 그 키가 들어가기 전 텍스트를 돌려줘 `:q`가 `:ㅂ`로 보였다. 캐럿이 다른 곳이면 클릭으로 옮긴 것이라 앱 텍스트를 다시 읽는다.
- `commitComposition`과 `deactivateServer`는 `reset()`의 확정 텍스트를 넣고 조합 창과 후보 창을 닫는다.
- 후보 창은 포커스를 가져가지 않는 `NSPanel`(`.nonactivatingPanel`, 레벨 `.popUpMenu`)이다. `attributes(forCharacterIndex:lineHeightRectangle:)`로 얻은 포커스된 칸의 줄 아래에 뜨고, 9개씩 쪽을 나눠 보여준다.
- 입력기는 모든 앱이 한 프로세스를 같이 쓴다. 엔진은 `~/Library/Application Support/NullIME/libnullime_windows_engine.dylib`를 우선한다. 파일이 없으면 번들의 `Contents/Frameworks/libnullime_windows_engine.dylib`를 읽는다. 사전은 엔진 안에 포함된다. 호스트는 엔진을 정적으로 링크하지 않는다.
- 엔진은 `~/Library/Caches/NullIME/engine/engine-<수정 시각>-<크기>.dylib`로 복사한 뒤 `dlopen`으로 읽는다. 조합 중이 아닐 때 다음 키 직전에 원본을 확인한다. 확인 간격은 500 ms다. 수정 후 1초가 지난 파일만 교체한다. 커서 앞 마지막 64글자를 새 엔진에 전달한다. 옛 라이브러리는 해제하지 않는다. 이 프로세스가 읽지 않은 옛 사본만 삭제한다. 엔진이 없으면 키를 앱에 넘긴다. ABI 버전 불일치와 읽기 실패는 로그에 남는다. `engine_status()`는 최근 읽기 상태를 반환한다.

### 빌드와 설치

```sh
scripts/build-macos.sh
```

산출물은 `target/macos/NullIME.app`이다. 순서는 `cargo build --release -p nullime-windows-engine -p nullime-ffi`(`aarch64-apple-darwin`, `x86_64-apple-darwin` 타깃이 설치돼 있으면 함께), 같은 크레이트의 `uniffi-bindgen`으로 Swift 바인딩 생성(`target/macos/gen`), `swiftc`로 컴파일·링크, 번들 조립, `codesign`이다. 엔진 dylib도 같은 아키텍처로 빌드한다. 두 아키텍처면 `lipo`로 합친다. 엔진은 `Contents/Frameworks`에 서명 후 넣는다. 서명은 `SIGN_IDENTITY`(기본 `-`, ad-hoc)다.

```sh
scripts/build-macos.sh --install
```

`--install`은 엔진을 Application Support 경로에 임시 파일과 rename으로 교체한다. 실행 중인 NullIME을 끝내고 `~/Library/Input Methods/NullIME.app`으로 복사한다. 입력 소스를 처음 켜려면 로그아웃했다가 다시 들어와야 할 수 있다. 시스템 설정 > 키보드 > 입력 소스 > 편집 > + 에서 한국어(또는 목록의 NullIME)를 골라 추가한다. 입력 소스 언어 태그는 `ko`다. 문자 집합은 Latn, Hang, Hira, Kana, Hani다.

엔진만 다시 빌드하려면 다음을 실행한다. 앱을 다시 빌드하거나 입력기 프로세스를 종료하지 않는다. Application Support의 엔진을 원자적으로 교체한다. 다음 유휴 키에서 새 엔진을 읽는다.

```sh
scripts/build-macos.sh --engine
```

## 웹 데모

`web/`에 정적 데모 페이지(`index.html`, `main.js`, `style.css`)가 있다. 빌드와 실행은 `web/README.md`를 따른다. 페이지는 `event.code`로 물리 키를 US QWERTY 문자로 바꿔 `engine.key()`에 넘기고, `Response`의 `commit`을 자체 편집기에 넣은 뒤 `handled = false`면 기본 동작(공백, 줄바꿈, 글자 삭제, 커서 이동)을 직접 적용한다. 조합 창은 칸마다 언어별 색을 입히고, 포커스된 칸 아래에 후보 목록을 띄운다. 마지막 `Response` JSON은 디버그 패널에 보인다.

실험대 기능: 조합이 바뀔 때마다 `engine.explain()`을 불러 "점수 분석" 패널에 칸별 후보의 점수, 항, 전환, 경로 기여를 표로 보인다. 확정한 뒤에도 마지막 조합이 남는다. "평가 사례 모으기"는 `Ctrl+Enter`(또는 버튼)로 마지막 조합을 `키 입력열\t고른 후보를 이은 텍스트` 한 줄로 쌓는다. 화살표로 바로잡은 뒤 누르면 바로잡은 답이 들어간다. 줄은 `localStorage`에 저장되고 고쳐 쓸 수 있으며, `mixed.tsv`에 붙여 넣어 쓴다. 조합 하나만 담으므로 공백이 든 사례는 직접 고친다.

시작할 때 `assets/nullime-ja.small.dict`를 받아 엔진을 바꾸고, 실패하면 샘플 사전으로 남는다. 상태 줄은 "사전 로드됨: …" 또는 "사전 없음: 샘플 사전 사용"이다. "전체 사전 받기" 버튼은 `assets/nullime-ja.dict`를 받아 바꾸고, 파일 선택 칸은 사용자의 `.dict` 파일을 읽어 바꾼다 (D17, D18). 바꾸기 전에 조합 중인 텍스트를 확정한다.
