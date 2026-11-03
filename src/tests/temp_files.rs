//! Creates the temporary files that a test hands to the code under test in a form that can be
//! reclaimed **together with their siblings** (#1708).
//!
//! # Why not `NamedTempFile`
//!
//! The `Drop` of [`tempfile::NamedTempFile`] deletes **only that one file**, and
//! `NamedTempFile::new()` puts it **directly under** `%TEMP%`. What the code under test wrote to
//! the same place under another name is owned by no one, and stays even after the test ends.
//!
//! What was actually left behind were the siblings of [`ConfigRepository`], which makes
//! `<path>.bak` / `<path>.bak.tmp` (`write_backup`) and `<path>.invalid` (`preserve_unreadable`)
//! by appending a suffix as a string to the path of the settings file. 6 more appeared per
//! `cargo test` run, and by the time it was noticed 4,613 had accumulated directly under
//! `%TEMP%`. **It is a defect that does not turn red, so no number of green runs can detect
//! it.**
//!
//! # Rule
//!
//! **A path that a test hands to the code under test is placed inside a directory that the test
//! owns.** Whether the receiver writes siblings is not visible from the side that hands the path
//! over. If a temporary **directory** is owned, the siblings are also born in the same directory
//! and the `Drop` of [`tempfile::TempDir`] reclaims everything.
//!
//! This rule is bound by a scan in `tests/temp_file_ownership_test.rs` (not a single
//! `NamedTempFile::new()` without arguments is allowed). `NamedTempFile::new_in(dir)`, where the
//! caller decides the location, is out of scope — it does not appear directly under `%TEMP%`, so
//! `settings_archive` / `tag_repository` in the production code may stay as they are.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::infrastructure::config_repository::ConfigRepository;

/// One file that is owned together with its temporary directory.
///
/// Even if the code under test makes siblings of `<path>`, the `Drop` of the directory cleans
/// them up together.
pub struct TempFile {
    /// Not read, but held to align its lifetime with [`TempFile`]. Once this is dropped, what
    /// `path` points to disappears together with the directory.
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl TempFile {
    /// Creates a file `name` inside a temporary directory and writes `contents`.
    ///
    /// The caller decides the name because the code under test may look at the extension or the
    /// end (a sibling of `ConfigRepository` is `config.toml.bak`, not `config.bak`).
    pub fn with_contents(name: &str, contents: impl AsRef<[u8]>) -> Self {
        let dir = tempfile::tempdir().expect("failed to create the temporary directory for tests");
        let path = dir.path().join(name);
        fs::write(&path, contents).expect("failed to write the temporary file for tests");
        Self { _dir: dir, path }
    }

    /// The path of the file itself. Not the directory.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// A temporary `config.toml` to hand to [`ConfigRepository`], and the directory that contains it.
///
/// The contents are made **empty**. It is the same "exists but empty" state as when
/// `NamedTempFile` was used, and the route where the first `save` makes a `.bak`
/// (`back_up_before_overwrite`) is passed through as it is.
pub struct TempConfig {
    file: TempFile,
}

impl TempConfig {
    pub fn new() -> Self {
        Self {
            file: TempFile::with_contents("config.toml", b""),
        }
    }

    /// The path of the settings file. A test writes here when it sets up the contents.
    pub fn path(&self) -> &Path {
        self.file.path()
    }

    /// A [`ConfigRepository`] that reads and writes this file.
    ///
    /// **It returns a different instance on every call.** `ConfigRepository` holds in the
    /// instance whether "a `.bak` was taken in this launch" (`backup_taken`) and whether "saving
    /// was stopped" (`save_blocked`), so a test that wants to see the same state must make one
    /// and share it.
    pub fn repository(&self) -> ConfigRepository {
        ConfigRepository::new(self.path())
    }

    /// The shared-reference form that `WindowState` and others require. Like
    /// [`repository`](Self::repository), it is newly made on every call.
    pub fn shared(&self) -> Arc<ConfigRepository> {
        Arc::new(self.repository())
    }
}

impl Default for TempConfig {
    fn default() -> Self {
        Self::new()
    }
}
