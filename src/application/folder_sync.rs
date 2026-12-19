//! Folder sync (#940). Recursively matches the left and right folders of the 2 panes and transfers
//! the differences.
//!
//! The judgment itself uses [`folder_compare`](crate::application::folder_compare) (shared with
//! #861). What is added here is two things, "recursion" and "how to turn the differences into
//! transfers", and it depends neither on Win32 nor on the FS.
//!
//! The key point is that the scan ([`classify_level`]) and the plan ([`SyncPlan::from_scan`]) are
//! separated, and **the scan result is independent of the mode**. Switching between mirror / update
//! in the preview screen needs no rescan, and the plan is just rebuilt from the same [`SyncScan`].
//! If the scan happens only once, the acceptance criterion "what was shown in the preview is
//! executed as it is" is kept structurally (if scanned twice, the preview and the execution would
//! drift when the folder changes in between).
//!
//! The actual enumeration (`list_directory`) is done by [`SyncScanJob`].
//!
//! An opaque reparse point such as a junction is not descended into on either the left or the right
//! side. The same goes for a right-hand link paired with a real directory on the left (#2732); if
//! descended, the mirror would delete or write files at the link target — outside the sync
//! destination. The excluded count is shown in [`SyncScan::skipped_links`].
//!
//! # Judgment options and per-row overrides (#1383)
//!
//! - [`SyncOptions::ignore_date`] takes effect at **the plan stage** ([`SyncPlan::build`]). It can
//!   be switched in the preview without rescanning.
//! - [`SyncOptions::compare_content`] takes effect at **the scan stage** (it involves reading pairs
//!   of the same size). Even if the dates are the same the content can differ, so
//!   [`classify_level`] also emits files of the same kind present on both sides even when
//!   identical, and [`resolve_content`] removes the "match" rows by the result of the content
//!   comparison. Therefore there is no value that represents "content match" (a removed row is
//!   that). A pair that could not be read is not decided as different.
//! - The key of the per-row override ([`SyncOverrides`]) is `(relative path, whether it exists on
//!   the left)`. It is held by relative path rather than index in order to carry it across rescans.
//!   With a different kind, rows of the same relative path stand twice, on the left side and on the
//!   right side, so they are separated by whether it exists on the left.
//!
//! [`SyncScanJob`]: crate::application::job_manager::jobs::SyncScanJob

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf, Prefix};

use crate::application::folder_compare::{
    ContentComparePair, ContentCompareResult, FolderIndex, ItemDiff,
};
use crate::domain::file_system::{FileItem, FileType, NameEquivalence};
use crate::domain::timestamp_tolerance::TimestampTolerance;
use crate::domain::virtual_path::VirtualPath;

/// Sync mode. Both are one-way, treating "the left (active pane) as the master" and bringing the
/// right closer, and bidirectional (deletion propagation needs a record of the previous state) is a
/// future scope.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum SyncMode {
    /// Update: copies what the right lacks, what the left has newer, and what differs in size —
    /// except a file the right has newer, which it protects even when the size differs (#3029),
    /// unless dates are ignored. Does not delete.
    ///
    /// It is made the default because it does not involve deletion, which cannot be taken back.
    /// Mirror must be chosen explicitly.
    #[default]
    Update,
    /// Mirror: makes the right the same state as the left. In addition to the update targets, files
    /// where "the right is newer" are also overwritten from the left, and items the left lacks are
    /// deleted from the right.
    Mirror,
}

/// Judgment options (#1383). Remembered only within the session (the caller's responsibility).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncOptions {
    /// Ignore the date (compare only by size and content). Takes effect at the plan stage (no
    /// rescan needed).
    pub ignore_date: bool,
    /// Also compare the content of file pairs of the same size. Takes effect at the scan stage
    /// (involves reading).
    pub compare_content: bool,
}

/// The result of a content comparison (#1383).
///
/// There is no "match": rows with matching content are removed from the scan result by
/// [`resolve_content`].
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum ContentVerdict {
    /// The content was not compared (not compared, could not be read, different size, and so on).
    /// Judged by date.
    #[default]
    NotCompared,
    /// The size is the same but the content differs.
    Differs,
}

/// The direction of the transfer.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum SyncDirection {
    /// Left -> right (default).
    #[default]
    ToTarget,
    /// Right -> left (direction change per row).
    ToSource,
}

/// The operation the user chose per row in the preview (#1383).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SyncChoice {
    /// To the right, with the left as the master (copy what is only on the left or differs, delete
    /// what is only on the right).
    Forward,
    /// Copy the right's content to the left.
    Reverse,
    /// Do nothing for this row.
    Skip,
}

/// Per-row override. The key is `(relative, source.is_some())`.
///
/// With a different kind, rows of the same `relative` stand twice, on the left side and on the
/// right side, so they are separated by the bool. It is held by relative path rather than index in
/// order to carry it across rescans.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncOverrides(HashMap<(String, bool), SyncChoice>);

impl SyncOverrides {
    /// The override for `entry`. `None` if there is none.
    pub fn get(&self, entry: &SyncEntry) -> Option<SyncChoice> {
        self.0.get(&entry.key()).copied()
    }

    /// Sets the override for `entry`.
    pub fn set(&mut self, entry: &SyncEntry, choice: SyncChoice) {
        self.0.insert(entry.key(), choice);
    }

    /// Removes the override for `entry` and returns to the default.
    pub fn clear(&mut self, entry: &SyncEntry) {
        self.0.remove(&entry.key());
    }

    /// Whether there is not even one override.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// What one row becomes at execution (a single source for the preview display and the plan).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RowAction {
    /// Copy. `overwrite` is whether a counterpart of the same kind already exists at the
    /// destination.
    Copy {
        direction: SyncDirection,
        overwrite: bool,
    },
    /// Delete the right side.
    Delete,
    /// A row that would delete the right side, or (in mirror) overwrite it, but whose right item
    /// cannot go to the Recycle Bin (one rule for "cannot be deleted / set aside", so the preview
    /// has a single wording). It is kept, shown in the preview, and never executed (#3072, #3088).
    KeepUntrashable,
    /// Do nothing.
    Nothing,
}

/// The reason a row became a difference (for display).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RowReason {
    SourceOnly,
    TargetOnly,
    ContentDiffers,
    SizeDiffers,
    SourceNewer,
    TargetNewer,
    /// There is no difference (it went through the content comparison but the date and so on are
    /// also the same, for example).
    Same,
}

/// One difference found by the scan. It is independent of the mode, and the same ones line up in
/// either mode.
///
/// Items with no difference (present on both sides and identical) are not included. The preview is
/// a list of "what is going to happen", not a list of the contents of the folder. However, in a
/// scan that involves content comparison (#1383), file pairs that look identical are also emitted,
/// and [`resolve_content`] confirms the match and removes them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncEntry {
    /// Relative path from the starting point (for display. The separator is `/`).
    pub relative: String,
    /// Whether it is a directory. It becomes a target of whole copy / whole deletion.
    pub is_dir: bool,
    /// File size (the left's if it exists on the left, the right's if only on the right). 0 for a
    /// directory.
    pub size: u64,
    /// The real path on the left. `None` for an item only on the right.
    pub source: Option<VirtualPath>,
    /// The real path of the counterpart of the same kind matched on the right. `None` if there is
    /// no counterpart or the kind differs.
    pub target: Option<VirtualPath>,
    /// The parent directory on the right side (= the copy destination of `source`).
    pub target_parent: VirtualPath,
    /// The difference seen from the left. The default value when `source` is `None` (only on the
    /// right).
    pub diff: ItemDiff,
    /// The parent directory on the left side (the destination of reverse copy). It is not derived
    /// from the left path's `parent()` (on an ID-based FS the parent cannot be derived from the
    /// path).
    pub source_parent: VirtualPath,
    /// The size of the right's counterpart (the right's size if only on the right. 0 if there is no
    /// counterpart or it is a directory). For the display of reverse copy.
    pub target_size: u64,
    /// There is a counterpart of the same name but the kind differs (left file x right directory,
    /// and so on).
    pub kind_mismatch: bool,
    /// The right's counterpart is an opaque reparse point (a symbolic link and so on).
    ///
    /// For right-only rows, reparse points are excluded from the sync targets, but a right-hand
    /// link paired with a real entity on the left remains as a counterpart. So that <- and content
    /// comparison do not go reading the link (or its target), it is marked here and excluded from
    /// [`can_reverse`](Self::can_reverse) and the content comparison targets (#1383).
    pub target_is_link: bool,
    /// The result of the content comparison.
    pub content: ContentVerdict,
    /// True when the row's right-side item cannot be sent to the Recycle Bin
    /// (`WritableFileSystem::can_move_to_trash` is false, #3048/#3072). Set by the scan job
    /// (`SyncScanJob::walk`); `classify_level` itself leaves it false because it is pure (no FS).
    ///
    /// On a left row of a kind mismatch (`kind_mismatch` with a source) it means that **the
    /// same-named item of the other kind on the right** cannot go to the Recycle Bin: a mirror
    /// would delete it first and then place the left item, so with the right item kept the copy
    /// would collide with it at execution time, which the preview never showed. The same goes for
    /// a left row whose name only the rule of the right folder takes for that of a kept right item
    /// (#3386 / #3391).
    ///
    /// On a row with a same-kind counterpart on both sides it means that **the right counterpart**
    /// cannot go to the Recycle Bin. A mirror copies that version into the Virtual Trash before
    /// overwriting it in place (#3088), but the preview keeps one rule for items that cannot be
    /// deleted or set aside, so such a row is kept instead of overwritten.
    pub target_untrashable: bool,
}

impl SyncEntry {
    /// The key of the override ([`SyncOverrides`]).
    pub fn key(&self) -> (String, bool) {
        (self.relative.clone(), self.source.is_some())
    }

    /// The reason it became a difference (for display).
    pub fn reason(&self) -> RowReason {
        if self.source.is_none() {
            RowReason::TargetOnly
        } else if self.diff.missing {
            RowReason::SourceOnly
        } else if self.content == ContentVerdict::Differs {
            RowReason::ContentDiffers
        } else if self.diff.size_differs {
            RowReason::SizeDiffers
        } else if self.diff.newer {
            RowReason::SourceNewer
        } else if self.diff.older {
            RowReason::TargetNewer
        } else {
            RowReason::Same
        }
    }

    /// Whether the direction can be changed to right -> left. Rows with a counterpart (of the same
    /// kind on the right) and right-only rows are allowed. A left-only row would be a reverse =
    /// deletion on the left, so it is not allowed, and a different-kind row and a row whose right
    /// is a link are not allowed either. Whether the left (the sync source) can be written is not
    /// looked at here (this layer does not know the FS. The preview blocks it with
    /// `source_writable`).
    pub fn can_reverse(&self) -> bool {
        self.target.is_some() && !self.kind_mismatch && !self.target_is_link
    }
}

/// The whole scan result.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncScan {
    pub entries: Vec<SyncEntry>,
    /// Number of reparse points (junctions / symbolic links) excluded from the sync targets.
    ///
    /// Skipping silently would look like "I synced but the content differs", so the count is shown
    /// in the preview so that it can be noticed.
    pub skipped_links: usize,
    /// Number of folders that could not be scanned because enumeration failed (access denied, a
    /// temporary communication failure, and so on).
    ///
    /// That branch goes into the differences of neither the left nor the right (= neither copy nor
    /// deletion happens), but **the preview is incomplete by that much**. It is always presented
    /// unless it is 0. If silent, when there are no other differences "there are no differences"
    /// would appear and mislead the user into thinking everything, including the branch that could
    /// not be read, is synced.
    pub unreadable: usize,
    /// Whether this is a scan that went through content comparison (set by [`resolve_content`]).
    pub compared_content: bool,
    /// Number of file pairs that could not be read in the content comparison. Such a pair is not
    /// decided as different, and is judged by date.
    pub unreadable_files: usize,
}

/// The result of matching one level.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LevelOutcome {
    /// The differences settled at this level.
    pub entries: Vec<SyncEntry>,
    /// Pairs of directories present on both sides (`(left, right, relative path)`). Where the scan
    /// side descends next.
    pub descend: Vec<(VirtualPath, VirtualPath, String)>,
    /// Number of reparse points excluded at this level.
    pub skipped_links: usize,
}

/// Whether the sync source and destination are the same place, or one is below the other.
///
/// **A sync must not be done while they overlap.** For example, in a mirror with source
/// `C:\root\src` / destination `C:\root`, the `src` in the destination's list is classified as
/// "only on the right", and since the execution sends deletions first, it would try to copy **after
/// sending the sync source itself to the Recycle Bin**. In the reverse direction (source `C:\root`
/// / destination `C:\root\src`) too, it becomes a plan to replicate the destination below itself.
///
/// The judgment is done on the path on the FS, one part at a time from the root, and each part is
/// compared by **the rule of the folder that holds it** (#3397), which `rule_at` answers for that
/// folder. A case-sensitivity attribute belongs to one folder, so the rule of the whole FS would
/// take `dir` and `DIR` in a case-sensitive folder for one place and refuse two separate folders.
/// The parts are compared as long as they are the same; once one path has run out, the other is
/// the same place or below it. The separators and a trailing separator do not take part.
///
/// Where Windows decides which spellings are one name (the drive or share name, `C:` and `c:`, and
/// every part in a folder of [`NameEquivalence::IgnoreCaseAsWindows`]), `same_as_windows` is asked.
/// It is passed in because the comparison is the OS's own, and this layer depends only on the
/// domain.
///
/// The rule is asked only where the two spellings differ (the same spelling is the same name under
/// every rule), so two folders that branch off by different names ask for one folder only.
///
/// The caller must use this judgment **only for the same FS**. On a different FS, even if the
/// strings match it is a different place, and an overlap does not occur.
pub fn paths_overlap(
    source: &VirtualPath,
    target: &VirtualPath,
    rule_at: impl Fn(&Path) -> FolderNameRule,
    same_as_windows: impl Fn(&OsStr, &OsStr) -> bool,
) -> bool {
    let source = source.to_fs_path();
    let target = target.to_fs_path();
    let mut parent = PathBuf::new();
    for (left, right) in source.components().zip(target.components()) {
        if !same_part(&parent, left, right, &rule_at, &same_as_windows) {
            return false;
        }
        parent.push(left.as_os_str());
    }
    true
}

/// The rule for the names directly under one folder, as [`paths_overlap`] needs it (#3397).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FolderNameRule {
    /// What [`FileSystem::name_equivalence_in`](crate::domain::FileSystem::name_equivalence_in)
    /// answers for the folder.
    pub rule: NameEquivalence,
    /// `false` when [`NameEquivalence::IgnoreCaseAsWindows`] is only the default for a folder whose
    /// rule cannot be read: a network share, or a folder a link leads there.
    ///
    /// There two names that share a lowercase form still count as one (`K` U+212A and `k`). A
    /// server may take them for one name (APFS), and then the mirror would delete the sync source
    /// that it sees in the target's list; a share has no Recycle Bin. Refusing too much only keeps
    /// the sync from starting (the owner's decision, 2026-12-19).
    pub known: bool,
}

/// Whether two parts of a path, both directly under `parent`, name the same item.
fn same_part(
    parent: &Path,
    left: Component<'_>,
    right: Component<'_>,
    rule_at: &impl Fn(&Path) -> FolderNameRule,
    same_as_windows: &impl Fn(&OsStr, &OsStr) -> bool,
) -> bool {
    match (left, right) {
        (Component::Normal(l), Component::Normal(r)) => {
            if l == r {
                return true;
            }
            let folder = rule_at(parent);
            let same_key = |rule: NameEquivalence| {
                rule.name_key(&l.to_string_lossy()) == rule.name_key(&r.to_string_lossy())
            };
            match folder.rule {
                NameEquivalence::Exact => false,
                // Windows decides, without the key in front: the key keeps apart a pair that
                // Windows takes for one name (the final sigma, `ΟΔΟΣ` and `οδοσ`), and missing an
                // overlap is the failure this check exists for.
                NameEquivalence::IgnoreCaseAsWindows => {
                    same_as_windows(l, r)
                        || (!folder.known && same_key(NameEquivalence::IgnoreCase))
                }
                rule => same_key(rule),
            }
        }
        (Component::Prefix(l), Component::Prefix(r)) => {
            same_prefix(l.kind(), r.kind(), same_as_windows)
                || same_as_windows(l.as_os_str(), r.as_os_str())
        }
        (l, r) => l == r,
    }
}

/// Whether two path prefixes name the same drive or share, compared by their parsed parts.
///
/// The raw prefix carries the separator between the server and the share, and Windows accepts
/// either (`\\nas/share` and `\\nas\share` are one share), so comparing the raw strings would let
/// a nested pair through. The verbatim forms (`\\?\C:`, `\\?\UNC\nas\share`) name the same drive
/// or share as the plain ones: refusing an overlap they spell differently is the safe side.
fn same_prefix(
    left: Prefix<'_>,
    right: Prefix<'_>,
    same_as_windows: &impl Fn(&OsStr, &OsStr) -> bool,
) -> bool {
    fn share(prefix: Prefix<'_>) -> Option<(&OsStr, &OsStr)> {
        match prefix {
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                Some((server, share))
            }
            _ => None,
        }
    }
    fn disk(prefix: Prefix<'_>) -> Option<u8> {
        match prefix {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => Some(letter),
            _ => None,
        }
    }
    match (share(left), share(right), disk(left), disk(right)) {
        (Some((ls, lh)), Some((rs, rh)), _, _) => {
            same_as_windows(ls, rs) && same_as_windows(lh, rh)
        }
        (_, _, Some(l), Some(r)) => l.eq_ignore_ascii_case(&r),
        _ => false,
    }
}

/// Matches the left and right lists of one level.
///
/// Directories present on both sides are not made differences at this level but sent to
/// [`LevelOutcome::descend`] (because only the differences of the contents are wanted). A directory
/// present on only one side is not descended into and is emitted as one difference (whole copy /
/// whole deletion has fewer round trips, and the preview is also easier to read).
///
/// If `compare_content` (#1383) is true, files of the same kind present on both sides are emitted
/// without being discarded even when identical (even if the dates are the same the content can
/// differ. Matching rows are removed by [`resolve_content`]).
#[allow(clippy::too_many_arguments)]
pub fn classify_level(
    source_dir: &VirtualPath,
    target_dir: &VirtualPath,
    relative_prefix: &str,
    source_items: &[FileItem],
    target_items: &[FileItem],
    case: NameEquivalence,
    tolerance: TimestampTolerance,
    compare_content: bool,
) -> LevelOutcome {
    let source_index = index_of(source_items, case, tolerance);
    let target_index = index_of(target_items, case, tolerance);
    let mut out = LevelOutcome::default();
    // Looking up the right's counterpart itself (looked up by actual name. `Counterpart` holds
    // neither the size nor the reparse distinction).
    let target_by_name: HashMap<&str, &FileItem> =
        target_items.iter().map(|i| (i.name.as_str(), i)).collect();

    for item in source_items {
        if item.file_type == FileType::ParentDir {
            continue;
        }
        // A reparse point such as a link is excluded from the sync targets on either the left or
        // the right side (a tag whose content can be read transparently — such as dedup — is a real
        // entity, so it is synced. #2402). If a junction were followed, the scan would never finish
        // because of a junction cycle, and if copied without following, the real entity would be
        // replicated and become larger than the original folder, so for both "do not sync" is the
        // safe side.
        if item.is_opaque_reparse_point() {
            out.skipped_links += 1;
            continue;
        }
        let is_dir = item.file_type.is_dir();
        let diff = target_index.diff_of(item);
        // A different kind (left is a file and right is a directory, and so on) is not treated as a
        // counterpart. `diff_of` also judges this as `missing`, so the left stands as a copy target
        // and the right as "only on the right" separately.
        let raw_counterpart = target_index.counterpart_of(&item.name);
        let kind_mismatch = raw_counterpart.is_some_and(|c| c.is_dir != is_dir);
        let counterpart = raw_counterpart.filter(|c| c.is_dir == is_dir);
        let child_source = child_of(source_dir, item);
        let relative = join_relative(relative_prefix, &item.name);

        if is_dir && let Some(c) = counterpart {
            // If the right's counterpart is an opaque reparse point such as a junction, it is not
            // descended into (#2732). If descended, the content of the link target would line up in
            // the differences, and the mirror would delete or write files at the link target
            // (outside the sync destination). The count is added to `skipped_links` by the
            // right-side loop below, so it is not added here (adding would count twice).
            if target_by_name
                .get(c.name)
                .is_some_and(|t| t.is_opaque_reparse_point())
            {
                continue;
            }
            // A directory present on both sides. Go and look at the content.
            out.descend.push((
                child_source,
                target_dir.child_for_listing_item(&c.path.to_string_lossy(), c.name),
                relative,
            ));
            continue;
        }
        // A file present on both sides and identical has no reason to be transferred. However, in
        // the content comparison, even if the dates are the same the content can differ, so it is
        // emitted without being discarded (matching rows are removed by `resolve_content`).
        if diff.is_identical() && !(compare_content && !is_dir && counterpart.is_some()) {
            continue;
        }
        out.entries.push(SyncEntry {
            relative,
            is_dir,
            size: item.size,
            source: Some(child_source),
            target: counterpart
                .map(|c| target_dir.child_for_listing_item(&c.path.to_string_lossy(), c.name)),
            target_parent: target_dir.clone(),
            diff,
            source_parent: source_dir.clone(),
            target_size: counterpart
                .filter(|c| !c.is_dir)
                .and_then(|c| target_by_name.get(c.name))
                .map_or(0, |t| t.size),
            kind_mismatch,
            target_is_link: counterpart
                .and_then(|c| target_by_name.get(c.name))
                .is_some_and(|t| t.is_opaque_reparse_point()),
            content: ContentVerdict::NotCompared,
            target_untrashable: false,
        });
    }

    for item in target_items {
        if item.file_type == FileType::ParentDir {
            continue;
        }
        // A tag whose content can be read transparently (dedup and so on) is a real entity, so it
        // is also counted in "only on the right" (#2402).
        if item.is_opaque_reparse_point() {
            out.skipped_links += 1;
            continue;
        }
        // Only those that have no same-name (same-kind) counterpart on the left are "only on the
        // right". A different kind also becomes `missing`, so a left file and a right directory
        // split into 1 deletion + 1 copy.
        if !source_index.diff_of(item).missing {
            continue;
        }
        out.entries.push(SyncEntry {
            relative: join_relative(relative_prefix, &item.name),
            is_dir: item.file_type.is_dir(),
            size: item.size,
            source: None,
            target: Some(child_of(target_dir, item)),
            target_parent: target_dir.clone(),
            diff: ItemDiff::default(),
            source_parent: source_dir.clone(),
            target_size: item.size,
            kind_mismatch: source_index.counterpart_of(&item.name).is_some(),
            // An opaque reparse point does not come in a right-only row (it was counted in
            // `skipped_links` above).
            target_is_link: false,
            content: ContentVerdict::NotCompared,
            target_untrashable: false,
        });
    }
    out
}

/// Whether a row is a target of the content comparison (a file of the same kind and the same size
/// present on both sides).
fn is_content_candidate(entry: &SyncEntry) -> bool {
    entry.source.is_some()
        && entry.target.is_some()
        && !entry.is_dir
        && !entry.kind_mismatch
        && !entry.target_is_link
        && !entry.diff.missing
        && !entry.diff.size_differs
}

/// The pairs handed to the content comparison job (#1383). Only file pairs of the same size.
pub fn content_pairs(scan: &SyncScan) -> Vec<ContentComparePair> {
    scan.entries
        .iter()
        .filter(|e| is_content_candidate(e))
        .filter_map(|e| {
            Some(ContentComparePair {
                name: e.relative.clone(),
                own_path: e.source.as_ref()?.to_fs_path(),
                other_path: e.target.as_ref()?.to_fs_path(),
                size: e.size,
            })
        })
        .collect()
}

/// Reflects the result of the content comparison in the scan result (#1383).
///
/// The targets are the same rows as [`content_pairs`]. A row that the result calls "match" is
/// removed, and a row that could not be read is not decided as different (if identical by date too
/// it is removed, otherwise it remains with the date judgment). A row in neither was confirmed to
/// have different content, so [`ContentVerdict::Differs`].
pub fn resolve_content(scan: &mut SyncScan, result: &ContentCompareResult) {
    let equal: HashSet<&std::path::PathBuf> = result.equal.iter().collect();
    let unreadable: HashSet<&std::path::PathBuf> = result.unreadable.iter().collect();
    let mut unreadable_files = 0;
    scan.entries.retain_mut(|entry| {
        if !is_content_candidate(entry) {
            return true;
        }
        let Some(own_path) = entry.source.as_ref().map(|s| s.to_fs_path()) else {
            return true;
        };
        if equal.contains(&own_path) {
            return false;
        }
        if unreadable.contains(&own_path) {
            unreadable_files += 1;
            return !entry.diff.is_identical();
        }
        entry.content = ContentVerdict::Differs;
        true
    });
    scan.unreadable_files += unreadable_files;
    scan.compared_content = true;
}

fn index_of(
    items: &[FileItem],
    case: NameEquivalence,
    tolerance: TimestampTolerance,
) -> FolderIndex {
    let mut index = FolderIndex::new(case, tolerance);
    for item in items {
        index.add(item);
    }
    index
}

/// Derives a child path from one item of the list. Passes through the same derivation rule as
/// double-click / navigate.
fn child_of(dir: &VirtualPath, item: &FileItem) -> VirtualPath {
    dir.child_for_listing_item(&item.path.to_string_lossy(), &item.name)
}

/// Extends the relative path for display by one level. The separator is unified to `/` regardless
/// of the FS.
fn join_relative(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}/{name}")
    }
}

/// One copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncCopy {
    /// The real path of the copy source (the left if `direction` is `ToTarget`, the right if
    /// `ToSource`).
    pub source: VirtualPath,
    /// The copy destination directory (the right side's parent for `ToTarget`, the left side's
    /// parent for `ToSource`).
    pub dest_dir: VirtualPath,
    pub relative: String,
    pub is_dir: bool,
    pub size: u64,
    /// Whether a same-name (same-kind) item already exists on the destination side and it becomes
    /// an overwrite. Used for the preview display and for sorting out advance approval.
    pub overwrite: bool,
    /// The direction of the transfer. With `ToSource`, `source` is the right and `dest_dir` is the
    /// left's parent (#1383).
    pub direction: SyncDirection,
}

/// One deletion (mirror only).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncDelete {
    /// The real path on the right side to delete.
    pub target: VirtualPath,
    pub relative: String,
    pub is_dir: bool,
}

/// What to execute. It guarantees by type that what is shown in the preview and what is executed
/// are the same.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncPlan {
    /// The mode that built this plan.
    ///
    /// It is not needed for execution itself (the plan is already the result that folds in the
    /// mode), but it is held so that the caller can remember the mode last chosen in the preview as
    /// the initial value for next time.
    pub mode: SyncMode,
    /// The judgment options that built this plan (#1383). Remembered for the same reason as `mode`.
    pub options: SyncOptions,
    /// Deletion. Items that are "only on the right" in mirror.
    pub deletes: Vec<SyncDelete>,
    /// Right-side items a mirror overwrites. The job **copies** them into the Virtual Trash before
    /// the in-place overwrite so that the replaced version can be restored (#3088); the right
    /// items stay where they are. Ignored when the Virtual Trash is off. They always accompany a
    /// copy, so they are not part of [`total`](Self::total); the job counts them itself.
    pub set_asides: Vec<SyncDelete>,
    /// Copy.
    pub copies: Vec<SyncCopy>,
    /// Number of rows kept because their item cannot go to the Recycle Bin (#3072). For the preview
    /// summary; they are not executed, so they are not part of [`total`](Self::total).
    pub kept_untrashable: usize,
}

impl SyncPlan {
    /// Builds the execution from the scan result and the mode (no options, no overrides).
    ///
    /// So that the scan is not redone, switching the mode in the preview needs only calling this
    /// function again.
    pub fn from_scan(scan: &SyncScan, mode: SyncMode) -> Self {
        Self::build(
            scan,
            mode,
            SyncOptions::default(),
            &SyncOverrides::default(),
        )
    }

    /// Builds the execution from the scan result, mode, options and per-row overrides (#1383).
    ///
    /// How each row is handled is decided by [`row_action`] (the same function as the preview
    /// display). Lined up in scan order.
    pub fn build(
        scan: &SyncScan,
        mode: SyncMode,
        options: SyncOptions,
        overrides: &SyncOverrides,
    ) -> Self {
        let mut plan = Self {
            mode,
            options,
            ..Self::default()
        };
        for entry in &scan.entries {
            match row_action(entry, mode, options, overrides) {
                RowAction::Nothing => {}
                RowAction::KeepUntrashable => plan.kept_untrashable += 1,
                RowAction::Delete => {
                    let Some(target) = &entry.target else {
                        continue;
                    };
                    plan.deletes.push(SyncDelete {
                        target: target.clone(),
                        relative: entry.relative.clone(),
                        is_dir: entry.is_dir,
                    });
                }
                RowAction::Copy {
                    direction,
                    overwrite,
                } => {
                    let copy = match direction {
                        SyncDirection::ToTarget => entry.source.as_ref().map(|source| SyncCopy {
                            source: source.clone(),
                            dest_dir: entry.target_parent.clone(),
                            relative: entry.relative.clone(),
                            is_dir: entry.is_dir,
                            size: entry.size,
                            overwrite,
                            direction,
                        }),
                        SyncDirection::ToSource => entry.target.as_ref().map(|target| SyncCopy {
                            source: target.clone(),
                            dest_dir: entry.source_parent.clone(),
                            relative: entry.relative.clone(),
                            is_dir: entry.is_dir,
                            size: entry.target_size,
                            overwrite,
                            direction,
                        }),
                    };
                    if mode == SyncMode::Mirror
                        && overwrite
                        && direction == SyncDirection::ToTarget
                        && let Some(target) = &entry.target
                    {
                        plan.set_asides.push(SyncDelete {
                            target: target.clone(),
                            relative: entry.relative.clone(),
                            is_dir: entry.is_dir,
                        });
                    }
                    plan.copies.extend(copy);
                }
            }
        }
        plan
    }

    /// Total number to execute (the denominator of progress).
    pub fn total(&self) -> usize {
        self.deletes.len() + self.copies.len()
    }

    /// Whether there is not even one thing to execute.
    pub fn is_empty(&self) -> bool {
        self.total() == 0
    }
}

/// What one row becomes at execution. An override takes priority if there is one, and otherwise the
/// mode's default applies.
///
/// For a row where reverse (Reverse) is not allowed (left only, different kind), the override is
/// ignored and returns to the default. Forward deletes a right-only row even in update mode —
/// because the user explicitly said so.
pub fn row_action(
    entry: &SyncEntry,
    mode: SyncMode,
    options: SyncOptions,
    overrides: &SyncOverrides,
) -> RowAction {
    match overrides.get(entry) {
        Some(SyncChoice::Skip) => return RowAction::Nothing,
        Some(SyncChoice::Forward) => {
            return match (&entry.source, &entry.target) {
                (Some(_), _) if blocked_by_kept_counterpart(entry, mode) => {
                    RowAction::KeepUntrashable
                }
                (Some(_), Some(_)) if overwrite_blocked(entry, mode) => RowAction::KeepUntrashable,
                (Some(_), target) => RowAction::Copy {
                    direction: SyncDirection::ToTarget,
                    overwrite: target.is_some(),
                },
                (None, Some(_)) if entry.target_untrashable => RowAction::KeepUntrashable,
                (None, Some(_)) => RowAction::Delete,
                (None, None) => RowAction::Nothing,
            };
        }
        Some(SyncChoice::Reverse) if entry.can_reverse() => {
            return RowAction::Copy {
                direction: SyncDirection::ToSource,
                overwrite: entry.source.is_some(),
            };
        }
        _ => {}
    }
    match (&entry.source, &entry.target) {
        (Some(_), _) if blocked_by_kept_counterpart(entry, mode) => RowAction::KeepUntrashable,
        (Some(_), target) => {
            if should_transfer(entry, mode, options) {
                if target.is_some() && overwrite_blocked(entry, mode) {
                    return RowAction::KeepUntrashable;
                }
                RowAction::Copy {
                    direction: SyncDirection::ToTarget,
                    overwrite: target.is_some(),
                }
            } else {
                RowAction::Nothing
            }
        }
        (None, Some(_)) if mode == SyncMode::Mirror && entry.target_untrashable => {
            RowAction::KeepUntrashable
        }
        (None, Some(_)) if mode == SyncMode::Mirror => RowAction::Delete,
        (None, _) => RowAction::Nothing,
    }
}

/// Whether the name of a left row without a counterpart is occupied by a right item that is kept
/// because it cannot go to the Recycle Bin (a kind mismatch, #3072; a name that only the rule of the
/// right folder takes for the same, #3386 / #3391). Only in mirror: there the copy relies on the right item being deleted
/// first (`SyncApplyJob::execute`), so with the right item kept the copy is kept too instead of
/// running into a collision the preview did not show. Update never deletes, so its rows are as
/// before.
fn blocked_by_kept_counterpart(entry: &SyncEntry, mode: SyncMode) -> bool {
    mode == SyncMode::Mirror
        && entry.source.is_some()
        && entry.target.is_none()
        && entry.target_untrashable
}

/// Whether a left row with a same-kind right counterpart would overwrite it in mirror while that
/// counterpart cannot go to the Recycle Bin (#3088). The mirror copies the replaced version into
/// the Virtual Trash before overwriting, and the preview treats an item that cannot be deleted or
/// set aside the same way, so the row is kept. Update overwrites in place as before.
fn overwrite_blocked(entry: &SyncEntry, mode: SyncMode) -> bool {
    mode == SyncMode::Mirror && entry.target_untrashable
}

/// Whether an item on the left should be transferred to the right.
///
/// Only mirror includes `older` (the right is newer). The aim is to make the right a replica of the
/// left, so changes made on the right are overwritten. Update, conversely, excludes this to protect
/// the newer version on the right. A row whose size differs, or whose content is confirmed to differ
/// (#1383), is treated the same way: update protects it if the right is newer (#3029; before that,
/// a size difference was sent before the mode was looked at, so editing a file on the right —
/// which usually changes its size — lost the edit). When ignoring the date, the right being newer
/// protects nothing, and a difference of only newer/older is not transferred.
fn should_transfer(entry: &SyncEntry, mode: SyncMode, options: SyncOptions) -> bool {
    let diff = entry.diff;
    if diff.missing {
        return true;
    }
    if diff.size_differs || entry.content == ContentVerdict::Differs {
        return match mode {
            SyncMode::Update => options.ignore_date || !diff.older,
            SyncMode::Mirror => true,
        };
    }
    if options.ignore_date {
        return false;
    }
    match mode {
        SyncMode::Update => diff.newer,
        SyncMode::Mirror => diff.newer || diff.older,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{Duration, UNIX_EPOCH};

    const REPARSE: u32 = 0x0000_0400;

    fn file(name: &str, size: u64, mtime_secs: u64) -> FileItem {
        item(name, FileType::File, size, mtime_secs, 0)
    }

    fn dir(name: &str) -> FileItem {
        item(name, FileType::Directory, 0, 100, 0)
    }

    fn item(name: &str, file_type: FileType, size: u64, mtime_secs: u64, attrs: u32) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(name),
            file_type,
            size,
            Some(UNIX_EPOCH + Duration::from_secs(mtime_secs)),
            attrs,
        )
    }

    /// The list's `path` matches the absolute path the enumeration returns
    /// (`child_for_listing_item` takes an absolute path as it is, so a form other than this would
    /// disagree with the actual derivation).
    fn under(dir: &str, mut items: Vec<FileItem>) -> Vec<FileItem> {
        for item in &mut items {
            item.path = PathBuf::from(dir).join(&item.name);
        }
        items
    }

    fn vpath(path: &str) -> VirtualPath {
        VirtualPath::from_physical(PathBuf::from(path))
    }

    fn left() -> VirtualPath {
        vpath(r"C:\src")
    }

    fn right() -> VirtualPath {
        vpath(r"D:\dst")
    }

    fn classify(source: Vec<FileItem>, target: Vec<FileItem>) -> LevelOutcome {
        classify_with(source, target, TimestampTolerance::default())
    }

    fn classify_with(
        source: Vec<FileItem>,
        target: Vec<FileItem>,
        tolerance: TimestampTolerance,
    ) -> LevelOutcome {
        classify_level(
            &left(),
            &right(),
            "",
            &under(r"C:\src", source),
            &under(r"D:\dst", target),
            NameEquivalence::IgnoreCase,
            tolerance,
            false,
        )
    }

    fn scan(source: Vec<FileItem>, target: Vec<FileItem>) -> SyncScan {
        let out = classify(source, target);
        SyncScan {
            entries: out.entries,
            skipped_links: out.skipped_links,
            ..SyncScan::default()
        }
    }

    /// A stand-in for the comparison of Windows: case-insensitive for ASCII only. The real one
    /// (`CompareStringOrdinal`) is outside this layer, and the controller's tests use it.
    fn ascii_windows(left: &OsStr, right: &OsStr) -> bool {
        left.eq_ignore_ascii_case(right)
    }

    /// [`paths_overlap`] with [`ascii_windows`].
    fn overlap(
        source: &VirtualPath,
        target: &VirtualPath,
        rule_at: impl Fn(&Path) -> FolderNameRule,
    ) -> bool {
        paths_overlap(source, target, rule_at, ascii_windows)
    }

    /// Every folder has `rule`, and its rule is known.
    fn everywhere(rule: NameEquivalence) -> impl Fn(&Path) -> FolderNameRule {
        move |_: &Path| FolderNameRule { rule, known: true }
    }

    /// An ordinary local folder everywhere, except the folders in `exact`, which distinguish case.
    fn sensitive_at(exact: &'static [&'static str]) -> impl Fn(&Path) -> FolderNameRule {
        move |dir: &Path| FolderNameRule {
            rule: if exact.iter().any(|e| Path::new(e) == dir) {
                NameEquivalence::Exact
            } else {
                NameEquivalence::IgnoreCaseAsWindows
            },
            known: true,
        }
    }

    #[test]
    fn overlapping_roots_are_detected_in_both_directions() {
        // If the source is below the destination (source C:\root\src / destination C:\root), the
        // mirror goes to delete the `src` in the destination's list as "only on the right" = the
        // sync source disappears. The reverse direction also replicates below itself.
        let outer = vpath(r"C:\root");
        let inner = vpath(r"C:\root\src");
        for case in [
            NameEquivalence::IgnoreCase,
            NameEquivalence::IgnoreCaseAsWindows,
            NameEquivalence::Exact,
        ] {
            assert!(overlap(&inner, &outer, everywhere(case)), "case={case:?}");
            assert!(overlap(&outer, &inner, everywhere(case)), "case={case:?}");
            assert!(
                overlap(&outer, &outer, everywhere(case)),
                "identical also counts as overlapping"
            );
        }
    }

    #[test]
    fn sibling_roots_do_not_overlap() {
        // A sibling whose name is merely a prefix is not misjudged as a parent and child.
        let case = NameEquivalence::IgnoreCase;
        assert!(!overlap(
            &vpath(r"C:\root"),
            &vpath(r"C:\rootx"),
            everywhere(case)
        ));
        assert!(!overlap(
            &vpath(r"C:\a\src"),
            &vpath(r"C:\b\dst"),
            everywhere(case)
        ));
    }

    #[test]
    fn drive_root_contains_its_children() {
        // Unless the trailing separator is dropped, what is below `C:\` cannot be judged as below.
        let case = everywhere(NameEquivalence::IgnoreCase);
        assert!(overlap(&vpath(r"C:\src"), &vpath(r"C:\"), &case));
        assert!(overlap(&vpath(r"C:\src\"), &vpath(r"C:\src"), &case));
        // The drive letter is the same drive in either case, whatever the rule of the folders.
        let exact = everywhere(NameEquivalence::Exact);
        assert!(overlap(&vpath(r"c:\x"), &vpath(r"C:\x\y"), exact));
    }

    #[test]
    fn overlap_follows_the_name_equivalence_rule() {
        // On an FS that distinguishes case, `SRC` and `src` are different folders. On one that does
        // not, they are the same.
        let upper = vpath(r"C:\root\SRC");
        let lower = vpath(r"C:\root\src");
        assert!(overlap(
            &upper,
            &lower,
            everywhere(NameEquivalence::IgnoreCase)
        ));
        assert!(!overlap(&upper, &lower, everywhere(NameEquivalence::Exact)));
    }

    /// `dir` and `DIR` in a case-sensitive folder are two folders, side by side (#3397). Comparing
    /// the whole paths by the rule of the whole FS refused them.
    #[test]
    fn overlap_keeps_case_variants_apart_in_a_case_sensitive_folder() {
        let rule = sensitive_at(&[r"C:\cs"]);
        assert!(!overlap(&vpath(r"C:\cs\dir"), &vpath(r"C:\cs\DIR"), &rule));
        assert!(!overlap(
            &vpath(r"C:\cs\DIR\sub"),
            &vpath(r"C:\cs\dir"),
            &rule
        ));
    }

    /// The same folder under another spelling is still refused: above the case-sensitive folder
    /// the names fold (#3397). Comparing every part as spelled would let it through.
    #[test]
    fn overlap_still_catches_another_spelling_above_a_case_sensitive_folder() {
        let rule = sensitive_at(&[r"C:\cs"]);
        assert!(overlap(
            &vpath(r"C:\cs\dir"),
            &vpath(r"C:\CS\dir\sub"),
            &rule
        ));
        assert!(overlap(
            &vpath(r"C:\Work\cs\dir"),
            &vpath(r"C:\work\cs\dir"),
            &rule
        ));
    }

    /// Each part follows its own folder: below a case-sensitive folder an ordinary one folds again.
    /// Comparing every part by the rule of the first folder that differs would miss it.
    #[test]
    fn overlap_uses_the_rule_of_each_level() {
        let rule = sensitive_at(&[r"C:\cs"]);
        assert!(overlap(
            &vpath(r"C:\cs\dir\a"),
            &vpath(r"C:\cs\dir\A\sub"),
            &rule
        ));
    }

    /// In an ordinary folder the comparison of Windows decides alone (#3391 / #3397), in both
    /// directions: `K` U+212A and `k` share a lowercase form and still coexist, and the final sigma
    /// is one name to Windows although lowercasing keeps it apart. The key gets both wrong, whether
    /// it replaces the comparison or gates it. The real comparison is in the controller's tests.
    #[test]
    fn overlap_lets_windows_decide_in_an_ordinary_folder() {
        let kelvin = "C:\\w\\\u{212A}";
        let upper_sigma = "\u{39F}\u{394}\u{39F}\u{3A3}";
        let lower_sigma = "\u{3BF}\u{3B4}\u{3BF}\u{3C3}";
        let windows = |l: &OsStr, r: &OsStr| {
            l.eq_ignore_ascii_case(r)
                || (l == OsStr::new(upper_sigma) && r == OsStr::new(lower_sigma))
        };
        let rule = everywhere(NameEquivalence::IgnoreCaseAsWindows);
        assert!(!paths_overlap(
            &vpath(kelvin),
            &vpath(r"C:\w\k"),
            &rule,
            windows
        ));
        assert!(paths_overlap(
            &vpath(&format!(r"C:\w\{upper_sigma}")),
            &vpath(&format!(r"C:\w\{lower_sigma}\sub")),
            &rule,
            windows
        ));
    }

    /// Where the rule cannot be read (a network share), two names that share a lowercase form
    /// still count as one: a server may take them for one name, and the mirror would then delete
    /// the sync source (the owner's decision for #3397). Case variants keep folding as before.
    #[test]
    fn overlap_folds_by_the_key_where_the_rule_is_unknown() {
        let rule = |_: &Path| FolderNameRule {
            rule: NameEquivalence::IgnoreCaseAsWindows,
            known: false,
        };
        assert!(overlap(
            &vpath("\\\\nas\\x\\\u{212A}\\sub"),
            &vpath(r"\\nas\x\k"),
            rule
        ));
        assert!(overlap(
            &vpath(r"\\nas\x\dir"),
            &vpath(r"\\NAS\X\DIR\sub"),
            rule
        ));
        assert!(!overlap(&vpath(r"\\nas\x\a"), &vpath(r"\\nas\x\b"), rule));
    }

    /// The server and the share are compared apart (PR#3439 review): Windows takes `\\nas/share`
    /// for `\\nas\share`, and a nested pair spelled with mixed separators must still be refused.
    /// The verbatim forms name the same drive and share too.
    #[test]
    fn overlap_compares_the_parts_of_a_unc_prefix() {
        let rule = everywhere(NameEquivalence::IgnoreCaseAsWindows);
        assert!(overlap(
            &vpath(r"\\nas/share\parent\child"),
            &vpath(r"\\nas\share\parent"),
            &rule
        ));
        assert!(overlap(
            &vpath(r"\\NAS\Share\parent"),
            &vpath(r"\\nas/share\parent\child"),
            &rule
        ));
        assert!(overlap(
            &vpath(r"\\?\UNC\nas\share\parent\child"),
            &vpath(r"\\nas\share\parent"),
            &rule
        ));
        assert!(overlap(&vpath(r"\\?\C:\x\y"), &vpath(r"c:\x"), &rule));
        // The control: another share or another server on the same spelling is another place.
        assert!(!overlap(
            &vpath(r"\\nas/other\parent\child"),
            &vpath(r"\\nas\share\parent"),
            &rule
        ));
        assert!(!overlap(
            &vpath(r"\\nas2\share\parent\child"),
            &vpath(r"\\nas\share\parent"),
            &rule
        ));
    }

    /// The rule is asked only for the folder where the spellings first differ, so the usual
    /// question costs one query (each one opens a folder on the UI thread).
    #[test]
    fn overlap_asks_the_rule_only_where_spellings_differ() {
        let asked = std::cell::RefCell::new(Vec::new());
        let rule = |dir: &Path| {
            asked.borrow_mut().push(dir.to_path_buf());
            FolderNameRule {
                rule: NameEquivalence::IgnoreCaseAsWindows,
                known: true,
            }
        };
        assert!(!overlap(
            &vpath(r"C:\root\deep\a"),
            &vpath(r"C:\root\deep\b"),
            rule
        ));
        assert_eq!(*asked.borrow(), vec![PathBuf::from(r"C:\root\deep")]);
    }

    fn relatives(plan: &SyncPlan) -> (Vec<&str>, Vec<&str>) {
        (
            plan.copies.iter().map(|c| c.relative.as_str()).collect(),
            plan.deletes.iter().map(|d| d.relative.as_str()).collect(),
        )
    }

    #[test]
    fn identical_items_produce_no_entry() {
        // An item with no difference is not shown in the preview (preview = what is going to
        // happen).
        let out = classify(vec![file("a.txt", 10, 100)], vec![file("a.txt", 10, 100)]);
        assert!(out.entries.is_empty());
        assert!(out.descend.is_empty());
    }

    #[test]
    fn missing_and_newer_items_become_entries() {
        let out = classify(
            vec![file("new.txt", 10, 100), file("upd.txt", 10, 300)],
            vec![file("upd.txt", 10, 100)],
        );
        assert_eq!(out.entries.len(), 2);
        assert!(out.entries[0].diff.missing);
        assert!(out.entries[0].target.is_none());
        assert!(out.entries[1].diff.newer);
        assert_eq!(
            out.entries[1].target,
            Some(VirtualPath::from_physical(PathBuf::from(r"D:\dst\upd.txt")))
        );
    }

    #[test]
    fn common_directories_are_descended_instead_of_transferred() {
        // A directory present on both sides is not carried whole, and its content is compared.
        let out = classify(vec![dir("sub")], vec![dir("sub")]);
        assert!(out.entries.is_empty());
        assert_eq!(
            out.descend,
            vec![(
                VirtualPath::from_physical(PathBuf::from(r"C:\src\sub")),
                VirtualPath::from_physical(PathBuf::from(r"D:\dst\sub")),
                "sub".to_string()
            )]
        );
    }

    #[test]
    fn one_sided_directories_are_transferred_whole() {
        // A directory present on only one side is not descended into and is handled as one item.
        let out = classify(vec![dir("only-left")], vec![dir("only-right")]);
        assert!(out.descend.is_empty());
        assert_eq!(out.entries.len(), 2);
        assert!(out.entries[0].is_dir && out.entries[0].diff.missing);
        assert_eq!(out.entries[1].relative, "only-right");
        assert!(out.entries[1].source.is_none());
    }

    #[test]
    fn descend_uses_the_actual_name_on_the_target_side() {
        // Even when case-insensitive, the place to descend to is the right's actual spelling.
        // Building it with the left's spelling gives a path that does not exist.
        let out = classify(vec![dir("Sub")], vec![dir("SUB")]);
        assert_eq!(
            out.descend[0].1,
            VirtualPath::from_physical(PathBuf::from(r"D:\dst\SUB"))
        );
    }

    #[test]
    fn relative_paths_accumulate_with_slash() {
        let out = classify_level(
            &VirtualPath::from_physical(PathBuf::from(r"C:\src\a")),
            &VirtualPath::from_physical(PathBuf::from(r"D:\dst\a")),
            "a",
            &under(r"C:\src\a", vec![file("b.txt", 1, 100)]),
            &[],
            NameEquivalence::IgnoreCase,
            TimestampTolerance::default(),
            false,
        );
        assert_eq!(out.entries[0].relative, "a/b.txt");
    }

    #[test]
    fn kind_mismatch_splits_into_delete_and_copy() {
        // The left is a file and the right is a directory of the same name. The mirror deletes the
        // right and then places the left.
        let scan = scan(vec![file("data", 10, 100)], vec![dir("data")]);
        assert_eq!(scan.entries.len(), 2);
        let plan = SyncPlan::from_scan(&scan, SyncMode::Mirror);
        assert_eq!(relatives(&plan), (vec!["data"], vec!["data"]));
        // A directory of the same name is not "a counterpart of the same kind", so it is not an
        // overwrite.
        assert!(!plan.copies[0].overwrite);
    }

    #[test]
    fn reparse_points_are_skipped_on_both_sides() {
        let out = classify(
            vec![
                item("junction", FileType::Directory, 0, 100, REPARSE),
                file("a.txt", 10, 100),
            ],
            vec![item("link", FileType::File, 0, 100, REPARSE)],
        );
        assert_eq!(out.skipped_links, 2);
        assert_eq!(out.entries.len(), 1);
        assert_eq!(out.entries[0].relative, "a.txt");
    }

    /// Does not descend into a right-hand junction paired with a real directory on the left, and
    /// does not show it as a difference either (#2732).
    ///
    /// The count is counted only once by the right-side loop. Condition to fail: the branch for
    /// directories on both sides does not look at the right's reparse (`descend` becomes 1) / that
    /// branch also adds `skipped_links` (it becomes 2).
    #[test]
    fn a_junction_on_the_target_side_is_not_descended() {
        let out = classify(
            vec![dir("sub")],
            vec![item("sub", FileType::Directory, 0, 100, REPARSE)],
        );
        assert!(out.descend.is_empty(), "{:?}", out.descend);
        assert!(out.entries.is_empty(), "{:?}", out.entries);
        assert_eq!(out.skipped_links, 1);

        // The reverse direction (left is a junction and right is a real directory) is also not
        // descended into, and the right's real entity is not made "only on the right" (not deleted
        // by the mirror).
        let reversed = classify(
            vec![item("sub", FileType::Directory, 0, 100, REPARSE)],
            vec![dir("sub")],
        );
        assert!(reversed.descend.is_empty(), "{:?}", reversed.descend);
        assert!(reversed.entries.is_empty(), "{:?}", reversed.entries);
        assert_eq!(reversed.skipped_links, 1);

        // Contrast: if the right is a real directory, it is descended into.
        let plain = classify(vec![dir("sub")], vec![dir("sub")]);
        assert_eq!(plain.descend.len(), 1);
        assert_eq!(plain.skipped_links, 0);
    }

    /// A dedup file (reparse but its content can be read transparently).
    fn dedup_file(name: &str, size: u64) -> FileItem {
        item(name, FileType::File, size, 100, REPARSE | 0x20).with_reparse_tag(0x8000_0013)
    }

    /// A dedup file only on the left becomes a copy target and is not counted in the skip count
    /// (#2402).
    ///
    /// Condition to fail: return the source-side judgment to `is_reparse_point()`.
    #[test]
    fn a_dedup_file_only_on_the_left_is_a_copy_entry() {
        let out = classify(vec![dedup_file("d.bin", 10)], vec![]);
        assert_eq!(out.skipped_links, 0);
        assert_eq!(out.entries.len(), 1);
        assert_eq!(out.entries[0].relative, "d.bin");
        assert!(out.entries[0].source.is_some());
        assert!(out.entries[0].diff.missing);
    }

    /// A dedup file only on the right becomes a "right-only" item and is not counted in the skip
    /// count (#2402).
    ///
    /// Condition to fail: return the target-side judgment to `is_reparse_point()`.
    #[test]
    fn a_dedup_file_only_on_the_right_is_a_right_only_entry() {
        let out = classify(vec![], vec![dedup_file("d.bin", 10)]);
        assert_eq!(out.skipped_links, 0);
        assert_eq!(out.entries.len(), 1);
        assert_eq!(out.entries[0].relative, "d.bin");
        assert!(out.entries[0].source.is_none());
    }

    /// A tag that cannot be read (AppExecLink) is counted in the skip count on both sides as before
    /// (#2402).
    #[test]
    fn an_app_exec_link_is_still_skipped_on_both_sides() {
        let app_exec = |name: &str| {
            item(name, FileType::Symlink, 0, 100, REPARSE | 0x20).with_reparse_tag(0x8000_001B)
        };
        let out = classify(vec![app_exec("a.exe")], vec![app_exec("b.exe")]);
        assert_eq!(out.skipped_links, 2);
        assert!(out.entries.is_empty());
    }

    #[test]
    fn parent_dir_is_never_synced() {
        let parent = item("..", FileType::ParentDir, 0, 100, 0);
        let out = classify(vec![parent.clone()], vec![parent]);
        assert!(out.entries.is_empty());
        assert!(out.descend.is_empty());
    }

    /// The tolerance passes straight through `classify_level` and reaches the index (#1485).
    ///
    /// Sync goes through **the same index** as the comparison mark, so even with wiring where the
    /// setting reaches only one side, the tests of `folder_compare` stay green — here we check that
    /// the value received changes the judgment.
    #[test]
    fn the_tolerance_reaches_the_index_through_classify_level() {
        let source = vec![file("a.txt", 10, 101)];
        let target = vec![file("a.txt", 10, 100)];

        // With the default (2 seconds), a 1-second difference is not a difference.
        assert!(
            classify(source.clone(), target.clone()).entries.is_empty(),
            "a 1-second difference became a difference with the default tolerance"
        );
        // If made strict, the same 1-second difference becomes "newer".
        let strict = classify_with(source, target, TimestampTolerance::STRICT);
        assert_eq!(strict.entries.len(), 1);
        assert!(strict.entries[0].diff.newer);
    }

    #[test]
    fn update_mode_copies_missing_newer_and_size_differences() {
        let scan = scan(
            vec![
                file("new.txt", 10, 100),
                file("newer.txt", 10, 300),
                file("resized.txt", 20, 100),
                file("same.txt", 10, 100),
            ],
            vec![
                file("newer.txt", 10, 100),
                file("resized.txt", 10, 100),
                file("same.txt", 10, 100),
            ],
        );
        let plan = SyncPlan::from_scan(&scan, SyncMode::Update);
        assert_eq!(
            relatives(&plan),
            (vec!["new.txt", "newer.txt", "resized.txt"], vec![])
        );
        assert!(!plan.copies[0].overwrite);
        assert!(plan.copies[1].overwrite);
    }

    #[test]
    fn update_mode_keeps_the_newer_copy_on_the_target_side() {
        // The right is newer and the same size. Update protects the right's change, so it does not
        // touch it.
        let scan = scan(vec![file("a.txt", 10, 100)], vec![file("a.txt", 10, 300)]);
        assert!(scan.entries[0].diff.older);
        assert!(SyncPlan::from_scan(&scan, SyncMode::Update).is_empty());
    }

    #[test]
    fn mirror_mode_overwrites_the_newer_copy_on_the_target_side() {
        // Even with the same scan result, the mirror overwrites it in order to make the right a
        // replica of the left.
        let scan = scan(vec![file("a.txt", 10, 100)], vec![file("a.txt", 10, 300)]);
        let plan = SyncPlan::from_scan(&scan, SyncMode::Mirror);
        assert_eq!(relatives(&plan), (vec!["a.txt"], vec![]));
        assert!(plan.copies[0].overwrite);
    }

    /// The right was edited after the last sync: it is newer, and the edit changed its size (#3029).
    fn newer_and_resized_target() -> SyncScan {
        let scan = scan(vec![file("a.txt", 10, 100)], vec![file("a.txt", 20, 300)]);
        assert!(scan.entries[0].diff.size_differs);
        assert!(scan.entries[0].diff.older);
        scan
    }

    #[test]
    fn update_mode_keeps_a_newer_target_even_when_sizes_differ() {
        let scan = newer_and_resized_target();
        assert!(SyncPlan::from_scan(&scan, SyncMode::Update).is_empty());
    }

    #[test]
    fn mirror_mode_overwrites_a_newer_target_even_when_sizes_differ() {
        let scan = newer_and_resized_target();
        let plan = SyncPlan::from_scan(&scan, SyncMode::Mirror);
        assert_eq!(relatives(&plan), (vec!["a.txt"], vec![]));
        assert!(plan.copies[0].overwrite);
    }

    #[test]
    fn ignore_date_still_sends_size_differences_when_the_target_is_newer() {
        // With the date ignored, "the right is newer" is not a reason to keep it; the size is.
        let scan = newer_and_resized_target();
        let options = SyncOptions {
            ignore_date: true,
            ..SyncOptions::default()
        };
        for mode in [SyncMode::Update, SyncMode::Mirror] {
            let plan = build(&scan, mode, options, &SyncOverrides::default());
            assert_eq!(relatives(&plan), (vec!["a.txt"], vec![]), "{mode:?}");
        }
    }

    #[test]
    fn mirror_mode_deletes_target_only_items() {
        let scan = scan(vec![file("a.txt", 10, 100)], vec![file("gone.txt", 5, 100)]);
        let plan = SyncPlan::from_scan(&scan, SyncMode::Mirror);
        assert_eq!(relatives(&plan), (vec!["a.txt"], vec!["gone.txt"]));
        assert_eq!(
            plan.deletes[0].target,
            VirtualPath::from_physical(PathBuf::from(r"D:\dst\gone.txt"))
        );
    }

    #[test]
    fn update_mode_never_deletes() {
        let scan = scan(vec![], vec![file("gone.txt", 5, 100), dir("gone-dir")]);
        assert_eq!(scan.entries.len(), 2);
        assert!(SyncPlan::from_scan(&scan, SyncMode::Update).is_empty());
    }

    #[test]
    fn copy_destination_is_the_target_side_parent() {
        let scan = scan(vec![file("a.txt", 10, 100)], vec![]);
        let plan = SyncPlan::from_scan(&scan, SyncMode::Update);
        assert_eq!(
            plan.copies[0].source,
            left().join("a.txt").expect("a place that has children")
        );
        assert_eq!(plan.copies[0].dest_dir, right());
    }

    #[test]
    fn totals_count_both_sides_of_the_plan() {
        let scan = scan(vec![file("a.txt", 10, 100)], vec![file("gone.txt", 5, 100)]);
        assert_eq!(SyncPlan::from_scan(&scan, SyncMode::Mirror).total(), 2);
        assert_eq!(SyncPlan::from_scan(&scan, SyncMode::Update).total(), 1);
        assert!(SyncPlan::default().is_empty());
    }

    #[test]
    fn default_mode_is_the_one_without_deletions() {
        // Do not make a mode involving deletion the default (do not make an operation that cannot
        // be taken back the initial value).
        assert_eq!(SyncMode::default(), SyncMode::Update);
    }

    #[test]
    fn plan_remembers_the_mode_it_was_built_with() {
        // The caller reads it to make "the mode last chosen" the initial value for next time.
        let scan = scan(vec![file("a.txt", 10, 100)], vec![]);
        assert_eq!(
            SyncPlan::from_scan(&scan, SyncMode::Mirror).mode,
            SyncMode::Mirror
        );
        assert_eq!(
            SyncPlan::from_scan(&scan, SyncMode::Update).mode,
            SyncMode::Update
        );
    }

    // ---- #1383: options, content comparison, per-row overrides ----

    /// Scans with content comparison (`compare_content = true`).
    fn content_scan(source: Vec<FileItem>, target: Vec<FileItem>) -> SyncScan {
        let out = classify_level(
            &left(),
            &right(),
            "",
            &under(r"C:\src", source),
            &under(r"D:\dst", target),
            NameEquivalence::IgnoreCase,
            TimestampTolerance::default(),
            true,
        );
        SyncScan {
            entries: out.entries,
            ..SyncScan::default()
        }
    }

    fn result_of(equal: &[&str], unreadable: &[&str]) -> ContentCompareResult {
        let path = |n: &&str| PathBuf::from(format!(r"C:\src\{n}"));
        ContentCompareResult {
            equal: equal.iter().map(path).collect(),
            unreadable: unreadable.iter().map(path).collect(),
        }
    }

    fn build(scan: &SyncScan, mode: SyncMode, options: SyncOptions, o: &SyncOverrides) -> SyncPlan {
        SyncPlan::build(scan, mode, options, o)
    }

    fn entry<'a>(scan: &'a SyncScan, relative: &str, on_left: bool) -> &'a SyncEntry {
        scan.entries
            .iter()
            .find(|e| e.relative == relative && e.source.is_some() == on_left)
            .expect("the row exists")
    }

    #[test]
    fn ignore_date_drops_time_only_differences_in_both_modes() {
        let scan = scan(
            vec![
                file("newer.txt", 10, 300),
                file("older.txt", 10, 100),
                file("resized.txt", 20, 100),
            ],
            vec![
                file("newer.txt", 10, 100),
                file("older.txt", 10, 300),
                file("resized.txt", 10, 100),
            ],
        );
        let options = SyncOptions {
            ignore_date: true,
            ..SyncOptions::default()
        };
        for mode in [SyncMode::Update, SyncMode::Mirror] {
            let plan = build(&scan, mode, options, &SyncOverrides::default());
            assert_eq!(relatives(&plan), (vec!["resized.txt"], vec![]), "{mode:?}");
        }
        // Unless ignored, newer is copied (contrast).
        let plain = build(
            &scan,
            SyncMode::Update,
            SyncOptions::default(),
            &SyncOverrides::default(),
        );
        assert_eq!(relatives(&plain).0, vec!["newer.txt", "resized.txt"]);
    }

    #[test]
    fn content_mode_emits_same_size_pairs_even_when_dates_match() {
        let same = || (vec![file("a.txt", 10, 100)], vec![file("a.txt", 10, 100)]);
        let (s, t) = same();
        assert!(classify(s, t).entries.is_empty());
        let (s, t) = same();
        let with = content_scan(s, t);
        assert_eq!(with.entries.len(), 1);
        assert!(with.entries[0].diff.is_identical());
        // A directory is still treated as descended into even in content comparison (not made a
        // row).
        assert!(
            content_scan(vec![dir("d")], vec![dir("d")])
                .entries
                .is_empty()
        );
    }

    #[test]
    fn resolve_content_removes_equal_rows_and_marks_the_rest() {
        let mut scan = content_scan(
            vec![file("eq.txt", 10, 100), file("diff.txt", 10, 100)],
            vec![file("eq.txt", 10, 100), file("diff.txt", 10, 100)],
        );
        assert_eq!(content_pairs(&scan).len(), 2);
        resolve_content(&mut scan, &result_of(&["eq.txt"], &[]));
        assert!(scan.compared_content);
        assert_eq!(scan.entries.len(), 1);
        assert_eq!(scan.entries[0].relative, "diff.txt");
        assert_eq!(scan.entries[0].content, ContentVerdict::Differs);
        assert_eq!(scan.entries[0].reason(), RowReason::ContentDiffers);
    }

    #[test]
    fn resolve_content_does_not_treat_unreadable_as_different() {
        let mut scan = content_scan(
            vec![file("same.txt", 10, 100), file("newer.txt", 10, 300)],
            vec![file("same.txt", 10, 100), file("newer.txt", 10, 100)],
        );
        resolve_content(&mut scan, &result_of(&[], &["same.txt", "newer.txt"]));
        assert_eq!(scan.unreadable_files, 2);
        assert_eq!(scan.entries.len(), 1);
        assert_eq!(scan.entries[0].relative, "newer.txt");
        assert_eq!(scan.entries[0].content, ContentVerdict::NotCompared);
    }

    #[test]
    fn content_differs_respects_update_mode_protection_of_newer_target() {
        // The content differs, and the right is newer.
        let mut scan = content_scan(vec![file("a.txt", 10, 100)], vec![file("a.txt", 10, 300)]);
        resolve_content(&mut scan, &ContentCompareResult::default());
        let none = SyncOverrides::default();
        let plain = SyncOptions::default();
        assert!(build(&scan, SyncMode::Update, plain, &none).is_empty());
        assert_eq!(
            relatives(&build(&scan, SyncMode::Mirror, plain, &none)).0,
            vec!["a.txt"]
        );
        let ignore = SyncOptions {
            ignore_date: true,
            ..plain
        };
        assert_eq!(
            relatives(&build(&scan, SyncMode::Update, ignore, &none)).0,
            vec!["a.txt"]
        );
    }

    #[test]
    fn reverse_choice_copies_target_into_source_parent() {
        let scan = scan(vec![file("a.txt", 10, 100)], vec![file("a.txt", 20, 100)]);
        let mut o = SyncOverrides::default();
        o.set(&scan.entries[0], SyncChoice::Reverse);
        let plan = build(&scan, SyncMode::Update, SyncOptions::default(), &o);
        assert_eq!(plan.copies.len(), 1);
        let c = &plan.copies[0];
        assert_eq!(c.direction, SyncDirection::ToSource);
        assert_eq!(c.source, vpath(r"D:\dst\a.txt"));
        assert_eq!(c.dest_dir, left());
        assert!(c.overwrite);
        assert_eq!(c.size, 20);
    }

    #[test]
    fn reverse_on_target_only_copies_instead_of_deleting_even_in_update() {
        let scan = scan(vec![], vec![file("r.txt", 5, 100)]);
        let mut o = SyncOverrides::default();
        o.set(&scan.entries[0], SyncChoice::Reverse);
        for mode in [SyncMode::Update, SyncMode::Mirror] {
            let plan = build(&scan, mode, SyncOptions::default(), &o);
            assert!(plan.deletes.is_empty(), "{mode:?}");
            assert_eq!(plan.copies.len(), 1, "{mode:?}");
            assert_eq!(plan.copies[0].direction, SyncDirection::ToSource);
            assert!(!plan.copies[0].overwrite);
            assert_eq!(plan.copies[0].dest_dir, left());
            assert_eq!(plan.copies[0].size, 5);
        }
    }

    #[test]
    fn reverse_is_ignored_for_source_only_and_kind_mismatch() {
        let only_left = scan(vec![file("l.txt", 1, 100)], vec![]);
        let mismatch = scan(vec![file("data", 10, 100)], vec![dir("data")]);
        for scan in [&only_left, &mismatch] {
            let mut o = SyncOverrides::default();
            for e in &scan.entries {
                assert!(!e.can_reverse());
                o.set(e, SyncChoice::Reverse);
            }
            for mode in [SyncMode::Update, SyncMode::Mirror] {
                let with = build(scan, mode, SyncOptions::default(), &o);
                let without = build(
                    scan,
                    mode,
                    SyncOptions::default(),
                    &SyncOverrides::default(),
                );
                assert_eq!(with, without, "{mode:?}");
            }
        }
    }

    #[test]
    fn forward_on_target_only_deletes_even_in_update() {
        let scan = scan(vec![], vec![file("r.txt", 5, 100)]);
        let mut o = SyncOverrides::default();
        o.set(&scan.entries[0], SyncChoice::Forward);
        let plan = build(&scan, SyncMode::Update, SyncOptions::default(), &o);
        assert_eq!(relatives(&plan), (vec![], vec!["r.txt"]));
    }

    #[test]
    fn skip_choice_removes_the_row_from_the_plan() {
        let scan = scan(
            vec![file("a.txt", 10, 100), file("b.txt", 10, 100)],
            vec![file("gone.txt", 5, 100)],
        );
        let mut o = SyncOverrides::default();
        for e in &scan.entries {
            if e.relative == "a.txt" || e.relative == "gone.txt" {
                o.set(e, SyncChoice::Skip);
            }
        }
        let plan = build(&scan, SyncMode::Mirror, SyncOptions::default(), &o);
        assert_eq!(relatives(&plan), (vec!["b.txt"], vec![]));
        o.clear(entry(&scan, "a.txt", true));
        assert!(!o.is_empty());
        let plan = build(&scan, SyncMode::Mirror, SyncOptions::default(), &o);
        assert_eq!(relatives(&plan), (vec!["a.txt", "b.txt"], vec![]));
    }

    #[test]
    fn overrides_survive_mode_switch() {
        let scan = scan(vec![file("a.txt", 10, 100)], vec![file("r.txt", 5, 100)]);
        let mut o = SyncOverrides::default();
        o.set(entry(&scan, "a.txt", true), SyncChoice::Skip);
        o.set(entry(&scan, "r.txt", false), SyncChoice::Reverse);
        for mode in [SyncMode::Update, SyncMode::Mirror] {
            let plan = build(&scan, mode, SyncOptions::default(), &o);
            assert_eq!(relatives(&plan), (vec!["r.txt"], vec![]), "{mode:?}");
        }
    }

    #[test]
    fn kind_mismatch_is_flagged_on_both_rows() {
        let plain = scan(vec![file("x", 1, 100)], vec![file("y", 1, 100)]);
        assert!(plain.entries.iter().all(|e| !e.kind_mismatch));
        let scan = scan(vec![file("data", 10, 100)], vec![dir("data")]);
        assert_eq!(scan.entries.len(), 2);
        assert!(entry(&scan, "data", true).kind_mismatch);
        assert!(entry(&scan, "data", false).kind_mismatch);
    }

    /// A right-hand link paired with a real entity on the left is used for neither <- nor content
    /// comparison (#1383).
    ///
    /// A right-only link is excluded by `skipped_links`, but a right-hand link that was paired
    /// remains as a counterpart. Condition to fail: `target_is_link` is not set / `can_reverse` and
    /// the content comparison candidates do not look at it.
    #[test]
    fn a_link_on_the_target_side_is_neither_reversible_nor_compared() {
        let out = classify_level(
            &left(),
            &right(),
            "",
            &under(r"C:\src", vec![file("a.txt", 10, 100)]),
            &under(
                r"D:\dst",
                vec![item("a.txt", FileType::File, 10, 100, REPARSE)],
            ),
            NameEquivalence::IgnoreCase,
            TimestampTolerance::default(),
            true,
        );
        assert_eq!(out.entries.len(), 1);
        let row = &out.entries[0];
        assert!(row.target_is_link);
        assert!(!row.can_reverse());
        let scan = SyncScan {
            entries: out.entries,
            ..SyncScan::default()
        };
        assert!(content_pairs(&scan).is_empty());

        // Contrast: if the right is a real entity, both <- and content comparison are possible.
        let plain = classify_level(
            &left(),
            &right(),
            "",
            &under(r"C:\src", vec![file("a.txt", 10, 100)]),
            &under(r"D:\dst", vec![file("a.txt", 10, 100)]),
            NameEquivalence::IgnoreCase,
            TimestampTolerance::default(),
            true,
        );
        assert!(plain.entries[0].can_reverse());
        assert_eq!(
            content_pairs(&SyncScan {
                entries: plain.entries,
                ..SyncScan::default()
            })
            .len(),
            1
        );
    }

    // ---- #3072: rows whose right side cannot go to the Recycle Bin ----

    /// A scan with one right-only row (`gone.txt`), marked untrashable or not.
    fn target_only_scan(untrashable: bool) -> SyncScan {
        let mut scan = scan(vec![], vec![file("gone.txt", 10, 100)]);
        assert_eq!(scan.entries.len(), 1);
        scan.entries[0].target_untrashable = untrashable;
        scan
    }

    /// Fails when: a right-only row that the Recycle Bin cannot take still becomes a deletion in
    /// the mirror default or under a Forward override (including in update mode), or the
    /// trashable control stops being a deletion.
    #[test]
    fn an_untrashable_target_only_row_is_kept_not_deleted() {
        let kept = target_only_scan(true);
        let row = &kept.entries[0];
        let none = SyncOverrides::default();
        assert_eq!(
            row_action(row, SyncMode::Mirror, SyncOptions::default(), &none),
            RowAction::KeepUntrashable
        );
        for mode in [SyncMode::Mirror, SyncMode::Update] {
            let mut forward = SyncOverrides::default();
            forward.set(row, SyncChoice::Forward);
            assert_eq!(
                row_action(row, mode, SyncOptions::default(), &forward),
                RowAction::KeepUntrashable,
                "{mode:?}"
            );
        }
        let plan = SyncPlan::from_scan(&kept, SyncMode::Mirror);
        assert!(plan.deletes.is_empty());
        assert_eq!(plan.kept_untrashable, 1);
        assert!(plan.is_empty(), "a kept row is not executed");

        // Control: the same row that the Recycle Bin can take is deleted.
        let ok = target_only_scan(false);
        assert_eq!(
            row_action(
                &ok.entries[0],
                SyncMode::Mirror,
                SyncOptions::default(),
                &none
            ),
            RowAction::Delete
        );
        let plan = SyncPlan::from_scan(&ok, SyncMode::Mirror);
        assert_eq!(plan.deletes.len(), 1);
        assert_eq!(plan.kept_untrashable, 0);
    }

    /// Fails when: in a kind mismatch whose right item is kept, the left item is still planned as a
    /// copy (it would collide with the kept item at execution time, which the preview never
    /// showed), or update mode, which never deletes, stops copying it as before.
    #[test]
    fn a_kind_mismatch_with_a_kept_right_item_keeps_the_left_copy_too() {
        let mut kept = scan(vec![file("data", 10, 100)], vec![dir("data")]);
        assert_eq!(kept.entries.len(), 2);
        // The scan job marks both rows (`SyncScanJob::walk`).
        for entry in &mut kept.entries {
            entry.target_untrashable = true;
        }
        let plan = SyncPlan::from_scan(&kept, SyncMode::Mirror);
        assert!(plan.deletes.is_empty());
        assert!(
            plan.copies.is_empty(),
            "the left copy is kept with the right item"
        );
        assert_eq!(plan.kept_untrashable, 2);
        let left = kept.entries.iter().find(|e| e.source.is_some()).unwrap();
        let mut forward = SyncOverrides::default();
        forward.set(left, SyncChoice::Forward);
        assert_eq!(
            row_action(left, SyncMode::Mirror, SyncOptions::default(), &forward),
            RowAction::KeepUntrashable
        );

        let update = SyncPlan::from_scan(&kept, SyncMode::Update);
        assert_eq!(update.copies.len(), 1, "update is as before");
        assert_eq!(update.kept_untrashable, 0);
    }

    /// Fails when: a mirror overwrite whose right counterpart cannot go to the Recycle Bin is still
    /// planned as a copy (the replaced version could not be set aside), under the default or a
    /// Forward override, or update mode, which sets nothing aside, stops overwriting it as before.
    #[test]
    fn mirror_keeps_an_overwrite_whose_target_cannot_go_to_the_trash() {
        let mut kept = scan(vec![file("a.txt", 10, 200)], vec![file("a.txt", 10, 100)]);
        assert_eq!(kept.entries.len(), 1);
        kept.entries[0].target_untrashable = true;
        let row = &kept.entries[0];
        let none = SyncOverrides::default();
        let mut forward = SyncOverrides::default();
        forward.set(row, SyncChoice::Forward);
        for overrides in [&none, &forward] {
            assert_eq!(
                row_action(row, SyncMode::Mirror, SyncOptions::default(), overrides),
                RowAction::KeepUntrashable
            );
            assert_eq!(
                row_action(row, SyncMode::Update, SyncOptions::default(), overrides),
                RowAction::Copy {
                    direction: SyncDirection::ToTarget,
                    overwrite: true
                }
            );
        }
        let plan = SyncPlan::from_scan(&kept, SyncMode::Mirror);
        assert!(plan.copies.is_empty());
        assert!(plan.set_asides.is_empty());
        assert_eq!(plan.kept_untrashable, 1);
    }

    /// Fails when: the mirror plan sets aside anything other than the right paths its overwrites
    /// replace (a new copy, or a row the user reversed), or update mode sets anything aside.
    #[test]
    fn mirror_plan_sets_aside_only_the_targets_it_overwrites() {
        let scan = scan(
            vec![
                file("over.txt", 10, 200),
                file("new.txt", 10, 100),
                file("rev.txt", 10, 200),
            ],
            vec![file("over.txt", 10, 100), file("rev.txt", 10, 100)],
        );
        let rev = scan
            .entries
            .iter()
            .find(|e| e.relative == "rev.txt")
            .unwrap();
        let mut overrides = SyncOverrides::default();
        overrides.set(rev, SyncChoice::Reverse);
        let plan = build(&scan, SyncMode::Mirror, SyncOptions::default(), &overrides);
        assert_eq!(plan.copies.len(), 3);
        let asides: Vec<&str> = plan
            .set_asides
            .iter()
            .map(|d| d.relative.as_str())
            .collect();
        assert_eq!(asides, vec!["over.txt"]);
        assert_eq!(
            plan.set_asides[0].target,
            scan.entries
                .iter()
                .find(|e| e.relative == "over.txt")
                .unwrap()
                .target
                .clone()
                .unwrap()
        );

        let update = build(&scan, SyncMode::Update, SyncOptions::default(), &overrides);
        assert!(update.set_asides.is_empty());
    }

    /// Fails when: marking a row untrashable also blocks copying it back to the left.
    #[test]
    fn an_untrashable_row_can_still_be_copied_back() {
        let kept = target_only_scan(true);
        let row = &kept.entries[0];
        let mut reverse = SyncOverrides::default();
        reverse.set(row, SyncChoice::Reverse);
        assert!(matches!(
            row_action(row, SyncMode::Mirror, SyncOptions::default(), &reverse),
            RowAction::Copy {
                direction: SyncDirection::ToSource,
                ..
            }
        ));
    }
}
