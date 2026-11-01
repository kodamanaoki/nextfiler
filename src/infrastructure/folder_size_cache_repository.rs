//! Persistence of the folder size cache (#1415). Reads and writes `folder_sizes.toml`.
//!
//! # Why a separate file from `config.toml`
//!
//! Same reason as [`tab_set_repository`](super::tab_set_repository). The settings are written
//! back as a whole on exit, so if the cache lived in the same file, a save in which the settings
//! fell back to their defaults would take the cache down with it as collateral. The reverse holds
//! as well: even if only the cache is corrupted, the settings are unaffected.
//!
//! # Handling of a corrupted original
//!
//! Unlike `TabSetRepository` / `TagRepository`, **this cache can be rebuilt** (measuring again
//! yields the same values). There is no need to set an unreadable or unparsable original aside
//! to `.invalid`; [`load`](FolderSizeCacheRepository::load) only has to return an empty list on
//! failure (the `log::warn` stays).
//!
//! # File format
//!
//! ```toml
//! version = 1
//!
//! [[entries]]
//! url = "file:///C:/work"
//! bytes = 123
//! files = 4
//! dirs = 1
//! measured_at = 1790000000
//! modified = 1789999999   # the key itself is omitted when it could not be obtained
//! ```

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::application::folder_size_cache::FolderSizeCacheEntry;

/// Schema version of `folder_sizes.toml`.
const CURRENT_FOLDER_SIZES_VERSION: u32 = 1;

/// Reads and writes `folder_sizes.toml`.
pub struct FolderSizeCacheRepository {
    file_path: PathBuf,
}

impl FolderSizeCacheRepository {
    /// Creates a repository for the given save location.
    pub fn new(file_path: impl AsRef<Path>) -> Self {
        Self {
            file_path: file_path.as_ref().to_path_buf(),
        }
    }

    /// Loads the cache. When the file is missing, unreadable or unparsable, an empty list is
    /// returned in every case (the cache can be rebuilt, so we neither block startup nor set the
    /// original aside).
    pub fn load(&self) -> Vec<FolderSizeCacheEntry> {
        let content = match fs::read_to_string(&self.file_path) {
            Ok(content) => content,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(e) => {
                log::warn!("Failed to read folder size cache file, starting empty: {e:?}");
                return Vec::new();
            }
        };
        match toml::from_str::<FolderSizeCacheFile>(&content) {
            // A file of a different version is not read. Interpreting it as v1 and saving would
            // overwrite the content of an unknown version with v1 (the cache can be rebuilt, so
            // starting empty does no harm).
            Ok(file) if file.version != CURRENT_FOLDER_SIZES_VERSION => {
                log::warn!(
                    "Unsupported folder size cache version {}, starting empty",
                    file.version
                );
                Vec::new()
            }
            Ok(file) => file
                .entries
                .into_iter()
                .map(FolderSizeCacheRow::into_entry)
                .collect(),
            Err(e) => {
                log::warn!("Failed to parse folder size cache TOML, starting empty: {e:?}");
                Vec::new()
            }
        }
    }

    /// Writes the cache. Instead of truncating the existing file and rewriting it in place, it
    /// writes to a temporary file in the same directory and replaces the original **only after
    /// the write is complete and `sync_all` has finished** (same procedure and same reason as
    /// `TabSetRepository::save`).
    pub fn save(&self, entries: &[FolderSizeCacheEntry]) -> Result<(), Box<dyn std::error::Error>> {
        let file = FolderSizeCacheFile {
            version: CURRENT_FOLDER_SIZES_VERSION,
            entries: entries
                .iter()
                .cloned()
                .map(FolderSizeCacheRow::from_entry)
                .collect(),
        };
        let content = toml::to_string(&file)?;
        let dir = self.file_path.parent().unwrap_or_else(|| Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(content.as_bytes())?;
        tmp.as_file().sync_all()?;
        tmp.persist(&self.file_path).map_err(|e| e.error)?;
        Ok(())
    }
}

// ─── File representation (serde) ─────────────────────────────────────────────
// We do not put serde on the application layer's `FolderSizeCacheEntry`; it stays confined to
// this layer (the same layering convention as the other repositories).

/// The whole of `folder_sizes.toml`. `#[serde(default)]` goes on the container (same reason as
/// `TabSetFile` — at field level, a single missing item sends the whole file back to the
/// defaults).
#[derive(Serialize, Deserialize, Debug, Default)]
#[serde(default)]
struct FolderSizeCacheFile {
    version: u32,
    entries: Vec<FolderSizeCacheRow>,
}

#[derive(Serialize, Deserialize, Debug, Default, Clone)]
#[serde(default)]
struct FolderSizeCacheRow {
    url: String,
    bytes: u64,
    files: usize,
    dirs: usize,
    measured_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    modified: Option<u64>,
}

impl FolderSizeCacheRow {
    fn from_entry(entry: FolderSizeCacheEntry) -> Self {
        Self {
            url: entry.url,
            bytes: entry.bytes,
            files: entry.files,
            dirs: entry.dirs,
            measured_at: entry.measured_at,
            modified: entry.modified,
        }
    }

    fn into_entry(self) -> FolderSizeCacheEntry {
        FolderSizeCacheEntry {
            url: self.url,
            bytes: self.bytes,
            files: self.files,
            dirs: self.dirs,
            measured_at: self.measured_at,
            modified: self.modified,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_repo() -> (tempfile::TempDir, FolderSizeCacheRepository) {
        let dir = tempfile::tempdir().expect("a temporary directory should be creatable");
        let repo = FolderSizeCacheRepository::new(dir.path().join("folder_sizes.toml"));
        (dir, repo)
    }

    fn sample() -> Vec<FolderSizeCacheEntry> {
        vec![
            FolderSizeCacheEntry {
                url: "file:///C:/work".to_string(),
                bytes: 123,
                files: 4,
                dirs: 1,
                measured_at: 1_790_000_000,
                modified: Some(1_789_999_999),
            },
            FolderSizeCacheEntry {
                url: "file:///C:/no-mtime".to_string(),
                bytes: 456,
                files: 2,
                dirs: 0,
                measured_at: 1_790_000_100,
                modified: None,
            },
        ]
    }

    /// save → load matches exactly, with `modified` both `Some` and `None`.
    #[test]
    fn round_trip() {
        let (_dir, repo) = temp_repo();
        let original = sample();
        repo.save(&original).expect("save should succeed");

        let loaded = repo.load();
        assert_eq!(loaded, original);
    }

    /// An entry without `modified` has no `modified` key at all in the TOML.
    #[test]
    fn missing_modified_is_omitted_from_the_file() {
        let (dir, repo) = temp_repo();
        repo.save(&sample()).expect("save should succeed");
        let text = fs::read_to_string(dir.path().join("folder_sizes.toml")).unwrap();
        assert!(
            text.contains("modified = 1789999999"),
            "the entry with an mtime should be written: {text}"
        );
        // The block of the second entry (`no-mtime`) has no `modified` key.
        let no_mtime_block = text
            .split("url = \"file:///C:/no-mtime\"")
            .nth(1)
            .unwrap_or("");
        assert!(
            !no_mtime_block.contains("modified"),
            "without an mtime the modified key should not appear: {text}"
        );
    }

    /// An unparsable file does not get set aside; startup proceeds empty (the cache can be
    /// rebuilt).
    #[test]
    fn unparsable_file_starts_empty() {
        let (dir, repo) = temp_repo();
        fs::write(dir.path().join("folder_sizes.toml"), "not toml [[[")
            .expect("should be writable");

        assert_eq!(repo.load(), Vec::new());
        assert!(
            !dir.path().join("folder_sizes.toml.invalid").exists(),
            "the cache can be rebuilt, so it should not be set aside"
        );
    }

    /// A file of a different version is not read (reading it as v1 and saving would overwrite an
    /// unknown version).
    #[test]
    fn a_different_version_starts_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("folder_sizes.toml");
        fs::write(
            &path,
            "version = 2

[[entries]]
url = \"file:///C:/work\"
bytes = 1
files = 1
dirs = 0
measured_at = 1
",
        )
        .unwrap();

        assert!(FolderSizeCacheRepository::new(&path).load().is_empty());
    }

    /// A missing file is not an error (the normal case on first launch).
    #[test]
    fn missing_file_is_not_an_error() {
        let (_dir, repo) = temp_repo();
        assert_eq!(repo.load(), Vec::new());
    }
}
