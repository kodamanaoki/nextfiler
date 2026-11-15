//! Persistence of file tags (#641 / #1317). Reads and writes `tags.toml` next to the exe.
//!
//! # Why a separate file from `config.toml`
//!
//! The settings are **written back as a whole** on exit (#1289 / #1290). The assignment table
//! grows in rows the more it is used, so if it lived in the same file, a save in which the
//! settings fell back to their defaults once would take the tags down with it as collateral.
//! Conversely, we want the settings to stay intact even if the tag side is corrupted. The files
//! are split to cut off that collateral damage.
//!
//! # Handling of a corrupted original
//!
//! The convention is aligned with
//! [`ConfigRepository`](super::config_repository::ConfigRepository) — an original that could
//! not be read is **copied** to `tags.toml.invalid` and kept, and when it could not be set
//! aside, later saves are stopped. If an empty tag set were written back and erased the only
//! remaining original, there would be no way to recover the tags the user attached by hand.
//!
//! # File format
//!
//! ```toml
//! version = 1
//! next_id = 3
//!
//! [[tags]]
//! id = "t1"
//! name = "In progress"
//! color = "red"
//!
//! [assignments]
//! "file:///C:/work/a.txt" = ["t1"]
//!
//! [[rules]]
//! tag = "t1"
//! condition = "*.bak size:>1MB"
//! under = "file:///C:/work"
//! enabled = true
//! ```
//!
//! `[[rules]]` holds the auto-assignment rules (#1455). `condition` is exactly the search token
//! notation; interpreting it is up to [`TagRule`](crate::application::tag_rule::TagRule).
//!
//! The keys of `assignments` are the strings of `VirtualPath::to_canonical_url()`. Raw paths
//! added by hand are also normalized and accepted by
//! [`TagManager::load_state`](crate::application::tag_manager::TagManager::load_state).

use crate::application::tag_manager::TagSnapshot;
use crate::application::tag_rule::TagRule;
use crate::domain::tag::{Tag, TagColor, TagId};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Schema version of `tags.toml`. The loading side only records it for future migrations; at
/// present the only value is 1.
const CURRENT_TAGS_VERSION: u32 = 1;

/// The reason a load failed. Returned so that the caller can decide whether the original should
/// be set aside.
///
/// **A missing file is not a failure** (the normal case on first launch), so it is never this
/// type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagLoadFailure {
    /// The file exists but could not be read (ACL, I/O error).
    Read,
    /// It could not be parsed as TOML.
    Parse,
}

/// Reads and writes `tags.toml`.
pub struct TagRepository {
    file_path: PathBuf,
    /// The unreadable original could not be set aside. While true, [`save`](Self::save) refuses
    /// to write.
    save_blocked: AtomicBool,
}

impl TagRepository {
    /// Creates a repository for the given save location.
    ///
    /// It takes a path rather than `&str` for the same reason as
    /// [`ConfigRepository`](super::config_repository::ConfigRepository) — so that a non-UTF-8
    /// path is not missed.
    pub fn new(file_path: impl AsRef<Path>) -> Self {
        Self {
            file_path: file_path.as_ref().to_path_buf(),
            save_blocked: AtomicBool::new(false),
        }
    }

    /// Loads the tags. Even on failure it does not block startup; it continues with an empty tag
    /// set (the failure is returned alongside).
    ///
    /// The **only** non-failure is a missing file. `Path::exists()` is not used for the check,
    /// for the same reason as #1290: a failure to get the metadata would collapse into "does not
    /// exist" and the file would be overwritten without being set aside. Only
    /// `ErrorKind::NotFound` is treated as missing.
    pub fn load(&self) -> (TagSnapshot, Option<TagLoadFailure>) {
        let content = match fs::read_to_string(&self.file_path) {
            Ok(content) => content,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return (TagSnapshot::default(), None);
            }
            Err(e) => {
                log::warn!("Failed to read tags file, starting with no tags: {e:?}");
                return (TagSnapshot::default(), Some(TagLoadFailure::Read));
            }
        };
        match toml::from_str::<TagFile>(&content) {
            Ok(file) => (file.into_snapshot(), None),
            Err(e) => {
                log::warn!("Failed to parse tags TOML, starting with no tags: {e:?}");
                (TagSnapshot::default(), Some(TagLoadFailure::Parse))
            }
        }
    }

    /// Writes the tags. Refuses while the unreadable original has not been set aside.
    ///
    /// # Replace atomically
    ///
    /// **Do not truncate the existing file and rewrite it in place.** This file is the only copy
    /// of the tag definitions and all assignments, and every attach or detach of a tag rewrites
    /// the whole file. If a write fails midway (disk exhaustion, process exit, power loss), what
    /// remains is an empty or half-written TOML — and the `.invalid` set-aside at startup can
    /// only save the already-broken content at that point.
    ///
    /// So we write to a temporary file in the same directory and replace the original **only
    /// after the write is complete and `sync_all` has finished**. That way, whenever a failure
    /// occurs, either the old version or the new one always remains. It goes in the same
    /// directory because on another volume the replacement would become a copy and atomicity
    /// would be lost.
    pub fn save(&self, snapshot: &TagSnapshot) -> Result<(), Box<dyn std::error::Error>> {
        if self.save_blocked.load(Ordering::Relaxed) {
            return Err(format!(
                "refusing to overwrite {} with an empty tag set: the unreadable original could not be preserved",
                self.file_path.display()
            )
            .into());
        }
        let content = toml::to_string(&TagFile::from_snapshot(snapshot))?;
        let dir = self.file_path.parent().unwrap_or_else(|| Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(content.as_bytes())?;
        // Push it all the way to disk before the replacement, to avoid the accident where only
        // the metadata is replaced first and the content trails behind.
        tmp.as_file().sync_all()?;
        // It replaces the destination even if it already exists (MOVEFILE_REPLACE_EXISTING on
        // Windows). On failure the temporary file comes back whole, so the original is untouched.
        tmp.persist(&self.file_path).map_err(|e| e.error)?;
        Ok(())
    }

    /// Sets the unreadable `tags.toml` aside as `tags.toml.invalid` and returns where it went.
    ///
    /// The argument is the failure returned by [`load`](Self::load); for `None` (read fine, or
    /// the file is missing) nothing is done. If the decision were left to the caller, even a
    /// healthy file might be copied at every startup.
    ///
    /// It is `copy` rather than `rename` so that the original stays in place even if setting it
    /// aside fails. When it could not be set aside, later [`save`](Self::save) calls are
    /// stopped — leaving the original in place does not help if the very next save overwrites
    /// it, and the "keep it" contract would not hold.
    pub fn preserve_if_unreadable(&self, failure: Option<TagLoadFailure>) -> Option<PathBuf> {
        failure?;
        let mut name = self.file_path.clone().into_os_string();
        name.push(".invalid");
        let backup = PathBuf::from(name);
        match fs::copy(&self.file_path, &backup) {
            Ok(_) => {
                log::warn!(
                    "Preserved unreadable tags file as {} before it gets overwritten",
                    backup.display()
                );
                Some(backup)
            }
            Err(e) => {
                self.save_blocked.store(true, Ordering::Relaxed);
                log::error!(
                    "Failed to preserve unreadable tags file to {}: {e:?}. Tag saving is disabled for this session to keep the original intact",
                    backup.display()
                );
                None
            }
        }
    }
}

// ─── File representation (serde) ─────────────────────────────────────────────

/// The whole of `tags.toml`. `#[serde(default)]` goes on the **container** (#1289).
/// At field level, a single missing item sends the whole file back to the defaults.
#[derive(Serialize, Deserialize, Debug, Default)]
#[serde(default)]
struct TagFile {
    version: u32,
    /// The number of the next ID to assign. Saved so that deleted numbers are not reused.
    next_id: u32,
    tags: Vec<TagEntry>,
    /// The item's canonical URL → IDs of the assigned tags.
    assignments: HashMap<String, Vec<String>>,
    /// Auto-assignment rules (#1455). Evaluated in definition order.
    rules: Vec<RuleEntry>,
}

#[derive(Serialize, Deserialize, Debug)]
struct TagEntry {
    id: String,
    name: String,
    /// The stored string of the color ([`TagColor::as_str`]).
    color: String,
}

/// One auto-assignment rule (#1455).
///
/// The condition is held in **exactly the search token notation** (`*.bak size:>1MB`). If the
/// interpreted structure were expanded and written out, this file format would change every
/// time `SearchQuery` gained one more condition — the token notation is guaranteed to round-trip
/// (`to_omnibar_text` / `parse_omnibar_text`), so a single string is enough. It is also the form
/// a person can read when opening `tags.toml`.
#[derive(Serialize, Deserialize, Debug, Default)]
#[serde(default)]
struct RuleEntry {
    /// The ID of the tag to hand out.
    tag: String,
    /// The token notation of the condition.
    condition: String,
    /// Restriction by location (canonical URL). If empty, the location does not narrow it.
    under: String,
    /// Whether it is enabled. **Unset (`None`) means enabled** — a hand-added rule that silently
    /// has no effect is more confusing.
    enabled: Option<bool>,
}

impl TagFile {
    fn from_snapshot(snapshot: &TagSnapshot) -> Self {
        Self {
            version: CURRENT_TAGS_VERSION,
            next_id: snapshot.next_id,
            tags: snapshot
                .tags
                .iter()
                .map(|t| TagEntry {
                    id: t.id.as_str().to_string(),
                    name: t.name.clone(),
                    color: t.color.as_str().to_string(),
                })
                .collect(),
            assignments: snapshot
                .assignments
                .iter()
                .map(|(key, ids)| {
                    (
                        key.clone(),
                        ids.iter().map(|i| i.as_str().to_string()).collect(),
                    )
                })
                .collect(),
            rules: snapshot
                .rules
                .iter()
                .map(|r| RuleEntry {
                    tag: r.tag.as_str().to_string(),
                    condition: r.condition_text(),
                    under: r.under.clone().unwrap_or_default(),
                    enabled: Some(r.enabled),
                })
                .collect(),
        }
    }

    fn into_snapshot(self) -> TagSnapshot {
        TagSnapshot {
            tags: self
                .tags
                .into_iter()
                .map(|e| Tag {
                    id: TagId::new(e.id),
                    name: e.name,
                    // Even with an unreadable color, the tag itself is not discarded. If it were,
                    // that tag's assignments would be swept away with it as "IDs not in the
                    // definitions" in `load_state` — losing assignments over a one-character
                    // misspelling of a color is not worth it.
                    color: TagColor::parse(&e.color).unwrap_or_else(|| {
                        log::warn!("Unknown tag color {:?}, falling back to gray", e.color);
                        TagColor::Gray
                    }),
                    // Temporary tags are not written to `tags.toml` (`TagManager::snapshot`
                    // excludes them), so everything loaded here is an ordinary tag.
                    temporary: false,
                })
                .collect(),
            assignments: self
                .assignments
                .into_iter()
                .map(|(key, ids)| (key, ids.into_iter().map(TagId::new).collect()))
                .collect(),
            next_id: self.next_id,
            rules: self
                .rules
                .into_iter()
                // A rule that points at no tag can hand out nothing, so it is discarded. This
                // keeps a row where `tag` was forgotten in a hand edit from lingering with only
                // a condition.
                .filter(|r| !r.tag.trim().is_empty())
                .map(|r| {
                    TagRule::new(
                        TagId::new(r.tag),
                        &r.condition,
                        &r.under,
                        r.enabled.unwrap_or(true),
                    )
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::tag_manager::TagManager;

    fn temp_repo() -> (tempfile::TempDir, TagRepository) {
        let dir = tempfile::tempdir().expect("a temporary directory should be creatable");
        let repo = TagRepository::new(dir.path().join("tags.toml"));
        (dir, repo)
    }

    fn sample() -> TagSnapshot {
        let mgr = TagManager::new();
        let red = mgr.create("作業中", TagColor::Red).id;
        let blue = mgr.create("あとで読む", TagColor::Blue).id;
        // Deliberately mix in keys containing whitespace, non-ASCII and `.` (forms that need
        // TOML key quoting).
        crate::domain::tag::TagStore::assign(&mgr, "file:///C:/work/報告%20書.txt", &red);
        crate::domain::tag::TagStore::assign(&mgr, "file:///C:/work/報告%20書.txt", &blue);
        crate::domain::tag::TagStore::assign(&mgr, "gdrive://abc123", &blue);
        mgr.snapshot()
    }

    #[test]
    fn saved_tags_round_trip() {
        let (_dir, repo) = temp_repo();
        let original = sample();
        repo.save(&original).expect("save should succeed");

        let (loaded, failure) = repo.load();
        assert_eq!(failure, None);
        // It matches in a raw read that does not go through `TagManager` (normalization is not
        // helping).
        assert_eq!(loaded, original);
    }

    /// Temporary tags (#1769) should already be dropped at `TagManager::snapshot`, but this pins
    /// that they do not come back even through an actual save → load round trip.
    #[test]
    fn temporary_tag_is_absent_after_save_and_load() {
        let (_dir, repo) = temp_repo();
        let mgr = TagManager::new();
        let temp = mgr
            .create_temporary(&["file:///C:/work/a.txt".to_string()])
            .unwrap();
        repo.save(&mgr.snapshot()).expect("save should succeed");

        let (loaded, failure) = repo.load();
        assert_eq!(failure, None);
        assert!(loaded.tags.iter().all(|t| t.id != temp.id));
        assert!(
            loaded
                .assignments
                .values()
                .all(|ids| !ids.contains(&temp.id))
        );
    }

    /// A missing file is the normal case on first launch. If it were treated as a failure, an
    /// empty `tags.toml.invalid` would be created at every startup.
    #[test]
    fn a_missing_file_is_not_a_failure() {
        let (_dir, repo) = temp_repo();
        let (loaded, failure) = repo.load();
        assert_eq!(loaded, TagSnapshot::default());
        assert_eq!(failure, None);
        assert_eq!(repo.preserve_if_unreadable(failure), None);
    }

    /// A broken file is set aside and then startup continues empty. Without the set-aside, the
    /// next save would erase the original.
    #[test]
    fn a_broken_file_is_preserved_before_it_is_overwritten() {
        let (dir, repo) = temp_repo();
        let path = dir.path().join("tags.toml");
        fs::write(&path, "this is not toml [[[").expect("should be writable");

        let (loaded, failure) = repo.load();
        assert_eq!(loaded, TagSnapshot::default());
        assert_eq!(failure, Some(TagLoadFailure::Parse));

        let backup = repo
            .preserve_if_unreadable(failure)
            .expect("it should be set aside");
        assert_eq!(backup, dir.path().join("tags.toml.invalid"));
        assert_eq!(
            fs::read_to_string(&backup).unwrap(),
            "this is not toml [[[",
            "the set-aside is a copy, so the content is kept as is"
        );
        // The original also stays in place (copy, not rename).
        assert!(path.exists());
        // It was set aside, so saving is not stopped.
        assert!(repo.save(&TagSnapshot::default()).is_ok());
    }

    /// If it could not be set aside, saving is stopped. Otherwise an empty tag set would erase
    /// the only remaining original.
    #[test]
    fn saving_is_blocked_when_the_broken_original_cannot_be_preserved() {
        let (dir, repo) = temp_repo();
        fs::write(dir.path().join("tags.toml"), "not toml [[[").expect("should be writable");
        // Making the set-aside destination a directory makes `fs::copy` fail.
        fs::create_dir(dir.path().join("tags.toml.invalid")).expect("should be creatable");

        let (_, failure) = repo.load();
        assert_eq!(repo.preserve_if_unreadable(failure), None);

        let err = repo
            .save(&TagSnapshot::default())
            .expect_err("it was not set aside, so the save is refused");
        assert!(err.to_string().contains("refusing to overwrite"));
        // The original is intact.
        assert_eq!(
            fs::read_to_string(dir.path().join("tags.toml")).unwrap(),
            "not toml [[["
        );
    }

    /// An unknown color falls to gray without discarding the tag. If the tag were discarded, a
    /// one-character misspelling of the color name would sweep away that tag's assignments as
    /// "IDs not in the definitions" in `load_state`.
    #[test]
    fn an_unknown_color_keeps_the_tag_and_its_assignments() {
        let (dir, repo) = temp_repo();
        fs::write(
            dir.path().join("tags.toml"),
            r#"
version = 1
next_id = 2

[[tags]]
id = "t1"
name = "作業中"
color = "chartreuse"

[assignments]
"file:///C:/a.txt" = ["t1"]
"#,
        )
        .expect("should be writable");

        let (loaded, failure) = repo.load();
        assert_eq!(failure, None);
        assert_eq!(loaded.tags.len(), 1);
        assert_eq!(loaded.tags[0].color, TagColor::Gray);

        let mgr = TagManager::new();
        mgr.load_state(loaded);
        assert_eq!(
            crate::domain::tag::TagStore::tags_for(&mgr, "file:///C:/a.txt").len(),
            1
        );
    }

    /// Sections and keys that are not written are filled with defaults (`#[serde(default)]` is on
    /// the container, #1289). If it were put at field level, an old file that does not write
    /// `next_id` would send the whole file back to the defaults and **the tags would vanish
    /// entirely**.
    #[test]
    fn a_partial_file_keeps_what_it_does_have() {
        let (dir, repo) = temp_repo();
        fs::write(
            dir.path().join("tags.toml"),
            r#"
[[tags]]
id = "t1"
name = "作業中"
color = "red"
"#,
        )
        .expect("should be writable");

        let (loaded, failure) = repo.load();
        assert_eq!(failure, None);
        assert_eq!(loaded.tags.len(), 1, "the tag that is written is kept");
        assert_eq!(loaded.next_id, 0, "unset is 0, and load_state bumps it up");
        assert!(loaded.assignments.is_empty());
    }

    /// Saving **repeatedly** over an existing file works.
    ///
    /// The replacement goes through a temporary file and a rename. Windows `rename` fails when
    /// the destination exists, so if an API that allows replacement is not used, **only the
    /// second save fails** (a test that runs only the first save slips through). This is the
    /// path that saves on every attach or detach, so the second save is the norm in production.
    #[test]
    fn saving_over_an_existing_file_replaces_it() {
        let (dir, repo) = temp_repo();
        let path = dir.path().join("tags.toml");

        repo.save(&TagSnapshot::default()).expect("first save");
        let first = fs::read_to_string(&path).unwrap();

        let second_snapshot = sample();
        repo.save(&second_snapshot)
            .expect("the second save can also replace it");
        let second = fs::read_to_string(&path).unwrap();

        assert_ne!(first, second);
        assert_eq!(repo.load().0, second_snapshot);
    }

    /// No temporary file is left in the directory after saving (garbage does not accumulate at
    /// every attach or detach).
    #[test]
    fn saving_leaves_no_temporary_files_behind() {
        let (dir, repo) = temp_repo();
        for _ in 0..3 {
            repo.save(&sample()).expect("save should succeed");
        }
        let names: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["tags.toml".to_string()], "{names:?}");
    }

    /// The saved file records the schema version (a clue for future migrations).
    #[test]
    fn the_saved_file_records_the_schema_version() {
        let (dir, repo) = temp_repo();
        repo.save(&sample()).expect("save should succeed");
        let text = fs::read_to_string(dir.path().join("tags.toml")).unwrap();
        assert!(
            text.contains(&format!("version = {CURRENT_TAGS_VERSION}")),
            "{text}"
        );
    }

    // ---- Auto-assignment rules (#1455) ----

    /// A rule round-trips all three of condition, location and enabled. If any one is lost, just
    /// opening and saving changes the meaning of the rule.
    #[test]
    fn rules_round_trip() {
        let (_dir, repo) = temp_repo();
        let mut snapshot = sample();
        let red = snapshot.tags[0].id.clone();
        let blue = snapshot.tags[1].id.clone();
        snapshot.rules = vec![
            TagRule::new(red.clone(), "*.bak type:txt", r"C:\work", true),
            TagRule::new(blue.clone(), "after:2026-01-01", "", false),
        ];
        repo.save(&snapshot).expect("save should succeed");

        let (loaded, failure) = repo.load();
        assert_eq!(failure, None);
        assert_eq!(loaded.rules, snapshot.rules);
    }

    /// A hand-added rule without `enabled` is read as **enabled**. If it fell to the disabled
    /// side, a rule that was written but does nothing would silently remain.
    #[test]
    fn a_hand_written_rule_without_enabled_is_active() {
        let (dir, repo) = temp_repo();
        fs::write(
            dir.path().join("tags.toml"),
            concat!(
                "version = 1
next_id = 2

",
                "[[tags]]
id = \"t1\"
name = \"作業中\"
color = \"red\"

",
                "[[rules]]
tag = \"t1\"
condition = \"*.bak\"
",
            ),
        )
        .expect("should be writable");

        let (loaded, failure) = repo.load();
        assert_eq!(failure, None);
        assert_eq!(loaded.rules.len(), 1);
        assert!(loaded.rules[0].enabled);
        assert_eq!(loaded.rules[0].under, None);
    }

    /// A row that points at no tag is discarded. If kept, a rule with nothing to hand out would
    /// be listed.
    #[test]
    fn a_rule_without_a_tag_is_discarded() {
        let (dir, repo) = temp_repo();
        fs::write(
            dir.path().join("tags.toml"),
            concat!(
                "version = 1
next_id = 2

",
                "[[tags]]
id = \"t1\"
name = \"作業中\"
color = \"red\"

",
                "[[rules]]
condition = \"*.bak\"
",
            ),
        )
        .expect("should be writable");

        assert!(repo.load().0.rules.is_empty());
    }

    /// An existing `tags.toml` without rules (written before #1455) still loads as is.
    #[test]
    fn a_file_without_a_rules_table_still_loads() {
        let (_dir, repo) = temp_repo();
        let snapshot = sample();
        repo.save(&snapshot).expect("save should succeed");

        let (loaded, failure) = repo.load();
        assert_eq!(failure, None);
        assert!(loaded.rules.is_empty());
        assert_eq!(loaded.tags, snapshot.tags);
    }
}
