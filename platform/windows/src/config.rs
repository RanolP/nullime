//! `%APPDATA%\nullime\config.json`, read once per process at the first
//! ActivateEx. The DLL never writes it. Unknown fields are ignored so an older
//! DLL still reads a newer file.

use std::path::PathBuf;
use std::sync::OnceLock;

use serde::Deserialize;

#[derive(Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Config {
    pub trace: TraceConfig,
}

#[derive(Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct TraceConfig {
    pub enabled: bool,
}

static CONFIG: OnceLock<Config> = OnceLock::new();

pub fn get() -> &'static Config {
    CONFIG.get_or_init(load)
}

fn path() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join("nullime").join("config.json"))
}

pub fn parse(text: &str) -> Result<Config, serde_json::Error> {
    serde_json::from_str(text)
}

/// Missing file: defaults, silently. Unreadable or invalid: defaults, and the
/// path and error (with line/column) go to OutputDebugString.
fn load() -> Config {
    let Some(path) = path() else { return Config::default() };
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Config::default(),
        Err(e) => {
            crate::log(&format!("config: cannot read {}: {e}; using defaults", path.display()));
            return Config::default();
        }
    };
    parse(&text).unwrap_or_else(|e| {
        crate::log(&format!("config: {}: invalid JSON at line {} column {}: {e}; using defaults", path.display(), e.line(), e.column()));
        Config::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Catches a typo'd, partial or newer config silently turning tracing off
    // or failing activation: `{}` must parse to defaults and unknown fields
    // must not reject the file.
    #[test]
    fn parses_empty_and_future_configs() {
        assert!(!parse("{}").unwrap().trace.enabled);
        assert!(parse(r#"{"trace":{"enabled":true},"future":1}"#).unwrap().trace.enabled);
    }
}
