//! nullime-replay <trace.jsonl> [--dict <path>] [--timeline]

use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut trace = None;
    let mut dict = None;
    let mut timeline = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--timeline" => timeline = true,
            "--dict" => dict = args.next().map(PathBuf::from),
            _ if trace.is_none() => trace = Some(PathBuf::from(a)),
            _ => return usage(),
        }
    }
    let Some(trace) = trace else { return usage() };
    let text = match std::fs::read_to_string(&trace) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{}: {e}", trace.display());
            return ExitCode::from(2);
        }
    };
    if timeline {
        return match nullime_replay::timeline(&text) {
            Ok(t) => {
                print!("{t}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{e}");
                ExitCode::from(2)
            }
        };
    }
    match nullime_replay::replay(&text, dict.as_deref()) {
        Ok(r) => {
            println!("{} events, {} engines, {} engine inputs replayed", r.events, r.engines, r.inputs);
            match r.divergence {
                None => {
                    println!("no divergence");
                    ExitCode::SUCCESS
                }
                Some(d) => {
                    println!("DIVERGED at seq {}\n  input:    {}\n  expected: {}\n  actual:   {}", d.seq, d.input, d.expected, d.actual);
                    ExitCode::from(1)
                }
            }
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(2)
        }
    }
}

fn usage() -> ExitCode {
    eprintln!("usage: nullime-replay <trace.jsonl> [--dict <path>] [--timeline]");
    ExitCode::from(2)
}
