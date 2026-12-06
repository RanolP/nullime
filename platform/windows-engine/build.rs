//! Picks the dictionary compiled into the engine DLL: `NULLIME_DICT`, else
//! `nullime-ja.dict` at the repository root. Without one the engine uses its
//! sample dictionary (docs/architecture.md "일본어 사전 애셋").

use std::path::PathBuf;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(nullime_dict)");
    println!("cargo::rerun-if-env-changed=NULLIME_DICT");
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let path = std::env::var_os("NULLIME_DICT").map(PathBuf::from).unwrap_or_else(|| root.join("nullime-ja.dict"));
    println!("cargo::rerun-if-changed={}", path.display());
    if let Ok(path) = path.canonicalize() {
        println!("cargo::rustc-cfg=nullime_dict");
        println!("cargo::rustc-env=NULLIME_DICT_PATH={}", path.display());
    } else {
        println!("cargo::warning=no dictionary at {}; the engine uses its sample dictionary", path.display());
    }
}
