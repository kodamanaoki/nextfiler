use super::file_op;
use crate::application::file_hash::{FileHashEntry, HashAlgorithm, HashTarget, hash_stream};
use crate::application::file_signature::SignatureVerifier;
use crate::application::folder_size::{FolderSizeEntry, FolderSizeTarget, FolderSizeTotals};
use crate::application::unique_name::{
    name_exists, resolve_duplicate_name, resolve_duplicate_names, resolve_series_duplicate_names,
    resolve_unique_name,
};
use crate::domain::FileSystem;
use crate::domain::archive_format::CompressOptions;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    ByteProgressScope, DeleteOutcome, EmptyDirRemoval, FileTimestamps, ProgressInfo, ResourceKey,
    TransferSource, TrashedItem, is_same_filesystem, resource_key_of,
};
use crate::domain::job_ui::{
    ConflictInfo, ConflictResolution, ConflictResolver, ConflictSide, JobUiDelegate,
    UnattendedPolicy,
};
use crate::domain::link::LinkIdentity;
use crate::domain::timestamp_tolerance::TimestampTolerance;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use super::{ItemOutcome, ItemOutcomeKind, TransferUndoInfo, cross_fs_copy_items};
use crate::domain::file_system::{NativeCopyOutcome, TransferDest};

/// A helper that, while a copy/move runs, aggregates "the top-level destinations that were actually
/// created" and decides whether the operation can be undone (`clean`) (#560). It takes the results
/// of both the native capture and the streaming path, and finally writes them out to
/// [`JobContext::transfer_undo`].
struct TransferUndoAccumulator {
    items: Vec<(PathBuf, PathBuf)>,
    /// The source FS of each entry, in the same order and count as [`items`](Self::items) (#2073).
    item_src_fs: Vec<super::SourceFs>,
    clean: bool,
    /// Whether this operation overwrote even one item (both the native capture and the streaming
    /// path). As in Explorer, the OS handles an overwrite and the old content is lost, so it is
    /// excluded from Undo; it is also used to suppress the partial Undo record on partial failure
    /// in #544 (#576).
    overwrote: bool,
    /// The sources of the items that landed on an existing item (#2521). `add_native` pushes from
    /// `TransferDest::overwrote`, and `add_streaming` from `ItemOutcomeKind::Landed` (a merge into
    /// an existing folder, or an [Overwrite] of a top-level file, #2532).
    overwritten: Vec<PathBuf>,
    /// Whether a move's source deletion failed and left the intermediate state "copied, but the
    /// source remains too" (#544 Phase 2). When true, the completed items are not a complete move
    /// (the source survives), so the partial Undo on failure (putting dest back to the source)
    /// would collide with the source that still exists. Used to suppress the reversible Move
    /// record.
    move_source_retained: bool,
    /// The access rights of the items whose access rights were adjusted, **before** the adjustment
    /// (#1583). Only a move fills it.
    acl_snapshots: Vec<crate::domain::acl::AclSnapshot>,
    /// The placement of each item that the expansion (`expand_descended`) brought back (#2033).
    /// Empty when there was no descent instruction.
    descended_placements:
        std::collections::HashMap<PathBuf, crate::domain::file_system::DescendedPlacement>,
    /// The landings of descendants that a cross-FS transfer noted (#2531). The key is the source of
    /// the top-level item. Only `Copied` / `Converted` / `Landed` go in (for `CopiedPartial` and
    /// the like, the destination tree does not correspond to the source). `Landed` (a merge into
    /// an existing folder, #2532) also carried its descendants for real, so it is needed to make
    /// tags follow.
    descendant_items: std::collections::HashMap<PathBuf, Vec<super::DescendantLanding>>,
    /// `(source FS, source)` of the top-level items whose source remained after a move (#2543).
    /// Only `mark_sources_retained` pushes to it.
    retained_sources: Vec<(super::SourceFs, PathBuf)>,
    /// Whether there was a real change that does not appear in `items` (#2633). Set when an item
    /// that failed or was interrupted midway left what it created or wrote at the destination
    /// (`ItemOutcomeKind::Failed { wrote: true }`).
    changed_any: bool,
    /// The source folders that the move's cleanup (#2029) actually removed (#2784).
    removed_sources: Vec<super::RemovedSource>,
    /// The intermediate destination folders that the move job confirmed or created with
    /// `ensure_dest_subdir` (#2784).
    ensured_dirs: std::collections::HashMap<Vec<String>, PathBuf>,
}

impl TransferUndoAccumulator {
    fn new() -> Self {
        Self {
            items: Vec::new(),
            item_src_fs: Vec::new(),
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            changed_any: false,
            removed_sources: Vec::new(),
            ensured_dirs: Default::default(),
        }
    }

    /// Takes in the intermediate folders under the destination that were confirmed or created
    /// (#2784).
    fn note_ensured_dirs(&mut self, dirs: std::collections::HashMap<Vec<String>, PathBuf>) {
        self.ensured_dirs = dirs;
    }

    /// Takes in the source folders that the move's cleanup actually removed (#2784).
    fn note_removed_sources(&mut self, removed: Vec<super::RemovedSource>) {
        self.removed_sources = removed;
    }

    /// Takes in the placement of each item that the expansion brought back (#2033). Empty when
    /// there was no descent instruction, in which case the record uses the placement at
    /// submission time as before.
    fn note_descended(
        &mut self,
        placements: std::collections::HashMap<
            PathBuf,
            crate::domain::file_system::DescendedPlacement,
        >,
    ) {
        self.descended_placements = placements;
    }

    /// Takes in the result of the access-rights adjustment (#1583).
    ///
    /// **Even for a failed adjustment, it accepts what was rewritten up to that point** — if the
    /// items that were already rewritten are not put in the history, Undo produces "the move was
    /// reverted but the permissions are still adjusted".
    fn add_acl_snapshots(&mut self, snapshots: Vec<crate::domain::acl::AclSnapshot>) {
        self.acl_snapshots.extend(snapshots);
    }

    /// Records the top-level items whose source remained (#2531 / #2543): items that were
    /// converted and written out, and items that the source deletion did not remove.
    ///
    /// Because the source of a completed item remains, the partial Undo on failure is not recorded
    /// as a reversible Move (it stops safely instead of leaving the intermediate state, #544
    /// Phase 2). **The job-wide flag (`move_source_retained`) is derived from here** — setting
    /// them separately would create a route where only one of them is set.
    ///
    /// The key is the pair of the source FS and the boundary path (to tell apart the same path on
    /// different connection targets). `src_fs` is the source FS of `srcs`.
    fn mark_sources_retained(&mut self, src_fs: &Arc<dyn FileSystem>, srcs: &[PathBuf]) {
        self.retained_sources.extend(
            srcs.iter()
                .map(|p| (super::SourceFs(src_fs.clone()), p.clone())),
        );
        if !srcs.is_empty() {
            self.move_source_retained = true;
        }
    }

    /// An operation spanning several source FSs is treated as irreversible because it is not
    /// "completed within a single FS".
    ///
    /// **What is counted is the number of distinct FSs, not the number of groups** (#1645). A
    /// hierarchy-preserving copy splits groups by `(source FS, relative hierarchy)`, so even with
    /// one source there can be several groups. If groups were counted, a transfer that completes
    /// within a single FS would drop out of Undo merely by having a relative hierarchy.
    fn note_src_fs_count(&mut self, count: usize) {
        if count != 1 {
            self.clean = false;
        }
    }

    /// Takes in the result of the native capture (the real destination and whether anything was
    /// overwritten). An item that was overwritten loses its old content on the inverse operation,
    /// so it is treated as irreversible (clean=false) (#576).
    ///
    /// **An entry whose left side is not the submitted source itself** is a child that the
    /// unattended mode carried after descending into a colliding folder
    /// (`expand_colliding_folders`, #1448), which amounts to a merge into an existing folder. As
    /// with a merge with confirmation (`TransferDest::overwrote`), it is treated as irreversible
    /// and as an overwrite (#2528). Looking at the counts alone, when exactly one child descended
    /// and it was offset by a skip, the record passes as clean; the record's item then becomes the
    /// child, its placement cannot be looked up, and Redo falls directly under the destination and
    /// the move's Undo directly under the source.
    /// It is not pushed to `overwritten` (the per-item landings) — the Redo / Undo split takes the
    /// descended child out of the expansion.
    fn add_native(
        &mut self,
        src_fs: &Arc<dyn FileSystem>,
        paths: &[PathBuf],
        dests: Vec<TransferDest>,
    ) {
        if dests.len() != paths.len() {
            self.clean = false;
        }
        // Compare both sides after passing them through the same normalization (the local FS returns
        // `item.src` already normalized). If a difference in spelling broke the match, even a
        // transfer that did not descend would silently drop out of Undo. A set is used so that a
        // 10,000-item transfer does not turn into a comparison quadratic in the item count.
        let normalize = crate::domain::virtual_path::normalize_path_buf;
        let submitted: std::collections::HashSet<PathBuf> =
            paths.iter().map(|p| normalize(p)).collect();
        if dests
            .iter()
            .any(|d| !submitted.contains(&normalize(&d.src)))
        {
            self.clean = false;
            self.overwrote = true;
        }
        for d in dests {
            if d.overwrote {
                self.clean = false;
                self.overwrote = true;
                self.overwritten.push(d.src.clone());
            }
            self.items.push((d.src, d.dest));
            self.item_src_fs.push(super::SourceFs(src_fs.clone()));
        }
    }

    /// Takes in the result of the streaming copy (`ItemOutcome`). Anything other than a complete
    /// copy is irreversible.
    ///
    /// **An item that landed on an existing item** (`Landed`, #2532) is put in the results just
    /// like `TransferDest::overwrote` in `add_native`, treated as irreversible and as an
    /// overwrite, and pushed to the per-item `overwritten`. If it were not put in, the move's
    /// Undo / Redo split (`split_move`) would treat this item as "done" and move it to the record
    /// on the other side, and the next cancellation would carry the user's existing folder along
    /// with its contents.
    fn add_streaming(&mut self, src_fs: &Arc<dyn FileSystem>, outcomes: &[ItemOutcome]) {
        for o in outcomes {
            if let ItemOutcomeKind::Landed { .. } = o.kind {
                self.clean = false;
                self.overwrote = true;
                self.overwritten.push(o.src.clone());
            }
            match &o.kind {
                // An item that was converted and written out (#1874) is also **recorded as a
                // complete transfer**. Everything that had to be carried was created at the
                // destination, and canceling the Copy (i.e. deleting the `.docx` that was created)
                // loses nothing. Not deleting the source on a Move is handled by another axis
                // (`retained_sources`) — dropping `clean` here would take even a copy that can be
                // canceled safely out of Undo (PR#1884 review P2).
                ItemOutcomeKind::Copied { dest }
                | ItemOutcomeKind::Converted { dest }
                | ItemOutcomeKind::Landed { dest } => {
                    self.items.push((o.src.clone(), dest.clone()));
                    self.item_src_fs.push(super::SourceFs(src_fs.clone()));
                    if !o.descendants.is_empty() {
                        self.descendant_items
                            .insert(o.src.clone(), o.descendants.clone());
                    }
                }
                ItemOutcomeKind::CopiedPartial { .. } | ItemOutcomeKind::Skipped => {
                    self.clean = false;
                }
                // An item that failed after being carried partway (#2633) is not put in a record that
                // can be canceled — a copy has no landing in its results for what it left at the
                // destination (what cannot be pointed at cannot be deleted), and for a move the
                // source remains, so reverting would collide. However, what was left at the
                // destination is a real change, so only the flag is set, making the Redo series be
                // discarded.
                ItemOutcomeKind::Failed { wrote } => {
                    self.clean = false;
                    self.changed_any |= wrote;
                }
            }
        }
    }

    /// Reflects whether an overwrite occurred and writes the result out to `ctx`.
    fn finish(mut self, conflict: &ConflictResolver, ctx: &JobContext) {
        // Overwrites on the streaming route (cloud and the like) are recorded by the
        // ConflictResolver. An operation in which an overwrite occurred is not a complete copy
        // (clean=false) and is excluded from Undo (overwrote=true, #576).
        if conflict.overwrote() {
            self.clean = false;
            self.overwrote = true;
        }
        *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: self.items,
            clean: self.clean,
            overwrote: self.overwrote,
            overwritten: self.overwritten,
            move_source_retained: self.move_source_retained,
            changed_any: self.changed_any,
            deleted_paths: Vec::new(),
            acl_snapshots: self.acl_snapshots,
            descended_placements: self.descended_placements,
            descendant_items: self.descendant_items,
            retained_sources: self.retained_sources,
            item_src_fs: self.item_src_fs,
            deleted_src_fs: Vec::new(),
            removed_sources: self.removed_sources,
            ensured_dirs: self.ensured_dirs,
        });
    }
}

/// The items whose **source a Move may delete** (#1516 / #1874).
///
/// Only a complete copy (`Copied`) qualifies. The others each have a different reason, but the
/// answer is the same: "do not delete":
///
/// - `CopiedPartial`: skips remain among the descendants. Deleting would lose the uncopied items
/// - `Converted`: the written-out `.docx` is **not the same thing** as the Drive native document.
///   Deleting it would make the comments, the revision history and the co-editing state
///   unrecoverable (Drive deletion does not go through the Recycle Bin)
/// - `Skipped`: there is nothing at the destination to begin with
/// - `Failed`: the children that could not be carried remain at the source. What was carried
///   before the failure may remain at the destination (`wrote`, #2633), but deleting the source
///   would lose the rest
///
/// **This is extracted into a function because the mapping could not be observed without
/// assembling a whole job.** A mistake that tips toward the "may delete" side when a kind is added
/// leads straight to data loss in a real account, yet while it is buried inside `MoveJob` a
/// mutation slips through (a hole that sat next to PR#1884 review P1). The same question on the
/// external D&D side (`deletable_move_sources`) is also an independent function.
fn sources_safe_to_delete(outcomes: Vec<ItemOutcome>) -> Vec<PathBuf> {
    outcomes
        .into_iter()
        .filter_map(|o| match o.kind {
            // An item that landed on an existing item (#2532) also carried everything down to the
            // descendants. That the side it arrived at is the user's existing item is a matter of
            // the Undo record and has nothing to do with whether the source may be deleted.
            ItemOutcomeKind::Copied { .. } | ItemOutcomeKind::Landed { .. } => Some(o.src),
            ItemOutcomeKind::Converted { .. }
            | ItemOutcomeKind::CopiedPartial { .. }
            | ItemOutcomeKind::Skipped
            | ItemOutcomeKind::Failed { .. } => None,
        })
        .collect()
}

/// Of the items whose source remains after a Move, those **known to remain before any deletion is
/// attempted** (#2543).
///
/// The counterpart of [`sources_safe_to_delete`]. Only an item that was converted and written out
/// (`Converted`) qualifies. An item whose source deletion was attempted but which was not removed
/// cannot be known until the deletion result is seen, so it does not belong here.
///
/// The `match` is exhaustive for the same reason as in the counterpart function — when a kind that
/// leaves the source is added, the compiler stops the mutation that leaks out of here (if it
/// leaked, the tags of that top-level item would be stripped).
fn sources_kept_by_conversion(outcomes: &[ItemOutcome]) -> Vec<PathBuf> {
    outcomes
        .iter()
        .filter_map(|o| match o.kind {
            ItemOutcomeKind::Converted { .. } => Some(o.src.clone()),
            ItemOutcomeKind::Copied { .. }
            | ItemOutcomeKind::Landed { .. }
            | ItemOutcomeKind::CopiedPartial { .. }
            | ItemOutcomeKind::Skipped
            | ItemOutcomeKind::Failed { .. } => None,
        })
        .collect()
}

/// In the move verification (#2621), narrows down the sources that may be deleted **by the result
/// of the comparison**. The return value is `(delete, keep)`.
///
/// The comparison is per file, but the source deletion is per top-level item (what is passed to
/// `delete_items_partial` is the submitted items), so **a top-level item to which even one
/// problem row belongs is kept as a whole** — if one child of a folder does not match, the folder
/// is kept along with the siblings that did match. What ties a row to its top-level item is
/// [`UnfinishedItem::top_src`] (some FSs cannot be tied by path containment; see the doc of that
/// field).
///
/// It is used not only for comparison rows but also to narrow down by the rows that were not
/// carried (any [`UnfinishedItem`]) (a verified move across volumes,
/// `MoveJob::move_by_verified_native_copy`).
///
/// If `verified` is false (the comparison did not finish = canceled), everything is kept. Deleting
/// the source of an item that was not compared can leave only a broken destination.
///
/// [`UnfinishedItem`]: crate::domain::file_system::UnfinishedItem
/// [`UnfinishedItem::top_src`]: crate::domain::file_system::UnfinishedItem::top_src
fn sources_cleared_by_verify(
    copied: Vec<PathBuf>,
    issues: &[crate::domain::file_system::UnfinishedItem],
    verified: bool,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    if !verified {
        return (Vec::new(), copied);
    }
    // Compare both sides after passing them through the same normalization (the rows of a shell
    // transfer may come back with an already normalized spelling; same reason as in
    // `add_native`).
    let normalize = crate::domain::virtual_path::normalize_path_buf;
    let flagged: std::collections::HashSet<PathBuf> =
        issues.iter().map(|i| normalize(&i.top_src)).collect();
    copied
        .into_iter()
        .partition(|p| !flagged.contains(&normalize(p)))
}

/// An entry for calling [`sources_cleared_by_verify`] from tests (because it is not visible from
/// outside the module).
#[cfg(test)]
pub(super) fn sources_cleared_by_verify_for_test(
    copied: Vec<PathBuf>,
    issues: &[crate::domain::file_system::UnfinishedItem],
    verified: bool,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    sources_cleared_by_verify(copied, issues, verified)
}

/// An entry for calling [`sources_kept_by_conversion`] from tests (because it is not visible from
/// outside the module).
#[cfg(test)]
pub(super) fn sources_kept_by_conversion_for_test(outcomes: &[ItemOutcome]) -> Vec<PathBuf> {
    sources_kept_by_conversion(outcomes)
}

/// An entry for calling [`sources_safe_to_delete`] from tests (because it is not visible from
/// outside the module).
#[cfg(test)]
pub(super) fn sources_safe_to_delete_for_test(outcomes: Vec<ItemOutcome>) -> Vec<PathBuf> {
    sources_safe_to_delete(outcomes)
}

/// An entry for reading the result of `add_streaming` (the recorded `(source, destination)` and
/// `clean`) from tests.
///
/// [`TransferUndoAccumulator`] is the internal state of a job, and it can be observed from outside
/// only after it has been written out to `JobContext`. **Which `ItemOutcomeKind` goes into the
/// Undo record** is a rule tied directly to the outcome (in PR#1884 review P2, a converted copy
/// was silently dropped), so this mapping alone can be pinned without assembling a whole job.
#[cfg(test)]
pub(super) fn undo_accumulation_for_test(
    src_fs: &Arc<dyn FileSystem>,
    outcomes: &[ItemOutcome],
) -> (Vec<(PathBuf, PathBuf)>, bool) {
    let mut acc = TransferUndoAccumulator::new();
    acc.add_streaming(src_fs, outcomes);
    (acc.items, acc.clean)
}

/// Returns only what `add_streaming` copied into `descendant_items` (#2531).
#[cfg(test)]
pub(super) fn descendant_items_for_test(
    src_fs: &Arc<dyn FileSystem>,
    outcomes: &[ItemOutcome],
) -> std::collections::HashMap<PathBuf, Vec<super::DescendantLanding>> {
    let mut acc = TransferUndoAccumulator::new();
    acc.add_streaming(src_fs, outcomes);
    acc.descendant_items
}

/// An entry for reading from tests the result of calling `mark_sources_retained` after
/// `add_streaming` (`retained_sources` and the job-wide `move_source_retained`) (#2543).
#[cfg(test)]
pub(super) fn retained_after_marking_for_test(
    src_fs: &Arc<dyn FileSystem>,
    outcomes: &[ItemOutcome],
    retained: &[PathBuf],
) -> (Vec<(super::SourceFs, PathBuf)>, bool) {
    let mut acc = TransferUndoAccumulator::new();
    acc.add_streaming(src_fs, outcomes);
    acc.mark_sources_retained(src_fs, retained);
    (acc.retained_sources, acc.move_source_retained)
}

/// Delegates the post-transfer access-rights adjustment to the destination FS (#1583). Copy and
/// move go through this same single function.
///
/// **It does not check the kind of FS** — an FS that has no access rights (cloud / connection)
/// relies on the default implementation of [`WritableFileSystem::adjust_transfer_acl`] (which does
/// nothing), and adding a check such as `is_local` here would split the decision between two
/// places, the FS side and the job side. An FS that cannot be written to does not come down this
/// route in the first place, but if it does, it is tipped toward the side where nothing happens.
///
/// [`WritableFileSystem::adjust_transfer_acl`]:
///     crate::domain::file_system::WritableFileSystem::adjust_transfer_acl
fn adjust_transfer_acl(
    dest_fs: &dyn FileSystem,
    dests: &[TransferDest],
    action: &crate::domain::acl::AclAction,
) -> (
    Vec<crate::domain::acl::AclSnapshot>,
    Result<(), crate::domain::error::AppError>,
) {
    if action.is_noop() {
        return (Vec::new(), Ok(()));
    }
    dest_fs
        .as_writable()
        .map(|w| w.adjust_transfer_acl(dests, action))
        .unwrap_or_else(|| (Vec::new(), Ok(())))
}

/// Captures the modification times of the folders of the source tree **before** a native transfer
/// (#1486).
///
/// The return value is in the same order as `paths`. When nothing is captured (the feature is off
/// / the destination does not accept it / children cannot be pointed at with a relative segment
/// list), it returns an empty `Vec`, and [`restore_native_dir_times`] does nothing.
///
/// **It is captured before the transfer because of moves.** A transfer left to the shell cannot be
/// peeked at midway, and by the time the move has finished the source is gone. Copy is aligned to
/// the same shape — even if the source is rewritten during the transfer, the value the user was
/// looking at goes onto the destination as it was.
fn capture_native_dir_times(
    enabled: bool,
    src_fs: &dyn FileSystem,
    dest_fs: &dyn FileSystem,
    paths: &[PathBuf],
    cancellation_token: &AtomicBool,
) -> Vec<Vec<super::transfer_timestamps::SourceDirTime>> {
    if !enabled
        || !super::transfer_timestamps::dest_accepts_timestamps(dest_fs)
        || !super::transfer_timestamps::dest_addressable_by_path(dest_fs)
    {
        return Vec::new();
    }
    paths
        .iter()
        .map(|p| {
            super::transfer_timestamps::collect_source_dir_times(
                src_fs,
                p,
                Some(cancellation_token),
            )
        })
        .collect()
}

/// Writes the modification times captured by [`capture_native_dir_times`] back to the real
/// destinations that could be captured (#1486).
///
/// The correspondence is looked up by `TransferDest::src` (the very element of the input
/// `paths`). **The number of captures can be smaller than `paths`** (items that could not be
/// transferred, FSs that do not support capture), so it looks up from the `dests` side and does
/// nothing for items that are absent. The index is built only once up front — scanning `paths`
/// linearly for each item would turn a transfer with thousands of selected items into path
/// comparisons quadratic in the item count.
fn restore_native_dir_times(
    dest_fs: &dyn FileSystem,
    paths: &[PathBuf],
    captured: &[Vec<super::transfer_timestamps::SourceDirTime>],
    dests: &[TransferDest],
) {
    if captured.is_empty() {
        return;
    }
    let index: std::collections::HashMap<&PathBuf, usize> =
        paths.iter().enumerate().map(|(i, p)| (p, i)).collect();
    for d in dests {
        let Some(times) = index.get(&d.src).and_then(|i| captured.get(*i)) else {
            continue;
        };
        let pairs = super::transfer_timestamps::resolve_dest_paths(&d.dest, times);
        super::transfer_timestamps::apply_modified(dest_fs, &pairs);
    }
}

/// Writes the source's modification times back to the folders that the destination FS **reproduced
/// on its own** (#1854).
///
/// The second function with the same purpose, paired with [`restore_native_dir_times`]. They are
/// separate because **the place that knows the real destination differs**, while the write-back
/// convention (deepest first, best effort) shares the single
/// [`transfer_timestamps::apply_modified`].
///
/// - The pre-scan side targets only destinations where children can be pointed at with a relative
///   segment list (an FS where a synthetic path becomes a valid address). The setting is looked at
///   by [`capture_native_dir_times`], and if it is off, empty is returned.
/// - This side is for destinations (Google Drive, #1844) that do not accept a folder in a
///   server-side transfer and reproduce the hierarchy by **creating a container plus copying the
///   descendants**. The FS itself created the container, so it can hold the real id.
///
/// **`enabled` is received explicitly** because the capture is done unconditionally on the FS
/// side — it is a value that can be taken without adding even one round trip, so the setting is
/// not passed to the FS, and whether `reproduced` is empty is not a gate.
///
/// [`transfer_timestamps::apply_modified`]: super::transfer_timestamps::apply_modified
fn restore_reproduced_dir_times(
    enabled: bool,
    dest_fs: &dyn FileSystem,
    reproduced: &[(PathBuf, std::time::SystemTime)],
) {
    if !enabled {
        return;
    }
    super::transfer_timestamps::apply_modified(dest_fs, reproduced);
}

/// A group of [`group_transfer_items`]: the `(path, display name, destination name)` entries that
/// share the same source FS and the same relative hierarchy at the destination.
pub(super) struct TransferGroup {
    /// The source FS of this group.
    pub(super) fs: Arc<dyn FileSystem>,
    /// The segment list of the subfolder cut under the destination directory (#1645). Empty =
    /// directly under the destination.
    pub(super) rel_dir: Vec<String>,
    /// The `(path, display name, destination name)` tuples. The display name is for the progress
    /// dialog (#467); the destination name is the name that a flatten copy / flatten move folded
    /// (#1479; `None` = keep the source's name).
    pub(super) items: Vec<(PathBuf, String, Option<String>)>,
}

impl TransferGroup {
    /// Splits into three parallel columns. **The shape that the FS entry points receive is exactly
    /// these three**, so the place where the split happens is closed into one — if the caller
    /// built them separately, narrowing only one of them would silently shift the order (the same
    /// reason `transfer_items` derives `srcs` and `intended` from a single list).
    fn split(&self) -> (Vec<PathBuf>, Vec<String>, Vec<Option<String>>) {
        let mut paths = Vec::with_capacity(self.items.len());
        let mut names = Vec::with_capacity(self.items.len());
        let mut dest_names = Vec::with_capacity(self.items.len());
        for (path, name, dest_name) in &self.items {
            paths.push(path.clone());
            names.push(name.clone());
            dest_names.push(dest_name.clone());
        }
        (paths, names, dest_names)
    }
}

/// Turns the items of groups that have never been tried into not-attempted (`NotAttempted`) rows
/// (#2638).
///
/// Groups are transferred in order, one source FS at a time, and stop on failure. The groups after
/// the stop **never had a chance to be tried** — unless they are put in the list (#1904), there
/// is no entry point for a retry. `top_src` is the item itself (items in a group are top-level).
/// An empty `rel_dir` is enough — the retry side (`retry_source`) adds the owner's `rel_dir` and
/// carries the owner's `dest_name` over to the row where `src == top_src`. The name is the
/// `TransferGroup` display name (on flat-id file systems it cannot be derived from the path).
fn untried_group_rows(groups: &[TransferGroup], unfinished: &mut super::UnfinishedRows) {
    for g in groups {
        // The source FS of a row is the FS of that group (#2648).
        unfinished.extend(
            &g.fs,
            g.items.iter().map(
                |(path, name, _)| crate::domain::file_system::UnfinishedItem {
                    top_src: path.clone(),
                    src: path.clone(),
                    name: name.clone(),
                    rel_dir: Vec::new(),
                    kind: crate::domain::file_system::UnfinishedKind::NotAttempted,
                    landed_name: None,
                },
            ),
        );
    }
}

/// Decides whether a native transfer (the server-side / OS-level `copy_items` / `move_items`) can
/// be used. True only when they are the same instance and the src side satisfies
/// `supports_native_transfer()`. Otherwise (a different FS, a different account, no native
/// transfer support) it falls back to the streaming route of `cross_fs_copy_items`.
fn use_native_transfer(src_fs: &dyn FileSystem, dest_fs: &dyn FileSystem) -> bool {
    is_same_filesystem(src_fs, dest_fs)
        && src_fs
            .as_writable()
            .is_some_and(|w| w.supports_native_transfer())
}

/// Groups the copy/move items by the **instance identity of the source FS** (`is_same_filesystem`
/// = `Arc::ptr_eq`) and the **relative hierarchy at the destination**
/// ([`TransferSource::rel_dir`], #1645). Within each group the FS instance and the destination are
/// the same, so whether to use a native bulk transfer (`copy_items` / `move_items`) or streaming
/// can be decided per group. The order of first appearance is preserved.
///
/// Each item is held as a `(path, display name)` pair. The display name is for the progress
/// dialog and is used on file systems like Google Drive, where the real name cannot be derived
/// from the `gdrive://{id}` path (#467).
pub(super) fn group_transfer_items(items: &[TransferSource]) -> Vec<TransferGroup> {
    group_items(items, true)
}

/// Groups the items by the **source FS only** (#1757). For operations that have no destination
/// (delete).
///
/// The difference from [`group_transfer_items`] is that it does not look at `rel_dir`. A delete
/// has no destination, and therefore no "subfolder cut under the destination" either — if split by
/// `rel_dir`, items of the same FS would be divided into several groups for no meaningful reason,
/// and only the number of `delete_items` calls would grow.
///
/// In practice the delete item list is built with `rel_dir` left empty, so the result is the same
/// for now, but **it does not depend on its being built that way** — depending on it would
/// silently change the behavior on the day the delete entry point becomes able to receive the item
/// list of a hierarchy-preserving copy.
pub(super) fn group_by_src_fs(items: &[TransferSource]) -> Vec<TransferGroup> {
    group_items(items, false)
}

/// The implementation of [`group_transfer_items`] / [`group_by_src_fs`]. If `split_by_rel_dir` is
/// false, it groups by the source FS only (the group's `rel_dir` is that of the first item to
/// appear).
fn group_items(items: &[TransferSource], split_by_rel_dir: bool) -> Vec<TransferGroup> {
    let mut groups: Vec<TransferGroup> = Vec::new();
    for item in items {
        if let Some(group) = groups.iter_mut().find(|g| {
            is_same_filesystem(g.fs.as_ref(), item.fs.as_ref())
                && (!split_by_rel_dir || g.rel_dir == item.rel_dir)
        }) {
            group
                .items
                .push((item.path.clone(), item.name.clone(), item.dest_name.clone()));
        } else {
            groups.push(TransferGroup {
                fs: item.fs.clone(),
                rel_dir: item.rel_dir.clone(),
                items: vec![(item.path.clone(), item.name.clone(), item.dest_name.clone())],
            });
        }
    }
    groups
}

/// The **number of distinct source FSs** appearing in the group list (for
/// [`TransferUndoAccumulator::note_src_fs_count`]).
pub(super) fn distinct_src_fs_count(groups: &[TransferGroup]) -> usize {
    let mut seen: Vec<&Arc<dyn FileSystem>> = Vec::new();
    for group in groups {
        if !seen
            .iter()
            .any(|fs| is_same_filesystem(fs.as_ref(), group.fs.as_ref()))
        {
            seen.push(&group.fs);
        }
    }
    seen.len()
}

/// Creates the relative hierarchy `rel_dir` under the destination `base` and returns **the
/// destination that was actually created** (#1645).
///
/// To keep the number of creations down to the actual number of relative paths, the prefixes that
/// were created (or already existed) are remembered in `cache` — creating an intermediate folder
/// is slow even on the cloud (#445). If `rel_dir` is empty, it returns `base` as is and calls the
/// API not even once (= the cost of the conventional route does not change).
///
/// The manner is the same as the directory creation in
/// [`copy_one_item`](crate::application::job_manager): **the return value becomes the next
/// parent** (because on an ID-based FS a synthetic path becomes an invalid id). An existing folder
/// of the same name is picked up first with `resolve_existing` — without it an ID-based FS would
/// create one every time, while a path-based FS returns `Ok(None)`, so it reads a `create_dir`
/// failure as "already exists" and continues with the synthetic path.
pub(super) fn ensure_dest_subdir(
    dest_fs: &dyn FileSystem,
    base: &std::path::Path,
    rel_dir: &[String],
    cache: &mut std::collections::HashMap<Vec<String>, PathBuf>,
) -> Result<PathBuf, AppError> {
    if rel_dir.is_empty() {
        return Ok(base.to_path_buf());
    }
    let Some(w_dest_fs) = dest_fs.as_writable() else {
        return Err(unsupported_write_err());
    };
    let mut prefix: Vec<String> = Vec::with_capacity(rel_dir.len());
    let mut current = base.to_path_buf();
    for segment in rel_dir {
        prefix.push(segment.clone());
        if let Some(known) = cache.get(&prefix) {
            current = known.clone();
            continue;
        }
        let target = crate::domain::fs_boundary_path::join_child(&current, segment);
        current = match w_dest_fs.resolve_existing(&current, segment)? {
            Some(existing) => existing,
            None => match w_dest_fs.create_dir(&current, segment, None) {
                Ok(created) => created,
                // An ID-based FS cannot proceed without the parent id, so the failure is propagated.
                // The same goes for an FS whose boundary-path segments are the identity (MEGA,
                // #2763), because a synthetic path cannot be made the parent.
                Err(e)
                    if w_dest_fs.requires_create_before_write()
                        || w_dest_fs.reports_landed_identity() =>
                {
                    return Err(e);
                }
                // For a path-based FS "already exists" is the most frequent reason for failure, so
                // it continues with the synthetic path.
                Err(_) => target,
            },
        };
        cache.insert(prefix.clone(), current.clone());
    }
    Ok(current)
}

/// The context passed when a job runs. It bundles progress, cancellation and the UI delegate.
pub struct JobContext<'a> {
    /// The ID of the running job. Used so that a job in the `Concurrent` lane can put its own
    /// JobId in the result notification.
    pub job_id: super::JobId,
    pub progress: &'a (dyn Fn(ProgressInfo) + Send + Sync),
    pub cancellation_token: &'a AtomicBool,
    /// The destination to which UI confirmations such as overwrite conflicts are delegated.
    pub ui: &'a dyn JobUiDelegate,
    /// The custodian of the encrypted-archive keys (#1397 / #2187). It is the contents of the same
    /// `Arc` that was handed to the viewing-side provider, and `run_job` puts in the one held by
    /// `JobManager`. `None` means "this route does not ask for a key" — a shorthand for when a test
    /// builds a `JobContext` directly; the production `run_job` is always `Some`.
    /// A job bundles it with `ctx.ui` to build a
    /// [`JobArchivePassword`](crate::application::archive_password::JobArchivePassword) (the one
    /// place for bundling is `JobArchivePassword`; the decision to ask is not made here).
    pub archive_password: Option<&'a crate::application::archive_password::ArchivePassword>,
    /// The output slot in which a copy/move job records and returns "the destinations that were
    /// actually created" (#560). `run_job` takes it out after execution and puts it in the
    /// completion notification. Other jobs do not touch it.
    pub transfer_undo: std::cell::RefCell<Option<super::TransferUndoInfo>>,
    /// The output slot in which a copy/move job records and returns "**the items that were not
    /// carried**" (#1904). Like `transfer_undo`, `run_job` takes it out and puts it in the
    /// completion notification.
    ///
    /// It does not piggyback on `transfer_undo` because **the conditions under which it remains
    /// differ**. The Undo record is made only for a reversible transfer (a single overwrite drops
    /// the whole thing), but the list must be shown even for a transfer that overwrote — rather,
    /// **it is exactly in such a transfer that one wants to see what was not carried**. Putting
    /// them in the same slot would make one vanish for the convenience of the other.
    pub transfer_report: std::cell::RefCell<Option<super::TransferReport>>,
}

/// The lane in which a job runs. `JobManager` uses it for dispatching.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JobLane {
    /// Handled in a queue in submission order (file operations in general; the order is kept
    /// across writes).
    ///
    /// The default is serial, one at a time. If parallelization (#1475) is chosen in the settings,
    /// only jobs whose [`FileJob::resource_keys`] do not intersect run side by side, and jobs that
    /// intersect stay serial in submission order.
    Exclusive,
    /// Spawns a thread per job and runs them in parallel (for read operations and for scans that
    /// are mainly reads and should not block other file operations). Whether a progress dialog
    /// appears is decided not by the lane but by `op_type` (`ApplyViewPropsJob` / `SyncScanJob`
    /// show a dialog even in this lane).
    Concurrent,
}

/// A job for one operation executed in the backend.
///
/// An implementation exists for each operation kind, and `execute` calls the corresponding
/// `FileSystem` operation. It corresponds to KIO's `CopyJob` / `DeleteOrTrashJob` and the like.
pub trait FileJob: Send {
    /// The operation kind (`file_op::*`) put in the completion notification
    /// (`AppMessage::FileOpComplete`).
    fn op_type(&self) -> usize;

    /// Runs the job.
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError>;

    /// The execution lane. The default is `Exclusive` (a queue in submission order).
    ///
    /// File operations can take time on cloud storage and the like, so all writing operations
    /// adopt `Exclusive`. Read operations (listing, tree expansion, role resolution, sort
    /// computation, preview generation, shortcut resolution) and scans that are mainly reads
    /// (applying view settings to a subtree, the folder-sync scan) return `Concurrent`.
    fn lane(&self) -> JobLane {
        JobLane::Exclusive
    }

    /// The keys of the resources this job touches (#1475). With the parallelization of the
    /// `Exclusive` lane, **only jobs that do not intersect** run side by side. It is not read in
    /// the `Concurrent` lane.
    ///
    /// The default is [`ResourceKey::All`] = conflicts with every other job (stays serial even if
    /// parallelization is chosen). Only the transfer jobs (copy / move / duplicate / compress /
    /// extract), whose places to touch are all known at submission, declare it; rename, delete,
    /// create, applying a sync, and restoring from the Recycle Bin stay at the default — the
    /// restore destination is not known until the inside of the Recycle Bin is read, and the
    /// others are fast, so the benefit of running them side by side is slim.
    ///
    /// **If you declare it, put in both the source and the destination.** With only one of them,
    /// two jobs that touch the same place in opposite directions would run side by side. A place
    /// that could not be resolved is tipped by [`resource_key_of`] to `All`.
    fn resource_keys(&self) -> Vec<ResourceKey> {
        vec![ResourceKey::All]
    }

    /// The "subjects of the operation" put in the persistent operation log (#1449).
    ///
    /// Only **jobs that can change the substance of files and folders** are recorded, and such a
    /// job returns `Some`. **Jobs that only read (and internal jobs) return `None`**: listing,
    /// scanning, computation and the like. So that the decision "whether to record it" cannot be
    /// skipped when a new job is added, **no default implementation is provided**.
    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects>;

    /// Re-checks the declaration of [`log_subjects`](Self::log_subjects) against the results after
    /// execution (`ctx.transfer_undo`).
    ///
    /// The default is "if the left side of a result matches the path of an item, make the
    /// destination the right side of the result"
    /// ([`OperationSubjects::apply_landed`](crate::application::operation_log::OperationSubjects::apply_landed)).
    /// This is how the collision avoidance of a rename, the alias landing of a copy, and the
    /// destination inside the Recycle Bin become results. A job whose left side of a result is not
    /// the path of an item (the `(parent, what was created)` of the create jobs) overrides it itself.
    fn land_subjects(
        &self,
        subjects: &mut crate::application::operation_log::OperationSubjects,
        landed: &TransferUndoInfo,
    ) {
        subjects.apply_landed(&landed.items);
    }
}

/// Turns the write destination of one sync copy into the string put in the `to` of the operation
/// log (#1449).
///
/// **For ID-based systems (Google Drive / Box), the child's path is not synthesized.** `join` adds
/// the child as an unresolved `(name, "")`, so `to_fs_path()` returns a fragment that puts the
/// child's **name** in the position of the id, and neither the destination folder's id nor the
/// entity's id remains (PR review P2). The child's id is not known before writing, so the child's
/// name is appended to the display path of the destination folder, and the canonical URL of the
/// destination folder (which carries the id chain) is attached in parentheses — a search hits by
/// display name, and which folder it went into can be traced by id. For any other FS it is the
/// child's boundary path itself.
fn sync_copy_destination(
    dest_dir: &crate::domain::virtual_path::VirtualPath,
    name: &str,
) -> Option<String> {
    if dest_dir.is_id_based() {
        return Some(format!(
            "{}/{} ({})",
            dest_dir.address_bar_path(),
            name,
            dest_dir.to_canonical_url()
        ));
    }
    dest_dir
        .join(name)
        .map(|to| to.to_fs_path().to_string_lossy().into_owned())
}

/// The `log_subjects` of the transfer jobs (#1449): the display name and path of each item, and the
/// destination folder.
///
/// The display name is [`TransferSource::name`] (not derived from the path; on flat-id file systems
/// the path becomes an id).
fn transfer_subjects(
    items: &[TransferSource],
    dest: Option<&std::path::Path>,
) -> Option<crate::application::operation_log::OperationSubjects> {
    use crate::application::operation_log::{OperationSubjects, SubjectItem};
    Some(OperationSubjects::new(
        items
            .iter()
            .map(|i| SubjectItem::of(i.name.clone(), &i.path)),
        dest,
    ))
}

/// The `resource_keys` of the transfer jobs (#1475): the `(FS, path)` of each item and the `(FS,
/// path)` of the destination.
///
/// **Resolve per item. Do not infer from the parent folder.** Even siblings with the same parent
/// can resolve to different volumes if they are mounted folders / junctions (`C:\root\ordinary` is
/// `C:`, `C:\root\mount` is `D:`; `GetVolumePathNameW` returns where the junction leads). If it
/// were reused per parent, one volume would drop out of the reserved set and another transfer
/// using it would run side by side (PR#2072 review P2).
///
/// Reuse is allowed only **when a share (`Share`) is looked up with the same drive letter**. An
/// assigned drive is 1 letter = 1 share, and both `L:\a` and `L:\b` get the same first 2 segments
/// (= the share) in the answer of `WNetGetUniversalNameW` — this is not an inference but follows
/// from the letter mapping being unique. Sending a selection of thousands of items through
/// `WNetGetUniversalNameW` per item (0.3–3 ms each on this development machine's NAS) would block
/// the dispatcher in the meantime, so only this one point is folded. Resolving a local volume
/// (the `GetVolumePathNameW` family) involves no real I/O, so it is paid per item.
///
/// The returned set has duplicates folded (what `scheduler::conflicts` regards as the same
/// resource becomes one). Correctness does not change if they are not folded, but linear
/// comparisons against the held keys grow by the number of items.
///
/// **`All` swallows everything on the side being folded, rather than being the folding side.** If
/// even one place cannot be resolved, the whole job must "conflict with everything else" (the
/// convention is that a resolution failure tips to the safe side). If "already present" is judged
/// with `conflicts`, `All` conflicts with anything, so when another key is already in, **`All` is
/// the one that gets discarded** — in the in-app verification of 2026-09-13, the destination on a
/// `subst` drive vanished in exactly this way and the job ran side by side as a job holding only
/// `Share`.
fn transfer_keys<'a>(
    items: impl Iterator<Item = (&'a dyn FileSystem, &'a std::path::Path)>,
    dest_fs: &'a dyn FileSystem,
    dest: &'a std::path::Path,
) -> Vec<ResourceKey> {
    // (address of the FS, drive letter) → the share to which that letter resolved on that FS.
    let mut shares_by_drive: Vec<(usize, [u8; 2], ResourceKey)> = Vec::new();
    let mut keys: Vec<ResourceKey> = Vec::new();
    let mut unresolved = false;
    let mut push = |key: ResourceKey| {
        if matches!(key, ResourceKey::All) {
            unresolved = true;
        } else if !keys.iter().any(|k| super::scheduler::conflicts(k, &key)) {
            keys.push(key);
        }
    };
    // Resolve the destination by the same procedure as the items (a share of the same letter can
    // be reused).
    for (fs, path) in items.chain(std::iter::once((dest_fs, dest))) {
        let fs_addr = fs as *const dyn FileSystem as *const () as usize;
        let drive = drive_letter_of(path);
        let cached = drive.and_then(|d| {
            shares_by_drive
                .iter()
                .find(|(addr, letter, _)| *addr == fs_addr && *letter == d)
                .map(|(_, _, key)| key.clone())
        });
        let key = match cached {
            Some(key) => key,
            None => {
                let key = resource_key_of(fs, path);
                if let (Some(d), ResourceKey::Share(_)) = (drive, &key) {
                    shares_by_drive.push((fs_addr, d, key.clone()));
                }
                key
            }
        };
        push(key);
    }
    if unresolved {
        return vec![ResourceKey::All];
    }
    keys
}

/// The drive letter of a path of the form `X:\...` (2 bytes, case folded). UNC, relative and cloud
/// ids do not match here and give `None`.
fn drive_letter_of(path: &std::path::Path) -> Option<[u8; 2]> {
    let text = path.to_str()?;
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        Some([bytes[0].to_ascii_uppercase(), b':'])
    } else {
        None
    }
}

/// Notifies the progress of one item for count-based jobs (bulk attribute change, unblock) (#939).
/// Both are limited to the local FS and never receive flat-ID paths. Jobs that reach the cloud use
/// [`report_named_item_progress`] (#2674).
///
/// Unless progress is notified, the progress dialog (= the cancel button) is not created and a
/// large number of items cannot be interrupted. Byte amounts are not handled, so they stay at 0
/// and progress is expressed by the item count alone.
fn report_item_progress(ctx: &JobContext, total: usize, processed: usize, path: &std::path::Path) {
    let current_item_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    report_named_item_progress(ctx, total, processed, current_item_name);
}

/// [`report_item_progress`] for when the display name is known (#1427).
///
/// Some file systems cannot derive the name from the path, so if the caller has the real name it
/// is used — on flat-ID clouds (Google Drive / Box) `file_name()` becomes the file id, and the
/// progress dialog shows `1a2B3c…`.
pub(super) fn report_named_item_progress(
    ctx: &JobContext,
    total: usize,
    processed: usize,
    current_item_name: String,
) {
    (ctx.progress)(ProgressInfo {
        total_items: total,
        processed_items: processed,
        total_bytes: 0,
        processed_bytes: 0,
        current_item_name,
        byte_scope: ByteProgressScope::Item,
    });
}

/// Carries "the targets that could actually be applied" of a bulk-change job
/// (attributes/timestamps) to the Undo infrastructure (#939).
///
/// The point is to write it out **regardless of success or failure**, so that on a mid-way cancel
/// or a partial failure only the part that was applied can be canceled. Without this, a
/// half-changed state would not remain in the history, and the next Undo would cancel "the
/// operation before that one" (a break in strict reverse order). It relies on the contract that
/// `run_job` does `take()` on `ctx.transfer_undo` and puts it in the completion notification
/// regardless of the return value of `execute`.
///
/// `TransferUndoInfo.items` is a slot of `(src, dest)` pairs for copy/move, so in this job, whose
/// target is a single path, the same path is put on both sides and used as the set of "applied
/// paths".
fn write_applied_subset(ctx: &JobContext, applied: Vec<PathBuf>, clean: bool) {
    *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
        virtual_trash_fs: None,
        trash_gone: Vec::new(),
        removed_sources: Default::default(),
        ensured_dirs: Default::default(),
        virtual_trashed: Vec::new(),
        links: Default::default(),
        items: applied.into_iter().map(|p| (p.clone(), p)).collect(),
        clean,
        // An attribute/timestamp change involves neither an overwrite nor a source remaining after
        // a move.
        overwrote: false,
        overwritten: Vec::new(),
        move_source_retained: false,
        changed_any: false,
        deleted_paths: Vec::new(),
        deleted_src_fs: Vec::new(),
        acl_snapshots: Vec::new(),
        descended_placements: std::collections::HashMap::new(),
        descendant_items: Default::default(),
        retained_sources: Default::default(),
        item_src_fs: Vec::new(),
    });
}

/// Carries "the one item the create job actually made" to the Undo infrastructure (#1079).
///
/// `TransferUndoInfo.items` is a slot of `(src, dest)` pairs for copy/move, so for creation just
/// one pair of `(parent directory, real path of the created item)` is put in and used (the same
/// treatment as the bulk change of #939 reusing the same slot as the set of "applied paths").
/// It is written out **only on success** — if an Undo record were pushed with nothing created, `Z`
/// would go and delete a path that does not exist.
fn write_created_item(ctx: &JobContext, parent: &std::path::Path, created: PathBuf) {
    *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
        virtual_trash_fs: None,
        trash_gone: Vec::new(),
        removed_sources: Default::default(),
        ensured_dirs: Default::default(),
        virtual_trashed: Vec::new(),
        links: Default::default(),
        items: vec![(parent.to_path_buf(), created)],
        clean: true,
        // Creation involves neither an overwrite nor a source remaining after a move.
        overwrote: false,
        overwritten: Vec::new(),
        move_source_retained: false,
        changed_any: false,
        deleted_paths: Vec::new(),
        deleted_src_fs: Vec::new(),
        acl_snapshots: Vec::new(),
        descended_placements: std::collections::HashMap::new(),
        descendant_items: Default::default(),
        retained_sources: Default::default(),
        item_src_fs: Vec::new(),
    });
}

/// The multi-item version of [`write_created_item`] (#1365). Puts `(the item's key, the root the
/// item belongs to)` per item (#2492). The roots are a sequence with duplicate values removed
/// (several items may belong to the same root). The key is [`create_dirs_entry_key`].
fn write_created_items(ctx: &JobContext, items: Vec<(PathBuf, PathBuf)>, clean: bool) {
    *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
        virtual_trash_fs: None,
        trash_gone: Vec::new(),
        removed_sources: Default::default(),
        ensured_dirs: Default::default(),
        virtual_trashed: Vec::new(),
        links: Default::default(),
        items,
        clean,
        overwrote: false,
        overwritten: Vec::new(),
        move_source_retained: false,
        changed_any: false,
        deleted_paths: Vec::new(),
        deleted_src_fs: Vec::new(),
        acl_snapshots: Vec::new(),
        descended_placements: std::collections::HashMap::new(),
        descendant_items: Default::default(),
        retained_sources: Default::default(),
        item_src_fs: Vec::new(),
    });
}

fn unsupported_write_err() -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "File system does not support write operations",
    ))
}

fn unsupported_compress_err() -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "File system does not support compression operations",
    ))
}

fn unsupported_extract_err() -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "File system does not support extraction operations",
    ))
}

fn unsupported_link_err() -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "File system does not support link creation",
    ))
}

pub struct CreateDirJob {
    /// The **parent** of the creation destination (an FS boundary path). It is held without being
    /// joined with the name (#1855) — on flat-id file systems the parent id cannot be recovered from
    /// the joined spelling (Drive allows `/` and `\` in names).
    pub parent_path: PathBuf,
    /// The name of the folder to create. Even if it contains a separator it is not rejected here —
    /// whether to accept it is up to the FS.
    pub name: String,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for CreateDirJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_DIR
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        let created = w.create_dir(&self.parent_path, &self.name, self.hwnd)?;
        // Put **the place that was actually created** in the completion notification (#1412).
        // As the convention of [`WritableFileSystem::create_dir`] says, whoever puts a child inside
        // this must use this value as the parent, not the synthesized `{parent}/{name}` — for the
        // local FS it is the normalized path (drive-relative `X:new` → `X:\new`, #958), and for an
        // id-based cloud it is the newly assigned id; neither is known at submission. The route
        // that moves the selected items right after creation (#1412) looks this up as the
        // destination.
        //
        // The history side also fixes the `OperationRecord::Create` it records with this value
        // (#2344; `undo_controller::build_create_dir_record`). In a place that needs administrator
        // rights, the shell's re-creation can turn it into `名前 (2)`, so do not change the shape of
        // the `(parent, real path)` pair.
        write_created_item(ctx, &self.parent_path, created);
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let path = crate::domain::fs_boundary_path::join_child(&self.parent_path, &self.name);
        Some(OperationSubjects::new(
            [SubjectItem::of(self.name.clone(), &path)],
            None,
        ))
    }

    /// The result is `(parent, what was created)` (`write_created_item`), so the default matching
    /// does not hit. The synthesized `{parent}/{name}` is a path that does not exist on an id-based
    /// cloud, and even locally it can point to a different existing folder because of the shell's
    /// re-creation (`名前 (2)`, #2344). Replace it with what was created (the same as
    /// `CreateFileJob`; PR review P2).
    fn land_subjects(
        &self,
        subjects: &mut crate::application::operation_log::OperationSubjects,
        landed: &TransferUndoInfo,
    ) {
        if let Some((_, created)) = landed.items.first()
            && let Some(item) = subjects.items.first_mut()
        {
            let path = created.to_string_lossy().into_owned();
            // Do not derive the name from the path (on an id-based cloud it becomes an id). Keep the
            // declared name.
            item.path = path;
        }
    }
}

/// The result of the bulk folder-creation job (#1365). It is the material for the completion
/// toast; the job writes it and the presentation layer reads it when the completion notification
/// is received (shared through `Arc<Mutex<_>>`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateDirsOutcome {
    /// The total number of newly created folders (including intermediate ones).
    pub created: usize,
    /// The number of items that already existed down to the leaf.
    pub skipped: usize,
    /// The items that failed. `(display of the item (segments joined with `\`), error message)`.
    pub failed: Vec<(String, String)>,
    /// When there is only one item and it could be resolved down to the end, **the real path of
    /// each level** (in order of closeness to the parent; whether created or already existing).
    /// The "Open" and "Move selected items" that follow a hierarchy input of one item (`a\b\c`)
    /// use it as the destination — the Undo root (`transfer_undo`) is the topmost new level, so it
    /// cannot be used as the destination.
    ///
    /// It holds not only the end but also the intermediate levels because the locations on an
    /// id-based cloud (Google Drive / Box) are **a chain in which each ancestor has a real id**.
    /// If the intermediate levels were built by name, the place reached by going back with `..` or
    /// the breadcrumbs would enumerate a nonexistent id.
    pub chain: Option<Vec<PathBuf>>,
}

/// The result of creating one item (a sequence of hierarchy segments from the parent).
struct CreateDirsEntryResult {
    /// The number of levels newly created by this item.
    created: usize,
    /// The path of the first level that became new (the levels under it vanish together with it,
    /// so they are not counted).
    root: Option<PathBuf>,
    /// The cause of the failure. Even if some levels were created before it, `created` / `root`
    /// are valid.
    error: Option<AppError>,
    /// The real paths of the levels that could be resolved (in order of closeness to the parent).
    /// For an item that failed there is only a partial list.
    chain: Vec<PathBuf>,
}

/// A job that creates several hierarchical paths at once (#1365). Each item of `entries` is a
/// sequence of segments from the parent.
///
/// For each level it checks "does it already exist" with `resolve_existing` → `try_exists`, and
/// calls `create_dir` only for the levels that are missing. **The return value of `create_dir` is
/// used as the parent of the next level** — a synthetic path is invalid on an id-based FS (see the
/// similar note in [`CreateDirJob`]). The failure of one item does not stop the other items.
pub struct CreateDirsJob {
    /// The **parent** of the creation destination (an FS boundary path).
    pub parent_path: PathBuf,
    pub entries: Vec<Vec<String>>,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
    /// Where the result is handed over. Written when the job ends (whether it succeeded, failed or
    /// was canceled).
    pub outcome: Arc<std::sync::Mutex<CreateDirsOutcome>>,
}

impl CreateDirsJob {
    fn create_entry(
        &self,
        w: &dyn crate::domain::file_system::WritableFileSystem,
        segments: &[String],
    ) -> CreateDirsEntryResult {
        let mut result = CreateDirsEntryResult {
            created: 0,
            root: None,
            error: None,
            chain: Vec::with_capacity(segments.len()),
        };
        let mut current = self.parent_path.clone();
        for seg in segments {
            match self.step(w, &current, seg) {
                Ok((next, is_new)) => {
                    if is_new {
                        result.created += 1;
                        if result.root.is_none() {
                            result.root = Some(next.clone());
                        }
                    }
                    result.chain.push(next.clone());
                    current = next;
                }
                Err(e) => {
                    result.error = Some(e);
                    break;
                }
            }
        }
        result
    }

    /// Resolves `seg` under `dir`. The return value is `(the path of that level, whether it was
    /// newly created)`.
    fn step(
        &self,
        w: &dyn crate::domain::file_system::WritableFileSystem,
        dir: &std::path::Path,
        seg: &str,
    ) -> Result<(PathBuf, bool), AppError> {
        if let Some(p) = w.resolve_existing(dir, seg)? {
            // An id-based FS (Google Drive / Box) also returns a **file** of the same name. If it is
            // not a folder, nothing can be created under it (handled the same as the `try_exists`
            // branch below).
            if !self.fs.get_item(&p)?.is_dir() {
                return Err(AppError::AlreadyExists(seg.to_string()));
            }
            return Ok((p, false));
        }
        let target = crate::domain::fs_boundary_path::join_child(dir, seg);
        if self.fs.try_exists(&target)? {
            // If a file of the same name exists, nothing can be created under it.
            if !self.fs.get_item(&target)?.is_dir() {
                return Err(AppError::AlreadyExists(seg.to_string()));
            }
            return Ok((target, false));
        }
        match w.create_dir(dir, seg, self.hwnd) {
            Ok(created) => Ok((created, true)),
            // On a path-based FS the synthetic path is valid, so it can continue even if the folder
            // was created first because of a race. On an id-based one (an FS that needs the entity
            // before creation) the synthetic path is invalid, so it is treated as a failure.
            Err(AppError::AlreadyExists(_)) if !w.requires_create_before_write() => {
                Ok((target, false))
            }
            Err(e) => Err(e),
        }
    }
}

/// Whether `path` is `base` itself or under it (case-insensitive).
///
/// The duplicate removal at interpretation time is case-insensitive, but `A | a\b` remains as
/// separate items, and the second item walks the existing `A` by **the spelling of the input**
/// `a`. `Path::starts_with` is case-sensitive, so `…\a\b` is not seen as being under `…\A` and the
/// roots become nested (Undo deletes `A` first and loses sight of `a\b`).
fn is_within_ignoring_case(path: &std::path::Path, base: &std::path::Path) -> bool {
    let lower = |p: &std::path::Path| PathBuf::from(p.to_string_lossy().to_lowercase());
    lower(path).starts_with(lower(base))
}

/// The **identity key** of an item of a bulk creation (a sequence of segments from the parent)
/// (#2492). The path made by joining each segment onto `parent` in order with
/// [`join_child`](crate::domain::fs_boundary_path::join_child).
///
/// It is not a real path — with the shell's re-creation (#2344) the real path can become `A (2)`
/// and the like, and on an id-based FS a synthetic path is invalid. It is a key only so that the
/// side where the job puts it in the results and the side where the history looks up the item
/// produce the same value, and it is not used anywhere else.
pub(crate) fn create_dirs_entry_key(parent: &std::path::Path, segments: &[String]) -> PathBuf {
    segments.iter().fold(parent.to_path_buf(), |p, s| {
        crate::domain::fs_boundary_path::join_child(&p, s)
    })
}

impl FileJob for CreateDirsJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_DIRS
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        let mut outcome = CreateDirsOutcome::default();
        let mut roots: Vec<PathBuf> = Vec::new();
        // `(the item's key, the root the item belongs to)`. An item that created nothing and
        // belongs to no root is not put in.
        let mut items: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut first_error: Option<AppError> = None;
        let mut cancelled = false;
        for segments in &self.entries {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                cancelled = true;
                break;
            }
            let r = self.create_entry(w, segments);
            outcome.created += r.created;
            // What is under a root made by a previous item (`a\b` after `a`) is not counted as a
            // root. Undo sends each root to the Recycle Bin, so if they were put in nested, it
            // would look for `a\b` after `a` has already vanished and fail.
            let owner = match r.root {
                Some(root) => match roots
                    .iter()
                    .find(|known| is_within_ignoring_case(&root, known))
                {
                    Some(known) => Some(known.clone()),
                    None => {
                        roots.push(root.clone());
                        Some(root)
                    }
                },
                // An item that created nothing new (`a` after `a\x`) also belongs to a known root if
                // the levels it walked are under that root.
                None => r
                    .chain
                    .iter()
                    .find_map(|p| roots.iter().find(|known| is_within_ignoring_case(p, known)))
                    .cloned(),
            };
            if let Some(owner) = owner {
                items.push((create_dirs_entry_key(&self.parent_path, segments), owner));
            }
            if self.entries.len() == 1 && r.error.is_none() {
                outcome.chain = Some(r.chain);
            }
            match r.error {
                Some(e) => {
                    outcome.failed.push((segments.join("\\"), e.to_string()));
                    first_error.get_or_insert(e);
                }
                None if r.created == 0 => outcome.skipped += 1,
                None => {}
            }
        }
        // Write the results regardless of success, failure or cancellation. Unless the creation made
        // up to the midpoint is also left in the history, the next Undo would cancel the previous
        // operation (a break in strict reverse order).
        if !items.is_empty() {
            write_created_items(ctx, items, outcome.failed.is_empty());
        }
        *self
            .outcome
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = outcome;
        if cancelled {
            return Err(AppError::OperationCancelled);
        }
        match first_error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self.entries.iter().map(|segments| {
            let path = create_dirs_entry_key(&self.parent_path, segments);
            SubjectItem::of(segments.join("\\"), &path)
        });
        Some(OperationSubjects::new(items, None))
    }

    /// Does not use the default matching. The result is `(the item's key, the topmost new folder
    /// that holds the item)`, and the right side is not "the place it landed" — left at the default,
    /// it would write the topmost folder as the destination, like `C:\w\a\b → C:\w\a`. The item's
    /// path is left as declared (the sequence of levels fixed at submission).
    fn land_subjects(
        &self,
        _subjects: &mut crate::application::operation_log::OperationSubjects,
        _landed: &TransferUndoInfo,
    ) {
    }
}

/// A job that creates one empty file. **This job also resolves** the unique name
/// (`New File (2)` …).
///
/// The resolution is calls to `exists` / `resolve_existing`, which become synchronous HTTP on a
/// cloud FS. It was put on the presentation side (the UI thread) in #541, but on SharePoint a
/// single check, including the site/drive resolution, takes several round trips and loops more as
/// same-named items increase, so the UI froze for several seconds (#1079). After returning it to
/// the worker thread, **putting the path that was actually created in the completion notification**
/// ([`write_created_item`]) keeps the requirement of #541 that "Undo can identify the created
/// item". It is the real path that the FS returned, not a synthetic path, so it became accurate
/// even on id-based clouds (Box/GD).
pub struct CreateFileJob {
    pub parent_path: PathBuf,
    /// The **base name** of the file to create (normally `New File`). If the same name already
    /// exists, `(2)`, `(3)` … are appended to avoid the collision. Redo (#541) also passes the
    /// resolved name as the base, so if the same name has reappeared after Undo, a number is
    /// assigned on the safe side.
    pub base_name: String,
    pub fs: Arc<dyn FileSystem>,
    /// The parent window used when the shell shows its confirmation/elevation UI (#2344).
    pub hwnd: Option<isize>,
}

impl FileJob for CreateFileJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_FILE
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        let name = resolve_unique_name(&self.base_name, |n| {
            name_exists(self.fs.as_ref(), &self.parent_path, n)
        });
        let created = w.create_file(&self.parent_path, &name, self.hwnd)?;
        write_created_item(ctx, &self.parent_path, created);
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        // The unique-name resolution happens at execution time (it involves I/O), so here it is
        // declared by the base name, and what was actually created is swapped in by
        // `land_subjects`.
        let path = crate::domain::fs_boundary_path::join_child(&self.parent_path, &self.base_name);
        Some(OperationSubjects::new(
            [SubjectItem::of(self.base_name.clone(), &path)],
            None,
        ))
    }

    /// The result is `(parent, what was created)` (`write_created_item`), so the default matching
    /// does not hit. The item is replaced with what was created (the actual name, such as
    /// `New File (2).txt`).
    fn land_subjects(
        &self,
        subjects: &mut crate::application::operation_log::OperationSubjects,
        landed: &TransferUndoInfo,
    ) {
        if let Some((_, created)) = landed.items.first()
            && let Some(item) = subjects.items.first_mut()
        {
            *item = crate::application::operation_log::SubjectItem::named_by_path(created);
        }
    }
}

/// A job that creates a file from the shell's "New" template (#884). For local physical paths only
/// (writing the template's contents is done by `infrastructure::shell_new` with `std::fs`). `dest`
/// is a full path that the caller has already made unique.
pub struct CreateFromTemplateJob {
    pub template: crate::domain::shell_new::ShellNewTemplate,
    pub dest: PathBuf,
}

impl FileJob for CreateFromTemplateJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_FROM_TEMPLATE
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        match crate::infrastructure::shell_new::create_from_template(&self.template, &self.dest) {
            Ok(()) => Ok(()),
            Err(e) => {
                // If a half-made item was left behind because it could not be deleted, put it in the
                // results as a created item (so that the history can pick it up even on failure;
                // the same reason as `record_template_result`; a repeat of the PR#2694 review P2).
                if e.left_behind
                    && let Some(parent) = self.dest.parent()
                {
                    write_created_item(ctx, parent, self.dest.clone());
                }
                Err(e.error)
            }
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        Some(OperationSubjects::new(
            [SubjectItem::named_by_path(&self.dest)],
            None,
        ))
    }
}

/// Sorts the result of one item of a bulk file creation (#2678) into the results (`items`) and the
/// material for the completion toast (`outcome`). If it failed, returns that failure.
///
/// **Even on failure, an item that left a half-made item behind is put in the results**
/// (`TemplateCreateError::left_behind`). A destination for which even the cleanup deletion failed
/// may really exist as our own creation; if it were not put in, the change would leak out of the
/// history, and when all items failed in this form the next Undo would cancel a different earlier
/// operation (a repeat of the PR#2694 review P2). Undo sends the items that were put in to the
/// Recycle Bin. The way failures are counted does not change (the toast reports them as failures).
pub(crate) fn record_template_result(
    result: Result<(), crate::infrastructure::shell_new::TemplateCreateError>,
    dest: &std::path::Path,
    items: &mut Vec<(PathBuf, PathBuf)>,
    outcome: &mut CreateFilesOutcome,
) -> Result<(), AppError> {
    match result {
        Ok(()) => {
            outcome.created += 1;
            items.push((dest.to_path_buf(), dest.to_path_buf()));
            Ok(())
        }
        Err(e) => {
            if e.left_behind {
                items.push((dest.to_path_buf(), dest.to_path_buf()));
            }
            let name = dest
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            outcome.failed.push((name, e.error.to_string()));
            Err(e.error)
        }
    }
}

/// The result of the bulk file-creation job (#2678). It is the material for the completion toast;
/// the job writes it and the presentation layer reads it when the completion notification is
/// received (shared through `Arc<Mutex<_>>`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateFilesOutcome {
    /// The number of files newly created.
    pub created: usize,
    /// The items that failed. `(name, error message)`.
    pub failed: Vec<(String, String)>,
}

/// A job that creates files in bulk from a ShellNew template with a list of already fixed names
/// (#2678). For local physical paths only (the same as [`CreateFromTemplateJob`]). An existing name
/// is not overwritten (`create_from_template` returns a failure), and only that item is counted as
/// a failure while the job continues.
pub struct CreateFilesFromTemplateJob {
    pub template: crate::domain::shell_new::ShellNewTemplate,
    pub parent: PathBuf,
    pub names: Vec<String>,
    pub outcome: Arc<std::sync::Mutex<CreateFilesOutcome>>,
}

impl FileJob for CreateFilesFromTemplateJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_FILES_FROM_TEMPLATE
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let mut outcome = CreateFilesOutcome::default();
        let mut items: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut first_error: Option<AppError> = None;
        let mut cancelled = false;
        for name in &self.names {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                cancelled = true;
                break;
            }
            let dest = self.parent.join(name);
            let result =
                crate::infrastructure::shell_new::create_from_template(&self.template, &dest);
            if let Err(e) = record_template_result(result, &dest, &mut items, &mut outcome) {
                first_error.get_or_insert(e);
            }
        }
        // Write the results regardless of success, failure or cancellation (the creation made up to
        // the midpoint is also left in the history; the same as `CreateDirsJob`).
        if !items.is_empty() {
            write_created_items(ctx, items, outcome.failed.is_empty() && !cancelled);
        }
        *self
            .outcome
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = outcome;
        if cancelled {
            return Err(AppError::OperationCancelled);
        }
        match first_error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self
            .names
            .iter()
            .map(|name| SubjectItem::of(name.clone(), &self.parent.join(name)));
        Some(OperationSubjects::new(items, None))
    }
}

/// A job that creates shortcuts (`.lnk`) (#590). `items` is `(link target, full path of the .lnk
/// to create)`. For local physical paths only. COM is already initialized by the worker thread's
/// `ComScope`.
pub struct CreateShortcutsJob {
    pub items: Vec<(PathBuf, PathBuf)>,
}

impl FileJob for CreateShortcutsJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_SHORTCUTS
    }

    fn execute(&self, _ctx: &JobContext) -> Result<(), AppError> {
        for (target, lnk) in &self.items {
            crate::infrastructure::shortcut::create_shortcut(target, lnk)?;
        }
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self
            .items
            .iter()
            .map(|(_target, lnk)| SubjectItem::named_by_path(lnk));
        Some(OperationSubjects::new(items, None))
    }
}

/// Where to put one link (the result of conflict resolution).
enum LinkPlacement {
    /// Create anew under this name (no collision, or the alias of "keep both").
    Fresh(String),
    /// Replace an existing item ("Overwrite"). `existing` is the boundary path of the item to be
    /// replaced.
    Replace {
        existing: PathBuf,
        /// Whether the existing item is a real folder that is not a reparse point. Only a real
        /// folder is removed with `remove_empty_dir` (fails if it is not empty = the tree is not
        /// deleted).
        existing_is_plain_dir: bool,
    },
}

/// The path of the link that was created, and the record taken right after creation (`None` if it
/// could not be taken; #2369).
type LinkPlaced = (PathBuf, Option<LinkIdentity>);

/// Replaces an existing item with a link. It is done in an **order that does not lose the existing
/// item even if the creation fails** (PR#2095 review P1).
///
/// 1. Set the existing item aside by renaming it to a temporary name (`{name}.replaced`, which
///    does not collide with the existing one).
/// 2. Create the link under the freed name. On failure, put the set-aside item back under its
///    original name and return the error — `create_link` commonly fails for insufficient
///    privilege (1314), a different volume (17), and ordinary I/O, so in an order that deletes
///    the existing item first, "merely choosing overwrite deletes the existing item and leaves
///    nothing at the destination".
/// 3. Delete the set-aside item. A real folder uses `remove_empty_dir` (fails if not empty);
///    anything else (a file, a file link, a junction / symbolic link to a folder) uses a
///    permanent deletion without elevation ([`delete_permanently_without_elevation`]; #2368) —
///    reparse points are routed here because `remove_empty_dir` rejects reparse points as a
///    safety valve of #1402, and permanent deletion removes only the link itself
///    (`reparse_point_tests`). If it cannot be deleted, delete the link that was created, put the
///    set-aside item back under its original name and return the error (a folder with contents
///    remains without its tree being deleted).
///
/// When the restoration (the rollback of 2 and 3) fails, the original failure is wrapped in
/// [`AppError::LinkReplaceKeptAside`] and returned (#2359). The existing item remains under the
/// temporary name, so it is not lost, but if only the original failure (e.g. "Access is denied")
/// were returned, the user would have no way to know that their own file had changed to a
/// temporary name. That the restoration destination is occupied does happen in reality — when the
/// container of a junction was left behind because it could not be deleted (measurement;
/// `local_filesystem::link::create_junction`), or when another process created the same name
/// during the rollback. The restoration is a rename that does not overwrite (`MoveFileExW`), so if
/// it is occupied it fails with `AlreadyExists` (back when it went through the shell, it silently
/// became `名前 (2)` with `FOF_RENAMEONCOLLISION`).
///
/// # A link that could not be deleted in the rollback (#2362)
///
/// When even the link created is impossible to delete in the rollback of 3, the link blocks the
/// original name, so the restoration necessarily fails, and the temporary name of the existing
/// item is reported in the same way. **This link really exists, so it is returned to the caller in
/// the second element of the error** — the caller puts it in the Undo results (`created`) so that
/// it can be canceled. Without returning it, a "link that cannot be undone" would be left in the
/// user's hands. It is returned only when the deletion failed, the restoration also failed, and
/// either what is at the original name could be matched as the created link itself
/// ([`LinkPresence::InPlace`]), or the query failed and cannot decide
/// ([`LinkPresence::Unknown`]) but the record taken right after creation exists — because if the
/// restoration had succeeded, what is at that name is the existing item, and it could also be an
/// item that another process created after it vanished.
/// Even when undecidable, if the record exists it is put in, and at Undo time it is re-matched
/// against the record (#2369). An undecidable case without a record cannot be put in, because
/// there is no way to confirm the identity. The record returned is a `LinkIdentity`, returned in
/// the same form as the link's record on success. Undo only deletes the link, and the existing
/// item remains under the temporary name (the temporary name has been reported in the error). When
/// returning it, the reason the link could not be deleted is also put in the error's `link_left`,
/// and the message tells that what is at the original name is the created link (or, if
/// undecidable, "possibly remaining") (#2365 / #2369; whether it can be deleted by Undo is fixed
/// into `undoable` by the caller depending on whether it is a Redo; #2380).
///
/// Reachability has been measured (`elevation_probe::probe_link_replace_both_deletes_fail`): in a
/// place where the parent has an ACL that "allows creating but not deleting" and only the existing
/// item has an explicit permission, the created link inherits the parent's ACE, has no DELETE, and
/// cannot be deleted because the deletion does not elevate (`ItemsNotDeletedAccessDenied`;
/// previously the shell's elevation prompt appeared; #2368). If, after the set-aside, another
/// process opens the set-aside item without share-delete, 3 also fails with
/// `ItemsNotDeletedInUse`.
///
/// # The set-aside and the restoration do not elevate (#2347)
///
/// The rename is done with [`rename_without_elevation`]. Creating a link cannot be elevated through
/// a direct API (`docs/dev/specs/operations/elevation.md` §6), so if the set-aside were done by a
/// shell rename, in a place that needs administrator rights it would go "confirmation and UAC
/// (set-aside) → creation is denied access → confirmation and UAC (restoration)", and nothing
/// would happen even if the user approved twice (if the restoration is declined, the existing item
/// remains under the temporary name). With a rename that does not elevate, access is denied at the
/// set-aside, and it stops without touching the existing item.
///
/// The price: even in an unprotected place, when another process has the existing item open and it
/// cannot be renamed, it fails without showing the shell's retry UI (if it is in use, the holder
/// is named; #1348).
///
/// The deletion of the set-aside item and the deletion that removes the link created in the
/// rollback also do not elevate, for the same reason (#2368). Both use
/// [`delete_permanently_without_elevation`]. The normal permanent deletion retries an item left
/// by an access denial with the shell's elevation prompt (UAC), but approving cannot make the link
/// creatable, so it is meaningless here. The first pass (through the shell) is the same, so a
/// reparse point deletes only the link itself, and naming the holder when it is in use does not
/// change.
///
/// [`rename_without_elevation`]: crate::domain::file_system::WritableFileSystem::rename_without_elevation
/// [`delete_permanently_without_elevation`]: crate::domain::file_system::WritableFileSystem::delete_permanently_without_elevation
#[allow(clippy::too_many_arguments)]
fn replace_existing_with_link(
    w: &dyn crate::domain::file_system::WritableFileSystem,
    dest_fs: &dyn FileSystem,
    dest_dir: &std::path::Path,
    dest_name: &str,
    existing: &std::path::Path,
    existing_is_plain_dir: bool,
    target: &std::path::Path,
    kind: crate::domain::link::LinkKind,
) -> Result<LinkPlaced, (AppError, Option<(PathBuf, LinkIdentity)>)> {
    let backup_name = resolve_unique_name(&format!("{dest_name}.replaced"), |n| {
        name_exists(dest_fs, dest_dir, n)
    });
    w.rename_without_elevation(existing, &backup_name)
        .map_err(|e| (e, None))?;
    let backup = crate::domain::fs_boundary_path::join_child(dest_dir, &backup_name);
    // Put the set-aside item back under its original name and decide the error returned to the
    // user. If it cannot be put back, attach to `cause` the name under which the existing item
    // remains.
    let restore = |why: &str, cause: AppError| -> AppError {
        match w.rename_without_elevation(&backup, dest_name) {
            Ok(()) => cause,
            Err(e) => {
                log::error!(
                    "cannot roll back the replacement for link creation ({why}): could not put {} back as {}: {e} (original failure: {cause})",
                    backup.display(),
                    dest_name
                );
                AppError::LinkReplaceKeptAside {
                    name: dest_name.to_string(),
                    kept_as: backup_name.clone(),
                    cause: std::sync::Arc::new(cause),
                    link_left: None,
                }
            }
        }
    };

    let link = match w.create_link(dest_dir, dest_name, target, kind) {
        Ok(link) => link,
        Err(e) => return Err((restore("link creation failed", e), None)),
    };
    // The record used to check, when the link could not be deleted in the rollback, whether what is
    // at the original name is this link itself (#2362). `None` if it could not be taken (cannot
    // match = treated as undecidable). It is also used for the re-matching at Undo time, so it is
    // returned on success as well (#2369).
    let created = dest_fs
        .get_item(&link)
        .ok()
        .as_ref()
        .and_then(LinkIdentity::of);

    let removed = if existing_is_plain_dir {
        match w.remove_empty_dir(&backup) {
            Ok(EmptyDirRemoval::Removed) => Ok(()),
            Ok(EmptyDirRemoval::Unsupported) => Err(AppError::Io(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "File system cannot replace a directory with a link",
            ))),
            Err(e) => Err(e),
        }
    } else {
        w.delete_permanently_without_elevation(std::slice::from_ref(&backup))
    };
    if let Err(e) = removed {
        let link_removal_error = match w
            .delete_permanently_without_elevation(std::slice::from_ref(&link))
        {
            Ok(()) => None,
            Err(undo_err) => {
                log::error!(
                    "cannot roll back the replacement for link creation (the existing item could not be deleted): could not delete the created link {}: {undo_err}",
                    link.display()
                );
                Some(undo_err)
            }
        };
        let mut err = restore("the existing item could not be deleted", e);
        // If it could be put back, what is at that name is the existing item, so putting it in as a
        // link would make Undo send the existing item to the Recycle Bin. Only when it could not be
        // put back, check whether what is there is the created link itself.
        let presence = if link_removal_error.is_some()
            && matches!(err, AppError::LinkReplaceKeptAside { .. })
        {
            Some(link_presence(dest_fs, &link, created.as_ref()))
        } else {
            None
        };
        // Even when undecidable, put it in if the record exists (it is re-matched at Undo time;
        // #2369). If there is no record, do not put it in.
        let survivor = match (presence, created) {
            (Some(LinkPresence::InPlace | LinkPresence::Unknown), Some(identity)) => {
                Some((link, identity))
            }
            _ => None,
        };
        // The remaining link is put in the results, so the message also states that what is at the
        // original name is the created link (or, if undecidable, "possibly remaining") and the
        // reason it could not be deleted (#2365 / #2369). When it is not put in, it is not added.
        // Whether it can be deleted by Undo is decided by whether this is a Redo (the failure of a
        // Redo is not put in the history), so the caller fixes `undoable` (#2380).
        if survivor.is_some()
            && let (AppError::LinkReplaceKeptAside { link_left, .. }, Some(undo_err)) =
                (&mut err, link_removal_error)
        {
            *link_left = Some(crate::domain::error::LeftLink {
                cause: std::sync::Arc::new(undo_err),
                undoable: true,
                confirmed: presence == Some(LinkPresence::InPlace),
            });
        }
        return Err((err, survivor));
    }
    Ok((link, created))
}

/// Whether the link whose removal failed in the rollback still remains at the original name
/// (#2362 / #2369).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkPresence {
    /// There is an item that matches the record taken right after creation (the created link
    /// itself).
    InPlace,
    /// It is certainly absent, or it has been swapped for a different item.
    Gone,
    /// Cannot be decided (the query itself failed, or there is no record).
    Unknown,
}

/// Checks whether the link whose removal failed in the rollback remains at the original name
/// (#2362 / #2369).
///
/// **An `Err` from the deletion does not prove "it has not vanished"** (a shell failure is
/// returned before the check of what remains; `crud::run_delete_into`). If an item that another
/// process created under the same name after it vanished were put in, Undo would send it to the
/// Recycle Bin (Undo does not re-match the recorded path). So `created`, the record taken right
/// after creation, is matched against the current item with [`LinkIdentity::matches`]:
///
/// - The same item → [`LinkPresence::InPlace`].
/// - Certainly absent (`PathNotFound`) or a different item → [`LinkPresence::Gone`].
/// - The query itself failed, or there is no record (the current item cannot be matched) →
///   [`LinkPresence::Unknown`]. If the record exists, the caller leaves it to the re-matching at
///   Undo time and puts it in the results (#2369).
fn link_presence(
    dest_fs: &dyn FileSystem,
    link: &std::path::Path,
    created: Option<&LinkIdentity>,
) -> LinkPresence {
    let now = match dest_fs.get_item(link) {
        Ok(now) => now,
        Err(e) => {
            if matches!(e.root_cause(), AppError::PathNotFound(_)) {
                return LinkPresence::Gone;
            }
            log::warn!(
                "failed to query the link left by the rollback (cannot tell whether it remains): {}: {e}",
                link.display()
            );
            return LinkPresence::Unknown;
        }
    };
    match created {
        Some(created) if created.matches(&now) => LinkPresence::InPlace,
        Some(_) => LinkPresence::Gone,
        None => LinkPresence::Unknown,
    }
}

/// A job that creates links (symbolic links / hard links / junctions) (#1342).
///
/// The results are written **regardless of success or failure** (it relies on the contract that
/// `run_job` takes out `ctx.transfer_undo` regardless of the return value of `execute`. The reason
/// is the same as for [`BatchRenameJob`] — even on a mid-way failure the links created so far
/// really exist, so unless they are handed to the Undo infrastructure they can no longer be
/// canceled).
///
/// Overwrite replaces only when the existing item is a file, a link (reparse point) or an empty
/// folder, and makes a folder with contents fail (the tree is not deleted). The replacement is
/// done by [`replace_existing_with_link`] in an **order that does not lose the existing item even
/// if the creation fails**, and a request to replace the link target itself is refused with
/// [`AppError::LinkReplacesSource`].
pub struct CreateLinksJob {
    pub items: Vec<TransferSource>,
    pub dest_dir: PathBuf,
    pub dest_fs: Arc<dyn FileSystem>,
    pub mode: crate::domain::link::LinkMode,
    pub unattended: Option<UnattendedPolicy>,
    pub timestamp_tolerance: TimestampTolerance,
    /// Whether the results of a failed run (the links that could be created, and the links left by
    /// the rollback) are put in the Undo history (#2365). A normal creation is put in
    /// (`undo_controller::build_link_record`). A Redo is not — a failed Redo only returns the record
    /// to the redo side (`split_history_outcome`). If the remaining link were announced as
    /// "removable with Undo" even though it is not put in, Undo would do nothing or cancel a
    /// different operation.
    pub failure_recorded_for_undo: bool,
}

impl FileJob for CreateLinksJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_LINKS
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.dest_fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        if !w.supports_link_creation() {
            return Err(unsupported_link_err());
        }

        let mut conflict = ConflictResolver::for_policy(
            ctx.ui,
            self.items.len() > 1,
            self.unattended,
            self.timestamp_tolerance,
        );

        let total = self.items.len();
        let mut created: Vec<(PathBuf, PathBuf)> = Vec::new();
        // The record of each created link taken right after creation (#2369). A link for which it
        // could not be taken has no key.
        let mut identities: std::collections::HashMap<PathBuf, LinkIdentity> =
            std::collections::HashMap::new();
        let mut overwrote = false;
        // The paths of the links whose replacement succeeded (#2380).
        let mut overwritten: Vec<PathBuf> = Vec::new();
        let mut error = None;

        for (i, item) in self.items.iter().enumerate() {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                error = Some(AppError::OperationCancelled);
                break;
            }
            report_named_item_progress(ctx, total, i, item.name.clone());

            let dest_name: &str = item.dest_name.as_deref().unwrap_or(&item.name);

            let source_item = match item.fs.get_item(&item.path) {
                Ok(fi) => fi,
                Err(e) => {
                    error = Some(e);
                    break;
                }
            };
            let is_dir = source_item.is_dir();

            let placement = if name_exists(self.dest_fs.as_ref(), &self.dest_dir, dest_name) {
                let existing =
                    crate::domain::fs_boundary_path::join_child(&self.dest_dir, dest_name);
                let dest_item = self.dest_fs.get_item(&existing).ok();
                let info = if conflict.needs_conflict_info() {
                    let source = ConflictSide::of(&source_item);
                    let dest = dest_item.as_ref().map(ConflictSide::of).unwrap_or_default();
                    let info = ConflictInfo::new(dest_name, source, dest);
                    match &dest_item {
                        Some(fi) => info.with_dest_name(fi.name.clone()),
                        None => info,
                    }
                } else {
                    ConflictInfo::named(dest_name)
                };
                match conflict.resolve(&info) {
                    ConflictResolution::Overwrite => {
                        // **Do not replace the link target itself** (PR#2095 review P1). The initial
                        // destination of a single pane is the source's own folder, so choosing
                        // "Overwrite" at the default makes `existing` the selection source — for a
                        // hard link the original is deleted and the creation fails, and for a
                        // symbolic link the original turns into a self-referencing link. The
                        // identification of names is left to the FS (`canonicalize_path` brings
                        // them to the actual spelling).
                        let same_fs = is_same_filesystem(item.fs.as_ref(), self.dest_fs.as_ref());
                        if same_fs
                            && self.dest_fs.canonicalize_path(&existing)
                                == item.fs.canonicalize_path(&item.path)
                        {
                            error = Some(AppError::LinkReplacesSource(dest_name.to_string()));
                            break;
                        }
                        LinkPlacement::Replace {
                            existing,
                            existing_is_plain_dir: dest_item
                                .as_ref()
                                .is_some_and(|fi| fi.is_dir() && !fi.is_reparse_point()),
                        }
                    }
                    ConflictResolution::KeepBoth => {
                        LinkPlacement::Fresh(resolve_duplicate_name(dest_name, |n| {
                            name_exists(self.dest_fs.as_ref(), &self.dest_dir, n)
                        }))
                    }
                    ConflictResolution::Skip => continue,
                    ConflictResolution::Cancel => {
                        error = Some(AppError::OperationCancelled);
                        break;
                    }
                }
            } else {
                LinkPlacement::Fresh(dest_name.to_string())
            };

            let kind = self.mode.kind_for(is_dir);
            let outcome = match placement {
                LinkPlacement::Fresh(link_name) => w
                    .create_link(&self.dest_dir, &link_name, &item.path, kind)
                    .map(|link| {
                        let identity = self
                            .dest_fs
                            .get_item(&link)
                            .ok()
                            .as_ref()
                            .and_then(LinkIdentity::of);
                        (link, identity)
                    }),
                LinkPlacement::Replace {
                    existing,
                    existing_is_plain_dir,
                } => {
                    match replace_existing_with_link(
                        w,
                        self.dest_fs.as_ref(),
                        &self.dest_dir,
                        dest_name,
                        &existing,
                        existing_is_plain_dir,
                        &item.path,
                        kind,
                    ) {
                        // Count it as "overwrote" only when the replacement succeeded. On a failed
                        // run the existing item is left under its original name (or the temporary
                        // name if it could not be put back), so nothing has been lost.
                        Ok(placed) => {
                            overwrote = true;
                            // If what was replaced is a link that this job itself created (two
                            // sources of the same name were selected), only something it made
                            // itself was lost, and deleting the link now in place restores the
                            // original state. It is not counted as an overwrite that cannot be
                            // undone (#2380). A same name with a different spelling (case) does
                            // not match, so it is counted as an overwrite = tips toward the side
                            // that does not cancel.
                            if !created.iter().any(|(_, link)| *link == placed.0) {
                                overwritten.push(placed.0.clone());
                            }
                            Ok(placed)
                        }
                        // A link left because it could not be deleted in the rollback really
                        // exists, so even on failure it is put in the results so that Undo can
                        // delete it (#2362).
                        Err((mut e, survivor)) => {
                            // If a replacement under the same name succeeded earlier, that path
                            // is removed from the history (`build_link_record`), so the remaining
                            // link cannot be deleted by Undo either.
                            let mut recorded = self.failure_recorded_for_undo;
                            if let Some((link, identity)) = survivor {
                                recorded &= !overwritten.contains(&link);
                                identities.insert(link.clone(), identity);
                                created.push((item.path.clone(), link));
                            }
                            // The remaining link goes into the history separately from a replaced
                            // link of a different name (`build_link_record` removes only the
                            // replaced ones; #2380). The failure of a Redo is not put in the Undo
                            // history in the first place, so the message does not promise that it
                            // can be "removed with Undo" (#2365, self-review M1 / PR#2378 P2).
                            if !recorded
                                && let AppError::LinkReplaceKeptAside {
                                    link_left: Some(left),
                                    ..
                                } = &mut e
                            {
                                left.undoable = false;
                            }
                            Err(e)
                        }
                    }
                }
            };
            match outcome {
                Ok((link, identity)) => {
                    // Do not leave the record of the link at the same path (this job's own link,
                    // replaced by a source of the same name). If an old record remained when the
                    // new one could not be taken, the Undo matching would judge the link now in
                    // place as "swapped" and drop it from the history without deleting it (#2380,
                    // PR#2400 P2).
                    match identity {
                        Some(identity) => identities.insert(link.clone(), identity),
                        None => identities.remove(&link),
                    };
                    created.push((item.path.clone(), link));
                }
                Err(e) => {
                    error = Some(e);
                    break;
                }
            }
        }

        *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: super::LinkUndoFacts {
                identities,
                settled: Vec::new(),
                overwritten,
            },
            items: created,
            clean: error.is_none() && !overwrote,
            overwrote,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        });

        match error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        transfer_subjects(&self.items, Some(&self.dest_dir))
    }
}

pub struct RenameJob {
    pub target: PathBuf,
    pub new_name: String,
    /// What the new name is (the Undo restores via `RestoreName`; #2366).
    pub intent: crate::domain::file_system::RenameIntent,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for RenameJob {
    fn op_type(&self) -> usize {
        file_op::RENAME
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        // Run it as a single-item `rename_batch` and, if the FS knows the actual destination,
        // receive it (#2353). For collision avoidance the shell on the local FS may append
        // `b (2).txt`, and an Undo by the planned name would rename someone else's file that it
        // collided with. The default implementation merely calls `rename` and the behavior is the
        // same.
        let outcome = w.rename_batch(
            &[(self.target.clone(), self.new_name.clone())],
            self.intent,
            self.hwnd,
            None,
            None,
        );
        // If the FS does not know the actual destination, do not put it in (do not build the
        // planned path here; the UI side uses the planned value).
        if outcome.renamed.contains(&0)
            && let Some(actual) = outcome.actual_paths.get(&0)
        {
            *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
                virtual_trash_fs: None,
                trash_gone: Vec::new(),
                removed_sources: Default::default(),
                ensured_dirs: Default::default(),
                virtual_trashed: Vec::new(),
                links: Default::default(),
                items: vec![(self.target.clone(), actual.clone())],
                clean: outcome.error.is_none(),
                overwrote: false,
                overwritten: Vec::new(),
                move_source_retained: false,
                changed_any: false,
                deleted_paths: Vec::new(),
                deleted_src_fs: Vec::new(),
                acl_snapshots: Vec::new(),
                descended_placements: std::collections::HashMap::new(),
                descendant_items: Default::default(),
                retained_sources: Default::default(),
                item_src_fs: Vec::new(),
            });
        }
        match outcome.error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        // The job does not hold the display name from before the rename, so the new name is used
        // for `name`.
        let to = match self.target.parent() {
            Some(parent) => crate::domain::fs_boundary_path::join_child(parent, &self.new_name),
            None => PathBuf::from(&self.new_name),
        };
        Some(OperationSubjects::new(
            [SubjectItem::renamed(
                self.new_name.clone(),
                &self.target,
                &to,
            )],
            None,
        ))
    }
}

/// Runs a batch rename as a single job (#934, parent #43). The executable (`Ok`) items of the
/// [`RenamePlan`] computed beforehand are renamed together with [`batch_rename::apply_plan`], and
/// on partial failure the part that could be renamed is kept (#544; no automatic rollback).
/// Whether it stops at a failure or continues with the rest depends on the FS — locally it is a
/// single shell operation, and if the user skips, the rest continues (#2346).
///
/// The recording of "1 batch = 1 operation" on the Undo stack is handled by the caller (the dialog,
/// #935), which reuses the inverse-operation list of [`batch_rename::apply_plan`], so this job
/// sticks to execution only (it puts only success or failure in the completion notification).
pub struct BatchRenameJob {
    pub plan: crate::application::batch_rename::RenamePlan,
    /// What the new name is (the Undo restores via `RestoreName`; #2366).
    pub intent: crate::domain::file_system::RenameIntent,
    pub fs: Arc<dyn FileSystem>,
    /// The parent window of the elevation prompt (the shell's "Administrator permission is
    /// required") (#2346).
    pub hwnd: Option<isize>,
}

impl FileJob for BatchRenameJob {
    fn op_type(&self) -> usize {
        file_op::BATCH_RENAME
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // Unless progress is notified, the progress dialog is not created and the cancel button on
        // it does not appear either (= a batch rename of a large number of items cannot be
        // interrupted), so always pass ctx.progress.
        let outcome = crate::application::batch_rename::apply_plan(
            &self.fs,
            &self.plan,
            self.intent,
            self.hwnd,
            Some(ctx.cancellation_token),
            Some(ctx.progress),
        );
        // Carry the `(old path, new path)` pairs that were actually renamed to the Undo
        // infrastructure (#935). The point is to write them out **regardless of success or
        // failure**, so that on a mid-way cancel or a partial failure the successful part can be
        // canceled as one batch. Without this, a half-renamed state would not remain in the
        // history, and the next Undo would cancel "the operation before that one" (a break in
        // strict reverse order).
        //
        // This relies on the contract that `run_job` does `take()` on `ctx.transfer_undo`
        // regardless of the return value of `execute` and puts it in the completion notification
        // (the same reason copy/move run `undo.finish()` before the `?`). Changing this to "carry
        // only on success" would also break this job's cancellation handling at the same time.
        *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: outcome
                .undo
                .entries
                .iter()
                .map(|e| (e.old_path.clone(), e.new_path.clone()))
                .collect(),
            clean: outcome.error.is_none(),
            // A rename does not overwrite (collisions are already excluded by the plan) and has
            // nothing to do with a source remaining after a move.
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        });
        match outcome.error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self
            .plan
            .applicable()
            .map(|e| SubjectItem::renamed(e.old_name.clone(), &e.old_path, &e.new_path));
        Some(OperationSubjects::new(items, None))
    }
}

/// Folds the outcome of a bulk-change job (attributes / timestamps) into a single error
/// (#2668 / #2672).
///
/// `failures` is `(display name, error)`. `untried` holds the display names of the items that were
/// not tried because the connection was lost, and they are appended to the end of the names as
/// items that could not be changed (they are not included in the cause-identity `mixed`). `wrap`
/// builds the aggregate error from `(names, cause, mixed)`.
pub(super) fn bulk_change_result(
    single: bool,
    mut failures: Vec<(String, AppError)>,
    untried: Vec<String>,
    cancelled: bool,
    wrap: fn(String, Arc<AppError>, bool) -> AppError,
) -> Result<(), AppError> {
    // Failures take priority. Items left unprocessed by a cancellation are the result of the
    // user's own action, so they are not reported. If there is only one target, the user already
    // knows which item it is, so the original error (and its original severity) is returned
    // without wrapping. The list of names is needed only for multiple targets.
    if single && let Some((_, e)) = failures.pop() {
        return Err(e);
    }
    if !failures.is_empty() {
        // Compare the identity of the cause by the content after substitution. With `message_key`
        // alone, `Io` errors with different OS codes (vanished / in use) would be folded into one
        // sentence as the same cause.
        let first = failures[0].1.as_detail();
        let mixed = failures.iter().any(|(_, e)| e.as_detail() != first);
        let names = crate::domain::error::summarize_names(
            failures
                .iter()
                .map(|(n, _)| n.clone())
                .chain(untried.iter().cloned()),
        );
        let cause = failures.remove(0).1;
        return Err(wrap(names, Arc::new(cause), mixed));
    }
    if cancelled {
        return Err(AppError::OperationCancelled);
    }
    Ok(())
}

/// Uses the last element of the path as the display name (the whole path if there is none). On
/// flat-ID cloud paths the last element is the ID, so a route that can carry a display name uses
/// that instead.
fn path_display_name(p: &std::path::Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

/// A job that changes the attributes of multiple targets in bulk (#939).
///
/// Each `(path, attribute value, mask)` means "of that path's attributes, set only the bits of
/// `mask` to the attribute value". The bits outside `mask` keep the actual attributes at the time
/// of application — so that even if the values in the list or in the Undo record are stale, the
/// compression and encryption that the operation did not touch are not dragged in (#1464). Undo /
/// Redo also call the same job with only the bits that operation changed as the mask.
///
/// Items that fail are skipped, the job continues, and the failures are aggregated and returned
/// (#2668). Undo covers only the part that could be applied.
pub struct ChangeAttributesJob {
    pub entries: Vec<(PathBuf, u32, u32)>,
    pub fs: Arc<dyn FileSystem>,
}

impl FileJob for ChangeAttributesJob {
    fn op_type(&self) -> usize {
        file_op::CHANGE_ATTRIBUTES
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        let total = self.entries.len();
        let mut applied: Vec<PathBuf> = Vec::new();
        let mut failures: Vec<(String, AppError)> = Vec::new();
        let mut cancelled = false;
        for (i, (path, attributes, mask)) in self.entries.iter().enumerate() {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                cancelled = true;
                break;
            }
            report_item_progress(ctx, total, i, path);
            match w.set_attributes_masked(path, *attributes, *mask) {
                Ok(()) => applied.push(path.clone()),
                Err(e) => failures.push((path_display_name(path), e)),
            }
        }
        write_applied_subset(ctx, applied, failures.is_empty() && !cancelled);
        bulk_change_result(
            self.entries.len() == 1,
            failures,
            Vec::new(),
            cancelled,
            |names, cause, mixed| AppError::AttributesNotChanged {
                names,
                cause,
                mixed,
            },
        )
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self
            .entries
            .iter()
            .map(|(path, _, _)| SubjectItem::named_by_path(path));
        Some(OperationSubjects::new(items, None))
    }
}

/// A job that deletes the `Zone.Identifier` (Mark of the Web) of the selected items in bulk
/// (#1373).
pub struct UnblockJob {
    /// The starting points that the submitting side took from the selection. A file is itself; a
    /// folder is recursed into its descendants.
    pub roots: Vec<PathBuf>,
    pub fs: Arc<dyn FileSystem>,
    /// The number of streams actually deleted (the count of times `remove_zone_identifier` returned
    /// `Ok(true)`).
    pub removed: Arc<std::sync::atomic::AtomicUsize>,
}

impl UnblockJob {
    /// Scans under `dir` depth-first and pushes the target paths into `targets` (the same shape as
    /// `ApplyViewPropsJob::walk`). The folder itself is also made a target, but it does not descend
    /// into a folder that is a reparse point (to avoid junction cycles).
    ///
    /// **An enumeration failure (access denied, etc.) is noted in `error`, for a starting point or
    /// for a descendant alike, and the scan continues.** If a failure among the descendants were
    /// silently skipped as `ApplyViewPropsJob::walk` does, the descendants of that branch would not
    /// enter `targets` at all while the job succeeded, and the completion side would show the
    /// success toast "unblocked" — the user could not tell that the `Zone.Identifier` of that
    /// branch remained (PR#2180 review P1). Only a cancellation makes the return value `Err`.
    fn walk(
        &self,
        dir: &std::path::Path,
        ctx: &JobContext,
        targets: &mut Vec<PathBuf>,
        error: &mut Option<AppError>,
    ) -> Result<(), AppError> {
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Err(AppError::OperationCancelled);
        }
        let mut sink = crate::domain::file_system::VecSink::default();
        match self
            .fs
            .list_directory(dir, &mut sink, Some(ctx.cancellation_token))
        {
            Ok(()) => {}
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            // Note the branch that could not be read and continue (the result becomes a failure).
            Err(e) => {
                *error = Some(e);
                return Ok(());
            }
        }
        for item in sink.items {
            if item.file_type == crate::domain::file_system::FileType::ParentDir {
                continue;
            }
            targets.push(item.path.clone());
            // The total is unknown until the scan completes, so show the number found in a single
            // dialog (without an item-count bar) (the same shape as `ApplyViewPropsJob::walk`;
            // revealed with total_items=1 and processed_items>0).
            (ctx.progress)(ProgressInfo {
                total_items: 1,
                processed_items: targets.len(),
                total_bytes: 0,
                processed_bytes: 0,
                current_item_name: crate::fl!("unblock-progress-collecting", count = targets.len()),
                byte_scope: ByteProgressScope::Item,
            });
            // Do not recurse into a reparse point (directory junction / symlink / volume mount
            // point).
            if item.is_dir() && !item.is_reparse_point() {
                self.walk(&item.path, ctx, targets, error)?;
            }
        }
        Ok(())
    }
}

impl FileJob for UnblockJob {
    fn op_type(&self) -> usize {
        file_op::UNBLOCK_ITEMS
    }

    /// The deletion is excluded from Undo (re-creating a `Zone.Identifier` is a pointless
    /// operation), so unlike the attribute/timestamp change jobs it does not call
    /// `write_applied_subset` — "how far it got" for an operation that cannot be rolled back is not
    /// mixed into the Undo history. Even when an error occurs it does not abort, and processes the
    /// collected targets to the end (there is no reason to stop the unblocking of other targets
    /// because of one failure).
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        if !w.supports_zone_identifier_removal() {
            return Err(AppError::Unsupported);
        }

        // 1. Collect: a file is itself; a folder is recursed into its descendants (the folder
        //    itself is also a target).
        //
        // An enumeration failure (access denied, etc.), for a starting point or for a descendant
        // alike, **neither stops the job here nor stays silent**. There are several starting
        // points, and just because one cannot be read there is no reason not to unblock the other
        // starting points or even that folder's own stream (`ApplyViewPropsJob::walk` stops at a
        // failure of the starting point because it has only one). The failure is noted in `error`,
        // the job proceeds to the deletion phase, and returns it as the result (the success toast
        // is not shown). Only a cancellation exits immediately.
        let mut targets: Vec<PathBuf> = Vec::new();
        let mut error = None;
        for root in &self.roots {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                return Err(AppError::OperationCancelled);
            }
            match self.fs.get_item(root) {
                Ok(item) if item.is_dir() => {
                    targets.push(root.clone());
                    if !item.is_reparse_point() {
                        self.walk(root, ctx, &mut targets, &mut error)?;
                    }
                }
                // When `get_item` returns `Err` or the item is a file, only that path is made the
                // target. If it has vanished, the deletion side merely returns `Ok(false)`.
                _ => targets.push(root.clone()),
            }
        }

        // 2. Delete: continue to the end without aborting, and return the last error seen
        //    (including one from the collection phase).
        let total = targets.len();
        for (i, path) in targets.iter().enumerate() {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                error = Some(AppError::OperationCancelled);
                break;
            }
            report_item_progress(ctx, total, i, path);
            match w.remove_zone_identifier(path) {
                Ok(true) => {
                    self.removed
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                Ok(false) => {}
                Err(e) => error = Some(e),
            }
        }
        match error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self.roots.iter().map(|p| SubjectItem::named_by_path(p));
        Some(OperationSubjects::new(items, None))
    }
}

/// The delete job (#563 / #862 / #1757 / #1764).
///
/// # Why each item holds its FS
///
/// A single selection in a cross-aggregated list (`tag://{id}`, #1318) **can span** local and
/// cloud. It receives [`TransferSource`], regroups with [`group_by_src_fs`], and calls the bulk
/// delete per FS — the same shape copy/move took in #1644. A single-FS caller builds it with
/// [`TransferSource::all_from`], so neither the cost nor the number of calls of the conventional
/// route changes.
pub struct DeleteJob {
    /// The deletion targets. Each item holds `(path, display name, source FS)`. The display name is
    /// for the progress dialog (#467). `rel_dir` has no meaning for a deletion (there is no
    /// destination), so it is not looked at.
    pub items: Vec<TransferSource>,
    pub hwnd: Option<isize>,
    /// Whether this is a permanent deletion that does not go through the Recycle Bin (#862). When
    /// true, no means of restoration remains, so the material for restoration (the path inside the
    /// Recycle Bin) is not put in the completion notification — only the mark that "the entity
    /// vanished" is put in, and relying on it an `Opaque` is pushed to the history (#1757 /
    /// #1758).
    pub permanent: bool,
    /// The Virtual Trash policy (#1434). When `Some`, among normal deletions the items for which
    /// the FS declared
    /// [`supports_virtual_trash`](crate::domain::file_system::WritableFileSystem::supports_virtual_trash)
    /// are moved to the local set-aside folder, neither to the shell's Recycle Bin nor permanently
    /// deleted. **It does not apply to a permanent deletion (`permanent`)** — an operation the user
    /// chose with "it need not be restorable".
    pub virtual_trash: Option<crate::domain::virtual_trash::VirtualTrashPolicy>,
}

impl DeleteJob {
    /// Splits the group's items into "those set aside to the Virtual Trash" and "those deleted as
    /// before" (#1434). What is under the set-aside folder is not set aside (in portable use, when
    /// the set-aside destination is on removable media, deleting the contents of the set-aside
    /// folder would set them aside nested into itself).
    fn split_virtual(
        &self,
        writable: &dyn crate::domain::file_system::WritableFileSystem,
        paths: Vec<PathBuf>,
        names: Vec<String>,
    ) -> (Vec<PathBuf>, Vec<String>, Vec<PathBuf>, Vec<String>) {
        let Some(policy) = self.virtual_trash.as_ref().filter(|_| !self.permanent) else {
            return (Vec::new(), Vec::new(), paths, names);
        };
        let (mut vp, mut vn, mut rp, mut rn) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for (path, name) in paths.into_iter().zip(names) {
            // Neither what is under the set-aside folder nor its ancestors are set aside. Setting
            // an ancestor aside would try to carry the set-aside folder itself into its own
            // subtree (when the exe's folder is deleted in portable use).
            if writable.supports_virtual_trash(&path)
                && !crate::domain::virtual_trash::is_under_root(&path, &policy.root)
                && !crate::domain::virtual_trash::is_under_root(&policy.root, &path)
            {
                vp.push(path);
                vn.push(name);
            } else {
                rp.push(path);
                rn.push(name);
            }
        }
        (vp, vn, rp, rn)
    }
}

impl FileJob for DeleteJob {
    fn op_type(&self) -> usize {
        file_op::DELETE_ITEMS
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // The deletion is regrouped and called per FS, but **neither success/failure nor the
        // results are closed per group**. Even if it fails midway, what was deleted up to that point
        // is gone — exiting early with `?` would leave the results out of the history, and the `Z`
        // right after would cancel the unrelated previous operation (#1720 / #1758). The loop is run
        // in a closure that closes over the mutable borrow, and the result is captured before being
        // written.
        //
        // The FS boundary's `delete_items` has the contract "all items if `Ok`" and **cannot express
        // a partial failure within a group**. That is why `delete_items_partial`, which carries the
        // results, is called (#1764).
        //
        // `trashed` and `changed_any` have different roles (#1757):
        //
        // - `trashed` … **the material for restoration**. Only a local FS that can capture the path
        //   inside the Recycle Bin returns it.
        // - `deleted` … **the identity of what vanished**. It is filled even for a deletion that has
        //   no material, and the history narrowing and the tag following read it.
        // - `changed_any` … **the mark of a real change**. It is set even for a real change whose
        //   identity cannot be named. If "did it vanish" were measured by the number captured, a
        //   successful cloud deletion would turn into "nothing happened".
        let mut trashed: Vec<(PathBuf, PathBuf)> = Vec::new();
        // The `(original path, set-aside destination)` pairs set aside to the Virtual Trash
        // (#1434). The slot is separate from `trashed` because the way to restore differs (that one
        // is the shell's `undelete`; this one is a restoring transfer from the set-aside
        // destination).
        let mut virtual_trashed: Vec<(PathBuf, PathBuf)> = Vec::new();
        let virtual_trash_fs = self
            .virtual_trash
            .as_ref()
            .filter(|_| !self.permanent)
            .map(|p| super::SourceFs(p.local_fs.clone()));
        let mut deleted_paths: Vec<PathBuf> = Vec::new();
        // The source FS of each entry, in the same order and count as `deleted_paths` (#2073).
        let mut deleted_src_fs: Vec<super::SourceFs> = Vec::new();
        let mut changed_any = false;
        let groups = group_by_src_fs(&self.items);
        // If there are several source FSs, the inverse operation (`restore_items`) cannot be thrown
        // at a single FS. The decision also exists on the submitting side
        // (`PendingDelete::from_sources`), but it is tipped twice (handled the same as
        // `TransferUndoAccumulator::note_src_fs_count`). **The number captured is not looked at** —
        // since it became a form that records only the results, missed items are absorbed not here
        // but by the reconciliation in `build_delete_record` (#1764).
        let clean = groups.len() == 1;
        let result = (|| -> Result<(), AppError> {
            for group in groups {
                let fs = group.fs.clone();
                // A deletion has no destination, so there is no destination name either (#1479).
                let (paths, names, _) = group.split();
                let Some(writable) = fs.as_writable() else {
                    return Err(unsupported_write_err());
                };
                let (vpaths, vnames, paths, names) = self.split_virtual(writable, paths, names);
                if let Some(policy) = self.virtual_trash.as_ref()
                    && !vpaths.is_empty()
                {
                    let (outcome, vresult) = super::virtual_trash_jobs::trash_into_virtual(
                        ctx, policy, &fs, &vpaths, &vnames, self.hwnd,
                    );
                    // A partially deleted folder (some of its descendants vanished) is also a real
                    // change. It does not go into the record, but it must not be allowed to skip
                    // over the history (a pillar of #1757).
                    changed_any |= !outcome.trashed.is_empty() || outcome.partial;
                    for (src, _) in &outcome.trashed {
                        deleted_paths.push(src.clone());
                        deleted_src_fs.push(super::SourceFs(fs.clone()));
                    }
                    virtual_trashed.extend(outcome.trashed);
                    vresult?;
                }
                if paths.is_empty() {
                    continue;
                }
                let (outcome, group_result) = if self.permanent {
                    // Permanent deletion (#862). No path inside the Recycle Bin is produced, so
                    // there is no material for restoration, and the caller (the UI) does not
                    // register an Undo context either. **Even when something is lost, the fact
                    // that it was "lost" is recorded** (a pillar of #1757 / #541).
                    writable.delete_items_permanently_partial(
                        &paths,
                        Some(&names),
                        self.hwnd,
                        Some(ctx.progress),
                        Some(ctx.cancellation_token),
                    )
                } else {
                    writable.delete_items_partial(
                        &paths,
                        Some(&names),
                        self.hwnd,
                        Some(ctx.progress),
                        Some(ctx.cancellation_token),
                    )
                };
                changed_any |= outcome.deleted_any;
                deleted_src_fs.extend(std::iter::repeat_n(
                    super::SourceFs(fs.clone()),
                    outcome.deleted.len(),
                ));
                deleted_paths.extend(outcome.deleted);
                trashed.extend(outcome.trashed.into_iter().map(|t| (t.src, t.trash)));
                group_result?;
            }
            Ok(())
        })();
        *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
            links: Default::default(),
            item_src_fs: Vec::new(),
            items: trashed,
            clean,
            // A delete has neither an overwrite nor a source remaining after a move (#544).
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any,
            deleted_paths,
            deleted_src_fs,
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            virtual_trash_fs: virtual_trash_fs.filter(|_| !virtual_trashed.is_empty()),
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed,
        });
        result
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        transfer_subjects(&self.items, None)
    }
}

/// The Undo of link creation (sends the created links to the Recycle Bin; #2369).
///
/// The op_type is `DELETE_ITEMS`, the same as for a deletion. The entity is "sent to the Recycle
/// Bin and vanishes", which is a deletion itself, and this puts the handling of the completion
/// notification (the history narrowing and the tag following read `deleted_paths`) on top of the
/// existing deletion.
///
/// Before deleting, an item that has a record ([`LinkIdentity`]) is matched against the current
/// item (done on the job side, so it does not block the UI). If it is the same item, it is sent.
/// One that has been swapped for a different item, or is certainly absent, is not deleted and is
/// treated as settled (`links.settled`). One whose query failed is not deleted and is not put in
/// `settled` either (it can be deleted by another Undo after the connection returns). An item
/// without a record is sent without matching (as before), but if it is certainly absent it is
/// treated as settled.
///
/// If the deletion itself fails, that failure is returned (taking priority over the notification of
/// swaps and holds). The held items remain in the record and are matched again at the next Undo,
/// and the items that had been swapped move to the redo side as settled — neither loses state; only
/// this time's message is lost.
pub struct UndoLinksJob {
    pub items: Vec<(PathBuf, Option<LinkIdentity>)>,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for UndoLinksJob {
    fn op_type(&self) -> usize {
        file_op::DELETE_ITEMS
    }

    /// The results are written regardless of success or failure (the same as `DeleteJob`; even if it
    /// fails midway, what was deleted is gone).
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let mut to_delete: Vec<PathBuf> = Vec::new();
        let mut absent: Vec<PathBuf> = Vec::new();
        let mut replaced: Vec<PathBuf> = Vec::new();
        let mut held: Vec<PathBuf> = Vec::new();
        let mut cancelled = false;
        for (i, (link, identity)) in self.items.iter().enumerate() {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                // The rest has not been checked, so it is neither deleted nor treated as settled.
                held.extend(self.items[i..].iter().map(|(p, _)| p.clone()));
                cancelled = true;
                break;
            }
            // Items without a record are queried too. Judging absence does not need the identity,
            // and handing something certainly absent to the deletion ends in failure and does not
            // get settled — the existence check before submission was removed (`target_paths`), so
            // unless it is picked up here the record keeps failing at the head of the undo and can
            // no longer reach older operations (#561).
            match (identity, self.fs.get_item(link)) {
                (_, Err(e)) if matches!(e.root_cause(), AppError::PathNotFound(_)) => {
                    absent.push(link.clone());
                }
                // Without a record it cannot be matched, so it is sent as before (a query failure is
                // also left to the deletion to judge).
                (None, _) => to_delete.push(link.clone()),
                (Some(identity), Ok(now)) if identity.matches(&now) => {
                    to_delete.push(link.clone());
                }
                (Some(_), Ok(_)) => replaced.push(link.clone()),
                (Some(_), Err(e)) => {
                    log::warn!(
                        "Undo of links: the query failed, so it is left without deleting: {}: {e}",
                        link.display()
                    );
                    held.push(link.clone());
                }
            }
        }

        let mut trashed: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut deleted_paths: Vec<PathBuf> = Vec::new();
        let mut deleted_src_fs: Vec<super::SourceFs> = Vec::new();
        let mut changed_any = false;
        let mut delete_result: Result<(), AppError> = Ok(());
        if !to_delete.is_empty() {
            if let Some(writable) = self.fs.as_writable() {
                let names: Vec<String> = to_delete.iter().map(|p| item_file_name(p)).collect();
                let (outcome, result) = writable.delete_items_partial(
                    &to_delete,
                    Some(&names),
                    self.hwnd,
                    Some(ctx.progress),
                    Some(ctx.cancellation_token),
                );
                changed_any = outcome.deleted_any;
                deleted_src_fs.extend(std::iter::repeat_n(
                    super::SourceFs(self.fs.clone()),
                    outcome.deleted.len(),
                ));
                deleted_paths = outcome.deleted;
                trashed.extend(outcome.trashed.into_iter().map(|t| (t.src, t.trash)));
                delete_result = result;
            } else {
                delete_result = Err(unsupported_write_err());
            }
        }

        let mut settled = deleted_paths.clone();
        settled.extend(absent);
        settled.extend(replaced.iter().cloned());
        *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: super::LinkUndoFacts {
                identities: std::collections::HashMap::new(),
                settled,
                overwritten: Vec::new(),
            },
            item_src_fs: Vec::new(),
            items: trashed,
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any,
            deleted_paths,
            deleted_src_fs,
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
        });

        delete_result?;
        if cancelled {
            return Err(AppError::OperationCancelled);
        }
        if replaced.is_empty() && held.is_empty() {
            return Ok(());
        }
        let names = |paths: &[PathBuf]| {
            crate::domain::error::summarize_names(paths.iter().map(|p| item_file_name(p)))
        };
        Err(AppError::LinkUndoIncomplete {
            replaced: names(&replaced),
            held: names(&held),
        })
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self
            .items
            .iter()
            .map(|(link, _)| SubjectItem::named_by_path(link));
        Some(OperationSubjects::new(items, None))
    }
}

/// The last name of the path (for display and progress). The whole path if it cannot be taken.
fn item_file_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// A job that restores items sent to the Recycle Bin to their original paths (the inverse of the
/// Undo of Delete; #541).
///
/// The restoration is done with `ShellActionFileSystem::restore_items` (via IContextMenu) for an FS
/// that has a shell (local), and otherwise with `restore_trashed` of an FS that can restore its
/// server-side trash by ID (`supports_trash_restore`; Google Drive, #2712). For an FS with neither
/// capability, an unsupported error is returned.
pub struct RestoreItemsJob {
    /// The restoration key (with `restore_trashed` it is [`TrashedItem::trash`]; on the shell route
    /// it is the path inside the Recycle Bin).
    pub paths: Vec<PathBuf>,
    /// The original paths before deletion, in the same order as `paths` (the [`TrashedItem::src`] of
    /// `restore_trashed`). For a record whose length does not match, the key is put into `src` as
    /// it is (equivalent to `trash == src`). The shell route does not use it.
    pub origins: Vec<PathBuf>,
    /// The display names in the same order as `paths` (for the progress of `restore_trashed`; #467).
    /// `None` for a record whose length does not match.
    pub names: Option<Vec<String>>,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for RestoreItemsJob {
    fn op_type(&self) -> usize {
        file_op::RESTORE_ITEMS
    }

    /// The results of the shell route may be discarded. This route is dedicated to the Undo of a
    /// deletion, and the history is decided by the pending context from submission time
    /// (`apply_completion` consumes it, so it does not fall to `Opaque`; #1784).
    ///
    /// The `restore_trashed` route (#2712) puts the per-item results in `transfer_undo` — to move
    /// what could be restored to Redo and remove from the record what is not in the Recycle Bin
    /// either (`split_trash_restore_undo`).
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        if let Some(s) = self.fs.as_shell_actionable() {
            return s.restore_items(&self.paths, self.hwnd).1;
        }
        match self.fs.as_writable() {
            Some(w) if w.supports_trash_restore() => {
                // **Restore in the reverse order of the deletion** (#2713). When a parent and its
                // child are put in the same deletion, the child vanishes first, so restoring in
                // the same order would find the parent still in the Recycle Bin and the child's
                // restoration would get a 404 (OneDrive personal), dropping it from the record as
                // "can no longer be restored". The results are matched by key, so the order does
                // not affect the outcome.
                //
                // When the length of `origins` does not match (normally it does not happen because
                // `subset` aligns them), the key is put into `src`. What can be restored this way is
                // only an FS whose key is the original path itself (Google Drive / Box); the others
                // fail at the precheck or at the restoration and remain in the record.
                let items: Vec<TrashedItem> = self
                    .paths
                    .iter()
                    .enumerate()
                    .rev()
                    .map(|(i, trash)| TrashedItem {
                        src: if self.origins.len() == self.paths.len() {
                            self.origins[i].clone()
                        } else {
                            trash.clone()
                        },
                        trash: trash.clone(),
                    })
                    .collect();
                let names: Option<Vec<String>> = self
                    .names
                    .as_ref()
                    .map(|n| n.iter().rev().cloned().collect());
                let (outcome, result) = w.restore_trashed(
                    &items,
                    names.as_deref(),
                    Some(ctx.progress),
                    Some(ctx.cancellation_token),
                );
                *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
                    // The history matching (`split_trash_restore_undo`) is done by key, so
                    // `(key, key)`.
                    items: outcome
                        .restored
                        .iter()
                        .map(|p| (p.clone(), p.clone()))
                        .collect(),
                    clean: true,
                    changed_any: !outcome.restored.is_empty(),
                    trash_gone: outcome.gone,
                    ..Default::default()
                });
                result
            }
            _ => Err(unsupported_write_err()),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        // The display name cannot be derived from the path on a cloud's flat ids, so if it was
        // carried, use it.
        let names = self.names.as_ref().filter(|n| n.len() == self.paths.len());
        let items = self.paths.iter().enumerate().map(|(i, path)| match names {
            Some(names) => SubjectItem::of(names[i].clone(), path),
            None => SubjectItem::named_by_path(path),
        });
        Some(OperationSubjects::new(items, None))
    }
}

/// A job that restores all items in the Recycle Bin to their original paths (#1326).
///
/// It is separate from [`RestoreItemsJob`] because the way the targets are decided differs — that
/// one targets the set of paths captured at deletion time, while this one targets **the contents
/// of the Recycle Bin at execution time**. If the UI side enumerated first and then passed the
/// paths, that enumeration (measured at over 3,300 items) would run on the UI thread (#1571).
pub struct RestoreAllItemsJob {
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for RestoreAllItemsJob {
    fn op_type(&self) -> usize {
        file_op::RESTORE_ITEMS
    }

    /// **Puts the results in the completion notification** (#1784). Unlike [`RestoreItemsJob`],
    /// this route has no pending context, so whether to push to the history is decided by the
    /// completion notification side. `success` therefore cannot stand in for a real change — this
    /// command **can be run even on an empty Recycle Bin** (`needs_recycle_bin`), and `undelete`
    /// returns `Ok` even when the collision dialog is canceled. The decision is shaped so that
    /// `UndoController::has_mutation_evidence` looks only at `changed_any`.
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(shell) = self.fs.as_shell_actionable() else {
            return Err(unsupported_write_err());
        };
        let (outcome, result) = shell.restore_all_items(self.hwnd);
        *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            // It has no inverse operation (`Opaque`), so no material is needed. Only the mark of a
            // real change is carried.
            items: Vec::new(),
            clean: false,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: outcome.restored_any,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        });
        result
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        // The targets are the contents of the Recycle Bin at execution time and are not known at
        // submission.
        Some(crate::application::operation_log::OperationSubjects::default())
    }
}

pub struct CopyJob {
    /// The copy targets. Each item holds `(path, display name, source FS)`, and a selection that
    /// spans several FSs is supported too.
    pub items: Vec<TransferSource>,
    pub dest: PathBuf,
    pub dest_fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
    /// The adjustment applied to the access rights of the copy destination after the transfer
    /// (#1583). A value resolved from the settings; the default is
    /// [`AclAction::SystemDefault`](crate::domain::acl::AclAction::SystemDefault) = do nothing.
    pub acl: crate::domain::acl::AclAction,
    /// Whether to align the modification times of the created folders with the source (#1486). A
    /// value resolved from the settings; the default is `false` (the current behavior = they get
    /// the transfer time).
    pub preserve_dir_timestamps: bool,
    /// The default action of the unattended mode (#1448). A value resolved from the settings;
    /// `None` is the current behavior = confirm at every collision.
    pub unattended: Option<crate::domain::job_ui::UnattendedPolicy>,
    /// The tolerance within which modification times are regarded as "the same time" (#1485). It
    /// affects the "newer" mark in the overwrite confirmation dialog. The unattended mode's "keep
    /// the newer" **does not look at this** (see `domain::job_ui::keep_newer`).
    pub timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    /// Whether to re-read and compare the source and destination after copying (#1387).
    pub verify: bool,
}

impl FileJob for CopyJob {
    fn op_type(&self) -> usize {
        file_op::COPY_ITEMS
    }

    fn resource_keys(&self) -> Vec<ResourceKey> {
        transfer_keys(
            self.items
                .iter()
                .map(|item| (item.fs.as_ref(), item.path.as_path())),
            self.dest_fs.as_ref(),
            &self.dest,
        )
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // The list of items that were not carried (#1904). **Written out to ctx regardless of
        // success or failure** — it is precisely in a failed transfer that "which ones remained"
        // is needed. It is **prepared before the expansion** so that the reparse points the descent
        // (#1984) did not descend into and the folders whose enumeration failed can be put in it —
        // without that, the feature that is supposed to gather the descendants would silently miss
        // some of them.
        let mut unfinished = super::UnfinishedRows::new();

        // Expand the descendants of the marked folders into one item per file (#1984). The point is
        // to place this **before the grouping**; the reason is in the documentation of the
        // `flatten_descend` module. If there is no descent instruction the item list is returned
        // as is = the cost of the conventional transfer does not change.
        let expansion = super::flatten_descend::expand_descended(
            &self.items,
            ctx.progress,
            ctx.cancellation_token,
            &mut unfinished,
            &crate::infrastructure::item_metadata::MetadataResolver,
        )?;
        // In a copy it is correct for the source to remain, so the source folders that were opened
        // (#2029) are not used and are discarded — only `MoveJob` calls the cleanup
        // (`remove_emptied_sources`).
        let super::flatten_descend::DescendExpansion {
            items,
            placements,
            opened: _,
            ensure_dirs,
        } = expansion;

        // Whether a transfer with an include mask ends without carrying even one item (#2577). If it
        // is empty although nothing was missed, the UI tells with a toast that the approved
        // transfer did nothing (`TransferReport::nothing_matched`).
        let nothing_matched = self.items.iter().any(|s| s.include_mask().is_some())
            && items.is_empty()
            && unfinished.is_empty();

        // Share one ConflictResolver across the whole job so that "overwrite all / skip all"
        // extends to every group. In the unattended mode (#1448) the resolver answers immediately
        // by the policy and never asks the delegate.
        //
        // **The count is the one after the expansion** (#1984). Even for a flatten copy submitted
        // with a single folder, if what is actually carried is 50 files, "Apply to all" must be
        // offered — judged by the count at submission, the user would answer the same confirmation
        // 50 times.
        let mut conflict = ConflictResolver::for_policy(
            ctx.ui,
            items.len() > 1,
            self.unattended,
            self.timestamp_tolerance,
        );

        // Aggregate "the destinations actually created" for the Undo infrastructure (#560). When it
        // spans several src_fs groups, it is not completed within a single FS, so it is treated as
        // irreversible.
        let mut undo = TransferUndoAccumulator::new();
        undo.note_descended(placements);
        let groups = group_transfer_items(&items);
        undo.note_src_fs_count(distinct_src_fs_count(&groups));
        // The cache of creation destinations for the intermediate folders made by the
        // hierarchy-preserving copy (#1645). Shared across the whole job, so that a common prefix is
        // created only once.
        let mut dir_cache = std::collections::HashMap::new();
        // The targets of the post-copy verification (#1387). For each group, gather the pairs of
        // files that were actually written. It is held outside the closure, so even if the transfer
        // fails midway, what could be carried remains.
        let mut verify_targets: Vec<crate::application::copy_verify::VerifyTargets> = Vec::new();

        // So that the completed destinations can be carried to the Undo infrastructure even on a
        // mid-way failure, `undo.finish()` is always run at the end regardless of the result (#544).
        // An early return with `?` would skip finish and lose the partial results, so the loop is
        // run in a closure that closes over the mutable borrow, and finish runs after the result is
        // captured. The number of groups the transfer loop **started** (counted at the point it
        // passes `ensure_dest_subdir`). When it stops on a failure, the groups after that have never
        // been tried (#2638).
        let reached = std::cell::Cell::new(0usize);
        let result = (|| -> Result<(), AppError> {
            // A folder whose contents were all excluded by the exclusion expansion (#1406) has no
            // items to carry, so only the container is created at the destination ahead of the
            // groups (the creation destinations are shared with the same cache as the groups).
            for rel_dir in &ensure_dirs {
                ensure_dest_subdir(self.dest_fs.as_ref(), &self.dest, rel_dir, &mut dir_cache)?;
            }
            for (gi, group) in groups.iter().enumerate() {
                let src_fs = group.fs.clone();
                let rel_dir = group.rel_dir.clone();
                // The real destination of this group. If the relative hierarchy is empty it is
                // `self.dest` itself (the conventional route).
                let dest = ensure_dest_subdir(
                    self.dest_fs.as_ref(),
                    &self.dest,
                    &rel_dir,
                    &mut dir_cache,
                )?;
                reached.set(gi + 1);
                let (paths, names, dest_names) = group.split();
                if use_native_transfer(src_fs.as_ref(), self.dest_fs.as_ref()) {
                    // The folders' modification times are captured **before** the transfer (#1486;
                    // the reason is in the function's documentation).
                    let dir_times = capture_native_dir_times(
                        self.preserve_dir_timestamps,
                        src_fs.as_ref(),
                        self.dest_fs.as_ref(),
                        &paths,
                        ctx.cancellation_token,
                    );
                    // A native transfer within the same instance. The local FS captures and returns
                    // the real destinations and whether anything was overwritten (Undo is possible),
                    // while the cloud and the like return an empty Vec (capture unsupported =
                    // excluded from Undo). `add_native` judges a count mismatch, an overwrite and a
                    // descent (a merge into an existing folder, #2528) as irreversible.
                    //
                    // **Take in the results first even on failure** (#1720). Exiting early with `?`
                    // would leave the items that were actually transferred out of the history, and
                    // the Undo right after would cancel the unrelated previous operation. The same
                    // shape as the streaming route below (`(outcomes, res)`).
                    let (outcome, res) = src_fs
                        .as_writable()
                        .map(|w| {
                            w.copy_items_partial(
                                &paths,
                                Some(&names),
                                Some(&dest_names),
                                &dest,
                                self.hwnd,
                                &mut conflict,
                                Some(ctx.progress),
                                Some(ctx.cancellation_token),
                                self.verify,
                            )
                        })
                        .unwrap_or_else(|| {
                            (NativeCopyOutcome::default(), Err(unsupported_write_err()))
                        });
                    let NativeCopyOutcome {
                        dests,
                        reproduced_dir_times,
                        unfinished: not_transferred,
                        verify_pairs,
                        server_copied,
                    } = outcome;
                    unfinished.extend(&src_fs, not_transferred);
                    // The targets of the post-copy verification (#1387). A transfer whose landing
                    // cannot be named (a server-side copy) is reported as "unverified".
                    // - `Some(list)`: **only the items actually sent** that the FS noted. If items
                    //   skipped because of a collision were also put in, things that were not
                    //   carried would become problem rows. Even if the transfer fails midway, what
                    //   could be sent is reported (the success of `res` is not asked).
                    // - `None`: an FS that does not note them. Tipping to the safe side, if the
                    //   transfer succeeded all of `paths` are made "unverified" (skips are included,
                    //   but that is better than silently succeeding). On `Err` nothing is put in —
                    //   a failure before the transfer also returns `None`, so it cannot be told
                    //   apart from what was sent.
                    if self.verify {
                        match verify_pairs {
                            Some(pairs) => verify_targets.push(
                                crate::application::copy_verify::VerifyTargets::Pairs {
                                    src_fs: src_fs.clone(),
                                    pairs,
                                },
                            ),
                            None => {
                                let (srcs, names): (Vec<PathBuf>, Vec<String>) = match server_copied
                                {
                                    Some(list) => {
                                        // The display name is looked up by position from `names`,
                                        // which is in the same order as `paths`.
                                        let names = list
                                            .iter()
                                            .filter_map(|c| {
                                                paths
                                                    .iter()
                                                    .position(|p| p == c)
                                                    .map(|i| names[i].clone())
                                            })
                                            .collect();
                                        (list, names)
                                    }
                                    None if res.is_ok() => (paths.clone(), names.clone()),
                                    None => (Vec::new(), Vec::new()),
                                };
                                if !srcs.is_empty() {
                                    verify_targets.push(
                                        crate::application::copy_verify::VerifyTargets::NotVerifiable {
                                            src_fs: src_fs.clone(),
                                            srcs,
                                            names,
                                        },
                                    );
                                }
                            }
                        }
                    }
                    // The access-rights adjustment (#1583) is done **on the results of the
                    // finished transfer**. Even if the transfer failed midway, the destinations of
                    // what could be carried already exist, so it is handled the same way.
                    let (_snapshots, acl_res) =
                        adjust_transfer_acl(self.dest_fs.as_ref(), &dests, &self.acl);
                    // Like the permissions, **on the results of what finished being carried**. A
                    // folder's modification time advances at the moment a child is written, so this
                    // point, after the shell has written everything, is the first position where it
                    // takes effect (#1486).
                    restore_native_dir_times(self.dest_fs.as_ref(), &paths, &dir_times, &dests);
                    // The route where the destination FS reproduced the hierarchy (#1854). The
                    // cleanup of an overwrite (the rename from the temporary name) is also finished
                    // inside `copy_items_partial`, so the direction is that **this overwrites again
                    // the time the rename advanced** (a Google Drive rename moves the modification
                    // time; #1845).
                    restore_reproduced_dir_times(
                        self.preserve_dir_timestamps,
                        self.dest_fs.as_ref(),
                        &reproduced_dir_times,
                    );
                    undo.add_native(&src_fs, &paths, dests);
                    // The transfer's error is propagated with priority. "It is not at the
                    // destination" is the matter to fix first, and a permission mismatch can be
                    // said only about the items that could be carried.
                    res.and(acl_res)?;
                } else {
                    // Between different FSs, or within the same FS that does not support native
                    // transfer, copy by streaming. The name is not needed because the cross_fs side
                    // takes it from the FileItem.
                    //
                    // A copy out of an archive is a route the user started explicitly, so asking
                    // for the key is fine (#2187). It is not passed to the native-transfer arm (the
                    // `use_native_transfer` side above) — that one requires `as_writable()`. An
                    // archive (ZIP) became writable in #1477, but `supports_native_transfer =
                    // false`, so it does not come to the native-transfer arm.
                    let password_source = ctx.archive_password.map(|store| {
                        crate::application::archive_password::JobArchivePassword::new(store, ctx.ui)
                    });
                    let src_fs_for_undo = src_fs.clone();
                    let verify_cell = std::cell::RefCell::new(Vec::new());
                    let (outcomes, not_transferred, res) = cross_fs_copy_items(
                        paths,
                        Some(&names),
                        Some(&dest_names),
                        src_fs,
                        dest,
                        self.dest_fs.clone(),
                        ctx.progress,
                        Some(ctx.cancellation_token),
                        &mut conflict,
                        self.preserve_dir_timestamps,
                        password_source
                            .as_ref()
                            .map(|s| s as &dyn crate::domain::file_system::ArchivePasswordSource),
                        self.verify.then_some(&verify_cell),
                    );
                    undo.add_streaming(&src_fs_for_undo, &outcomes);
                    unfinished.extend(&src_fs_for_undo, not_transferred);
                    // Even for a failed group, the pairs written up to that point are pushed before
                    // `res?`.
                    if self.verify {
                        verify_targets.push(
                            crate::application::copy_verify::VerifyTargets::Pairs {
                                src_fs: src_fs_for_undo,
                                pairs: verify_cell.into_inner(),
                            },
                        );
                    }
                    res?;
                }
            }
            Ok(())
        })();

        // The subsequent groups have never been tried (#2638). If it stopped on a failure, put them
        // in the list as not attempted. **A cancellation is not put in** (the same convention as
        // #2632 — the user stopped it). The decision uses the `result` of the transfer loop, before
        // the verification. Only once at the merge point, not at each `?`.
        if let Err(e) = &result
            && !matches!(e, AppError::OperationCancelled)
        {
            untried_group_rows(&groups[reached.get()..], &mut unfinished);
        }

        undo.finish(&conflict, ctx);
        // The post-copy verification (#1387). Done **after the transfer**, on what could be
        // carried. Even if the transfer failed midway, the files that could be written are
        // compared (the failure itself is reported by the list and the result). If it was
        // canceled, no verification is done either — the user wanted to stop.
        //
        // A cancellation of the verification is returned as a cancellation of the job. The Undo
        // record has already been finished by the `finish` above, so what was carried remains
        // cancelable.
        let result = if self.verify && !matches!(result, Err(AppError::OperationCancelled)) {
            let password_source = ctx.archive_password.map(|store| {
                crate::application::archive_password::JobArchivePassword::new(store, ctx.ui)
            });
            let (issues, verify_res) = crate::application::copy_verify::verify_targets(
                verify_targets,
                self.dest_fs.as_ref(),
                password_source
                    .as_ref()
                    .map(|s| s as &dyn crate::domain::file_system::ArchivePasswordSource),
                Some(ctx.cancellation_token),
                ctx.progress,
            );
            unfinished.append(issues);
            result.and(verify_res)
        } else {
            result
        };
        // The list is written to a **separate slot** from the Undo record (#1904). `undo.finish`
        // drops the record if there was even one overwrite, but the list must be shown precisely
        // for such a transfer.
        //
        // `sources` is the item list **after the expansion** (#1984). The descent aggregation
        // expands folders into their descendant files at the entrance, so the top-level items from
        // there on are not in the list at submission time — the list the job actually handled is
        // passed so that the list's retry can find the owner.
        let (unfinished, unfinished_src_fs) = unfinished.into_parts();
        *ctx.transfer_report.borrow_mut() = Some(super::TransferReport {
            unfinished,
            unfinished_src_fs,
            sources: items,
            nothing_matched,
        });
        result
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        transfer_subjects(&self.items, Some(&self.dest))
    }
}

/// Refuses a self-move of an archive (#1477). The cross-FS (streaming) arm of `MoveJob` calls it
/// before the transfer.
///
/// Returns `Err` (nothing is carried) if any source falls under either of the following —
///
/// 1. The destination is a physical archive, and the source is **that archive file itself or a
///    folder containing it**. After writing the archive as an entry, the source (the physical
///    archive) would be deleted, and the archive would be lost along with it.
/// 2. The source and the destination are **the same archive** (they may be different instances),
///    and the source's parent is the same as the destination (a move in place), or the destination
///    is the source itself or under it. If the source is deleted after writing itself to the same
///    entry, the only entry vanishes. An item that gets a different name at the destination
///    (`dest_name`) is a rename in place, so it is not refused even if the parent is the same.
fn refuse_archive_self_move(
    src_fs: &dyn FileSystem,
    dest_fs: &dyn FileSystem,
    paths: &[PathBuf],
    names: &[String],
    dest_names: &[Option<String>],
    dest: &std::path::Path,
) -> Result<(), AppError> {
    use crate::domain::error::ErrorDetail;
    use crate::domain::file_system::{is_same_store, physical_path_contains};
    let Some(archive) = dest_fs.backing_file() else {
        return Ok(());
    };
    if paths.iter().any(|p| physical_path_contains(p, archive)) {
        return Err(AppError::ArchiveError(ErrorDetail::key(
            "error-detail-archive-move-into-itself",
        )));
    }
    if !is_same_store(src_fs, dest_fs) {
        return Ok(());
    }
    // Archive-internal paths are aligned to `/` separators with the leading and trailing
    // separators dropped.
    let norm = |p: &std::path::Path| {
        p.to_string_lossy()
            .replace('\\', "/")
            .trim_matches('/')
            .to_string()
    };
    let dest_norm = norm(dest);
    let onto_itself = paths.iter().enumerate().any(|(i, p)| {
        let src_norm = norm(p);
        let parent = src_norm.rsplit_once('/').map_or("", |(parent, _)| parent);
        let renamed = match (dest_names.get(i), names.get(i)) {
            (Some(Some(dn)), Some(n)) => dn != n,
            _ => false,
        };
        (parent == dest_norm && !renamed)
            || dest_norm == src_norm
            || dest_norm.starts_with(&format!("{src_norm}/"))
    });
    if onto_itself {
        return Err(AppError::ArchiveError(ErrorDetail::key(
            "error-detail-move-onto-itself",
        )));
    }
    Ok(())
}

pub struct MoveJob {
    /// The move targets. Each item holds `(path, display name, source FS)`, and a selection that
    /// spans several FSs is supported too.
    pub items: Vec<TransferSource>,
    pub dest: PathBuf,
    pub dest_fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
    /// The adjustment applied to the access rights of the move destination after the transfer
    /// (#1583). A forward move gets the value resolved from the settings; **the restoring transfer
    /// of an Undo gets [`AclAction::Restore`]** (it writes back through the same single route).
    ///
    /// [`AclAction::Restore`]: crate::domain::acl::AclAction::Restore
    pub acl: crate::domain::acl::AclAction,
    /// Whether to align the modification times of the created folders with the source (#1486). The
    /// convention is the same as [`CopyJob`].
    pub preserve_dir_timestamps: bool,
    /// The default action of the unattended mode (#1448). The convention is the same as
    /// [`CopyJob`]. **The restoring transfer of an Undo is always `None`** (so that the
    /// cancellation does not become a second destruction).
    pub unattended: Option<crate::domain::job_ui::UnattendedPolicy>,
    /// The tolerance of modification times (#1485). The convention is the same as [`CopyJob`].
    pub timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    /// Whether to compare the source and destination before deleting the source and delete the
    /// source only of the items that matched (#2621). **The restoring transfer of an Undo is always
    /// `false`**.
    pub verify: bool,
}

impl MoveJob {
    /// For a verified move, whether the native move of the source FS rewrites the contents (= it
    /// becomes a copy and a delete) (#2621). If true, it is routed to
    /// [`move_by_verified_native_copy`](Self::move_by_verified_native_copy).
    fn rewrites_on_native_move(
        &self,
        src_fs: &Arc<dyn FileSystem>,
        paths: &[PathBuf],
        dest: &std::path::Path,
    ) -> bool {
        self.verify
            && src_fs
                .as_writable()
                .is_some_and(|w| w.native_move_rewrites_data(paths, dest))
    }

    /// Performs a native move across volumes as "copy with the shell → compare → delete only the
    /// sources that matched" (#2621).
    ///
    /// The copy is left to the shell (the OS's overwrite confirmation and merging are the same as
    /// for a copy). What may be deleted is only those top-level items that **arrived at the
    /// destination** and belong neither to the rows that were not carried (skipped, failed,
    /// unknown) nor to the problem rows of the comparison. If one child of a folder was skipped,
    /// that folder's source is kept (the shell's [Skip] returns as success, so the outcome is
    /// looked at in the per-item rows).
    #[allow(clippy::too_many_arguments)]
    fn move_by_verified_native_copy(
        &self,
        ctx: &JobContext,
        src_fs: &Arc<dyn FileSystem>,
        paths: Vec<PathBuf>,
        names: Vec<String>,
        dest_names: Vec<Option<String>>,
        dest: PathBuf,
        conflict: &mut ConflictResolver,
        undo: &mut TransferUndoAccumulator,
        unfinished: &mut super::UnfinishedRows,
    ) -> Result<(), AppError> {
        let Some(w) = src_fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        // Capture the folders' modification times before the transfer (#1486; the same as copy).
        let dir_times = capture_native_dir_times(
            self.preserve_dir_timestamps,
            src_fs.as_ref(),
            self.dest_fs.as_ref(),
            &paths,
            ctx.cancellation_token,
        );
        let (outcome, copy_res) = w.copy_items_partial(
            &paths,
            Some(&names),
            Some(&dest_names),
            &dest,
            self.hwnd,
            conflict,
            Some(ctx.progress),
            Some(ctx.cancellation_token),
            true,
        );
        let NativeCopyOutcome {
            dests,
            unfinished: not_transferred,
            verify_pairs,
            ..
        } = outcome;

        // From here on the sources are handled in the **normalized spelling**. The record
        // (`add_native`) is built from `d.src` = the spelling the shell transfer normalized, and the
        // retention check of the tag following (`is_source_retained`) compares by exact match, so
        // marking with the spelling at submission would make a source that was kept be read as
        // "moved".
        let normalize = crate::domain::virtual_path::normalize_path_buf;
        let name_by_path: std::collections::HashMap<PathBuf, String> = paths
            .iter()
            .map(|p| normalize(p))
            .zip(names.iter().cloned())
            .collect();
        let landed: std::collections::HashSet<PathBuf> =
            dests.iter().map(|d| normalize(&d.src)).collect();
        let (on_dest, not_landed): (Vec<PathBuf>, Vec<PathBuf>) = paths
            .iter()
            .map(|p| normalize(p))
            .partition(|p| landed.contains(p));
        // Of the top-level items that arrived at the destination, those that have no row of items
        // that were not carried. The ones that have one are "the destination was made but the
        // source remains too".
        let (copied, incomplete) = sources_cleared_by_verify(on_dest, &not_transferred, true);
        undo.mark_sources_retained(src_fs, &incomplete);
        // Top-level items that appear neither in the landings nor in the rows of items that were not
        // carried. The unattended mode (skip, keep both) **descended** into the same-named folder at
        // the destination and carried the children individually, and there is no landing of the
        // top item itself (`expand_colliding_folders`). With a shell move the descended shell would
        // also be cleaned up, but here it is a copy, so even after carrying the children the source
        // remains entirely. **Do not leave it silently** — mark that it was kept, and show it in the
        // list.
        let reported: std::collections::HashSet<PathBuf> = not_transferred
            .iter()
            .map(|u| normalize(&u.top_src))
            .collect();
        let descended: Vec<PathBuf> = not_landed
            .into_iter()
            .filter(|p| !reported.contains(p))
            .collect();
        undo.mark_sources_retained(src_fs, &descended);
        unfinished.extend(src_fs, not_transferred);
        // If the transfer itself failed or was interrupted, that error tells that it did not arrive
        // (no row is added).
        if copy_res.is_ok() {
            unfinished.extend(
                src_fs,
                descended
                    .into_iter()
                    .map(|p| crate::domain::file_system::UnfinishedItem {
                        name: name_by_path
                            .get(&p)
                            .cloned()
                            .unwrap_or_else(|| p.to_string_lossy().into_owned()),
                        top_src: p.clone(),
                        src: p,
                        rel_dir: Vec::new(),
                        kind: crate::domain::file_system::UnfinishedKind::NotVerified,
                        landed_name: None,
                    }),
            );
        }

        // Permissions and times are applied to the results of what finished being carried (the same
        // as copy). Adjust with the move's setting value and note the pre-adjustment state in the
        // history (the same as the native-move arm).
        let (snapshots, acl_res) = adjust_transfer_acl(self.dest_fs.as_ref(), &dests, &self.acl);
        undo.add_acl_snapshots(snapshots);
        restore_native_dir_times(self.dest_fs.as_ref(), &paths, &dir_times, &dests);
        undo.add_native(src_fs, &paths, dests);

        // If the pairs could not be noted, nothing can be compared — leave everything as
        // "unverified" (the safe side).
        let target = match verify_pairs {
            Some(pairs) => crate::application::copy_verify::VerifyTargets::Pairs {
                src_fs: src_fs.clone(),
                pairs,
            },
            None => crate::application::copy_verify::VerifyTargets::NotVerifiable {
                src_fs: src_fs.clone(),
                names: copied
                    .iter()
                    .map(|c| {
                        name_by_path
                            .get(c)
                            .cloned()
                            .unwrap_or_else(|| c.to_string_lossy().into_owned())
                    })
                    .collect(),
                srcs: copied.clone(),
            },
        };
        let (copied, verify_res) = self.verify_before_delete(
            ctx,
            src_fs,
            target,
            copied,
            matches!(copy_res, Err(AppError::OperationCancelled)),
            // The source is local (not an archive), so no key is asked for.
            None,
            undo,
            unfinished,
        );
        let del_res = self.delete_moved_sources(ctx, src_fs, copied, &name_by_path, undo);
        copy_res.and(acl_res).and(verify_res).and(del_res)
    }

    /// Compares **before** deleting the sources and returns only the sources that may be deleted
    /// (#2621). In the returned `Result`, only a cancellation of the comparison is `Err`.
    ///
    /// The sources of the top-level items that did not match or could not be compared are kept —
    /// deleting the source while the destination is broken cannot be undone. The kept items are
    /// marked as the "source remains too" intermediate state, the same as a deletion failure, and
    /// the comparison rows are put in the list. If `transfer_cancelled`, no comparison is done
    /// either (the user wanted to stop) — nothing was compared, so not a single one is deleted.
    #[allow(clippy::too_many_arguments)]
    fn verify_before_delete(
        &self,
        ctx: &JobContext,
        src_fs: &Arc<dyn FileSystem>,
        target: crate::application::copy_verify::VerifyTargets,
        copied: Vec<PathBuf>,
        transfer_cancelled: bool,
        password: crate::domain::file_system::PasswordSource<'_>,
        undo: &mut TransferUndoAccumulator,
        unfinished: &mut super::UnfinishedRows,
    ) -> (Vec<PathBuf>, Result<(), AppError>) {
        let (issues, res) = if transfer_cancelled {
            (
                super::UnfinishedRows::new(),
                Err(AppError::OperationCancelled),
            )
        } else {
            crate::application::copy_verify::verify_targets(
                vec![target],
                self.dest_fs.as_ref(),
                password,
                Some(ctx.cancellation_token),
                ctx.progress,
            )
        };
        let (clear, keep) = sources_cleared_by_verify(copied, issues.items(), res.is_ok());
        undo.mark_sources_retained(src_fs, &keep);
        unfinished.append(issues);
        (clear, res)
    }

    /// Deletes the sources that have been carried (and passed the comparison). Items that were not
    /// deleted are marked as having their source remain.
    fn delete_moved_sources(
        &self,
        ctx: &JobContext,
        src_fs: &Arc<dyn FileSystem>,
        copied: Vec<PathBuf>,
        name_by_path: &std::collections::HashMap<PathBuf, String>,
        undo: &mut TransferUndoAccumulator,
    ) -> Result<(), AppError> {
        if copied.is_empty() {
            return Ok(());
        }
        // Look up the display names corresponding to the items to delete (when the source is GD,
        // show the real name rather than the file_id).
        let copied_names: Vec<String> = copied
            .iter()
            .map(|p| {
                name_by_path
                    .get(p)
                    .cloned()
                    .unwrap_or_else(|| p.to_string_lossy().to_string())
            })
            .collect();
        let (del_outcome, del_res) = src_fs
            .as_writable()
            .map(|w| {
                // The source deletion of a cross-FS move. The path inside the Recycle Bin
                // (`trashed`) is not used for Undo (because the inverse operation is done on the
                // destination side), so it is not used. The items that vanished (`deleted`) are
                // used below to work out which sources remained.
                w.delete_items_partial(
                    &copied,
                    Some(&copied_names),
                    self.hwnd,
                    Some(ctx.progress),
                    Some(ctx.cancellation_token),
                )
            })
            .unwrap_or_else(|| (DeleteOutcome::none(), Err(unsupported_write_err())));

        // If the source deletion failed, it is the intermediate state "copied, but the source
        // remains too". Mark it so that the completed items are not recorded as a reversible Move
        // (#544 Phase 2).
        if del_res.is_err() {
            // Even if the bulk deletion dies midway, the items that vanished appear in the results
            // (#1764). Record as having their source remain only the items that did not vanish —
            // if all of them were made remaining, the tags under the items that vanished would
            // become debris (#2531 PR review P2).
            let deleted: std::collections::HashSet<&PathBuf> = del_outcome.deleted.iter().collect();
            let left: Vec<PathBuf> = copied
                .iter()
                .filter(|p| !deleted.contains(p))
                .cloned()
                .collect();
            undo.mark_sources_retained(src_fs, &left);
        }
        del_res
    }
}

impl FileJob for MoveJob {
    fn op_type(&self) -> usize {
        file_op::MOVE_ITEMS
    }

    fn resource_keys(&self) -> Vec<ResourceKey> {
        transfer_keys(
            self.items
                .iter()
                .map(|item| (item.fs.as_ref(), item.path.as_path())),
            self.dest_fs.as_ref(),
            &self.dest,
        )
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // The list of items that were not carried (#1904). The reason it is prepared before the
        // expansion is the same as for Copy.
        let mut unfinished = super::UnfinishedRows::new();

        // The expansion of descendants (#1984) is also the same as Copy. **Fixing only the copy and
        // forgetting the move** is the most common way for a feature with paired verbs to fall (the
        // same reason `new_name` was added to `move_one` in #1479). A lift (#1439) is also expanded
        // at the same entrance.
        let expansion = super::flatten_descend::expand_descended(
            &self.items,
            ctx.progress,
            ctx.cancellation_token,
            &mut unfinished,
            &crate::infrastructure::item_metadata::MetadataResolver,
        )?;
        // `opened` (#2029) is kept to hand to the cleanup after the carrying is done
        // (`remove_emptied_sources`) — a cleanup for **move only**; copy does not call it.
        let super::flatten_descend::DescendExpansion {
            items,
            placements,
            opened,
            ensure_dirs,
        } = expansion;

        // Whether a transfer with an include mask ends without carrying even one item (#2577). If it
        // is empty although nothing was missed, the UI tells with a toast that the approved
        // transfer did nothing (`TransferReport::nothing_matched`).
        let nothing_matched = self.items.iter().any(|s| s.include_mask().is_some())
            && items.is_empty()
            && unfinished.is_empty();

        // Share one ConflictResolver across the whole job (the same as Copy; the count is the one
        // after the expansion).
        let mut conflict = ConflictResolver::for_policy(
            ctx.ui,
            items.len() > 1,
            self.unattended,
            self.timestamp_tolerance,
        );

        // Aggregate "the destinations actually created" for the Undo infrastructure (#560) (the
        // same as Copy).
        let mut undo = TransferUndoAccumulator::new();
        undo.note_descended(placements);
        let groups = group_transfer_items(&items);
        undo.note_src_fs_count(distinct_src_fs_count(&groups));
        // The cache of creation destinations for the intermediate folders made by the
        // hierarchy-preserving copy (#1645) (the same as Copy).
        let mut dir_cache = std::collections::HashMap::new();

        // As with Copy, so that the completed destinations can be carried to the Undo
        // infrastructure even on a mid-way failure, `undo.finish()` is always run at the end
        // regardless of the result (#544). The loop is run in a closure that closes over the
        // mutable borrow. The number of groups the transfer loop **started** (counted at the point
        // it passes `ensure_dest_subdir`). When it stops on a failure, the groups after that have
        // never been tried (#2638).
        let reached = std::cell::Cell::new(0usize);
        let result = (|| -> Result<(), AppError> {
            // A folder whose contents were all excluded by the exclusion expansion (#1406) has no
            // items to carry, so only the container is created at the destination ahead of the
            // groups (the creation destinations are shared with the same cache as the groups).
            for rel_dir in &ensure_dirs {
                ensure_dest_subdir(self.dest_fs.as_ref(), &self.dest, rel_dir, &mut dir_cache)?;
            }
            for (gi, group) in groups.iter().enumerate() {
                let src_fs = group.fs.clone();
                let rel_dir = group.rel_dir.clone();
                let dest = ensure_dest_subdir(
                    self.dest_fs.as_ref(),
                    &self.dest,
                    &rel_dir,
                    &mut dir_cache,
                )?;
                reached.set(gi + 1);
                let (paths, names, dest_names) = group.split();
                let native = use_native_transfer(src_fs.as_ref(), self.dest_fs.as_ref());
                if native && self.rewrites_on_native_move(&src_fs, &paths, &dest) {
                    // A native move across volumes has the shell do the copy and the deletion in one
                    // go, and a comparison cannot be inserted in between. If verification is on,
                    // split it ourselves into copy → compare → delete (#2621).
                    self.move_by_verified_native_copy(
                        ctx,
                        &src_fs,
                        paths,
                        names,
                        dest_names,
                        dest,
                        &mut conflict,
                        &mut undo,
                        &mut unfinished,
                    )?;
                } else if native {
                    // **For a move it has to be captured before the transfer** (#1486). By the time
                    // the carrying is done the source is gone, and a transfer left to the shell
                    // cannot be peeked at midway.
                    let dir_times = capture_native_dir_times(
                        self.preserve_dir_timestamps,
                        src_fs.as_ref(),
                        self.dest_fs.as_ref(),
                        &paths,
                        ctx.cancellation_token,
                    );
                    // A native transfer within the same instance. The local FS captures and returns
                    // the real destinations and whether anything was overwritten (Undo is possible),
                    // while most clouds return an empty Vec (capture unsupported = excluded from
                    // Undo). MEGA returns the real destination of a move (for the tag following,
                    // #2755), but a move within the same cloud FS is excluded from Undo by
                    // `build_transfer_record` regardless of whether there is a real destination (a
                    // requirement on the Recycle Bin capability). `add_native` judges a count
                    // mismatch, an overwrite and a descent (a merge into an existing folder, #2528)
                    // as irreversible.
                    //
                    // As with Copy, **take in the results first even on failure** (#1720). Even if
                    // a move has missed items, the other items have actually moved, so if they are
                    // not in the history the means to put them back vanishes.
                    let (outcome, res) = src_fs
                        .as_writable()
                        .map(|w| {
                            w.move_items_partial(
                                &paths,
                                Some(&names),
                                Some(&dest_names),
                                &dest,
                                self.hwnd,
                                &mut conflict,
                                Some(ctx.progress),
                                Some(ctx.cancellation_token),
                            )
                        })
                        .unwrap_or_else(|| {
                            (NativeCopyOutcome::default(), Err(unsupported_write_err()))
                        });
                    // In a move `reproduced_dir_times` is always empty (the container is not
                    // re-created).
                    let NativeCopyOutcome {
                        dests,
                        unfinished: not_transferred,
                        ..
                    } = outcome;
                    unfinished.extend(&src_fs, not_transferred);
                    // The access-rights adjustment (#1583). A move is a **re-attachment of the same
                    // object**, so the pre-adjustment state is noted and carried to the history —
                    // because the restoring transfer does not bring the permissions back.
                    let (snapshots, acl_res) =
                        adjust_transfer_acl(self.dest_fs.as_ref(), &dests, &self.acl);
                    undo.add_acl_snapshots(snapshots);
                    // A move within the same volume has the OS re-attach the object together with
                    // its times, so here it is a no-op that merely rewrites the same value. It
                    // takes effect across volumes (measured).
                    restore_native_dir_times(self.dest_fs.as_ref(), &paths, &dir_times, &dests);
                    undo.add_native(&src_fs, &paths, dests);
                    res.and(acl_res)?;
                } else {
                    // A self-move of an archive (#1477) is refused **before anything is written**. If
                    // the source were deleted after committing to the archive, the only entity (the
                    // archive file itself, or the same entry inside the archive) would be lost. The
                    // last bastion for submissions that do not pass through the UI guard
                    // (`evaluate_drop`) (Undo/Redo, external drops, etc.).
                    refuse_archive_self_move(
                        src_fs.as_ref(),
                        self.dest_fs.as_ref(),
                        &paths,
                        &names,
                        &dest_names,
                        &dest,
                    )?;
                    // Between different FSs, or within the same FS that does not support native
                    // transfer, copy first and then delete "only the successfully copied items"
                    // from the source FS (so that uncopied items are not deleted on a partial
                    // failure). To show the real name in the later deletion, the path → display name
                    // mapping is kept (#467). The name column of the list (#1904) uses `names` as it
                    // is — it must be passed in the same order as `paths`, and cannot be built from
                    // `name_by_path` (which has no order).
                    let name_by_path: std::collections::HashMap<PathBuf, String> =
                        paths.iter().cloned().zip(names.iter().cloned()).collect();
                    // A move out of an archive is a route the user started explicitly, so asking for
                    // the key is fine (#2187). A move from an archive (ZIP, #1477) comes here (the
                    // source can be deleted only when the archive is writable, and
                    // `sources_writable_or_warn` rejects it earlier). It is the same line as its pair
                    // in Copy, so they are kept aligned.
                    let password_source = ctx.archive_password.map(|store| {
                        crate::application::archive_password::JobArchivePassword::new(store, ctx.ui)
                    });
                    let password = password_source
                        .as_ref()
                        .map(|s| s as &dyn crate::domain::file_system::ArchivePasswordSource);
                    // The targets of the verification (#2621). Gather the pairs of files that finished
                    // being written (the convention is the same as CopyJob).
                    let verify_cell = std::cell::RefCell::new(Vec::new());
                    let (outcomes, not_transferred, copy_res) = cross_fs_copy_items(
                        paths,
                        Some(&names),
                        Some(&dest_names),
                        src_fs.clone(),
                        dest,
                        self.dest_fs.clone(),
                        ctx.progress,
                        Some(ctx.cancellation_token),
                        &mut conflict,
                        self.preserve_dir_timestamps,
                        password,
                        self.verify.then_some(&verify_cell),
                    );

                    undo.add_streaming(&src_fs, &outcomes);
                    unfinished.extend(&src_fs, not_transferred);

                    // An item that was converted and written out keeps its source (#1874). It is the
                    // intermediate state "the destination was made but the source remains too", and
                    // suppresses the reversible Move record — otherwise Undo would try to put the
                    // `.docx` back on top of the Google Doc that still exists. Mark per item
                    // (#2543) — the job-wide mark is derived from there.
                    undo.mark_sources_retained(&src_fs, &sources_kept_by_conversion(&outcomes));

                    let mut copied: Vec<PathBuf> = sources_safe_to_delete(outcomes);

                    // Compare **before** deleting the sources (#2621). The sources of the top-level
                    // items that did not match or could not be compared are kept — deleting the
                    // source while the destination is broken cannot be undone. The kept items are
                    // marked as the "source remains too" intermediate state, the same as a deletion
                    // failure.
                    //
                    // **Compare per group, then delete.** If the comparison were done all at once
                    // after all groups finished being carried, then when the transfer failed in a
                    // middle group there would be no occasion to delete the sources of the earlier
                    // groups (moves so far deleted what could be carried).
                    let mut verify_res = Ok(());
                    if self.verify {
                        let (clear, res) = self.verify_before_delete(
                            ctx,
                            &src_fs,
                            crate::application::copy_verify::VerifyTargets::Pairs {
                                src_fs: src_fs.clone(),
                                pairs: verify_cell.into_inner(),
                            },
                            copied,
                            matches!(copy_res, Err(AppError::OperationCancelled)),
                            password,
                            &mut undo,
                            &mut unfinished,
                        );
                        copied = clear;
                        verify_res = res;
                    }

                    let del_res =
                        self.delete_moved_sources(ctx, &src_fs, copied, &name_by_path, &mut undo);

                    // Propagate the copy's error with priority, then the comparison (only a
                    // cancellation is `Err`), and finally the deletion's error.
                    copy_res.and(verify_res).and(del_res)?;
                }
            }
            Ok(())
        })();

        // The subsequent groups have never been tried (#2638). If it stopped on a failure, put them
        // in the list as not attempted. **A cancellation is not put in** (the same convention as
        // #2632 — the user stopped it). The decision uses the `result` of the transfer loop, before
        // the verification. Only once at the merge point, not at each `?`.
        if let Err(e) = &result
            && !matches!(e, AppError::OperationCancelled)
        {
            untried_group_rows(&groups[reached.get()..], &mut unfinished);
        }

        // The cleanup of the source folders that were opened (#2029). **Move only** — in a copy it
        // is correct for the source to remain. **It runs even for a failed transfer** (a folder may
        // have become empty only for the part of the children that could be carried, and leaving
        // those would pile up shells that look "moved but only copied"). A cancellation is the
        // exception — the user stopped it, so no round trips are added to the cloud.
        if !matches!(result, Err(AppError::OperationCancelled)) {
            let removed =
                super::flatten_descend::remove_emptied_sources(opened, ctx.cancellation_token);
            undo.note_removed_sources(removed);
        }
        // The intermediate folders under the destination that were confirmed or created (#2784).
        // The new ID of a folder that the Undo's restoring transfer re-created is used for
        // re-attaching tags.
        undo.note_ensured_dirs(dir_cache);

        undo.finish(&conflict, ctx);
        // The list is written to a **separate slot** from the Undo record (#1904). `undo.finish`
        // drops the record if there was even one overwrite, but the list must be shown precisely
        // for such a transfer.
        //
        // `sources` is the item list **after the expansion** (#1984). The descent aggregation
        // expands folders into their descendant files at the entrance, so the top-level items from
        // there on are not in the list at submission time — the list the job actually handled is
        // passed so that the list's retry can find the owner.
        let (unfinished, unfinished_src_fs) = unfinished.into_parts();
        *ctx.transfer_report.borrow_mut() = Some(super::TransferReport {
            unfinished,
            unfinished_src_fs,
            sources: items,
            nothing_matched,
        });
        result
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        transfer_subjects(&self.items, Some(&self.dest))
    }
}

pub struct DuplicateJob {
    /// The items to duplicate. The same shape for one item or several (#1427). The names have been
    /// resolved before submission by [`DuplicateNameResolveJob`], and are guaranteed not to
    /// duplicate per destination (the destination became per item in #2261).
    pub items: Vec<super::DuplicateItem>,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
    /// The adjustment applied to the access rights of the duplicate destination (#1583). It comes
    /// from **the same setting as copy** (`copy_acl`) — the duplicate is also a "newly created
    /// object", and the inheritance block comes off in the same way.
    pub acl: crate::domain::acl::AclAction,
}

impl FileJob for DuplicateJob {
    fn op_type(&self) -> usize {
        file_op::DUPLICATE_ITEM
    }

    /// 出所も宛先も `fs` の中（同じ FS）なので、項目ごとの宛先だけで足りる（#2261）。
    /// 同じフォルダーへ複製する項目が複数あっても、宛先キーは 1 つに畳む。
    ///
    /// **`All` は畳まれる側ではなく全体を飲み込む**（[`transfer_keys`] と同じ規約）。
    /// `conflicts` は `All` に対して常に真なので、先に別のキーが入っていると `All` のほうが
    /// 「既にある」として捨てられ、解決できなかった宛先を使う別のジョブと並走する。
    fn resource_keys(&self) -> Vec<ResourceKey> {
        let mut keys: Vec<ResourceKey> = Vec::new();
        for item in &self.items {
            let key = resource_key_of(self.fs.as_ref(), &item.dest_dir.fs_boundary_path());
            if matches!(key, ResourceKey::All) {
                return vec![ResourceKey::All];
            }
            if !keys.iter().any(|k| super::scheduler::conflicts(k, &key)) {
                keys.push(key);
            }
        }
        keys
    }

    /// 各項目を順に複製し、**実際に作れた分**を Undo 基盤へ運ぶ（#1427）。
    ///
    /// 1 件の失敗で残りを捨てないのは、複数選択の複製が「独立した N 個の生成」だから
    /// （転送のように 1 つの宛先へ積む操作ではない）。異常名（末尾ピリオド等）は
    /// [`WritableFileSystem::duplicate_item`] がシェルへ渡す前に弾くので、選択に 1 つ混ざって
    /// いるだけで他が全部落ちるのは筋が通らない（#1720）。
    ///
    /// 返すエラーの決め方は 3 通り。**1 件も作れなかったときは最初のエラーをそのまま返す**
    /// ——理由が唯一の手掛かりで、握り潰すと単一複製の失敗が現行より粗くなる。1 件でも
    /// 作れていれば、取りこぼした**複製元の名前**を挙げて [`AppError::ItemsNotTransferred`]
    /// で返す（「これは作られていない」が確かなことの全て）。キャンセルはどちらより優先する
    /// ——利用者自身の操作なので、そこで打ち切った旨だけを返す。
    ///
    /// 成功分の書き出しは**成否に関わらず**行う。積まないと部分実行が履歴に残らず、次の `Z`
    /// が 1 つ前の無関係な操作を取り消す（#935 / #1720 と同じ理由）。
    ///
    /// # 連番の打ち切り（#2677）
    ///
    /// 同じ `source` が複数回現れるバッチ（複製数を指定した連番）では、その source の項目が
    /// 1 つ失敗（`OperationCancelled` 以外の `Err`）したら**その source の残りは試さず**、
    /// 取りこぼしとして報告する（他の source は続行する）。報告名は、その source がバッチ内で
    /// 複数回現れるなら `new_name`（どの連番かを区別するため）、そうでなければ `display_name`。
    /// これで「各 source の実績は、その source の項目列の先頭からの連続」が保証される——
    /// Undo 側が出現順で実績と突き合わせる前提で、途中が抜けた連番を作ると取り違える。
    ///
    /// 中止の旗は**項目の間**（このループ）と**項目の内部**（`duplicate_item` へ渡す
    /// `ctx.cancellation_token`。#2066）の両方で見る。項目の間だけだと、利用者が選ぶのは
    /// 大抵 1 件なので「ジョブを中止」が一度も効かない。
    ///
    /// # 途中で止まった項目の**部分生成物**も実績に載せる（#2066 PR レビュー P1）
    ///
    /// 帰属は **FS が [`WritableFileSystem::duplicate_item`] の戻り値
    /// `(Option<PathBuf>, Result<(), AppError>)` で確定する**——フォルダーの階層再現は
    /// FS が作った器の実 id、S3 は 1 件でも運んだ宛先キー、ローカルはシェル転送後に残った宛先。
    /// 合成パス（`join_child(dest_dir, new_name)`）＋呼ぶ前後の `exists` 比較は採らない。
    /// Google Drive / Box のようなフラット ID の FS では合成パスが有効な id でなく `exists` が
    /// 常に false で解決できず、path 系でも呼ぶ前後の比較は他プロセスの同名作成を巻き込む
    /// TOCTOU だった。**「呼ぶ前から在った項目を返さない」責務は FS 側にある**（`.0` の doc）。
    ///
    /// [`WritableFileSystem::duplicate_item`]: crate::domain::WritableFileSystem::duplicate_item
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        let total = self.items.len();
        let mut created: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut skipped: Vec<String> = Vec::new();
        let mut first_error: Option<AppError> = None;
        let mut cancelled = false;
        // 連番（#2677）: 同じ `source` が複数回現れるバッチでは、その source の項目が 1 つ失敗したら
        // 残りを試さない。取りこぼしの報告名もその source に限って `new_name` にする。
        let repeated =
            |source: &PathBuf| self.items.iter().filter(|x| &x.source == source).count() > 1;
        let skipped_name = |item: &super::DuplicateItem| {
            if repeated(&item.source) {
                item.new_name.clone()
            } else {
                item.display_name.clone()
            }
        };
        let mut failed_sources: Vec<&PathBuf> = Vec::new();
        for (i, item) in self.items.iter().enumerate() {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                cancelled = true;
                break;
            }
            if failed_sources.contains(&&item.source) {
                skipped.push(skipped_name(item));
                continue;
            }
            report_named_item_progress(ctx, total, i, item.display_name.clone());
            let dest_dir = item.dest_dir.fs_boundary_path();
            let (made, res) = w.duplicate_item(
                &item.source,
                &dest_dir,
                &item.new_name,
                self.hwnd,
                Some(ctx.cancellation_token),
            );
            // 生成物は FS の戻り値をそのまま使う（成否に関わらず。doc の節）。`Ok` なのに
            // `None` は契約違反だが、実績を落とすより合成パスで埋めるほうがまし。
            if let Some(made) = made {
                created.push((item.source.clone(), made));
            } else if res.is_ok() {
                log::warn!(
                    "duplicate_item が Ok を返したのに生成物パスを返さなかった: {:?}",
                    item.source
                );
                created.push((
                    item.source.clone(),
                    crate::domain::fs_boundary_path::join_child(&dest_dir, &item.new_name),
                ));
            }
            match res {
                Ok(()) => {}
                // 利用者の中止（ジョブ一覧・進捗ダイアログ・シェルの窓）。残りを続けない。
                Err(AppError::OperationCancelled) => {
                    cancelled = true;
                    break;
                }
                Err(e) => {
                    skipped.push(skipped_name(item));
                    failed_sources.push(&item.source);
                    first_error.get_or_insert(e);
                }
            }
        }
        let clean = !cancelled && skipped.is_empty();
        // アクセス権の調整（#1583）は**作れたものだけ**に対して行う。複製は一意名を解決して
        // から作るので上書きは起こらず、`overwrote` は常に false。調整前の記録は持ち帰らない
        // ——Undo は生成物をごみ箱へ送るので、調整も一緒に消える（コピーと同じ）。
        let dests: Vec<TransferDest> = created
            .iter()
            .map(|(src, dest)| TransferDest {
                src: src.clone(),
                dest: dest.clone(),
                overwrote: false,
            })
            .collect();
        let (_snapshots, acl_res) = adjust_transfer_acl(self.fs.as_ref(), &dests, &self.acl);
        *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            item_src_fs: vec![super::SourceFs(self.fs.clone()); created.len()],
            items: created.clone(),
            clean,
            // 複製は一意名を解決してから作るので上書きは起きず、move の出所残存とも無縁。
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
        });
        if cancelled {
            return Err(AppError::OperationCancelled);
        }
        // `first_error` が `Some` であることと `skipped` が非空であることは同値（同じ腕で積む）。
        // ここを `skipped.is_empty()` で分岐すると、到達しない「エラーが無いのに失敗」の枝を
        // 埋めることになる。
        // 複製そのもののエラーを優先する。「作れなかった」のほうが先に直すべき話で、権限の
        // 食い違いは作れた項目についてしか言えない（転送の 2 つと同じ順序）。
        match first_error {
            None => acl_res,
            Some(e) if created.is_empty() => Err(e),
            Some(_) => Err(AppError::ItemsNotTransferred(
                crate::domain::error::summarize_names(skipped),
            )),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self.items.iter().map(|d| {
            let to = crate::domain::fs_boundary_path::join_child(
                &d.dest_dir.fs_boundary_path(),
                &d.new_name,
            );
            SubjectItem {
                to: Some(to.to_string_lossy().into_owned()),
                ..SubjectItem::of(d.display_name.clone(), &d.source)
            }
        });
        Some(OperationSubjects::new(items, None))
    }
}

// ─── DuplicateNameResolveJob (Concurrent レーン) ──────────────────────────
// 複製（duplicate）の一意名を非同期に解決する（#1087）。結果は専用の
// `DuplicateNameResolvedNotifier` 経由でカスタムウィンドウメッセージとして UI へ送り、
// UI 側が受け取ってから入力ダイアログを開く。

/// 「どの項目を、どこへ複製する名前を解決するか」（#1087）。
///
/// 完了通知の陳腐化判定に使う投入元の識別子（`pane_index` / `view_id`）も併せて運ぶ。
#[derive(Clone)]
pub struct DuplicateNameResolveRequest {
    pub pane_index: usize,
    /// 投入元のタブ。受信側が現在の active tab と照合して陳腐化を判定する。
    pub view_id: crate::application::roles_updater::ViewId,
    /// 複製する項目の `(パス（FS 境界形）, 表示名, 複製先フォルダー)`。一意名は表示名を基底に
    /// 作る。パス由来の `file_name()` を使わないのは、Google Drive / Box では既定名が file_id
    /// になるため（#1087 以前からの規約）。複数選択（#1427）でも 1 要求にまとめる——1 件ごとに
    /// 要求を分けると、UI 側が待ちを 1 つしか持たない設計（連打の破棄）と噛み合わない。
    ///
    /// 複製先は**項目ごと**に持つ（#2261）。検索結果からの複製は項目ごとに親フォルダーが違い、
    /// 通常ビューでは全項目が同じ値（ペインのカレント）を持つ。階層パスの FS なら
    /// `source.parent()` と一致するが、フラット ID の FS では導出できないので明示的に運ぶ。
    pub items: Vec<(PathBuf, String, crate::domain::virtual_path::VirtualPath)>,
    /// 複製元と各項目の複製先が属する FS。
    pub fs: Arc<dyn FileSystem>,
    /// `Some` のとき `items` はちょうど 1 件で、その項目を `count` 個に展開する（#2677）。
    /// 結果は承認済み（名前ダイアログが承認を兼ねたので、UI は確認を重ねない）。
    pub series: Option<DuplicateSeries>,
}

/// 複製数を指定した連番複製の指定（#2677）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateSeries {
    /// 1 個目の名前（ダイアログで確定した名前。そのまま使う）。2 個目以降はこれを基に採番する。
    pub first_name: String,
    /// 作る個数（`first_name` を含む）。
    pub count: usize,
    /// 承認した時点の投入元ペインの一覧（場所）。タグ追従の出所キーをこれで組む——結果を受け取る
    /// 頃にはペインが別の場所・別のタブを見ていることがあり、受信時に引き直すと出所を取り違える。
    pub listing: crate::domain::virtual_path::VirtualPath,
}

/// 複製の一意名解決ジョブ。Concurrent レーンで `thread::spawn` 実行される。
///
/// UI スレッドから外す理由は判定が**止まりうる**こと。`name_exists` は
/// `WritableFileSystem::resolve_existing` / `FileSystem::exists` を叩き、クラウド FS では
/// `block_on_async` の同期 HTTP になる。SharePoint は site/drive 解決込みで 1 回の判定が複数
/// 往復し、しかも探索は既存の `foo~1`, `foo~2` … を 1 つずつ潰していくので、**同じ項目を
/// 繰り返し複製するほど往復が増える**。応答しないサーバーではタイムアウトまで戻らない。
pub struct DuplicateNameResolveJob {
    pub request: DuplicateNameResolveRequest,
    pub duplicate_name_notifier: Arc<dyn super::DuplicateNameResolvedNotifier>,
}

impl FileJob for DuplicateNameResolveJob {
    fn op_type(&self) -> usize {
        file_op::RESOLVE_DUPLICATE_NAME
    }

    /// 進捗ダイアログを伴わない読み取り系ジョブなので Concurrent レーンで実行する。
    /// Exclusive レーンへ載せると、実行中のコピー等が終わるまでダイアログが開かない。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let cancelled = || {
            ctx.cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
        };
        // 実行直前のキャンセル確認。投入後に別の場所へ移った要求を走らせない。
        if cancelled() {
            return Ok(());
        }
        let req = &self.request;
        if let Some(series) = &req.series {
            // 連番モード（#2677）: 1 項目を `count` 個に展開する。
            debug_assert_eq!(req.items.len(), 1, "連番の名前解決は 1 件だけを受け付ける");
            let [(source, display_name, dest_dir)] = req.items.as_slice() else {
                log::warn!(
                    "連番の名前解決は 1 件だけを受け付ける（items={}）",
                    req.items.len()
                );
                return Ok(());
            };
            let boundary = dest_dir.fs_boundary_path();
            let names = resolve_series_duplicate_names(
                &series.first_name,
                series.count,
                req.fs.name_equivalence(),
                |n| !cancelled() && name_exists(req.fs.as_ref(), &boundary, n),
            );
            if cancelled() {
                return Ok(());
            }
            self.duplicate_name_notifier.notify_duplicate_name_resolved(
                super::DuplicateNameResolvedPayload {
                    job_id: ctx.job_id,
                    pane_index: req.pane_index,
                    view_id: req.view_id,
                    items: names
                        .into_iter()
                        .map(|new_name| super::DuplicateItem {
                            source: source.clone(),
                            display_name: display_name.clone(),
                            new_name,
                            dest_dir: dest_dir.clone(),
                        })
                        .collect(),
                    fs: req.fs.clone(),
                    approved_listing: Some(series.listing.clone()),
                },
            );
            return Ok(());
        }
        // **問い合わせ 1 回ごとに**キャンセルを確認する。採番は空き番号が見つかるまで
        // `foo~1`, `foo~2` … を 1 つずつ潰していくので、開始時だけの確認では、捨てたはずの
        // ジョブが残りの往復を最後まで続けてしまう（既存の複製が多いフォルダーで連打・移動を
        // すると、捨てた解決の同期 HTTP が新しい解決と重なる）。キャンセル後は「空いている」と
        // 答えて探索を打ち切り、結果はこの直後の確認で捨てる。複数選択（#1427）では項目数だけ
        // 往復が伸びるので、この粒度の確認は単一のときより効く。
        // 確保済みの名前は FS の名前同値規則で畳む（PR#1744 レビュー P2）。既存名の判定
        // （`name_exists`）が畳むのに確保集合だけ生の文字列で比べると、Box で `foo~2.txt` と
        // `FOO~2.txt` を別物と見なして同じ名前を 2 つ投入する。
        //
        // **予約集合は宛先ごとに独立させる**（#2261）。検索結果からの複製は項目ごとに親が
        // 違いうるので、1 つの予約集合で畳むと別フォルダーの同名どうしが互いを避け合い、
        // 片方が余計に採番されてしまう。宛先（`VirtualPath` の等値）でグループ化し、
        // グループごとに `resolve_duplicate_names` を呼ぶ——出現順は元の並びを保つ。
        struct DestGroup {
            dest_dir: crate::domain::virtual_path::VirtualPath,
            boundary: PathBuf,
            indices: Vec<usize>,
            display_names: Vec<String>,
        }
        let mut groups: Vec<DestGroup> = Vec::new();
        for (idx, (_, name, dest_dir)) in req.items.iter().enumerate() {
            match groups.iter_mut().find(|g| &g.dest_dir == dest_dir) {
                Some(g) => {
                    g.indices.push(idx);
                    g.display_names.push(name.clone());
                }
                None => groups.push(DestGroup {
                    dest_dir: dest_dir.clone(),
                    boundary: dest_dir.fs_boundary_path(),
                    indices: vec![idx],
                    display_names: vec![name.clone()],
                }),
            }
        }
        let mut resolved_names: Vec<Option<String>> = vec![None; req.items.len()];
        for group in &groups {
            if cancelled() {
                break;
            }
            let unique_names =
                resolve_duplicate_names(&group.display_names, req.fs.name_equivalence(), |n| {
                    !cancelled() && name_exists(req.fs.as_ref(), &group.boundary, n)
                });
            for (idx, name) in group.indices.iter().zip(unique_names) {
                resolved_names[*idx] = Some(name);
            }
        }
        // 解決後の確認。応答しない FS で長く待った後の結果は、その間にユーザーが移動していれば
        // 捨てる（通知すると今いる場所と無関係な複製ダイアログが突然開く）。打ち切った探索の
        // 中途半端な名前を通知しないのも、この確認の役目。
        if cancelled() {
            return Ok(());
        }
        self.duplicate_name_notifier.notify_duplicate_name_resolved(
            super::DuplicateNameResolvedPayload {
                job_id: ctx.job_id,
                pane_index: req.pane_index,
                view_id: req.view_id,
                items: req
                    .items
                    .iter()
                    .zip(resolved_names)
                    .map(
                        |((source, display_name, dest_dir), new_name)| super::DuplicateItem {
                            source: source.clone(),
                            display_name: display_name.clone(),
                            new_name: new_name.unwrap_or_default(),
                            dest_dir: dest_dir.clone(),
                        },
                    )
                    .collect(),
                fs: req.fs.clone(),
                approved_listing: None,
            },
        );
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

pub struct CompressJob {
    pub srcs: Vec<PathBuf>,
    pub src_fs: Arc<dyn FileSystem>,
    pub dest: PathBuf,
    /// UI で選ばれた指定（形式 #866 / パスワード #1650）。`dest` の拡張子とは独立に効く。
    ///
    /// 展開（[`ExtractJob`]）が鍵の**預かり所**（`ArchivePassword`）を持つのと対照的に、
    /// ここは鍵を**このジョブ 1 回ぶんの指定として**持つ。作成の鍵は利用者がいま決めた値で、
    /// 「その書庫を開くために覚えておく値」とは別物だからである。
    pub options: CompressOptions,
}

impl FileJob for CompressJob {
    fn op_type(&self) -> usize {
        file_op::COMPRESS_ITEMS
    }

    /// 出所の各項目と、作る書庫（`dest`）。書庫は出所と同じ FS 上に作る。
    fn resource_keys(&self) -> Vec<ResourceKey> {
        transfer_keys(
            self.srcs
                .iter()
                .map(|path| (self.src_fs.as_ref(), path.as_path())),
            self.src_fs.as_ref(),
            &self.dest,
        )
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        self.src_fs
            .as_compressible()
            .map(|c| {
                c.compress_items(
                    &self.srcs,
                    &self.dest,
                    &self.options,
                    None,
                    Some(ctx.progress),
                    Some(ctx.cancellation_token),
                )
            })
            .unwrap_or_else(|| Err(unsupported_compress_err()))
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self.srcs.iter().map(|p| SubjectItem::named_by_path(p));
        Some(OperationSubjects::new(items, Some(&self.dest)))
    }
}

pub struct ExtractJob {
    pub src: PathBuf,
    pub src_fs: Arc<dyn FileSystem>,
    pub dest: PathBuf,
    /// 展開ダイアログで選ばれた指定（#1364）。作成側の [`CompressJob::options`] と同じく、
    /// **このジョブ 1 回ぶんの指定**として持つ（記憶するのは設定側の仕事）。
    pub options: crate::domain::archive_format::ExtractOptions,
}

impl FileJob for ExtractJob {
    fn op_type(&self) -> usize {
        file_op::EXTRACT_ITEMS
    }

    /// 書庫（`src`）と展開先（`dest`）。どちらも `src_fs` 上のパス。
    fn resource_keys(&self) -> Vec<ResourceKey> {
        transfer_keys(
            std::iter::once((self.src_fs.as_ref(), self.src.as_path())),
            self.src_fs.as_ref(),
            &self.dest,
        )
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // ジョブ側でプロンプトを持つのは**利用者が明示的に始めた経路**——展開と、
        // 書庫から外へのコピー／移動（#2187）——で、provider 側は預かっている鍵を
        // 黙って使うだけ。鍵の預かり所は
        // [`JobContext::archive_password`] が運ぶ（#1397 / #2187 で配線を 1 本にした）
        // ——閲覧側 provider へ配ったのと**同じ `Arc`** で、ここで 1 度入れた鍵はそのまま
        // 一覧・プレビューにも効く。
        let password_source = ctx.archive_password.map(|store| {
            crate::application::archive_password::JobArchivePassword::new(store, ctx.ui)
        });
        self.src_fs
            .as_compressible()
            .map(|c| {
                c.extract_items(
                    &self.src,
                    &self.dest,
                    None,
                    password_source
                        .as_ref()
                        .map(|s| s as &dyn crate::domain::file_system::ArchivePasswordSource),
                    self.options,
                    Some(ctx.progress),
                    Some(ctx.cancellation_token),
                )
            })
            .unwrap_or_else(|| Err(unsupported_extract_err()))
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        Some(OperationSubjects::new(
            [SubjectItem::named_by_path(&self.src)],
            Some(&self.dest),
        ))
    }
}

/// 選択ファイルを指定サイズのパートへ分割するジョブ（#868）。
///
/// 実体は [`file_split::split_file`](crate::application::file_split::split_file) で、FS の能力
/// （`CompressibleFileSystem` のような）ではなく `open_read` + `open_write` だけで動く。
/// ここはジョブの器（進捗とキャンセルトークンの受け渡し）に徹する。
pub struct SplitFileJob {
    pub src: PathBuf,
    pub fs: Arc<dyn FileSystem>,
    pub dest_dir: PathBuf,
    /// 出力パートの基底名。`base_name.001`, `.002`, … が作られる。
    pub base_name: String,
    /// 元ファイルのサイズ（進捗の分母）。一覧が持つ値をそのまま運ぶ。
    pub total_bytes: u64,
    pub part_size: u64,
    /// ユーザーが打ったサイズの綴り。パート数が多すぎるときのエラー文へ差し込む。
    pub size_display: String,
}

impl FileJob for SplitFileJob {
    fn op_type(&self) -> usize {
        file_op::SPLIT_FILE
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        crate::application::file_split::split_file(
            self.fs.as_ref(),
            &self.src,
            &self.base_name,
            &self.dest_dir,
            self.total_bytes,
            self.part_size,
            &self.size_display,
            Some(ctx.progress),
            Some(ctx.cancellation_token),
        )
        .map(|_| ())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        Some(OperationSubjects::new(
            [SubjectItem::named_by_path(&self.src)],
            Some(&self.dest_dir),
        ))
    }
}

/// 連番パートを 1 本のファイルへ結合するジョブ（#868）。[`SplitFileJob`] の逆。
pub struct JoinFilesJob {
    /// 選択されたパートの実名。フラット id の FS ではパスから復元できないため選択時の値を
    /// 運ぶ（#467 と同じ理由）。途中のパートでもよく、結合は常に `.001` から始まる。
    pub selected_part: String,
    pub fs: Arc<dyn FileSystem>,
    pub dest_dir: PathBuf,
    /// 出力ファイル名（通常は `.NNN` を剥がした元の名前）。
    pub out_name: String,
}

impl FileJob for JoinFilesJob {
    fn op_type(&self) -> usize {
        file_op::JOIN_FILES
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        crate::application::file_split::join_files(
            self.fs.as_ref(),
            &self.selected_part,
            &self.dest_dir,
            &self.out_name,
            Some(ctx.progress),
            Some(ctx.cancellation_token),
        )
        .map(|_| ())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let out = crate::domain::fs_boundary_path::join_child(&self.dest_dir, &self.out_name);
        Some(OperationSubjects::new(
            [SubjectItem::of(self.out_name.clone(), &out)],
            Some(&self.dest_dir),
        ))
    }
}

/// 複数対象のタイムスタンプを一括変更するジョブ（#939）。
///
/// 各 `(パス, FileTimestamps)` の `Some` の種別のみ設定し、`None` は据え置く。forward は全 entries
/// が同一の日時（ダイアログで指定した一様値）を持ち、Undo は項目ごとの旧値を持つ。ジョブ側は
/// どちらも「指定された値を書く」だけなので対称に扱える。
///
/// 失敗した項目は飛ばして続行し、集計して返す（#2672）。Undo は適用できた分だけ。
/// 接続そのものを失ったら残りは試さず、変更できなかった項目に含める。
pub struct UpdateTimestampsJob {
    pub entries: Vec<(PathBuf, FileTimestamps)>,
    /// `entries` と同じ並びの表示名。クラウドのフラット ID パスでは `file_name` が ID になるので
    /// 投入側が運ぶ。添字が範囲外なら `path_display_name` へ落とす。
    pub names: Vec<String>,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for UpdateTimestampsJob {
    fn op_type(&self) -> usize {
        file_op::UPDATE_TIMESTAMPS
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        // 書き込みバッチ（#1477）。始められなければ何も書かずに返す（commit も呼ばない）。
        w.begin_write_batch()?;
        let total = self.entries.len();
        let mut applied: Vec<PathBuf> = Vec::new();
        let mut applied_names: Vec<String> = Vec::new();
        let mut failures: Vec<(String, AppError)> = Vec::new();
        let mut untried: Vec<String> = Vec::new();
        let mut cancelled = false;
        let name_of = |i: usize, path: &std::path::Path| {
            self.names
                .get(i)
                .cloned()
                .unwrap_or_else(|| path_display_name(path))
        };
        for (i, (path, ts)) in self.entries.iter().enumerate() {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                cancelled = true;
                break;
            }
            // 進捗も失敗通知と同じ表示名で出す（フラット ID のクラウドでは file_name が ID）（#2674）。
            report_named_item_progress(ctx, total, i, name_of(i, path));
            match w.update_timestamps(path, ts.created, ts.modified, ts.accessed, self.hwnd) {
                Ok(()) => {
                    applied.push(path.clone());
                    applied_names.push(name_of(i, path));
                }
                Err(e) => {
                    let lost = crate::domain::connection_provider::is_connection_lost(&e);
                    failures.push((name_of(i, path), e));
                    if lost {
                        // 接続そのものを失った。残りを 1 件ずつ再接続・再認証させない。
                        untried = self
                            .entries
                            .iter()
                            .enumerate()
                            .skip(i + 1)
                            .map(|(j, (p, _))| name_of(j, p))
                            .collect();
                        break;
                    }
                }
            }
        }
        // 書き込みバッチの確定（#1477）。キャンセル・接続喪失で打ち切った場合も呼ぶ。失敗したら
        // 仮置きは 1 件も確定していない——`AppError` は `Clone` でないので、成功扱いだった
        // 最初の 1 件に `ce` を載せ、残りは名前だけ `untried`（変更できなかった項目）へ移す。
        if let Err(ce) = w.commit_write_batch()
            && !applied.is_empty()
        {
            let mut names = std::mem::take(&mut applied_names).into_iter();
            if let Some(first) = names.next() {
                failures.push((first, ce));
            }
            untried.extend(names);
            applied.clear();
        }
        write_applied_subset(ctx, applied, failures.is_empty() && !cancelled);
        bulk_change_result(
            self.entries.len() == 1,
            failures,
            untried,
            cancelled,
            |names, cause, mixed| AppError::TimestampsNotChanged {
                names,
                cause,
                mixed,
            },
        )
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, (path, _))| match self.names.get(i) {
                Some(name) => SubjectItem::of(name.clone(), path),
                None => SubjectItem::named_by_path(path),
            });
        Some(OperationSubjects::new(items, None))
    }
}

// ─── RoleResolveJob (Concurrent レーン) ───────────────────────────────────
// ListView / TreeView の可視範囲ロール（アイコン等）を非同期に解決する。
// 結果は専用の `RoleResolvedNotifier` 経由でカスタムウィンドウメッセージとして UI へ送る。

use crate::application::roles_updater::{RoleItem, RoleKind, RoleResolver, ViewId};

/// 可視範囲ロール解決ジョブ。Concurrent レーンで `thread::spawn` 実行される。
///
/// `resolver` でロール値を解決し、`role_notifier` 経由で UI スレッドへ結果を渡す。
pub struct RoleResolveJob {
    pub view_id: ViewId,
    pub item: RoleItem,
    pub kind: RoleKind,
    pub resolver: Arc<dyn RoleResolver>,
    pub role_notifier: Arc<dyn super::RoleResolvedNotifier>,
}

impl FileJob for RoleResolveJob {
    fn op_type(&self) -> usize {
        file_op::ROLE_RESOLVE
    }

    /// 進捗ダイアログを伴わない読み取り系ジョブなので Concurrent レーンで実行する。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 実行直前にキャンセル確認。スクロールで範囲外に出た要求を中断するため。
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        if let Ok(value) =
            self.resolver
                .resolve_cancellable(&self.item, self.kind, ctx.cancellation_token)
        {
            // 解決後の二度目のキャンセル確認。長時間処理（PIDL 解決等）の後に
            // スクロールで範囲外になった結果を捨てる。
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                return Ok(());
            }
            self.role_notifier
                .notify_role_resolved(super::RoleResolvedPayload {
                    // 自身の JobId を載せる。二度目のキャンセル確認をすり抜けた通知が、同じキーで
                    // 投入し直された**別の**ジョブの結果として扱われないようにする（#883）。
                    job_id: ctx.job_id,
                    view_id: self.view_id,
                    index: self.item.index,
                    kind: self.kind,
                    value,
                });
        }
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── MetadataScanJob (Concurrent レーン) ─────────────────────────────────
// ソート指定にメタデータロールが含まれるとき、表示中フォルダーの未走査ファイルを全件読む（#1385）。
// 可視範囲だけの解決（`RoleResolveJob`）では画面外の値が無く並べられないため。結果は項目ごとに
// 配らず、**完了時に 1 回だけ**専用の `MetadataScanNotifier` 経由で UI へ送る。

/// メタデータ走査の 1 対象。
#[derive(Clone, Debug)]
pub struct MetadataScanTarget {
    /// 一覧モデルの安定 ID（source index）。
    pub stable_id: usize,
    pub item: RoleItem,
    /// 投入時点のモデル上の更新日時。結果に写して返し、適用時の陳腐化判定に使う。
    pub modified: Option<std::time::SystemTime>,
    /// 投入時点の項目のパス（`FileItem.path`）。結果に写して返し、適用時のリネーム判定に使う。
    pub source_path: std::path::PathBuf,
}

/// メタデータ全件走査ジョブ。Concurrent レーンで `thread::spawn` 実行される。
///
/// 各対象を `resolver` で `RoleKind::Metadata` として解決し、**項目ごとにキャンセルを確認**する。
/// 解決に失敗した項目も「値なし」として結果に含める（含めないと未走査のまま残り、完了のたびに
/// 再走査が投入され続ける）。キャンセルされたら何も通知しない。
pub struct MetadataScanJob {
    pub view_id: ViewId,
    pub targets: Vec<MetadataScanTarget>,
    pub resolver: Arc<dyn RoleResolver>,
    pub notifier: Arc<dyn super::MetadataScanNotifier>,
}

impl FileJob for MetadataScanJob {
    fn op_type(&self) -> usize {
        file_op::METADATA_SCAN
    }

    /// 進捗ダイアログを伴わない読み取り系ジョブなので Concurrent レーンで実行する。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let cancelled = || {
            ctx.cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
        };
        let mut results = Vec::with_capacity(self.targets.len());
        for target in &self.targets {
            if cancelled() {
                return Ok(());
            }
            let metadata = match self.resolver.resolve(&target.item, RoleKind::Metadata) {
                Ok(crate::application::roles_updater::RoleValue::Metadata(value)) => value,
                _ => None,
            };
            results.push(super::MetadataScanResult {
                stable_id: target.stable_id,
                modified: target.modified,
                source_path: target.source_path.clone(),
                metadata,
            });
        }
        // 最後の項目の解決中に取り消された結果も捨てる。
        if cancelled() {
            return Ok(());
        }
        self.notifier
            .notify_metadata_scanned(super::MetadataScanCompletion {
                job_id: ctx.job_id,
                view_id: self.view_id,
                results,
            });
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── SortJob (Concurrent レーン) ──────────────────────────────────────────
// 列ヘッダー再ソートの並べ替えを JobManager の Concurrent レーンで実行する（#540 Phase 2b 経路B）。
// 重い `order.sort_by(key_cmp)` を UI スレッドから外す。結果（新しい表示順）は execute の戻り値では
// 運べないため、専用の `SortDoneNotifier` 経由でカスタムウィンドウメッセージとして UI へ送る。

use crate::application::item_model::{SortSnapshot, SortSpec};

/// 背景ソートジョブ。Concurrent レーンで `thread::spawn` 実行される。
///
/// `snapshot`（モデルのキー＋表示順スナップショット）を `spec`（主キー + 副キー）で整列し、
/// `sort_notifier` 経由で UI スレッドへ新しい表示順を渡す。
pub struct SortJob {
    pub view_id: ViewId,
    pub generation: u64,
    pub snapshot: SortSnapshot,
    pub spec: SortSpec,
    pub sort_notifier: Arc<dyn super::SortDoneNotifier>,
}

impl FileJob for SortJob {
    fn op_type(&self) -> usize {
        file_op::SORT
    }

    /// 進捗ダイアログを伴わない読み取り系（並べ替え計算）なので Concurrent レーンで実行する。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 実行直前にキャンセル確認。再クリック等で上書きされた古いソートを中断するため。
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        // 重いソートはここ（ワーカースレッド）で実行する。
        let order = self.snapshot.sorted_order(self.spec);
        // 算出後の二度目のキャンセル確認。長い並べ替えの後に上書きされた結果を捨てる。
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        self.sort_notifier
            .notify_sort_done(super::SortDoneCompletion {
                job_id: ctx.job_id,
                view_id: self.view_id,
                generation: self.generation,
                spec: self.spec,
                order,
            });
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── PreviewJob (Concurrent レーン) ───────────────────────────────────────
// 選択ファイルのプレビュー内容（画像/テキスト/ハンドラー/メタ）を非同期に生成する（#795）。
// 結果は専用の `PreviewReadyNotifier` 経由でカスタムウィンドウメッセージとして UI へ送る。

use crate::application::preview::{PreviewRequest, PreviewResolver, PreviewTarget};

/// プレビュー生成ジョブ。Concurrent レーンで `thread::spawn` 実行される（各スレッドは
/// `ComScope` で STA COM 初期化済みのため WIC を利用できる）。
///
/// `resolver` で内容を解決し、`preview_notifier` 経由で UI スレッドへ結果を渡す。`RoleResolveJob`
/// と同様に resolve の前後でキャンセルを確認し、選択が移動した後の結果を捨てる。
pub struct PreviewJob {
    pub target: PreviewTarget,
    pub request: PreviewRequest,
    pub resolver: Arc<dyn PreviewResolver>,
    pub preview_notifier: Arc<dyn super::PreviewReadyNotifier>,
}

impl FileJob for PreviewJob {
    fn op_type(&self) -> usize {
        file_op::PREVIEW
    }

    /// 進捗ダイアログを伴わない読み取り系ジョブなので Concurrent レーンで実行する。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 実行直前にキャンセル確認。選択変更で上書きされた古い要求を中断するため。
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        // 解決（読み取り/デコード）はここ（ワーカースレッド）で行い UI をブロックしない。失敗時は
        // メタ表示フォールバックへ落とし、UI に「クラッシュせず何か表示する」を保証する（#795 受け入れ条件）。
        // 書庫が鍵を要求した／預かっている鍵が拒否された場合だけは、理由を運んで UI に鍵の
        // 導線（表示メニュー「書庫のパスワードを入力」）を案内させる（#2177）。それ以外は従来
        // どおり `DecodeFailed` へ潰す。
        let result = self.resolver.resolve(&self.request).unwrap_or_else(|err| {
            let reason = match err.root_cause() {
                AppError::ArchivePasswordRequired(name) => {
                    crate::application::preview::MetaReason::ArchivePasswordRequired {
                        archive: name.clone(),
                    }
                }
                AppError::ArchivePasswordIncorrect(name) => {
                    crate::application::preview::MetaReason::ArchivePasswordIncorrect {
                        archive: name.clone(),
                    }
                }
                _ => crate::application::preview::MetaReason::DecodeFailed,
            };
            crate::application::preview::PreviewResult::Meta(
                crate::application::preview::PreviewMeta::from_request(&self.request, reason),
            )
        });
        // 解決後の二度目のキャンセル確認。長い読み取り/デコードの後に選択が移動した結果を捨てる。
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        self.preview_notifier
            .notify_preview_ready(super::PreviewReadyPayload {
                job_id: ctx.job_id,
                target: self.target,
                result,
            });
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── InfoMetadataJob (Concurrent レーン) ──────────────────────────────────
// 詳細タブ（#1507）が映すカーソル行 1 件のメタデータ（撮影日時・画像サイズ等）を非同期に読む。
// 値の読み取りは列表示と同じ `RoleResolver`（`RoleKind::Metadata`）に任せる。

/// 詳細タブのメタデータ読み取りジョブ。Concurrent レーンで `thread::spawn` 実行される（各スレッドは
/// `ComScope` で STA COM 初期化済みのため、プロパティシステムを利用できる）。
///
/// `PreviewJob` と同様に解決の前後でキャンセルを確認し、選択が移動した後の結果を捨てる。
/// 解決に失敗した場合も「値なし」で通知する（通知しないと詳細が読み込み前のまま残り、再投入の
/// 判断材料も無くなる）。
pub struct InfoMetadataJob {
    pub target: PreviewTarget,
    pub item: RoleItem,
    pub resolver: Arc<dyn RoleResolver>,
    pub notifier: Arc<dyn super::InfoMetadataNotifier>,
}

impl FileJob for InfoMetadataJob {
    fn op_type(&self) -> usize {
        file_op::INFO_METADATA
    }

    /// 進捗ダイアログを伴わない読み取り系ジョブなので Concurrent レーンで実行する。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let cancelled = || {
            ctx.cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
        };
        if cancelled() {
            return Ok(());
        }
        let metadata = match self.resolver.resolve(&self.item, RoleKind::Metadata) {
            Ok(crate::application::roles_updater::RoleValue::Metadata(value)) => {
                value.map(|m| (*m).clone())
            }
            _ => None,
        };
        // 読み取り後の二度目のキャンセル確認。
        if cancelled() {
            return Ok(());
        }
        self.notifier
            .notify_info_metadata(super::InfoMetadataPayload {
                job_id: ctx.job_id,
                target: self.target,
                metadata,
            });
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── ShortcutResolveJob (Concurrent レーン) ───────────────────────────────
// リンクファイル（`.lnk` / `.url`）の参照先を非同期に解決する（#1054 / #1055 / #1062）。結果は
// 専用の `ShortcutResolvedNotifier` 経由でカスタムウィンドウメッセージとして UI へ送る。

use crate::application::navigator::CloudFileSystems;
use crate::domain::shortcut::{LinkKind, ShortcutResolver, ShortcutTarget};

/// 「どのリンクファイルを、どこから解決するか」（#1054 / #1055 / #1062）。
///
/// 完了通知の陳腐化判定に使う投入元の識別子（`pane_index` / `view_id`）も併せて運ぶ。
#[derive(Clone)]
pub struct ShortcutResolveRequest {
    pub pane_index: usize,
    /// 投入元のタブ。受信側が現在の active tab と照合して陳腐化を判定する。
    pub view_id: crate::application::roles_updater::ViewId,
    pub link_path: PathBuf,
    /// 表示名。従来経路へフォールバックするとき Office URI / ブラウザー URL の振り分けに要る
    /// （パスが不透明 ID の FS では `link_path` から実名を復元できない）。
    pub link_name: String,
    /// 何を解決するか。リンクファイルなら投入側が判定した種類（ここで拡張子を見直さないのは、
    /// パスが不透明 ID の FS（Google Drive / Box）で判定が食い違わないようにするため、#1062）。
    pub subject: LinkSubject,
    /// リンクファイルが**置かれている** FS（＝投入元ペインの FS、#1062）。シェルへパスを
    /// 渡せる FS かどうかで、解決の入口（`resolve` / `resolve_remote`）が決まる。
    pub source_fs: Arc<dyn FileSystem>,
}

/// 解決の対象（#2879）。リンクファイル（`.lnk` / `.url`）とシンボリックリンクは読み方が根本から
/// 違う——前者は**中身**を読んで参照先を取り出し、後者はサーバーにリンクを**たどらせて**種別を見る。
#[derive(Clone)]
pub enum LinkSubject {
    /// リンクファイル。`ShortcutResolver` が読む。
    File(LinkKind),
    /// シェルへパスを渡せない FS（SFTP / FTP）上のシンボリックリンクの行（#2879）。行そのものを
    /// 運ぶのは、参照先がフォルダーだったとき UI 側が**フォルダー行と同じ入口**
    /// （`open_directory_listing_item`）へ流すため——行き先の導出（検索結果・横断集約一覧の規則）は
    /// そこが持つ。
    Symlink(crate::domain::FileItem),
}

/// リンクファイル（`.lnk` / `.url`）とシンボリックリンク（#2879）の参照先解決ジョブ。シンボリック
/// リンクは [`ShortcutResolver`] を使わず、置き場所の FS にたどらせる（[`LinkSubject`]）。
/// Concurrent レーンで `thread::spawn` 実行される（各スレッドは `ComScope` で STA COM 初期化済みのため `IShellLinkW` を利用できる）。
///
/// UI スレッドから外す理由は解決が**止まりうる**こと。`IShellLinkW::Resolve` の追跡・参照先の
/// 実体確認（`std::fs::metadata`）・`.url` の読み取り・クラウドへの `get_item()` はいずれも
/// ネットワーク I/O を伴い、応答しない共有やサーバーではタイムアウトまで戻らない。
pub struct ShortcutResolveJob {
    /// 何を・どこから解決するか（投入元の識別子を含む）。
    pub request: ShortcutResolveRequest,
    pub resolver: Arc<dyn ShortcutResolver>,
    /// `.url` のリンク先の種別を確かめ、ファイルなら開く URI を引くためのクラウド FS 保管庫
    /// （#1055 / #1063）。全ペイン/タブと共有する `Arc`。未ログイン等でスロットが空なら
    /// 確認できないので、候補はそのまま扱わず従来経路（ブラウザー）へ落とす。
    pub cloud_fs: Arc<CloudFileSystems>,
    pub shortcut_notifier: Arc<dyn super::ShortcutResolvedNotifier>,
}

impl ShortcutResolveJob {
    /// リンクファイルの参照先を、**置き場所の FS に合わせた入口**で解決する（#1062）。
    /// シンボリックリンク（#2879）は解決器を通さず [`resolve_symlink`](Self::resolve_symlink) へ。
    ///
    /// 分岐の述語は `as_shell_actionable()` で、「開く」の振り分け
    /// （`FileExecuteController::open_file_item`）と**同じもの**を使う。シェルへパスを渡せる FS
    /// （ローカル／シェル名前空間／検索結果）はそのまま `IPersistFile::Load` へ渡せるが、
    /// クラウド／WebDAV／FTP／SFTP／アーカイブは渡せないので、`open_read()` で一時ファイルへ
    /// 落としてから解決する。ここだけ別の述語（例: パスの見た目）で判定すると、片方の経路が
    /// 黙って空振りする。
    fn resolve_target(&self) -> ShortcutTarget {
        let req = &self.request;
        let kind = match &req.subject {
            LinkSubject::File(kind) => *kind,
            LinkSubject::Symlink(_) => {
                return Self::resolve_symlink(req.source_fs.as_ref(), &req.link_path);
            }
        };
        if req.source_fs.as_shell_actionable().is_some() {
            self.resolver.resolve(&req.link_path)
        } else {
            self.resolver
                .resolve_remote(req.source_fs.as_ref(), &req.link_path, kind)
        }
    }

    /// シンボリックリンクの参照先の種別を、置き場所の FS に**リンクをたどらせて**決める（#2879）。
    ///
    /// SFTP の `get_item` は `SSH_FXP_STAT`（＝たどる）なので、参照先がフォルダーなら `Directory`、
    /// 参照先が無ければ `PathNotFound` が返る。たどらない FS（FTP の `stat` は親の LIST から引く）は
    /// `Symlink` のまま返すので、種別を決められず `Unresolved`（＝従来のファイル経路）へ落とす。
    ///
    /// 「無い」以外の失敗を `Unresolved` へ落とさないのは、ファイル経路の「開けません」の通知が
    /// フォルダーへのリンクには誤りだから。リンク名を添えた通知にする。
    ///
    /// FTP も投入はされる（シェル能力の有無しか見ないので、たどるかどうかは投入前に分からない）。
    /// 照会（親の LIST）が成功すれば `Symlink` で従来経路へ戻るが、失敗すればここで SFTP と同じく
    /// リンク名つきの通知になる——照会が失敗している以上、ファイル経路へ進んでも開けない。
    fn resolve_symlink(fs: &dyn FileSystem, link_path: &std::path::Path) -> ShortcutTarget {
        match fs.get_item(link_path) {
            Ok(item) => match item.file_type {
                crate::domain::FileType::Directory => ShortcutTarget::LinkedDirectory,
                crate::domain::FileType::Symlink => ShortcutTarget::Unresolved,
                _ => ShortcutTarget::File,
            },
            Err(AppError::PathNotFound(_)) => ShortcutTarget::BrokenLink,
            Err(error) => {
                log::warn!("symbolic link target check failed for {link_path:?}: {error}");
                ShortcutTarget::UnreadableLink
            }
        }
    }

    /// `.url` の解決が返した**候補**のクラウドロケーションを、実体で確定させる
    /// （#1055 / #1063）。
    ///
    /// `cloud_location_for_url()` は URL の構文だけを見ており、正規 URL については
    /// フォルダーかファイルかを決められない（拡張子で推測すると `README` のような拡張子なし
    /// ファイルをフォルダーと誤判定し、遷移して列挙エラーになる）。ここでリンク先の FS へ
    /// `get_item()` を投げ、種別ごとに行き先を確定させる:
    ///
    /// - ディレクトリ → [`ShortcutTarget::Location`]（ペイン内で遷移する）
    /// - ファイル → [`ShortcutTarget::CloudFile`]（外部で開く URI まで組み立てる、#1063）
    ///
    /// **ファイルの URI 組み立てをここで済ませる**のは、個人用 OneDrive の `document_url()` が
    /// CID 解決の API 往復を伴い UI スレッドで呼べないため。振り分けそのものは
    /// [`web_open_uri`](crate::application::web_open::web_open_uri) に集約してあり、ペイン内で
    /// 同じファイルを開いたときと同一の結果になる（経路によって挙動が食い違わない）。
    ///
    /// 確認できない場合（FS 未投入＝未ログイン／項目が無い／API エラー／URL を引けない）は
    /// [`ShortcutTarget::Unresolved`] へ落とし、呼び出し側が `.url` 自体をシェルへ委譲する
    /// （＝ブラウザーで開く）。無反応にはしない。
    ///
    /// 共有リンクは `get_item()` で引けない（Graph の共有リンク API は別経路）ため確認を
    /// 飛ばす。共有リンクは URL の種別マーカー（`/:f:/`）で既に判別済み。
    fn confirm_cloud_target(&self, target: ShortcutTarget) -> ShortcutTarget {
        let ShortcutTarget::Location(vpath) = target else {
            return target;
        };
        let url = match &vpath {
            VirtualPath::SharePoint { url }
            | VirtualPath::OneDrive { url }
            | VirtualPath::Dropbox { url } => url.clone(),
            _ => return ShortcutTarget::Unresolved,
        };
        if VirtualPath::is_sharepoint_sharing_url(&url) {
            return ShortcutTarget::Location(vpath);
        }
        let Some(fs) = vpath
            .service_type()
            .and_then(|service| self.cloud_fs.fs_for_service(service))
        else {
            return ShortcutTarget::Unresolved;
        };
        let fs_path = vpath.to_fs_path();
        match fs.get_item(&fs_path) {
            Ok(item) if item.file_type.is_dir() => ShortcutTarget::Location(vpath),
            Ok(item) => Self::cloud_file_target(fs.as_ref(), &fs_path, &item.name, vpath),
            Err(error) => {
                log::debug!("`.url` link target check failed for {url}: {error}");
                ShortcutTarget::Unresolved
            }
        }
    }

    /// リンク先のクラウド上のファイルを、外部で開く URI つきの [`ShortcutTarget::CloudFile`]
    /// にする（#1063）。
    ///
    /// Web URL 能力を持たない FS（将来の追加や差し替えで起こりうる）や URL を引けない項目は
    /// [`ShortcutTarget::Unresolved`] へ落とし、`.url` 自体をシェルへ委譲する。
    fn cloud_file_target(
        fs: &dyn crate::domain::file_system::FileSystem,
        fs_path: &std::path::Path,
        name: &str,
        vpath: VirtualPath,
    ) -> ShortcutTarget {
        let Some(web_fs) = fs.as_web_openable() else {
            return ShortcutTarget::Unresolved;
        };
        match crate::application::web_open::web_open_uri(web_fs, fs_path, name) {
            Ok(uri) => ShortcutTarget::CloudFile {
                location: vpath,
                uri,
            },
            Err(error) => {
                log::debug!("`.url` link target has no open URI for {name}: {error}");
                ShortcutTarget::Unresolved
            }
        }
    }
}

impl FileJob for ShortcutResolveJob {
    fn op_type(&self) -> usize {
        file_op::RESOLVE_SHORTCUT
    }

    /// 進捗ダイアログを伴わない読み取り系ジョブなので Concurrent レーンで実行する。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 実行直前のキャンセル確認。投入後に別の場所へ移った要求を走らせない。
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        // `.url` の候補は URL の構文だけで選ばれているので、リンク先の実体で確定させる。
        let target = self.confirm_cloud_target(self.resolve_target());
        // 解決後の二度目の確認。応答しない参照先で長く待った後の結果は、その間にユーザーが
        // 移動していれば捨てる（通知すると意図しない遷移やトーストになる）。
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        self.shortcut_notifier
            .notify_shortcut_resolved(super::ShortcutResolvedPayload {
                job_id: ctx.job_id,
                pane_index: self.request.pane_index,
                view_id: self.request.view_id,
                link_path: self.request.link_path.clone(),
                link_name: self.request.link_name.clone(),
                symlink_item: match &self.request.subject {
                    LinkSubject::Symlink(item) => Some(item.clone()),
                    LinkSubject::File(_) => None,
                },
                target,
            });
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── ListDirectoryJob (Concurrent レーン) ─────────────────────────────────
// list view のディレクトリ列挙を JobManager の Concurrent レーンで実行する。
// 結果データ (Vec<FileItem>) は execute の戻り値では運べないため、専用の
// `ListDirectoryNotifier` 経由でカスタムウィンドウメッセージとして UI へ送る。

use crate::application::navigator::Navigator;

/// list view のディレクトリ列挙ジョブ。Concurrent レーンで `thread::spawn` 実行される。
pub struct ListDirectoryJob {
    pub req: crate::application::navigator::NavigationRequest,
    pub pane_index: usize,
    pub list_notifier: Arc<dyn super::ListDirectoryNotifier>,
}

impl FileJob for ListDirectoryJob {
    fn op_type(&self) -> usize {
        file_op::LIST_DIR
    }

    /// 進捗ダイアログを伴わない読み取り系ジョブなので Concurrent レーンで実行する。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 実行直前にキャンセルトークンを確認しつつ、スキャン自体にもトークンを渡して
        // バッチ境界での中途キャンセルを効かせる（巨大ディレクトリのスキャンが
        // ナビ切替後に数百件以内で停止する）。完了後の load は、列挙完了後に
        // 古いナビゲーション要求として捨てるケースを拾う。
        let cancelled_before = ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed);
        let result = if cancelled_before {
            Err(AppError::OperationCancelled)
        } else {
            // 各バッチ到着ごとに AppMessage::ListDirPartial を UI へ送り、巨大ディレクトリでも
            // 全件スキャン完了を待たずに行を逐次表示する (#533)。確定は notify_list_complete。
            let on_batch =
                |items: Vec<FileItem>, nav: Option<crate::application::navigator::NavCommit>| {
                    self.list_notifier
                        .notify_list_partial(super::ListDirPartial {
                            job_id: ctx.job_id,
                            pane_index: self.pane_index,
                            items,
                            nav,
                        });
                };
            match Navigator::list_for_request(
                &self.req,
                Some(ctx.cancellation_token),
                Some(&on_batch),
            ) {
                Ok(prep) => {
                    if ctx
                        .cancellation_token
                        .load(std::sync::atomic::Ordering::Relaxed)
                    {
                        Err(AppError::OperationCancelled)
                    } else {
                        Ok(prep)
                    }
                }
                Err(e) => Err(e),
            }
        };

        // 完了通知は成功・失敗・キャンセルのいずれでも必ず 1 回送る。受信側 (UI スレッド) で
        // `Box::from_raw` による回収・JobId 一致タブ照合・stale 破棄を行う。
        self.list_notifier
            .notify_list_complete(super::ListDirCompletion {
                job_id: ctx.job_id,
                pane_index: self.pane_index,
                path: self.req.path.clone(),
                result,
            });

        // `run_job` の汎用 `notify_complete` は UI 側で `op_type == LIST_DIR` を早期 return
        // するため、ここでは常に `Ok(())` を返して成功扱いとしてよい。
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── TreeExpansionJob (Concurrent レーン) ────────────────────────────────
// tree view の子要素展開を JobManager の Concurrent レーンで実行する。
// 結果データ (Vec<FileItem>) は execute の戻り値では運べないため、専用の
// `TreeExpansionNotifier` 経由でカスタムウィンドウメッセージとして UI へ送る。
//
// `producer` をクロージャとして受け取ることで、標準的なディレクトリ列挙
// (fs.list_directory + filter + sort) と、OneDrive ルート等のカスタム展開
// (OAuth API + ラベル動的構築) の両方を同じジョブ型で扱える。

use crate::domain::file_system::FileItem;

/// tree view 子要素展開ジョブが Concurrent ワーカースレッドで呼び出すクロージャ型。
///
/// 引数の `&AtomicBool` はキャンセルトークン。長時間処理の途中で
/// `load(Relaxed)` を覗いて早期中断できる（現状の呼び出し元では未使用、
/// `execute` 側で前後チェックのみ行う）。
pub type TreeExpansionProducer =
    Box<dyn FnOnce(&std::sync::atomic::AtomicBool) -> Result<Vec<FileItem>, AppError> + Send>;

/// 子フォルダー列挙ジョブ。Concurrent レーンで `thread::spawn` 実行される。
///
/// 宛先はツリーのノードとパンくずのフライアウト（#825）の 2 通りで、
/// [`ExpansionTarget`](super::ExpansionTarget) が運ぶ。列挙そのものは同一。
pub struct TreeExpansionJob {
    pub target: super::ExpansionTarget,
    // `&self` でしか呼べない `execute` の中で FnOnce を消費するため、Mutex+Option で take する。
    producer: std::sync::Mutex<Option<TreeExpansionProducer>>,
    pub tree_notifier: Arc<dyn super::TreeExpansionNotifier>,
}

impl TreeExpansionJob {
    /// 標準的なディレクトリ展開: `fs.list_directory()` → `is_dir()`（+ 可視性）フィルター →
    /// 名前順ソート。リストペインと同じ列挙フィルタ（#835 隠し属性 + #1457 常時非表示パターン）
    /// に合わせて対象外ディレクトリを除外する。呼び出し側が親フォルダーの解決済み値を渡す。
    pub fn new_for_directory(
        fs: Arc<dyn FileSystem>,
        path: PathBuf,
        target: super::ExpansionTarget,
        tree_notifier: Arc<dyn super::TreeExpansionNotifier>,
        visibility: crate::application::visibility_filter::VisibilityFilter,
    ) -> Self {
        Self::new_custom(
            target,
            Box::new(move |_token| {
                let items = crate::domain::file_system::collect_directory(fs.as_ref(), &path)?;
                let mut dirs: Vec<FileItem> = items
                    .into_iter()
                    .filter(|i| i.file_type.is_dir() && visibility.admits(i))
                    .collect();
                dirs.sort_by(|a, b| a.name.cmp(&b.name));
                Ok(dirs)
            }),
            tree_notifier,
        )
    }

    /// カスタム展開: `producer` クロージャが任意ロジックで `Vec<FileItem>` を組み立てる。
    /// OneDrive ルート展開（OAuth API + ラベル動的構築）等で使用する。
    pub fn new_custom(
        target: super::ExpansionTarget,
        producer: TreeExpansionProducer,
        tree_notifier: Arc<dyn super::TreeExpansionNotifier>,
    ) -> Self {
        Self {
            target,
            producer: std::sync::Mutex::new(Some(producer)),
            tree_notifier,
        }
    }
}

impl FileJob for TreeExpansionJob {
    fn op_type(&self) -> usize {
        file_op::TREE_EXPAND
    }

    /// 進捗ダイアログを伴わない読み取り系ジョブなので Concurrent レーンで実行する。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 実行直前/直後にキャンセルトークンを確認する。producer 内のロジックは同期 API なので
        // 途中での中断はできないが、(1) spawn 直後の早期キャンセルと (2) 長時間 I/O 完了後に
        // 折りたたみ等で古い展開要求として捨てる、の 2 ケースを拾える。
        let cancelled_before = ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed);
        let result: Result<Vec<FileItem>, AppError> = if cancelled_before {
            Err(AppError::OperationCancelled)
        } else {
            let producer = self.producer.lock().ok().and_then(|mut g| g.take());
            match producer {
                Some(p) => match p(ctx.cancellation_token) {
                    Ok(items) => {
                        if ctx
                            .cancellation_token
                            .load(std::sync::atomic::Ordering::Relaxed)
                        {
                            Err(AppError::OperationCancelled)
                        } else {
                            Ok(items)
                        }
                    }
                    Err(e) => Err(e),
                },
                None => Err(AppError::Io(std::io::Error::other(
                    "TreeExpansionJob producer already consumed",
                ))),
            }
        };

        // 完了通知は成功・失敗・キャンセルのいずれでも必ず 1 回送る。受信側 (UI スレッド) で
        // `Box::from_raw` による回収・`target` による宛先の振り分け・`completion.job_id` と
        // 宛先側の in-flight 記録の照合・不一致時の payload 破棄を行う。
        self.tree_notifier
            .notify_tree_expansion_complete(super::TreeExpansionCompletion {
                job_id: ctx.job_id,
                target: self.target,
                result,
            });

        // `run_job` の汎用 `notify_complete` は UI 側で `op_type == TREE_EXPAND` を早期 return
        // するため、ここでは常に `Ok(())` を返して成功扱いとしてよい。
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── ApplyViewPropsJob (Concurrent レーン) ────────────────────────────────
// 開始フォルダー以下のサブツリーを再帰的に走査し、各子孫フォルダーの正規 URL
// （`folder_views` のキー）を収集する（Dolphin `ApplyViewPropsJob` 相当・#485）。
//
// ビュー設定（`ViewProperties`）の実際の書き込みは UI スレッドで行う（config は
// ロックを持たず UI スレッド単独書き込みが不変条件のため）。本ジョブは走査＝キー収集に
// 徹し、UI スレッドと共有する `collected`（`Arc<Mutex<Vec<String>>>`）へ積む。完了後に
// UI スレッドがこれを読み出してスナップショットを一括適用する。
//
// 進捗は汎用 `progress` コールバックでフォルダー数として通知し、キャンセルはディレクトリ
// 境界およびバッチ境界（`list_directory` にトークンを渡す）で効く。reparse point
// （junction / symlink / mount point）は再帰しない（cycle・重複列挙の回避。search walk と同方針）。

use crate::domain::virtual_path::VirtualPath;

/// サブツリー一括適用の走査ジョブ。Concurrent レーンで `thread::spawn` 実行される。
pub struct ApplyViewPropsJob {
    /// 走査の起点フォルダー。
    pub start: VirtualPath,
    /// 起点と同一スキームの FileSystem。サブツリー全体を同一 FS で列挙する
    /// （アーカイブ侵入は除外するのでスキームは一定）。
    pub fs: Arc<dyn FileSystem>,
    /// 収集した子孫フォルダーの正規 URL。UI スレッドが完了時に読み出して config へ適用する。
    pub collected: Arc<std::sync::Mutex<Vec<String>>>,
}

impl ApplyViewPropsJob {
    /// `dir` 配下を深さ優先で走査し、子孫フォルダーの正規 URL を `collected` へ積む。
    /// 起点自身（`is_root`）の列挙エラーは呼び出し元へ伝播し、配下のエラー（アクセス拒否等）は
    /// スキップして走査を続ける。
    fn walk(&self, dir: &VirtualPath, ctx: &JobContext, is_root: bool) -> Result<(), AppError> {
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Err(AppError::OperationCancelled);
        }
        let mut sink = crate::domain::file_system::VecSink::default();
        match self
            .fs
            .list_directory(&dir.to_fs_path(), &mut sink, Some(ctx.cancellation_token))
        {
            Ok(()) => {}
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            // 起点自身が読めない場合はジョブ失敗として伝播（0 件と区別）。
            Err(e) if is_root => return Err(e),
            // 配下の列挙エラーはスキップして続行する。
            Err(_) => return Ok(()),
        }

        for item in sink.items {
            if item.file_type == crate::domain::file_system::FileType::ParentDir
                || !item.file_type.is_dir()
            {
                continue;
            }
            // reparse point（directory junction / symlink / volume mount point）は再帰しない。
            // LocalFileSystem は junction も Directory として返すため、属性で弾かないと
            // junction cycle（例: C:\Users\...\Application Data）へ入り無限走査になる。
            if item.is_reparse_point() {
                continue;
            }
            // 子 VirtualPath はダブルクリック・ナビゲートと同一導出（キー整合の単一ソース）。
            let child = dir.child_for_listing_item(&item.path.to_string_lossy(), &item.name);
            // ファイルシステムでない Shell 名前空間（PC・ネットワーク・コントロールパネル）へは
            // 降りない（#2298）。起点の判定（`supports_apply_view_props`）は起点しか見ないが、
            // FS ビットの立つ `shell:Desktop` の直下には PC 等が並び、PC から全ドライブを走査する
            // （2026-09-27 実測）。
            if let VirtualPath::Shell(parsing_name) = &child
                && !crate::infrastructure::shell_filesystem::shell_location_is_filesystem(
                    parsing_name,
                )
            {
                continue;
            }
            let count = {
                let mut guard = self.collected.lock().unwrap_or_else(|e| e.into_inner());
                guard.push(child.to_canonical_url());
                guard.len()
            };
            // 総数は走査完了まで未知のため、単一ダイアログ（件数バー無し）を使い、進捗は
            // item_text にフォルダー数で見せる（total_items=1・processed_items>0 で reveal）。
            (ctx.progress)(ProgressInfo {
                total_items: 1,
                processed_items: count,
                total_bytes: 0,
                processed_bytes: 0,
                current_item_name: crate::fl!("apply-viewprops-progress", count = count),
                byte_scope: ByteProgressScope::Item,
            });
            self.walk(&child, ctx, false)?;
        }
        Ok(())
    }
}

impl FileJob for ApplyViewPropsJob {
    fn op_type(&self) -> usize {
        file_op::APPLY_VIEW_PROPS
    }

    /// サブツリー走査は時間がかかり得るが読み取り主体（config 書き込みは UI スレッド）で、
    /// 他のファイル操作をブロックすべきでないため Concurrent レーンで実行する。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 収集結果（`collected`）は UI スレッドが完了通知後に読み出す。ここでは走査の
        // 成否（起点が読めたか・キャンセルされたか）だけを `Result` で返す。
        self.walk(&self.start, ctx, true)
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

use crate::application::folder_sync::{
    SyncCopy, SyncDirection, SyncPlan, SyncScan, classify_level, content_pairs, resolve_content,
};
use crate::domain::file_system::{NameEquivalence, VecSink};
use crate::domain::job_ui::NoopJobUiDelegate;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// 2 フォルダーを再帰的に突き合わせて差分を集める走査ジョブ（#940）。
///
/// 判定は [`classify_level`] に閉じており、ここは列挙と再帰だけを担う。集めた差分は
/// モード非依存で、ミラー / 更新の別はプレビュー側が [`SyncPlan::from_scan`] で決める。
pub struct SyncScanJob {
    /// 左（アクティブペイン）の起点。
    pub source_root: VirtualPath,
    /// 右（逆ペイン）の起点。
    pub target_root: VirtualPath,
    pub source_fs: Arc<dyn FileSystem>,
    pub target_fs: Arc<dyn FileSystem>,
    /// 収集先。UI スレッドが完了時に読み出してプレビューへ渡す。
    pub collected: Arc<Mutex<SyncScan>>,
    /// 更新日時を「同時刻」とみなす許容差（#1485）。比較マーク（#861）と同じ索引を通るので、
    /// **同じ 2 つのフォルダーを見比べたときの判定が両者で一致する**。
    pub timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    /// 同サイズのファイル組の内容まで比べる（#1383）。列挙の後に [`ContentCompareJob`] を
    /// 再利用して読み取り、結果を [`resolve_content`] で走査結果へ畳む。
    pub compare_content: bool,
}

impl SyncScanJob {
    fn walk(
        &self,
        source: &VirtualPath,
        target: &VirtualPath,
        prefix: &str,
        case: NameEquivalence,
        ctx: &JobContext,
        is_root: bool,
    ) -> Result<(), AppError> {
        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        let (Some(source_items), Some(target_items)) = (
            self.list(&self.source_fs, source, ctx, is_root)?,
            self.list(&self.target_fs, target, ctx, is_root)?,
        ) else {
            return Ok(());
        };
        let out = classify_level(
            source,
            target,
            prefix,
            &source_items,
            &target_items,
            case,
            self.timestamp_tolerance,
            self.compare_content,
        );
        let found = {
            let mut guard = self.collected.lock().unwrap_or_else(|e| e.into_inner());
            guard.entries.extend(out.entries);
            guard.skipped_links += out.skipped_links;
            guard.entries.len()
        };
        // 総数は走査完了まで未知のため、単一ダイアログ（件数バー無し）で見つけた差分の件数を
        // 出す（`ApplyViewPropsJob` と同じ形。total_items=1・processed_items>0 で reveal）。
        (ctx.progress)(ProgressInfo {
            total_items: 1,
            processed_items: found.max(1),
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: crate::fl!("sync-scan-progress", count = found),
            byte_scope: ByteProgressScope::Item,
        });
        for (source_child, target_child, relative) in out.descend {
            self.walk(&source_child, &target_child, &relative, case, ctx, false)?;
        }
        Ok(())
    }

    /// 1 フォルダーを列挙する。
    ///
    /// 起点自身が読めないのはジョブの失敗（比較相手が無い）。配下が読めない場合は `None` を
    /// 返してその枝を飛ばす。片側だけ読めた状態で突き合わせると、読めなかった側が丸ごと
    /// 「相手に無い」に見え、ミラーがそのフォルダーを消しにかかるため、**両側が読めた枝しか
    /// 差分にしない**。
    ///
    /// 飛ばした枝は握りつぶさず [`SyncScan::unreadable`] に数える。その枝には何も起きない
    /// （コピーも削除もされない）が、プレビューはその分だけ不完全なので、件数を必ず提示して
    /// 「差分はありません」と誤解させないようにする。
    fn list(
        &self,
        fs: &Arc<dyn FileSystem>,
        dir: &VirtualPath,
        ctx: &JobContext,
        is_root: bool,
    ) -> Result<Option<Vec<FileItem>>, AppError> {
        let mut sink = VecSink::default();
        match fs.list_directory(&dir.to_fs_path(), &mut sink, Some(ctx.cancellation_token)) {
            Ok(()) => Ok(Some(sink.items)),
            Err(AppError::OperationCancelled) => Err(AppError::OperationCancelled),
            Err(e) if is_root => Err(e),
            Err(e) => {
                log::warn!("同期の走査で列挙に失敗（この枝は飛ばす）: {dir:?}: {e}");
                self.collected
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .unreadable += 1;
                Ok(None)
            }
        }
    }
}

impl FileJob for SyncScanJob {
    fn op_type(&self) -> usize {
        file_op::SYNC_SCAN
    }

    /// 走査は読み取りのみで、他のファイル操作をブロックすべきでない（`ApplyViewPropsJob`
    /// と同じ理由）。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 名前照合の同一性規則は両側の FS 能力から決める（#970 / #861 と同じ規約）。
        let case = self
            .source_fs
            .name_equivalence()
            .stricter(self.target_fs.name_equivalence());
        self.walk(&self.source_root, &self.target_root, "", case, ctx, true)?;
        if !self.compare_content {
            return Ok(());
        }
        // 内容比較（#1383）。ロックは組の取り出しの間だけ持ち、読み取り中は離す。
        let pairs = {
            let guard = self.collected.lock().unwrap_or_else(|e| e.into_inner());
            content_pairs(&guard)
        };
        let result = if pairs.is_empty() {
            ContentCompareResult::default()
        } else {
            let out = Arc::new(Mutex::new(ContentCompareResult::default()));
            ContentCompareJob {
                pairs,
                own_fs: self.source_fs.clone(),
                other_fs: self.target_fs.clone(),
                collected: out.clone(),
            }
            .execute(ctx)?;
            let mut guard = out.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        let mut guard = self.collected.lock().unwrap_or_else(|e| e.into_inner());
        resolve_content(&mut guard, &result);
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

/// 走査で確定した [`SyncPlan`] を実行するジョブ（#940）。
///
/// **Undo 情報（`transfer_undo`）は書かない。** 1 ジョブの中でコピーと削除が混在するため、
/// 逆操作を 1 つの Undo エントリで表せない（コピーを消して削除を戻す、を 1 手で正しくやる
/// 手段が無い）。恒久削除（#862）と同じく、呼び出し側も Undo 文脈を登録しない。ミラーの
/// 削除はごみ箱経由なので、そこからの復元で戻せる。
///
/// 行ごとの方向変更（#1383）で、右→左のコピー（[`SyncDirection::ToSource`]）も運ぶ。
pub struct SyncApplyJob {
    pub plan: SyncPlan,
    pub source_fs: Arc<dyn FileSystem>,
    pub target_fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
    /// 更新日時の許容差（#1485）。**承認済みの上書きには使わない**——事前承認のリゾルバは
    /// delegate へ尋ねないので刻む先が無い。使うのは
    /// [`copy_differences`](Self::copy_differences) の「想定外の衝突」側で、そこは実際に
    /// 上書き確認ダイアログが出る。走査（`SyncScanJob`）と同じ値を運ばないと、同じ 1 回の
    /// 同期のなかでプレビューとダイアログが別々の規則で「新しい」を決める。
    pub timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
}

impl SyncApplyJob {
    /// ミラーで右にしか無い項目をごみ箱へ送る。
    fn delete_extras(
        &self,
        ctx: &JobContext,
        progress: &(dyn Fn(ProgressInfo) + Send + Sync),
        done: &AtomicUsize,
    ) -> Result<(), AppError> {
        if self.plan.deletes.is_empty() {
            return Ok(());
        }
        let paths: Vec<PathBuf> = self
            .plan
            .deletes
            .iter()
            .map(|d| d.target.to_fs_path())
            .collect();
        let names: Vec<String> = self
            .plan
            .deletes
            .iter()
            .map(|d| d.target.file_name().unwrap_or_default())
            .collect();
        self.target_fs
            .as_writable()
            .map(|w| {
                w.delete_items(
                    &paths,
                    Some(&names),
                    self.hwnd,
                    Some(progress),
                    Some(ctx.cancellation_token),
                )
            })
            .unwrap_or_else(|| Err(unsupported_write_err()))?;
        done.fetch_add(paths.len(), Ordering::Relaxed);
        Ok(())
    }

    /// 差分を転送する（既定は左→右。行ごとの方向変更で右→左も運ぶ、#1383）。宛先ディレクトリ
    /// ×向きごとにまとめて 1 回の転送にする。
    fn copy_differences(
        &self,
        ctx: &JobContext,
        progress: &(dyn Fn(ProgressInfo) + Send + Sync),
        done: &AtomicUsize,
    ) -> Result<(), AppError> {
        // 事前承認は「プレビューで**上書きと示した**項目」だけに限る。
        //
        // 走査時に宛先が無かった項目はプレビューに「コピー」と出ており、ユーザーはそれを
        // 上書きの承認として見ていない。承認から実行までの間に別プロセスが同名を作った場合、
        // 一括で事前承認していると未提示のファイルを無確認で消してしまう（受け入れ基準
        // 「プレビューに反映されない変更は起きない」に反する）。そちらは通常どおり確認へ回す。
        let silent = NoopJobUiDelegate;
        let mut preapproved = ConflictResolver::preapproved(&silent);
        // 想定外の衝突は**実際にダイアログを出す**ので、走査と同じ許容差を刻む（#1485）。
        // ここを `new` のままにすると、`timestamp_tolerance_secs` を設定した利用者の同期で、
        // プレビューの差分判定とダイアログの「新しい」印が別の規則で決まる。
        let mut unexpected =
            ConflictResolver::for_policy(ctx.ui, true, None, self.timestamp_tolerance);
        for (dest_dir, overwrite, direction, items) in group_by_dest(&self.plan.copies) {
            let conflict: &mut ConflictResolver = if overwrite {
                &mut preapproved
            } else {
                &mut unexpected
            };
            let srcs: Vec<PathBuf> = items.iter().map(|c| c.source.to_fs_path()).collect();
            let names: Vec<String> = items
                .iter()
                .map(|c| c.source.file_name().unwrap_or_default())
                .collect();
            let dest = dest_dir.to_fs_path();
            // 右→左のグループは出所と宛先の FS を入れ替える（#1383）。
            let (from_fs, to_fs) = match direction {
                SyncDirection::ToTarget => (&self.source_fs, &self.target_fs),
                SyncDirection::ToSource => (&self.target_fs, &self.source_fs),
            };
            if use_native_transfer(from_fs.as_ref(), to_fs.as_ref()) {
                from_fs
                    .as_writable()
                    .map(|w| {
                        w.copy_items(
                            &srcs,
                            Some(&names),
                            // 同期はミラーなので改名しない（#1479）。
                            None,
                            &dest,
                            self.hwnd,
                            conflict,
                            Some(progress),
                            Some(ctx.cancellation_token),
                        )
                    })
                    .unwrap_or_else(|| Err(unsupported_write_err()))?;
            } else {
                let count = srcs.len();
                // フォルダー同期は自前のプレビュー・確認フローを持つので、転送の一覧
                // （#1904）はここでは組まない（`preserve_dir_timestamps` と同じ理由）。
                let (_, _, res) = cross_fs_copy_items(
                    srcs,
                    // 同期は一覧を組まないので表示名も要らない。
                    None,
                    // 同期はミラーなので改名しない（#1479）。
                    None,
                    from_fs.clone(),
                    dest,
                    to_fs.clone(),
                    progress,
                    Some(ctx.cancellation_token),
                    conflict,
                    // フォルダー同期はコピー / 移動コマンドとは別の操作で、設定
                    // `file_operations.preserve_dir_timestamps`（#1486）の対象外。
                    false,
                    // フォルダー同期は #2187 の対象外（尋ねない・現状維持）。
                    None,
                    // フォルダー同期は検証しない（#1387）。
                    None,
                );
                res?;
                done.fetch_add(count, Ordering::Relaxed);
                continue;
            }
            done.fetch_add(srcs.len(), Ordering::Relaxed);
        }
        Ok(())
    }
}

impl FileJob for SyncApplyJob {
    fn op_type(&self) -> usize {
        file_op::SYNC_APPLY
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let total = self.plan.total();
        // 各 `copy_items` / `delete_items` は自分が受け取った分だけを 0 から数えるため、
        // そのまま流すと宛先が変わるたびに件数バーが巻き戻る。完了済み件数を足して
        // ジョブ全体の通し番号に直す。
        let done = AtomicUsize::new(0);
        let outer = ctx.progress;
        let report = |info: ProgressInfo| {
            outer(ProgressInfo {
                total_items: total,
                processed_items: done.load(Ordering::Relaxed) + info.processed_items,
                ..info
            });
        };
        // 削除を先に流す。種別違い（右のディレクトリを左の同名ファイルで置き換える）で
        // 順序が逆になると、置いたばかりのファイルを削除が持っていってしまう。
        self.delete_extras(ctx, &report, &done)?;
        self.copy_differences(ctx, &report, &done)
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        // 同期先のルートはジョブが持っていないので `destination` は載せない。その代わり、
        // コピーは項目ごとに書き込む先（`dest_dir` + 名前）を `to` に持つ——上書きした右側の
        // ファイルを宛先パスで引けるように（PR レビュー P2）。同期は `transfer_undo` を作らない
        // ので、`land_subjects` の確かめ直しでは補えない。
        let deletes = self.plan.deletes.iter().map(|d| {
            let path = d.target.to_fs_path();
            SubjectItem::of(d.target.file_name().unwrap_or_default(), &path)
        });
        let copies = self.plan.copies.iter().map(|c| {
            let name = c.source.file_name().unwrap_or_default();
            let mut item = SubjectItem::of(name.clone(), &c.source.to_fs_path());
            item.to = sync_copy_destination(&c.dest_dir, &name);
            item
        });
        Some(OperationSubjects::new(deletes.chain(copies), None))
    }
}

/// 選択ファイルのハッシュを計算し、デジタル署名を検証するジョブ（#643 / #1240）。
///
/// 読み取りしかしないので `Concurrent` レーン（`SyncScanJob` / `ApplyViewPropsJob` と同じ
/// 理由——ファイル操作をブロックすべきでない）。結果は `collected` に積み、UI スレッドが
/// 完了通知（`op_type = HASH_FILES`）で読み出してダイアログを出す。
///
/// **1 件の失敗でバッチを捨てない。** 読めないファイル（権限・ロック・ネットワーク断）が
/// 混ざっても他の結果は返し、失敗は [`FileHashEntry::outcome`] に文言として残す。中断するのは
/// キャンセルのときだけで、これは全体の停止を意味する。
pub struct FileHashJob {
    pub items: Vec<HashTarget>,
    /// 対象の出所 FS。`open_read` さえ実装していればローカル・アーカイブ内・クラウド・
    /// 接続型のいずれでもよい。
    pub fs: Arc<dyn FileSystem>,
    pub algorithms: Vec<HashAlgorithm>,
    /// 署名検証器（#1240）。`None` なら署名は見ない。
    ///
    /// **渡すかどうかで「ローカルかどうか」を表す。** `WinVerifyTrust` は実ファイルパスを
    /// 要求するので、対象がローカルのときだけ呼び出し側が渡す。ここでパスの見た目から
    /// 判定してはいけない——アーカイブ内の項目も絶対パスに見える。
    ///
    /// この検証は**ネットワーク（失効確認）に出る**。ジョブスレッドで走るのはそのためで、
    /// UI スレッドから同じ経路を呼んではならない。
    pub verifier: Option<Arc<dyn SignatureVerifier>>,
    /// 収集先。UI スレッドが完了時に読み出す。
    pub collected: Arc<Mutex<Vec<FileHashEntry>>>,
}

impl FileHashJob {
    /// 1 件を計算する。戻り値の `Err` は**キャンセルだけ**（＝ジョブ全体の中断）。
    /// 読み取り失敗はエントリの中に畳んで `Ok` で返す。
    fn hash_one(
        &self,
        target: &HashTarget,
        ctx: &JobContext,
        report: &dyn Fn(u64, &str),
        done_bytes: u64,
    ) -> Result<FileHashEntry, AppError> {
        let outcome = self
            .fs
            .open_read(&target.path)
            .and_then(|mut reader| {
                hash_stream(
                    reader.as_mut(),
                    &self.algorithms,
                    None,
                    Some(ctx.cancellation_token),
                    &|n| report(done_bytes + n, &target.name),
                )
            })
            .map_err(|e| {
                // キャンセルはこの 1 件の失敗ではなくジョブ全体の中断。エントリに畳むと
                // 「読めなかったファイル」として残り、ユーザーが自分で止めたことが
                // 失敗に見える。
                if matches!(e, AppError::OperationCancelled) {
                    return e;
                }
                log::warn!("ハッシュ計算に失敗: {}: {e}", target.path.display());
                e
            });
        match outcome {
            Err(AppError::OperationCancelled) => Err(AppError::OperationCancelled),
            other => Ok(FileHashEntry {
                target: target.clone(),
                outcome: other.map_err(|e| e.to_string()),
                signature: None,
            }),
        }
    }

    /// 1 件のデジタル署名を検証する（#1240）。検証器が無ければ `None`（＝未検証）。
    ///
    /// **失敗しても `Err` を返さない。** ハッシュ側と同じく、1 件の署名が見られなかっただけで
    /// バッチを捨てない。読み取れなかったこと自体は文言として残し、行に出す。
    fn verify_signature(
        &self,
        target: &HashTarget,
    ) -> Option<Result<crate::application::file_signature::SignatureReport, String>> {
        let verifier = self.verifier.as_ref()?;
        Some(verifier.verify(&target.path).map_err(|e| {
            log::warn!("署名検証に失敗: {}: {e}", target.path.display());
            e.to_string()
        }))
    }

    /// 実体の目印を撮る。署名を見ないとき（`verifier` が無い）は撮らない。
    ///
    /// ハッシュを読む経路（`open_read`）と署名を見る経路（`WinVerifyTrust` がパスから開き直す）は
    /// 別々にファイルを開くため、**その間に差し替えられると別の実体の結果が 1 行に並ぶ**。
    /// 前後で突き合わせて検出するために撮る。
    ///
    /// **サイズと更新日時では足りない**（同じサイズへ差し替えて日時を戻せば一致する）ので、
    /// ボリューム連番・ファイル ID・変更時刻まで見る
    /// [`FileIdentity`](crate::application::file_signature::FileIdentity) を使う。
    fn identity(
        &self,
        target: &HashTarget,
    ) -> Option<crate::application::file_signature::FileIdentity> {
        self.verifier.as_ref()?.identity(&target.path)
    }
}

impl FileJob for FileHashJob {
    fn op_type(&self) -> usize {
        file_op::HASH_FILES
    }

    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 総量は一覧が持つサイズの合計。全件分を先に知れるので `ByteProgressScope::Job` を
        // 名乗れ、転送速度と残り時間（#904）がそのまま出る。
        let total_bytes: u64 = self.items.iter().map(|i| i.size).sum();
        let total_items = self.items.len();
        let outer = ctx.progress;
        let processed_items = AtomicUsize::new(0);
        let report = |bytes: u64, name: &str| {
            outer(ProgressInfo {
                total_items,
                processed_items: processed_items.load(Ordering::Relaxed),
                total_bytes,
                // 一覧のサイズは古いことがあり、実際に読めた量が上回ると割合が 100% を
                // 超えてバーが壊れる。総量側は動かせない（残り時間の分母）ので分子を止める。
                processed_bytes: bytes.min(total_bytes),
                current_item_name: name.to_string(),
                byte_scope: ByteProgressScope::Job,
            })
        };

        let mut done_bytes = 0u64;
        for target in &self.items {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            // 読み出しが始まる前に「今どのファイルか」を出す。大きいファイルでは最初の
            // チャンクが返るまで名前が前のファイルのままになる。
            report(done_bytes, &target.name);

            // 署名を見るときだけ、ハッシュを読む前の実体を控える（後述の突き合わせ用）。
            let identity_before = self.identity(target);

            let mut entry = self.hash_one(target, ctx, &report, done_bytes)?;
            // 署名の検証は**読めたファイルにだけ**行う（#1240）。読めなかった相手に対しては
            // `WinVerifyTrust` も同じ理由で失敗し、同じファイルの行に理由の違う失敗が 2 つ
            // 並ぶだけになる。未検証は `None` のまま残り、「署名が無い」とは言わない。
            //
            // 直前にキャンセルを見るのは、この呼び出しが**中断できない**ため。失効確認で
            // ネットワークに出ると数秒返らないことがあり、その分だけ停止が遅れる。
            if entry.outcome.is_ok() && !ctx.cancellation_token.load(Ordering::Relaxed) {
                entry.signature = self.verify_signature(target);

                // **ハッシュと署名は同じ実体のものでなければならない。** 両者は別々にファイルを
                // 開くので、その間に差し替えられると「旧内容のハッシュ」と「新内容の署名は有効」が
                // 同じ行に並ぶ。ダウンロードの完了や別プロセスの更新で普通に起こり得るうえ、
                // この画面は配布物の安全性の判断に使うため、混ざった結果は最も出してはいけない。
                // 検出したらどちらの結果も出さない（片方だけ残すと、残した側が確かめ済みに見える）。
                //
                // **目印が取れなかった場合は「変わっていない」ではなく「確かめられない」。**
                // 撮れなかったこと自体は同一性の根拠にならず、`None == None` を一致として
                // 通すと、消えたファイルや権限の変化を黙って素通りさせる。
                if self.verifier.is_some() {
                    let identity_after = self.identity(target);
                    match (identity_before, identity_after) {
                        (Some(before), Some(after)) if before == after => {}
                        (Some(_), Some(_)) => {
                            log::warn!("検証中にファイルが変わった: {}", target.path.display());
                            entry.outcome = Err(crate::fl!("file-verify-changed-during-check"));
                            entry.signature = None;
                        }
                        _ => {
                            log::warn!(
                                "検証中に実体が変わっていないことを確かめられなかった: {}",
                                target.path.display()
                            );
                            entry.outcome = Err(crate::fl!("file-verify-identity-unknown"));
                            entry.signature = None;
                        }
                    }
                }
            }
            // 進捗の積み上げには**実際に読めた量**を使う（一覧のサイズではなく）。失敗した
            // 件はサイズ分を足す——足さないと以降の割合が総量に届かず、バーが最後まで
            // 行かない。
            done_bytes += match &entry.outcome {
                Ok(o) => o.bytes_hashed,
                Err(_) => target.size,
            };
            processed_items.fetch_add(1, Ordering::Relaxed);
            self.collected
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(entry);
            report(done_bytes, &target.name);
        }
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

/// 選択項目の合計サイズを求めるジョブ（#39）。
///
/// 列挙しかしないので `Concurrent` レーン（`SyncScanJob` / `FileHashJob` と同じ理由——
/// ファイル操作をブロックすべきでない）。結果は専用通知 [`FolderSizeNotifier`] で UI へ返し、
/// **進捗ダイアログは出さない**（`FOLDER_SIZE` は `Dedicated`）。数フォルダーぶん測るたびに
/// ダイアログが開いては閉じるのでは、オンデマンドで気軽に押せる操作にならない。中断は
/// ダイアログのキャンセルボタンではなく、移動・再要求で UI 側が `request_cancel` する。
///
/// **1 件の失敗でバッチを捨てない。** 読めないフォルダーが混ざっても他の対象の結果は返し、
/// 失敗は [`FolderSizeEntry::outcome`] に文言として残す（#643 の `FileHashJob` と同じ判断）。
///
/// [`FolderSizeNotifier`]: super::FolderSizeNotifier
pub struct FolderSizeJob {
    pub targets: Vec<FolderSizeTarget>,
    /// 対象の出所 FS。`list_directory` さえ実装していればどの FS でもよい。
    pub fs: Arc<dyn FileSystem>,
    /// 対象ごとの結果。UI スレッドが完了通知（[`FolderSizePhase::Finished`]）で読み出す。
    pub collected: Arc<Mutex<Vec<FolderSizeEntry>>>,
    pub notifier: Arc<dyn super::FolderSizeNotifier>,
    /// 保持フィルター（#1347・#2229）の照合語。フォルダー対象の配下だけを絞る
    /// （トップレベルの対象がファイルなら関わらず数える。`measure_target` の規約）。
    /// メタデータ条件（`width:` 等, #2577）も含めて評価する。
    pub mask: Option<String>,
    /// ディスク使用量の計算（#1481）。`true` なら論理サイズに加えて占有サイズも求める
    /// （ファイル 1 件ごとにハンドルを開くので重い）。`false` は従来どおり probe を一切呼ばない。
    pub on_disk: bool,
}

/// 走査中の通知を間引く間隔。
///
/// 進捗はフォルダーを 1 つ読み終えるたびに上がってくるので、小さいフォルダーが大量にある
/// 木では毎秒数千回になる。そのまま `PostMessage` するとメッセージキューを埋めて UI が
/// もたつく（汎用の進捗経路が 100ms で間引いているのと同じ理由）。
const FOLDER_SIZE_NOTIFY_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

impl FolderSizeJob {
    fn notify(&self, ctx: &JobContext, totals: FolderSizeTotals, phase: super::FolderSizePhase) {
        self.notifier.notify_folder_size(super::FolderSizeUpdate {
            job_id: ctx.job_id,
            totals,
            phase,
        });
    }

    fn push(&self, entry: FolderSizeEntry) {
        self.collected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(entry);
    }
}

impl FileJob for FolderSizeJob {
    fn op_type(&self) -> usize {
        file_op::FOLDER_SIZE
    }

    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 確定した分の累計。走査中の 1 件は含まず、通知のときだけその時点の途中経過を足す
        // （途中経過を確定側へ書き戻すと、失敗した対象の分が最終結果に混ざる）。
        let mut done = FolderSizeTotals::default();
        let last_sent = std::cell::Cell::new(std::time::Instant::now());
        // 1 回だけ組んで全対象で使い回す（`ItemCondition::matcher` と同じ理由）。メタデータ条件
        // （#2577）は走査中にこのジョブのスレッドで 1 件ずつ読んで評価する。
        let mask = self
            .mask
            .as_deref()
            .map(crate::application::subtree_mask::SubtreeMask::parse);

        // 占有の計測器は全対象で 1 つ（ハードリンクの重複を対象をまたいで除くため）。
        let probe = crate::infrastructure::local_filesystem::query::file_allocation;
        let mut tally = self
            .on_disk
            .then(|| crate::application::folder_size::AllocationTally::new(&probe));

        for target in &self.targets {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                self.notify(ctx, done, super::FolderSizePhase::Cancelled);
                return Err(AppError::OperationCancelled);
            }

            let report = |partial: FolderSizeTotals| {
                let now = std::time::Instant::now();
                if now.duration_since(last_sent.get()) < FOLDER_SIZE_NOTIFY_INTERVAL {
                    return;
                }
                last_sent.set(now);
                let mut running = done;
                running.add(partial);
                self.notify(ctx, running, super::FolderSizePhase::Running);
            };

            // 直接 stat した mtime を列挙前に取っておく（ローカルのフォルダーだけ）。計算そのものが
            // 配下を列挙するので、計算後に取ると「今回の計算で進んだ値」を保存してしまい、
            // 次に開いたときの照合が常に不一致になる。列挙の前に取るぶん、計算中に起きた変化は
            // 保守的に「陳腐化」側へ倒れる（次回開いたときに古い扱いになるだけで、害はない）。
            let direct = if target.is_dir {
                match &target.path {
                    crate::domain::virtual_path::VirtualPath::Physical(p) => {
                        crate::infrastructure::local_filesystem::query::direct_modified(p)
                    }
                    // クラウド・書庫・接続型は一覧の mtime のまま（一覧の値が API 由来で
                    // 信頼できる、または直接 stat する手段が無い）。
                    _ => None,
                }
            } else {
                None
            };

            // Physical でない対象の論理サイズ代用は `measure_target` が担う（tally を渡すだけ）。
            match crate::application::folder_size::measure_target(
                self.fs.as_ref(),
                target,
                Some(ctx.cancellation_token),
                &report,
                mask.as_ref(),
                &crate::infrastructure::item_metadata::MetadataResolver,
                tally.as_mut(),
            ) {
                // キャンセルはこの 1 件の失敗ではなくジョブ全体の中断。エントリに畳むと
                // 「読めなかったフォルダー」として残り、ユーザーが自分で止めたことが失敗に見える。
                Err(AppError::OperationCancelled) => {
                    self.notify(ctx, done, super::FolderSizePhase::Cancelled);
                    return Err(AppError::OperationCancelled);
                }
                Ok(totals) => {
                    done.add(totals);
                    let mut target = target.clone();
                    if let Some(direct) = direct {
                        target.modified = Some(direct);
                    }
                    self.push(FolderSizeEntry {
                        target,
                        outcome: Ok(totals),
                    });
                }
                Err(e) => {
                    log::warn!("フォルダーサイズの計算に失敗: {}: {e}", target.name);
                    // 丸ごと読めなかった対象も「読めなかった枝」として数える。数えないと、
                    // 1 つも読めていないのに `0 B` が但し書き無しで出る。
                    done.unreadable += 1;
                    self.push(FolderSizeEntry {
                        target: target.clone(),
                        outcome: Err(e.to_string()),
                    });
                }
            }
        }

        // 結果を積み終えてから完了を告げる。先に告げると UI が空の `collected` を読む。
        self.notify(ctx, done, super::FolderSizePhase::Finished);
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

/// コピーを「宛先ディレクトリ × 上書きかどうか」でまとめる。
///
/// 宛先でまとめるのは `copy_items` が宛先 1 つに複数の元を渡す形のため（階層をまたぐ同期は
/// この単位に割り直す必要がある）。向き（#1383）でも分けるのは、出所 FS と宛先 FS が
/// 入れ替わるため。上書きかどうかでも分けるのは、事前承認できるのが
/// 「プレビューで上書きと示した項目」だけで、同じ呼び出しに新規コピーを混ぜると
/// そちらまで無確認で上書きしてしまうため。最初に現れた順序を保つ（プレビューの並びと
/// 実行順を一致させる）。
pub(super) fn group_by_dest(
    copies: &[SyncCopy],
) -> Vec<(VirtualPath, bool, SyncDirection, Vec<&SyncCopy>)> {
    let mut groups: Vec<(VirtualPath, bool, SyncDirection, Vec<&SyncCopy>)> = Vec::new();
    let mut index: HashMap<(String, bool, bool), usize> = HashMap::new();
    for copy in copies {
        let key = (
            copy.dest_dir.to_canonical_url(),
            copy.overwrite,
            // `SyncDirection` は Hash を持たないので、向きは「右→左か」の真偽で鍵に入れる。
            copy.direction == SyncDirection::ToSource,
        );
        match index.get(&key) {
            Some(&at) => groups[at].3.push(copy),
            None => {
                index.insert(key, groups.len());
                groups.push((
                    copy.dest_dir.clone(),
                    copy.overwrite,
                    copy.direction,
                    vec![copy],
                ));
            }
        }
    }
    groups
}

// ============================================================================
// 重複ファイル検索（#879）
// ============================================================================

use crate::application::duplicate_finder::{
    DUPLICATE_HASH, DuplicateCandidate, DuplicateGroup, DuplicateHashCache, DuplicateScan, HashKey,
    PARTIAL_HASH_BYTES, dedup_by_path, group_by_hash, group_by_size, keep_group,
};
use crate::application::file_hash::HashOutcome;
use crate::application::item_condition::{ItemCondition, ItemConditionMatcher};
use crate::domain::file_system::FileType;
use std::path::Path;
use std::sync::atomic::AtomicU64;

/// 第 2 段（先頭ハッシュ）の結果。
enum HeadPass {
    /// 先頭ハッシュが揃った。値で細分して、複数残った組だけ第 3 段へ送る。
    Hashed(Vec<(DuplicateCandidate, HashKey)>),
    /// この群は**先頭だけを読めない**対象を含む（RAR の上限超過。#1094）ので、先頭比較を
    /// 諦めて群ごと全体ハッシュで比べる。中身は読めた候補（読み取りに失敗したものは除く）。
    ///
    /// その 1 件だけを全体ハッシュにするのでは足りない。比較キーは `(16 進値, 打ち切ったか)` で、
    /// 全体ハッシュは先頭ハッシュと**値も打ち切りの別も**食い違うため、相手と同じ組に入る道が
    /// 無い（＝内容が同じでも必ず取りこぼす）。読む量は増えるが、全員を同じ土俵に載せる。
    NeedsWholeGroup(Vec<DuplicateCandidate>),
}

/// 走査起点からの相対パスを 1 段のばす。区切りは `/`（`folder_sync` の `join_relative` と同じ
/// 表記——実パスではなく人に見せる相対表記なので、FS ごとの区切り文字には合わせない）。
fn join_scan_prefix(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}/{name}")
    }
}

/// 指定フォルダー配下の重複ファイルを段階比較で探す走査ジョブ（#879）。
///
/// 読み取りしかしないので `Concurrent` レーン（`SyncScanJob` / `FileHashJob` と同じ理由）。
/// 結果は `collected` に積み、UI スレッドが完了通知（`op_type = FIND_DUPLICATES`）で読み出して
/// 結果ダイアログを出す。
///
/// 段は 3 つ:
///
/// 1. 配下を再帰列挙し、**サイズ**でグループ化する。単独サイズはここで落ちる（1 バイトも
///    読まない）。この段が最も効く。
/// 2. 残った候補の**先頭 [`PARTIAL_HASH_BYTES`] バイト**をハッシュし、値で細分する。
/// 3. まだ複数残っている組だけ**全体**をハッシュし、値で細分したものを重複と確定する。
///
/// 第 2 段で `truncated` が立たなかった（＝読み切った）組は、その値が既に全体ハッシュなので
/// 第 3 段を飛ばす。判定に実測の [`HashOutcome::truncated`] を使うのは、一覧のサイズが
/// 陳腐化していても「読み切ったかどうか」だけは間違えないため。
///
/// **1 件の失敗でバッチを捨てない**（`FileHashJob` と同じ）。読めなかったファイルは候補から
/// 外して件数を数え、残りの判定は続ける。中断するのはキャンセルのときだけ。
pub struct DuplicateScanJob {
    /// 走査の起点（#1466 で複数化）。入れ子の起点で同じファイルが 2 回見つかっても、候補を
    /// パスで重複排除するので自分自身と組にならない。
    pub roots: Vec<DuplicateScanRoot>,
    /// 基準ファイル。空でなければ基準モード（基準を含む群だけを報告する）。
    pub references: Vec<DuplicateReference>,
    /// 走査で見つかった**ファイルにだけ**適用する絞り込み。フォルダーは絞らず降りる。
    /// 基準にはかけない。
    pub filter: Option<ItemCondition>,
    /// `JobManager` が持つセッション内のハッシュキャッシュ（#2565）。同じウィンドウで繰り返す
    /// 走査が共有し、サイズ・更新日時が変わっていないファイルは読み直さない。
    pub hash_cache: Arc<DuplicateHashCache>,
    /// 収集先。UI スレッドが完了時に読み出す。
    pub collected: Arc<Mutex<DuplicateScan>>,
}

/// 重複検索の走査起点 1 件。
pub struct DuplicateScanRoot {
    pub path: PathBuf,
    /// 結果の「場所」に出す起点の表示名。起点が 2 個以上のときだけ `ラベル/相対パス` の先頭に付く。
    pub label: String,
    /// 走査対象の FS。`list_directory` と `open_read` があればよいので、ローカル・アーカイブ内・
    /// クラウド・接続型のいずれでも通る。
    pub fs: Arc<dyn FileSystem>,
}

/// 重複検索の基準ファイル 1 件。探索先とは別の FS にありうるので、読む FS を自分で持つ。
pub struct DuplicateReference {
    pub candidate: DuplicateCandidate,
    pub fs: Arc<dyn FileSystem>,
}

/// FS 表（`DuplicateCandidate::source` の添字先）に `fs` を入れ、その添字を返す。同一インスタンス
/// （`Arc::ptr_eq`）なら既存の添字を再利用する。
fn fs_table_index(table: &mut Vec<Arc<dyn FileSystem>>, fs: &Arc<dyn FileSystem>) -> usize {
    if let Some(at) = table.iter().position(|t| Arc::ptr_eq(t, fs)) {
        return at;
    }
    table.push(fs.clone());
    table.len() - 1
}

/// 走査 1 起点ぶんの文脈（[`DuplicateScanJob::walk`] 用）。
struct WalkEnv<'a, 'b> {
    fs: &'a Arc<dyn FileSystem>,
    /// FS 表での `fs` の添字。
    source: usize,
    filter: Option<&'a ItemConditionMatcher<'a>>,
    ctx: &'a JobContext<'b>,
}

/// 段をまたいで共有する文脈。
struct StageEnv<'a> {
    /// FS 表。候補は `source` でここを引いて開く。
    fss: &'a [Arc<dyn FileSystem>],
    /// 基準モードか（[`keep_group`] の判定に渡す）。
    reference_mode: bool,
}

/// 進捗の記帳（[`DuplicateScanJob`] 専用）。
///
/// 各ファイルにつき**ちょうど「一覧のサイズ」ぶん**を、生涯で 1 回だけ積む。第 2 段で読んだ
/// 先頭ぶんを第 3 段で読み直す（同じバイトを 2 回転送する）が、記帳は 1 回きりなので割合は
/// 単調増加のまま総量へ到達する。
///
/// サイズ群を 1 つ処理し終えるごとに [`sync_to`](Self::sync_to) で「そこまでの総量」へ合わせる。
/// 第 2 段で単独になって脱落したファイルは群から消えてしまい 1 件ずつ数えられないため、
/// 群の切れ目でまとめて帳尻を合わせる。積み残すとバーが最後まで行かない。
struct DuplicateProgress<'a, 'b> {
    ctx: &'a JobContext<'b>,
    total_items: usize,
    total_bytes: u64,
    /// 記帳済みバイト数。
    done: AtomicU64,
    /// 運命が確定したファイル数。
    settled: AtomicUsize,
}

impl DuplicateProgress<'_, '_> {
    /// 現在の記帳量に「読み出し中のファイルの進み」を足して報告する。
    fn report(&self, in_flight: u64, name: &str) {
        (self.ctx.progress)(ProgressInfo {
            total_items: self.total_items,
            processed_items: self.settled.load(Ordering::Relaxed),
            total_bytes: self.total_bytes,
            // 一覧のサイズが実体より小さいと読めた量が総量を超える。総量は動かせない
            // （残り時間の分母）ので分子を止める（`FileHashJob` と同じ）。
            processed_bytes: (self.done.load(Ordering::Relaxed) + in_flight).min(self.total_bytes),
            current_item_name: name.to_string(),
            byte_scope: ByteProgressScope::Job,
        });
    }

    fn credit(&self, bytes: u64) {
        self.done.fetch_add(bytes, Ordering::Relaxed);
    }

    /// 候補 1 件を「調べ終えた」と数える。
    ///
    /// **数えるのは第 2 段（先頭ハッシュ）を終えた時点**で、第 3 段の読み直しでは数えない
    /// （同じファイルを 2 回数えることになる）。件数は「候補のうち何件に手を付けたか」を表す。
    ///
    /// 群の切れ目でしか数えないと、サイズ群が 1 つしか無い走査（同じ大きさのファイルが大量に
    /// ある場合）で件数バーが最後まで 0 のまま張り付く——進捗ダイアログの件数バーは
    /// `processed_items` をそのまま位置に使う。
    fn note_item(&self) {
        self.settled.fetch_add(1, Ordering::Relaxed);
    }

    /// サイズ群の切れ目で、そこまでの累計へ合わせ、**その値で 1 回報告する**。
    ///
    /// 引数は「ここまでに処理し終えたファイルのサイズ合計と件数」。逐次の記帳は必ずこれ以下に
    /// しかならない（1 ファイルあたり最大でもサイズぶんしか積まない）ので、割合は巻き戻らない。
    ///
    /// **合わせるだけでは足りず、報告まで要る。** 直前の報告は最後に読んだファイルの途中値で、
    /// ここで出し直さないと帳尻を合わせた値が 1 度も UI へ届かない——最後の群まで来ても
    /// バーが総量に届かないまま完了する。
    fn sync_to(&self, bytes: u64, items: usize, name: &str) {
        self.done.store(bytes, Ordering::Relaxed);
        self.settled.store(items, Ordering::Relaxed);
        self.report(0, name);
    }
}

impl DuplicateScanJob {
    /// `dir` 配下を深さ優先で列挙し、ファイルを候補として `out` へ積む。
    ///
    /// 起点自身が読めないのはジョブの失敗（探す場所が無い）。配下が読めない枝は飛ばして
    /// 件数を数える——握り潰すと、その枝にある重複を「無い」と伝えることになる。
    ///
    /// `prefix` は起点から `dir` までの相対パス（起点自身なら空）。**下りながら組み立てる**のは、
    /// パスの形から所在を導けない FS があるため（[`DuplicateCandidate::location`]）。
    fn walk(
        env: &WalkEnv,
        dir: &Path,
        prefix: &str,
        out: &mut Vec<DuplicateCandidate>,
        scan: &mut DuplicateScan,
        is_root: bool,
    ) -> Result<(), AppError> {
        let ctx = env.ctx;
        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        let mut sink = VecSink::default();
        match env
            .fs
            .list_directory(dir, &mut sink, Some(ctx.cancellation_token))
        {
            Ok(()) => {}
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            Err(e) if is_root => return Err(e),
            Err(e) => {
                log::warn!("重複検索の列挙に失敗（この枝は飛ばす）: {dir:?}: {e}");
                scan.unreadable_dirs += 1;
                return Ok(());
            }
        }

        let mut subdirs: Vec<(PathBuf, String)> = Vec::new();
        for item in sink.items {
            if item.file_type == FileType::ParentDir {
                continue;
            }
            // リンクはファイル・フォルダーのどちらも対象から外す（#940 と同じ規則）。
            // フォルダーは junction cycle で走査が終わらなくなり、ファイルは独立した複製では
            // ないので削除候補に出してはいけない。
            //
            // **属性ビットとドメインの種別を両方見る。** `FILE_ATTRIBUTE_REPARSE_POINT` を
            // 立てるのはローカル FS だけで、SFTP / FTP はリンクを `FileType::Symlink` +
            // `attributes = 0` で返す（`map_file_type` / `to_file_item`）。属性だけを見ると
            // これらのリンクは通常ファイルの候補に入り、`open_read` がサーバー側で参照先を
            // 辿るので**実体と同じ組に並ぶ**。ユーザーがリンクを残して実体を消せば、ここで
            // 避けたかった参照破壊がそのまま起きる。ローカルのリンクは両方の条件を満たすので、
            // 片方を足しても取りこぼしは増えない。
            //
            // 中身を透過的に読める tag（重複除去など）は実体なので候補に入れる（#2402）。
            if item.file_type == FileType::Symlink || item.is_opaque_reparse_point() {
                scan.skipped_links += 1;
                continue;
            }
            if item.is_dir() {
                let child = join_scan_prefix(prefix, &item.name);
                subdirs.push((item.path, child));
                continue;
            }
            // 絞り込みはファイルにだけかける（フォルダーは上で降りる側に回している）。
            // リンクの除外より後に置くので、リンクの件数は絞り込みに関わらず数える。
            if let Some(filter) = env.filter
                && !filter.matches(&item, &item.name.to_lowercase())
            {
                continue;
            }
            out.push(DuplicateCandidate {
                path: item.path,
                name: item.name,
                size: item.size,
                modified: item.last_modified,
                location: prefix.to_string(),
                source: env.source,
                is_reference: false,
            });
        }
        // 総数は走査が終わるまで分からない。バイトの分母もまだ無いので
        // `ByteProgressScope::Calculating` で「算出中」と言う（#1234）。速度推定はこの間
        // サンプルを積まないため、第 2 段でバイトが動き出したときに初速が跳ねない。
        (ctx.progress)(ProgressInfo {
            total_items: 1,
            processed_items: out.len().max(1),
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: crate::fl!("duplicate-scan-progress", count = out.len()),
            byte_scope: ByteProgressScope::Calculating,
        });

        for (sub, sub_prefix) in subdirs {
            Self::walk(env, &sub, &sub_prefix, out, scan, false)?;
        }
        Ok(())
    }

    /// 1 ファイルを（`limit` があれば先頭だけ）ハッシュする。
    ///
    /// `limit` は**ストリームを開く側にも渡す**。`open_read_bounded` を使わないと、`open_read` が
    /// 実体を丸ごと構築してから返す FS（アーカイブ）で先頭打ち切りの意味が消え、クラウドでは
    /// 全量を転送してしまう。`hash_stream` 側の `limit` は [`HashOutcome::truncated`] を立てる
    /// ためのもので、両方に要る。
    ///
    /// 「先頭だけ読めない」形式（RAR。#1094）は [`AppError::ArchiveEntryTooLarge`] のまま
    /// 呼び出し側へ返す。**読み取り失敗と混ぜてはいけない**——読めているものを「読み取れません
    /// でした」と数えることになる。扱いは [`hash_heads`](Self::hash_heads) が決める。
    ///
    /// トークンも入口へ渡す——書庫の読み口が止められる（#2108）。
    fn hash_file(
        fs: &Arc<dyn FileSystem>,
        path: &Path,
        limit: Option<u64>,
        ctx: &JobContext,
        progress: &dyn Fn(u64),
    ) -> Result<HashOutcome, AppError> {
        let mut reader = match limit {
            Some(l) => fs.open_read_bounded(path, l, Some(ctx.cancellation_token))?,
            None => fs.open_read(path)?,
        };
        hash_stream(
            reader.as_mut(),
            &[DUPLICATE_HASH],
            limit,
            Some(ctx.cancellation_token),
            progress,
        )
    }

    /// ハッシュ結果を [`HashKey`] へ畳む。
    ///
    /// 要求したのは 1 種類だけなので値は必ず入っているが、`unwrap` はしない——`hashes` が
    /// 空でも「空の 16 進値」という**同士でしか一致しない**キーになり、誤って重複と報告する
    /// 方向には倒れない。
    fn key_of(outcome: &HashOutcome) -> HashKey {
        HashKey {
            hex: outcome.get(DUPLICATE_HASH).unwrap_or_default().to_string(),
            truncated: outcome.truncated,
        }
    }

    /// 第 2 段: 各候補の先頭をハッシュする。読めなかったものは候補から外す。
    ///
    /// 「先頭だけ読めない」対象（#1094）に当たっても**途中で抜けない**。抜けると、そこから先の
    /// 候補は記帳（バイト・件数）を素通りしたまま第 3 段へ渡ることになり、群の中で扱いが揃わない
    /// ——件数は群末尾まで進まず、バイトは候補ごとに先頭ぶんだけ足りなくなる。最後まで回して、
    /// **群の全員が同じだけ記帳された状態**で第 3 段へ渡す。
    fn hash_heads(
        &self,
        files: &[DuplicateCandidate],
        ctx: &JobContext,
        p: &DuplicateProgress,
        scan: &mut DuplicateScan,
        env: &StageEnv,
    ) -> Result<HeadPass, AppError> {
        let mut hashed = Vec::with_capacity(files.len());
        // 読めた候補（「先頭だけ読めない」ものを含む）。第 3 段へ渡すのはこれで、読み取りに
        // 失敗したものは入れない——入れると全体ハッシュでもう一度失敗し、`unreadable_files` を
        // 二重に数えることになる。
        let mut readable = Vec::with_capacity(files.len());
        let mut needs_whole_group = false;
        for c in files {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            // 読み出しが始まる前に「今どのファイルか」を出す（大きいファイルでは最初の
            // チャンクが返るまで名前が前のファイルのままになる）。
            p.report(0, &c.name);
            let head = c.size.min(PARTIAL_HASH_BYTES);
            let fs = &env.fss[c.source];
            // 前回の走査で同じ版を計算済みなら読まない（#2565）。記帳は外れたときと同じ量。
            if let Some(key) = self.hash_cache.lookup_head(fs, c) {
                p.credit(head);
                hashed.push((c.clone(), key));
                readable.push(c.clone());
                p.note_item();
                continue;
            }
            let outcome = Self::hash_file(fs, &c.path, Some(PARTIAL_HASH_BYTES), ctx, &|n| {
                p.report(n.min(head), &c.name)
            });
            match outcome {
                Ok(o) => {
                    p.credit(head);
                    let key = Self::key_of(&o);
                    self.hash_cache.store_head(fs, c, &key);
                    hashed.push((c.clone(), key));
                    readable.push(c.clone());
                }
                Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
                // 「先頭だけ読めない」は読み取り失敗ではない（#1094）。この 1 件だけを全体
                // ハッシュにしても**相手と出会えない**——先頭ハッシュを持つ他の候補とは値も
                // 打ち切りの別も食い違い、必ず別の組に落ちる。先頭比較そのものを諦めて、
                // 群ごと全体で比べる。
                //
                // 1 バイトも読んでいないが**先頭ぶんは記帳しておく**。この後の全体ハッシュで
                // 必ず読む分であり、群の中で記帳の仕方を変えないほうが進捗が素直に進む
                // （第 3 段は「先頭は記帳済み」を前提に残りだけを積む）。
                Err(AppError::ArchiveEntryTooLarge(_)) => {
                    log::debug!(
                        "先頭だけを読めないエントリが混ざったので、この群は全体で比べる: {}",
                        c.path.display()
                    );
                    needs_whole_group = true;
                    p.credit(head);
                    readable.push(c.clone());
                }
                Err(e) => {
                    // 読めなかった 1 件でバッチを捨てない。ただし黙って落としもしない——
                    // **このファイルが重複でないことは確かめられていない。**
                    log::warn!("重複検索の先頭ハッシュに失敗: {}: {e}", c.path.display());
                    scan.unreadable_files += 1;
                }
            }
            // 読めても読めなくても「1 件調べた」。第 3 段の読み直しでは数えない。
            p.note_item();
        }
        Ok(if needs_whole_group {
            HeadPass::NeedsWholeGroup(readable)
        } else {
            HeadPass::Hashed(hashed)
        })
    }

    /// 第 3 段: 全体をハッシュして重複を確定する。
    fn hash_whole(
        &self,
        files: Vec<DuplicateCandidate>,
        size: u64,
        ctx: &JobContext,
        p: &DuplicateProgress,
        scan: &mut DuplicateScan,
        env: &StageEnv,
    ) -> Result<(), AppError> {
        let head = size.min(PARTIAL_HASH_BYTES);
        let mut hashed = Vec::with_capacity(files.len());
        for c in files {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            p.report(0, &c.name);
            let fs = &env.fss[c.source];
            // 前回の走査で同じ版を計算済みなら読まない（#2565）。記帳は外れたときと同じ量。
            if let Some(hex) = self.hash_cache.lookup_whole(fs, &c) {
                p.credit(c.size.saturating_sub(head));
                hashed.push((
                    c,
                    HashKey {
                        hex,
                        truncated: false,
                    },
                ));
                continue;
            }
            // 先頭ぶんは第 2 段で記帳済み。読み直しはするが二重には積まない。
            let outcome = Self::hash_file(fs, &c.path, None, ctx, &|n| {
                p.report(n.saturating_sub(head), &c.name)
            });
            p.credit(c.size.saturating_sub(head));
            match outcome {
                Ok(o) => {
                    let key = Self::key_of(&o);
                    self.hash_cache.store_whole(fs, &c, &key.hex);
                    hashed.push((c, key));
                }
                Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
                Err(e) => {
                    log::warn!("重複検索の全体ハッシュに失敗: {}: {e}", c.path.display());
                    scan.unreadable_files += 1;
                }
            }
        }
        for (key, files) in group_by_hash(hashed) {
            Self::push_confirmed(scan, env, files, size, key.hex);
        }
        Ok(())
    }

    /// 内容一致が確定した群を結果へ積む。積む前に**実体の ID で別名を畳む**。
    ///
    /// パスでの重複排除（[`dedup_by_path`]）だけでは、別のパスで同じ実体に届くもの——junction・
    /// ディレクトリ symlink 経由（`C:\link` → `C:\data`）、ドライブ割り当てと UNC
    /// （`Z:\` と `\\nas\share`）、ハードリンク——を見分けられない。それらを「重複」の組にすると、
    /// 「1 個目以外／基準以外を選択」→削除で唯一の実体が消える。そこで最終段で
    /// [`FileSystem::file_identity`] が同じものを 1 件に畳む（先勝ち。基準と同じ実体なら基準を残す）。
    /// ID を取れないもの（`None`。クラウド等）は畳まず、パスの比較だけに頼る。確定群だけに引くので
    /// ハンドルを開く回数は少ない。畳んだ後に [`keep_group`] を再判定し、満たさなければ捨てる
    /// （偽陽性を出すより見逃す側へ倒す）。
    fn push_confirmed(
        scan: &mut DuplicateScan,
        env: &StageEnv,
        files: Vec<DuplicateCandidate>,
        size: u64,
        hex: String,
    ) {
        if !keep_group(env.reference_mode, &files) {
            return;
        }
        let files = fold_identity_aliases(env.fss, files);
        if !keep_group(env.reference_mode, &files) {
            return;
        }
        scan.groups.push(DuplicateGroup { files, size, hex });
    }
}

/// 同じ実体（[`FileSystem::file_identity`] が等しい）のメンバーを 1 件に畳む。入力順を保つ。
/// 先勝ちだが、後から同じ実体の**基準**が来たら基準を残す。`None` は畳まない。
fn fold_identity_aliases(
    fss: &[Arc<dyn FileSystem>],
    files: Vec<DuplicateCandidate>,
) -> Vec<DuplicateCandidate> {
    use crate::domain::file_system::FileIdentity;
    let mut seen: std::collections::HashMap<FileIdentity, usize> = std::collections::HashMap::new();
    let mut out: Vec<DuplicateCandidate> = Vec::with_capacity(files.len());
    for c in files {
        match fss[c.source].file_identity(&c.path) {
            Some(id) => match seen.get(&id) {
                Some(&at) => {
                    if c.is_reference && !out[at].is_reference {
                        out[at] = c;
                    }
                }
                None => {
                    seen.insert(id, out.len());
                    out.push(c);
                }
            },
            None => out.push(c),
        }
    }
    out
}

impl FileJob for DuplicateScanJob {
    fn op_type(&self) -> usize {
        file_op::FIND_DUPLICATES
    }

    /// 走査もハッシュも読み取りのみで、他のファイル操作をブロックすべきでない
    /// （`SyncScanJob` / `FileHashJob` と同じ理由）。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let mut scan = DuplicateScan::default();
        let mut candidates = Vec::new();

        // FS 表。roots の FS → references の FS の順に、同一インスタンスは添字を再利用して並べる。
        let mut fss: Vec<Arc<dyn FileSystem>> = Vec::new();
        let matcher = self.filter.as_ref().map(ItemCondition::matcher);
        let multi_root = self.roots.len() > 1;
        let mut root_failure: Option<AppError> = None;
        let mut failed_roots = 0usize;
        // 中断されたら結果は書かない。途中までの一覧を「重複の一覧」として見せると、
        // まだ調べていない場所にある相手を見落としたまま削除させることになる。
        for root in &self.roots {
            let source = fs_table_index(&mut fss, &root.fs);
            let env = WalkEnv {
                fs: &root.fs,
                source,
                filter: matcher.as_ref(),
                ctx,
            };
            // 起点が 2 個以上なら場所は `ラベル/相対パス`（起点直下は `ラベル`）。
            let prefix = if multi_root { root.label.as_str() } else { "" };
            match Self::walk(&env, &root.path, prefix, &mut candidates, &mut scan, true) {
                Ok(()) => {}
                Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
                Err(e) => {
                    // 起点自身が読めない。全起点が読めないときだけジョブの失敗にし、一部なら
                    // 読めなかった場所として数えて続ける。
                    log::warn!("重複検索の起点を列挙できない: {:?}: {e}", root.path);
                    failed_roots += 1;
                    root_failure = Some(e);
                }
            }
        }
        if failed_roots > 0 {
            if failed_roots == self.roots.len() {
                return Err(root_failure.unwrap_or(AppError::OperationCancelled));
            }
            scan.unreadable_dirs += failed_roots;
        }

        let reference_mode = !self.references.is_empty();
        // 入れ子の起点で同じファイルが 2 回見つかっても、自分自身と組にならないようにする。
        let mut candidates = dedup_by_path(candidates);
        let mut references: Vec<DuplicateCandidate> = Vec::with_capacity(self.references.len());
        for r in &self.references {
            let source = fs_table_index(&mut fss, &r.fs);
            references.push(DuplicateCandidate {
                source,
                is_reference: true,
                ..r.candidate.clone()
            });
        }
        // どれかの基準とパスが同値の候補は FS を問わず除外する（見逃し側へ倒す）。基準が
        // 自分自身と組になるのを防ぐ。
        if reference_mode {
            candidates.retain(|c| !references.iter().any(|r| r.path == c.path));
        }
        // 基準を先頭に置く（群内の並びは発見順の規約。基準は呼び出し側が与えた順）。
        let mut all = references;
        all.append(&mut candidates);
        let candidates = all;
        let env = StageEnv {
            fss: &fss,
            reference_mode,
        };

        // 第 1 段。ここで落ちたファイルは 1 バイトも読まれない。
        // 基準モードでは基準と無関係なサイズ群をここで落とす（1 バイトも読まない）。総量は
        // 残したサイズ群の合計。
        let mut size_groups = group_by_size(candidates);
        size_groups.retain(|(_, files)| keep_group(reference_mode, files));
        let p = DuplicateProgress {
            ctx,
            total_items: size_groups.iter().map(|(_, v)| v.len()).sum(),
            total_bytes: size_groups
                .iter()
                .flat_map(|(_, v)| v.iter())
                .map(|c| c.size)
                .sum(),
            done: AtomicU64::new(0),
            settled: AtomicUsize::new(0),
        };

        let mut closed_bytes = 0u64;
        let mut closed_items = 0usize;
        for (size, files) in size_groups {
            closed_bytes += files.iter().map(|c| c.size).sum::<u64>();
            closed_items += files.len();
            // 群の切れ目の報告に載せる名前。`files` はこの後ムーブするのでここで取っておく。
            let last_name = files.last().map(|c| c.name.clone()).unwrap_or_default();

            match self.hash_heads(&files, ctx, &p, &mut scan, &env)? {
                HeadPass::Hashed(hashed) => {
                    for (key, files) in group_by_hash(hashed) {
                        if !keep_group(reference_mode, &files) {
                            continue;
                        }
                        if key.truncated {
                            // 先頭が同じだけ。全体を読んで確かめる。
                            self.hash_whole(files, size, ctx, &p, &mut scan, &env)?;
                        } else {
                            // 打ち切らずに読み切った＝この値は既に全体ハッシュ。内容一致が確定する。
                            Self::push_confirmed(&mut scan, &env, files, size, key.hex);
                        }
                    }
                }
                // 先頭比較ができない群。読めた全員を全体ハッシュで比べる（#1094）。
                // 先頭ぶんは第 2 段が全員分を記帳済みなので、第 3 段の扱いは通常経路と同じ。
                HeadPass::NeedsWholeGroup(readable) => {
                    // 読めた候補だけ残った群でも、基準モードで基準が欠けた／相手が無い群は
                    // 全体を読むまでもない（L1）。
                    if keep_group(reference_mode, &readable) {
                        self.hash_whole(readable, size, ctx, &p, &mut scan, &env)?
                    }
                }
            }
            // 群の切れ目で帳尻を合わせる。第 2 段で単独になって脱落したファイルと、読めずに
            // 外れたファイルはここで初めて記帳される。
            p.sync_to(closed_bytes, closed_items, &last_name);
        }

        *self.collected.lock().unwrap_or_else(|e| e.into_inner()) = scan;
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ============================================================================
// 条件付き削除の走査（#2240）
// ============================================================================

/// [`FilteredDeleteScanJob`] の結果。確認ダイアログが「実際に消すファイル数」を出すための材料。
#[derive(Clone, Default)]
pub struct FilteredDeleteScan {
    /// マスク展開後、実際に消す対象になるファイルの列。
    pub files: Vec<TransferSource>,
    /// 走査中に読めなかった／列挙できなかった項目の数（`UnfinishedItem` の件数）。
    pub unfinished_count: usize,
}

/// 条件付き削除（#2240）の確認前走査。読み取りのみ——**何も消さない**。フォルダーに付いた
/// マスクを配下のファイルへ展開し、確認ダイアログに出す対象件数を集めるだけのジョブ。削除は
/// UI が確認後に別途 `DELETE_ITEMS` を投入して行う（[`DuplicateScanJob`] と同じ役割分担）。
pub struct FilteredDeleteScanJob {
    /// 走査の対象。フォルダーには呼び出し側が必ずマスクを付けていること
    /// （[`super::flatten_descend::collect_masked_files`] の前提）。
    pub items: Vec<TransferSource>,
    /// 収集先。UI スレッドが完了時に読み出す。
    pub collected: Arc<Mutex<FilteredDeleteScan>>,
}

impl FileJob for FilteredDeleteScanJob {
    fn op_type(&self) -> usize {
        file_op::COLLECT_FILTERED_DELETE
    }

    /// 読み取りのみで、他のファイル操作をブロックすべきでない（`DuplicateScanJob` と同じ理由）。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let mut unfinished = Vec::new();
        let files = super::flatten_descend::collect_masked_files(
            &self.items,
            ctx.progress,
            ctx.cancellation_token,
            &mut unfinished,
            &crate::infrastructure::item_metadata::MetadataResolver,
        )?;
        // キャンセルやエラーでは `?` で早期に抜けるので、ここに来るのは成功時だけ——
        // 中断された走査を「対象件数」として確認ダイアログへ出すと、実際より少ない数を
        // 見せてしまう（[`DuplicateScanJob::execute`] と同じ理由）。
        *self.collected.lock().unwrap_or_else(|e| e.into_inner()) = FilteredDeleteScan {
            files,
            unfinished_count: unfinished.len(),
        };
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ============================================================================
// 一覧の CSV/TSV エクスポート（#1366）
// ============================================================================

/// [`ExportListJob`] へ渡す対象 1 件。
pub struct ExportTarget {
    /// 出力する行の材料。
    pub item: FileItem,
    /// この行の所在。「パス」列（[`DisplayPathFn`](crate::application::list_export::DisplayPathFn)）
    /// の第 1 引数になり、配下の行の所在もここから組む。`item.path` は FS 境界のパスで、接続型
    /// FS・アーカイブではスキーム等を持たないので、所在は対象を確定する側が別に持つ（#2434）。
    pub location: VirtualPath,
    /// 再帰で配下へ降りるための `(FS, その FS 上のパス)`。`None` なら降りない
    /// ——合成一覧などで出所 FS を引けない対象がこれにあたる。
    pub source: Option<(Arc<dyn FileSystem>, PathBuf)>,
}

/// [`ExportListJob`] の結果。UI スレッドが完了時に読み出して完了トーストへ出す。
#[derive(Clone, Debug, Default)]
pub struct ExportOutcome {
    /// 書き出したデータ行数（見出し行は含まない）。
    pub rows: usize,
    /// 走査中に読めなかった／列挙できなかった枝の数。
    pub unreadable: usize,
}

/// 一覧のチェック行（または表示中全行）を CSV/TSV へ書き出すジョブ。
///
/// 読み取り（走査）と、宛先への書き込みの両方を行うが、**選択された既存の実体は変えない**
/// ——新しく作るのは出力ファイル 1 つだけなので、`FIND_DUPLICATES` /
/// `COLLECT_FILTERED_DELETE` と同じ理由で `GenericNoRefresh`（一覧は何も変わらないので
/// 再列挙しない）。
pub struct ExportListJob {
    pub targets: Vec<ExportTarget>,
    pub options: crate::application::list_export::ExportOptions,
    /// 「パス」列の作り方。トップレベルの行も配下の行も**項目そのもの**と、その行の所在から
    /// これで作る（[`DisplayPathFn`](crate::application::list_export::DisplayPathFn) の doc）。
    pub display_path: crate::application::list_export::DisplayPathFn,
    /// 出力先。保存ダイアログが `SIGDN_FILESYSPATH` で返す物理パスだけが来るので、
    /// `VirtualPath` ではなく `PathBuf` で持ち、書き出しも `std::fs` で行う。
    pub dest: PathBuf,
    /// 結果。UI スレッドが完了時に読み出す。
    pub outcome: Arc<Mutex<ExportOutcome>>,
}

/// 書き出しの途中経過。行は溜めずに 1 行ずつ一時ファイルへ書く（大きな一覧を全件メモリに
/// 積まないため——PR レビュー指摘）。
struct ExportSink<'a, W: std::io::Write> {
    out: W,
    options: &'a crate::application::list_export::ExportOptions,
    rows: usize,
    unreadable: usize,
}

/// 進捗の報告は `PROGRESS_EVERY` 行ごと（1 行ごとに文言を組むと、数百万行で無視できない）。
const EXPORT_PROGRESS_EVERY: usize = 256;

impl ExportListJob {
    /// 1 行を書く。**書く前にキャンセルを確かめる**——整形・書き込みの途中でも止められる。
    fn emit<W: std::io::Write>(
        &self,
        location: &VirtualPath,
        item: &FileItem,
        ctx: &JobContext,
        sink: &mut ExportSink<'_, W>,
    ) -> Result<(), AppError> {
        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        let row = crate::application::list_export::ExportRow::from_item(
            item,
            (self.display_path)(location, item),
        );
        sink.out
            .write_all(&crate::application::list_export::render_row(
                &row,
                sink.options,
            ))?;
        sink.rows += 1;
        if sink.rows % EXPORT_PROGRESS_EVERY == 1 {
            Self::report_collecting(ctx, sink.rows);
        }
        Ok(())
    }

    /// 対象 1 件ぶんの行を書き、`options.recursive` なら配下を深さ優先で続ける
    /// （親の行の直後に子が並ぶ）。
    fn append_target<W: std::io::Write>(
        &self,
        target: &ExportTarget,
        ctx: &JobContext,
        sink: &mut ExportSink<'_, W>,
    ) -> Result<(), AppError> {
        self.emit(&target.location, &target.item, ctx, sink)?;
        if !self.options.recursive || !target.item.is_dir() || target.item.is_reparse_point() {
            return Ok(());
        }
        let Some((fs, path)) = &target.source else {
            return Ok(());
        };
        self.walk_children(fs.as_ref(), path, &target.location, ctx, sink)
    }

    /// `dir` 配下を深さ優先で列挙し、名前の大文字小文字を無視した順で書く。
    ///
    /// 子の FS 上のパスは列挙が返した `item.path` をそのまま使う（
    /// [`super::flatten_descend::list_children`] と同じ形——`path.join` のような自前の連結を
    /// しない。フラット id のクラウド FS（Google Drive / Box）では `path` を組み立てる手段が
    /// 無く、FS が返した値だけが次の階層へ降りる材料になる）。
    ///
    /// 子の所在は `dir_location.sibling_from_fs_path(&item.path)` で組む。`item.path` は FS 境界の
    /// パスなので、所在へ直さないと接続型 FS・アーカイブでスキームが落ちる（#2434）。
    ///
    /// 列挙に失敗した枝は `unreadable` を増やして飛ばし、走査は続ける（`DuplicateScanJob::walk`
    /// と同じ——1 枝の失敗でエクスポート全体を諦めない）。
    fn walk_children<W: std::io::Write>(
        &self,
        fs: &dyn FileSystem,
        dir: &Path,
        dir_location: &VirtualPath,
        ctx: &JobContext,
        sink: &mut ExportSink<'_, W>,
    ) -> Result<(), AppError> {
        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        let mut listing = VecSink::default();
        match fs.list_directory(dir, &mut listing, Some(ctx.cancellation_token)) {
            Ok(()) => {}
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            Err(e) => {
                log::warn!("エクスポートの列挙に失敗（この枝は飛ばす）: {dir:?}: {e}");
                sink.unreadable += 1;
                return Ok(());
            }
        }

        let mut children: Vec<FileItem> = listing
            .items
            .into_iter()
            .filter(|item| item.file_type != FileType::ParentDir)
            .collect();
        children.sort_by_key(|item| item.name.to_lowercase());

        for item in children {
            let loc = dir_location.sibling_from_fs_path(&item.path);
            self.emit(&loc, &item, ctx, sink)?;
            if item.is_dir() && !item.is_reparse_point() {
                self.walk_children(fs, &item.path, &loc, ctx, sink)?;
            }
        }
        Ok(())
    }

    /// 総数は走査が終わるまで分からないので、「見つけた件数」を分母として報告する
    /// （`UnblockJob::walk` と同じ形。`total_items=1` / `processed_items` を件数として扱う）。
    fn report_collecting(ctx: &JobContext, found: usize) {
        (ctx.progress)(ProgressInfo {
            total_items: 1,
            processed_items: found,
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: crate::fl!("export-list-progress-collecting", count = found),
            byte_scope: ByteProgressScope::Item,
        });
    }
}

impl FileJob for ExportListJob {
    fn op_type(&self) -> usize {
        file_op::EXPORT_LIST
    }

    /// 走査と出力ファイルの作成のみで、既存の実体を書き換えないので他のファイル操作を
    /// ブロックすべきでない（`DuplicateScanJob` / `FilteredDeleteScanJob` と同じ理由）。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    /// 一時ファイルへ 1 行ずつ書いてから `dest` へ差し替える。**中断・失敗時は `dest` に
    /// 何も残さない**——途中で `?` で抜けると `NamedTempFile` の drop が一時ファイルを消す。
    /// 書き込みの途中経過を見せると、壊れた（あるいは古い）出力を正しい結果と誤認する。
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        use std::io::Write;

        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        // 一時ファイルは必ず `dest` と同じフォルダーに作る——別のボリュームだと `persist`
        // （rename）が跨げない。親の無い相対名は今のフォルダーが置き場所になる。
        let parent = self
            .dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        // 直接の書き込みなので昇格できない。アクセス拒否は専用の文言へ（#2343）。
        let denied = |e: std::io::Error| {
            crate::infrastructure::local_filesystem::write_denied::admin_required_or(
                AppError::Io(e),
                &self.dest,
            )
        };
        // 一時ファイルの作成の失敗は `tempfile` が os error を包むので、種別で写す（#2725）。
        let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|e| {
            crate::infrastructure::local_filesystem::write_denied::temp_file_denied_or(
                e, &self.dest,
            )
        })?;
        let (rows, unreadable) = {
            let mut sink = ExportSink {
                out: std::io::BufWriter::new(tmp.as_file_mut()),
                options: &self.options,
                rows: 0,
                unreadable: 0,
            };
            sink.out
                .write_all(&crate::application::list_export::render_header(
                    &self.options,
                ))?;
            for target in &self.targets {
                self.append_target(target, ctx, &mut sink)?;
            }
            sink.out.flush()?;
            (sink.rows, sink.unreadable)
        };
        Self::report_collecting(ctx, rows);
        // 同期の前後でも確かめる（遅い NAS では `sync_all` が長い）。確定（`persist`）の前に
        // 止められたなら、一時ファイルを捨てて宛先には触れない。
        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        tmp.as_file().sync_all()?;
        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        tmp.persist(&self.dest).map_err(|e| denied(e.error))?;

        *self.outcome.lock().unwrap_or_else(|e| e.into_inner()) =
            ExportOutcome { rows, unreadable };
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        Some(OperationSubjects::new(
            [SubjectItem::named_by_path(&self.dest)],
            None,
        ))
    }
}

// ============================================================================
// フォルダー構造のコピー（#1365）
// ============================================================================

/// [`CopyDirTreeJob`] へ渡す起点 1 件。
pub struct DirTreeRoot {
    /// 出力の相対パスの先頭になる名前（`emit_self` のとき、この起点自身の行にもなる）。
    /// 一覧の行・ツリーのノードの表示名で、`path` から引き算で作らない。
    pub name: String,
    /// 配下を列挙する FS。
    pub fs: Arc<dyn FileSystem>,
    /// 列挙の起点の FS 上のパス（FS 境界形）。
    pub path: PathBuf,
    /// 起点自身の行を出すか。選択フォルダーは出し、「カレントの配下全体」ではカレント自身を出さない。
    pub emit_self: bool,
    /// 配下へ降りるか。reparse point の起点は行だけ出して降りない（配下の判定と同じ規則）。
    pub descend: bool,
}

/// [`CopyDirTreeJob`] の結果。UI スレッドが完了時に読み出してクリップボードへ載せる。
#[derive(Clone, Debug, Default)]
pub struct CopyDirTreeOutcome {
    /// 相対パスの行（`\` 区切り、深さ優先、同じ親の下は名前の小文字順）。
    pub lines: Vec<String>,
    /// 列挙に失敗して飛ばした枝の数。
    pub unreadable: usize,
}

/// 配下のフォルダーだけを相対パスの行として集めるジョブ（クリップボードへ載せるのは UI 側）。
///
/// 読み取りのみ（`ExportListJob` と同じ理由で `GenericNoRefresh` / Concurrent レーン）。走査の規則は
/// [`ExportListJob::walk_children`] と同じ——深さ優先、名前の小文字順、`..` 除外、reparse point へは
/// 降りない（行自体は出す）、子の FS 上のパスは列挙が返した `item.path` をそのまま使う、枝の
/// 列挙失敗は `unreadable` に数えて続行する。**違いはファイルを出さないことだけ。**
///
/// 相対パスは**辿った名前を `\` で連結して作る**。ID ベースの FS（Google Drive / Box）では
/// `item.path` が名前の連なりではなく、パスの引き算では作れない。区切りは FS を問わず `\`
/// （貼り付け先の新規フォルダー作成が階層として読む綴りに揃える）。
///
/// 中断・失敗時は `outcome` へ何も書かない（途中までの一覧を完全な構造として載せない）。
pub struct CopyDirTreeJob {
    pub roots: Vec<DirTreeRoot>,
    pub outcome: Arc<Mutex<CopyDirTreeOutcome>>,
}

impl CopyDirTreeJob {
    /// `dir` 配下のフォルダーを `prefix` からの相対パスで `lines` へ足す。`prefix` が空なら
    /// 行は子の名前から始まる。
    fn walk(
        fs: &dyn FileSystem,
        dir: &Path,
        prefix: &str,
        ctx: &JobContext,
        out: &mut CopyDirTreeOutcome,
    ) -> Result<(), AppError> {
        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        let mut listing = VecSink::default();
        match fs.list_directory(dir, &mut listing, Some(ctx.cancellation_token)) {
            Ok(()) => {}
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            Err(e) => {
                log::warn!("フォルダー構造の列挙に失敗（この枝は飛ばす）: {dir:?}: {e}");
                out.unreadable += 1;
                return Ok(());
            }
        }

        let mut children: Vec<FileItem> = listing
            .items
            .into_iter()
            .filter(|item| item.file_type != FileType::ParentDir && item.is_dir())
            .collect();
        children.sort_by_key(|item| item.name.to_lowercase());

        for item in children {
            let rel = if prefix.is_empty() {
                item.name.clone()
            } else {
                format!("{prefix}\\{}", item.name)
            };
            out.lines.push(rel.clone());
            if out.lines.len() % EXPORT_PROGRESS_EVERY == 1 {
                ExportListJob::report_collecting(ctx, out.lines.len());
            }
            if !item.is_reparse_point() {
                Self::walk(fs, &item.path, &rel, ctx, out)?;
            }
        }
        Ok(())
    }
}

impl FileJob for CopyDirTreeJob {
    fn op_type(&self) -> usize {
        file_op::COPY_DIR_TREE
    }

    /// 読み取りのみで他のファイル操作をブロックすべきでない（`ExportListJob` と同じ理由）。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let mut out = CopyDirTreeOutcome::default();
        for root in &self.roots {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            let prefix = if root.emit_self {
                out.lines.push(root.name.clone());
                root.name.as_str()
            } else {
                ""
            };
            // 選んだ起点そのものがジャンクション / フォルダーのシンボリックリンクなら、子と同じく
            // 行だけを出して降りない。`walk` の判定は列挙した子にしか効かず、ツリーのノードは
            // reparse 属性を持たないので、起点はここで実体を引いて確かめる（一覧の行は呼び出し側が
            // `descend` に畳んであるが、引き直しても結論は同じ）。起点を出さない「カレントの配下
            // 全体」は利用者が既にその中に居るので確かめない。引けなければ従来どおり降りる
            // （列挙の失敗は `walk` が数える）。
            let is_link = root.emit_self
                && root
                    .fs
                    .get_item(&root.path)
                    .is_ok_and(|item| item.is_reparse_point());
            if root.descend && !is_link {
                Self::walk(root.fs.as_ref(), &root.path, prefix, ctx, &mut out)?;
            }
        }
        *self.outcome.lock().unwrap_or_else(|e| e.into_inner()) = out;
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ============================================================================
// 内容比較（#1349）
// ============================================================================

use crate::application::folder_compare::{ContentComparePair, ContentCompareResult};

/// 逆ペインにも同名・同サイズの相手が居るファイルの組を受け取り、内容が一致するかを
/// バックグラウンドで調べるジョブ（#1349）。
///
/// マーク条件の 3 つ目（「内容が一致」）の判定は読み取りを伴うため、他の 2 条件
/// （`exists` / `same_name_size`。`FolderIndex::diff_of` が索引の材料だけで判定する）とは違い
/// ジョブに切り出してある。判定結果は [`FolderIndex::record_content_equal`] へ流し込んでから
/// 通常のマーク経路を通す（UI からの呼び出し・完了処理は presentation 層の担当）。
///
/// 読み取りしかしないので `Concurrent` レーン（`DuplicateScanJob` と同じ理由——ファイル操作を
/// ブロックすべきでない）。比較は `DuplicateScanJob` と同じ SHA-256（[`DUPLICATE_HASH`]）の
/// 段階比較（先頭 [`PARTIAL_HASH_BYTES`] バイト → 必要なら全体）で、1 組ごとに完結する
/// （`DuplicateScanJob` のようなサイズ群へのグループ化は無い——組は既に呼び出し側が
/// 同名・同サイズへ絞り込んで渡してくる）。
///
/// **1 件の失敗でバッチを捨てない。** 読めなかった組は `unreadable` へ数えて続行し、
/// キャンセルのときだけ中断する（中断時は `collected` へ何も書かない——途中結果を
/// マークに使わせない）。
pub struct ContentCompareJob {
    pub pairs: Vec<ContentComparePair>,
    /// 自ペイン側の出所 FS。
    pub own_fs: Arc<dyn FileSystem>,
    /// 逆ペイン側の出所 FS（自ペインと異なりうる。ローカル×クラウド等）。
    pub other_fs: Arc<dyn FileSystem>,
    /// 収集先。UI スレッドが完了時に読み出す。
    pub collected: Arc<Mutex<ContentCompareResult>>,
}

/// 進捗の記帳（[`ContentCompareJob`] 専用）。`DuplicateProgress` と同じ考え方——各組につき
/// 「両側のサイズの合計（= `size * 2`）」ぶんを生涯で 1 回だけ積む。先頭段で読んだぶんを
/// 全体段で読み直しても記帳は 1 回きりなので、割合は単調増加のまま総量へ到達する。
///
/// 読めなかった組は記帳が総量に届かないことがあるため、ジョブの最後で総量へ強制的に
/// 合わせて 1 回報告する（[`ContentCompareJob::execute`]）。
struct ContentCompareProgress<'a, 'b> {
    ctx: &'a JobContext<'b>,
    total_items: usize,
    total_bytes: u64,
    /// 記帳済みバイト数。
    done: AtomicU64,
    /// 運命が確定した組の数。
    settled: AtomicUsize,
}

impl ContentCompareProgress<'_, '_> {
    /// 現在の記帳量に「読み出し中の組の進み」を足して報告する。
    fn report(&self, in_flight: u64, name: &str) {
        (self.ctx.progress)(ProgressInfo {
            total_items: self.total_items,
            processed_items: self.settled.load(Ordering::Relaxed),
            total_bytes: self.total_bytes,
            processed_bytes: (self.done.load(Ordering::Relaxed) + in_flight).min(self.total_bytes),
            current_item_name: name.to_string(),
            byte_scope: ByteProgressScope::Job,
        });
    }

    fn credit(&self, bytes: u64) {
        self.done.fetch_add(bytes, Ordering::Relaxed);
    }

    /// 組 1 件を「調べ終えた」と数え、その場で報告する。
    fn note_item(&self, name: &str) {
        self.settled.fetch_add(1, Ordering::Relaxed);
        self.report(0, name);
    }
}

impl ContentCompareJob {
    /// 1 ファイルを（`limit` があれば先頭だけ）ハッシュする。`DuplicateScanJob::hash_file` と
    /// 同じ形だが、自ペイン・逆ペインで出所 FS が異なりうるため `fs` を引数で受ける。
    fn hash_one(
        fs: &Arc<dyn FileSystem>,
        path: &Path,
        limit: Option<u64>,
        ctx: &JobContext,
        progress: &dyn Fn(u64),
    ) -> Result<HashOutcome, AppError> {
        let mut reader = match limit {
            Some(l) => fs.open_read_bounded(path, l, Some(ctx.cancellation_token))?,
            None => fs.open_read(path)?,
        };
        hash_stream(
            reader.as_mut(),
            &[DUPLICATE_HASH],
            limit,
            Some(ctx.cancellation_token),
            progress,
        )
    }

    /// 第 2 段（全体ハッシュ）で 1 組を確定する。先頭ぶんは呼び出し側が既に記帳済みなので、
    /// ここでは残り（`size - head`）だけを両側ぶん記帳する。
    fn compare_whole(
        &self,
        pair: &ContentComparePair,
        ctx: &JobContext,
        p: &ContentCompareProgress,
        result: &mut ContentCompareResult,
    ) -> Result<(), AppError> {
        let head = pair.size.min(PARTIAL_HASH_BYTES);

        let own_outcome = Self::hash_one(&self.own_fs, &pair.own_path, None, ctx, &|n| {
            p.report(n.saturating_sub(head), &pair.name)
        });
        let own_outcome = match own_outcome {
            Ok(o) => o,
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            // 自側が読めなければ結論は「比較できない」で決まる。相手を全量読むのは無駄で、
            // クラウドなら丸ごと転送することになる。記帳は相手の残りぶんまで済ませる。
            Err(e) => {
                log::warn!(
                    "内容比較の全体ハッシュに失敗: {}: {e}",
                    pair.own_path.display()
                );
                result.unreadable.push(pair.own_path.clone());
                p.credit(pair.size.saturating_sub(head).saturating_mul(2));
                return Ok(());
            }
        };
        p.credit(pair.size.saturating_sub(head));

        let other_outcome = Self::hash_one(&self.other_fs, &pair.other_path, None, ctx, &|n| {
            p.report(n.saturating_sub(head), &pair.name)
        });
        if let Err(AppError::OperationCancelled) = other_outcome {
            return Err(AppError::OperationCancelled);
        }
        p.credit(pair.size.saturating_sub(head));

        match other_outcome {
            Ok(t) => {
                if own_outcome.get(DUPLICATE_HASH) == t.get(DUPLICATE_HASH) {
                    result.equal.push(pair.own_path.clone());
                }
            }
            Err(e) => {
                log::warn!(
                    "内容比較の全体ハッシュに失敗: {}: {e}",
                    pair.other_path.display()
                );
                result.unreadable.push(pair.own_path.clone());
            }
        }
        Ok(())
    }

    /// 1 組を段階比較で判定する。`Err(OperationCancelled)` はそのまま呼び出し側へ返す
    /// （途中結果を `collected` へ書かせないため、ここでは何も積まない）。
    fn compare_pair(
        &self,
        pair: &ContentComparePair,
        ctx: &JobContext,
        p: &ContentCompareProgress,
        result: &mut ContentCompareResult,
    ) -> Result<(), AppError> {
        let head = pair.size.min(PARTIAL_HASH_BYTES);
        p.report(0, &pair.name);

        let own_head = Self::hash_one(
            &self.own_fs,
            &pair.own_path,
            Some(PARTIAL_HASH_BYTES),
            ctx,
            &|n| p.report(n.min(head), &pair.name),
        );
        let own_outcome = match own_head {
            Ok(o) => {
                p.credit(head);
                Some(o)
            }
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            // 「先頭だけ読めない」形式（RAR。#1094）は読み取り失敗ではない。先頭比較を
            // 諦めて全体で比べる（下の `None` 分岐）。先頭ぶんはこの後の全体ハッシュで
            // 必ず読む分なので、ここで記帳しておく（`DuplicateScanJob::hash_heads` と同じ）。
            Err(AppError::ArchiveEntryTooLarge(_)) => {
                p.credit(head);
                None
            }
            Err(e) => {
                log::warn!(
                    "内容比較の先頭ハッシュに失敗: {}: {e}",
                    pair.own_path.display()
                );
                result.unreadable.push(pair.own_path.clone());
                p.note_item(&pair.name);
                return Ok(());
            }
        };

        let other_head = Self::hash_one(
            &self.other_fs,
            &pair.other_path,
            Some(PARTIAL_HASH_BYTES),
            ctx,
            &|n| p.report(n.min(head), &pair.name),
        );
        let other_outcome = match other_head {
            Ok(o) => {
                p.credit(head);
                Some(o)
            }
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            Err(AppError::ArchiveEntryTooLarge(_)) => {
                p.credit(head);
                None
            }
            Err(e) => {
                log::warn!(
                    "内容比較の先頭ハッシュに失敗: {}: {e}",
                    pair.other_path.display()
                );
                result.unreadable.push(pair.own_path.clone());
                p.note_item(&pair.name);
                return Ok(());
            }
        };

        match (own_outcome, other_outcome) {
            (Some(own), Some(other)) if own.get(DUPLICATE_HASH) != other.get(DUPLICATE_HASH) => {
                // 先頭からして違う。全体を読むまでもなく不一致。読まずに済んだ残りも
                // ここで記帳する——積み残すと、先頭で決着する組が続く間バーが進まず、
                // 最後の帳尻合わせで一気に跳ねる。
                p.credit(pair.size.saturating_sub(head).saturating_mul(2));
            }
            (Some(own), Some(other)) if !own.truncated && !other.truncated => {
                // 両側とも打ち切らずに読み切った＝先頭ハッシュが既に全体ハッシュ。
                result.equal.push(pair.own_path.clone());
            }
            _ => {
                // 先頭が同じだけ（打ち切りあり）か、どちらかが「先頭だけ読めない」対象。
                // 全体を読んで確かめる。
                self.compare_whole(pair, ctx, p, result)?;
            }
        }
        p.note_item(&pair.name);
        Ok(())
    }
}

impl FileJob for ContentCompareJob {
    fn op_type(&self) -> usize {
        file_op::COMPARE_CONTENT
    }

    /// 読み取りのみで、他のファイル操作をブロックすべきでない（`DuplicateScanJob` と同じ理由）。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let p = ContentCompareProgress {
            ctx,
            total_items: self.pairs.len(),
            total_bytes: self
                .pairs
                .iter()
                .map(|pair| pair.size.saturating_mul(2))
                .sum(),
            done: AtomicU64::new(0),
            settled: AtomicUsize::new(0),
        };

        let mut result = ContentCompareResult::default();
        for pair in &self.pairs {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            self.compare_pair(pair, ctx, &p, &mut result)?;
        }

        // 読めなかった組があると個々の記帳だけでは総量に届かないことがあるため、
        // 完了の最後に総量へ合わせて報告し直す（`DuplicateProgress::sync_to` と同じ理由）。
        p.done.store(p.total_bytes, Ordering::Relaxed);
        p.settled.store(p.total_items, Ordering::Relaxed);
        p.report(0, "");

        *self.collected.lock().unwrap_or_else(|e| e.into_inner()) = result;
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

#[cfg(test)]
mod rename_job_tests {
    use super::*;
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    /// #2353: 既存の `b.txt` へ改名すると、シェルは衝突回避で `b (2).txt` を付ける。`RenameJob` が
    /// その実宛先を `transfer_undo` へ載せ、それで Undo すれば自分のファイルが `a.txt` に戻る。
    /// 計画上の `b.txt` で戻すと、衝突した他人のファイル（OTHER）が `a.txt` になる。
    #[test]
    fn rename_job_undo_restores_own_file_not_the_colliding_one() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let a = tmp.path().join("a.txt");
        let b = tmp.path().join("b.txt");
        std::fs::write(&a, b"MINE").unwrap();
        std::fs::write(&b, b"OTHER").unwrap();
        let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());

        let token = AtomicBool::new(false);
        let progress = |_: ProgressInfo| {};
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: super::super::JobId::from_raw(0),
            progress: &progress,
            cancellation_token: &token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        RenameJob {
            target: a.clone(),
            new_name: "b.txt".to_string(),
            intent: crate::domain::file_system::RenameIntent::NewName,
            fs: fs.clone(),
            hwnd: None,
        }
        .execute(&ctx)
        .expect("rename");

        let info = ctx.transfer_undo.borrow_mut().take().expect("実宛先が載る");
        assert!(info.clean);
        let (old, actual) = info.items[0].clone();
        assert_eq!(old, a);
        assert_ne!(actual, b, "計画上の名前は他人のファイル");
        assert_eq!(std::fs::read(&actual).unwrap(), b"MINE");
        assert_eq!(std::fs::read(&b).unwrap(), b"OTHER");

        // 実宛先で Undo 相当（`new_path` を旧名へ戻す）。
        fs.as_writable()
            .unwrap()
            .rename(&actual, "a.txt", None)
            .expect("undo");
        assert_eq!(std::fs::read(&a).unwrap(), b"MINE");
        assert_eq!(std::fs::read(&b).unwrap(), b"OTHER");
    }

    /// #2353: 実宛先を報告しない FS（既定の逐次実装）では `transfer_undo` を載せない。ここで計画上の
    /// パスを組んで載せると、ID ベースの FS で投入側の組み方（`submit_single_rename`）を上書きし、
    /// Undo 記録が別の `new_path` になる。
    #[test]
    fn rename_job_carries_nothing_when_the_fs_does_not_report_the_destination() {
        let fs: Arc<dyn FileSystem> = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]));
        let token = AtomicBool::new(false);
        let progress = |_: ProgressInfo| {};
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: super::super::JobId::from_raw(0),
            progress: &progress,
            cancellation_token: &token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        RenameJob {
            target: PathBuf::from("C:\\d\\a.txt"),
            new_name: "b.txt".to_string(),
            intent: crate::domain::file_system::RenameIntent::NewName,
            fs,
            hwnd: None,
        }
        .execute(&ctx)
        .expect("rename");
        assert!(ctx.transfer_undo.borrow().is_none());
    }
}

#[cfg(test)]
mod transfer_undo_accumulator_tests {
    use super::*;
    use crate::tests::mocks::MockFileSystem;

    /// #2521: `add_native` は上書き（既存物への着地）をした項目の出所だけを `overwritten` に積む。
    /// 判定を外す・逆にすると、利用者の既存物を Undo 側へ移さない判断材料が壊れる。
    #[test]
    fn add_native_records_overwritten_sources() {
        let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\src"]));
        let dests = vec![
            TransferDest {
                src: PathBuf::from("C:\\src\\over.txt"),
                dest: PathBuf::from("C:\\dest\\over.txt"),
                overwrote: true,
            },
            TransferDest {
                src: PathBuf::from("C:\\src\\fresh.txt"),
                dest: PathBuf::from("C:\\dest\\fresh.txt"),
                overwrote: false,
            },
        ];
        let paths = vec![
            PathBuf::from("C:\\src\\over.txt"),
            PathBuf::from("C:\\src\\fresh.txt"),
        ];
        let mut acc = TransferUndoAccumulator::new();
        acc.add_native(&src_fs, &paths, dests);
        assert_eq!(acc.overwritten, vec![PathBuf::from("C:\\src\\over.txt")]);
        assert!(acc.overwrote);
        assert_eq!(acc.items.len(), 2);
    }

    fn dest(src: &str, dest: &str) -> TransferDest {
        TransferDest {
            src: PathBuf::from(src),
            dest: PathBuf::from(dest),
            overwrote: false,
        }
    }

    /// #2528: 無人モードが衝突したフォルダーへ降りて子がちょうど 1 件だと、件数はそろうが実績の
    /// 左は投入した出所自身ではない（降りた子）。既存フォルダーへの結合なので非 clean・上書き扱い。
    /// 件数だけで見ると clean のまま通り、Redo が子を宛先直下へ落とす（移動なら Undo が出所の
    /// 直下へ戻す）。
    #[test]
    fn add_native_marks_a_descended_single_child_as_merge() {
        let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\src"]));
        let paths = vec![PathBuf::from("C:\\src\\d")];
        let mut acc = TransferUndoAccumulator::new();
        acc.add_native(
            &src_fs,
            &paths,
            vec![dest("C:\\src\\d\\x.txt", "C:\\dest\\d\\x.txt")],
        );
        assert!(!acc.clean, "降りた子 1 件は件数がそろっても clean ではない");
        assert!(
            acc.overwrote,
            "既存フォルダーへの結合は上書きと同じく部分記録も抑止する"
        );
        assert!(
            acc.overwritten.is_empty(),
            "項目単位の着地には積まない（Redo の子への展開が子を除外する）"
        );
        assert_eq!(acc.items.len(), 1);
    }

    /// #2528: ［スキップ］で減った分と降りて増えた分が相殺して件数がそろう形も非 clean。
    #[test]
    fn add_native_marks_merge_when_skip_evens_the_count() {
        let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\src"]));
        let paths = vec![PathBuf::from("C:\\src\\d"), PathBuf::from("C:\\src\\f.txt")];
        let mut acc = TransferUndoAccumulator::new();
        acc.add_native(
            &src_fs,
            &paths,
            vec![
                dest("C:\\src\\d\\x.txt", "C:\\dest\\d\\x.txt"),
                dest("C:\\src\\f.txt", "C:\\dest\\f.txt"),
            ],
        );
        assert!(!acc.clean);
        assert!(acc.overwrote);
    }

    /// #2528: トップレベル項目自身の別名着地（両方残す）は出所自身が実績に載るので clean のまま。
    /// 判定を締めすぎると、取り消せるコピーまで Undo 対象から落ちる。
    #[test]
    fn add_native_keeps_a_renamed_top_level_landing_clean() {
        let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\src"]));
        let paths = vec![PathBuf::from("C:\\src\\f.txt")];
        let mut acc = TransferUndoAccumulator::new();
        acc.add_native(
            &src_fs,
            &paths,
            vec![dest("C:\\src\\f.txt", "C:\\dest\\f - コピー.txt")],
        );
        assert!(acc.clean);
        assert!(!acc.overwrote);
    }

    fn outcome(src: &str, kind: ItemOutcomeKind) -> ItemOutcome {
        ItemOutcome {
            src: PathBuf::from(src),
            kind,
            descendants: Vec::new(),
        }
    }

    /// #2532: ストリーミング経路で既存物へ着地した項目（`Landed`）は、実績に載せたうえで項目単位の
    /// `overwritten` に積み、非可逆・上書き扱いにする。普通に運べた項目は `overwritten` に入らない。
    /// 落ちる条件: `Landed` を `Copied` と同じに畳む（移動の Undo / Redo の分割が結合した項目を
    /// 「済み」として向こう側へ移し、次の取り消しが利用者の既存フォルダーを中身ごと運ぶ）／実績から
    /// 落とす（`split_move` が「残る」と読み、元のスタックに居残った記録が次の操作で同じ結合を
    /// やり直す）。
    #[test]
    fn add_streaming_records_landed_items_as_overwritten() {
        let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\src"]));
        let outcomes = vec![
            outcome(
                "C:\\src\\a",
                ItemOutcomeKind::Landed {
                    dest: PathBuf::from("/D/a"),
                },
            ),
            outcome(
                "C:\\src\\b",
                ItemOutcomeKind::Copied {
                    dest: PathBuf::from("/D/b"),
                },
            ),
        ];
        let mut acc = TransferUndoAccumulator::new();
        acc.add_streaming(&src_fs, &outcomes);
        assert_eq!(acc.overwritten, vec![PathBuf::from("C:\\src\\a")]);
        assert!(!acc.clean, "既存物への着地は取り消せる転送ではない");
        assert!(acc.overwrote, "部分記録（#544）も抑止する");
        assert_eq!(
            acc.items,
            vec![
                (PathBuf::from("C:\\src\\a"), PathBuf::from("/D/a")),
                (PathBuf::from("C:\\src\\b"), PathBuf::from("/D/b")),
            ],
            "着地した項目も実績に載る（Undo / Redo の分割が「残る」と読まないため）"
        );
    }

    /// #2633: 途中で失敗した項目が宛先に何かを残した（`Failed { wrote: true }`）ときは、取り消せる記録
    /// （`items`）には載せず、実変更の旗 `changed_any` だけを立てる。何も書いていなければ立てない。
    /// 落ちる条件: `Failed` を無視する（Redo が捨てられず、残した物があるのに古い Redo が生き残る）／
    /// `items` に載せる（コピーは残した物の着地を持たず、移動は出所が残るので戻すと衝突する）／
    /// `wrote` を見ずに常に立てる（何も書いていない失敗でも Redo を捨てる）。
    #[test]
    fn add_streaming_failed_with_writes_marks_changed_any() {
        let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\src"]));
        let mut acc = TransferUndoAccumulator::new();
        acc.add_streaming(
            &src_fs,
            &[outcome(
                "C:\\src\\a",
                ItemOutcomeKind::Failed { wrote: true },
            )],
        );
        assert!(acc.changed_any, "残した物が実変更として数えられない");
        assert!(
            acc.items.is_empty(),
            "失敗した項目は取り消せる記録に載らない"
        );
        assert!(!acc.clean, "途中で失敗した転送は完全コピーではない");

        let mut acc = TransferUndoAccumulator::new();
        acc.add_streaming(
            &src_fs,
            &[outcome(
                "C:\\src\\a",
                ItemOutcomeKind::Failed { wrote: false },
            )],
        );
        assert!(!acc.changed_any, "何も書いていない失敗が実変更になっている");
        assert!(acc.items.is_empty());
    }

    /// #2532: 着地の無いストリーミングの実績は従来どおり clean で、`overwritten` は空。
    /// 落ちる条件: 着地の判定を締めすぎて、取り消せる FS 跨ぎの移動まで Undo 対象から落とす。
    #[test]
    fn add_streaming_without_landing_stays_clean() {
        let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\src"]));
        let mut acc = TransferUndoAccumulator::new();
        acc.add_streaming(
            &src_fs,
            &[outcome(
                "C:\\src\\b",
                ItemOutcomeKind::Copied {
                    dest: PathBuf::from("/D/b"),
                },
            )],
        );
        assert!(acc.clean);
        assert!(!acc.overwrote);
        assert!(acc.overwritten.is_empty());
    }

    /// #2532: 既存物へ着地した項目も配下まで残らず運んだので、Move は出所を消す。出所が残る扱い
    /// （`sources_kept_by_conversion`）にも入らない。落ちる条件: `Landed` を「消さない」側へ倒す
    /// （移動したのに出所が残り、`move_source_retained` で記録も取れなくなる）。
    #[test]
    fn landed_sources_are_deleted_by_move_and_not_retained() {
        let outcomes = vec![outcome(
            "C:\\src\\a",
            ItemOutcomeKind::Landed {
                dest: PathBuf::from("/D/a"),
            },
        )];
        assert!(sources_kept_by_conversion(&outcomes).is_empty());
        assert_eq!(
            sources_safe_to_delete(outcomes),
            vec![PathBuf::from("C:\\src\\a")]
        );
    }
}

/// #2528: 無人モードの降下を実 FS のジョブで通す。降りたフォルダーの子が 1 件だけでも、記録は
/// 取り消せる転送（clean）にならないこと。
#[cfg(test)]
mod unattended_descend_undo_tests {
    use super::*;
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    /// 宛先に同名フォルダー `d`（中身 `keep.txt`）、出所 `d` は子 `x.txt` の 1 件だけ。
    fn layout(tmp: &tempfile::TempDir) -> (PathBuf, PathBuf) {
        let src = tmp.path().join("src");
        let dest = tmp.path().join("dest");
        std::fs::create_dir_all(src.join("d")).unwrap();
        std::fs::create_dir_all(dest.join("d")).unwrap();
        std::fs::write(src.join("d").join("x.txt"), b"X").unwrap();
        std::fs::write(dest.join("d").join("keep.txt"), b"KEEP").unwrap();
        (src, dest)
    }

    fn source(path: PathBuf, fs: &Arc<dyn FileSystem>) -> TransferSource {
        TransferSource {
            dest_name: None,
            descend: None,
            subtree: None,
            name: "d".into(),
            path,
            fs: fs.clone(),
            rel_dir: Vec::new(),
        }
    }

    fn run(job: &dyn FileJob) -> TransferUndoInfo {
        let token = AtomicBool::new(false);
        let progress = |_: ProgressInfo| {};
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: super::super::JobId::from_raw(0),
            progress: &progress,
            cancellation_token: &token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        job.execute(&ctx).expect("transfer");
        ctx.transfer_undo.borrow_mut().take().expect("実績が載る")
    }

    #[test]
    fn copy_job_unattended_descend_into_single_child_is_not_undoable() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let (src, dest) = layout(&tmp);
        let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        let info = run(&CopyJob {
            acl: Default::default(),
            preserve_dir_timestamps: false,
            unattended: Some(UnattendedPolicy::Skip),
            timestamp_tolerance: Default::default(),
            items: vec![source(src.join("d"), &fs)],
            dest: dest.clone(),
            dest_fs: fs.clone(),
            hwnd: None,
            verify: false,
        });
        assert!(
            dest.join("d").join("x.txt").exists(),
            "前提: 降りて子を運んだ"
        );
        assert_eq!(
            info.items.len(),
            1,
            "前提: 実績は降りた子 1 件（件数がそろう）"
        );
        assert!(
            !info.clean,
            "既存フォルダーへの結合は取り消せる転送ではない"
        );
        assert!(info.overwrote);
    }

    #[test]
    fn move_job_unattended_descend_into_single_child_is_not_undoable() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let (src, dest) = layout(&tmp);
        let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        let info = run(&MoveJob {
            verify: false,
            acl: Default::default(),
            preserve_dir_timestamps: false,
            unattended: Some(UnattendedPolicy::KeepBoth),
            timestamp_tolerance: Default::default(),
            items: vec![source(src.join("d"), &fs)],
            dest: dest.clone(),
            dest_fs: fs.clone(),
            hwnd: None,
        });
        assert!(
            dest.join("d").join("x.txt").exists(),
            "前提: 降りて子を運んだ"
        );
        assert_eq!(
            info.items.len(),
            1,
            "前提: 実績は降りた子 1 件（件数がそろう）"
        );
        assert!(
            !info.clean,
            "既存フォルダーへの結合は取り消せる転送ではない"
        );
        assert!(info.overwrote);
    }
}

/// #2532: FS 跨ぎ（ストリーミング経路）の移動を実 FS のジョブで通す。宛先の既存物へ着地した
/// トップレベル項目が `overwritten` に載り、記録が取り消せる転送（clean）にならないこと。
///
/// 出所と宛先を**別インスタンス**の `LocalFileSystem` にしてストリーミング経路を強制する
/// （`use_native_transfer` はインスタンス同一性で見る）。実クラウドが要らず、`create_dir` が既存で
/// 失敗して合成パスへ続ける実際の振る舞い（`AlreadyExists`）をそのまま通せる。出所の削除は
/// ごみ箱送りなので、一時ディレクトリは掃き出しつきの [`crate::tests::recycle_bin::temp_dir`]。
#[cfg(test)]
mod streaming_landing_undo_tests {
    use super::*;
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    fn source(path: PathBuf, fs: &Arc<dyn FileSystem>) -> TransferSource {
        let name = path
            .file_name()
            .expect("名前がある")
            .to_string_lossy()
            .into_owned();
        TransferSource {
            dest_name: None,
            descend: None,
            subtree: None,
            name,
            path,
            fs: fs.clone(),
            rel_dir: Vec::new(),
        }
    }

    /// `src_path` を `dest` へストリーミング経路で移動し、完了時の実績を返す。衝突の確認には
    /// `NoopJobUiDelegate`（常に［上書き］）が答える。
    fn run_move(src_path: PathBuf, dest: PathBuf) -> TransferUndoInfo {
        let src_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        let dest_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        assert!(
            !crate::domain::file_system::is_same_filesystem(src_fs.as_ref(), dest_fs.as_ref()),
            "前提: 別インスタンスなのでネイティブ転送でなくストリーミング経路を通る"
        );
        let token = AtomicBool::new(false);
        let progress = |_: ProgressInfo| {};
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: super::super::JobId::from_raw(0),
            progress: &progress,
            cancellation_token: &token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        MoveJob {
            verify: false,
            acl: Default::default(),
            preserve_dir_timestamps: false,
            unattended: None,
            timestamp_tolerance: Default::default(),
            items: vec![source(src_path, &src_fs)],
            dest,
            dest_fs,
            hwnd: None,
        }
        .execute(&ctx)
        .expect("transfer");
        ctx.transfer_undo.borrow_mut().take().expect("実績が載る")
    }

    /// 宛先に同名フォルダー `a`（利用者の `keep.txt` 入り）がある状態で `src\a` を移動すると、
    /// 既存フォルダーへの結合になる。実績には載るが `overwritten` にも載り、clean ではない。
    /// 落ちる条件（修正前の実装）: 結合が `Copied` に畳まれて clean のまま可逆 Move になり、次の
    /// `Z` が利用者の `keep.txt` ごと `D\a` を出所へ運ぶ（#2532 の実機再現と同じ形）。
    #[test]
    fn move_job_streaming_into_existing_folder_records_landing() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = crate::tests::recycle_bin::temp_dir();
        let src = tmp.path().join("src");
        let dest = tmp.path().join("dest");
        std::fs::create_dir_all(src.join("a")).unwrap();
        std::fs::create_dir_all(dest.join("a")).unwrap();
        std::fs::write(src.join("a").join("x.txt"), b"X").unwrap();
        std::fs::write(dest.join("a").join("keep.txt"), b"KEEP").unwrap();

        let info = run_move(src.join("a"), dest.clone());

        assert!(
            dest.join("a").join("x.txt").exists() && dest.join("a").join("keep.txt").exists(),
            "前提: 既存フォルダーへ結合した"
        );
        assert!(
            !src.join("a").exists(),
            "前提: 出所は消えた（移動が完了した）"
        );
        assert_eq!(info.items.len(), 1, "結合した項目も実績に載る");
        assert_eq!(
            info.overwritten,
            vec![src.join("a")],
            "既存フォルダーへの結合を項目単位の着地として積む"
        );
        assert!(!info.clean, "結合は取り消せる転送ではない");
        assert!(info.overwrote);
    }

    /// トップレベルのファイルを［上書き］した移動も、項目単位の着地として積む。
    /// 落ちる条件: 上書きをジョブ全体の `ConflictResolver::overwrote` だけで表し、
    /// `overwritten` が空のまま（Undo / Redo の分割がどの項目を外すか分からない）。
    #[test]
    fn move_job_streaming_overwriting_a_top_level_file_records_landing() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = crate::tests::recycle_bin::temp_dir();
        let src = tmp.path().join("src");
        let dest = tmp.path().join("dest");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(src.join("f.txt"), b"NEW").unwrap();
        std::fs::write(dest.join("f.txt"), b"OLD").unwrap();

        let info = run_move(src.join("f.txt"), dest.clone());

        assert_eq!(
            std::fs::read(dest.join("f.txt")).unwrap(),
            b"NEW",
            "前提: ［上書き］で運んだ"
        );
        assert_eq!(info.overwritten, vec![src.join("f.txt")]);
        assert!(!info.clean);
        assert!(info.overwrote);
    }

    /// 対照: 宛先に同名が無ければ従来どおり clean で、`overwritten` は空。
    /// 落ちる条件: 既存の確かめ方を誤って（作った直後の自分のフォルダーを見る等）、取り消せる
    /// FS 跨ぎの移動まで Undo 対象から落とす。
    #[test]
    fn move_job_streaming_into_fresh_folder_stays_clean() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = crate::tests::recycle_bin::temp_dir();
        let src = tmp.path().join("src");
        let dest = tmp.path().join("dest");
        std::fs::create_dir_all(src.join("a")).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(src.join("a").join("x.txt"), b"X").unwrap();

        let info = run_move(src.join("a"), dest.clone());

        assert!(dest.join("a").join("x.txt").exists(), "前提: 運んだ");
        assert!(info.clean, "新しく作ったフォルダーへの移動は取り消せる");
        assert!(!info.overwrote);
        assert!(info.overwritten.is_empty());
        assert_eq!(info.items, vec![(src.join("a"), dest.join("a"))]);
    }
}

#[cfg(test)]
mod role_resolve_job_tests {
    use super::*;
    use crate::application::roles_updater::RoleValue;
    use std::sync::atomic::AtomicUsize;

    /// `resolve_cancellable` だけを実装し、受け取ったフラグのアドレスを記録するリゾルバ。
    struct RecordingResolver {
        seen: AtomicUsize,
    }

    impl RoleResolver for RecordingResolver {
        fn resolve(&self, _item: &RoleItem, _kind: RoleKind) -> Result<RoleValue, AppError> {
            panic!("RoleResolveJob は resolve_cancellable を呼ぶこと");
        }
        fn resolve_cancellable(
            &self,
            _item: &RoleItem,
            _kind: RoleKind,
            cancel: &AtomicBool,
        ) -> Result<RoleValue, AppError> {
            self.seen
                .store(cancel as *const AtomicBool as usize, Ordering::Relaxed);
            Ok(RoleValue::SyncStatus(None))
        }
    }

    /// #1445: ジョブは自身のキャンセルフラグ（`ctx.cancellation_token`）をそのまま resolver へ渡す。
    /// `resolve` を呼ぶ実装へ戻ると（または別フラグを渡すと）落ちる。
    #[test]
    fn execute_passes_the_job_cancellation_token_to_the_resolver() {
        let resolver = Arc::new(RecordingResolver {
            seen: AtomicUsize::new(0),
        });
        let token = AtomicBool::new(false);
        let progress = |_: ProgressInfo| {};
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: super::super::JobId::from_raw(0),
            progress: &progress,
            cancellation_token: &token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        RoleResolveJob {
            view_id: ViewId(1),
            item: RoleItem {
                index: 0,
                path: PathBuf::from("a"),
                file_type: crate::domain::file_system::FileType::File,
                name: "a".into(),
                is_virtual: false,
                thumb_size: 0,
                entry_fs: None,
            },
            kind: RoleKind::SyncStatus,
            resolver: resolver.clone(),
            role_notifier: Arc::new(super::super::NoopRoleResolvedNotifier),
        }
        .execute(&ctx)
        .unwrap();
        assert_eq!(
            resolver.seen.load(Ordering::Relaxed),
            &token as *const AtomicBool as usize
        );
    }
}
