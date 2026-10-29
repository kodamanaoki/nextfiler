//! Safe reading and writing of small JSON stores (#2875).
//!
//! Reading a corrupt JSON file as "empty" and then writing the whole store back
//! silently destroys every other record in it (known hosts, trusted certificates,
//! connection profiles). The helpers here separate "file is missing" from "file
//! could not be read or parsed", keep a copy of an unparsable original as
//! `<name>.invalid` before it is overwritten, and replace files atomically.
//! This is the same approach as `tag_repository` and `tab_set_repository`.

use crate::domain::error::AppError;
use serde::{Serialize, de::DeserializeOwned};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Why a JSON file could not be loaded.
#[derive(Debug)]
pub enum JsonReadFailure {
    /// The file exists (or its state is unknown) but reading it failed.
    Read(std::io::Error),
    /// The file was read but its content is not valid for the target type.
    Parse(serde_json::Error),
}

/// Reads and parses a JSON file. Only `NotFound` means "missing" (`Ok(None)`).
///
/// `Path::exists()` is deliberately not used: it folds a failing metadata call
/// into "does not exist", which would be treated as an empty store.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, JsonReadFailure> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(JsonReadFailure::Parse),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(JsonReadFailure::Read(e)),
    }
}

/// Copies an unparsable original to `<name>.invalid` next to it.
///
/// It copies instead of renaming so that, if the copy fails, the original stays
/// in place. An existing `.invalid` file is overwritten. Returns the backup path
/// on success.
pub fn preserve_unparsable(path: &Path) -> Option<PathBuf> {
    let mut name = path.as_os_str().to_os_string();
    name.push(".invalid");
    let backup = PathBuf::from(name);
    match std::fs::copy(path, &backup) {
        Ok(_) => {
            log::warn!(
                "Preserved unparsable {} as {}",
                path.display(),
                backup.display()
            );
            Some(backup)
        }
        Err(e) => {
            log::error!(
                "Failed to preserve unparsable {} as {}: {}",
                path.display(),
                backup.display(),
                e
            );
            None
        }
    }
}

/// Serializes `value` and replaces `path` atomically (temp file in the same
/// directory, flushed to disk, then renamed over the target).
pub fn write_json_atomically<T: Serialize + ?Sized>(
    path: &Path,
    value: &T,
) -> Result<(), AppError> {
    let to_app = |e: String| AppError::Io(std::io::Error::other(e));
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(parent).map_err(|e| to_app(e.to_string()))?;
    let json = serde_json::to_string_pretty(value).map_err(|e| to_app(e.to_string()))?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|e| to_app(e.to_string()))?;
    tmp.write_all(json.as_bytes())
        .map_err(|e| to_app(e.to_string()))?;
    tmp.as_file()
        .sync_all()
        .map_err(|e| to_app(e.to_string()))?;
    tmp.persist(path).map_err(|e| to_app(e.error.to_string()))?;
    Ok(())
}

/// State of a store whose file could not be loaded cleanly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreLoadProblem {
    /// The original could not be parsed and has been preserved at this path.
    /// Later writes are allowed.
    Preserved(PathBuf),
    /// The file could not be read (I/O), or an unparsable original could not be
    /// preserved. Writes are refused for this session so the original is untouched.
    NotWritable,
}

/// Loads a store into memory for a cache-holding owner. A missing file yields
/// the default with no problem; any failure yields the default plus the problem.
pub fn load_json_for_cache<T: DeserializeOwned + Default>(
    path: &Path,
    label: &str,
) -> (T, Option<StoreLoadProblem>) {
    match read_json::<T>(path) {
        Ok(Some(v)) => (v, None),
        Ok(None) => (T::default(), None),
        Err(JsonReadFailure::Read(e)) => {
            log::warn!("Failed to read {} {}: {}", label, path.display(), e);
            (T::default(), Some(StoreLoadProblem::NotWritable))
        }
        Err(JsonReadFailure::Parse(e)) => {
            log::error!("Failed to parse {} {}: {}", label, path.display(), e);
            let problem = match preserve_unparsable(path) {
                Some(p) => StoreLoadProblem::Preserved(p),
                None => StoreLoadProblem::NotWritable,
            };
            (T::default(), Some(problem))
        }
    }
}

/// Checks the current file right before it is overwritten.
///
/// Fine if it is missing or valid. If it is unparsable it is preserved first and
/// the write may go on; if that fails, or the file cannot be read at all (it may
/// only be momentarily locked), the write is refused and the original is left alone.
pub fn guard_overwrite<T: DeserializeOwned>(path: &Path, label: &str) -> Result<(), AppError> {
    let refuse = |reason: String| {
        AppError::Io(std::io::Error::other(format!(
            "refusing to overwrite {} {}: {}",
            label,
            path.display(),
            reason
        )))
    };
    match read_json::<T>(path) {
        Ok(_) => Ok(()),
        Err(JsonReadFailure::Parse(e)) => {
            if preserve_unparsable(path).is_some() {
                Ok(())
            } else {
                Err(refuse(format!(
                    "it is unparsable ({e}) and could not be preserved"
                )))
            }
        }
        Err(JsonReadFailure::Read(e)) => Err(refuse(format!("it could not be read ({e})"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_json_atomically_replaces_existing_file_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.json");
        std::fs::write(&path, b"old").unwrap();
        write_json_atomically(&path, &vec![1, 2, 3]).unwrap();
        let back: Vec<i32> = read_json(&path).unwrap().unwrap();
        assert_eq!(back, vec![1, 2, 3]);
        let count = std::fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(count, 1, "only the target file may remain");
    }

    #[test]
    fn read_json_treats_only_not_found_as_missing() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.json");
        assert!(matches!(read_json::<Vec<i32>>(&missing), Ok(None)));
        let bad = dir.path().join("bad.json");
        std::fs::write(&bad, b"{not json").unwrap();
        assert!(matches!(
            read_json::<Vec<i32>>(&bad),
            Err(JsonReadFailure::Parse(_))
        ));
    }
}
