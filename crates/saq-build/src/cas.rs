//! Local content-addressed storage.

use saq_common::hash_bytes;
use std::fs;
use std::path::{Path, PathBuf};

pub fn store(cache_dir: &Path, source: &Path) -> Result<PathBuf, String> {
    let bytes = fs::read(source).map_err(|error| error.to_string())?;
    let hash = hash_bytes(&bytes);
    let directory = cache_dir.join("cas").join(&hash[..2]);
    fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    // Keep the source extension so MSVC's link.exe can identify object files
    // stored in the content-addressed cache.
    let extension = source.extension().and_then(|extension| extension.to_str());
    let object = match extension {
        Some(extension) if !extension.is_empty() => directory.join(format!("{hash}.{extension}")),
        _ => directory.join(&hash),
    };
    if !object.is_file() {
        let temporary = directory.join(format!("{hash}.tmp.{}", std::process::id()));
        fs::write(&temporary, &bytes).map_err(|error| error.to_string())?;
        fs::rename(&temporary, &object).map_err(|error| error.to_string())?;
    }
    Ok(object)
}

pub fn get(cache_dir: &Path, hash: &str) -> Option<PathBuf> {
    if hash.len() < 2 {
        return None;
    }
    let directory = cache_dir.join("cas").join(&hash[..2]);
    let exact = directory.join(hash);
    if exact.is_file() {
        return Some(exact);
    }
    let entries = fs::read_dir(directory).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| stem == hash)
        {
            return Some(path);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_and_deduplicates() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("a.bin");
        std::fs::write(&source, b"hello").unwrap();
        let first = store(dir.path(), &source).unwrap();
        let second = store(dir.path(), &source).unwrap();
        assert_eq!(first, second);
        assert!(first.is_file());
    }
}
