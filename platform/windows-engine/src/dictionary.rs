//! `nullime-ja.dict`, memory-mapped once per loaded engine DLL and shared by
//! every engine it creates (docs/architecture.md "일본어 사전 애셋").

use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::OnceLock;

use nullime_engine::ja_asset::JaAsset;
use nullime_engine::Engine;
use serde_json::{json, Value};
use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;

/// The first path asked for wins: the host passes the same one every time.
static ASSET: OnceLock<(Option<JaAsset>, Value)> = OnceLock::new();

struct MappedFile(memmap2::Mmap);

impl AsRef<[u8]> for MappedFile {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

// SAFETY: a read-only map keeps its address and length for its life, and its
// contents cannot change: `map` opens the file sharing read access only, so
// Windows refuses every open for writing or deleting while the handle lives,
// and memmap2 keeps a duplicate of that handle for as long as the map.
unsafe impl nullime_engine::ja_asset::StableBytes for MappedFile {}

/// An engine using the mapped dictionary, or the built-in sample when it is
/// missing or invalid, and what it was built from (recorded in the trace so
/// replay loads the same dictionary; an `error` says why the sample).
pub fn engine(path: &Path) -> (Engine, Value) {
    let (asset, describe) = ASSET.get_or_init(|| load(path));
    let engine = match asset {
        Some(asset) => Engine::with_ja_dictionary(asset.clone()),
        None => Engine::new(),
    };
    (engine, describe.clone())
}

fn load(path: &Path) -> (Option<JaAsset>, Value) {
    let result = map(path)
        .map_err(|e| e.to_string())
        .and_then(|map| JaAsset::new(map).map_err(|e| e.to_string()));
    match result {
        Ok(asset) => {
            let describe = json!({ "path": path.display().to_string(), "entries": asset.entry_count() });
            (Some(asset), describe)
        }
        Err(e) => (None, json!({ "sample": true, "error": format!("{}: {e}", path.display()) })),
    }
}

/// Maps `path` sharing read access only, which is what makes `MappedFile`'s
/// `StableBytes` promise hold. Fails if another process already holds write
/// access to the file.
fn map(path: &Path) -> std::io::Result<MappedFile> {
    let file = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0).open(path)?;
    // SAFETY: see `MappedFile`.
    Ok(MappedFile(unsafe { memmap2::Mmap::map(&file) }?))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Catches a regression to a plain `File::open`, which shares write access
    // and lets another process change the trie under yada's unchecked reads;
    // also checks that the lock outlives the `File`, which `map` drops.
    #[test]
    fn mapped_file_refuses_writers_until_unmapped() {
        const ERROR_SHARING_VIOLATION: i32 = 32;
        let path = std::env::temp_dir().join(format!("nullime-share-{}.bin", std::process::id()));
        std::fs::write(&path, [1u8; 64]).unwrap();
        let mapped = map(&path).unwrap();
        let writer = std::fs::OpenOptions::new().write(true).open(&path);
        assert_eq!(writer.err().and_then(|e| e.raw_os_error()), Some(ERROR_SHARING_VIOLATION));
        assert!(std::fs::remove_file(&path).is_err());
        drop(mapped);
        std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
    }
}
