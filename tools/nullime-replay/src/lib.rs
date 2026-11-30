//! Replays a NullIME Windows trace (docs/architecture.md "진단 로그"): feeds
//! the recorded engine inputs to a fresh engine and compares each Response
//! with the recorded one, and prints a one-line-per-event timeline.

use std::path::Path;

use nullime_engine::ja_asset::JaAsset;
use nullime_engine::{Engine, KeyEvent};
use serde_json::Value;

#[derive(Debug, PartialEq)]
pub struct Divergence {
    pub seq: u64,
    pub input: Value,
    pub expected: Value,
    pub actual: Value,
}

#[derive(Debug)]
pub struct Report {
    pub events: usize,
    pub engines: usize,
    /// Engine operations replayed (key, reset, set_context).
    pub inputs: usize,
    pub divergence: Option<Divergence>,
}

fn parse(text: &str) -> Result<Vec<Value>, String> {
    text.lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
        .map(|(i, l)| serde_json::from_str(l).map_err(|e| format!("line {}: {e}", i + 1)))
        .collect()
}

fn engine_for(dict: &Value, dict_override: Option<&Path>) -> Result<Engine, String> {
    let path = dict_override.map(Path::to_path_buf).or_else(|| dict["path"].as_str().map(Into::into));
    let Some(path) = path else { return Ok(Engine::new()) };
    let bytes = std::fs::read(&path).map_err(|e| format!("dictionary {}: {e} (pass --dict <path>)", path.display()))?;
    let asset = JaAsset::new(bytes).map_err(|e| format!("dictionary {}: {e}", path.display()))?;
    Ok(Engine::with_ja_dictionary(asset))
}

/// Stops at the first Response that differs from the recorded one.
pub fn replay(text: &str, dict_override: Option<&Path>) -> Result<Report, String> {
    let events = parse(text)?;
    let mut engines: Vec<(u64, Engine)> = Vec::new();
    let mut report = Report { events: events.len(), engines: 0, inputs: 0, divergence: None };
    for ev in &events {
        let kind = ev["ev"].as_str().unwrap_or("");
        let seq = ev["seq"].as_u64().unwrap_or(0);
        if !matches!(kind, "engine_new" | "engine_key" | "engine_reset" | "engine_set_context") {
            continue;
        }
        let id = ev["eng"].as_u64().ok_or(format!("seq {seq}: {kind} without eng"))?;
        if kind == "engine_new" {
            engines.retain(|(i, _)| *i != id);
            engines.push((id, engine_for(&ev["dict"], dict_override)?));
            report.engines += 1;
            continue;
        }
        let engine = &mut engines.iter_mut().find(|(i, _)| *i == id).ok_or(format!("seq {seq}: {kind} before engine_new"))?.1;
        report.inputs += 1;
        let (input, actual) = match kind {
            "engine_key" => {
                let key: KeyEvent = serde_json::from_value(ev["input"].clone()).map_err(|e| format!("seq {seq}: input: {e}"))?;
                (ev["input"].clone(), serde_json::to_value(engine.key(key)).map_err(|e| e.to_string())?)
            }
            "engine_reset" => (Value::String("reset".into()), serde_json::to_value(engine.reset()).map_err(|e| e.to_string())?),
            _ => {
                engine.set_context(ev["text"].as_str().unwrap_or(""));
                continue;
            }
        };
        if actual != ev["resp"] {
            report.divergence = Some(Divergence { seq, input, expected: ev["resp"].clone(), actual });
            break;
        }
    }
    Ok(report)
}

fn clip(s: String, max: usize) -> String {
    if s.chars().count() <= max {
        return s;
    }
    let head: String = s.chars().take(max).collect();
    format!("{head}...")
}

fn is_failure(ev: &Value, kind: &str) -> bool {
    let bad_hr = ev["hr"].as_str().is_some_and(|h| h.starts_with("0x8"));
    let bad_log = kind == "log" && ev["msg"].as_str().is_some_and(|m| ["fail", "refus", "error"].iter().any(|k| m.to_lowercase().contains(k)));
    bad_hr || bad_log || ev["err"].is_object()
}

/// One line per event: seq, delta from the previous event, thread, kind, fields.
/// "!!" marks OnCompositionTerminated, "! " a failure.
pub fn timeline(text: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut prev_us: Option<u64> = None;
    for ev in parse(text)? {
        let kind = ev["ev"].as_str().unwrap_or("?");
        let us = ev["us"].as_u64();
        let delta = match (us, prev_us) {
            (Some(a), Some(b)) => format!("+{:.1}ms", a.saturating_sub(b) as f64 / 1000.0),
            _ => String::new(),
        };
        prev_us = us.or(prev_us);
        let mark = if kind == "composition_terminated" {
            "!!"
        } else if is_failure(&ev, kind) {
            "! "
        } else {
            "  "
        };
        let fields: Vec<String> = ev
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(k, _)| !["seq", "t", "us", "tid", "ev"].contains(&k.as_str()))
            .map(|(k, v)| match v {
                Value::String(s) => format!("{k}={}", clip(s.clone(), 80)),
                v => format!("{k}={}", clip(v.to_string(), 100)),
            })
            .collect();
        out.push_str(&format!(
            "{:>5} {:>10} T{:<6} {mark} {kind:<24} {}\n",
            ev["seq"].as_u64().unwrap_or(0),
            delta,
            ev["tid"].as_u64().unwrap_or(0),
            fields.join(" ")
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Catches a replay that silently skips a changed Response: a recorded
    // response edited by hand must be reported as a divergence at its seq.
    #[test]
    fn reports_first_divergence() {
        let trace = concat!(
            "{\"seq\":1,\"ev\":\"engine_new\",\"eng\":1,\"dict\":{\"sample\":true}}\n",
            "{\"seq\":2,\"ev\":\"engine_key\",\"eng\":1,\"input\":{\"key\":{\"Char\":97},\"shift\":false,\"modifier\":false},\"resp\":{\"handled\":false,\"commit\":\"x\",\"preedit\":null}}\n",
        );
        let report = replay(trace, None).unwrap();
        assert_eq!(report.divergence.map(|d| d.seq), Some(2));
    }
}
