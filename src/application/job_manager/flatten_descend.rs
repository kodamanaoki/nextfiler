//! Collects every level under a folder marked for flatten copy / flatten move (#1984).
//!
//! What #1479 brought in was **the placement only** — a form that folds the location the list
//! carries into the head of the name, and what it folded was only the name of the top-level item.
//! A marked folder is renamed to `src_a_img`, but what is under it is carried with its original
//! hierarchy. The main use of AFxW's "flatten copy / flatten move" (marking a folder in an ordinary
//! folder list and gathering its contents) cannot be done with that.
//!
//! # Why expand before the grouping
//!
//! If the "descend" were written inside [`copy_one_item`](crate::application::job_manager), it
//! would **not go through the native transfer between locals**. A transfer within the same
//! instance is handed to `copy_items_partial` (`IFileOperation`) as top-level items, so the
//! decision to scatter what is under a folder without creating a container does not reach the
//! inside of the shell. The descent can only be done **before**
//! [`group_transfer_items`](super::jobs::group_transfer_items), at the entrance of the job.
//!
//! Once expanded here, the items from then on are **all files**, and the folded name rides on the
//! existing [`TransferSource::dest_name`] as is (the renaming of top-level items was passed
//! through both routes by #1479). That is, neither the native nor the streaming route needs to
//! change by even one line.
//!
//! # What was decided
//!
//! - **The origin is the parent of the marked folder** (= the origin of the list). The name of the
//!   folder itself remains at the head of the folded name, so marking `img/a/x.png` and
//!   `doc/a/x.png` at the same time does not collide.
//! - **A subfolder itself does not become an item.** What is gathered is files, so an empty folder
//!   does not appear at the destination.
//! - **A source folder that became empty is deleted in a move (#2029).** The primitive is
//!   [`WritableFileSystem::remove_empty_dir`] (it fails if the folder is not empty; an FS that has
//!   none does nothing by default). The opened folders are brought back as [`OpenedSource`], and
//!   after `MoveJob` has finished carrying, it tries them in deepest-first order. A folder that is
//!   not empty (a child the enumeration did not return, a skipped child, or a child that could not
//!   be carried remains) is left because the primitive fails. A folder whose enumeration failed and
//!   an origin that is a reparse point are not targets. For a copy, the source correctly remains, so it
//!   is not called. Undo is unaffected because `ensure_dest_subdir` recreates the intermediate
//!   folders.
//! - **A move with descent is also reversible** (#2030 / #2033). The decision moved from the
//!   submitting side to the recording side — the submitting side passes `selection_src_parent` as
//!   is regardless of whether there is a descent, and the recording side (`build_transfer_record` /
//!   `build_partial_transfer_record`) looks at `PendingTransfer::descended` and derives
//!   `OperationRecord::Move::undo_placements` (destination path → the relative hierarchy of the
//!   restore destination and the original name) from the [`DescendedPlacement`] of
//!   `TransferUndoInfo`. The placement is built here (`expand_descended`) at expansion time from
//!   the **real names** the FS returned — unlike a form that splits the spelling of the results
//!   path to derive it, a percent-encoded URL (SharePoint / OneDrive / Dropbox) and a flat id
//!   (Google Drive / Box) are handled by the same route. **If it cannot be derived, it is `Opaque`
//!   as before** (when `origin_of` returns `None`; see the doc of that function for the reason). A
//!   copy only sends its products to the Recycle Bin, so it stays reversible after the expansion
//!   regardless of this change.
//! - **A retry from the list (#1904) also stays a descent.** The expansion replaces the top level,
//!   so the list of items the job actually handled is brought back in `TransferReport::sources`,
//!   and rows that were not descended get the folded prefix ([`folded_prefix`]) attached. If either
//!   is missing the retry breaks — without the former, the rows of the expanded files cannot find
//!   their owner and are silently dropped, and without the latter the retried branch loses its
//!   prefix (the re-review of PR#2027).
//!
//! # Lift is also expanded at the same entrance (#1439)
//!
//! The "lift the contents of a subfolder" (move the direct children of the selected folder as they
//! are up by one level, and delete the container that became empty) is expanded at the same
//! entrance as [`Descend::Flatten`] (before `group_transfer_items`), but with three differences —
//! it **descends only one level** (not every level under it), it **does not fold the name** (no
//! `dest_name` is attached), and **a subfolder is one item with its whole hierarchy** (`Flatten`
//! expands into files but does not make the subfolder itself an item). The container is brought
//! back only as an [`OpenedSource`] of depth 0 — the direct children are not expanded, so no
//! `OpenedSource` deeper than this is pushed.
//!
//! [`WritableFileSystem`]: crate::domain::file_system::WritableFileSystem
//!
//! # #2229 Scoping by a mask
//!
//! The matching words of the held filter (#1347) are also applied to the "enumeration of what is
//! under" a folder in a copy / move that selected a folder ([`TransferSource::subtree`]). The
//! reason for expanding here (rather than inside `copy_one_item` or inside an FS implementation) is
//! the same as for [`Descend`] — **the native transfer (`IFileOperation`) also needs to go through
//! this narrowing**, so there is no choice but to break it down into individual file items before
//! `group_transfer_items`.
//!
//! The mask is attached independently of `descend` (it also works in an ordinary copy / move that
//! merely marked a folder and instructs neither flattening nor lifting). What was decided:
//!
//! - **Folders are always walked, and only the files that match become items.** An empty expansion
//!   (nothing matches) is not an error — the user expects "only what is under it that fits that
//!   matching word", so zero items can be the correct answer.
//! - **No empty container is created at the destination for a folder that ended with zero
//!   matches.** A form that creates the container and then removes it by an empty check creates a
//!   race in which a container that was supposed to disappear remains because of an interruption
//!   or a failure. If it is already known at the time of expansion that "there is not a single file
//!   to carry", the folder is not made an item in the first place.
//! - **The cleanup of a move (#2029 `opened`) is narrowed to only the folders that were "carried
//!   out".** The descent aggregation without a mask presupposes emptying what is under it (carrying
//!   everything), so the opened folders could unconditionally be targets of the cleanup. With a
//!   mask, folders that "were empty from the start" and "stayed empty with zero matches" are mixed
//!   in, so if those too were passed to `remove_emptied_sources`, **a branch with no files, which
//!   the user presumably left on purpose, would be deleted just because it happened to be empty**
//!   — the correct outcome is that a branch that was not carried stays as it was.
//! - **The Undo of a copy leaves the folders created at the destination (a known limitation).**
//!   What Undo handles is only the expanded files (it sends the products to the Recycle Bin), and
//!   the subfolders that `ensure_dest_subdir` created at the destination are not in the record —
//!   the same as the hierarchy-preserving copy (#1645).
//! - **Metadata conditions (`width:` / `taken:` / `artist:` etc., #2577) are read and evaluated
//!   one item at a time by the job.** [`ItemCondition::parse`](crate::application::item_condition::ItemCondition::parse)
//!   drops them (reading needs I/O), so the matching is delegated to [`SubtreeMask`] — the cheap
//!   conditions (name, size, date) are applied first, and only the files that pass have their value
//!   read with `RoleKind::Metadata`. A folder, a relative path or an abnormal name is not read and
//!   does not match (at an origin with no local entity, a metadata condition yields zero items).
//!   When a mask is attached to a file that was selected directly, it is also evaluated only if
//!   there is a metadata condition ([`expand_descended`]).
//! - [`Descend::Lift`] ignores the mask. A lift is an operation that carries "the direct children
//!   of the container up by one level", not an operation that enumerates what is under it.
//!
//! # #1406 Exclude patterns
//!
//! The flip side of the include mask ([`SubtreeFilter::Exclude`]). The reason for expanding at the
//! same entrance is the same, but the shape differs — the include mask carries "only the files that
//! matched" so there is no choice but to break it down into files, whereas an exclude carries "all
//! the rest that do not hit an exclusion", so **a branch that contains no excluded thing at all can
//! be carried as a folder**. The breakdown is limited to branches that contain an excluded thing
//! (dirty branches; see [`expand_excluded`] for details). Both an empty folder and a "folder whose
//! contents were all excluded" appear at the destination (for the latter, only the container is
//! created by [`DescendExpansion::ensure_dirs`]). It is not used together with
//! [`Descend::Flatten`] / [`Descend::Lift`] (a transfer with an exclusion is submitted only with
//! the ordinary placement), so the arms of those two do not look at the exclusion.

use crate::application::job_manager::UnfinishedRows;
use crate::application::roles_updater::RoleResolver;
use crate::application::subtree_mask::SubtreeMask;
use crate::domain::error::AppError;
use crate::domain::exclude_patterns::ExcludePatterns;
use crate::domain::file_system::{
    ByteProgressScope, Descend, DescendOrigin, DescendedPlacement, EmptyDirRemoval, FailureDetail,
    FileItem, FileSystem, FileType, ProgressInfo, SubtreeFilter, TransferSource, UnfinishedItem,
    UnfinishedKind, VecSink, descended_flatten_name,
};
use crate::domain::fs_boundary_path::TransferNameRule;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The result of [`expand_descended`] (#2033 / #2029).
pub(super) struct DescendExpansion {
    /// The list of items after the expansion (the conventional return value itself).
    pub items: Vec<TransferSource>,
    /// The placement of each item. **The key is the source path** ([`TransferSource::path`] = the
    /// same value as `src` of the results `TransferUndoInfo::items`). Empty if there is not a
    /// single descent instruction.
    pub placements: HashMap<PathBuf, DescendedPlacement>,
    /// The source folders opened by the descent (#2029). The material for going to delete them in
    /// deepest-first order after the move has finished carrying. Empty if there is no descent
    /// instruction.
    pub opened: Vec<OpenedSource>,
    /// The relative hierarchy of subfolders to create **empty** at the destination (#1406). In the
    /// exclude expansion, a folder "whose contents were all excluded" has no item to carry, so the
    /// group's `ensure_dest_subdir` does not create it — the job creates these before the group's
    /// transfer. Empty if there is no exclusion instruction.
    pub ensure_dirs: Vec<Vec<String>>,
}

/// A source folder opened by the descent (#2029).
///
/// `top_src` is the boundary path (`item.path`) of the submitted top-level item that opened that
/// folder, and `sub_dirs` is the list of real names of the subfolders walked from the origin (empty
/// for the origin itself). The depth is `sub_dirs.len()` (origin = 0), used by
/// [`remove_emptied_sources`] to delete in deepest-first order — only a path-based FS can be
/// compared by `path.components().count()`, and on a flat-id FS (Google Drive / Box) there is only
/// one segment. `top_src` and `sub_dirs` are also used when returning the result of the deletion to
/// tag following (#2784).
pub(super) struct OpenedSource {
    pub fs: Arc<dyn crate::domain::FileSystem>,
    pub path: PathBuf,
    pub top_src: PathBuf,
    /// The real name that the FS of the origin folder returned (#2784). The hierarchy from Undo's
    /// restore destination `src_parent` is `[top_name] + sub_dirs`.
    pub top_name: String,
    pub sub_dirs: Vec<String>,
}

/// Builds the position at the source (#2033). **`None` when it cannot be derived**, and the
/// recording side sees that and leans the whole transfer toward irreversible.
///
/// There are two cases where it cannot be derived:
///
/// - **The list carries a location** (`folded` is true) … flatten copy / flatten move folds the
///   location into the head of the name, so a filled `dest_name` means "this item was not directly
///   under the origin of the list". The restore destination (`PendingTransfer::src_dir`) is **the
///   place where the selected items were lined up**, so there is no material here to build the
///   relative path from there. **Do not let "could not derive" turn into a default location** (the
///   lesson of #1947). Note that the lists that carry a location now (search / tag aggregation) are
///   synthetic lists, so `src_dir` itself becomes `None` and the record leans toward irreversible,
///   but that is a property held elsewhere, so **do not make it an implicit premise here**.
/// - **A spelling that cannot be interpreted as a child of one level is mixed in** …
///   `TransferSource::with_rel_segments` / `with_dest_name` have the contract "copy a validated
///   value as is", so the inspection is done only here. Google Drive can put `/` in a name, so
///   using it as is for a segment would make two levels at the destination.
///
/// The inspection is done with
/// [`is_plain_child_name`](crate::domain::fs_boundary_path::is_plain_child_name).
/// [`is_generatable_name`](crate::domain::file_name::is_generatable_name) (Windows' generation
/// rules) is **not imposed** — what is decided here is not "a name to be created from now on" but
/// **a name that actually existed on that FS**, because the restore destination is the source
/// itself. Leaning toward the strict side would make the Undo of the whole batch vanish silently
/// just because one `a*b.txt` (which really exists on Google Drive / WebDAV) is mixed in (the
/// self-review medium of #2030).
pub(super) fn origin_of(rel_dir: &[String], name: &str, folded: bool) -> Option<DescendOrigin> {
    if folded {
        return None;
    }
    if !crate::domain::fs_boundary_path::is_plain_child_name(name) {
        return None;
    }
    if rel_dir
        .iter()
        .any(|s| !crate::domain::fs_boundary_path::is_plain_child_name(s))
    {
        return None;
    }
    Some(DescendOrigin {
        rel_dir: rel_dir.to_vec(),
        name: name.to_string(),
    })
}

/// The interval (in found files) at which progress is reported during enumeration.
///
/// The progress dialog does not `reveal` until `processed_items > 0` (the display rule of #904), so
/// the notification issued here **only delivers the denominator ahead of time** and the bar is not
/// visible. Thinning out by count is so as not to fire a window message for every single file in a
/// huge tree.
const PROGRESS_EVERY: usize = 64;

/// Expands an item that carries a descent aggregation (#1984) instruction into one item per file
/// under it.
///
/// An item whose [`TransferSource::descend`] is `None` is passed through as is. Even for
/// [`Descend::Flatten`], **if the entity is not a directory it is passed through as is** — the
/// snapshot of the list can go stale, so it is re-fetched from the source FS before descending.
/// **An item that could not be fetched is not carried** and is put into `unfinished` (the reason is
/// in the comment of the body).
///
/// # Progress and interruption
///
/// The enumeration runs on the job thread, not at submission time, so it does not block the UI. On
/// the cloud the enumeration itself is slow (#445), so every [`PROGRESS_EVERY`] items the "number
/// found" is notified as the denominator. The interruption is checked by **both the per-item check
/// and the token handed to the FS** ([`list_children`]) — the caller's check alone does not take
/// effect until the enumeration of one directory finishes. Once the expansion is done the
/// denominator becomes **the true number of files**, so the transfer's progress (`total_items` of
/// `cross_fs_copy_items`) becomes more accurate than now (#904 / #1234).
///
/// # What it does not descend into
///
/// - `..` ([`FileType::ParentDir`]) … the parent entry the enumeration returns. **It is not put in
///   the list** — it is not an entity, so from the user's point of view it is not an "item that was
///   not carried".
/// - A reparse point (junction / symbolic link) … the same convention as #1516. A junction that
///   points at its own ancestor would make it endlessly deep. **The origin itself** (the marked
///   folder) was explicitly chosen by the user, so it is descended into just once — the same
///   treatment as `top_src` of `copy_one_item`.
/// - A folder whose enumeration failed … only what is under that folder is given up and it moves
///   on. Dropping the whole selection because of one failure would make even the rest, which could
///   have been carried, impossible to carry.
///
/// **What was not descended into is put into `unfinished`** (#1904). If it were left to
/// `log::warn!` alone, the user could not notice that a feature that said "gather every level under
/// it" had silently missed part of it — nobody reads what is written in the log. It is the same
/// treatment as `copy_one_item` doing `note_skipped` for a reparse point it did not descend into,
/// and unlike that side, **if it is not put here nobody puts it** (the items after the expansion
/// are all files, so the transfer side does not know the link that was not descended into existed).
///
/// The placement ([`UnfinishedItem::rel_dir`]) gets **the folded prefix of that branch**
/// ([`folded_prefix`]; only the row where the origin itself could not be enumerated is empty —
/// [`failed_listing_prefix`]). Flatten copy does not cut a subfolder under the destination, so the
/// landing point of an item retried from the list is directly under the destination, but **the
/// prefix attached to the head of the name is lost unless it is kept** — if `img/a/broken` is
/// retried and becomes `broken_x.png`, this feature can no longer prevent a collision with a file
/// of the same name in another folder. The re-reading is done by
/// `transfer_report_controller::retry_sources` looking at `owner.descend`.
///
/// The values of the mask's metadata conditions (#2577) are read with `metadata`. The production
/// job (`jobs.rs`) passes `infrastructure::item_metadata::MetadataResolver`, and tests pass a fake
/// resolver (so that this layer does not depend on Infrastructure; principle 2 of
/// `docs/dev/architecture.md`).
pub(super) fn expand_descended(
    items: &[TransferSource],
    progress: &(dyn Fn(ProgressInfo) + Send + Sync),
    cancellation_token: &AtomicBool,
    rows_out: &mut UnfinishedRows,
    metadata: &dyn RoleResolver,
    names: Option<TransferNameRule>,
) -> Result<DescendExpansion, AppError> {
    // If there is not a single descent instruction or mask, take a path that differs from the
    // conventional transfer by not even one byte (not even one `get_item` round trip is paid).
    if items
        .iter()
        .all(|item| item.descend.is_none() && item.subtree.is_none())
    {
        return Ok(DescendExpansion {
            items: items.to_vec(),
            placements: HashMap::new(),
            opened: Vec::new(),
            ensure_dirs: Vec::new(),
        });
    }

    let mut expanded: Vec<TransferSource> = Vec::with_capacity(items.len());
    let mut placements: HashMap<PathBuf, DescendedPlacement> = HashMap::new();
    let mut opened: Vec<OpenedSource> = Vec::new();
    let mut ensure_dirs: Vec<Vec<String>> = Vec::new();
    let mut found = 0usize;
    // The interpretation of the mask (#2577) attached to a file that was selected directly. The
    // submitting side hands the same mask to every item, so it is rebuilt only when the string
    // changes (the parsing and the building of the regular expression are not repeated per file).
    let mut top_mask: Option<(String, SubtreeMask)> = None;
    // Only when the expansion drags on, tell the user it is "collecting" (#2577).
    let mut ticker = CollectTicker::new();
    // The missed rows of each item (#2648). The internal helpers push onto a `Vec`, so **the rows
    // that came from that item** are moved to `rows_out`, paired with `item.fs`, at the head of the
    // next item (and at the end). The `continue` routes can be picked up at the same place. When it
    // exits with `?`, the whole of `expand_descended` is `Err` and the list is not written.
    let mut unfinished: Vec<UnfinishedItem> = Vec::new();
    let mut unfinished_fs: Option<&Arc<dyn FileSystem>> = None;

    for item in items {
        if let Some(fs) = unfinished_fs.take() {
            rows_out.extend(fs, std::mem::take(&mut unfinished));
        }
        unfinished_fs = Some(&item.fs);
        // A file selected directly may also have its metadata read one item at a time (#2577), so
        // check for interruption for every item.
        if cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        ticker.tick(expanded.len(), &item.name, progress);
        let descend = match item.descend {
            None => {
                // There is no `descend` instruction but only a narrowing of what is under it — the
                // case where a folder was selected in an ordinary copy / move, but what is under it
                // is to be narrowed by a matching word (held filter #2229 / conditional transfer
                // #1451) or thinned out by an exclude pattern (#1406).
                let Some(filter) = item.subtree.as_ref() else {
                    placements.insert(
                        item.path.clone(),
                        DescendedPlacement {
                            dest_name: item.dest_name.clone(),
                            dest_rel_dir: item.rel_dir.clone(),
                            origin: origin_of(&[], &item.name, item.dest_name.is_some()),
                            top_src: item.path.clone(),
                        },
                    );
                    expanded.push(item.clone());
                    continue;
                };
                // With a narrowing, for the same reason as `Descend::Flatten`, re-fetch the entity
                // once here (because it may have disappeared or become something else before the
                // submission).
                let entry = match item.fs.get_item(&item.path) {
                    Ok(entry) => entry,
                    Err(e) => {
                        log::warn!(
                            "Not carrying {:?}, the target whose contents are narrowed, because it cannot be fetched: {e}",
                            item.path
                        );
                        unfinished.push(UnfinishedItem {
                            src: item.path.clone(),
                            name: item.name.clone(),
                            top_src: item.path.clone(),
                            rel_dir: Vec::new(),
                            kind: UnfinishedKind::Failed {
                                detail: FailureDetail::of(&e),
                            },
                            landed_name: None,
                        });
                        continue;
                    }
                };
                if !entry.is_dir() {
                    // As a rule, a narrowing attached to a file itself is not applied (the user
                    // explicitly chose it). A directly selected file that hits an exclude pattern
                    // has been dropped by the submitting side (`selection_sources_inner`). The hold
                    // scope (#2229) does not attach a mask to a file either, so the convention
                    // "a directly selected file is always a target" does not change.
                    //
                    // Exception (#2577): evaluate only when the include mask reads a metadata
                    // condition. A mask is attached to a directly selected file only when the
                    // submitting side entrusted it to the job because a conditional operation
                    // (#1451 / #2240) cannot read the metadata condition on the UI thread. If it
                    // does not match, it is silently not carried (it is put in none of
                    // `placements` / `expanded` / `unfinished`).
                    if let SubtreeFilter::Include(mask) = filter {
                        if top_mask.as_ref().is_none_or(|(text, _)| text != mask) {
                            top_mask = Some((mask.clone(), SubtreeMask::parse(mask)));
                        }
                        if let Some((_, parsed)) = &top_mask
                            && parsed.reads_metadata()
                            && !parsed.matcher(metadata).matches(&entry)
                        {
                            continue;
                        }
                    }
                    placements.insert(
                        item.path.clone(),
                        DescendedPlacement {
                            dest_name: item.dest_name.clone(),
                            dest_rel_dir: item.rel_dir.clone(),
                            origin: origin_of(&[], &entry.name, item.dest_name.is_some()),
                            top_src: item.path.clone(),
                        },
                    );
                    expanded.push(item.clone());
                    continue;
                }
                match filter {
                    SubtreeFilter::Include(mask) => expand_masked(
                        item,
                        entry,
                        mask,
                        progress,
                        cancellation_token,
                        &mut unfinished,
                        &mut placements,
                        &mut opened,
                        &mut expanded,
                        &mut found,
                        metadata,
                        &mut ticker,
                        names,
                    )?,
                    // An exclude never produces a folder that was "carried out and emptied" — an
                    // excluded thing always remains in a folder that was descended into, so the
                    // cleanup of a move (`opened`) is not pushed.
                    SubtreeFilter::Exclude(patterns) => expand_excluded(
                        item,
                        entry,
                        patterns,
                        progress,
                        cancellation_token,
                        &mut ExcludeOut {
                            unfinished: &mut unfinished,
                            placements: &mut placements,
                            expanded: &mut expanded,
                            ensure_dirs: &mut ensure_dirs,
                            found: &mut found,
                        },
                        names,
                    )?,
                }
                continue;
            }
            Some(d) => d,
        };
        // Even if the list says "folder", it may have disappeared or become something else before
        // the submission. Re-fetch it from the source FS before descending.
        //
        // **If it cannot be fetched, it is not carried** (PR#2027 review P2). If it were passed
        // through as is here, then when `get_item` merely failed temporarily **the whole folder
        // would be carried with its hierarchy** — the user asked for flattening, but the later
        // `copy_items_partial` / `move_items_partial` are separate calls and can succeed. In a
        // move it is even worse: **even the container that was supposed to stay would move**.
        //
        // Dropping it does not silently reduce the result — like a branch whose enumeration
        // failed, it is put into `unfinished`, so it is lined up with its reason in the list at
        // completion, and a retry is possible from there.
        let entry = match item.fs.get_item(&item.path) {
            Ok(entry) => entry,
            Err(e) => {
                log::warn!(
                    "Not carrying {:?}, the target of descent aggregation, because it cannot be fetched: {e}",
                    item.path
                );
                unfinished.push(UnfinishedItem {
                    src: item.path.clone(),
                    name: item.name.clone(),
                    top_src: item.path.clone(),
                    rel_dir: Vec::new(),
                    kind: UnfinishedKind::Failed {
                        detail: FailureDetail::of(&e),
                    },
                    landed_name: None,
                });
                continue;
            }
        };

        let separator = match descend {
            Descend::Lift => {
                expand_lifted(
                    item,
                    entry,
                    progress,
                    cancellation_token,
                    &mut unfinished,
                    &mut placements,
                    &mut opened,
                    &mut expanded,
                    &mut found,
                )?;
                continue;
            }
            Descend::Flatten { separator } => separator,
        };

        if !entry.is_dir() {
            placements.insert(
                item.path.clone(),
                DescendedPlacement {
                    dest_name: item.dest_name.clone(),
                    dest_rel_dir: item.rel_dir.clone(),
                    origin: origin_of(&[], &entry.name, item.dest_name.is_some()),
                    top_src: item.path.clone(),
                },
            );
            expanded.push(item.clone());
            continue;
        }

        // If the origin is a reparse point, the files under it are descended into and carried (the
        // same convention as `top_src` of `copy_one_item`), but it is not made a target of the
        // cleanup (#2029) — `remove_dir` deletes a junction even if its link target is not empty.
        let origin_is_reparse = entry.is_reparse_point();

        // The head of the folded name. If the list carries a location, it is the name that #1479
        // folded (`src_img`); if not, **the real name the FS returned** — `TransferSource::name` is
        // the display name for the progress dialog, and on a flat-id FS there is no guarantee that
        // it matches the real name (#467).
        let top_name = entry.name.clone();
        let base = item.dest_name.clone().unwrap_or(entry.name);

        // The held filter (#2229). If a mask is attached, even in a flatten copy the files are
        // narrowed to only those that matched. It is built once and reused throughout the while
        // loop. The metadata condition (#2577) is read and evaluated here one item at a time.
        let mask_condition = item.include_mask().map(SubtreeMask::parse);
        let mask_matcher = mask_condition.as_ref().map(|m| m.matcher(metadata));
        let mask_matches_all = mask_condition
            .as_ref()
            .map(SubtreeMask::is_empty)
            .unwrap_or(true);
        // The narrowing of opened (only when there is a mask; without one it is pushed
        // unconditionally as before).
        let mut masked_opened_candidates: Vec<(Vec<String>, PathBuf)> = Vec::new();
        let mut masked_carried: HashSet<Vec<String>> = HashSet::new();

        // Breadth-first (`pop_front`). It is lined up from the shallow side, in the order the
        // enumeration returned. The third is **the name of that folder itself** — used for the name
        // column of the list when the enumeration fails. It is not derived from `dir` because on
        // flat-id systems `file_name()` returns the id (the convention of `UnfinishedItem::name`).
        let mut queue: VecDeque<(PathBuf, Vec<String>, String)> = VecDeque::new();
        queue.push_back((item.path.clone(), Vec::new(), top_name.clone()));

        while let Some((dir, sub_dirs, dir_name)) = queue.pop_front() {
            if cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            let children = match list_children(item.fs.as_ref(), &dir, cancellation_token) {
                Ok(children) => children,
                // An interruption is not an "item that could not be carried". The user stopped it,
                // so it is not put in the list but the whole job is wound up (the same convention
                // as `copy_one_item` not putting the cancellation of a conflict dialog in the
                // list).
                Err(e) if matches!(e, AppError::OperationCancelled) => return Err(e),
                Err(e) => {
                    log::warn!(
                        "Giving up on what is under {dir:?} because the enumeration for descent aggregation failed: {e}"
                    );
                    unfinished.push(UnfinishedItem {
                        src: dir,
                        name: dir_name,
                        top_src: item.path.clone(),
                        rel_dir: failed_listing_prefix(&base, &sub_dirs),
                        kind: UnfinishedKind::Failed {
                            detail: FailureDetail::of(&e),
                        },
                        landed_name: None,
                    });
                    continue;
                }
            };
            // The opened folder (#2029). Exclude only when the origin (`sub_dirs` is empty) is a
            // reparse point — a folder whose enumeration failed has already hit `continue` in this
            // match, so by the time we get here it is already narrowed to "folders whose
            // enumeration succeeded".
            if !(sub_dirs.is_empty() && origin_is_reparse) {
                if item.include_mask().is_some() {
                    // With a mask it is narrowed to only the folders that were "carried out", so
                    // for now just note it as a candidate (settled at the end of the for loop
                    // below).
                    masked_opened_candidates.push((sub_dirs.clone(), dir));
                } else {
                    opened.push(OpenedSource {
                        fs: item.fs.clone(),
                        path: dir,
                        top_src: item.path.clone(),
                        top_name: top_name.clone(),
                        sub_dirs: sub_dirs.clone(),
                    });
                }
            }
            for child in children {
                if cancellation_token.load(Ordering::Relaxed) {
                    return Err(AppError::OperationCancelled);
                }
                if child.file_type == FileType::ParentDir {
                    continue;
                }
                // A tag whose content can be read transparently (deduplication, etc.) is an entity,
                // so it is carried (#2402).
                if child.is_opaque_reparse_point() {
                    log::warn!(
                        "Descent aggregation does not descend into a reparse point below the origin (#1516): {:?}",
                        child.path
                    );
                    unfinished.push(UnfinishedItem {
                        src: child.path,
                        name: child.name,
                        top_src: item.path.clone(),
                        rel_dir: folded_prefix(&base, &sub_dirs),
                        kind: UnfinishedKind::Skipped,
                        landed_name: None,
                    });
                    continue;
                }
                if child.is_dir() {
                    let mut deeper = sub_dirs.clone();
                    deeper.push(child.name.clone());
                    queue.push_back((child.path, deeper, child.name));
                    continue;
                }
                ticker.tick(expanded.len(), &child.name, progress);
                if let Some(matcher) = &mask_matcher
                    && !mask_matches_all
                    && !matcher.matches(&child)
                {
                    // A file that does not match is silently skipped (not put in unfinished).
                    continue;
                }
                let dest_name = descended_flatten_name(&base, &sub_dirs, &child.name, separator);
                // The position at the source. A sequence with `top_name` at the head followed by
                // `sub_dirs` — not `base` (the folded name; when the list carries a location it
                // becomes a composite name such as `src_img`) but the sequence of real names the FS
                // returned.
                let mut origin_rel = Vec::with_capacity(sub_dirs.len() + 1);
                origin_rel.push(top_name.clone());
                origin_rel.extend(sub_dirs.iter().cloned());
                placements.insert(
                    child.path.clone(),
                    DescendedPlacement {
                        dest_name: dest_name.clone(),
                        dest_rel_dir: item.rel_dir.clone(),
                        origin: origin_of(&origin_rel, &child.name, item.dest_name.is_some()),
                        top_src: item.path.clone(),
                    },
                );
                expanded.push(TransferSource {
                    dest_name,
                    path: child.path,
                    name: child.name,
                    fs: item.fs.clone(),
                    // Flatten copy does not cut subfolders (#1479), so this is actually empty, but the
                    // value of the container is carried over as is — if `Vec::new()` were written
                    // here, it would silently be dropped on the day a relative hierarchy is put in
                    // the container.
                    rel_dir: item.rel_dir.clone(),
                    // An item that has been fully expanded is a file. A second descent does not
                    // happen.
                    descend: None,
                    subtree: None,
                });
                found += 1;
                if found.is_multiple_of(PROGRESS_EVERY) {
                    progress(collecting(found, &top_name, ticker.scope()));
                }
                if item.include_mask().is_some() {
                    for i in 0..=sub_dirs.len() {
                        masked_carried.insert(sub_dirs[..i].to_vec());
                    }
                }
            }
        }

        for (sub_dirs, path) in masked_opened_candidates {
            if masked_carried.contains(&sub_dirs) {
                opened.push(OpenedSource {
                    fs: item.fs.clone(),
                    path,
                    top_src: item.path.clone(),
                    top_name: top_name.clone(),
                    sub_dirs,
                });
            }
        }
    }

    if let Some(fs) = unfinished_fs {
        rows_out.extend(fs, unfinished);
    }

    // One notification that settles the denominator (the progress dialog is created here, and does
    // not appear until the transfer starts).
    progress(collecting(expanded.len(), "", ticker.scope()));
    Ok(DescendExpansion {
        items: expanded,
        placements,
        opened,
        ensure_dirs,
    })
}

/// For the scan of a conditional delete (#2240). A thin wrapper that calls [`expand_descended`]
/// and returns only the list of items after the expansion — unlike a transfer, a delete needs
/// neither the placements (`placements`) nor the cleanup of opened folders (`opened`) (Undo is
/// handled by the ordinary delete history of #541, and this scan is a read only for counting the
/// results).
///
/// A folder with a mask is expanded into the files that match, and the folder itself does not
/// become an item. A directly selected file without a mask passes through as is. **The caller must
/// always attach a mask to a folder** — if a folder without a mask is passed, [`expand_descended`]
/// passes it through as is, so the folder would remain in the result (which must never happen in a
/// delete).
///
/// # It does not descend into a reparse point origin
///
/// The expansion of a transfer ([`expand_masked`]) descends just once even into a reparse point if
/// it is an origin the user explicitly chose (the same convention as `top_src` of
/// `copy_one_item`). Doing that in a delete would send **the real files of the link target** to the
/// Recycle Bin merely because a junction / symbolic link was selected — an ordinary delete removes
/// only the link itself and does not touch the link target. Here the origin with a mask is
/// re-fetched, and if it is a reparse point it is not expanded but is put into `unfinished` as
/// [`UnfinishedKind::Skipped`].
pub(super) fn collect_masked_files(
    items: &[TransferSource],
    progress: &(dyn Fn(ProgressInfo) + Send + Sync),
    cancellation_token: &AtomicBool,
    unfinished: &mut Vec<UnfinishedItem>,
    metadata: &dyn RoleResolver,
) -> Result<Vec<TransferSource>, AppError> {
    let mut descendable: Vec<TransferSource> = Vec::with_capacity(items.len());
    for item in items {
        if cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        // An origin that could not be fetched is put into `unfinished` by the expansion side, so
        // here it is used only for the decision.
        if item.include_mask().is_some()
            && let Ok(entry) = item.fs.get_item(&item.path)
            && entry.is_dir()
            && entry.is_reparse_point()
        {
            unfinished.push(UnfinishedItem {
                src: item.path.clone(),
                name: entry.name,
                top_src: item.path.clone(),
                rel_dir: Vec::new(),
                kind: UnfinishedKind::Skipped,
                landed_name: None,
            });
            continue;
        }
        descendable.push(item.clone());
    }
    // Only the count is used, so receive into the aggregate that carries the source FS and then
    // pass on only the rows.
    let mut rows = UnfinishedRows::new();
    let expansion = expand_descended(
        &descendable,
        progress,
        cancellation_token,
        &mut rows,
        metadata,
        // A delete places nothing, so the names are not checked (a folder the destination could
        // not hold is still deleted with its contents).
        None,
    )?;
    unfinished.extend(rows.into_parts().0);
    Ok(expansion.items)
}

/// The expansion of [`Descend::Lift`] (#1439). Each direct child (files and folders alike) becomes
/// one item as is and is carried to the parent (`item.rel_dir`), and the name is not folded. The
/// enumeration is only one level (non-recursive).
///
/// `entry` is the entity the caller re-fetched with `get_item`. **If the entity is not a folder it
/// is not carried** — a lift is an operation that "carries to one's own parent", so passing it
/// through as is, like [`Descend::Flatten`], would become a self-transfer (trying to move itself
/// into a container that is both its parent and itself).
#[allow(clippy::too_many_arguments)]
fn expand_lifted(
    item: &TransferSource,
    entry: crate::domain::file_system::FileItem,
    progress: &(dyn Fn(ProgressInfo) + Send + Sync),
    cancellation_token: &AtomicBool,
    unfinished: &mut Vec<UnfinishedItem>,
    placements: &mut HashMap<PathBuf, DescendedPlacement>,
    opened: &mut Vec<OpenedSource>,
    expanded: &mut Vec<TransferSource>,
    found: &mut usize,
) -> Result<(), AppError> {
    if !entry.is_dir() {
        unfinished.push(UnfinishedItem {
            src: item.path.clone(),
            name: entry.name,
            top_src: item.path.clone(),
            rel_dir: Vec::new(),
            kind: UnfinishedKind::Skipped,
            landed_name: None,
        });
        return Ok(());
    }

    let children = match list_children(item.fs.as_ref(), &item.path, cancellation_token) {
        Ok(children) => children,
        Err(e) if matches!(e, AppError::OperationCancelled) => return Err(e),
        Err(e) => {
            log::warn!(
                "Not carrying {:?}, the target of the lift, because its enumeration failed: {e}",
                item.path
            );
            unfinished.push(UnfinishedItem {
                src: item.path.clone(),
                name: entry.name,
                top_src: item.path.clone(),
                rel_dir: Vec::new(),
                kind: UnfinishedKind::Failed {
                    detail: FailureDetail::of(&e),
                },
                landed_name: None,
            });
            return Ok(());
        }
    };

    // If the origin is a reparse point, it is not made a target of the cleanup (#2029) as an opened
    // folder — `remove_dir` deletes a junction even if its link target is not empty.
    if !entry.is_reparse_point() {
        opened.push(OpenedSource {
            fs: item.fs.clone(),
            path: item.path.clone(),
            top_src: item.path.clone(),
            top_name: entry.name.clone(),
            sub_dirs: Vec::new(),
        });
    }

    let name_key = item.fs.name_equivalence().name_key(&entry.name);

    for child in children {
        if cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        if child.file_type == FileType::ParentDir {
            continue;
        }
        // A child with the same name as the container collides with the container itself at the
        // place it is lifted to (the parent), so it is not carried.
        if item.fs.name_equivalence().name_key(&child.name) == name_key {
            unfinished.push(UnfinishedItem {
                src: child.path,
                name: child.name,
                top_src: item.path.clone(),
                rel_dir: Vec::new(),
                kind: UnfinishedKind::Skipped,
                landed_name: None,
            });
            continue;
        }
        placements.insert(
            child.path.clone(),
            DescendedPlacement {
                dest_name: None,
                dest_rel_dir: item.rel_dir.clone(),
                origin: origin_of(std::slice::from_ref(&entry.name), &child.name, false),
                top_src: item.path.clone(),
            },
        );
        expanded.push(TransferSource {
            path: child.path,
            name: child.name,
            fs: item.fs.clone(),
            rel_dir: item.rel_dir.clone(),
            dest_name: None,
            descend: None,
            // A lift ignores the mask (#2229).
            subtree: None,
        });
        *found += 1;
        if found.is_multiple_of(PROGRESS_EVERY) {
            progress(collecting(*found, &entry.name, ByteProgressScope::Item));
        }
    }

    Ok(())
}

/// The expansion of the held filter (#2229). It walks what is under a folder breadth-first; a
/// folder always passes through without becoming an item, and a file is expanded into one item per
/// file only if it matches `mask` (a matching word in the search token grammar). The name is not
/// folded (unlike [`Descend::Flatten`], no `dest_name` is attached), so the hierarchy at the
/// destination has the same shape as the source — `[base] + sub_dirs` is pushed onto
/// [`TransferSource::rel_dir`] with `item.rel_dir` as the foundation.
///
/// `entry` is the entity the caller re-fetched with `get_item` (it has been confirmed to be a
/// folder).
///
/// # opened is only the folders that were "carried out" (#2229)
///
/// [`OpenedSource`] is the material for the cleanup of a move (#2029) to delete empty folders.
/// Unlike an expansion without a mask, **the folders of a branch that ended with zero matches must
/// not be pushed** — a branch that was empty from the start, or that had no matching file at all,
/// is a place the user intentionally excluded with the mask, not one that became empty after being
/// carried. The opened candidates are noted as `(sub_dirs, path)`, and each time a matching file is
/// made an item, its ancestors (all prefixes of `sub_dirs`, including the empty sequence = the
/// origin) are put into the "carried out" set; finally only the candidates contained in that set
/// are pushed as [`OpenedSource`].
#[allow(clippy::too_many_arguments)]
fn expand_masked(
    item: &TransferSource,
    entry: FileItem,
    mask: &str,
    progress: &(dyn Fn(ProgressInfo) + Send + Sync),
    cancellation_token: &AtomicBool,
    unfinished: &mut Vec<UnfinishedItem>,
    placements: &mut HashMap<PathBuf, DescendedPlacement>,
    opened: &mut Vec<OpenedSource>,
    expanded: &mut Vec<TransferSource>,
    found: &mut usize,
    metadata: &dyn RoleResolver,
    ticker: &mut CollectTicker,
    names: Option<TransferNameRule>,
) -> Result<(), AppError> {
    // Tokens whose evaluation needs I/O (`content:` / `empty:` / `tag:`) are dropped by
    // `ItemCondition::parse` (the same reading as the list display). Only the metadata condition
    // (#2577) is read and evaluated here one item at a time. If no condition remains, it does not
    // narrow (all files match).
    let parsed = SubtreeMask::parse(mask);
    let matcher = parsed.matcher(metadata);
    let match_all = parsed.is_empty();

    // If the origin is a reparse point, the files under it are descended into and carried (the
    // same convention as `top_src` of `copy_one_item`), but it is not made a target of the cleanup
    // (#2029).
    let origin_is_reparse = entry.is_reparse_point();
    let top_name = entry.name.clone();
    let base = item.dest_name.clone().unwrap_or(entry.name);
    if reject_unplaceable_origin(item, &base, names, unfinished) {
        return Ok(());
    }

    // Breadth-first (`pop_front`). The third is for the name column of the list when the
    // enumeration fails.
    let mut queue: VecDeque<(PathBuf, Vec<String>, String)> = VecDeque::new();
    queue.push_back((item.path.clone(), Vec::new(), top_name.clone()));

    // The opened candidates, and the set of prefixes from which a file was actually carried out
    // (the empty sequence = including the origin itself).
    let mut opened_candidates: Vec<(Vec<String>, PathBuf)> = Vec::new();
    let mut carried: HashSet<Vec<String>> = HashSet::new();

    while let Some((dir, sub_dirs, dir_name)) = queue.pop_front() {
        if cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        let children = match list_children(item.fs.as_ref(), &dir, cancellation_token) {
            Ok(children) => children,
            // An interruption is not an "item that could not be carried".
            Err(e) if matches!(e, AppError::OperationCancelled) => return Err(e),
            Err(e) => {
                log::warn!(
                    "Giving up on what is under {dir:?} because the enumeration in the held-filter expansion failed: {e}"
                );
                unfinished.push(UnfinishedItem {
                    src: dir,
                    name: dir_name,
                    top_src: item.path.clone(),
                    rel_dir: failed_listing_prefix(&base, &sub_dirs),
                    kind: UnfinishedKind::Failed {
                        detail: FailureDetail::of(&e),
                    },
                    landed_name: None,
                });
                continue;
            }
        };
        if !(sub_dirs.is_empty() && origin_is_reparse) {
            opened_candidates.push((sub_dirs.clone(), dir));
        }
        for child in children {
            if cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            if child.file_type == FileType::ParentDir {
                continue;
            }
            // A tag whose content can be read transparently (deduplication, etc.) is an entity, so
            // it is carried (#2402).
            if child.is_opaque_reparse_point() {
                log::warn!(
                    "The held-filter expansion does not descend into a reparse point below the origin (#1516): {:?}",
                    child.path
                );
                unfinished.push(UnfinishedItem {
                    src: child.path,
                    name: child.name,
                    top_src: item.path.clone(),
                    rel_dir: folded_prefix(&base, &sub_dirs),
                    kind: UnfinishedKind::Skipped,
                    landed_name: None,
                });
                continue;
            }
            if child.is_dir() {
                // The folder's name becomes a segment of `rel_dir` (#3211); one the destination
                // cannot hold is listed and not descended.
                if let Some(row) =
                    unplaceable_folder_row(item, &child, names, folded_prefix(&base, &sub_dirs))
                {
                    unfinished.push(row);
                    continue;
                }
                let mut deeper = sub_dirs.clone();
                deeper.push(child.name.clone());
                queue.push_back((child.path, deeper, child.name));
                continue;
            }
            ticker.tick(expanded.len(), &child.name, progress);
            if !match_all && !matcher.matches(&child) {
                // A file that does not match is silently skipped (not put in unfinished).
                continue;
            }

            let mut rel_dir = item.rel_dir.clone();
            rel_dir.push(base.clone());
            rel_dir.extend(sub_dirs.iter().cloned());

            // The position at the source. A sequence with `top_name` (the real name the FS
            // returned) at the head followed by `sub_dirs` — `base` is the destination name of the
            // top item (which can change in a copy under a different name) and is not used for the
            // position. folded is `false` — the `rel_dir` / `name` of the origin built here can
            // always be derived from real names (regardless of how `base` is folded or whether it
            // is a copy under a different name), and the restore destination `src_parent` is the
            // real directory captured at submission time, so even for a copy under a different
            // name `src_parent / origin.rel_dir / origin.name` points at the original real
            // position (the folded of [`origin_of`] is for shutting out "a synthetic list in which
            // the list carried a location", and that situation does not occur here).
            let mut origin_rel = Vec::with_capacity(sub_dirs.len() + 1);
            origin_rel.push(top_name.clone());
            origin_rel.extend(sub_dirs.iter().cloned());
            placements.insert(
                child.path.clone(),
                DescendedPlacement {
                    dest_name: None,
                    dest_rel_dir: rel_dir.clone(),
                    origin: origin_of(&origin_rel, &child.name, false),
                    top_src: item.path.clone(),
                },
            );
            expanded.push(TransferSource {
                path: child.path,
                name: child.name,
                fs: item.fs.clone(),
                rel_dir,
                dest_name: None,
                descend: None,
                subtree: None,
            });
            *found += 1;
            if found.is_multiple_of(PROGRESS_EVERY) {
                progress(collecting(*found, &top_name, ticker.scope()));
            }
            for i in 0..=sub_dirs.len() {
                carried.insert(sub_dirs[..i].to_vec());
            }
        }
    }

    for (sub_dirs, path) in opened_candidates {
        if carried.contains(&sub_dirs) {
            opened.push(OpenedSource {
                fs: item.fs.clone(),
                path,
                top_src: item.path.clone(),
                top_name: top_name.clone(),
                sub_dirs,
            });
        }
    }

    Ok(())
}

/// The output destinations of [`expand_excluded`] (a bundle to keep the number of arguments down).
struct ExcludeOut<'a> {
    unfinished: &'a mut Vec<UnfinishedItem>,
    placements: &'a mut HashMap<PathBuf, DescendedPlacement>,
    expanded: &'a mut Vec<TransferSource>,
    ensure_dirs: &'a mut Vec<Vec<String>>,
    found: &'a mut usize,
}

/// One folder seen in the scan of [`expand_excluded`].
struct ExcludeNode {
    path: PathBuf,
    /// The names of the subfolders passed from the origin to this folder (empty for the origin
    /// itself).
    sub_dirs: Vec<String>,
    /// The index of the parent node (`None` for the origin). It is pushed breadth-first, so the
    /// parent is always before itself.
    parent: Option<usize>,
    /// Files that do not hit an exclusion and are carried (including files that are reparse
    /// points).
    files: Vec<FileItem>,
    /// Subfolders that do not hit an exclusion and were descended into (the node index and the
    /// entity).
    dirs: Vec<(usize, FileItem)>,
    /// Folders that are reparse points and are not descended into (#1516). Reported as "not
    /// carried" only on a tainted node.
    reparse_dirs: Vec<FileItem>,
    /// This folder or something under it has a reason why "it cannot be carried as a folder" — a
    /// child that hits an exclusion, or a failure of the enumeration.
    tainted: bool,
    /// The enumeration failed (already put into `unfinished`). No container is created at the
    /// destination.
    failed: bool,
}

impl ExcludeNode {
    fn new(path: PathBuf, sub_dirs: Vec<String>, parent: Option<usize>) -> Self {
        Self {
            path,
            sub_dirs,
            parent,
            files: Vec::new(),
            dirs: Vec::new(),
            reparse_dirs: Vec::new(),
            tainted: false,
            failed: false,
        }
    }
}

/// Expands one folder that carries an exclude pattern (#1406).
///
/// It works in **two passes**. First it walks everything under it (without descending into a folder
/// that hits an exclusion) and decides for each folder "whether it has a child that hits an
/// exclusion in itself or under it" (tainted); then it pushes the items starting from the origin:
///
/// - **An untainted folder becomes one item as a folder.** The speed of the native transfer, empty
///   subfolders and folder-level moves (renaming) all stay alive. If the origin is not tainted, the
///   origin itself becomes one item without any narrowing (a transfer in which no exclusion hit at
///   all has the same shape as before).
/// - **A tainted folder is descended into** — files that do not hit an exclusion become one item
///   per file, and subfolders get the same decision again. The containers at the destination are
///   pushed onto [`DescendExpansion::ensure_dirs`] in advance (a folder whose contents were all
///   excluded also appears, empty, as a "duplicate missing only the excluded part").
/// - **A folder whose enumeration failed is treated as tainted**, and it itself is put into
///   `unfinished` and not carried. As long as its contents cannot be read it cannot be said to
///   "contain no excluded thing", and carrying it as a folder could let the exclusion slip through.
/// - A folder that is a reparse point directly under a tainted folder is not descended into and is
///   reported as Skipped (#1516; the same as [`expand_masked`]). Those inside an untainted folder
///   are handled as usual by the folder-level transfer. **A file that is a reparse point is
///   carried** — a cloud-sync placeholder (OneDrive, etc.) is an ordinary file that has this
///   attribute, and dropping it would make a synced folder impossible to carry.
///
/// The cleanup of a move (#2029 `opened`) is not pushed. A folder that was descended into holds an
/// excluded thing or a failure, so it does not become empty.
///
/// The placement ([`DescendedPlacement`]) is built per item with real names (the same shape as
/// [`expand_masked`]; for Undo).
fn expand_excluded(
    item: &TransferSource,
    entry: FileItem,
    patterns: &ExcludePatterns,
    progress: &(dyn Fn(ProgressInfo) + Send + Sync),
    cancellation_token: &AtomicBool,
    out: &mut ExcludeOut<'_>,
    names: Option<TransferNameRule>,
) -> Result<(), AppError> {
    let top_name = entry.name.clone();
    let base = item.dest_name.clone().unwrap_or_else(|| entry.name.clone());
    if reject_unplaceable_origin(item, &base, names, out.unfinished) {
        return Ok(());
    }

    // ---- First pass: scan and decide the taint (breadth-first; `nodes` itself is used as the
    // queue) ----
    let mut nodes: Vec<ExcludeNode> = vec![ExcludeNode::new(item.path.clone(), Vec::new(), None)];
    let mut scanned = 0usize;
    let mut next = 0usize;
    while next < nodes.len() {
        if cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        let index = next;
        next += 1;
        let dir = nodes[index].path.clone();
        let children = match list_children(item.fs.as_ref(), &dir, cancellation_token) {
            Ok(children) => children,
            // An interruption is not an "item that could not be carried".
            Err(e) if matches!(e, AppError::OperationCancelled) => return Err(e),
            Err(e) => {
                log::warn!(
                    "Giving up on what is under {dir:?} because the enumeration in the exclude-pattern expansion failed: {e}"
                );
                let sub_dirs = &nodes[index].sub_dirs;
                let name = sub_dirs.last().cloned().unwrap_or_else(|| top_name.clone());
                out.unfinished.push(UnfinishedItem {
                    src: dir,
                    name,
                    top_src: item.path.clone(),
                    rel_dir: failed_listing_prefix(&base, sub_dirs),
                    kind: UnfinishedKind::Failed {
                        detail: FailureDetail::of(&e),
                    },
                    landed_name: None,
                });
                nodes[index].failed = true;
                nodes[index].tainted = true;
                continue;
            }
        };
        for child in children {
            if cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            if child.file_type == FileType::ParentDir {
                continue;
            }
            scanned += 1;
            if scanned.is_multiple_of(PROGRESS_EVERY) {
                progress(collecting(scanned, &top_name, ByteProgressScope::Item));
            }
            if patterns.excludes(&child.name, child.is_dir()) {
                // A child that hits an exclusion is silently skipped (it is the result of what the
                // user asked for, not an item that could not be carried).
                nodes[index].tainted = true;
                continue;
            }
            if child.is_dir() {
                if child.is_reparse_point() {
                    nodes[index].reparse_dirs.push(child);
                    continue;
                }
                // The folder's name becomes a segment of `rel_dir` (#3211); one the destination
                // cannot hold is listed and not descended. Its parent can no longer be carried as
                // one folder (the transfer would meet the same name again and list it twice).
                if let Some(row) = unplaceable_folder_row(
                    item,
                    &child,
                    names,
                    folded_prefix(&base, &nodes[index].sub_dirs),
                ) {
                    out.unfinished.push(row);
                    nodes[index].tainted = true;
                    continue;
                }
                let mut sub_dirs = nodes[index].sub_dirs.clone();
                sub_dirs.push(child.name.clone());
                let child_index = nodes.len();
                nodes.push(ExcludeNode::new(child.path.clone(), sub_dirs, Some(index)));
                nodes[index].dirs.push((child_index, child));
            } else {
                nodes[index].files.push(child);
            }
        }
    }
    // Children are pushed after their parents, so propagating the taint to the parents from the back
    // settles it in one sweep.
    for index in (1..nodes.len()).rev() {
        if nodes[index].tainted
            && let Some(parent) = nodes[index].parent
        {
            nodes[parent].tainted = true;
        }
    }

    // ---- Second pass: push the items ----
    if !nodes[0].tainted {
        // Nothing hit. Carry the origin as one folder item without any narrowing.
        out.placements.insert(
            item.path.clone(),
            DescendedPlacement {
                dest_name: item.dest_name.clone(),
                dest_rel_dir: item.rel_dir.clone(),
                origin: origin_of(&[], &entry.name, item.dest_name.is_some()),
                top_src: item.path.clone(),
            },
        );
        let mut whole = item.clone();
        whole.subtree = None;
        out.expanded.push(whole);
        *out.found += 1;
        return Ok(());
    }

    let mut stack = vec![0usize];
    while let Some(index) = stack.pop() {
        let node = &nodes[index];
        if node.failed {
            continue;
        }
        let mut rel_dir = item.rel_dir.clone();
        rel_dir.push(base.clone());
        rel_dir.extend(node.sub_dirs.iter().cloned());
        out.ensure_dirs.push(rel_dir.clone());

        // The position at the source (from `top_name` = the real name the FS returned; the reason is
        // the same as in `expand_masked`).
        let mut origin_rel = Vec::with_capacity(node.sub_dirs.len() + 1);
        origin_rel.push(top_name.clone());
        origin_rel.extend(node.sub_dirs.iter().cloned());

        let whole_dirs = node
            .dirs
            .iter()
            .filter(|(child_index, _)| !nodes[*child_index].tainted)
            .map(|(_, child)| child);
        for child in node.files.iter().chain(whole_dirs) {
            out.placements.insert(
                child.path.clone(),
                DescendedPlacement {
                    dest_name: None,
                    dest_rel_dir: rel_dir.clone(),
                    origin: origin_of(&origin_rel, &child.name, false),
                    top_src: item.path.clone(),
                },
            );
            out.expanded.push(TransferSource {
                path: child.path.clone(),
                name: child.name.clone(),
                fs: item.fs.clone(),
                rel_dir: rel_dir.clone(),
                dest_name: None,
                descend: None,
                subtree: None,
            });
            *out.found += 1;
        }
        for child in &node.reparse_dirs {
            log::warn!(
                "The exclude-pattern expansion does not descend into a reparse point below the origin (#1516): {:?}",
                child.path
            );
            out.unfinished.push(UnfinishedItem {
                src: child.path.clone(),
                name: child.name.clone(),
                top_src: item.path.clone(),
                rel_dir: folded_prefix(&base, &node.sub_dirs),
                kind: UnfinishedKind::Skipped,
                landed_name: None,
            });
        }
        for (child_index, _) in node.dirs.iter().rev() {
            if nodes[*child_index].tainted {
                stack.push(*child_index);
            }
        }
    }
    Ok(())
}

/// The cleanup of opened source folders (#2029).
///
/// It does not use anything equivalent to `remove_dir_all` — it calls
/// [`WritableFileSystem::remove_empty_dir`] (which fails if the folder is not empty) one at a time.
/// **It tries deepest first** because trying a parent first would always fail, as the child folders
/// still remain. The same convention as the precedent on the local shell route,
/// `local_filesystem::transfer::remove_emptied_sources` — a folder that is not empty rides on a
/// primitive whose deletion itself fails.
///
/// **It does not stop on `Err`.** A failure because the folder is not empty is correct behavior,
/// and it is not made a warning (`log::debug!`).
///
/// The return value is **only the folders that were actually deleted** (the rest that were not
/// tried because of `Unsupported`, `Err`, no write capability or an interruption are not listed).
/// The reader is tag following (#2784).
pub(super) fn remove_emptied_sources(
    mut opened: Vec<OpenedSource>,
    cancellation_token: &AtomicBool,
) -> Vec<super::RemovedSource> {
    opened.sort_by_key(|o| Reverse(o.sub_dirs.len()));
    let mut removed = Vec::new();
    for o in opened {
        if cancellation_token.load(Ordering::Relaxed) {
            return removed;
        }
        let Some(w) = o.fs.as_writable() else {
            log::debug!(
                "Not cleaning up the empty folder because the source FS has no write capability: {:?}",
                o.path
            );
            continue;
        };
        match w.remove_empty_dir(&o.path) {
            Ok(EmptyDirRemoval::Removed) => {
                log::info!("Deleted the source folder that became empty: {:?}", o.path);
                removed.push(super::RemovedSource {
                    fs: super::SourceFs(o.fs.clone()),
                    path: o.path,
                    top_src: o.top_src,
                    top_name: o.top_name,
                    sub_dirs: o.sub_dirs,
                });
            }
            Ok(EmptyDirRemoval::Unsupported) => {
                log::debug!(
                    "This FS has no primitive for deleting an empty folder: {:?}",
                    o.path
                );
            }
            Err(e) => {
                log::debug!(
                    "Keeping the source folder because it is not empty: {:?} ({e})",
                    o.path
                );
            }
        }
    }
    removed
}

/// The failed row of a folder under a narrowed origin whose name cannot be a segment of
/// [`TransferSource::rel_dir`] at the destination (#3211); `None` for a name it accepts, and always
/// `None` without a rule (a delete, which places nothing).
///
/// The expansion of a held filter / an exclusion puts the names of the source's folders into
/// `rel_dir`, and `ensure_dest_subdir` joins them one by one under the destination. A folder named
/// `..` (an archive provider keeps `x/../y` that way) or `C:x` would put the containers — and the
/// files under them — outside the destination. The rule is the destination's
/// ([`TransferNameRule`], the same as `copy_one_item` and `ensure_dest_subdir`), so a folder that
/// an ordinary copy would carry — `reports:2026` to an SFTP server, `2024/Q1` between two Google
/// Drive accounts — is descended into here too (PR#3232 review P2).
fn unplaceable_folder_row(
    item: &TransferSource,
    child: &FileItem,
    names: Option<TransferNameRule>,
    rel_dir: Vec<String>,
) -> Option<UnfinishedItem> {
    let e = names?.check(&child.name).err()?;
    log::warn!(
        "Not descending into {:?}, because its name {:?} cannot be a folder under the destination: {e}",
        child.path,
        child.name
    );
    Some(UnfinishedItem {
        src: child.path.clone(),
        name: child.name.clone(),
        top_src: item.path.clone(),
        rel_dir,
        kind: UnfinishedKind::Failed {
            detail: FailureDetail::of(&e),
        },
        landed_name: None,
    })
}

/// Lists a narrowed origin whose destination name (`base`) cannot head [`TransferSource::rel_dir`]
/// at the destination and returns `true` (#3211; the reason is in [`unplaceable_folder_row`]).
/// Nothing under it is carried, so a move keeps it.
fn reject_unplaceable_origin(
    item: &TransferSource,
    base: &str,
    names: Option<TransferNameRule>,
    unfinished: &mut Vec<UnfinishedItem>,
) -> bool {
    let Some(Err(e)) = names.map(|rule| rule.check(base)) else {
        return false;
    };
    log::warn!(
        "Not carrying {:?}, because its name {base:?} cannot be a folder under the destination: {e}",
        item.path
    );
    unfinished.push(UnfinishedItem {
        src: item.path.clone(),
        name: item.name.clone(),
        top_src: item.path.clone(),
        rel_dir: Vec::new(),
        kind: UnfinishedKind::Failed {
            detail: FailureDetail::of(&e),
        },
        landed_name: None,
    });
    true
}

/// The **sequence of folded prefixes** to put into [`UnfinishedItem::rel_dir`] of an item that was
/// not descended into (#1984).
///
/// The meaning of the slot is "the sequence of things that wrapped the item, starting from the name
/// of the top-level item", and in an ordinary transfer it is read as **the subfolders cut under the
/// destination**. Flatten copy does not cut subfolders, so `retry_sources` reads the same sequence
/// as **the material to fold into the head of the name** (the branch for that re-reading is held
/// by `owner.descend`).
///
/// If this is left empty, a retried item loses its prefix and drops directly under the destination
/// with its bare name — retrying `img/broken` gives `broken_x.png` instead of `img_broken_x.png`,
/// and this feature can no longer prevent a collision with a file of the same name in another
/// folder (the re-review of PR#2027).
fn folded_prefix(base: &str, sub_dirs: &[String]) -> Vec<String> {
    let mut prefix = Vec::with_capacity(sub_dirs.len() + 1);
    prefix.push(base.to_string());
    prefix.extend(sub_dirs.iter().cloned());
    prefix
}

/// The [`UnfinishedItem::rel_dir`] held by the row of a folder whose enumeration failed (common to
/// the expansions of flatten copy #1984 and the held filter #2229).
///
/// For a subfolder it is [`folded_prefix`] **with its own name (the last of `sub_dirs`) dropped**.
/// **For the origin itself (`sub_dirs` is empty) it is made empty** (#2233) — the same shape as the
/// row of an origin whose `get_item` failed. A retry makes this row expand again, and the expansion
/// pushes `base` at the head anew, so holding `[base]` here would double it. In flatten copy,
/// `descended_retry` would fold `[img]` and its own name `img` and make `img_img_x.png`, and with
/// the held filter it would cut `img/img/` at the destination.
fn failed_listing_prefix(base: &str, sub_dirs: &[String]) -> Vec<String> {
    match sub_dirs.split_last() {
        Some((_own_name, parents)) => folded_prefix(base, parents),
        None => Vec::new(),
    }
}

/// Enumerates one directory. **It passes the interruption token down to the FS** (PR#2027 review
/// P2).
///
/// That is why [`collect_directory`](crate::domain::file_system::collect_directory) is not used —
/// it calls `list_directory(.., None)`, so **the token can only be looked at after the enumeration
/// of one directory has finished**. Even if it is checked in the caller's loop, it does not take
/// effect **in the middle of** the enumeration of a huge single directory or of the cloud, and it
/// would not be an interruption of the enumeration cost that the Issue is concerned about. The
/// implementation side looks at it inside the enumeration loop (`local_filesystem::query` / Graph's
/// `check_cancellation`), so passing it actually takes effect.
pub(super) fn list_children(
    fs: &dyn crate::domain::FileSystem,
    dir: &std::path::Path,
    cancellation_token: &AtomicBool,
) -> Result<Vec<crate::domain::file_system::FileItem>, AppError> {
    let mut sink = VecSink::default();
    fs.list_directory(dir, &mut sink, Some(cancellation_token))?;
    Ok(sink.items)
}

/// If the expansion continues beyond this time, start notifying "collecting" (#2577). So that no
/// progress dialog is shown for an expansion that finishes in an instant (in a transfer where the
/// overwrite confirmation comes first, a dialog does not cut in before it).
pub(super) const SLOW_COLLECT: std::time::Duration = std::time::Duration::from_millis(500);
/// The shortest interval at which "collecting" is sent. So as not to fill the message queue.
pub(super) const COLLECT_TICK: std::time::Duration = std::time::Duration::from_millis(250);

/// Sends [`ByteProgressScope::Collecting`] progress only for an expansion that drags on (#2577).
///
/// The progress during expansion ([`collecting`]) keeps the processed count at 0, so the UI does
/// not show a progress dialog — in an expansion that reads metadata one item at a time (examining
/// thousands of images with `width:>4000`, etc.), the user would wait a long time seeing nothing
/// and with no means of canceling. If [`Self::tick`] is called for each examined item, it notifies
/// every [`COLLECT_TICK`] after [`SLOW_COLLECT`] has passed since the start (it is thinned out by
/// time rather than by the number of matches, so it gets through even for an expansion with zero
/// matches).
pub(super) struct CollectTicker {
    started: std::time::Instant,
    last: Option<std::time::Instant>,
}

impl CollectTicker {
    pub(super) fn new() -> Self {
        Self::started_at(std::time::Instant::now())
    }

    /// Creates it with the start time specified (so that tests can create the "dragged on" state
    /// without relying on the wall clock).
    pub(super) fn started_at(started: std::time::Instant) -> Self {
        Self {
            started,
            last: None,
        }
    }

    /// The kind to put on the existing collecting notification ([`collecting`]). After it has
    /// started notifying it is [`ByteProgressScope::Collecting`]; until then it is
    /// [`ByteProgressScope::Item`] (no dialog is shown).
    pub(super) fn scope(&self) -> ByteProgressScope {
        if self.last.is_some() {
            ByteProgressScope::Collecting
        } else {
            ByteProgressScope::Item
        }
    }

    /// Call it each time one item is examined. `found` is the number decided so far to be carried,
    /// and `current` is the name of the item being examined.
    pub(super) fn tick(
        &mut self,
        found: usize,
        current: &str,
        progress: &(dyn Fn(ProgressInfo) + Send + Sync),
    ) {
        let now = std::time::Instant::now();
        if now.duration_since(self.started) < SLOW_COLLECT
            || self
                .last
                .is_some_and(|last| now.duration_since(last) < COLLECT_TICK)
        {
            return;
        }
        self.last = Some(now);
        progress(ProgressInfo {
            total_items: found,
            processed_items: 0,
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: current.to_string(),
            byte_scope: ByteProgressScope::Collecting,
        });
    }
}

/// The progress notification during enumeration. `processed_items` stays 0, so the dialog is
/// created but does not appear (when it drags on, [`CollectTicker`] notifies separately).
///
/// `scope` is normally [`ByteProgressScope::Item`]. After [`CollectTicker`] has started notifying,
/// pass [`ByteProgressScope::Collecting`] via [`CollectTicker::scope`] — if it stayed Item, the
/// speed row of the displayed dialog would flicker between "Collecting items" and blank.
fn collecting(found: usize, current: &str, scope: ByteProgressScope) -> ProgressInfo {
    ProgressInfo {
        total_items: found,
        processed_items: 0,
        total_bytes: 0,
        processed_bytes: 0,
        current_item_name: current.to_string(),
        byte_scope: scope,
    }
}
