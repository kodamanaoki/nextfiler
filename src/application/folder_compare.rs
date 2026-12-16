//! Folder comparison between the 2 panes (#861).
//!
//! Judges each item of the own pane by "whether the opposite pane has a counterpart of the same
//! name, and if so whether it is newer / whether the size differs". The judgment itself is closed
//! in here and depends neither on Win32 nor on the view. So that the execution of folder sync (#940
//! mirror / update) can be built by just applying the same judgment **twice, in both directions**,
//! the list of one side is folded into a [`FolderIndex`] and then matched one item at a time (A->B
//! gives the "items to copy", and the [`ItemDiff::missing`] of B->A gives the "items to delete").
//!
//! Rejecting items outside the judgment (`..`) is the caller's responsibility. [`FolderIndex`] does
//! not put `..` in the index, so passing `..` as it is to [`FolderIndex::diff_of`] gives `missing`.
//!
//! Whether a modification time is newer or older is decided only by a difference beyond
//! [`TimestampTolerance`] (#1485). This module used to hardcode 2 seconds, but **the granularity of
//! FAT / cloud round trips differs by environment**, so the index now holds a value that comes from
//! the settings. The default is the same 2 seconds, so the judgment does not change unless the
//! settings are touched.
//!
//! #1349 added 3 conditions (`exists` / `same_name_size` / `content_equal`). The first two can be
//! decided from the materials of the existing index alone, but `content_equal` (content match)
//! involves reading, so a background job (`ContentCompareJob`) decides it. This module has only the
//! container that "carries the recorded result" ([`FolderIndex::record_content_equal`]), and keeps
//! the branching of the judgment in one place, [`FolderIndex::diff_of`].
//!
//! The result of a content match is recorded **by the own pane's real path (the row), not by
//! name**. For the other conditions, even if the counterpart is looked up by name, the judgment is
//! made by the row's own size and time, but for a content match the judgment itself is a record, so
//! if held by name, another row's judgment rides over to a different row with the same name
//! (`x\readme.txt` and `y\readme.txt` of search results) — a file with different content would be
//! marked as "match", and if used for deleting duplicates, things that are not duplicates would be
//! deleted too.

use crate::domain::file_system::{FileItem, FileType, NameEquivalence};
use crate::domain::timestamp_tolerance::TimestampTolerance;
use crate::infrastructure::path_identity;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// One pair handed to [`ContentCompareJob`](crate::application::job_manager::ContentCompareJob)
/// (#1349).
///
/// `own_path` / `other_path` can be on different source FSs (local x cloud and so on), so the job
/// side opens each with `own_fs` / `other_fs`.
#[derive(Clone, Debug)]
pub struct ContentComparePair {
    /// Name on the own pane's side (for progress display and logs).
    pub name: String,
    /// Real path on the own pane's side. The result ([`ContentCompareResult::equal`]) is returned
    /// by this path.
    pub own_path: PathBuf,
    pub other_path: PathBuf,
    /// The size that matches on both sides (the caller has already checked it with
    /// `same_name_size`).
    pub size: u64,
}

/// The result of [`ContentCompareJob`](crate::application::job_manager::ContentCompareJob) (#1349).
///
/// The UI thread reads it at the completion notification (`op_type = COMPARE_CONTENT`), pours it
/// into [`FolderIndex::record_content_equal`], and then passes it through the marking route.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContentCompareResult {
    /// Real paths, on the own pane's side, of the pairs whose content matched (in input order). The
    /// reason for not returning them by name is in the module doc.
    pub equal: Vec<PathBuf>,
    /// Real paths, on the own pane's side, of the pairs that could not be compared because they
    /// could not be read (in input order. A pair whose opposite side could not be read is also
    /// returned by the own pane's path).
    ///
    /// A count alone cannot distinguish "a pair that could not be read" from "a pair whose content
    /// differs". Folder sync (#1383) reads a pair that is not in the result as "different", so the
    /// pairs are identified so as not to go and overwrite an unreadable destination.
    pub unreadable: Vec<PathBuf>,
}

/// The kinds of difference to mark (several can be chosen, and an item is marked if it falls under
/// any).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CompareCriteria {
    /// An item that has no counterpart of the same name in the opposite pane.
    pub missing: bool,
    /// A file for which the own pane's side is newer than the counterpart of the same name.
    pub newer: bool,
    /// A file whose size differs from the counterpart of the same name.
    pub size_differs: bool,
    /// An item for which the opposite pane also has a counterpart of the same name (and the kind
    /// matches too).
    pub exists: bool,
    /// A file with the same name and also the same size.
    pub same_name_size: bool,
    /// A file with the same name and size and also matching content.
    pub content_equal: bool,
}

impl Default for CompareCriteria {
    /// The default is "what should be copied to the opposite pane" = missing + newer. Backup
    /// checking and differential copy are the main uses, so these 2 are included from the start.
    /// The size difference and the 3 conditions added in #1349 are included only when chosen
    /// explicitly.
    fn default() -> Self {
        Self {
            missing: true,
            newer: true,
            size_differs: false,
            exists: false,
            same_name_size: false,
            content_equal: false,
        }
    }
}

/// The result of matching one item of the own pane against the opposite pane. Each flag is
/// independent, and for an item that is "newer and also differs in size" both are set.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ItemDiff {
    /// The opposite pane has no counterpart of the same name (including a different kind. See
    /// [`FolderIndex::diff_of`]).
    pub missing: bool,
    /// Newer than the counterpart (beyond [`TimestampTolerance`]).
    pub newer: bool,
    /// Older than the counterpart (beyond [`TimestampTolerance`]).
    ///
    /// Used by mirror sync (#940) to "treat the left as the master and replicate it completely to
    /// the right". A file of the same size where only the right is newer sets neither `newer` nor
    /// `size_differs`, and without this it would look like no difference. The marking (#861) side's
    /// [`CompareCriteria`] has no corresponding condition, so [`matches`](Self::matches) does not
    /// look at this flag.
    pub older: bool,
    /// The size differs from the counterpart.
    pub size_differs: bool,
    /// The opposite pane also has a counterpart of the same name (and the kind matches too).
    pub exists: bool,
    /// A file with the same name and also the same size.
    pub same_name_size: bool,
    /// It is recorded that the name and size are the same and the content also matches
    /// ([`FolderIndex::record_content_equal`]).
    pub content_equal: bool,
}

impl ItemDiff {
    /// Whether it is identical to the counterpart (none of the differences of missing, newer/older,
    /// or size). Folder sync (#940) uses it for the judgment of "there is no reason to transfer".
    ///
    /// **Do not substitute `== ItemDiff::default()`.** The `exists` / `same_name_size` /
    /// `content_equal` added in #1349 are flags that mean "they match", and the more identical an
    /// item is, the more they are set. A comparison with the default would turn an identical file
    /// into one with a difference and put it in the sync preview.
    pub fn is_identical(self) -> bool {
        !(self.missing || self.newer || self.older || self.size_differs)
    }

    /// Whether it falls under any of the differences selected by `criteria`.
    pub fn matches(self, criteria: CompareCriteria) -> bool {
        (self.missing && criteria.missing)
            || (self.newer && criteria.newer)
            || (self.size_differs && criteria.size_differs)
            || (self.exists && criteria.exists)
            || (self.same_name_size && criteria.same_name_size)
            || (self.content_equal && criteria.content_equal)
    }
}

/// Attributes of one item used for comparison. Only these are kept in the index, without holding
/// the whole `FileItem`.
#[derive(Clone, Debug)]
struct Facts {
    is_dir: bool,
    size: u64,
    modified: Option<SystemTime>,
    /// The actual name and actual path at the time it was put in the index.
    ///
    /// They are not needed for the judgment alone, but folder sync (#940) treats the counterpart
    /// that was matched as the transfer destination and deletion target, so the real thing is
    /// needed. The collation key may have flattened case and diacritics (`NameEquivalence`), and
    /// rebuilding the counterpart's path from the own pane's name could give a path that does not
    /// exist.
    name: String,
    path: PathBuf,
}

/// The counterpart itself that was matched with `item` in the index (#940).
#[derive(Copy, Clone, Debug)]
pub struct Counterpart<'a> {
    /// Actual name on the counterpart's side (the case can differ from the own pane's side).
    pub name: &'a str,
    /// Actual path on the counterpart's side.
    pub path: &'a Path,
    /// Whether the counterpart is a directory.
    pub is_dir: bool,
}

/// An index that folds the opposite pane's list into "name -> attributes".
///
/// Normalizing names is entrusted to [`NameEquivalence::key`] (#970). If the judging side
/// lowercased by itself it would drift from the reality of the FS, so the project's convention is
/// to centralize the handling of identity in this type. Because the side that builds the index and
/// the side that looks up pass through the same `case`, the keys do not disagree.
pub struct FolderIndex {
    case: NameEquivalence,
    /// Tolerance within which modification times are regarded as "the same time" (#1485).
    ///
    /// The index holds it to guarantee by type that **the same value** applies to the 2 lists being
    /// matched. If it were passed from the caller at every judgment, a state could be made in which
    /// `newer` and `older` are decided with different tolerances (= neither is set / both are set).
    tolerance: TimestampTolerance,
    /// The items by collation key. More than one only when the key folds names that really coexist
    /// in the folder (#3386, see [`find`](Self::find)).
    by_name: HashMap<String, Vec<Facts>>,
    /// **The own pane's real paths** that the content comparison job (#1349) judged as "content
    /// match" (the reason for not holding them by name is in the module doc).
    ///
    /// To keep the branching of the judgment in one place, [`diff_of`](Self::diff_of), the job's
    /// result is put in here and then passed through the normal marking route (`matches`).
    content_equal: HashSet<PathBuf>,
}

impl FolderIndex {
    /// Decides the identity rule for name collation and the tolerance for modification times, and
    /// builds an empty index. `case` is obtained with [`NameEquivalence::stricter`] from the FS
    /// capabilities of both panes, and `tolerance` comes from
    /// [`AppConfig::timestamp_tolerance`](crate::domain::config::AppConfig::timestamp_tolerance)
    /// (#1485).
    pub fn new(case: NameEquivalence, tolerance: TimestampTolerance) -> Self {
        Self {
            case,
            tolerance,
            by_name: HashMap::new(),
            content_equal: HashSet::new(),
        }
    }

    /// Normalizes a display name into a collation key. The side that builds the index and the side
    /// that looks up always pass through the same conversion.
    fn key_of(&self, name: &str) -> String {
        self.case.key(Path::new(name))
    }

    /// Adds one item of the opposite pane to the index. `..` is not a comparison target, so it is
    /// not taken in.
    ///
    /// The view-side scan (`for_each_item`) pushes items in, so it receives them one at a time
    /// rather than as an iterator.
    pub fn add(&mut self, item: &FileItem) {
        if item.file_type == FileType::ParentDir {
            return;
        }
        let key = self.key_of(&item.name);
        self.by_name.entry(key).or_default().push(Facts {
            is_dir: item.file_type.is_dir(),
            size: item.size,
            modified: item.last_modified,
            name: item.name.clone(),
            path: item.path.clone(),
        });
    }

    /// The item matched with `name`: **the one spelled the same**, otherwise the last one added
    /// that is the same name by the rule ([`path_identity::same_name`]).
    ///
    /// The key alone does not decide. Lowercasing folds some names that an ordinary Windows folder
    /// keeps apart (`\u{130}.txt` and `i\u{307}.txt`). Matched with each other, two such folders would
    /// be synchronized into one: the right contents overwritten or deleted. Two such files would
    /// not overwrite each other, since a copy keeps the left name, but the left one could be taken
    /// for identical and silently not copied (#3386 / #3391).
    ///
    /// Google Drive allows several items of the very same name in one folder. The last one is taken
    /// then too, because `classify_level` reads the size and the link state of the last one.
    fn find(&self, name: &str) -> Option<&Facts> {
        let same_key = self.by_name.get(&self.key_of(name))?;
        same_key.iter().rev().find(|f| f.name == name).or_else(|| {
            let mut last_first = same_key.iter().rev();
            last_first.find(|f| path_identity::same_name(self.case, &f.name, name))
        })
    }

    /// Records the result of the content comparison job (#1349) by the own pane's real path
    /// (`FileItem::path`). To keep the branching of the judgment in one place,
    /// [`diff_of`](Self::diff_of), the result is put into the index and then passed through the
    /// normal marking route.
    ///
    /// The path of the list's `FileItem::path` is matched as it is (not normalized). What is
    /// recorded is the very value at the time the pair was made from that list, so the same row
    /// matches and another row does not match even with the same name.
    pub fn record_content_equal(&mut self, own_path: &Path) {
        self.content_equal.insert(own_path.to_path_buf());
    }

    /// When `item` can be a target of the content comparison job (#1349), returns the counterpart
    /// it is matched with.
    ///
    /// `Some` only for files of the same size. A directory, `..`, a different size, a different
    /// kind, or no counterpart gives `None` (there is no point in comparing content).
    pub fn content_counterpart(&self, item: &FileItem) -> Option<Counterpart<'_>> {
        if item.file_type.is_dir() || item.file_type == FileType::ParentDir {
            return None;
        }
        let facts = self.find(&item.name)?;
        if facts.is_dir || facts.size != item.size {
            return None;
        }
        Some(Counterpart {
            name: &facts.name,
            path: &facts.path,
            is_dir: facts.is_dir,
        })
    }

    /// Returns the counterpart matched with `name` (#940). `None` if there is none of the same
    /// name.
    ///
    /// While [`diff_of`](Self::diff_of) returns "how it differs", this returns "whom it was
    /// compared with". It also returns `Some` for a different kind (it is treated as `missing` in
    /// [`diff_of`], but the sync side needs to know the counterpart's real thing in order to delete
    /// the right directory before placing the left file).
    ///
    /// [`diff_of`]: Self::diff_of
    pub fn counterpart_of(&self, name: &str) -> Option<Counterpart<'_>> {
        let facts = self.find(name)?;
        Some(Counterpart {
            name: &facts.name,
            path: &facts.path,
            is_dir: facts.is_dir,
        })
    }

    /// Matches the own pane's `item` against the index.
    ///
    /// A different kind (one is a file and the other a directory) is `missing`. Even if the names
    /// match, it is the same as missing in that there is no counterpart whose content can be
    /// compared, and it is natural to include it in the target of differential copy. Directories
    /// are matched only by existence (the size is always 0, and the modification time moves only
    /// with an increase or decrease of the entries directly under, and does not mean the content is
    /// newer).
    pub fn diff_of(&self, item: &FileItem) -> ItemDiff {
        let Some(other) = self.find(&item.name) else {
            return ItemDiff {
                missing: true,
                ..ItemDiff::default()
            };
        };
        let is_dir = item.file_type.is_dir();
        if other.is_dir != is_dir {
            return ItemDiff {
                missing: true,
                ..ItemDiff::default()
            };
        }
        if is_dir {
            return ItemDiff {
                exists: true,
                ..ItemDiff::default()
            };
        }
        let same_name_size = item.size == other.size;
        let content_equal = same_name_size && self.content_equal.contains(&item.path);
        ItemDiff {
            missing: false,
            newer: self.tolerance.is_newer(item.last_modified, other.modified),
            older: self.tolerance.is_newer(other.modified, item.last_modified),
            size_differs: !same_name_size,
            exists: true,
            same_name_size,
            content_equal,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{Duration, UNIX_EPOCH};

    /// A file whose modification time is given in seconds since the UNIX epoch.
    fn file(name: &str, size: u64, mtime_secs: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(name),
            FileType::File,
            size,
            Some(UNIX_EPOCH + Duration::from_secs(mtime_secs)),
            0,
        )
    }

    fn dir(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(name),
            FileType::Directory,
            0,
            Some(UNIX_EPOCH + Duration::from_secs(100)),
            0,
        )
    }

    /// The default is case-insensitive (equivalent to Windows local), tolerance is the default 2
    /// seconds.
    fn index(items: &[FileItem]) -> FolderIndex {
        index_with(NameEquivalence::IgnoreCase, items)
    }

    fn index_with(case: NameEquivalence, items: &[FileItem]) -> FolderIndex {
        index_full(case, TimestampTolerance::default(), items)
    }

    /// An index that also specifies the tolerance (#1485).
    fn index_tolerating(secs: u32, items: &[FileItem]) -> FolderIndex {
        index_full(
            NameEquivalence::IgnoreCase,
            TimestampTolerance::from_secs(secs),
            items,
        )
    }

    fn index_full(
        case: NameEquivalence,
        tolerance: TimestampTolerance,
        items: &[FileItem],
    ) -> FolderIndex {
        let mut index = FolderIndex::new(case, tolerance);
        for item in items {
            index.add(item);
        }
        index
    }

    #[test]
    fn item_without_counterpart_is_missing() {
        let other = index(&[file("a.txt", 10, 100)]);
        let diff = other.diff_of(&file("b.txt", 10, 100));
        assert_eq!(
            diff,
            ItemDiff {
                missing: true,
                ..ItemDiff::default()
            }
        );
    }

    #[test]
    fn identical_item_has_no_diff() {
        let other = index(&[file("a.txt", 10, 100)]);
        // Files with the same name and size set `exists` and `same_name_size` (#1349).
        assert_eq!(
            other.diff_of(&file("a.txt", 10, 100)),
            ItemDiff {
                exists: true,
                same_name_size: true,
                ..ItemDiff::default()
            }
        );
    }

    /// An identical judgment is not affected by the flags that mean "match" (#1349).
    ///
    /// Sync (#940) decides "there is no reason to transfer" with this. If it is returned to `==
    /// ItemDiff::default()`, the `exists` / `same_name_size` that are set more for identical files
    /// turn it into one with a difference, and this fails.
    #[test]
    fn identical_ignores_the_agreement_flags() {
        let other = index(&[file("a.txt", 10, 100), dir("sub")]);
        assert!(other.diff_of(&file("a.txt", 10, 100)).is_identical());
        assert!(other.diff_of(&dir("sub")).is_identical());
        assert!(!other.diff_of(&file("a.txt", 20, 100)).is_identical());
        assert!(!other.diff_of(&file("a.txt", 10, 200)).is_identical());
        assert!(!other.diff_of(&file("a.txt", 10, 50)).is_identical());
        assert!(!other.diff_of(&file("b.txt", 10, 100)).is_identical());
    }

    #[test]
    fn name_matching_ignores_case_on_insensitive_filesystems() {
        // If a difference in case were treated as different, the same file would look "missing".
        let other = index(&[file("ReadMe.TXT", 10, 100)]);
        assert_eq!(
            other.diff_of(&file("readme.txt", 10, 100)),
            ItemDiff {
                exists: true,
                same_name_size: true,
                ..ItemDiff::default()
            }
        );
    }

    /// Fails when: of two names that share a key, only one stays in the index, so the other is
    /// matched with an unrelated file although its own spelling exists (#3386).
    #[test]
    fn names_sharing_a_key_are_matched_by_their_own_spelling() {
        let names = ["\u{130}.txt", "i\u{307}.txt"];
        for order in [[0, 1], [1, 0]] {
            let other = index(&order.map(|i| file(names[i], 10 + i as u64, 100)));
            for (i, name) in names.iter().enumerate() {
                let item = file(name, 10 + i as u64, 100);
                assert_eq!(other.counterpart_of(name).unwrap().name, *name);
                assert!(other.diff_of(&item).is_identical(), "{name:?}");
                assert_eq!(other.content_counterpart(&item).unwrap().name, *name);
            }
        }
    }

    /// The other side holds only the other spelling of the pair (#3391).
    ///
    /// Fails when: an ordinary Windows folder pairs names that only share a lowercase form or stops
    /// pairing `ReadMe.txt` with `readme.TXT`, or the rule of a cloud file system changes.
    #[test]
    fn names_sharing_only_a_key_are_not_matched_in_a_windows_folder() {
        for (rule, paired) in [
            (NameEquivalence::IgnoreCaseAsWindows, false),
            (NameEquivalence::IgnoreCase, true),
        ] {
            let other = index_with(rule, &[file("\u{E5}", 10, 100), file("ReadMe.txt", 1, 100)]);
            let item = file("\u{212B}", 10, 100);
            assert_eq!(other.diff_of(&item).missing, !paired, "{rule:?}");
            assert_eq!(other.counterpart_of("\u{212B}").is_some(), paired);
            assert_eq!(other.content_counterpart(&item).is_some(), paired);
            let found = other.counterpart_of("readme.TXT").expect("same name");
            assert_eq!(found.name, "ReadMe.txt");
        }
    }

    /// Fails when: of several items of the very same name (Google Drive), another one than the last
    /// is matched.
    #[test]
    fn the_last_of_several_items_of_one_name_is_matched() {
        for case in [NameEquivalence::Exact, NameEquivalence::IgnoreCase] {
            let mut first = file("a.txt", 10, 100);
            first.path = PathBuf::from("id-1");
            let mut last = file("a.txt", 20, 200);
            last.path = PathBuf::from("id-2");
            let other = index_with(case, &[first, last]);
            assert_eq!(
                other.counterpart_of("a.txt").unwrap().path,
                Path::new("id-2")
            );
            assert!(other.diff_of(&file("a.txt", 20, 200)).is_identical());
        }
    }

    #[test]
    fn name_matching_respects_case_on_sensitive_filesystems() {
        // On sftp:// and the like, README and readme coexist as separate files. If lowercased, one
        // of them is overwritten in the index, and the remaining one is also matched with a wrong
        // counterpart.
        let other = index_with(
            NameEquivalence::Exact,
            &[file("README", 10, 100), file("readme", 999, 100)],
        );
        assert_eq!(
            other.diff_of(&file("README", 10, 100)),
            ItemDiff {
                exists: true,
                same_name_size: true,
                ..ItemDiff::default()
            }
        );
        assert!(other.diff_of(&file("readme", 10, 100)).size_differs);
        // A case difference that is not on the opposite side is seen as missing.
        assert!(other.diff_of(&file("ReadMe", 10, 100)).missing);
    }

    #[test]
    fn stricter_prefers_the_finer_grained_rule() {
        use NameEquivalence::{Exact, IgnoreCase, IgnoreCaseAndAccents, IgnoreCaseAsWindows};
        // #970: if either one distinguishes, go to the side that distinguishes.
        assert_eq!(IgnoreCase.stricter(IgnoreCase), IgnoreCase);
        assert_eq!(Exact.stricter(IgnoreCase), Exact);
        assert_eq!(IgnoreCase.stricter(Exact), Exact);
        assert_eq!(Exact.stricter(Exact), Exact);
        // #3391: an ordinary Windows folder folds less than a cloud that ignores case.
        assert_eq!(IgnoreCaseAsWindows.stricter(Exact), Exact);
        for coarser in [IgnoreCase, IgnoreCaseAndAccents] {
            assert_eq!(IgnoreCaseAsWindows.stricter(coarser), IgnoreCaseAsWindows);
            assert_eq!(coarser.stricter(IgnoreCaseAsWindows), IgnoreCaseAsWindows);
        }
        // #1162: Box, which folds even diacritics, is the coarsest. Whoever the counterpart is, the
        // counterpart's side wins.
        assert_eq!(IgnoreCaseAndAccents.stricter(IgnoreCase), IgnoreCase);
        assert_eq!(IgnoreCase.stricter(IgnoreCaseAndAccents), IgnoreCase);
        assert_eq!(IgnoreCaseAndAccents.stricter(Exact), Exact);
        assert_eq!(
            IgnoreCaseAndAccents.stricter(IgnoreCaseAndAccents),
            IgnoreCaseAndAccents
        );
    }

    #[test]
    fn newer_and_older_are_distinguished() {
        let other = index(&[file("a.txt", 10, 100)]);
        let newer = other.diff_of(&file("a.txt", 10, 200));
        assert!(newer.newer);
        assert!(!newer.older);
        // When the opposite pane is newer, `older` is set rather than `newer` (used by the #940
        // mirror).
        let older = other.diff_of(&file("a.txt", 10, 50));
        assert!(!older.newer);
        assert!(older.older);
    }

    #[test]
    fn older_ignores_tolerance_and_unknown_time_like_newer() {
        let other = index(&[file("a.txt", 10, 100)]);
        // Within the tolerance is "the same time".
        assert!(!other.diff_of(&file("a.txt", 10, 98)).older);
        assert!(other.diff_of(&file("a.txt", 10, 97)).older);
        // If one side's time is unknown, it is not judged as older either.
        let mut unknown = file("a.txt", 10, 0);
        unknown.last_modified = None;
        assert!(!other.diff_of(&unknown).older);
    }

    #[test]
    fn older_is_not_a_mark_criterion() {
        // The marking of #861 does not have "older than the counterpart" as a condition. Even if
        // all conditions are chosen, it does not apply.
        let other = index(&[file("a.txt", 10, 100)]);
        let diff = other.diff_of(&file("a.txt", 10, 50));
        assert!(diff.older);
        assert!(!diff.matches(CompareCriteria {
            missing: true,
            newer: true,
            size_differs: true,
            exists: false,
            same_name_size: false,
            content_equal: false
        }));
    }

    #[test]
    fn counterpart_returns_the_actual_matched_item() {
        // Even for a case-insensitive index, what is returned is the counterpart's actual name and
        // actual path (not the own side's spelling).
        let mut item = file("ReadMe.TXT", 10, 100);
        item.path = PathBuf::from(r"D:\dst\ReadMe.TXT");
        let other = index(std::slice::from_ref(&item));
        let found = other
            .counterpart_of("readme.txt")
            .expect("a counterpart of the same name exists");
        assert_eq!(found.name, "ReadMe.TXT");
        assert_eq!(found.path, Path::new(r"D:\dst\ReadMe.TXT"));
        assert!(!found.is_dir);
        assert!(other.counterpart_of("absent.txt").is_none());
    }

    #[test]
    fn counterpart_is_returned_even_when_kinds_mismatch() {
        // A different kind is treated as missing in `diff_of`, but sync needs to know the
        // counterpart's real thing in order to "delete the right directory and then place the left
        // file".
        let other = index(&[dir("data")]);
        assert!(other.diff_of(&file("data", 10, 100)).missing);
        let found = other
            .counterpart_of("data")
            .expect("a counterpart of the same name exists");
        assert!(found.is_dir);
    }

    #[test]
    fn mtime_within_tolerance_counts_as_same_time() {
        // A difference caused by the 2-second granularity of FAT/exFAT is regarded as "the same
        // time".
        let other = index(&[file("a.txt", 10, 100)]);
        assert!(!other.diff_of(&file("a.txt", 10, 102)).newer);
        assert!(other.diff_of(&file("a.txt", 10, 103)).newer);
    }

    /// The tolerance is decided by the value the index holds (#1485).
    ///
    /// It looks at **both `newer` and `older`** — an implementation that passes only one of them
    /// through the tolerance would keep a test that looks only at the forward direction green, and
    /// only mirror sync (the side that uses `older`) would run with the old judgment.
    #[test]
    fn the_tolerance_the_index_carries_decides_the_verdict() {
        // Strict (0 seconds): newer/older is set even for a 1-second difference.
        let strict = index_tolerating(0, &[file("a.txt", 10, 100)]);
        assert!(strict.diff_of(&file("a.txt", 10, 101)).newer);
        assert!(strict.diff_of(&file("a.txt", 10, 99)).older);

        // Loose (1 hour): a 1-hour difference, as for daylight saving time, is still the same time.
        let loose = index_tolerating(3600, &[file("a.txt", 10, 10_000)]);
        assert_eq!(
            loose.diff_of(&file("a.txt", 10, 13_600)),
            ItemDiff {
                exists: true,
                same_name_size: true,
                ..ItemDiff::default()
            },
            "exactly a 1-hour difference is the same time"
        );
        assert!(loose.diff_of(&file("a.txt", 10, 13_601)).newer);
        assert!(loose.diff_of(&file("a.txt", 10, 6_399)).older);
        assert!(
            !loose.diff_of(&file("a.txt", 10, 6_400)).older,
            "exactly 1 hour older is also the same time"
        );
    }

    #[test]
    fn unknown_mtime_never_counts_as_newer() {
        let mut unknown = file("a.txt", 10, 0);
        unknown.last_modified = None;
        // The own pane's side is unknown.
        assert!(!index(&[file("a.txt", 10, 100)]).diff_of(&unknown).newer);
        // The opposite pane's side is unknown.
        assert!(
            !index(&[unknown.clone()])
                .diff_of(&file("a.txt", 10, 100))
                .newer
        );
    }

    #[test]
    fn size_difference_is_independent_of_time() {
        let other = index(&[file("a.txt", 10, 100)]);
        // Same time, only the size differs.
        let diff = other.diff_of(&file("a.txt", 20, 100));
        assert!(diff.size_differs);
        assert!(!diff.newer);
        // When newer and also different in size, both are set (neither hides the other).
        let diff = other.diff_of(&file("a.txt", 20, 200));
        assert!(diff.size_differs);
        assert!(diff.newer);
    }

    #[test]
    fn directories_compare_by_existence_only() {
        // The directory size is 0 and the modification time does not represent the newness of the
        // content, so only existence is looked at.
        let mut newer_dir = dir("sub");
        newer_dir.last_modified = Some(UNIX_EPOCH + Duration::from_secs(9999));
        // For directories only `exists` is set (`same_name_size` is limited to files, #1349).
        assert_eq!(
            index(&[dir("sub")]).diff_of(&newer_dir),
            ItemDiff {
                exists: true,
                ..ItemDiff::default()
            }
        );
        assert!(index(&[dir("other")]).diff_of(&dir("sub")).missing);
    }

    #[test]
    fn kind_mismatch_is_treated_as_missing() {
        // Even with the same name, if one is a file and the other a directory there is no
        // counterpart to compare = treated as missing.
        assert!(
            index(&[dir("data")])
                .diff_of(&file("data", 10, 100))
                .missing
        );
        assert!(
            index(&[file("data", 10, 100)])
                .diff_of(&dir("data"))
                .missing
        );
    }

    #[test]
    fn parent_dir_is_not_indexed() {
        // If the opposite pane's `..` were put in the index, the own pane's `..` would become "has
        // a same-name".
        let parent = FileItem::new(
            "..".to_string(),
            PathBuf::from(".."),
            FileType::ParentDir,
            0,
            None,
            0,
        );
        assert!(
            index(std::slice::from_ref(&parent))
                .diff_of(&parent)
                .missing
        );
    }

    #[test]
    fn matches_ors_the_selected_criteria() {
        let only_missing = ItemDiff {
            missing: true,
            ..ItemDiff::default()
        };
        let only_size = ItemDiff {
            size_differs: true,
            ..ItemDiff::default()
        };
        let criteria = CompareCriteria {
            missing: true,
            newer: false,
            size_differs: false,
            exists: false,
            same_name_size: false,
            content_equal: false,
        };
        assert!(only_missing.matches(criteria));
        assert!(!only_size.matches(criteria));
        // If all conditions are removed, nothing applies.
        let none = CompareCriteria {
            missing: false,
            newer: false,
            size_differs: false,
            exists: false,
            same_name_size: false,
            content_equal: false,
        };
        assert!(!only_missing.matches(none));
        // No difference applies to any condition.
        assert!(!ItemDiff::default().matches(CompareCriteria {
            missing: true,
            newer: true,
            size_differs: true,
            exists: false,
            same_name_size: false,
            content_equal: false
        }));
    }

    #[test]
    fn exists_matches_both_files_and_dirs_but_not_kind_mismatch() {
        // If the counterpart of the same name exists for both files and directories, `exists` is
        // set. A different kind stays treated as `missing` and `exists` is not set (#1349).
        let other = index(&[file("a.txt", 10, 100), dir("sub")]);
        assert!(other.diff_of(&file("a.txt", 20, 200)).exists);
        assert!(other.diff_of(&dir("sub")).exists);
        assert!(
            !other.diff_of(&file("sub", 10, 100)).exists,
            "exists is not set for a different kind"
        );
        assert!(other.diff_of(&file("sub", 10, 100)).missing);
    }

    #[test]
    fn same_name_size_is_files_only() {
        // Set only for files whose sizes match. It is never set for directories.
        let other = index(&[file("a.txt", 10, 100), dir("sub")]);
        assert!(other.diff_of(&file("a.txt", 10, 999)).same_name_size);
        assert!(
            !other.diff_of(&file("a.txt", 20, 100)).same_name_size,
            "not set for a different size"
        );
        assert!(
            !other.diff_of(&dir("sub")).same_name_size,
            "not set for directories"
        );
    }

    #[test]
    fn content_equal_only_after_recorded() {
        let mut other = index(&[file("a.txt", 10, 100)]);
        // Not set before recording.
        assert!(!other.diff_of(&file("a.txt", 10, 100)).content_equal);
        other.record_content_equal(Path::new("a.txt"));
        assert!(other.diff_of(&file("a.txt", 10, 100)).content_equal);
        // Not set even after recording if the size differs from the counterpart.
        assert!(!other.diff_of(&file("a.txt", 20, 100)).content_equal);
    }

    #[test]
    fn content_counterpart_requires_same_size_files() {
        let other = index(&[file("a.txt", 10, 100), file("b.txt", 20, 100), dir("sub")]);
        // Different size.
        assert!(other.content_counterpart(&file("b.txt", 10, 100)).is_none());
        // The counterpart has a different kind (the same name but a directory).
        assert!(other.content_counterpart(&file("sub", 0, 100)).is_none());
        // The own side is a directory.
        assert!(other.content_counterpart(&dir("sub")).is_none());
        // There is no counterpart.
        assert!(
            other
                .content_counterpart(&file("absent.txt", 10, 100))
                .is_none()
        );
        // Files of the same size return the counterpart's real path.
        let mut counterpart_item = file("a.txt", 10, 100);
        counterpart_item.path = PathBuf::from(r"D:\dst\a.txt");
        let idx = index(std::slice::from_ref(&counterpart_item));
        let found = idx
            .content_counterpart(&file("a.txt", 10, 100))
            .expect("a counterpart of the same size exists");
        assert_eq!(found.path, Path::new(r"D:\dst\a.txt"));
        assert!(!found.is_dir);
    }

    /// A record of content match attaches to a row (real path) and does not ride over to another
    /// row of the same name.
    ///
    /// In a search results pane, files with the same name in different folders line up. If recorded
    /// by name, when only one of them matched, the other with different content would also become
    /// "match" and be deleted by duplicate deletion.
    #[test]
    fn content_equal_is_recorded_per_row_not_per_name() {
        let mut other = index(&[file("readme.txt", 10, 100)]);
        let mut x = file("readme.txt", 10, 100);
        x.path = PathBuf::from(r"C:\found\x\readme.txt");
        let mut y = file("readme.txt", 10, 100);
        y.path = PathBuf::from(r"C:\found\y\readme.txt");

        other.record_content_equal(&x.path);

        assert!(other.diff_of(&x).content_equal);
        assert!(
            !other.diff_of(&y).content_equal,
            "the judgment must not ride over to another row of the same name"
        );
    }

    #[test]
    fn matches_ors_the_new_criteria() {
        let only_exists = ItemDiff {
            exists: true,
            ..ItemDiff::default()
        };
        let only_same_name_size = ItemDiff {
            same_name_size: true,
            ..ItemDiff::default()
        };
        let only_content_equal = ItemDiff {
            content_equal: true,
            ..ItemDiff::default()
        };

        let exists_only_criteria = CompareCriteria {
            missing: false,
            newer: false,
            size_differs: false,
            exists: true,
            same_name_size: false,
            content_equal: false,
        };
        let same_name_size_only_criteria = CompareCriteria {
            missing: false,
            newer: false,
            size_differs: false,
            exists: false,
            same_name_size: true,
            content_equal: false,
        };
        let content_equal_only_criteria = CompareCriteria {
            missing: false,
            newer: false,
            size_differs: false,
            exists: false,
            same_name_size: false,
            content_equal: true,
        };

        assert!(only_exists.matches(exists_only_criteria));
        assert!(!only_exists.matches(same_name_size_only_criteria));
        assert!(!only_exists.matches(content_equal_only_criteria));

        assert!(only_same_name_size.matches(same_name_size_only_criteria));
        assert!(!only_same_name_size.matches(exists_only_criteria));
        assert!(!only_same_name_size.matches(content_equal_only_criteria));

        assert!(only_content_equal.matches(content_equal_only_criteria));
        assert!(!only_content_equal.matches(exists_only_criteria));
        assert!(!only_content_equal.matches(same_name_size_only_criteria));
    }

    #[test]
    fn default_criteria_is_missing_and_newer() {
        // The default for differential copy. The size difference only when chosen explicitly.
        assert_eq!(
            CompareCriteria::default(),
            CompareCriteria {
                missing: true,
                newer: true,
                size_differs: false,
                exists: false,
                same_name_size: false,
                content_equal: false
            }
        );
    }
}
