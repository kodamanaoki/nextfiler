//! Persistence of tab sets (#1396). Reads and writes `tab_sets.toml` next to the exe.
//!
//! # Why a separate file from `config.toml`
//!
//! The settings are **written back as a whole** on exit (#1289 / #1290). Tab sets are an asset
//! of the user that grows the more they are used, so if they lived in the same file, a save in
//! which the settings fell back to their defaults once would take the tab sets down with it as
//! collateral. They are split for the same reason as [`tag_repository`](super::tag_repository).
//!
//! # Why there is no cache
//!
//! This repository holds no state and reads the file on every operation. Even if loading the
//! settings (a replacement by import) swaps out `tab_sets.toml` through another route, there is
//! no risk that the next operation reads back a stale in-memory cache — there is no need to
//! call a reload explicitly.
//!
//! # Handling of a corrupted original
//!
//! Operations that rewrite (save, delete) always re-read through
//! [`TabSetRepository::load_for_update`] before writing. **The decision is made every time,
//! just before writing** (it is not decided once at startup and remembered):
//!
//! - An original that cannot be parsed as TOML is **copied** to `tab_sets.toml.invalid` and then
//!   rewritten (same as [`TagRepository`](super::tag_repository::TagRepository)). If the copy
//!   cannot be made, nothing is written.
//! - When it **could not be read** (an I/O error such as a sharing violation or ACL), nothing is
//!   written. A sync folder or antivirus may merely be holding the file for a moment, and
//!   rewriting from an empty list here would erase the other tab sets. The next operation can
//!   simply try reading again, so there is no need to remember a prohibition either.
//!
//! # File format
//!
//! ```toml
//! version = 1
//!
//! [[sets]]
//! name = "Work"
//! dual = true
//! active_pane = 0
//!
//! [[sets.panes]]
//! tabs = ["file:///C:/work", "file:///C:/work/reports"]
//! active = 0
//! locked = [1]
//!
//! [[sets.panes]]
//! tabs = ["file:///C:/tmp"]
//! active = 0
//! ```
//!
//! A tab's path is the string of `VirtualPath::to_canonical_url()`. This layer does not
//! interpret it.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Schema version of `tab_sets.toml`. The loading side only records it for future migrations; at
/// present the only value is 1.
const CURRENT_TAB_SETS_VERSION: u32 = 1;

/// The reason a load failed. Returned so that the caller can decide whether the original should
/// be set aside.
///
/// **A missing file is not a failure** (the normal case on first launch), so it is never this
/// type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabSetLoadFailure {
    /// The file exists but could not be read (ACL, I/O error).
    Read,
    /// It could not be parsed as TOML.
    Parse,
}

/// One tab set.
///
/// `#[serde(default)]` goes on the container for the same reason as [`TabSetFile`] — to avoid a
/// hand-edited file becoming entirely unreadable because of a single missing item.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TabSet {
    pub name: String,
    pub dual: bool,
    pub active_pane: usize,
    pub panes: Vec<TabSetPane>,
}

/// One pane's worth of a tab set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TabSetPane {
    pub tabs: Vec<String>,
    pub active: usize,
    /// Indices of the locked tabs (#1395). When empty, the `locked` key itself is omitted from
    /// the TOML (so the file is not bloated by the large majority of panes that use no locks).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locked: Vec<usize>,
}

/// Reads and writes `tab_sets.toml`.
pub struct TabSetRepository {
    file_path: PathBuf,
}

impl TabSetRepository {
    /// Creates a repository for the given save location.
    pub fn new(file_path: impl AsRef<Path>) -> Self {
        Self {
            file_path: file_path.as_ref().to_path_buf(),
        }
    }

    /// Loads the tab sets. Even on failure it does not block startup; it continues with an empty
    /// list (the failure is returned alongside).
    ///
    /// The **only** non-failure is a missing file. `Path::exists()` is not used for the check,
    /// for the same reason as [`TagRepository::load`](super::tag_repository::TagRepository::load):
    /// a failure to get the metadata would collapse into "does not exist" and the file would be
    /// overwritten without being set aside.
    pub fn load(&self) -> (Vec<TabSet>, Option<TabSetLoadFailure>) {
        let content = match fs::read_to_string(&self.file_path) {
            Ok(content) => content,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return (Vec::new(), None);
            }
            Err(e) => {
                log::warn!("Failed to read tab sets file, starting with none: {e:?}");
                return (Vec::new(), Some(TabSetLoadFailure::Read));
            }
        };
        match toml::from_str::<TabSetFile>(&content) {
            Ok(file) => (file.sets, None),
            Err(e) => {
                log::warn!("Failed to parse tab sets TOML, starting with none: {e:?}");
                (Vec::new(), Some(TabSetLoadFailure::Parse))
            }
        }
    }

    /// Reads before rewriting. Modify the returned list and pass it to [`save`](Self::save).
    ///
    /// On `Err` you **must not write** (the module doc, "Handling of a corrupted original"):
    ///
    /// - [`TabSetLoadFailure::Read`] — it could not be read. The original is left alone.
    /// - [`TabSetLoadFailure::Parse`] — it could not be parsed, and the copy to `.invalid` also
    ///   failed.
    ///
    /// When it could not be parsed but the copy succeeded, an empty list is returned (the
    /// original remains in `.invalid`).
    pub fn load_for_update(&self) -> Result<Vec<TabSet>, TabSetLoadFailure> {
        match self.load() {
            (sets, None) => Ok(sets),
            (_, Some(TabSetLoadFailure::Read)) => Err(TabSetLoadFailure::Read),
            (_, Some(TabSetLoadFailure::Parse)) => self
                .preserve_unparsable()
                .map(|_| Vec::new())
                .ok_or(TabSetLoadFailure::Parse),
        }
    }

    /// Writes the tab sets. A rewriting operation must reach here only when
    /// [`load_for_update`](Self::load_for_update) returned `Ok`.
    ///
    /// Instead of truncating the existing file and rewriting it in place, it writes to a
    /// temporary file in the same directory and replaces the original **only after the write is
    /// complete and `sync_all` has finished** (same procedure and same reason as
    /// [`TagRepository::save`](super::tag_repository::TagRepository::save)).
    pub fn save(&self, sets: &[TabSet]) -> Result<(), Box<dyn std::error::Error>> {
        let file = TabSetFile {
            version: CURRENT_TAB_SETS_VERSION,
            sets: sets.to_vec(),
        };
        let content = toml::to_string(&file)?;
        let dir = self.file_path.parent().unwrap_or_else(|| Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(content.as_bytes())?;
        tmp.as_file().sync_all()?;
        tmp.persist(&self.file_path).map_err(|e| e.error)?;
        Ok(())
    }

    /// Copies the unparsable `tab_sets.toml` to `tab_sets.toml.invalid` and returns where it
    /// went. `None` on failure. It is `copy` rather than `rename` so that the original stays in
    /// place even if setting it aside fails.
    fn preserve_unparsable(&self) -> Option<PathBuf> {
        let mut name = self.file_path.clone().into_os_string();
        name.push(".invalid");
        let backup = PathBuf::from(name);
        match fs::copy(&self.file_path, &backup) {
            Ok(_) => {
                log::warn!(
                    "Preserved unreadable tab sets file as {} before it gets overwritten",
                    backup.display()
                );
                Some(backup)
            }
            Err(e) => {
                log::error!(
                    "Failed to preserve unreadable tab sets file to {}: {e:?}. Not overwriting it",
                    backup.display()
                );
                None
            }
        }
    }
}

/// Replaces an existing entry **in the same position** on an exact name match, or appends at
/// the end if there is none.
///
/// The position is kept so that the order of the lists (menu, dialog) does not change at every
/// overwriting save.
pub fn upsert(sets: &mut Vec<TabSet>, set: TabSet) {
    if let Some(existing) = sets.iter_mut().find(|s| s.name == set.name) {
        *existing = set;
    } else {
        sets.push(set);
    }
}

/// Deletes the one entry whose name matches. Returns `true` if it was deleted.
pub fn remove(sets: &mut Vec<TabSet>, name: &str) -> bool {
    let before = sets.len();
    sets.retain(|s| s.name != name);
    sets.len() != before
}

/// Finds the tab set whose name matches.
pub fn find<'a>(sets: &'a [TabSet], name: &str) -> Option<&'a TabSet> {
    sets.iter().find(|s| s.name == name)
}

// ─── File representation (serde) ─────────────────────────────────────────────

/// The whole of `tab_sets.toml`. `#[serde(default)]` goes on the **container** (#1289).
/// At field level, a single missing item sends the whole file back to the defaults.
#[derive(Serialize, Deserialize, Debug, Default)]
#[serde(default)]
struct TabSetFile {
    version: u32,
    sets: Vec<TabSet>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_repo() -> (tempfile::TempDir, TabSetRepository) {
        let dir = tempfile::tempdir().expect("a temporary directory should be creatable");
        let repo = TabSetRepository::new(dir.path().join("tab_sets.toml"));
        (dir, repo)
    }

    fn sample() -> Vec<TabSet> {
        vec![TabSet {
            name: "作業用".to_string(),
            dual: true,
            active_pane: 1,
            panes: vec![
                TabSetPane {
                    tabs: vec![
                        "file:///C:/work".to_string(),
                        "file:///C:/work/reports".to_string(),
                    ],
                    active: 1,
                    locked: vec![0],
                },
                TabSetPane {
                    tabs: vec!["file:///C:/tmp".to_string()],
                    active: 0,
                    locked: Vec::new(),
                },
            ],
        }]
    }

    /// Every field — tabs, locks, active, active_pane — matches exactly across save → load.
    /// If any one is lost, merely saving and reopening changes the contents of the tab set.
    #[test]
    fn round_trip_preserves_tabs_locks_active_and_dual() {
        let (_dir, repo) = temp_repo();
        let original = sample();
        repo.save(&original).expect("save should succeed");

        let (loaded, failure) = repo.load();
        assert_eq!(failure, None);
        assert_eq!(loaded, original);
    }

    /// A missing file is the normal case on first launch. If it were treated as a failure, an
    /// empty `tab_sets.toml.invalid` would be created at every startup.
    #[test]
    fn missing_file_is_empty_not_failure() {
        let (_dir, repo) = temp_repo();
        let (loaded, failure) = repo.load();
        assert!(loaded.is_empty());
        assert_eq!(failure, None);
    }

    /// An unparsable original is copied to `.invalid`, and then rewriting is allowed as an empty
    /// list.
    #[test]
    fn unparsable_file_is_preserved_before_update() {
        let (dir, repo) = temp_repo();
        let path = dir.path().join("tab_sets.toml");
        fs::write(&path, "this is not toml [[[").expect("should be writable");

        assert_eq!(repo.load().1, Some(TabSetLoadFailure::Parse));
        let sets = repo
            .load_for_update()
            .expect("it was set aside, so updating is allowed");
        assert!(sets.is_empty());

        let backup = dir.path().join("tab_sets.toml.invalid");
        assert_eq!(fs::read_to_string(&backup).unwrap(), "this is not toml [[[");
        assert!(
            path.exists(),
            "the original also stays in place (copy, not rename)"
        );
    }

    /// If the copy cannot be made, rewriting is not allowed. Otherwise an empty list would erase
    /// the only remaining original.
    #[test]
    fn update_is_refused_when_the_broken_original_cannot_be_preserved() {
        let (dir, repo) = temp_repo();
        fs::write(dir.path().join("tab_sets.toml"), "not toml [[[").expect("should be writable");
        // Making the set-aside destination a directory makes `fs::copy` fail.
        fs::create_dir(dir.path().join("tab_sets.toml.invalid")).expect("should be creatable");

        assert_eq!(repo.load_for_update(), Err(TabSetLoadFailure::Parse));
    }

    /// The prohibition is not remembered: once the obstacle at the set-aside destination is
    /// removed, the next rewrite goes through (no restart needed).
    #[test]
    fn a_refused_update_does_not_stick() {
        let (dir, repo) = temp_repo();
        fs::write(dir.path().join("tab_sets.toml"), "not toml [[[").expect("should be writable");
        let blocker = dir.path().join("tab_sets.toml.invalid");
        fs::create_dir(&blocker).expect("should be creatable");
        assert!(repo.load_for_update().is_err());

        fs::remove_dir(&blocker).expect("should be removable");
        assert_eq!(repo.load_for_update(), Ok(Vec::new()));
    }

    /// When it **could not be read** (an I/O error), rewriting is not allowed, and neither the
    /// original nor `.invalid` is touched. Even if a sync folder or similar is only holding the
    /// file for a moment, rewriting from an empty list would erase the other tab sets.
    #[test]
    fn unreadable_file_refuses_update_without_touching_it() {
        let (dir, repo) = temp_repo();
        // Making the path a directory makes `read_to_string` fail with something other than
        // NotFound.
        fs::create_dir(dir.path().join("tab_sets.toml")).expect("should be creatable");

        assert_eq!(repo.load().1, Some(TabSetLoadFailure::Read));
        assert_eq!(repo.load_for_update(), Err(TabSetLoadFailure::Read));
        assert!(!dir.path().join("tab_sets.toml.invalid").exists());
    }

    /// Upserting a second entry with a matching name replaces the contents in that position
    /// without changing the count. A new name is appended at the end.
    #[test]
    fn upsert_same_name_replaces_in_place() {
        let mut sets = vec![
            TabSet {
                name: "a".to_string(),
                dual: false,
                active_pane: 0,
                panes: vec![],
            },
            TabSet {
                name: "b".to_string(),
                dual: false,
                active_pane: 0,
                panes: vec![],
            },
            TabSet {
                name: "c".to_string(),
                dual: false,
                active_pane: 0,
                panes: vec![],
            },
        ];

        upsert(
            &mut sets,
            TabSet {
                name: "b".to_string(),
                dual: true,
                active_pane: 2,
                panes: vec![],
            },
        );
        assert_eq!(sets.len(), 3);
        assert_eq!(sets[1].name, "b");
        assert!(sets[1].dual);
        assert_eq!(sets[1].active_pane, 2);

        upsert(
            &mut sets,
            TabSet {
                name: "d".to_string(),
                dual: false,
                active_pane: 0,
                panes: vec![],
            },
        );
        assert_eq!(sets.len(), 4);
        assert_eq!(sets[3].name, "d");
    }

    /// Only the one entry whose name matches is removed. A name that does not exist does nothing
    /// and returns `false`.
    #[test]
    fn remove_by_name() {
        let mut sets = sample();
        sets.push(TabSet {
            name: "別".to_string(),
            dual: false,
            active_pane: 0,
            panes: vec![],
        });

        assert!(!remove(&mut sets, "無い名前"));
        assert_eq!(sets.len(), 2);

        assert!(remove(&mut sets, "作業用"));
        assert_eq!(sets.len(), 1);
        assert_eq!(sets[0].name, "別");

        assert_eq!(find(&sets, "別").map(|s| s.name.as_str()), Some("別"));
        assert_eq!(find(&sets, "作業用"), None);
    }

    /// A pane with an empty `locked` has no `locked` key at all in the TOML. This is so the file
    /// is not bloated by the large majority of panes that use no locks.
    #[test]
    fn locked_is_omitted_when_empty() {
        let (dir, repo) = temp_repo();
        repo.save(&sample()).expect("save should succeed");
        let text = fs::read_to_string(dir.path().join("tab_sets.toml")).unwrap();
        // There is no need to look at only the block of the second pane (empty `locked`) — the
        // first one has `locked = [0]`, so the word "locked" itself is known to appear.
        // Here we check that an explicit empty array `locked = []` does not appear.
        assert!(
            !text.contains("locked = []"),
            "an empty locked must not be written: {text}"
        );
        assert!(
            text.contains("locked"),
            "a non-empty locked is written: {text}"
        );
    }
}
