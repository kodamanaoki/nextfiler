//! Safe reading and writing of small JSON stores (#2875).
//!
//! Reading a corrupt JSON file as "empty" and then writing the whole store back
//! silently destroys every other record in it (known hosts, trusted certificates,
//! connection profiles). The helpers here separate "file is missing" from "file
//! could not be read or parsed", keep a copy of an unparsable original as
//! `<name>.invalid` before it is overwritten, and replace files atomically.
//! This is the same approach as `tag_repository` and `tab_set_repository`.

use crate::domain::error::{AppError, ErrorDetail};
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

/// Highest numeric suffix tried for a backup (`<name>.invalid.99`).
const MAX_BACKUP_SUFFIX: u32 = 99;

/// Backup candidates in order: `<name>.invalid`, `<name>.invalid.1` .. `.invalid.99`.
fn backup_candidates(path: &Path) -> impl Iterator<Item = PathBuf> {
    let base = path.as_os_str().to_os_string();
    (0..=MAX_BACKUP_SUFFIX).map(move |i| {
        let mut name = base.clone();
        name.push(".invalid");
        if i > 0 {
            name.push(format!(".{i}"));
        }
        PathBuf::from(name)
    })
}

/// Copies an unparsable original to `<name>.invalid` next to it.
///
/// It copies instead of renaming so that, if the copy fails, the original stays
/// in place. An earlier backup is never overwritten: it may be the only copy of
/// records that the current (rewritten) file no longer holds. Candidates
/// `.invalid`, `.invalid.1` .. `.invalid.99` are tried in order; one whose bytes
/// equal the original is reused (so restarting with the same damage does not
/// pile up copies), the first missing one is created with `create_new`, and
/// ones with different content (or that cannot be read) are skipped. Returns
/// the backup path on success, `None` if the original cannot be read or every
/// candidate is taken.
pub fn preserve_unparsable(path: &Path) -> Option<PathBuf> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            log::error!(
                "Failed to read unparsable {} for preserving: {}",
                path.display(),
                e
            );
            return None;
        }
    };
    for backup in backup_candidates(path) {
        match std::fs::read(&backup) {
            Ok(existing) if existing == bytes => return Some(backup),
            Ok(_) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => continue,
        }
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&backup)
            .and_then(|mut f| f.write_all(&bytes).and_then(|()| f.sync_all()));
        match written {
            Ok(()) => {
                log::warn!(
                    "Preserved unparsable {} as {}",
                    path.display(),
                    backup.display()
                );
                return Some(backup);
            }
            Err(e) => {
                log::error!(
                    "Failed to preserve unparsable {} as {}: {}",
                    path.display(),
                    backup.display(),
                    e
                );
                return None;
            }
        }
    }
    log::error!(
        "Failed to preserve unparsable {}: every backup name is taken",
        path.display()
    );
    None
}

/// Returns the first backup (`.invalid`, `.invalid.1` ..) that exists as a regular file.
pub fn existing_backup(path: &Path) -> Option<PathBuf> {
    backup_candidates(path).find(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file()))
}

/// Test helper: occupies every backup name with a directory so that
/// `preserve_unparsable` cannot succeed.
#[cfg(test)]
pub(crate) fn block_all_backups(path: &Path) {
    for backup in backup_candidates(path) {
        std::fs::create_dir(backup).unwrap();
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
    /// A backup of an original that could not be parsed is still there at this
    /// path. Later writes are allowed.
    Preserved(PathBuf),
    /// The file could not be read (I/O), or an unparsable original could not be
    /// preserved. Writes are refused for this session so the original is untouched.
    NotWritable,
}

/// Loads a store into memory for a cache-holding owner. A missing file yields
/// the default with no problem; any failure yields the default plus the problem.
///
/// While a backup of an unparsable original exists, `Preserved` is reported even
/// when the main file now parses (it was rewritten after the first accepted
/// record). Hosts that only live in the backup are indistinguishable from a first
/// connection until the user deals with it; deleting the backup file clears the notice.
pub fn load_json_for_cache<T: DeserializeOwned + Default>(
    path: &Path,
    label: &str,
) -> (T, Option<StoreLoadProblem>) {
    match read_json::<T>(path) {
        Ok(Some(v)) => {
            let problem = existing_backup(path).map(StoreLoadProblem::Preserved);
            (v, problem)
        }
        Ok(None) => {
            let problem = existing_backup(path).map(StoreLoadProblem::Preserved);
            (T::default(), problem)
        }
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
        log::warn!(
            "refusing to overwrite {} {}: {}",
            label,
            path.display(),
            reason
        );
        AppError::Io(
            ErrorDetail::key_with(
                "error-detail-refuse-overwrite",
                vec![("path", path.display().to_string())],
            )
            .into_io(std::io::ErrorKind::Other),
        )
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

    #[test]
    fn a_second_corruption_does_not_overwrite_the_first_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.json");
        std::fs::write(&path, b"{first").unwrap();
        let first = preserve_unparsable(&path).unwrap();
        assert_eq!(first, dir.path().join("store.json.invalid"));
        std::fs::write(&path, b"{second").unwrap();
        let second = preserve_unparsable(&path).unwrap();
        assert_eq!(second, dir.path().join("store.json.invalid.1"));
        assert_eq!(std::fs::read(&first).unwrap(), b"{first");
        assert_eq!(std::fs::read(&second).unwrap(), b"{second");
    }

    #[test]
    fn the_same_corruption_reuses_its_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.json");
        std::fs::write(&path, b"{broken").unwrap();
        let a = preserve_unparsable(&path).unwrap();
        let b = preserve_unparsable(&path).unwrap();
        assert_eq!(a, b);
        assert!(!dir.path().join("store.json.invalid.1").exists());
    }

    #[test]
    fn unreadable_file_is_not_writable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.json");
        // A directory in place of the file makes read_to_string fail with
        // something other than NotFound.
        std::fs::create_dir(&path).unwrap();
        let (v, problem) = load_json_for_cache::<Vec<i32>>(&path, "test store");
        assert!(v.is_empty());
        assert_eq!(problem, Some(StoreLoadProblem::NotWritable));
        assert!(guard_overwrite::<Vec<i32>>(&path, "test store").is_err());
    }
}
