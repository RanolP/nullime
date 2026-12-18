//! English: the keystrokes as typed.

use crate::{Candidate, Interpreter, Lang, Stroke};

pub struct EnglishInterpreter;

impl Interpreter for EnglishInterpreter {
    fn interpret(&self, strokes: &[Stroke]) -> Vec<Candidate> {
        let text = strokes
            .iter()
            .map(|s| if s.shift { s.ch.to_ascii_uppercase() } else { s.ch } as char)
            .collect();
        vec![Candidate { text, lang: Lang::En, cost: None }]
    }
}

/// STAND-IN word list for the baseline scorer (lowercase); the real language
/// model is undecided (D7). Includes common unit abbreviations so `0.1mm`
/// reads as English.
pub const SAMPLE_WORDS: &[&str] = &[
    "a", "about", "after", "again", "all", "also", "an", "and", "any", "are", "as", "at", "back",
    "be", "because", "been", "before", "being", "best", "but", "by", "call", "can", "code", "come",
    "could", "data", "day", "did", "do", "does", "down", "each", "even", "file", "find", "first",
    "for", "from", "get", "give", "go", "good", "great", "had", "has", "have", "he", "hello", "help",
    "her", "here", "hi", "him", "his", "how", "i", "if", "in", "input", "into", "is", "it", "its",
    "just", "key", "know", "language", "like", "line", "little", "long", "look", "make", "man",
    "many", "may", "me", "more", "most", "my", "name", "new", "no", "not", "now", "of", "off", "ok",
    "old", "on", "one", "only", "or", "other", "our", "out", "over", "people", "please", "rust",
    "sake", "said", "same", "say", "see", "she", "should", "so", "some", "start", "such", "take",
    "test", "text", "than", "thank", "thanks", "that", "the", "their", "them", "then", "there",
    "these", "they", "thing", "think", "this", "time", "to", "two", "type", "up", "us", "use",
    "very", "want", "was", "way", "we", "well", "were", "what", "when", "where", "which", "who",
    "why", "will", "with", "word", "work", "world", "would", "wow", "write", "year", "yes", "you", "your",
    "mm", "cm", "km", "kg", "mg", "ml", "px", "pt", "em", "ms", "kb", "mb", "gb",
];

/// Every word an English reading may be before a Korean particle without
/// paying the full switch (`BaselineScorer::believable_english`): common
/// English words, SAMPLE_WORDS, CLI_WORDS and developer terms, lowercase, one
/// per line. Tatoeba English sentences give the common words (NOTICE).
pub fn known_words() -> impl Iterator<Item = &'static str> {
    include_str!("../data/en_words.txt").lines().filter(|w| !w.is_empty())
}

/// Developer acronyms and terms that earn the English word bonus
/// (`scorer::EN_WORD_BONUS`) although the letter trigram reads them as random
/// keys, so their 두벌식 reading wins (`gpt` -> 헷, `xml` -> 틔). Kept closed:
/// the bonus for all of `known_words` also flips `anime` and `TTS`.
pub const DEV_WORDS: &[&str] = &[
    "api", "cpu", "gpu", "gpt", "llm", "xml", "json", "yaml", "toml", "html", "css", "sql", "http", "https",
    "url", "uri", "ssh", "ssl", "tls", "tcp", "udp", "dns", "ide", "sdk", "cli", "gui", "ui", "ux", "ai",
    "ml", "os", "ram", "ssd", "usb", "pdf", "csv", "svg", "png", "jpg", "gif", "regex", "oauth", "jwt",
    "rest", "grpc", "wasm", "npm", "pr", "ci", "cd", "node", "deno", "tmux", "rustfmt", "monorepo", "mcp", "docs", "db", "txt", "sse", "tsdown", "goroutine", "goroutines", "lisp",
];

/// English function words no Korean writer uses as a noun, so no particle
/// follows them: `sodptj` is 내에서, not so|에서 (`do|가` for 애가, `to|에서`
/// for 새에서 likewise). Words that name a keyword, a field or a switch in
/// Korean writing (`if문`, `for문`, `on으로`, `from절`, `this가`) are left out.
pub const FUNCTION_WORDS: &[&str] = &[
    "so", "too", "to", "do", "does", "did", "the", "an", "than", "but", "of", "at", "by",
];

/// Shell commands and their usual arguments (lowercase). The letter trigram
/// reads most of them as random keys, so their 두벌식 reading wins (`cmd` ->
/// 층, `rm` -> 그, `dir` -> 약); after English text the scorer lifts them
/// above it (`Scorer::context_switch_penalty`).
pub const CLI_WORDS: &[&str] = &[
    "cmd", "sh", "bash", "zsh", "fish", "ls", "cd", "pwd", "rm", "rmdir", "mkdir", "mv", "cp", "ln",
    "cat", "less", "grep", "rg", "sed", "awk", "find", "xargs", "head", "tail", "wc", "sort", "uniq",
    "echo", "env", "export", "chmod", "chown", "sudo", "su", "ssh", "scp", "rsync", "curl", "wget",
    "tar", "zip", "unzip", "gzip", "ps", "kill", "top", "htop", "df", "du", "man", "vi", "vim",
    "nvim", "nano", "emacs", "tmux", "git", "gh", "npm", "npx", "pnpm", "yarn", "bun", "node", "deno",
    "pip", "uv", "brew", "apt", "dnf", "make", "cmake", "cargo", "rustc", "rustup", "gcc", "clang",
    "go", "docker", "kubectl", "dir", "cls", "del", "exe", "cli", "stdin", "stdout", "stderr",
    "src", "bin", "dev", "tmp", "usr", "etc", "lib",
];
