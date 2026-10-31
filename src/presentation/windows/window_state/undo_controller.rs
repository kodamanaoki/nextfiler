//! Foundation of the Undo/Redo command stack (Issue #541 / T5-1).
//!
//! Design policy: **record every file operation in one unified history (`undo_stack`)**, and
//! make **only the entries whose reverse operation is defined undoable**. This way the undoable
//! range grows just by adding more reverse implementations, with no need to rebuild the stack
//! structure.
//!
//! Phase 1 implements the reverse only for Rename / Create (dir/file/duplicate) / Delete.
//! Copy/Move/Compress/Extract/attributes/timestamp are only recorded
//! (`OperationRecord::Opaque`) and `undo_action()` returns `None` for them, so they are
//! currently not Undo targets (no data is damaged).
//!
//! Cloud file systems are out of scope for this Issue, so reversibility is decided by whether the
//! file system has the Recycle Bin capability (`ShellActionFileSystem`), and only local file
//! systems are undoable.

use super::OpLabel;
use super::WindowState;
use crate::application::batch_rename::BatchRenameUndo;
use crate::application::job_manager::file_op;
use crate::application::job_manager::{JobId, JobManager, TransferUndoInfo};
use crate::application::tag_follow::{self, TagFollowPlan, TagKeyChange};
use crate::domain::FileSystem;
use crate::domain::file_system::{
    DescendedPlacement, FileTimestamps, TransferSource, is_same_filesystem,
};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::windows::window_state::FocusedPane;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

pub mod selective;

/// Holds which forward operation a `Create` record was created by, and is used for Redo
/// (re-application). Every Undo is the same: delete `created` (send it to the Recycle Bin).
#[derive(Clone)]
pub enum CreateKind {
    /// Recreate with `create_dir(parent, name)`.
    ///
    /// **The parent is noted for the same reason as [`File`](Self::File)** (#1855). Deriving it
    /// back with `created.parent()` points to a place that does not exist, on a file system whose
    /// names can contain separators (Google Drive allows `/` and `\`).
    Dir { parent: PathBuf },
    /// Recreate with `create_file(parent, name)`.
    File { parent: PathBuf },
    /// Recreate from a shell "New" template (#884).
    ///
    /// It is separate from [`File`](Self::File) **for Redo**. That one recreates by creating an
    /// empty file, so mixing them would turn a `.zip` (`Data`) or an Office template (`FileName`)
    /// into 0 bytes on Undo → Redo. A template is a value (bytes from the registry or a template
    /// path), so the record can hold it.
    FromTemplate {
        parent: PathBuf,
        template: crate::domain::shell_new::ShellNewTemplate,
    },
}

/// The results of one duplicate (#1427). Undo deletes `created`, and Redo resubmits `item`.
///
/// `created` is taken from the job's report (`TransferUndoInfo`) instead of being resynthesized,
/// so that **only what was actually created** is recorded. In a multi-selection duplicate each
/// item succeeds or fails independently, so stacking the submitted list as it is would make Undo
/// go and delete the created items of the items that failed (the same "settle by results" type as
/// #1079 / #935).
#[derive(Clone)]
pub struct DuplicateRecordItem {
    /// What was duplicated and under what name. Redo hands this back to the forward job as it is.
    pub item: crate::application::job_manager::DuplicateItem,
    /// The created item (FS boundary form). What Undo goes to delete.
    pub created: PathBuf,
}

/// The results of one link creation (#1342 / #2369). Undo deletes `link`, and Redo recreates the
/// link to `target` under the name `link`.
///
/// `identity` is the identity noted right after creation. Before deleting, the Undo job
/// (`UndoLinksJob`) checks it against the current item and does not delete one that was replaced
/// by a different item or one that cannot be queried. A link that remained after a rollback or
/// whose state could not be confirmed (#2369) also goes into the record if a note exists, so the
/// check at Undo time is the only safety valve. `None` (an ordinary link whose query right after
/// creation failed) is deleted without a check, as before.
#[derive(Clone, Debug, PartialEq)]
pub struct LinkRecordItem {
    /// The link target (source).
    pub target: PathBuf,
    /// The link that was created (FS boundary form).
    pub link: PathBuf,
    pub identity: Option<crate::domain::link::LinkIdentity>,
}

/// One item of a batch attribute change (#939). The old value is used for Undo and the new value
/// for Redo. The job is given `old ^ new` (the bits this operation changed) as a mask, and only
/// those bits are restored / reapplied (#1464). Outside the mask, the actual attributes at the
/// time of application remain.
#[derive(Clone)]
pub struct AttrChangeItem {
    pub path: PathBuf,
    pub old_attributes: u32,
    pub new_attributes: u32,
}

impl AttrChangeItem {
    /// The job entry `(path, value, mask)` for Undo: restores only the changed bits to the old
    /// value.
    pub fn undo_entry(&self) -> (PathBuf, u32, u32) {
        (
            self.path.clone(),
            self.old_attributes,
            self.old_attributes ^ self.new_attributes,
        )
    }

    /// The job entry `(path, value, mask)` for Redo: reapplies only the changed bits to the new
    /// value.
    pub fn redo_entry(&self) -> (PathBuf, u32, u32) {
        (
            self.path.clone(),
            self.new_attributes,
            self.old_attributes ^ self.new_attributes,
        )
    }
}

/// One item of a batch timestamp change (#939). `new` is `Some` only for the kinds being
/// changed, and `old` holds the pre-change value of the same kinds as `Some`. A kind that was not
/// changed is `None` in both (the job leaves it as it is).
#[derive(Clone)]
pub struct TimestampChangeItem {
    pub path: PathBuf,
    /// Display name (#2672). Used as the item name in the failure notification. On a cloud
    /// flat-ID path, `file_name` is the ID.
    pub name: String,
    pub old: FileTimestamps,
    pub new: FileTimestamps,
}

impl TimestampChangeItem {
    /// **Whether every kind that was changed has an old value** (#1621). If not, this item cannot
    /// be restored.
    ///
    /// Undo writes `old` back as an absolute value, so if a kind whose `new` is `Some` has no
    /// `old`, that kind is "left as it is". If all three are missing, it is
    /// `update_timestamps(None, None, None)` = a **no-op treated as success** (locally,
    /// `SetFileTime` gets three NULLs; on Google Drive it does not enter `if let Some(mtime)` and
    /// returns `Ok(())`). No error or failure is raised and only the history advances one step, so
    /// to the user it looks "undone" while the values do not come back.
    ///
    /// A route on which the old value is missing really exists. Only the local file system
    /// implements `read_timestamps`, so on Google Drive (`TimestampSupport::ModifiedOnly`) the
    /// fallback `item.last_modified` of `capture_old_timestamps` is the only supplier, and an item
    /// that does not return `modifiedTime` (the same field of `DriveFile` is an `Option` with
    /// `serde(default)`) is recorded as `None`. Locally too, `read_timestamps` is contracted to
    /// return `None` only for the kinds it cannot obtain, so the same shape can occur for the
    /// created / accessed times.
    pub fn old_covers_changes(&self) -> bool {
        [
            (self.new.created, self.old.created),
            (self.new.modified, self.old.modified),
            (self.new.accessed, self.old.accessed),
        ]
        .iter()
        .all(|(new, old)| new.is_none() || old.is_some())
    }
}

/// The record of what a delete set aside into the Virtual Trash (#1434).
#[derive(Clone)]
pub struct VirtualTrashRecord {
    /// The (local) file system of the set-aside destination. It is not looked up from the settings
    /// at the time of undo (so that the items can be restored even after the setting is turned
    /// off).
    pub local_fs: Arc<dyn FileSystem>,
    /// `(original path, local path of the set-aside destination)`. The original path keeps the
    /// spelling as submitted (it matches against `paths`).
    pub items: Vec<(PathBuf, PathBuf)>,
}

/// A source folder removed by the cleanup of a forward move (#2029). `path` is the boundary path
/// before it was removed, and `rel_dir` is the hierarchy `[top_name] + sub_dirs` from
/// `src_parent` — the same shape as the relative segment list the return transfer of Undo uses
/// when it recreates the folder with `ensure_dest_subdir`. Its reader is the tag re-pointing of
/// the Undo of a move (#2784).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedDir {
    pub path: PathBuf,
    pub rel_dir: Vec<String>,
}

/// The unified history record that records every file operation.
///
/// The reverse operation and re-application equivalent to `undo_action` / `redo_action` are
/// submitted to the JobManager by [`UndoController`] for each kind. A record whose `is_undoable`
/// is `false` is only recorded and never undone.
#[derive(Clone)]
pub enum OperationRecord {
    /// Rename. Undo = rename `new_path` back to `old_name`. Redo = rename `old_path` to
    /// `new_name`.
    Rename {
        fs: Arc<dyn FileSystem>,
        old_path: PathBuf,
        old_name: String,
        new_path: PathBuf,
        new_name: String,
    },
    /// Create (create_dir / create_file / duplicate). Undo = delete `created` (to the Recycle
    /// Bin). Redo = rerun the original forward operation according to `kind`.
    Create {
        fs: Arc<dyn FileSystem>,
        created: PathBuf,
        name: String,
        kind: CreateKind,
    },
    /// Delete (send to the Recycle Bin). Undo = restore into `trash_paths` (paths inside the
    /// Recycle Bin) with `restore_items`. A file system that can bring back the server-side bin
    /// by ID even without a shell (Google Drive, #2712) restores with `restore_trashed`
    /// ([`restores_deleted_items`]).
    /// Redo = send the original `paths` to the Recycle Bin again. `trash_paths` are the shell paths
    /// inside the Recycle Bin captured at delete time, and when empty (missed capture / permanent
    /// deletion / a cloud that cannot restore) the record cannot be undone (record only. #563).
    ///
    /// Items set aside into the Virtual Trash (#1434) are held by `virtual_trash`. Undo restores
    /// them from the set-aside destination (if `trash_paths` is also present, the same job also
    /// restores through the shell). `paths` / `names` are "what actually disappeared", combining
    /// the material of both.
    Delete {
        fs: Arc<dyn FileSystem>,
        paths: Vec<PathBuf>,
        names: Vec<String>,
        trash_paths: Vec<PathBuf>,
        virtual_trash: Option<VirtualTrashRecord>,
    },
    /// A copy within the same file system without overwriting (#560). `items` are the top-level
    /// `(src, dest)` pairs. Undo = send the created `dest`s to the Recycle Bin. Redo = copy the
    /// `src`s to `dest_dir` again.
    Copy {
        src_fs: Arc<dyn FileSystem>,
        dest_fs: Arc<dyn FileSystem>,
        dest_dir: PathBuf,
        items: Vec<(PathBuf, PathBuf)>,
        /// Per-item placement (#1645 / #1479). The convention is the same as
        /// [`PendingTransfer::placements`] (the key is the source path).
        placements: ItemPlacements,
        /// Where the descendants landed in the previous forward run / redo (#2781 / formerly
        /// #2779). The key is the source `src` of the top-level item (the same convention as
        /// `TransferUndoInfo::descendant_items`). Material for re-pointing, on Redo, the tags of
        /// the descendants that were recreated in MEGA. It is filled only by streaming transfers.
        descendant_landings:
            HashMap<PathBuf, Vec<crate::application::job_manager::DescendantLanding>>,
        /// The display name at the source (#2789). The convention is the same as
        /// [`PendingTransfer::src_names`] (the key is the source path).
        src_names: HashMap<PathBuf, String>,
    },
    /// A move without overwriting. `src_parent` is the source directory (the destination of the
    /// Undo restore, captured at submission).
    /// Undo = move the `dest`s to `src_parent` (back to the original place). Redo = move the
    /// `src`s to `dest_dir`.
    /// In a move that includes descent aggregation (#1984), `undo_placements` holds down to the
    /// hierarchy and name of the restore destination (#2030).
    /// It represents both the same file system (local, #560) and across file systems (local <->
    /// cloud in both directions / between different accounts, #542). `request_move_items`
    /// automatically chooses the native route or the return transfer with `is_same_filesystem`.
    Move {
        src_fs: Arc<dyn FileSystem>,
        dest_fs: Arc<dyn FileSystem>,
        dest_dir: PathBuf,
        items: Vec<(PathBuf, PathBuf)>,
        src_parent: PathBuf,
        /// Per-item **forward** placement (#1645 / #1479). The convention is the same as
        /// [`PendingTransfer::placements`] (the key is the source path). Redo uses it.
        placements: ItemPlacements,
        /// Per-item placement of the **restore destination** (#2030). **The key is the destination
        /// path**, and the value is "the segment list from `src_parent` to the original parent" and
        /// "the original name". Empty = the conventional way of restoring (directly under
        /// `src_parent`, with the name the item had at the destination).
        ///
        /// It cannot be covered by [`placements`](Self::Move::placements) — that is a different
        /// thing that looks up the **forward** placement by source path, and under descent
        /// aggregation (#1984) it only tells "the folded name that arrived at the destination".
        /// It is filled only by a move that descended, and in that case
        /// [`build_transfer_record`] derives both directions from `items`, and **falls to the
        /// irreversible side if it cannot derive them**.
        undo_placements: ItemPlacements,
        /// The access rights **before the adjustment** of the items whose access rights were
        /// adjusted during the transfer (#1583). Empty if the setting is the default (the current
        /// behavior).
        ///
        /// A move re-links the same object, so **the return transfer alone does not bring the
        /// permissions back** — an operation that was supposed to be undone leaves "the private
        /// folder's block still removed". Undo passes this to the job of the return transfer as
        /// [`AclAction::Restore`](crate::domain::acl::AclAction::Restore) and writes it back to the
        /// landed item. [`Copy`](Self::Copy) does not hold the same thing because its Undo sends
        /// the destination itself to the Recycle Bin (the adjustment disappears with it).
        acl_snapshots: Vec<crate::domain::acl::AclSnapshot>,
        /// Whether the original move checked before deleting the source (#2621). **Redo follows
        /// this** — if it were re-resolved from the settings, the verification applied only that
        /// one time in the destination input dialog would be lost, and redoing the same move would
        /// delete the source without a check (PR#2623 review P2). The return transfer of Undo never
        /// checks.
        verify: bool,
        /// The display name at the source (#2789). The convention is the same as
        /// [`PendingTransfer::src_names`] (the key is the source path).
        src_names: HashMap<PathBuf, String>,
        /// The source folders removed by the cleanup of the forward move (#2029) (#2784). Only the
        /// forward record fills it, and the record / split recreated by Undo/Redo carry it over
        /// as it is. Its reader is the tag re-pointing of the Undo of a move.
        removed_dirs: Vec<RemovedDir>,
    },
    /// Duplicate (#1087 / #1427). **One duplicate operation = one record**, and for a
    /// multi-selection it holds everything that was actually created. Undo = send the created
    /// items to the Recycle Bin. Redo = recreate `items` under the same names.
    ///
    /// It is separate from [`Create`](Self::Create) because there can be several created items.
    /// `Create` can hold only one created item, which was enough in the days of a single
    /// duplicate (`CreateKind::Duplicate`). We do not stack as many `Create`s as there are items —
    /// one operation demanding `Z` N times would be unfair, for the same reason that batch rename
    /// ([`BatchRename`](Self::BatchRename)) and batch attribute change chose "one batch = one
    /// operation".
    Duplicate {
        fs: Arc<dyn FileSystem>,
        /// The destination folder of the duplicate is held per item by each `item.dest_dir` of
        /// `items` (#2261). The submission target of Redo is looked up from there too.
        items: Vec<DuplicateRecordItem>,
    },
    /// Batch folder creation (#1365). **One batch creation = one record**. Undo = send only
    /// `created_roots` (the level that first became new in each item) to the Recycle Bin — the
    /// intermediate levels and leaves that already existed are not deleted.
    /// Redo = throw `entries` at the same `parent` again with `request_create_dirs` (levels that
    /// already exist are skipped).
    CreateDirs {
        fs: Arc<dyn FileSystem>,
        /// The parent of the creation destination (FS boundary form). The submission target of
        /// Redo.
        parent: PathBuf,
        /// The submitted items (segment lists from the parent). Resubmitted on Redo.
        entries: Vec<Vec<String>>,
        /// The paths of the roots that were actually newly created. The target of Undo.
        created_roots: Vec<PathBuf>,
        /// Same order and count as `entries`. The root each item belongs to (one of
        /// `created_roots`). `None` for an item that created nothing. Used to sort the items into
        /// the roots that could be sent / the roots that remained on a partial failure of Undo
        /// (#2492). A root is a real shell path and, through the recreation by elevation (#2344),
        /// can have a different spelling from the input, so the correspondence with the roots the
        /// job walked is held as it is instead of being looked up again from the input.
        entry_roots: Vec<Option<PathBuf>>,
    },
    /// Batch file creation (#2678). **One batch creation = one record**, and `created` is only the
    /// files that were actually created (settled from the job's results). Undo = send `created`
    /// to the Recycle Bin. Redo = recreate from `template` in the same `parent` under the same
    /// names (the last component of `created`).
    ///
    /// The reason `FromTemplate` of [`Create`](Self::Create) is not stacked as many times as there
    /// are items is the same as for [`Duplicate`](Self::Duplicate) (one operation demanding `Z` N
    /// times is unfair). The names are fixed and passed by the caller, and the job does not
    /// renumber (an item that collides with an existing one fails), so the names in the record
    /// become the names of the redo as they are. Local destinations only.
    CreateFiles {
        fs: Arc<dyn FileSystem>,
        /// The destination folder. The submission target of Redo.
        parent: PathBuf,
        /// What was created (an empty file is the `NullFile` template). Redo recreates with the
        /// same content.
        template: crate::domain::shell_new::ShellNewTemplate,
        /// The files that were actually created. The target of Undo.
        created: Vec<PathBuf>,
    },
    /// Shortcut (`.lnk`) creation (#590). `items` are pairs of `(link target, created .lnk)`.
    /// Undo = send the created `.lnk`s to the Recycle Bin. Redo = recreate from `items`. Local
    /// destinations only.
    Shortcut {
        fs: Arc<dyn FileSystem>,
        items: Vec<(PathBuf, PathBuf)>,
    },
    /// Link (symbolic link / hard link / junction) creation (#1342).
    ///
    /// Undo = send the created links to the Recycle Bin after checking them against the note
    /// (#2369. Sending a reparse point to the Recycle Bin deletes only the link itself —
    /// `reparse_point_tests`). An item that could not be queried is not deleted and stays in this
    /// record (`split_history_outcome`). Redo = recreate in the same `dest_dir` under the names of
    /// `items` (put the recorded name in `dest_name`). Local destinations only.
    Link {
        fs: Arc<dyn FileSystem>,
        dest_dir: PathBuf,
        mode: crate::domain::link::LinkMode,
        items: Vec<LinkRecordItem>,
        /// The names of links created by overwriting existing items in the same operation (#2380).
        /// An overwrite cannot be undone, so Undo does not delete them (they are not put in
        /// `items`) and notifies the count by a toast at Undo time. Redo recreates only `items`
        /// and carries this name over to the new record.
        overwritten: Vec<String>,
    },
    /// Batch rename (#935, parent #43). As **one batch = one operation**, it holds all the
    /// renames that were executed in `undo`. Undo = revert each item from `new_path → old_name` in
    /// reverse order.
    /// Redo = reapply `old_path → new_name` in forward order. Both are turned into a plan with
    /// [`BatchRenameUndo::to_undo_plan`] / [`to_redo_plan`] and submitted to the same
    /// `request_batch_rename` as the forward direction (no dedicated job is added).
    ///
    /// [`to_redo_plan`]: BatchRenameUndo::to_redo_plan
    BatchRename {
        fs: Arc<dyn FileSystem>,
        undo: BatchRenameUndo,
    },
    /// Batch attribute change (#939). **One dialog application = one operation**. Undo = set each
    /// item to `old_attributes`, Redo = to `new_attributes`, as absolute values. Only the local
    /// file system has attribute bits. The reverse application is an absolute-value setting with
    /// no deletion, so even on a partial failure, setting an unchanged item again is harmless
    /// (idempotent).
    SetAttributes {
        fs: Arc<dyn FileSystem>,
        items: Vec<AttrChangeItem>,
    },
    /// Batch timestamp change (#939). **One dialog application = one operation**. Undo = set each
    /// item to `old` (the old values of the kinds that were changed), Redo = to `new`. The kinds
    /// that were not changed are left as they are.
    UpdateTimestamps {
        fs: Arc<dyn FileSystem>,
        items: Vec<TimestampChangeItem>,
    },
    /// Rotation of image files (#2016). **One rotate operation = one operation**, and `items` are
    /// only the files that were actually rotated losslessly (settled from the job's results).
    /// Undo = rotate the same items in the opposite direction of `turn`.
    /// Redo = rotate again in the direction of `turn`. Both rotate losslessly only — the inverse of
    /// a lossless rotation is lossless (the condition that the height for a right rotation, or the
    /// width for a left rotation, is a multiple of the MCU swaps exactly with the dimensions after
    /// the rotation), so the original pixels come back. What was rotated by re-encoding cannot get
    /// its quality back, so it is not put here (only a record is stacked as `Opaque`).
    RotateImages {
        fs: Arc<dyn FileSystem>,
        items: Vec<PathBuf>,
        turn: crate::application::image_rotate::QuarterTurn,
    },
    /// Record only (currently not undoable). The kind is held in `op_type` and extended by future
    /// reverse implementations.
    Opaque { op_type: usize },
}

impl OperationRecord {
    /// Whether this record is currently undoable.
    ///
    /// Phase 1 falls to the safe side and treats it as reversible only when the target file system
    /// has a Recycle Bin (`ShellActionFileSystem`), i.e. a local file system. This makes the
    /// deletion of Undo (the reverse of create/duplicate) always a send to the Recycle Bin, and
    /// never causes permanent deletion on a cloud file system through Undo.
    pub fn is_undoable(&self) -> bool {
        match self {
            // A rename restores the original name as a `String`, so a name that a `String` cannot
            // represent (a lone surrogate, #1563) cannot be restored exactly. The display name in
            // the list has collapsed to U+FFFD, and restoring it as it is would silently create
            // a different name (#2376). See [`restorable_name`].
            OperationRecord::Rename { fs, old_path, .. } => {
                fs.as_shell_actionable().is_some() && restorable_name(old_path)
            }
            OperationRecord::Create { fs, .. }
            | OperationRecord::Shortcut { fs, .. }
            | OperationRecord::Link { fs, .. } => fs.as_shell_actionable().is_some(),
            // Batch rename (#935) has the same reversibility condition as a single Rename (local
            // file systems only, and the original name can be restored exactly). One batch = one
            // operation, so if even one name cannot be restored the whole is not undoable — undoing
            // only part would leave the "one operation" the user saw half done. In addition, if
            // there is nothing to restore (all failed, etc., so the results are empty), Undo is
            // meaningless, so it is not undoable.
            OperationRecord::BatchRename { fs, undo } => {
                !undo.is_empty()
                    && fs.as_shell_actionable().is_some()
                    && undo.entries.iter().all(|e| restorable_name(&e.old_path))
            }
            // Duplicate (#1427) has the same reversibility condition as `Create` (it sends the
            // created items to the Recycle Bin, so local file systems only). In addition, if the
            // results are empty there is nothing to delete, so it is not undoable (the same
            // treatment as batch rename).
            OperationRecord::Duplicate { fs, items, .. } => {
                !items.is_empty() && fs.as_shell_actionable().is_some()
            }
            // Batch folder creation (#1365) has the same reversibility condition as `Duplicate`
            // (it sends the roots to the Recycle Bin, so local file systems only, and not
            // undoable if the results are empty).
            OperationRecord::CreateDirs {
                fs, created_roots, ..
            } => !created_roots.is_empty() && fs.as_shell_actionable().is_some(),
            // Batch file creation (#2678) is the same (it sends the created items to the Recycle
            // Bin, and is not undoable if the results are empty).
            OperationRecord::CreateFiles { fs, created, .. } => {
                !created.is_empty() && fs.as_shell_actionable().is_some()
            }
            // The Undo of a Delete (restoring from the Recycle Bin) runs `restore_items` (the
            // undelete verb) on the paths inside the Recycle Bin (`trash_paths`) captured at delete
            // time (#563). It is reversible only when the capture succeeded (= the send to the
            // Recycle Bin succeeded) and the file system has the restore capability (local, or
            // Google Drive, which can bring back the server-side bin. #2712). On a missed capture /
            // permanent deletion / a cloud other than a file system that can bring back the
            // server-side bin, `trash_paths` is empty and Undo is impossible (record only; the
            // strict reverse order is kept).
            //
            // If something was set aside into the Virtual Trash (#1434), that alone makes it
            // reversible (the restore is a transfer from the set-aside destination, so the original
            // file system does not need the Recycle Bin capability).
            OperationRecord::Delete {
                fs,
                trash_paths,
                virtual_trash,
                ..
            } => virtual_trash.is_some() || (!trash_paths.is_empty() && restores_deleted_items(fs)),
            // Copy/Move are built only when the reversibility condition is met, so they are always
            // undoable (#560).
            OperationRecord::Copy { .. } | OperationRecord::Move { .. } => true,
            // Batch attribute / timestamp changes (#939) only write the old values back as absolute
            // values and involve no deletion (the Recycle Bin capability is not needed).
            //
            // For attributes, **the old value is always a measured value**, so it is reversible if
            // there is even one target (#1621). Only a file system where
            // `supports_attribute_change()` is true = the local file system (and the search file
            // system on a local base) can reach the dialog, and the supplier of `old_attributes` is
            // `dwFileAttributes` of `FindFirstFileW`. Even if all attributes are cleared,
            // `FILE_ATTRIBUTE_NORMAL` (0x80) is set and the value never becomes 0 (pinned by
            // `local_filesystem::tests::enumerated_attributes_are_never_zero`). Even if it were 0,
            // `SetFileAttributes(0)` is the real change "clear all attributes" and is not a silent
            // no-op like on the timestamp side. That the bit set has no value that means "empty"
            // means, conversely, that no form that writes back a missing measurement can be built.
            OperationRecord::SetAttributes { items, .. } => !items.is_empty(),
            // Image rotation (#2016) only rotates again and involves no deletion, but the
            // write-back is a `ReplaceFileW` onto the real file, so local file systems only (the
            // same as forward). Not undoable if the results are empty.
            OperationRecord::RotateImages { fs, items, .. } => {
                !items.is_empty() && fs.as_shell_actionable().is_some()
            }
            // A timestamp's old value can be missing ([`TimestampChangeItem::old_covers_changes`]),
            // so it is reversible only when **every item** has the old value of the kinds it
            // changed (#1621). If even one is missing, the whole operation is not undoable = `Z`
            // answers "The last operation cannot be undone". Dropping only the items with a gap and
            // undoing partially would
            // be as unfair as a no-op in that it silently leaves part behind (following #541's
            // "record everything in the unified history, undo only what is reversible", the record
            // is kept and only the reversibility is dropped).
            OperationRecord::UpdateTimestamps { items, .. } => {
                !items.is_empty() && items.iter().all(TimestampChangeItem::old_covers_changes)
            }
            OperationRecord::Opaque { .. } => false,
        }
    }
}

/// Whether the last component of the pre-rename name `old_path` can be restored **exactly** by
/// the Undo of a rename (#2376).
///
/// The rename API (`request_rename` / `rename_batch`) takes a name as a `String`, so a name that
/// a `String` cannot represent — an NTFS name that contains a lone surrogate (#1563) — cannot be
/// restored. The `old_name` of the record is the display name of the list, where it has collapsed
/// to U+FFFD. Restoring that with `RestoreName` (only a syntax check, #2366) **silently creates a
/// different name**, `a\u{FFFD}b.txt`, instead of the original name.
///
/// The decision is made on `old_path`, not `old_name`. The path is built from the enumeration's
/// UTF-16 and has not lost the real name (looking at `old_name` cannot tell whether the U+FFFD
/// was in the name from the start). A path with no last component is out of scope and true — it
/// does not occur among local rename targets, and other file systems cannot be undone to begin
/// with.
fn restorable_name(old_path: &Path) -> bool {
    old_path
        .file_name()
        .is_none_or(|name| name.to_str().is_some())
}

/// The context held at copy/move submission, to settle the Copy/Move record by matching it with
/// the `TransferUndoInfo` of the completion notification (the actual destination) (#560).
/// The **placement and name** of each item (#1645 / #1479 / #2030). Empty = the conventional
/// transfer (directly under the destination, under the source's name), and only one of them may be
/// filled (a flatten copy only folds the name and does not cut subfolders).
///
/// **Which direction it is looked up in is decided by the owner.** The forward placement
/// ([`PendingTransfer::placements`] / [`OperationRecord::Move::placements`]) is looked up by the
/// **source path**, and the placement of the restore destination
/// ([`OperationRecord::Move::undo_placements`]) by the **destination path**. The same shape is
/// used in two directions, so what the key is must always be written on the owner's side.
///
/// [`OperationRecord::Move::placements`]: OperationRecord::Move
/// [`OperationRecord::Move::undo_placements`]: OperationRecord::Move
#[derive(Clone, Default)]
pub struct ItemPlacements {
    /// The segment list of the subfolders cut under the destination
    /// ([`TransferSource::rel_dir`]). Items placed directly under the destination are not listed.
    pub rel_dirs: HashMap<PathBuf, Vec<String>>,
    /// The name used at the destination ([`TransferSource::dest_name`]). Items placed under the
    /// source's name are not listed.
    pub dest_names: HashMap<PathBuf, String>,
}

impl ItemPlacements {
    /// Keeps only the placements of the items listed in `keys` (when splitting the record of a
    /// move, #2496). The direction of the key is decided by the owner (the source for forward,
    /// the destination for the restore destination).
    fn only(&self, keys: &std::collections::HashSet<&Path>) -> Self {
        Self {
            rel_dirs: self
                .rel_dirs
                .iter()
                .filter(|(k, _)| keys.contains(k.as_path()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            dest_names: self
                .dest_names
                .iter()
                .filter(|(k, _)| keys.contains(k.as_path()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        }
    }

    /// Maps the forward placement from the item list handed to the transfer (#1645 / #1479).
    fn of_sources(sources: &[TransferSource]) -> Self {
        Self {
            rel_dirs: sources
                .iter()
                .filter(|s| !s.rel_dir.is_empty())
                .map(|s| (s.path.clone(), s.rel_dir.clone()))
                .collect(),
            dest_names: sources
                .iter()
                .filter_map(|s| s.dest_name.clone().map(|name| (s.path.clone(), name)))
                .collect(),
        }
    }

    /// Whether no item has a placement (= the conventional flat transfer).
    pub fn is_empty(&self) -> bool {
        self.rel_dirs.is_empty() && self.dest_names.is_empty()
    }
}

pub struct PendingTransfer {
    pub is_move: bool,
    /// The source file system. `None` means the sources **span several file systems** (a transfer
    /// from a synthetic listing, #1644), and that transfer is recorded as irreversible (`Opaque`).
    /// Putting one representative here would make the reverse operation throw the path of another
    /// file system at that file system (the accident shape of #1545), so the material itself is
    /// not held.
    pub src_fs: Option<Arc<dyn FileSystem>>,
    pub dest_fs: Arc<dyn FileSystem>,
    pub dest_dir: PathBuf,
    /// The copy source directory (FS boundary form). Used as the restore destination of the Undo
    /// of a move (#542). It captures the current path of the active pane at submission. If it
    /// were derived from `src.parent()`, the parent folder could not be derived on an ID-based
    /// file system (GD, `gdrive://{id}`) and the cloud→local restore would break, so the real
    /// directory is held. `None` means the restore destination cannot be determined uniquely (in
    /// an external drop #588, CF_HDROP contains several parents), and that move is recorded as
    /// irreversible (`Opaque`).
    pub src_dir: Option<PathBuf>,
    /// Per-item placement (#1645 / #1479). **The key is the source path**.
    ///
    /// Redo reassembles the forward transfer from the record, so without this only `dest_dir`
    /// would be passed, and **only Redo would silently flatten** (files of the same name from
    /// different folders collide in one destination = what this feature is supposed to prevent).
    pub placements: ItemPlacements,
    /// Whether the transfer includes an instruction of descent aggregation (#1984). Lift (#1439)
    /// is included. **A held filter's mask (#2229) is treated the same** — expanding makes an item
    /// sit deep in the hierarchy rather than directly under `src_dir`, the same as descent
    /// aggregation, so not only the presence of `descend` but also the presence of `mask` is
    /// checked.
    ///
    /// The Undo of a move needs a **restore destination per item** (#2030) — an item of a
    /// transfer that descended sits deep in the hierarchy rather than directly under `src_dir`,
    /// and goes by the folded name at the destination. The mark is carried from submission
    /// because the record side ([`build_transfer_record`]) imposes "irreversible if the restore
    /// destination cannot be derived" **only on a transfer that descended**. If it were imposed on
    /// every move, even an **ordinary** move would fall to irreversible on a flat-id cloud
    /// (`gdrive://{id}`), which has no path containment.
    pub descended: bool,
    /// Whether this transfer actually used a check (#2621). It is mapped into the record of the
    /// move and Redo follows it (`verify` of [`OperationRecord::Move`]). It is **this one time's
    /// effective value**, not the setting — so that a verification applied only that time in the
    /// destination input dialog is not dropped by a redo.
    pub verify: bool,
    /// The **display name at the source** of each item (#2789. [`TransferSource::name`]). **The
    /// key is the source path**.
    ///
    /// Material for the name shown in the progress of Undo / Redo and in the target of the Undo
    /// history. On a file system where the last component of the boundary path is an ID (the flat
    /// IDs of Google Drive / Box, MEGA handles), the name cannot be derived from the recorded
    /// `(source, destination)`. As with `names` of [`Delete`](OperationRecord::Delete), the name at
    /// submission is kept. Local items are included too, but the display prefers the last
    /// component of the path ([`path_name`]), so it is not used — it is mapped uniformly without
    /// branching by file system.
    pub src_names: HashMap<PathBuf, String>,
}

impl PendingTransfer {
    /// Builds the context from **the same item list** that is handed to the job.
    ///
    /// The source file system (`src_fs`), the placement (`placements`) and the descent mark
    /// (`descended`) are all values derived from the item list, so the caller is not made to
    /// assemble them — **deriving them twice from the same material makes it easy to update only
    /// one of them**. In fact, while the placement was built on the submission side, all tests
    /// stayed green even when it was emptied (#1645).
    pub fn from_sources(
        is_move: bool,
        sources: &[TransferSource],
        dest_fs: Arc<dyn FileSystem>,
        dest_dir: PathBuf,
        src_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            is_move,
            src_fs: single_source_fs(sources),
            dest_fs,
            dest_dir,
            src_dir,
            placements: ItemPlacements::of_sources(sources),
            descended: sources
                .iter()
                .any(|s| s.descend.is_some() || s.subtree.is_some()),
            verify: false,
            src_names: sources
                .iter()
                .filter(|s| !s.name.is_empty())
                .map(|s| (s.path.clone(), s.name.clone()))
                .collect(),
        }
    }

    /// Sets whether this transfer actually uses a check (#2621. [`verify`](Self::verify)).
    pub fn with_verify(mut self, verify: bool) -> Self {
        self.verify = verify;
        self
    }
}

/// Returns the file system only when all items are on the same file system (#1644 / #1757).
/// `None` for empty or several file systems.
///
/// The Undo of a move is a return transfer to the restore-destination file system, so a transfer
/// whose sources are split has no material for the reverse operation. Choosing one representative
/// would throw the path of another file system at that file system, so the type expresses that it
/// **does not choose**. The same goes for the Undo (`restore_items`) / Redo (delete again) of a
/// delete.
fn single_source_fs(sources: &[TransferSource]) -> Option<Arc<dyn FileSystem>> {
    let first = sources.first()?;
    sources
        .iter()
        .all(|s| is_same_filesystem(s.fs.as_ref(), first.fs.as_ref()))
        .then(|| first.fs.clone())
}

/// The context held at delete submission, to settle the Delete record by matching it with the
/// `TransferUndoInfo` of the completion notification (the captured paths inside the Recycle Bin)
/// (#563). The original `paths`/`names` are used for the re-delete of Redo and for progress
/// display.
pub struct PendingDelete {
    /// The target file system. `None` means the delete **spans several file systems** (a delete
    /// from a cross-FS aggregated listing, #1757), and that delete is recorded as irreversible
    /// (`Opaque`).
    ///
    /// Putting one representative here would make Redo (delete again) throw the path of another
    /// file system at that file system (the accident shape of #1545). The same goes for Undo
    /// (`restore_items`): the restore-destination file system is not fixed to one. The same type
    /// as [`PendingTransfer::src_fs`] — **the material of the reverse operation itself is not
    /// held**.
    pub fs: Option<Arc<dyn FileSystem>>,
    pub paths: Vec<PathBuf>,
    pub names: Vec<String>,
}

impl PendingDelete {
    /// Builds the context from **the same item list** that is handed to the job (#1757).
    ///
    /// The target file system and paths/names are all values derived from the item list, so the
    /// caller is not made to assemble them — **deriving them twice from the same material makes it
    /// easy to update only one of them** (the same reason as [`PendingTransfer::from_sources`] of
    /// #1645).
    pub fn from_sources(sources: &[TransferSource]) -> Self {
        Self {
            fs: single_source_fs(sources),
            paths: sources.iter().map(|s| s.path.clone()).collect(),
            names: sources.iter().map(|s| s.name.clone()).collect(),
        }
    }
}

/// The context held at new-file creation submission, to settle the `Create` record by matching
/// it with the `TransferUndoInfo` of the completion notification (the paths actually created)
/// (#1079).
///
/// Resolution of a unique name moved to the worker thread, so neither the created path nor the
/// name is known at submission. The requirement of #541, "Undo can identify the created item", is
/// met by receiving **the real path the file system returned** at completion (more accurate than
/// a synthesized `dir.join(name)`, and a valid path even on id-based clouds).
pub struct PendingCreateFile {
    pub fs: Arc<dyn FileSystem>,
    /// The destination directory (FS boundary form). Used to recreate on Redo.
    pub parent: PathBuf,
    /// The base name passed at submission (`New File`). Used as a fallback when the display name
    /// cannot be derived from the real path (id-based clouds).
    pub base_name: String,
}

/// The context held at duplicate submission, to settle the `Duplicate` record by matching it with
/// the `TransferUndoInfo` of the completion notification (the pairs of `(duplicate source,
/// created item)` that were actually created) (#1427).
///
/// The submitted list is not recorded as it is because in a multi-selection duplicate **each
/// item succeeds or fails independently**. Even if one abnormal-name item is mixed in, the others
/// are created, so settling at submission would make Undo go and delete a path that does not
/// exist, and `Z` would advance exactly one step with "Target not found".
pub struct PendingDuplicate {
    pub fs: Arc<dyn FileSystem>,
    /// The submitted items. Matched against the results by `source`. The duplicate destination is
    /// held by each item's `dest_dir` (#2261).
    pub items: Vec<crate::application::job_manager::DuplicateItem>,
}

/// The context held at batch folder creation submission, to settle the `CreateDirs` record by
/// matching it with the results at completion (the `(parent, created root)` pairs of
/// `TransferUndoInfo.items`) (#1365).
pub struct PendingCreateDirs {
    pub fs: Arc<dyn FileSystem>,
    pub parent: PathBuf,
    pub entries: Vec<Vec<String>>,
}

/// Settles the `CreateDirs` record from `PendingCreateDirs` and the results (#1365). If the
/// results are empty (nothing was newly created) it is `None` — stacking an empty record would
/// make `Z` consume one step with "The last operation cannot be undone" and never reach the
/// operation before it.
fn build_create_dirs_record(
    pc: PendingCreateDirs,
    undo_info: Option<TransferUndoInfo>,
) -> Option<OperationRecord> {
    let (created_roots, entry_roots) =
        create_dirs_facts(&pc.parent, &pc.entries, undo_info.as_ref());
    if created_roots.is_empty() {
        return None;
    }
    Some(OperationRecord::CreateDirs {
        fs: pc.fs,
        parent: pc.parent,
        entries: pc.entries,
        created_roots,
        entry_roots,
    })
}

/// Builds `(created_roots, entry_roots)` from the results of a batch creation (`items` =
/// `(key of the item, the root that item belongs to)`) (#2492). `created_roots` is the roots of
/// the results deduplicated in order of appearance, and `entry_roots` is each item of `entries`
/// looked up in the results by key (`create_dirs_entry_key`) (not in the results = an item that
/// created nothing is `None`).
fn create_dirs_facts(
    parent: &Path,
    entries: &[Vec<String>],
    info: Option<&TransferUndoInfo>,
) -> (Vec<PathBuf>, Vec<Option<PathBuf>>) {
    let items: &[(PathBuf, PathBuf)] = info.map(|i| i.items.as_slice()).unwrap_or(&[]);
    let mut created_roots: Vec<PathBuf> = Vec::new();
    for (_, root) in items {
        if !created_roots.contains(root) {
            created_roots.push(root.clone());
        }
    }
    let entry_roots = entries
        .iter()
        .map(|segments| {
            let key = crate::application::job_manager::create_dirs_entry_key(parent, segments);
            items
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, root)| root.clone())
        })
        .collect();
    (created_roots, entry_roots)
}

/// Whether a failed creation from a template (`FromTemplate` of `Create`. #884) left a
/// half-created item behind. Only when even the cleanup deletion failed does the job put that
/// destination in the results (`CreateFromTemplateJob`).
fn left_template_behind(record: &OperationRecord, info: Option<&TransferUndoInfo>) -> bool {
    let OperationRecord::Create {
        created,
        kind: CreateKind::FromTemplate { .. },
        ..
    } = record
    else {
        return false;
    };
    info.is_some_and(|i| i.items.iter().any(|(_, c)| c == created))
}

/// The context held at batch file creation (#2678) submission, to settle the `CreateFiles` record
/// from the results at completion (the `(created path, created path)` of
/// `TransferUndoInfo.items`).
pub struct PendingCreateFiles {
    pub fs: Arc<dyn FileSystem>,
    pub parent: PathBuf,
    pub template: crate::domain::shell_new::ShellNewTemplate,
}

/// Takes the created files out of the results (in order of appearance).
fn created_files(info: Option<&TransferUndoInfo>) -> Vec<PathBuf> {
    info.map(|i| i.items.iter().map(|(_, c)| c.clone()).collect())
        .unwrap_or_default()
}

/// Settles the `CreateFiles` record from `PendingCreateFiles` and the results (#2678). If nothing
/// was created it is `None` — stacking an empty record would make `Z` consume one step with
/// "The last operation cannot be undone".
fn build_create_files_record(
    pc: PendingCreateFiles,
    undo_info: Option<&TransferUndoInfo>,
) -> Option<OperationRecord> {
    let created = created_files(undo_info);
    if created.is_empty() {
        return None;
    }
    Some(OperationRecord::CreateFiles {
        fs: pc.fs,
        parent: pc.parent,
        template: pc.template,
        created,
    })
}

/// How to split the record when the Undo / Redo of a batch file creation ends in failure (#2678).
/// `is_done` tells whether that created item was done this time (sent to the Recycle Bin for Undo,
/// recreated for Redo). The reason is the same as [`split_duplicate`] — if the whole were put back
/// on the original stack, then for Undo the pre-submission check of the next `Z` would not hold
/// for the items already sent and the whole record would be discarded, and for Redo the items
/// that were recreated would be in no record. A batch creation does not move tags, so
/// `tag_changes` goes to the side that remains (`rest`).
fn split_create_files(entry: &HistoryEntry, is_done: impl Fn(&Path) -> bool) -> HistoryOutcome {
    let OperationRecord::CreateFiles {
        fs,
        parent,
        template,
        created,
    } = &entry.record
    else {
        return HistoryOutcome::Unchanged;
    };
    let (done, rest): (Vec<PathBuf>, Vec<PathBuf>) =
        created.iter().cloned().partition(|p| is_done(p));
    if done.is_empty() {
        return HistoryOutcome::Unchanged;
    }
    if rest.is_empty() {
        return HistoryOutcome::Whole;
    }
    let part = |created, tag_changes| HistoryEntry {
        meta: entry.meta,
        record: OperationRecord::CreateFiles {
            fs: fs.clone(),
            parent: parent.clone(),
            template: template.clone(),
            created,
        },
        tag_changes,
        tag_spans: None,
    };
    HistoryOutcome::Partial {
        done: Box::new(part(done, Vec::new())),
        rest: Box::new(part(rest, entry.tag_changes.clone())),
    }
}

/// Settles the `Duplicate` record from `PendingDuplicate` and the `TransferUndoInfo` at completion
/// (#1427).
///
/// The results (`undo_info.items`) are pairs of `(duplicate source, created item)`. **Only the
/// submitted items that appear in the results** are recorded. If nothing was created there is no
/// real change, so `None` (no record is stacked) — stacking an empty record would make `Z`
/// consume one step with "The last operation cannot be undone" and never reach the operation
/// before it.
///
/// The matching is [`duplicate_actuals`] (in order of appearance of `source`). Pure logic that
/// does not go through WindowState.
fn build_duplicate_record(
    pd: PendingDuplicate,
    undo_info: Option<TransferUndoInfo>,
) -> Option<OperationRecord> {
    let created: Vec<(PathBuf, PathBuf)> = undo_info.map(|i| i.items).unwrap_or_default();
    let actuals = duplicate_actuals(pd.items.iter(), &created);
    let items: Vec<DuplicateRecordItem> = pd
        .items
        .into_iter()
        .zip(actuals)
        .filter_map(|(item, actual)| {
            actual.map(|dest| DuplicateRecordItem {
                item,
                created: dest.clone(),
            })
        })
        .collect();
    if items.is_empty() {
        return None;
    }
    Some(OperationRecord::Duplicate { fs: pd.fs, items })
}

/// For each item of a duplicate, returns which of the results (pairs of `(duplicate source,
/// created item)`) matches it (same order and count as the items. An item that does not appear in
/// the results is `None`).
///
/// The key is `source` because the path of the created item is a synthesis in FS boundary form,
/// whereas the duplicate source comes back exactly as the submitted value. **The same `source`
/// appears several times** (a numbered series with a specified duplicate count, #2677), so
/// looking up the first one with `find` would tie all of them to the first created item — a
/// result is consumed once used, and the items and results with the same `source` are paired
/// **in order of appearance**. This is correct because when one of the series fails, `DuplicateJob`
/// does not try the rest of that `source`, so the results are contiguous from the head of the
/// item list. Three places look it up: the settlement of the forward run, the split of a redo, and
/// the re-pointing of the landings of a redo.
fn duplicate_actuals<'a, 'i>(
    items: impl IntoIterator<Item = &'i crate::application::job_manager::DuplicateItem>,
    created: &'a [(PathBuf, PathBuf)],
) -> Vec<Option<&'a PathBuf>> {
    let mut used = vec![false; created.len()];
    items
        .into_iter()
        .map(|item| {
            let hit = created
                .iter()
                .enumerate()
                .position(|(i, (source, _))| !used[i] && *source == item.source)?;
            used[hit] = true;
            Some(&created[hit].1)
        })
        .collect()
}

/// The context held at link creation submission, to settle the `Link` record by matching it with
/// the `TransferUndoInfo` of the completion notification (the pairs of `(source, created link)`
/// that were actually created) (#1342).
pub struct PendingLink {
    pub fs: Arc<dyn FileSystem>,
    /// Where the links are placed (FS boundary form). The submission target of Redo.
    pub dest_dir: PathBuf,
    pub mode: crate::domain::link::LinkMode,
}

/// Settles the `Link` record from `PendingLink` and the `TransferUndoInfo` at completion (#1342).
///
/// **Whether the job succeeded or not**, it is matched with the results of the completion
/// notification (`undo_info.items`) and stacks a `Link` of only what was created. If there is no
/// `undo_info` or the results are empty, nothing is recorded (no real change, so no reason to put
/// it in the history). An overwrite cannot be undone, so the links created by replacing
/// (`links.overwritten`) are taken out of `items` and only their names are held in `overwritten`
/// (#2380). The rest (newly created ones, and ones that remained after a rollback) are restored by
/// deleting them, so they go into `Link`. If the rest is empty it is `Opaque`. The decision is
/// made only by `links.overwritten`, not by `overwrote` — when a later item of the same name
/// replaces a link this job itself created, `overwrote` is set, but only its own link was lost
/// and that can be restored (`CreateLinksJob` does not put it in `overwritten`). If the same path
/// appears twice, it is folded into one item with the later source and note.
///
/// Each item gets the note taken right after creation (`links.identities`. #2369). The
/// completion of a Redo also rebuilds it here (`rebuild_redo_record`) — a recreated link is a
/// different item, so with the old note the check at the next Undo would always miss and the link
/// could not be deleted.
fn build_link_record(
    pl: PendingLink,
    undo_info: Option<TransferUndoInfo>,
) -> Option<OperationRecord> {
    let mut undo_info = undo_info?;
    if undo_info.items.is_empty() {
        return None;
    }
    let opaque = || {
        Some(OperationRecord::Opaque {
            op_type: crate::application::job_manager::file_op::CREATE_LINKS,
        })
    };
    let overwritten_paths: std::collections::HashSet<PathBuf> =
        undo_info.links.overwritten.iter().cloned().collect();
    let identities = &mut undo_info.links.identities;
    let mut items = Vec::new();
    let mut overwritten = Vec::new();
    for (target, link) in undo_info.items {
        if overwritten_paths.contains(&link) {
            // Replacing the same name twice in the same job (two sources of the same name were
            // chosen) puts the same path in the results twice. Only one link remains, so the count
            // is by name, as one.
            let name = link
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            if !overwritten.contains(&name) {
                overwritten.push(name);
            }
        } else {
            // The same path appears twice when a later item of the same name replaced a link this
            // job itself created, and when it was left behind by a rollback. What is there is the
            // later link, so fold it into one item and keep the later source (the link that Redo
            // recreates is also the one that exists now). The note is taken only from `identities`
            // — the job overwrote it with the note of the later link (none if it could not be
            // taken), so inheriting the note of the earlier item would miss the check against the
            // link that exists now and Undo would not delete it (PR#2400 P2). The note that the
            // earlier item took out belongs to the link that exists now, so that one is inherited.
            let identity = identities.remove(&link).or_else(|| {
                items
                    .iter()
                    .find(|i: &&LinkRecordItem| i.link == link)
                    .and_then(|i| i.identity)
            });
            items.retain(|i: &LinkRecordItem| i.link != link);
            items.push(LinkRecordItem {
                identity,
                target,
                link,
            });
        }
    }
    if items.is_empty() {
        return opaque();
    }
    Some(OperationRecord::Link {
        fs: pl.fs,
        dest_dir: pl.dest_dir,
        mode: pl.mode,
        items,
        overwritten,
    })
}

/// Settles the `Create` record from `PendingCreateFile` and the `TransferUndoInfo` at completion
/// (#1079).
///
/// `undo_info.items` is one pair the job put there: `(parent directory, real path of the created
/// item)`. If the results cannot be obtained (the job is an old implementation / the notification
/// is missing, etc.) the created item cannot be identified, so it is only recorded as `Opaque` —
/// **the record itself is not dropped**. Dropping it would leave a hole in the history, and the
/// next `Z` would undo the operation one before (a break of the strict reverse order).
///
/// `name` is read only by Redo (`request_create_file`), and Redo happens only on a local file
/// system that passed `is_undoable()`. There the `file_name()` of the real path is accurate, so
/// it is the first choice, and only when it cannot be obtained does it fall back to the base name.
/// Pure logic that does not go through WindowState.
fn build_create_file_record(
    pc: PendingCreateFile,
    undo_info: Option<TransferUndoInfo>,
) -> OperationRecord {
    let Some(created) = undo_info.and_then(|i| i.items.into_iter().next().map(|(_, dest)| dest))
    else {
        return OperationRecord::Opaque {
            op_type: crate::application::job_manager::file_op::CREATE_FILE,
        };
    };
    let name = created
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or(pc.base_name);
    OperationRecord::Create {
        fs: pc.fs,
        created,
        name,
        kind: CreateKind::File { parent: pc.parent },
    }
}

/// The context held at batch rename submission, to settle the `BatchRename` record by matching it
/// with the `TransferUndoInfo` of the completion notification (the pairs that were actually
/// renamed) (#935).
///
/// `undo` is the list made from the plan at submission, "this is how it looks if everything
/// succeeds". At completion it is matched with the results and narrowed to what succeeded. The
/// display names (`old_name` / `new_name`) use what this holds and are not rebuilt from the paths
/// on the results side (so that real names are not lost on ID-based file systems).
pub struct PendingBatchRename {
    pub fs: Arc<dyn FileSystem>,
    pub undo: BatchRenameUndo,
}

/// Narrows the forward record of a batch attribute / timestamp change to only the "paths that
/// were actually applied" returned by the completion notification (#939).
///
/// `undo_info.items` is the set of paths that were applied successfully (the target is a single
/// path, so it is carried as `(p, p)` pairs). If everything succeeded it matches the list at
/// submission, and on a mid-run cancel or a partial failure it is only the first part. It is
/// called whether the job succeeded or not, and if nothing could be applied there is no real
/// change, so `None` (nothing is recorded and an older Undo is not blocked). Pure logic that does
/// not go through WindowState.
fn build_bulk_change_record(
    record: OperationRecord,
    undo_info: Option<TransferUndoInfo>,
) -> Option<OperationRecord> {
    let applied: std::collections::HashSet<PathBuf> = undo_info
        .map(|i| i.items.into_iter().map(|(p, _)| p).collect())
        .unwrap_or_default();
    match record {
        OperationRecord::SetAttributes { fs, items } => {
            let items: Vec<AttrChangeItem> = items
                .into_iter()
                .filter(|i| applied.contains(&i.path))
                .collect();
            if items.is_empty() {
                None
            } else {
                Some(OperationRecord::SetAttributes { fs, items })
            }
        }
        OperationRecord::UpdateTimestamps { fs, items } => {
            let items: Vec<TimestampChangeItem> = items
                .into_iter()
                .filter(|i| applied.contains(&i.path))
                .collect();
            if items.is_empty() {
                None
            } else {
                Some(OperationRecord::UpdateTimestamps { fs, items })
            }
        }
        // Image rotation (#2016): only the files that were actually rotated (files not touched
        // because they could not be rotated losslessly, unsupported formats and failures are not
        // in the results).
        OperationRecord::RotateImages { fs, items, turn } => {
            let items: Vec<PathBuf> = items.into_iter().filter(|p| applied.contains(p)).collect();
            if items.is_empty() {
                None
            } else {
                Some(OperationRecord::RotateImages { fs, items, turn })
            }
        }
        // The submission side pairs this with a bulk-change record, so no other kind arrives. Pass
        // it through just in case.
        other => Some(other),
    }
}

/// Settles the `BatchRename` record from `PendingBatchRename` and the `TransferUndoInfo` at
/// completion (#935).
///
/// `undo_info.items` are the `(old path, new path)` pairs whose rename actually succeeded. If
/// everything succeeded it matches the list at submission, and on a mid-run cancel or a partial
/// failure it is only the first part. If nothing succeeded it returns `None`, and nothing is
/// recorded so an older Undo is not blocked. Pure logic that does not go through WindowState.
fn build_batch_rename_record(
    pending: PendingBatchRename,
    undo_info: Option<TransferUndoInfo>,
) -> Option<OperationRecord> {
    let info = undo_info?;
    if info.items.is_empty() {
        return None;
    }
    // The matching is by old path. The same old path does not appear within one batch
    // (`get_selected_items` builds one per index of the list), and both sides are clones of the
    // entries of the same `RenamePlan`, so the values match exactly.
    //
    // The new path **takes the results' side** (#2353). The entry at submission is the planned
    // value, and if another process creates the same name after the plan, the shell appends
    // `a (2).txt` to avoid the collision — stacking the planned `a.txt` as it is would make the
    // next Undo rename the colliding `a.txt`. On a file system that does not return the actual
    // destination, the new path of the results is the same as the planned value.
    let actual = actual_index(&info);
    let entries: Vec<_> = pending
        .undo
        .entries
        .into_iter()
        .filter_map(|mut e| {
            let new = actual.get(e.old_path.as_path())?;
            if **new != e.new_path {
                e.new_name = name_of(new, std::mem::take(&mut e.new_name));
                e.new_path = (*new).clone();
            }
            Some(e)
        })
        .collect();
    if entries.is_empty() {
        return None;
    }
    Some(OperationRecord::BatchRename {
        fs: pending.fs,
        undo: BatchRenameUndo { entries },
    })
}

/// Turns the per-item tag change counts of a batch rename (`(old path, count)`, in results order)
/// into the delimiters of the settled `entries` (#2358).
///
/// **It does not reorder.** A count points to a contiguous span of `tag_changes`, so reordering
/// only the counts would leave the change list in results order and the span would point to a
/// different item. The spans are correct only when "results order == `entries` order" (both are
/// in plan order: `apply_plan` aligns the results to plan order, and `entries` is built from
/// `plan.applicable()`), so here the old paths are matched **in order** to check that premise.
/// An item not in `entries` is skipped if its count is 0 (it holds no change, so it does not
/// affect the spans). When the order does not match, an item has a count but is not in `entries`,
/// `entries` is not fully covered, or the total does not match `total` (`tag_changes.len()`), it
/// cannot be used as delimiters, so `None` (a warning is logged).
///
/// A move (#2496) and a copy (#2495) use the same rule. `keys` are the items of the record lined
/// up by the left side of the results (the old path for a batch rename, the source for a move or
/// copy).
fn align_tag_spans(keys: &[&Path], spans: &[(PathBuf, usize)], total: usize) -> Option<Vec<usize>> {
    let mut aligned = Vec::with_capacity(keys.len());
    for (old, n) in spans {
        if keys.get(aligned.len()).is_some_and(|k| *k == old.as_path()) {
            aligned.push(*n);
        } else if *n != 0 {
            log::warn!(
                "Not recording: the tag change spans do not match the item order of the record: {}",
                old.display()
            );
            return None;
        }
    }
    if aligned.len() != keys.len() {
        log::warn!(
            "Not recording: the tag change spans ({} entries) do not cover the items of the record ({} items)",
            aligned.len(),
            keys.len()
        );
        return None;
    }
    let sum: usize = aligned.iter().sum();
    if sum != total {
        log::warn!(
            "Not recording: the tag change spans (total {sum}) do not match the change count ({total})"
        );
        return None;
    }
    Some(aligned)
}

/// The tag change spans put on a forward record (#2358 / #2496 / #2495). Only records that have a
/// partial failure split per item (batch rename, move, copy) hold them, and it is `None` for
/// anything else or when they cannot be aligned.
fn record_tag_spans(
    record: &OperationRecord,
    spans: Option<&[(PathBuf, usize)]>,
    total: usize,
) -> Option<Vec<usize>> {
    let spans = spans?;
    let keys: Vec<&Path> = match record {
        OperationRecord::BatchRename { undo, .. } => {
            undo.entries.iter().map(|e| e.old_path.as_path()).collect()
        }
        OperationRecord::Move { items, .. } | OperationRecord::Copy { items, .. } => {
            items.iter().map(|(src, _)| src.as_path()).collect()
        }
        _ => return None,
    };
    align_tag_spans(&keys, spans, total)
}

/// Settles the record of a single rename with the **actual destination** carried by the
/// completion notification (#2353).
///
/// For a local rename the shell may append a different name such as `b (2).txt` to avoid a
/// collision (`FOF_RENAMEONCOLLISION`), and undoing with the planned `new_path` built at
/// submission would rename **someone else's file** that collided. If `undo_info` has a pair whose
/// old path matches `old_path`, `new_path` / `new_name` are replaced by its new path and
/// `file_name()`. A file system that does not carry the actual destination (`undo_info` is
/// `None`, or there is no pair) and anything other than `Rename` is returned as it is.
fn build_rename_record(
    record: OperationRecord,
    undo_info: Option<&TransferUndoInfo>,
) -> OperationRecord {
    let OperationRecord::Rename {
        fs,
        old_path,
        old_name,
        new_path,
        new_name,
    } = record
    else {
        return record;
    };
    let actual = undo_info.and_then(|info| {
        info.items
            .iter()
            .find(|(old, _)| *old == old_path)
            .map(|(_, new)| new)
    });
    match actual {
        Some(actual) => OperationRecord::Rename {
            fs,
            old_path,
            old_name,
            new_name: actual
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or(new_name),
            new_path: actual.clone(),
        },
        None => OperationRecord::Rename {
            fs,
            old_path,
            old_name,
            new_path,
            new_name,
        },
    }
}

/// Settles the record of a new folder with the **path actually created** carried by the
/// completion notification (#2344).
///
/// In a place that needs administrator rights, the folder is recreated with the shell's
/// `NewItem`, and if another process creates the same name while the confirmation is shown, the
/// shell silently creates `name (2)` (measured; `name` stands for the folder name). Undoing with
/// the `{parent}/{name}` built at submission would send **someone else's folder** to the Recycle
/// Bin.
///
/// Only local / shell file systems are replaced (the same dividing line as `is_undoable()`). The
/// real path on an id-based cloud is a chain of ids, and `file_name()` cannot be used as a name
/// (that record cannot be undone, so leaving it as planned does no harm). Without results it
/// stays as planned.
fn build_create_dir_record(
    record: OperationRecord,
    undo_info: Option<&TransferUndoInfo>,
) -> OperationRecord {
    let OperationRecord::Create {
        fs,
        created,
        name,
        kind: kind @ CreateKind::Dir { .. },
    } = record
    else {
        return record;
    };
    let actual = undo_info
        .and_then(|info| info.items.first())
        .map(|(_, created)| created)
        .filter(|_| fs.as_shell_actionable().is_some());
    match actual {
        Some(actual) => OperationRecord::Create {
            fs,
            // Only the **last segment** of the name is replaced. The name can contain intermediate
            // levels such as `2024/Q1` (Redo recreates with it), so making it `file_name()` as a
            // whole would make Redo create `Q1` directly under the parent.
            name: match actual.file_name() {
                Some(leaf) => match name.rfind(['/', '\\']) {
                    Some(i) => format!("{}{}", &name[..=i], leaf.to_string_lossy()),
                    None => leaf.to_string_lossy().into_owned(),
                },
                None => name,
            },
            created: actual.clone(),
            kind,
        },
        None => OperationRecord::Create {
            fs,
            created,
            name,
            kind,
        },
    }
}

/// Settles the Delete record from `PendingDelete` and the `TransferUndoInfo` at completion
/// (#563).
///
/// **What is recorded is only "what actually disappeared"** (#1764. The same type as
/// `build_duplicate_record` / #1427). When two are selected and one remains because of a lock,
/// putting in everything would make Redo go and delete even the one that remained, and putting in
/// nothing would make the next `Z` undo an unrelated earlier operation. Only for a local file
/// system that can capture the paths inside the Recycle Bin and has the restore capability, a
/// reversible `trash_paths` narrowed to the items that could be captured is put in.
///
/// A delete with no material (permanent deletion, a cloud that does not support capture) leaves
/// `trash_paths` empty and makes a record-only, not-undoable record holding everything that was
/// submitted (the strict reverse order is kept). **It must not be narrowed to the results there**
/// — the lack of material does not mean "it did not disappear" (#1757).
///
/// **Whether to record at all is not decided here** (the caller [`UndoState::apply_completion`]
/// decides by success or failure and `changed_any`). Whether anything really changed cannot be
/// derived from the content of the record, so even with empty material this cannot tell "it
/// disappeared but there is no material" from "nothing disappeared".
/// Pure logic that does not go through WindowState.
///
/// **A delete whose target file system is not fixed to one (`fs: None`, #1757) stacks an
/// `Opaque`.** A `Delete` record throws both the Undo (`restore_items`) and the Redo (delete
/// again) at a single file system, so a delete across several file systems cannot be put there —
/// making it a `Delete` with an empty `trash_paths` would make Redo throw the path of another file
/// system at one file system (the accident shape of #1545). The record itself is not dropped
/// (#541 / #1758).
/// Whether the completion notification says "at least one real entity disappeared" (#1757).
///
/// **It cannot be measured by the capture count (`items`).** A file system that does not support
/// capture (a cloud, etc.) has `delete_items` return `Ok(Vec::new())` even when the delete
/// succeeded, so if another group then fails after that group disappeared, `items` stays empty —
/// looking at the count reads as "nothing happened". Permanent deletion likewise has no paths
/// inside the Recycle Bin. The decision rests only on [`TransferUndoInfo::changed_any`], which the
/// job layer sets (`items` is material for restoring, not a mark of whether anything really
/// changed).
fn deleted_something(undo_info: &Option<TransferUndoInfo>) -> bool {
    undo_info.as_ref().is_some_and(|i| i.changed_any)
}

/// Whether the file system can restore the material of a Delete's Undo (`trash_paths`). Either the
/// shell's Recycle Bin (local), or a file system that can bring back the server-side bin by ID
/// (Google Drive, #2712).
fn restores_deleted_items(fs: &Arc<dyn FileSystem>) -> bool {
    fs.as_shell_actionable().is_some()
        || fs.as_writable().is_some_and(|w| w.supports_trash_restore())
}

fn build_delete_record(pd: PendingDelete, undo_info: Option<TransferUndoInfo>) -> OperationRecord {
    // Taking out `pd.fs` first would make `pd` impossible to borrow afterwards, so destructure it
    // whole.
    let PendingDelete {
        fs,
        paths: submitted,
        names: submitted_names,
    } = pd;
    let Some(fs) = fs else {
        return OperationRecord::Opaque {
            op_type: crate::application::job_manager::file_op::DELETE_ITEMS,
        };
    };
    // The material for restoring. It is meaningful only when the source file system is one
    // (`clean`), the paths inside the Recycle Bin could be captured, and the file system has the
    // restore capability. `clean` is checked as a double guard so that several file systems are not
    // made reversible (two places together with `pd.fs` on the submission side. #1757).
    let restorable = restores_deleted_items(&fs);
    let (captured, deleted, virtual_trash) = match undo_info {
        Some(info) => {
            let captured = if info.clean && restorable {
                info.items
            } else {
                Vec::new()
            };
            // The material of the Virtual Trash (#1434) is carried as a pair with the file system
            // of the set-aside destination. The shell's restore capability is not needed (the
            // restore is a transfer from the set-aside destination), but `clean` (the source file
            // system is one) is needed just the same.
            let virtual_trash = match info.virtual_trash_fs {
                Some(local) if info.clean && !info.virtual_trashed.is_empty() => {
                    Some(VirtualTrashRecord {
                        local_fs: local.0,
                        items: info.virtual_trashed,
                    })
                }
                _ => None,
            };
            (captured, info.deleted_paths, virtual_trash)
        }
        None => (Vec::new(), Vec::new(), None),
    };

    // **Record only the part in the results** (#1764. The same type as `build_duplicate_record` /
    // #1427).
    //
    // The point is to narrow `paths` / `names` together. Narrowing only `trash_paths` would make
    // Redo (delete again) go and delete **even the items that did not disappear** — unless the
    // record is "what this operation actually did", it cannot be replayed correctly in the reverse
    // direction or in the same direction.
    //
    // **There are two levels of material to narrow by.** Only the local file system and Google
    // Drive (#2712) can hold the key for restoring (`captured`), but "which ones disappeared"
    // (`deleted`) is known even on a file system that does not support capture. Falling back to
    // everything when one cannot narrow by the key would make a partial failure on a cloud into a
    // record that says "everything was deleted".
    //
    // There are two kinds of key (#1434) — a path inside the shell's Recycle Bin and the set-aside
    // destination of the Virtual Trash. An item that has either one is "what can be restored", and
    // an item of the Virtual Trash is carried in `trash_paths` as an empty path (`subset` drops
    // it).
    let with_key = subset(&submitted, &submitted_names, |path| {
        captured
            .iter()
            .find(|(src, _)| src == path)
            .map(|(_, trash)| trash.clone())
            .or_else(|| {
                virtual_trash
                    .as_ref()
                    .is_some_and(|v| v.items.iter().any(|(src, _)| src == path))
                    .then(PathBuf::new)
            })
    });
    if !with_key.trash_paths.is_empty() || virtual_trash.is_some() {
        return OperationRecord::Delete {
            virtual_trash,
            fs,
            paths: with_key.paths,
            names: with_key.names,
            trash_paths: with_key.trash_paths,
        };
    }
    // There is no key (permanent deletion, a file system that does not support capture, or all
    // captures failed). Record only what can be identified, and if even that is unknown, fall back
    // to everything that was submitted — the lack of material does not mean "it did not disappear"
    // (#1757).
    let named = subset(&submitted, &submitted_names, |path| {
        deleted.contains(path).then(PathBuf::new)
    });
    let (paths, names) = if named.paths.is_empty() {
        (submitted, submitted_names)
    } else {
        (named.paths, named.names)
    };
    OperationRecord::Delete {
        virtual_trash: None,
        fs,
        paths,
        names,
        trash_paths: Vec::new(),
    }
}

/// The result of [`build_delete_record`] narrowing the submitted items. `trash_paths` is in the
/// same order and count as `paths`, and an item for which `pick` returns `None` is dropped from
/// all three.
struct DeleteSubset {
    paths: Vec<PathBuf>,
    names: Vec<String>,
    trash_paths: Vec<PathBuf>,
}

/// Narrows the submitted items to only those `pick` picked up. **The three columns are built in
/// the same single scan** — building them separately would leave one behind when the other is
/// fixed and make the lengths drift (#1727's "count the pairs").
fn subset(
    submitted: &[PathBuf],
    names: &[String],
    pick: impl Fn(&PathBuf) -> Option<PathBuf>,
) -> DeleteSubset {
    let mut out = DeleteSubset {
        paths: Vec::new(),
        names: Vec::new(),
        trash_paths: Vec::new(),
    };
    for (path, name) in submitted.iter().zip(names) {
        let Some(trash) = pick(path) else { continue };
        out.paths.push(path.clone());
        out.names.push(name.clone());
        if !trash.as_os_str().is_empty() {
            out.trash_paths.push(trash);
        }
    }
    out
}

/// Updates the record put back on the stack after a successful Redo (re-application) with the
/// `undo_info` captured by the rerun (#563).
///
/// A Delete's Redo (delete again) creates a **new `$R` path** inside the Recycle Bin, so if the
/// old `trash_paths` of the original record were kept, the next Undo would try to restore a path
/// that does not exist and fail. `trash_paths` is rebuilt from the paths inside the Recycle Bin
/// captured by the re-delete.
///
/// The Redo (recreate) of a new-file creation is also rebuilt for the same reason (#1079).
/// Resolution of a unique name moved to the job side, so if the user created a file of the same
/// name between Undo and Redo, what the recreation produces is `New File (2)` instead of
/// `New File`. With the old `created`, the next Undo would send **the user's file** to the
/// Recycle Bin.
///
/// A new folder (Dir) is settled by the same [`build_create_dir_record`] as forward (#2344).
///
/// A duplicate (Duplicate) is also settled by the same [`build_duplicate_record`] as forward
/// (#2487).
///
/// A move (Move) corrects the destination of an item that landed under a different name using the
/// results ([`rebuild_move_landings`]. #2496). A copy (Copy) is corrected the same way
/// ([`rebuild_copy_landings`]. #2514).
///
/// Everything else (templates …) has no change of destination, or carries no results to begin
/// with, so it is returned as it is. Pure logic that does not go through WindowState.
fn rebuild_redo_record(
    record: OperationRecord,
    undo_info: Option<TransferUndoInfo>,
) -> OperationRecord {
    match record {
        OperationRecord::Delete {
            fs,
            paths,
            names,
            trash_paths,
            virtual_trash,
        } => {
            // Without results (a route that carries no notification), keep the original record.
            // Rebuilding would empty `trash_paths` and miss an Undo target that is still alive
            // from the history (the same guard as `Create`).
            if undo_info.is_none() {
                return OperationRecord::Delete {
                    virtual_trash,
                    fs,
                    paths,
                    names,
                    trash_paths,
                };
            }
            build_delete_record(
                PendingDelete {
                    // The very existence of a `Delete` record is the proof that "the target file
                    // system is one" (#1757).
                    fs: Some(fs),
                    paths,
                    names,
                },
                undo_info,
            )
        }
        OperationRecord::Create {
            fs,
            created,
            name,
            kind: CreateKind::File { parent },
        } => {
            // Without results (a route that carries no notification), keep the original record. If
            // the rebuild failed and fell to `Opaque`, an Undo target that is still alive would be
            // dropped from the history.
            if undo_info.is_none() {
                return OperationRecord::Create {
                    fs,
                    created,
                    name,
                    kind: CreateKind::File { parent },
                };
            }
            build_create_file_record(
                PendingCreateFile {
                    fs,
                    parent,
                    base_name: name,
                },
                undo_info,
            )
        }
        // The redo of a rename can also end up under a different name by collision avoidance
        // (#2353). If the user created a file with the original new name after the Undo, what the
        // redo produces is `b (2).txt`, and with the old `new_path` the next Undo would rename
        // **the user's file** (the same reason as Create).
        record @ OperationRecord::Rename { .. } => build_rename_record(record, undo_info.as_ref()),
        // The redo of a new folder can also become `name (2)` by the shell's recreation in a place
        // that needs administrator rights (#2344. It goes through the same settlement as forward;
        // `name` stands for the folder name).
        record @ OperationRecord::Create {
            kind: CreateKind::Dir { .. },
            ..
        } => build_create_dir_record(record, undo_info.as_ref()),
        // The redo of a batch creation (#1365) skips levels that already exist, so the newly
        // created roots can differ from last time. If the user created `a` after the Undo, the
        // root of the redo of `a\x` is `a\x`, and with the old root `a` the next Undo would send
        // **the user's folder along with it** to the Recycle Bin. The roots are always rebuilt
        // from this time's results (no results = nothing was created = empty = cannot be undone).
        OperationRecord::CreateDirs {
            fs,
            parent,
            entries,
            ..
        } => {
            let (created_roots, entry_roots) =
                create_dirs_facts(&parent, &entries, undo_info.as_ref());
            OperationRecord::CreateDirs {
                created_roots,
                entry_roots,
                fs,
                parent,
                entries,
            }
        }
        // The redo of a batch file creation (#2678) also rebuilds the created items from this
        // time's results. The names are not renumbered, so they are normally as recorded, but if an
        // item that could not be recreated (the user created the same name after the Undo) stayed
        // in the record, the next Undo would send **the user's file** to the Recycle Bin. Without
        // results (a route that carries no notification), keep the original record.
        OperationRecord::CreateFiles {
            fs,
            parent,
            template,
            created,
        } => {
            let created = match &undo_info {
                Some(info) => created_files(Some(info)),
                None => created,
            };
            OperationRecord::CreateFiles {
                fs,
                parent,
                template,
                created,
            }
        }
        // The redo of a duplicate (#2487) also goes through the same settlement as forward
        // (`build_duplicate_record`). A local duplicate returns the finished item under the
        // temporary name when the rename from the temporary name fails, so with the recorded
        // `created` as it is, the next Undo would go and delete **a different item that later used
        // that name**. Without results or with empty results (a route that carries no
        // notification, or a contract violation), keep the original record (so an Undo target is
        // not missed).
        OperationRecord::Duplicate { fs, items } => {
            let pending = PendingDuplicate {
                fs: fs.clone(),
                items: items.iter().map(|i| i.item.clone()).collect(),
            };
            match undo_info.and_then(|info| build_duplicate_record(pending, Some(info))) {
                Some(rebuilt) => rebuilt,
                None => OperationRecord::Duplicate { fs, items },
            }
        }
        OperationRecord::BatchRename { fs, mut undo } => {
            if let Some(info) = &undo_info {
                // The redo is `old_path -> new_name` (`to_redo_plan`), so the old path of the
                // results is `old_path`.
                let actual = actual_index(info);
                for e in &mut undo.entries {
                    if let Some(actual) = actual.get(e.old_path.as_path()) {
                        e.new_name = name_of(actual, std::mem::take(&mut e.new_name));
                        e.new_path = (*actual).clone();
                    }
                }
            }
            OperationRecord::BatchRename { fs, undo }
        }
        // The redo of a link creates a new link, so the note (#2369) is replaced with that of the
        // recreated link. With the old note, the check at the next Undo would judge it "was
        // swapped" and not delete it. It goes through the same settlement as forward. Without
        // results or with empty results (a route that carries no notification), keep the original
        // record.
        OperationRecord::Link {
            fs,
            dest_dir,
            mode,
            items,
            overwritten,
        } => {
            let pending = PendingLink {
                fs: fs.clone(),
                dest_dir: dest_dir.clone(),
                mode,
            };
            match build_link_record(pending, undo_info) {
                // The names "created by overwriting" that the original record held are kept in
                // the record of the Redo too (#2380).
                Some(OperationRecord::Link {
                    fs,
                    dest_dir,
                    mode,
                    items,
                    overwritten: redone,
                }) => {
                    let mut merged = overwritten;
                    for name in redone {
                        if !merged.contains(&name) {
                            merged.push(name);
                        }
                    }
                    OperationRecord::Link {
                        fs,
                        dest_dir,
                        mode,
                        items,
                        overwritten: merged,
                    }
                }
                Some(other) => other,
                None => OperationRecord::Link {
                    fs,
                    dest_dir,
                    mode,
                    items,
                    overwritten,
                },
            }
        }
        record @ OperationRecord::Move { .. } => match &undo_info {
            Some(info) => rebuild_move_landings(record, info, false),
            None => record,
        },
        record @ OperationRecord::Copy { .. } => match &undo_info {
            Some(info) => rebuild_copy_landings(record, info),
            None => record,
        },
        other => other,
    }
}

/// Rebuilds, from the results, the destination of an item whose redo of a copy landed under a
/// different name (#2514).
///
/// If the user created a file of the same name at the destination after the Undo, the redo lands
/// as `a (2).txt` through collision avoidance ([Keep both] in the OS's confirmation, or KeepBoth
/// in unattended mode). If `dest` of the record stayed `a.txt`, the next Undo would send **the
/// user's `a.txt`** to the Recycle Bin.
///
/// The name of the forward placement (`placements.dest_names`; source key) is also aligned to the
/// landed name — so that the next redo does not aim at `a.txt` again and collide with the user's
/// file (the same reason as [`rebuild_move_landings`]). A difference only in letter case is
/// regarded as the same landing and left alone. An item that does not appear in the results (one
/// whose children were carried by descent, etc.) stays as recorded.
fn rebuild_copy_landings(record: OperationRecord, info: &TransferUndoInfo) -> OperationRecord {
    let OperationRecord::Copy {
        src_fs,
        dest_fs,
        dest_dir,
        mut items,
        mut placements,
        mut descendant_landings,
        src_names,
    } = record
    else {
        return record;
    };
    let actual = actual_index(info);
    for (src, dest) in &mut items {
        let Some(at) = actual.get(src.as_path()) else {
            continue;
        };
        // The landings of the descendants are also replaced with this time's (#2781). They are
        // replaced even for an item with the same landing — so that the next Redo does not try to
        // re-point from the old landings.
        match info.descendant_items.get(src) {
            Some(landed) => {
                descendant_landings.insert(src.clone(), landed.clone());
            }
            None => {
                descendant_landings.remove(src);
            }
        }
        if crate::infrastructure::path_identity::same_path(at, dest) {
            continue;
        }
        *dest = (*at).clone();
        if let Some(name) = path_name(&dest_fs, dest) {
            placements.dest_names.insert(src.clone(), name);
        }
    }
    OperationRecord::Copy {
        src_fs,
        dest_fs,
        dest_dir,
        items,
        placements,
        descendant_landings,
        src_names,
    }
}

/// Rebuilds a record whose Undo (revert) succeeded, using the results of the revert (#2353). It
/// is passed through before being stacked on the Redo stack.
///
/// The revert of a rename can also end up under a different name by collision avoidance — if the
/// user created a file with the original name after the rename, what the revert produces is
/// `a (2).txt`, and with the old `old_path` the next Redo would rename **the user's file**. The
/// results of the revert arrive as pairs of `(new_path, where it actually returned to)`.
/// The revert of a move (#2496) likewise corrects the source using the results `(dest, where it
/// actually returned to)`.
///
/// Anything other than a rename or a move, and a revert without results (on a file system that
/// does not return the actual destination), is returned as it is.
fn rebuild_undone_record(
    record: OperationRecord,
    undo_info: Option<&TransferUndoInfo>,
) -> OperationRecord {
    let Some(info) = undo_info else {
        return record;
    };
    match record {
        OperationRecord::Rename {
            fs,
            old_path,
            old_name,
            new_path,
            new_name,
        } => {
            let (old_path, old_name) = match actual_index(info).get(new_path.as_path()) {
                Some(actual) => ((*actual).clone(), name_of(actual, old_name)),
                None => (old_path, old_name),
            };
            OperationRecord::Rename {
                fs,
                old_path,
                old_name,
                new_path,
                new_name,
            }
        }
        OperationRecord::BatchRename { fs, mut undo } => {
            // The revert is `new_path -> old_name` (`to_undo_plan`), so the old path of the results
            // is `new_path`.
            let actual = actual_index(info);
            for e in &mut undo.entries {
                if let Some(actual) = actual.get(e.new_path.as_path()) {
                    e.old_name = name_of(actual, std::mem::take(&mut e.old_name));
                    e.old_path = (*actual).clone();
                }
            }
            OperationRecord::BatchRename { fs, undo }
        }
        // The revert of a move can also land under a different name by collision avoidance
        // ([Keep both] in the OS's confirmation) (#2496). If the user created an item with the
        // original name at the restore destination, the entity that came back is `a (2).txt`, and
        // with the old `src` the next Redo would move **the user's `a.txt`**. The source is
        // corrected to the actual landing.
        record @ OperationRecord::Move { .. } => rebuild_move_landings(record, info, true),
        other => other,
    }
}

/// Rebuilds, from the results, the items whose revert (`undo = true`) / redo of a move landed
/// under a different name (#2496).
///
/// If the user created an item of the same name at the restore destination / destination, the
/// landing where [Keep both] was chosen in the OS's confirmation becomes `a (2).txt`. If the
/// record stayed at the old path, the next operation would move **the user's `a.txt`**.
///
/// The rebuilt record speaks of **where the real entity is**: the arrival side of `items` (`src`
/// for a revert, `dest` for a redo) is corrected to the landing, and the names of the placements
/// are aligned so that "a redo arrives exactly at `dest`, and a revert arrives exactly at `src`".
/// If only one side were corrected, the next revert / redo would aim at the original name again
/// and collide with the user's item (and choosing [Replace] there would lose the user's item).
///
/// The re-keying of the placements **takes out all items first and then puts them back**.
/// Re-keying one at a time would, when the landing of one item (`a (2).txt`) equals the current
/// key of another item in the same record, let the later take-out steal the value put in first
/// and swap the names.
///
/// The notes of the access rights (the key is the source) are also re-pointed to the landing of
/// the revert. The write-back is matched by the landing's path, so it does not match unless it is
/// the same path as the `src` that the next revert arrives at.
///
/// The name is derived **only from the side whose path speaks the real name**
/// ([`path_name`]). On the cloud side only the landing's ID changes and the name does not, so an
/// ID is not put into the placements as a name.
///
/// A difference only in letter case (the record has `c:\work\a.txt` as the user opened it, and
/// the shell returns the real entity's spelling `C:\Work\a.txt`) is regarded as the same landing
/// and left alone (#2507. The same view as [`rebuild_copy_landings`]). Treating it as a different
/// name would rewrite only the record to the real entity's spelling, drift from the tag keys, and
/// run an unneeded re-keying of the placements every time. The same comparison is also applied to
/// the boundary path of a cloud (whose last component is an ID that distinguishes letter case),
/// but a newly numbered ID differing from the old ID only in letter case practically never
/// happens, so they are not separated.
fn rebuild_move_landings(
    record: OperationRecord,
    info: &TransferUndoInfo,
    undo: bool,
) -> OperationRecord {
    let OperationRecord::Move {
        src_fs,
        dest_fs,
        dest_dir,
        mut items,
        src_parent,
        mut placements,
        mut undo_placements,
        mut acl_snapshots,
        verify,
        mut src_names,
        removed_dirs,
    } = record
    else {
        return record;
    };
    let actual = actual_index(info);
    // (item number, the arrival side in the record, the actual landing)
    let landed: Vec<(usize, PathBuf, PathBuf)> = items
        .iter()
        .enumerate()
        .filter_map(|(i, (src, dest))| {
            let (sent, arrived) = if undo { (dest, src) } else { (src, dest) };
            let at = actual.get(sent.as_path())?;
            (!crate::infrastructure::path_identity::same_path(at, arrived))
                .then(|| (i, arrived.clone(), (*at).clone()))
        })
        .collect();
    let renames: Vec<(PathBuf, PathBuf)> = landed
        .iter()
        .map(|(_, from, to)| (from.clone(), to.clone()))
        .collect();
    // Re-key the placement that has the arrival side as its key (for a revert, the forward one =
    // the source key; for a redo, the restore destination = the destination key).
    let keyed = if undo {
        &mut placements
    } else {
        &mut undo_placements
    };
    rekey_all(&mut keyed.rel_dirs, &renames);
    rekey_all(&mut keyed.dest_names, &renames);
    if undo {
        // The display name at the source (#2789; source key) is also re-pointed to the landing of
        // the revert. The name values are not corrected — on the local side, which speaks the real
        // name, the display takes the name from the path (`path_name`), and on the cloud side only
        // the landing's ID changes and the name does not.
        rekey_all(&mut src_names, &renames);
        for snapshot in &mut acl_snapshots {
            if let Some((_, to)) = renames.iter().find(|(from, _)| *from == snapshot.path) {
                snapshot.path = to.clone();
            }
        }
    }
    for (i, before, at) in landed {
        if undo {
            items[i].0 = at;
        } else {
            items[i].1 = at;
        }
        let (src, dest) = &items[i];
        let src_name = |p: &Path| path_name(&src_fs, p);
        let dest_name = |p: &Path| path_name(&dest_fs, p);
        // The operation that starts from the arrival side (a redo after a revert, the next revert
        // after a redo) is made to arrive under the name recorded on the opposite side. If the
        // opposite side's name cannot be derived, the placement that was re-pointed from; if that
        // is also missing, the name before arrival (the name the user originally gave).
        // The operation heading to the arrival side is made to arrive under the landed name (left
        // alone if it cannot be derived).
        if undo {
            let forward = dest_name(dest)
                .or_else(|| placements.dest_names.get(src).cloned())
                .or_else(|| src_name(&before));
            if let Some(name) = forward {
                placements.dest_names.insert(src.clone(), name);
            }
            if let Some(name) = src_name(src) {
                undo_placements.dest_names.insert(dest.clone(), name);
            }
        } else {
            let back = src_name(src)
                .or_else(|| undo_placements.dest_names.get(dest).cloned())
                .or_else(|| dest_name(&before));
            if let Some(name) = back {
                undo_placements.dest_names.insert(dest.clone(), name);
            }
            if let Some(name) = dest_name(dest) {
                placements.dest_names.insert(src.clone(), name);
            }
        }
    }
    OperationRecord::Move {
        src_fs,
        dest_fs,
        dest_dir,
        items,
        src_parent,
        placements,
        undo_placements,
        acl_snapshots,
        verify,
        src_names,
        removed_dirs,
    }
}

/// The behavior handed to a Move's Redo (#2621). On top of the forward behavior (the access rights
/// resolved from the settings, unattended mode, etc., #1448 / #1583), **only the check takes the
/// effective value of the original move** (`verify` of the record).
///
/// If it were re-resolved from the settings, the verification applied only that one time in the
/// destination input dialog would be lost, and redoing the same move would delete the source
/// without a check (PR#2623 review P2).
fn redo_move_behavior(
    policy: &super::file_operation_controller::TransferPolicy,
    record_verify: bool,
) -> crate::application::job_manager::TransferBehavior {
    crate::application::job_manager::TransferBehavior {
        verify: record_verify,
        ..policy.behavior(policy.move_acl.clone(), true)
    }
}

/// Returns the last component of `path` only when it may be used as the **name** of that item
/// (#2496).
///
/// It can be used as a name only on a local file system, where the last component of the boundary
/// path speaks the real name. The last component of the boundary path of Google Drive / Box is an
/// ID, and a URL-type cloud is already percent-encoded (#2033). Putting that into the
/// placement's `dest_name` would make the transfer (`copy_one_item`) prefer it over the real name
/// (`item.name`), and the name of the file that came back would turn into the ID. On a cloud,
/// even without a collision, the ID changes at every redo and the landing drifts from the record,
/// so this route is always passed through.
fn path_name(fs: &Arc<dyn FileSystem>, path: &Path) -> Option<String> {
    fs.as_shell_actionable()?;
    path.file_name().map(|n| n.to_string_lossy().into_owned())
}

/// Re-keys the keys of `map` according to `renames` (old key → new key) (#2496). **It takes out
/// everything first and then puts it back** — one at a time, the values would be fought over when
/// a new key equals the old key of another item.
fn rekey_all<V>(map: &mut HashMap<PathBuf, V>, renames: &[(PathBuf, PathBuf)]) {
    let taken: Vec<(PathBuf, V)> = renames
        .iter()
        .filter_map(|(from, to)| map.remove(from).map(|v| (to.clone(), v)))
        .collect();
    map.extend(taken);
}

/// The tag re-pointing that should **actually be applied** on the completion of an Undo
/// (`undo = true`) / Redo (#2353).
///
/// The recorded `tag_changes` are built with the planned landings. If the revert / redo of a
/// rename landed under a different name by collision avoidance, the landing-side key of that item
/// is corrected to the real name ([`tag_follow::retarget_landings`]. For a move,
/// [`tag_follow::retarget_move_landings`], #2499. For the redo of a copy,
/// [`tag_follow::retarget_copy_landings`], #2514). Both the changes to apply (`follow_tags`) and
/// the changes to stack again (`apply_completion`) pass through here — if only one were fixed, the
/// next Undo / Redo would move the key on the side that was not fixed.
///
/// **The redo of a move does not drop the assignments of the source folders that disappeared**
/// (#2784). The `Forgotten` carried by the record of a move covers only the folders that the
/// cleanup of the forward run (#2029) removed. A redo just carries the already expanded file list
/// again and does no cleanup, so the folders that the revert recreated remain after the redo —
/// dropping them would make only the tags disappear while the entity exists. The count and order
/// are kept (the spans `tag_spans` point to contiguous ranges of the change list), so instead of
/// removing them they are replaced with a change whose assignment is empty (applying it changes
/// nothing). The decision is by kind only and does not look at the origin — if a `Forgotten` is
/// ever stacked into the record of a move for another reason, review this too.
fn history_tag_changes(
    entry: &HistoryEntry,
    undo: bool,
    undo_info: Option<&TransferUndoInfo>,
) -> Vec<TagKeyChange> {
    let changes = retargeted_history_tag_changes(entry, undo, undo_info);
    if undo || !matches!(entry.record, OperationRecord::Move { .. }) {
        return changes;
    }
    changes
        .into_iter()
        .map(|c| match c {
            TagKeyChange::Forgotten { key, .. } => TagKeyChange::Forgotten {
                key,
                tags: Vec::new(),
            },
            other => other,
        })
        .collect()
}

/// The landing re-pointing of [`history_tag_changes`].
fn retargeted_history_tag_changes(
    entry: &HistoryEntry,
    undo: bool,
    undo_info: Option<&TransferUndoInfo>,
) -> Vec<TagKeyChange> {
    let Some(info) = undo_info else {
        return entry.tag_changes.clone();
    };
    // The landing of the redo of a duplicate can also differ from the record (#2487. The finished
    // item is returned under the temporary name). The mapped tags are applied to the actual
    // landing — as recorded, the tags would go to a different item that later used that name.
    if !undo && let OperationRecord::Duplicate { items, .. } = &entry.record {
        return retarget_duplicate_landings(&entry.tag_changes, items, info);
    }
    let actual = actual_index(info);
    // The revert / redo of a move also lands under a different name when [Keep both] is chosen in
    // the OS's collision confirmation (#2499). The parent changes, so the re-pointing for renames
    // cannot be used. A revert sends `dest` and arrives at `src`, and a redo sends `src` and
    // arrives at `dest` (`submit_reverse` / `submit_forward`).
    if let OperationRecord::Move {
        items,
        removed_dirs,
        ..
    } = &entry.record
    {
        let mut landings: Vec<tag_follow::MoveLanding> = items
            .iter()
            .filter_map(|(src, dest)| {
                let (sent, planned) = if undo { (dest, src) } else { (src, dest) };
                let at = actual.get(sent.as_path())?;
                // A difference only in letter case is the same landing (the same view as
                // `rebuild_move_landings`. #2507).
                (!crate::infrastructure::path_identity::same_path(at, planned)).then(|| {
                    tag_follow::MoveLanding {
                        planned: planned.clone(),
                        actual: (*at).clone(),
                    }
                })
            })
            .collect();
        // Descendants restored to a flat-ID cloud (#2531) or MEGA (#2764) are recreated and their
        // IDs / handles change. Re-pointing the top does not fix that, so the landings of the
        // descendants that the job noted are added.
        landings.extend(tag_follow::descendant_flat_landings(
            &entry.tag_changes,
            info.descendant_items.values().flatten(),
            !undo,
        ));
        let changes = tag_follow::retarget_move_landings(&entry.tag_changes, &landings, !undo);
        if !undo {
            return changes;
        }
        // The folders removed by the cleanup of the forward run (#2784). Re-point the restore
        // destination of the dropped tags to where the return transfer recreated them under
        // `src_parent` at the same hierarchy (`ensured_dirs`) — on an ID-type file system,
        // recreating changes the ID (PR#2793 review P2).
        let folders: Vec<tag_follow::MoveLanding> = removed_dirs
            .iter()
            .filter_map(|d| {
                let actual = info.ensured_dirs.get(&d.rel_dir)?;
                (actual != &d.path).then(|| tag_follow::MoveLanding {
                    planned: d.path.clone(),
                    actual: actual.clone(),
                })
            })
            .collect();
        return tag_follow::retarget_removed_folders(&changes, &folders);
    }
    // The redo of a copy also lands under a different name by collision avoidance (#2514). The
    // mapped tags are applied to the actual landing — as recorded, the tags would go to the
    // user's same-named file sitting at the planned destination. A redo sends `src` and arrives
    // at `dest`. A revert (sending the destination to the Recycle Bin) creates no landing.
    if !undo
        && let OperationRecord::Copy {
            items,
            descendant_landings,
            ..
        } = &entry.record
    {
        let mut landings: Vec<tag_follow::MoveLanding> = items
            .iter()
            .filter_map(|(src, dest)| {
                let at = actual.get(src.as_path())?;
                // A difference only in letter case is the same landing (the same view as
                // `rebuild_copy_landings`; a move does the same).
                (!crate::infrastructure::path_identity::same_path(at, dest)).then(|| {
                    tag_follow::MoveLanding {
                        planned: dest.clone(),
                        actual: (*at).clone(),
                    }
                })
            })
            .collect();
        // Descendants recreated in MEGA (#2781). `Copied` has no key for the departure side, so
        // the previous landing noted by the record and this time's landing are matched by the
        // child's source to make a landing per child.
        landings.extend(tag_follow::relanded_copy_descendants(
            descendant_landings,
            &info.descendant_items,
        ));
        return tag_follow::retarget_copy_landings(&entry.tag_changes, &landings);
    }
    let landing = |from: &Path, depart_name: &str, planned: &str| {
        let actual = actual
            .get(from)?
            .file_name()?
            .to_string_lossy()
            .into_owned();
        Some(tag_follow::LandingRename {
            depart_name: depart_name.to_string(),
            planned: planned.to_string(),
            actual,
        })
    };
    // A revert is `new_path -> old_name`, and a redo is `old_path -> new_name` (`to_undo_plan` /
    // `to_redo_plan`).
    let renames: Vec<tag_follow::LandingRename> = match &entry.record {
        OperationRecord::Rename {
            old_path,
            old_name,
            new_path,
            new_name,
            ..
        } => if undo {
            landing(new_path, new_name, old_name)
        } else {
            landing(old_path, old_name, new_name)
        }
        .into_iter()
        .collect(),
        OperationRecord::BatchRename { undo: batch, .. } => batch
            .entries
            .iter()
            .filter_map(|e| {
                if undo {
                    landing(&e.new_path, &e.new_name, &e.old_name)
                } else {
                    landing(&e.old_path, &e.old_name, &e.new_name)
                }
            })
            .collect(),
        _ => return entry.tag_changes.clone(),
    };
    tag_follow::retarget_landings(&entry.tag_changes, &renames, !undo)
}

/// The identity key of the created item `created` of one duplicate (the top of the tag
/// assignment). `None` if it cannot be derived (a flat-ID cloud, etc.) — in that case the tags
/// were not mapped in the forward run either (`TagFollowPlan::Duplicate` builds the destination
/// key with the same function).
fn duplicate_top_key(item: &DuplicateRecordItem, created: &Path) -> Option<String> {
    crate::application::navigator::transferred_identity_key(&item.item.dest_dir, &[], created)
}

/// For the items of a duplicate whose created item `created` in the record differs from the
/// created item in the results, `(planned top key, actual top key)` (#2487). Items that do not
/// appear in the results, items with the same landing, and items whose key cannot be derived are
/// not included.
fn duplicate_landing_tops(
    items: &[DuplicateRecordItem],
    info: &TransferUndoInfo,
) -> Vec<(String, String)> {
    let actuals = duplicate_actuals(items.iter().map(|i| &i.item), &info.items);
    items
        .iter()
        .zip(actuals)
        .filter_map(|(i, actual)| {
            let actual = actual?;
            if *actual == i.created {
                return None;
            }
            Some((
                duplicate_top_key(i, &i.created)?,
                duplicate_top_key(i, actual)?,
            ))
        })
        .collect()
}

/// Corrects the destination key of the tags mapped by the redo of a duplicate to the actual
/// landing, only for the items whose landing differed from the record (#2487). The mapping change
/// (`Copied`) and its cancellation (`Forgotten`) are the targets, and a duplicate does not make a
/// re-pointing (`Moved`).
fn retarget_duplicate_landings(
    changes: &[TagKeyChange],
    items: &[DuplicateRecordItem],
    info: &TransferUndoInfo,
) -> Vec<TagKeyChange> {
    let tops = duplicate_landing_tops(items, info);
    if tops.is_empty() {
        return changes.to_vec();
    }
    let rebase = |key: &String| {
        tops.iter()
            .find_map(|(planned, actual)| {
                crate::application::navigator::rebase_identity_key(key, planned, actual)
            })
            .unwrap_or_else(|| key.clone())
    };
    changes
        .iter()
        .map(|c| match c {
            TagKeyChange::Copied { to, tags } => TagKeyChange::Copied {
                to: rebase(to),
                tags: tags.clone(),
            },
            TagKeyChange::Forgotten { key, tags } => TagKeyChange::Forgotten {
                key: rebase(key),
                tags: tags.clone(),
            },
            moved @ TagKeyChange::Moved { .. } => moved.clone(),
        })
        .collect()
}

/// An index that looks up the `(old path, new path)` pairs of the results by old path. A linear
/// search of the results per item in a batch rename would cost items × results (the same type as
/// #2042), so it is built once and then looked up.
fn actual_index(info: &TransferUndoInfo) -> HashMap<&Path, &PathBuf> {
    info.items
        .iter()
        .map(|(old, new)| (old.as_path(), new))
        .collect()
}

/// How the completion of an Undo / Redo moves the record of the history (#2358). The result of
/// [`split_history_outcome`].
enum HistoryOutcome {
    /// The real entity did not move. The record is put back on the original stack as it is.
    Unchanged,
    /// The whole record moved (success, or even on failure all items were done).
    Whole,
    /// Only part of the record moved (the Undo / Redo of a batch rename, the Undo of a link, the
    /// Undo / Redo of a duplicate, the Undo of a batch creation and of a shortcut, the Undo / Redo
    /// of a move and of a copy, the Undo / Redo of a batch attribute / timestamp change). `done`
    /// goes to the stack on the other side, and `rest` to the original stack.
    Partial {
        done: Box<HistoryEntry>,
        rest: Box<HistoryEntry>,
    },
    /// The whole record moved, but the record itself was rewritten with the results (`done` goes
    /// to the stack on the other side. Nothing is left on the original stack). When the redo of a
    /// copy descended into a colliding folder and expanded into the children that carried the items
    /// (#2521. [`split_copy`]). Replacing it with a `Partial` that stacks an empty `rest` would
    /// leave a record that carries nothing in Redo, and the next `Y` would consume one step.
    Rewritten { done: Box<HistoryEntry> },
    /// Some items of the record are certainly gone, and are discarded without being put in either
    /// record (#2712. [`split_trash_restore_undo`]). `done` goes to the stack on the other side,
    /// and `rest` to the original stack. If both are `None` the whole record disappears. If it
    /// were kept, the same record would stay at the top and `Z` could not reach older history.
    Reduced {
        done: Option<Box<HistoryEntry>>,
        rest: Option<Box<HistoryEntry>>,
    },
}

/// Classifies the completion of an Undo (`undo = true`) / Redo by how it moves the record
/// (#2358).
///
/// A success means the whole record moved (`Whole`). However, a move is split even on success if
/// an item that was [Skip]ped remains (#2502. A success where the source remained is `Whole`). A
/// success whose results are finer than the items of the record is also split, a folder that was
/// descended into is expanded into the children that were carried, and an item that landed on an
/// existing one is removed from the record (#2527). The redo of a copy is likewise split even on
/// success (#2514. A success whose results are finer than the items of the record is also split,
/// a folder that was descended into is expanded into the children that were carried, and an item
/// that landed on an existing one is removed from the record. #2521).
///
/// On failure, for example `BatchRename` can tell **done / not done per item** from the results
/// (`TransferUndoInfo::items`). Symmetrically to the forward batch rename stacking a partial
/// success as one batch of the results (`build_batch_rename_record`), only what actually moved is
/// moved to the stack on the other side, and the rest is left on the original stack. Putting the
/// whole back on the original would make the items that could not be restored be discarded along
/// with the record by the pre-submission check of the next Undo (`targets_present`) and never be
/// restorable, and the items that were restored could not be redone.
///
/// The decision of "done" takes the same view as `rebuild_undone_record` /
/// `rebuild_redo_record`: whether the old-path side of the results has `new_path` for an Undo (a
/// revert is `new_path -> old_name`) or `old_path` for a Redo. 0 items is `Unchanged`, and all
/// items is `Whole` (a cancel raised after the last item, etc. Treated the same as a success).
///
/// The Undo of a link creation is also split likewise if it left items that could not be checked
/// ([`split_link_undo`]. #2369). The Redo of a duplicate and of a copy also splits the items that
/// could be recreated from those that could not ([`split_duplicate`]. #2487 / [`split_copy`].
/// #2513). The decision of "done" is the left of the results (the source handed to the redo).
/// An Undo that sends created items to the Recycle Bin (duplicate, batch creation, shortcut, copy)
/// splits the items that could be sent from those that remained ([`split_duplicate`] /
/// [`split_create_dirs_undo`] / [`split_shortcut_undo`]. #2492 / [`split_copy`]. #2495). The
/// decision of "done" is the `deleted_paths` of the delete job.
/// The Undo / Redo of a move also splits the items that could be carried from the rest
/// ([`split_move`]. #2496). A move is split **even on success** — an item that was [Skip]ped in
/// the shell's confirmation returns as a success and is not in the results (#2502).
/// The Undo / Redo of a batch attribute / timestamp change also splits the items that could be
/// applied from the rest ([`split_bulk_change`]. #2675). The decision of "done" is the left of
/// the results (the paths that could be applied).
///
/// The tag changes of a batch rename, move and copy are sorted by the per-item spans `tag_spans`
/// ([`partition_tag_changes`]. The redo of a move and of a copy is cut by [`item_tag_slices`], and
/// the part of an item that was descended into and expanded is split per child that was carried).
///
/// `apply_completion` (the stack) and `follow_tags` (applying the tags) decide with the same
/// function — if only one did, the stack and the tags would drift apart (the same reason as
/// `history_tag_changes`).
fn split_history_outcome(
    entry: &HistoryEntry,
    undo: bool,
    success: bool,
    info: Option<&TransferUndoInfo>,
) -> HistoryOutcome {
    // The return transfer and the redo of a move, in either direction, split the items that could
    // be carried from the rest (failure #2496).
    // **It splits even on success** (#2502) — an item that was [Skip]ped in the shell's
    // confirmation returns as a success and is not in the results. Moving the whole on success
    // alone would make the pre-submission check of the next operation fail on the items that were
    // skipped and remained in the original place, and the whole record would be discarded.
    // However, a success where the source remained (exported after conversion, etc.) moves the
    // whole as before — `split_move` returns `Unchanged` without splitting, so a successful undo
    // would stay on the original stack.
    // A success whose results are finer than the items of the record (the redo in unattended mode
    // descended into a colliding folder and carried the children, etc.) is also split (#2527).
    // `split_move` expands the record into the children that were carried — moving the whole would
    // let the next `Z` restore the destination of the record (the user's existing folder) together
    // with its contents. Items the shell silently merged (`overwritten`) are also removed from the
    // record on the other side.
    if let (OperationRecord::Move { .. }, Some(info)) = (&entry.record, info)
        && !(success && info.move_source_retained)
    {
        return split_move(entry, undo, success, info);
    }
    // The redo of a copy is also split **even on success** (#2514) — an item that was [Skip]ped in
    // the overwrite confirmation returns as a success and is not in the results. Moving the whole
    // to the Undo side would leave the destination of the skipped item (the user's same-named
    // file) among the Undo targets, and the next `Z` would send it to the Recycle Bin. A success
    // whose results are finer than the items of the record (unattended mode descended into a
    // colliding folder) is also split — a top-level file skipped in the same job may be mixed in.
    // A folder that was descended into is expanded into the children that were carried, and an
    // item that landed on an existing one (merge / overwrite) is removed from the record
    // (`split_copy_redo`. #2521). Moving the whole would let the next `Z` send the destination of
    // the record = the user's existing folder to the Recycle Bin together with its contents.
    if let (false, true, OperationRecord::Copy { .. }, Some(info)) =
        (undo, success, &entry.record, info)
    {
        return split_copy(entry, false, info);
    }
    // The restore from the Virtual Trash (#1434) is also split **even on success** — an item that
    // was [Skip]ped in a collision of the return transfer returns as a success and remains at the
    // set-aside destination. Moving the whole to the Redo side would leave the remaining items
    // undoable from no record, and the redo would go and delete items that are not in their
    // original place.
    if let (
        true,
        OperationRecord::Delete {
            virtual_trash: Some(_),
            ..
        },
        Some(info),
    ) = (undo, &entry.record, info)
    {
        return split_virtual_delete_undo(entry, info);
    }
    // The Undo of a Delete that restores from the server-side bin (Google Drive, #2712) is also
    // split **even on success** — on success everything is restored and it becomes `Whole`. On
    // failure, what could be restored is moved to Redo, and what is not in the bin either is
    // removed from the record (so the history is not blocked). A Delete of the shell's Recycle Bin
    // (local) is out of scope.
    if let (
        true,
        OperationRecord::Delete {
            virtual_trash: None,
            fs,
            ..
        },
        Some(info),
    ) = (undo, &entry.record, info)
        && fs.as_shell_actionable().is_none()
    {
        return split_trash_restore_undo(entry, info);
    }
    // Its Redo (sending to the bin again, #2712) is also split. Unlike the shell's Recycle Bin, an
    // item sent again by a Redo can be restored by the next `Z` — putting the whole back on the
    // Redo side would leave the items that could be sent in no record, and the immediately
    // following `Z` would undo an unrelated earlier operation.
    if let (
        false,
        OperationRecord::Delete {
            virtual_trash: None,
            fs,
            ..
        },
        Some(info),
    ) = (undo, &entry.record, info)
        && fs.as_shell_actionable().is_none()
        && restores_deleted_items(fs)
    {
        return split_trash_delete_redo(entry, info);
    }
    // The Undo / Redo of an image rotation (#2016) is also split **even on success** — items that
    // could not be rotated losslessly (`NeedsReencode`) and unsupported formats (`Unsupported`)
    // are not counted as failures, so the job returns a success even when there are items that
    // were not rotated because the file changed externally. Moving the whole to the other side
    // would put the items that were not rotated in the "rotated" record, and the next Redo / Undo
    // would produce an orientation different from the original. "Done" is the `(p, p)` of the
    // results.
    if let (OperationRecord::RotateImages { .. }, Some(info)) = (&entry.record, info) {
        return split_bulk_change(entry, info);
    }
    if success {
        return HistoryOutcome::Whole;
    }
    // The Undo / Redo of a batch attribute / timestamp change (#2675). The job skips the items
    // that failed and continues (#2668 / #2672), and puts the paths that could be applied into
    // the `(p, p)` of the results whether it succeeded or not — the same shape as the forward run
    // narrowing to the applied part with `build_bulk_change_record` and stacking it. The paths come
    // back as submitted in either direction, so the decision of "done" is whether the item's path
    // is on the left of the results. Putting the whole back on the original would leave the items
    // that moved in no record, and the next `Z` would undo the operation one before.
    if let Some(info) = info
        && let OperationRecord::SetAttributes { .. } | OperationRecord::UpdateTimestamps { .. } =
            &entry.record
    {
        return split_bulk_change(entry, info);
    }
    if let (true, Some(info)) = (undo, info) {
        match &entry.record {
            OperationRecord::Link { .. } => return split_link_undo(entry, info),
            // The Undo that sends created items to the Recycle Bin (#2492). The delete job puts the
            // items that disappeared into `deleted_paths` (as the paths that were handed over) even
            // when it fails, so they are split into what could be sent and the rest.
            OperationRecord::Duplicate { items, .. } => {
                let trashed = trashed_set(info);
                let done = items
                    .iter()
                    .map(|i| trashed.contains(i.created.as_path()))
                    .collect();
                return split_duplicate(entry, done);
            }
            OperationRecord::CreateDirs { .. } => return split_create_dirs_undo(entry, info),
            OperationRecord::CreateFiles { .. } => {
                let trashed = trashed_set(info);
                return split_create_files(entry, |p| trashed.contains(p));
            }
            OperationRecord::Shortcut { .. } => return split_shortcut_undo(entry, info),
            OperationRecord::Copy { .. } => return split_copy(entry, true, info),
            _ => {}
        }
    }
    // Even if the redo of a batch creation (#1365) fails for some items, if there are roots that
    // could be created the whole record is moved to the Undo side (`rebuild_redo_record` rebuilds
    // the roots from the results). Putting it back on the original stack would leave the created
    // folders in no record and impossible to undo (the same treatment as the forward batch
    // creation stacking a partial success).
    if let (false, Some(info)) = (undo, info)
        && let OperationRecord::CreateDirs { .. } = &entry.record
        && !info.items.is_empty()
    {
        return HistoryOutcome::Whole;
    }
    // Even if the redo of a creation from a template (#884) fails, if it left a half-created item
    // that it could not delete, the record is moved to the Undo side (the same treatment as the
    // forward `left_template_behind`). Putting it back on the Redo side would leave the remaining
    // created item in no record, and the next Redo would keep failing on the same name.
    if !undo && left_template_behind(&entry.record, info) {
        return HistoryOutcome::Whole;
    }
    // The redo of a batch file creation (#2678) also splits the created items that could be
    // recreated to the Undo side and the rest to the Redo side (what could be recreated appears in
    // the results).
    if let (false, Some(info)) = (undo, info)
        && let OperationRecord::CreateFiles { .. } = &entry.record
    {
        let made: std::collections::HashSet<&Path> =
            info.items.iter().map(|(_, c)| c.as_path()).collect();
        return split_create_files(entry, |p| made.contains(p));
    }
    if let (false, Some(info)) = (undo, info)
        && let OperationRecord::Duplicate { items, .. } = &entry.record
    {
        // An item that could be recreated has its `source` appear in the results (the same view as
        // [`build_duplicate_record`]). In a numbered series (#2677) the same `source` repeats, so
        // they are paired in order of appearance ([`duplicate_actuals`]).
        let done = duplicate_actuals(items.iter().map(|i| &i.item), &info.items)
            .into_iter()
            .map(|actual| actual.is_some())
            .collect();
        return split_duplicate(entry, done);
    }
    // The redo of a copy (#2513) also splits the destinations that could be recreated to the Undo
    // side and the rest to the Redo side. Putting the whole back on the Redo side would leave the
    // recreated destinations in no record, and they could not be undone.
    if let (false, Some(info)) = (undo, info)
        && let OperationRecord::Copy { .. } = &entry.record
    {
        return split_copy(entry, false, info);
    }
    let (OperationRecord::BatchRename { fs, undo: batch }, Some(info)) = (&entry.record, info)
    else {
        return HistoryOutcome::Unchanged;
    };
    let actual = actual_index(info);
    let is_done: Vec<bool> = batch
        .entries
        .iter()
        .map(|e| {
            let from = if undo { &e.new_path } else { &e.old_path };
            actual.contains_key(from.as_path())
        })
        .collect();
    if let Some(outcome) = whole_or_unchanged(&is_done) {
        return outcome;
    }
    let (done_entries, rest_entries) = partition_by(&batch.entries, &is_done);
    let (done_tags, rest_tags) = partition_tag_changes(entry, &is_done);
    let part = |entries, (tag_changes, tag_spans)| HistoryEntry {
        meta: entry.meta,
        record: OperationRecord::BatchRename {
            fs: fs.clone(),
            undo: BatchRenameUndo { entries },
        },
        tag_changes,
        tag_spans,
    };
    HistoryOutcome::Partial {
        done: Box::new(part(done_entries, done_tags)),
        rest: Box::new(part(rest_entries, rest_tags)),
    }
}

/// When the Undo / Redo of a batch attribute / timestamp change fails, splits the items that could
/// be applied from the rest (#2675). The decision of "done" is whether the item's path is on the
/// left of the results (the paths that could be applied; `write_applied_subset`). 0 items is
/// `Unchanged`, and all items is `Whole`. The record of a bulk change holds no tag changes, but
/// the handling of the spans is left to [`partition_tag_changes`], the same as for other records.
fn split_bulk_change(entry: &HistoryEntry, info: &TransferUndoInfo) -> HistoryOutcome {
    let applied: std::collections::HashSet<&Path> =
        info.items.iter().map(|(p, _)| p.as_path()).collect();
    let is_done: Vec<bool> = match &entry.record {
        OperationRecord::SetAttributes { items, .. } => items
            .iter()
            .map(|i| applied.contains(i.path.as_path()))
            .collect(),
        OperationRecord::UpdateTimestamps { items, .. } => items
            .iter()
            .map(|i| applied.contains(i.path.as_path()))
            .collect(),
        OperationRecord::RotateImages { items, .. } => items
            .iter()
            .map(|p| applied.contains(p.as_path()))
            .collect(),
        _ => return HistoryOutcome::Unchanged,
    };
    if let Some(outcome) = whole_or_unchanged(&is_done) {
        return outcome;
    }
    let (done_record, rest_record) = match &entry.record {
        OperationRecord::SetAttributes { fs, items } => {
            let (done, rest) = partition_by(items, &is_done);
            let part = |items| OperationRecord::SetAttributes {
                fs: fs.clone(),
                items,
            };
            (part(done), part(rest))
        }
        OperationRecord::UpdateTimestamps { fs, items } => {
            let (done, rest) = partition_by(items, &is_done);
            let part = |items| OperationRecord::UpdateTimestamps {
                fs: fs.clone(),
                items,
            };
            (part(done), part(rest))
        }
        OperationRecord::RotateImages { fs, items, turn } => {
            let (done, rest) = partition_by(items, &is_done);
            let part = |items| OperationRecord::RotateImages {
                fs: fs.clone(),
                items,
                turn: *turn,
            };
            (part(done), part(rest))
        }
        _ => return HistoryOutcome::Unchanged,
    };
    let (done_tags, rest_tags) = partition_tag_changes(entry, &is_done);
    let part = |record, (tag_changes, tag_spans)| HistoryEntry {
        meta: entry.meta,
        record,
        tag_changes,
        tag_spans,
    };
    HistoryOutcome::Partial {
        done: Box::new(part(done_record, done_tags)),
        rest: Box::new(part(rest_record, rest_tags)),
    }
}

/// From the per-item done / not done, returns the result that needs no splitting (0 items =
/// `Unchanged`, all items = `Whole`). `None` if a split is needed.
fn whole_or_unchanged(is_done: &[bool]) -> Option<HistoryOutcome> {
    let done_count = is_done.iter().filter(|d| **d).count();
    if done_count == 0 {
        return Some(HistoryOutcome::Unchanged);
    }
    if done_count == is_done.len() {
        return Some(HistoryOutcome::Whole);
    }
    None
}

/// How to split the record of the Undo of a delete that includes the Virtual Trash (#1434).
///
/// The results (`items`) are `(landed path, set-aside destination)`, and are **looked up by the
/// set-aside destination**. Looking up by the original path would read an item that came back as
/// `a~1.txt` after choosing [Keep both] on a collision as "restored `a.txt`", and the redo (`Y`)
/// would go and delete the existing `a.txt` the user had left. The redo target of a finished item
/// is re-pointed to the landed path (even if all are done, it is `Rewritten` if re-pointing is
/// needed).
///
/// Items sent to the shell's Recycle Bin in the same delete are decided together by **whether
/// `restore_items` itself succeeded**, because `undelete` returns no per-item outcome (only then
/// does the job put the paths inside the Recycle Bin into the results as `(path inside the
/// Recycle Bin, path inside the Recycle Bin)`). Deciding by the success of the whole job would
/// put the shell side that did come back into "rest" when only the return transfer fails, and
/// falling to done for what cannot be determined would make the next `Y` go and delete items that
/// did not come back.
fn split_virtual_delete_undo(entry: &HistoryEntry, info: &TransferUndoInfo) -> HistoryOutcome {
    let OperationRecord::Delete {
        fs,
        paths,
        names,
        trash_paths,
        virtual_trash: Some(v),
    } = &entry.record
    else {
        return HistoryOutcome::Unchanged;
    };
    // Set-aside destination -> landed path.
    let landing_by_trash: std::collections::HashMap<&Path, &Path> = info
        .items
        .iter()
        .map(|(landing, trash)| (trash.as_path(), landing.as_path()))
        .collect();
    let shell_done = !trash_paths.is_empty()
        && trash_paths
            .iter()
            .all(|t| landing_by_trash.contains_key(t.as_path()));
    // Original path -> landed path (Virtual Trash items, only those that could be restored).
    let landing_of = |p: &PathBuf| -> Option<PathBuf> {
        v.items
            .iter()
            .find(|(orig, _)| orig == p)
            .and_then(|(_, trash)| landing_by_trash.get(trash.as_path()))
            .map(|l| l.to_path_buf())
    };
    let is_virtual = |p: &PathBuf| v.items.iter().any(|(orig, _)| orig == p);
    let is_done: Vec<bool> = paths
        .iter()
        .map(|p| {
            if is_virtual(p) {
                landing_of(p).is_some()
            } else {
                shell_done
            }
        })
        .collect();
    if is_done.iter().all(|d| !d) {
        return HistoryOutcome::Unchanged;
    }
    let (done_paths, rest_paths) = partition_by(paths, &is_done);
    let (done_names, rest_names) = partition_by(names, &is_done);
    // On the done side, the redo target is re-pointed to the landed path (and the name to the
    // landed name).
    let mut relanded = false;
    let (done_paths, done_names): (Vec<PathBuf>, Vec<String>) = done_paths
        .into_iter()
        .zip(done_names)
        .map(|(p, n)| match landing_of(&p) {
            Some(landing) if landing != p => {
                relanded = true;
                let name = name_of(&landing, n);
                (landing, name)
            }
            _ => (p, n),
        })
        .unzip();
    let (done_virtual, rest_virtual): (Vec<_>, Vec<_>) = v
        .items
        .iter()
        .cloned()
        .partition(|(orig, _)| landing_of(orig).is_some());
    let done_virtual: Vec<(PathBuf, PathBuf)> = done_virtual
        .into_iter()
        .map(|(orig, trash)| (landing_of(&orig).unwrap_or(orig), trash))
        .collect();
    // The material of the shell's Recycle Bin goes together to one side (the same rule as the
    // decision above).
    let (done_shell, rest_shell) = if shell_done {
        (trash_paths.clone(), Vec::new())
    } else {
        (Vec::new(), trash_paths.clone())
    };
    let all_done = is_done.iter().all(|d| *d);
    let (done_tags, rest_tags) = if all_done {
        (
            (entry.tag_changes.clone(), entry.tag_spans.clone()),
            (Vec::new(), None),
        )
    } else {
        partition_tag_changes(entry, &is_done)
    };
    let part =
        |paths, names, trash_paths, items: Vec<(PathBuf, PathBuf)>, (tag_changes, tag_spans)| {
            HistoryEntry {
                meta: entry.meta,
                record: OperationRecord::Delete {
                    fs: fs.clone(),
                    paths,
                    names,
                    trash_paths,
                    virtual_trash: (!items.is_empty()).then(|| VirtualTrashRecord {
                        local_fs: v.local_fs.clone(),
                        items,
                    }),
                },
                tag_changes,
                tag_spans,
            }
        };
    let done = part(done_paths, done_names, done_shell, done_virtual, done_tags);
    if all_done {
        return if relanded {
            HistoryOutcome::Rewritten {
                done: Box::new(done),
            }
        } else {
            HistoryOutcome::Whole
        };
    }
    HistoryOutcome::Partial {
        done: Box::new(done),
        rest: Box::new(part(
            rest_paths,
            rest_names,
            rest_shell,
            rest_virtual,
            rest_tags,
        )),
    }
}

/// How the completion of the Undo of a Delete that restores from the server-side bin (Google
/// Drive, #2712) moves the record.
///
/// The outcome of item i is looked up by `trash_paths[i]` (`trash == src`): if it is on the left
/// of the results `info.items` it could be restored (`done` = to the Redo side), if it is in
/// `info.trash_gone` it is not in the bin either (discarded), and if neither it is the rest
/// (`rest` = left on the Undo side. Unprocessed because of a transient failure or a cancel).
///
/// - Everything restored → `Whole`. Nothing restored and nothing gone → `Unchanged`.
/// - No item gone and only some restored → `Partial`. If what was restored were not put in Redo,
///   the restored items could not be deleted again, and putting the whole record back on Undo
///   would make the next `Z` go and restore the already restored items again.
/// - Some items gone → `Reduced`. If they were not removed, a record whose `untrash` is a 404
///   would stay at the top, `Z` would give the same error forever, and it could not reach older
///   history.
///
/// The tag changes are left as they were on the `rest` side, and the `done` side is empty (the
/// same treatment as `split_link_undo`).
fn split_trash_restore_undo(entry: &HistoryEntry, info: &TransferUndoInfo) -> HistoryOutcome {
    let OperationRecord::Delete {
        fs,
        paths,
        names,
        trash_paths,
        virtual_trash: None,
    } = &entry.record
    else {
        return HistoryOutcome::Unchanged;
    };
    let restored: std::collections::HashSet<&Path> =
        info.items.iter().map(|(p, _)| p.as_path()).collect();
    let gone: std::collections::HashSet<&Path> =
        info.trash_gone.iter().map(PathBuf::as_path).collect();
    if paths.len() != trash_paths.len() || names.len() != trash_paths.len() {
        // `subset` builds the three columns with the same count, so this normally does not occur.
        // When the columns have drifted and cannot be split per item, it counts as moved only if
        // everything could be restored.
        let all = trash_paths.iter().all(|t| restored.contains(t.as_path()));
        return if all && !trash_paths.is_empty() {
            HistoryOutcome::Whole
        } else {
            HistoryOutcome::Unchanged
        };
    }
    let is_restored: Vec<bool> = trash_paths
        .iter()
        .map(|t| restored.contains(t.as_path()))
        .collect();
    let is_rest: Vec<bool> = trash_paths
        .iter()
        .zip(&is_restored)
        .map(|(t, r)| !*r && !gone.contains(t.as_path()))
        .collect();
    let any_gone = trash_paths.iter().any(|t| gone.contains(t.as_path()));
    let any_restored = is_restored.iter().any(|r| *r);
    let any_rest = is_rest.iter().any(|r| *r);
    if !any_gone {
        if !any_restored {
            return HistoryOutcome::Unchanged;
        }
        if !any_rest {
            return HistoryOutcome::Whole;
        }
    }
    let select = |keep: &[bool]| -> Option<Vec<usize>> {
        let idx: Vec<usize> = keep
            .iter()
            .enumerate()
            .filter(|(_, k)| **k)
            .map(|(i, _)| i)
            .collect();
        (!idx.is_empty()).then_some(idx)
    };
    let part = |idx: Vec<usize>, tag_changes: Vec<TagKeyChange>| {
        Box::new(HistoryEntry {
            meta: entry.meta,
            record: OperationRecord::Delete {
                fs: fs.clone(),
                paths: idx.iter().map(|&i| paths[i].clone()).collect(),
                names: idx.iter().map(|&i| names[i].clone()).collect(),
                trash_paths: idx.iter().map(|&i| trash_paths[i].clone()).collect(),
                virtual_trash: None,
            },
            tag_changes,
            tag_spans: None,
        })
    };
    let done = select(&is_restored).map(|idx| part(idx, Vec::new()));
    let rest = select(&is_rest).map(|idx| part(idx, entry.tag_changes.clone()));
    if any_gone {
        return HistoryOutcome::Reduced { done, rest };
    }
    match (done, rest) {
        (Some(done), Some(rest)) => HistoryOutcome::Partial { done, rest },
        _ => HistoryOutcome::Unchanged,
    }
}

/// How the completion of the Redo of a Delete that sends to the server-side bin (Google Drive,
/// #2712) moves the record.
///
/// Even if the delete job fails or is canceled midway, it puts the items that could be sent on the
/// left of the results `info.items` (as the paths that were submitted). What could be sent is
/// split into `done` (to the Undo side; `rebuild_redo_record` rebuilds the `trash_paths` of that
/// part from the results), and the rest into `rest` (left on the Redo side). On success all items
/// are in it and it is `Whole`. If nothing could be sent it is `Unchanged`.
///
/// The tag changes are left as they were on the `rest` side, and the `done` side is empty (the
/// same treatment as [`split_trash_restore_undo`]).
fn split_trash_delete_redo(entry: &HistoryEntry, info: &TransferUndoInfo) -> HistoryOutcome {
    let OperationRecord::Delete {
        fs,
        paths,
        names,
        virtual_trash: None,
        ..
    } = &entry.record
    else {
        return HistoryOutcome::Unchanged;
    };
    if paths.len() != names.len() {
        return HistoryOutcome::Unchanged;
    }
    let trashed: std::collections::HashSet<&Path> =
        info.items.iter().map(|(src, _)| src.as_path()).collect();
    let is_done: Vec<bool> = paths
        .iter()
        .map(|p| trashed.contains(p.as_path()))
        .collect();
    if let Some(outcome) = whole_or_unchanged(&is_done) {
        return outcome;
    }
    let (done_paths, rest_paths) = partition_by(paths, &is_done);
    let (done_names, rest_names) = partition_by(names, &is_done);
    // `trash_paths` is material for Undo and is not used by the record left on the Redo side (it
    // is retaken at the next Redo). The record moved to the Undo side is rebuilt from the results
    // by `to_undo`, so the original paths are put in here as a placeholder.
    let part = |paths: Vec<PathBuf>, names: Vec<String>, tag_changes: Vec<TagKeyChange>| {
        Box::new(HistoryEntry {
            meta: entry.meta,
            record: OperationRecord::Delete {
                fs: fs.clone(),
                trash_paths: paths.clone(),
                paths,
                names,
                virtual_trash: None,
            },
            tag_changes,
            tag_spans: None,
        })
    };
    HistoryOutcome::Partial {
        done: part(done_paths, done_names, Vec::new()),
        rest: part(rest_paths, rest_names, entry.tag_changes.clone()),
    }
}

/// Splits `items` into the done part and the rest by `is_done` (same order and count).
fn partition_by<T: Clone>(items: &[T], is_done: &[bool]) -> (Vec<T>, Vec<T>) {
    let mut done = Vec::new();
    let mut rest = Vec::new();
    for (item, d) in items.iter().zip(is_done) {
        if *d {
            done.push(item.clone());
        } else {
            rest.push(item.clone());
        }
    }
    (done, rest)
}

/// The tag changes held by the record on one side, and their spans.
type TagPart = (Vec<TagKeyChange>, Option<Vec<usize>>);

/// Sorts the tag changes into the done part (`done`) and the rest (`rest`) by the record's
/// per-item spans `tag_spans` (batch rename #2358 / move #2496 / copy #2495). `is_done` has the
/// same order and count as the items of the record.
///
/// If the spans are inconsistent (missing, or the item count or total does not match), it cannot
/// be decided which changes belong to the finished items, so `done` gets no tags and everything
/// is left in `rest`. If everything is left in `rest`, all tags are aligned to the old keys when
/// `rest` is undone later.
fn partition_tag_changes(entry: &HistoryEntry, is_done: &[bool]) -> (TagPart, TagPart) {
    let spans = entry
        .tag_spans
        .as_ref()
        .filter(|s| s.len() == is_done.len() && s.iter().sum::<usize>() == entry.tag_changes.len());
    let Some(spans) = spans else {
        if !entry.tag_changes.is_empty() {
            log::warn!(
                "Undo / Redo partially succeeded, but there are no tag change spans, so everything is left on the unfinished side"
            );
        }
        return ((Vec::new(), None), (entry.tag_changes.clone(), None));
    };
    let mut done = (Vec::new(), Vec::new());
    let mut rest = (Vec::new(), Vec::new());
    let mut offset = 0;
    for (n, d) in spans.iter().zip(is_done) {
        let range = &entry.tag_changes[offset..offset + n];
        offset += n;
        let side = if *d { &mut done } else { &mut rest };
        side.0.extend_from_slice(range);
        side.1.push(*n);
    }
    ((done.0, Some(done.1)), (rest.0, Some(rest.1)))
}

/// What happened to each item of the record in the Undo / Redo of a move (the four categories of
/// [`split_move`]). Empty for anything other than `Move`. The decision is shared by
/// [`split_move`] and [`landed_move_tag_changes`], which applies the tags of merged items.
fn move_step_fates(
    record: &OperationRecord,
    undo: bool,
    info: &TransferUndoInfo,
) -> Vec<TransferStepFate> {
    let OperationRecord::Move {
        src_fs,
        dest_fs,
        items,
        ..
    } = record
    else {
        return Vec::new();
    };
    let actual = actual_index(info);
    let overwritten: std::collections::HashSet<&Path> =
        info.overwritten.iter().map(PathBuf::as_path).collect();
    // A record that descends into children is made only between local file systems, where the real
    // name and hierarchy can be derived from the path.
    let local = src_fs.as_shell_actionable().is_some() && dest_fs.as_shell_actionable().is_some();
    items
        .iter()
        .map(|(src, dest)| {
            let sent = if undo { dest } else { src };
            if actual.contains_key(sent.as_path()) {
                return if overwritten.contains(sent.as_path()) {
                    TransferStepFate::Landed
                } else {
                    TransferStepFate::Done
                };
            }
            let children: Vec<(PathBuf, PathBuf)> = info
                .items
                .iter()
                .filter(|(from, _)| !overwritten.contains(from.as_path()))
                .filter_map(|(from, _)| {
                    let rel = from.strip_prefix(sent).ok()?;
                    (!rel.as_os_str().is_empty()).then(|| {
                        if undo {
                            (src.join(rel), from.clone())
                        } else {
                            (from.clone(), dest.join(rel))
                        }
                    })
                })
                .collect();
            if children.is_empty() {
                TransferStepFate::Rest
            } else if local {
                TransferStepFate::Expanded(children)
            } else {
                log::warn!(
                    "The Undo / Redo of a move descended into children, but it is not local, so it is left without expanding"
                );
                TransferStepFate::Rest
            }
        })
        .collect()
}

/// The tag changes of the items merged into an existing one in the Undo / Redo of a move
/// ([`TransferStepFate::Landed`]) (#2527).
///
/// A merged item is not put in either record ([`split_move`]), but **its contents were actually
/// carried**. Not applying the changes just because they are not in a record would leave the tags
/// of the carried files on the original (no longer existing) key, and to the user the tags would
/// look as if they had vanished. Just as the forward move makes the tags follow according to the
/// results even for a merge, they are applied only at this completion (not kept in a record —
/// keeping them would let the next operation cancel the re-pointing). When the spans are
/// inconsistent, it cannot be decided which changes belong to the merged items, so nothing is
/// applied. Nothing is applied either when the source remained (`split_move` does not split).
fn landed_move_tag_changes(
    entry: &HistoryEntry,
    undo: bool,
    info: &TransferUndoInfo,
) -> Vec<TagKeyChange> {
    if info.move_source_retained || info.overwritten.is_empty() {
        return Vec::new();
    }
    let fates = move_step_fates(&entry.record, undo, info);
    let (spans_ok, slices) = item_tag_slices(entry, fates.len());
    if !spans_ok {
        return Vec::new();
    }
    fates
        .iter()
        .zip(slices)
        .filter(|(fate, _)| matches!(fate, TransferStepFate::Landed))
        .flat_map(|(_, slice)| slice.iter().cloned())
        .collect()
}

/// The changes applied to the tag store on the completion of an Undo / Redo (`follow_tags`). The
/// range is decided by the same [`split_history_outcome`] as `apply_completion` (if only one did,
/// the stack and the tags would drift apart), and the part for the items merged into an existing
/// one in a move (not in a record) is added ([`landed_move_tag_changes`]. #2527).
fn history_applied_tag_changes(
    entry: &HistoryEntry,
    undo: bool,
    success: bool,
    undo_info: Option<&TransferUndoInfo>,
) -> Vec<TagKeyChange> {
    let mut changes = match split_history_outcome(entry, undo, success, undo_info) {
        HistoryOutcome::Whole => return history_tag_changes(entry, undo, undo_info),
        HistoryOutcome::Partial { done, .. } | HistoryOutcome::Rewritten { done } => {
            history_tag_changes(&done, undo, undo_info)
        }
        HistoryOutcome::Reduced { done, .. } => done
            .map(|done| history_tag_changes(&done, undo, undo_info))
            .unwrap_or_default(),
        HistoryOutcome::Unchanged => Vec::new(),
    };
    if let Some(info) = undo_info {
        changes.extend(landed_move_tag_changes(entry, undo, info));
    }
    changes
}

/// How to split the record when the Undo (return transfer) / Redo of a move ended with only some
/// of the items (failure #2496; also on success when an item that was [Skip]ped remains #2502;
/// merge and descent #2527).
///
/// The return transfer / redo does not throw away the rest on one failure, and puts the items that
/// could be carried into the results `(source, landing)`. Putting the whole record back on the
/// original stack would make the pre-submission check (`targets_present`) of the next `Z` / `Y`
/// fail on the items already carried and the whole record would be discarded — **the items that
/// could not be carried could never be undone, and the items that could be carried could not be
/// redone**. What could be carried goes to the other side, and the rest to the original stack.
///
/// The direction is read as "the sending side" and "the arrival side" (Undo sends the destination
/// `dest` and arrives at `src`, and Redo sends the source `src` and arrives at `dest`.
/// `submit_reverse` / `submit_forward`). Both hand over the values of the record as they are, and
/// the results come back as the paths that were handed over (on the native route `build_outcomes`
/// uses the input `src`). Each item is split in four ways ([`TransferStepFate`]):
///
/// - **Done**: the sending side is on the left of the results.
/// - **Landed on an existing item** (`TransferUndoInfo::overwritten`): the shell silently merged
///   the folder, or [Replace] was chosen. The results are `(sending side, arrival side)` and
///   indistinguishable from done, but the arrival side contains **what the user already had on
///   the other side**. Moving it to the record on the other side would make the next operation
///   carry that along with its contents (for the merge of a Redo, the next `Z` would carry the
///   user's `D\a\u.txt` to `S\a`). Just as a forward merge / overwrite becomes `Opaque`, it is
///   removed from both records as a fact that cannot be undone.
/// - **Descended**: unattended mode ([Skip] / [Keep both]) descends into the colliding folder and
///   carries the children (`expand_colliding_folders`). The left of the results is under the
///   sending side, and the sending side itself is not in it. The record is expanded into the
///   children that were carried — treating the whole folder as done would let the next operation
///   carry the arrival side (the user's existing folder) along with its contents, and leaving it
///   would make the carried children impossible to restore. Children that were skipped are not
///   in the results and are not expanded. Only a redo that applies unattended mode descends, and
///   the return transfer (`submit_reverse` has `unattended: None`) currently does not. The Undo
///   side is read by the same rule as a defense that does not split the decision by direction.
/// - **Remains**: could not be carried, or was [Skip]ped. Goes to the original stack.
///
/// The placement of an expanded child is held as a segment list from the destination (for a
/// revert, the restore destination) so that the next operation carries it to the same place: the
/// folder's placement + the name of the arrival side + the intermediate segments. The name is
/// `placements.dest_names` for forward (the destination's name if absent), and
/// `undo_placements.dest_names` for a revert (the source's name if absent). `dest_names` is not
/// put into children (a child arrives under its own name). Expansion is done only when both sides
/// are local file systems (`as_shell_actionable`) — on a file system where the real name and
/// hierarchy cannot be derived from the path, it falls to the remaining side. The destination of a
/// child that landed under a different name is left as planned here, and a later stage
/// (`rebuild_move_landings`) corrects it.
///
/// The accompanying information per item also moves together with the item: the forward placement
/// `placements` (source key), the restore-destination placement `undo_placements` (destination
/// key), the notes of the access rights `acl_snapshots` (source key. The part for the landed /
/// expanded folder itself is discarded), and the tags (the same spans `tag_spans` as
/// [`partition_tag_changes`]. For an expanded item, only the changes under the children that were
/// carried are sorted per child, and the re-pointing of the folder that was descended into and of
/// the children that were not carried is discarded — [`tag_follow::partition_moves_under`]). Notes
/// that belong to no item go to `rest` — the remaining side is exactly what is going to be
/// restored.
///
/// **It does not split when the source remained (`move_source_retained`).** If deleting the source
/// fails in a return across file systems, the items that could be carried exist on both sides —
/// whichever side they are moved to, the next operation collides with the entity that remained.
fn split_move(
    entry: &HistoryEntry,
    undo: bool,
    success: bool,
    info: &TransferUndoInfo,
) -> HistoryOutcome {
    let OperationRecord::Move {
        src_fs,
        dest_fs,
        dest_dir,
        items,
        src_parent,
        placements,
        undo_placements,
        acl_snapshots,
        verify,
        src_names,
        removed_dirs,
    } = &entry.record
    else {
        return HistoryOutcome::Unchanged;
    };
    if info.move_source_retained {
        log::warn!("The source remained in the Undo / Redo of a move, so the record is not split");
        return HistoryOutcome::Unchanged;
    }
    let fates = move_step_fates(&entry.record, undo, info);
    let expanded = fates
        .iter()
        .any(|f| matches!(f, TransferStepFate::Expanded(_)));
    // A landing on an existing item appears only in this job's results, so whether it is an item
    // of the record itself or a child under a folder that was descended into, if `overwritten` is
    // not empty a change that cannot be undone has occurred.
    let landed = !info.overwritten.is_empty();
    if !expanded && !landed {
        let is_done: Vec<bool> = fates
            .iter()
            .map(|f| matches!(f, TransferStepFate::Done))
            .collect();
        // When it succeeded but the results match none of the items (neither itself nor its
        // descendants), move the whole as before (the remaining shape that `reported_per_item` of
        // #2502 made `Whole`). With `Unchanged`, the record whose carrying has finished would stay
        // on the original stack and be discarded by the next pre-submission check.
        if success && !info.items.is_empty() && !is_done.contains(&true) {
            log::warn!(
                "The results of the Undo / Redo of a move match no item of the record, so the whole is moved"
            );
            return HistoryOutcome::Whole;
        }
        if let Some(outcome) = whole_or_unchanged(&is_done) {
            return outcome;
        }
    }

    let (spans_ok, slices) = item_tag_slices(entry, items.len());
    if !spans_ok && !entry.tag_changes.is_empty() {
        log::warn!(
            "The Undo / Redo of a move was split, but there are no tag change spans, so they are not applied to the done side"
        );
    }

    let mut done = TransferStepSide::default();
    let mut rest = TransferStepSide::default();
    // Maps the accompanying information of an item (placements) to one side together with the
    // item.
    let carry = |to: &mut TransferStepSide, src: &PathBuf, dest: &PathBuf| {
        if let Some(rel) = placements.rel_dirs.get(src) {
            to.placements.rel_dirs.insert(src.clone(), rel.clone());
        }
        if let Some(name) = placements.dest_names.get(src) {
            to.placements.dest_names.insert(src.clone(), name.clone());
        }
        if let Some(rel) = undo_placements.rel_dirs.get(dest) {
            to.undo_placements
                .rel_dirs
                .insert(dest.clone(), rel.clone());
        }
        if let Some(name) = undo_placements.dest_names.get(dest) {
            to.undo_placements
                .dest_names
                .insert(dest.clone(), name.clone());
        }
        if let Some(name) = src_names.get(src) {
            to.src_names.insert(src.clone(), name.clone());
        }
    };
    // Where the notes of the access rights (source key) go. The part for landed / expanded items is
    // discarded.
    let mut done_srcs: std::collections::HashSet<&Path> = std::collections::HashSet::new();
    let mut dropped_srcs: std::collections::HashSet<&Path> = std::collections::HashSet::new();
    for (((src, dest), fate), slice) in items.iter().zip(&fates).zip(&slices) {
        match fate {
            TransferStepFate::Landed => {
                dropped_srcs.insert(src.as_path());
            }
            TransferStepFate::Done | TransferStepFate::Rest => {
                let side = if matches!(fate, TransferStepFate::Done) {
                    done_srcs.insert(src.as_path());
                    &mut done
                } else {
                    &mut rest
                };
                side.items.push((src.clone(), dest.clone()));
                carry(side, src, dest);
                side.tag_changes.extend_from_slice(slice);
                side.tag_spans.push(slice.len());
            }
            TransferStepFate::Expanded(children) => {
                dropped_srcs.insert(src.as_path());
                // Sort per child by the path of the arrival side (`to` for a redo, `from` for a
                // revert).
                let tops: Vec<PathBuf> = children
                    .iter()
                    .map(|(c_src, c_dest)| if undo { c_src } else { c_dest }.clone())
                    .collect();
                let groups = tag_follow::partition_moves_under(slice, &tops, !undo);
                let sent = if undo { dest } else { src };
                let forward_name = placements
                    .dest_names
                    .get(src)
                    .cloned()
                    .unwrap_or_else(|| name_of(dest, String::new()));
                let back_name = undo_placements
                    .dest_names
                    .get(dest)
                    .cloned()
                    .unwrap_or_else(|| name_of(src, String::new()));
                let mut forward = placements.rel_dirs.get(src).cloned().unwrap_or_default();
                forward.push(forward_name);
                let mut back = undo_placements
                    .rel_dirs
                    .get(dest)
                    .cloned()
                    .unwrap_or_default();
                back.push(back_name);
                for ((child_src, child_dest), group) in children.iter().zip(groups) {
                    // The intermediate segments from the folder on the sending side (the child's
                    // own name is not included).
                    let from = if undo { child_dest } else { child_src };
                    let mid: Vec<String> = from
                        .parent()
                        .and_then(|p| p.strip_prefix(sent).ok())
                        .map(|mid| {
                            mid.components()
                                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                                .collect()
                        })
                        .unwrap_or_default();
                    let segments = |base: &Vec<String>| {
                        let mut rel = base.clone();
                        rel.extend(mid.iter().cloned());
                        rel
                    };
                    // A transfer that descended adjusts the permissions per child and stacks the
                    // notes from before the adjustment into the results under the child's source
                    // key (`adjust_transfer_acl`). The note of the record holds only that of the
                    // folder itself, so the part for the children is mapped from the results —
                    // without it, the children's permissions would not come back on the next
                    // revert (#2527).
                    done.acl_snapshots.extend(
                        info.acl_snapshots
                            .iter()
                            .filter(|s| s.path == *from)
                            .cloned(),
                    );
                    done.items.push((child_src.clone(), child_dest.clone()));
                    done.placements
                        .rel_dirs
                        .insert(child_src.clone(), segments(&forward));
                    done.undo_placements
                        .rel_dirs
                        .insert(child_dest.clone(), segments(&back));
                    done.tag_spans.push(group.len());
                    done.tag_changes.extend(group);
                }
            }
        }
    }
    for snapshot in acl_snapshots {
        if dropped_srcs.contains(snapshot.path.as_path()) {
            continue;
        }
        let side = if done_srcs.contains(snapshot.path.as_path()) {
            &mut done
        } else {
            &mut rest
        };
        side.acl_snapshots.push(snapshot.clone());
    }
    let part = |side: TransferStepSide| HistoryEntry {
        meta: entry.meta,
        record: OperationRecord::Move {
            src_fs: src_fs.clone(),
            dest_fs: dest_fs.clone(),
            dest_dir: dest_dir.clone(),
            src_parent: src_parent.clone(),
            placements: side.placements,
            undo_placements: side.undo_placements,
            acl_snapshots: side.acl_snapshots,
            items: side.items,
            // Both sides of the split carry over whether the original move checked (#2621).
            verify: *verify,
            src_names: side.src_names,
            // The removed source folders are not split, and both sides hold the same ones (#2784).
            removed_dirs: removed_dirs.clone(),
        },
        tag_changes: side.tag_changes,
        tag_spans: Some(side.tag_spans),
    };
    let done_is_empty = done.items.is_empty();
    finish_transfer_step(
        entry,
        part(done),
        part(rest),
        done_is_empty,
        spans_ok,
        file_op::MOVE_ITEMS,
    )
}

/// How to split the record when the Undo of a link creation ended in failure (#2369).
///
/// The Undo job (`UndoLinksJob`) leaves undeleted the items it cannot check against the note (the
/// query failed), and puts only the settled items (sent to the Recycle Bin, certainly absent, or
/// swapped for a different item) into `links.settled`. What was settled goes to the redo side,
/// and what was left stays in this record on the undo side — putting the whole back on the undo
/// side would make the next Undo after the connection returns check even the items already sent
/// again (certainly absent → settled), and moving the whole to the redo side would make it
/// impossible ever to delete the links that were left.
///
/// An item that had been swapped is moved to the redo side because it is no longer a link that
/// was created. Redoing would show a collision confirmation for the same name (Redo does not apply
/// unattended mode).
///
/// A link creation does not move tags, so `tag_changes` goes unsplit to the side that remains
/// (`rest`).
fn split_link_undo(entry: &HistoryEntry, info: &TransferUndoInfo) -> HistoryOutcome {
    let OperationRecord::Link {
        fs,
        dest_dir,
        mode,
        items,
        overwritten,
    } = &entry.record
    else {
        return HistoryOutcome::Unchanged;
    };
    let settled: std::collections::HashSet<&Path> =
        info.links.settled.iter().map(PathBuf::as_path).collect();
    let (done, rest): (Vec<LinkRecordItem>, Vec<LinkRecordItem>) = items
        .iter()
        .cloned()
        .partition(|i| settled.contains(i.link.as_path()));
    if done.is_empty() {
        return HistoryOutcome::Unchanged;
    }
    if rest.is_empty() {
        return HistoryOutcome::Whole;
    }
    let part = |items, tag_changes| HistoryEntry {
        meta: entry.meta,
        record: OperationRecord::Link {
            fs: fs.clone(),
            dest_dir: dest_dir.clone(),
            mode: *mode,
            items,
            overwritten: overwritten.clone(),
        },
        tag_changes,
        tag_spans: None,
    };
    HistoryOutcome::Partial {
        done: Box::new(part(done, Vec::new())),
        rest: Box::new(part(rest, entry.tag_changes.clone())),
    }
}

/// The items the delete job can say for certain it removed ([`TransferUndoInfo::deleted_paths`],
/// as the paths that were handed over).
fn trashed_set(info: &TransferUndoInfo) -> std::collections::HashSet<&Path> {
    info.deleted_paths.iter().map(PathBuf::as_path).collect()
}

/// How to split the record when the Undo / Redo of a duplicate ended in failure (Redo #2487 /
/// Undo #2492). `is_done` tells whether that item was done this time.
///
/// **Redo**: the duplicate job does not throw away the rest on one failure, and puts what could
/// be created into the results (`(duplicate source, created item)`) whether it succeeded or not.
/// If the user created an item with the same name as one of them after the Undo, the redo
/// recreates only one and the other fails with `AlreadyExists`. Putting the whole record back on
/// the Redo side would leave **the recreated item in no record, impossible to undo**, and another
/// redo would keep failing with `AlreadyExists`. Moving the whole to the Undo side (the same
/// treatment as a batch creation) would make the tags of the mapping of the failed item land on
/// **the user's same-named item**. So, as with the partial failure of a batch rename, what could
/// be recreated goes to the Undo side and the rest to the Redo side.
///
/// **Undo**: if sending the created items to the Recycle Bin partly fails (a lock because they
/// are in use, etc.), a record put back whole on the Undo side would fail the pre-submission check
/// (`targets_present`) of the next `Z` on the items already sent, and the whole record would be
/// discarded — **the created items that remained could never be undone, and the items that could
/// be sent could not be redone**. What could be sent goes to the Redo side and the rest to the
/// Undo side.
///
/// The tag changes (`Copied` of the mapping) are sorted by whether they are under the top key of
/// each item's created item (`created` of the record) (for Redo, the planned landing. The
/// re-pointing is done by [`history_tag_changes`] after the split). Changes that belong to no item
/// go to `rest` — putting them in `done` could apply tags to the destination of an item that was
/// not done.
///
/// Whether an item is done is received as `is_done`, in the same order as the items. It is not a
/// predicate (item → bool) because in a numbered series (#2677) items with the same `source` line
/// up, and the content of the item alone does not decide which of the results it matches
/// ([`duplicate_actuals`]).
fn split_duplicate(entry: &HistoryEntry, is_done: Vec<bool>) -> HistoryOutcome {
    let OperationRecord::Duplicate { fs, items } = &entry.record else {
        return HistoryOutcome::Unchanged;
    };
    let mut done: Vec<DuplicateRecordItem> = Vec::new();
    let mut rest: Vec<DuplicateRecordItem> = Vec::new();
    for (item, is_done) in items
        .iter()
        .zip(is_done.into_iter().chain(std::iter::repeat(false)))
    {
        if is_done { &mut done } else { &mut rest }.push(item.clone());
    }
    if done.is_empty() {
        return HistoryOutcome::Unchanged;
    }
    if rest.is_empty() {
        return HistoryOutcome::Whole;
    }
    let done_tops: Vec<String> = done
        .iter()
        .filter_map(|i| duplicate_top_key(i, &i.created))
        .collect();
    let (done_changes, rest_changes): (Vec<TagKeyChange>, Vec<TagKeyChange>) =
        entry.tag_changes.iter().cloned().partition(|c| {
            let key = match c {
                TagKeyChange::Copied { to, .. } => to,
                TagKeyChange::Forgotten { key, .. } => key,
                TagKeyChange::Moved { to, .. } => to,
            };
            done_tops
                .iter()
                .any(|top| crate::application::navigator::is_key_at_or_under(key, top))
        });
    let part = |items, tag_changes| HistoryEntry {
        meta: entry.meta,
        record: OperationRecord::Duplicate {
            fs: fs.clone(),
            items,
        },
        tag_changes,
        tag_spans: None,
    };
    HistoryOutcome::Partial {
        done: Box::new(part(done, done_changes)),
        rest: Box::new(part(rest, rest_changes)),
    }
}

/// How to split the record when the Undo of a batch folder creation ended in failure (#2492).
///
/// Undo sends the newly created roots (`created_roots`) to the Recycle Bin. The roots that could
/// be sent go to the Redo side and the roots that remained go to the Undo side (the reason is the
/// same as the Undo of [`split_duplicate`]).
///
/// The submitted items (`entries`) are sorted so that **the items whose `entry_roots` is a root
/// that could be sent go to `done`, and the others (a root that remained, an item that created
/// nothing) go to `rest`**. They are split by correspondence because a root is the shell's real
/// path and, through the recreation by elevation (#2344), can have a different spelling from the
/// input (`A` → `A (2)`) — it cannot be looked up with a path synthesized from the input, and when
/// only B could be sent in `A\x | B`, `A\x` would go to the sent side and the items of the
/// remaining record would become empty. Putting a few too many in `rest` does no harm, since the
/// redo skips levels that already exist and the roots are rebuilt from the results.
///
/// When `entry_roots` does not have the same count as `entries` (a contract violation), it is
/// `Unchanged` without splitting.
///
/// A batch creation does not move tags, so `tag_changes` goes to the side that remains (`rest`).
fn split_create_dirs_undo(entry: &HistoryEntry, info: &TransferUndoInfo) -> HistoryOutcome {
    let OperationRecord::CreateDirs {
        fs,
        parent,
        entries,
        created_roots,
        entry_roots,
    } = &entry.record
    else {
        return HistoryOutcome::Unchanged;
    };
    let trashed = trashed_set(info);
    let (done_roots, rest_roots): (Vec<PathBuf>, Vec<PathBuf>) = created_roots
        .iter()
        .cloned()
        .partition(|r| trashed.contains(r.as_path()));
    if done_roots.is_empty() {
        return HistoryOutcome::Unchanged;
    }
    if rest_roots.is_empty() {
        return HistoryOutcome::Whole;
    }
    if entry_roots.len() != entries.len() {
        log::warn!(
            "entry_roots ({}) of CreateDirs does not have the same count as entries ({}), so the record is not split",
            entry_roots.len(),
            entries.len()
        );
        return HistoryOutcome::Unchanged;
    }
    let (mut done_entries, mut done_entry_roots) = (Vec::new(), Vec::new());
    let (mut rest_entries, mut rest_entry_roots) = (Vec::new(), Vec::new());
    for (segments, root) in entries.iter().zip(entry_roots) {
        if root.as_ref().is_some_and(|r| done_roots.contains(r)) {
            done_entries.push(segments.clone());
            done_entry_roots.push(root.clone());
        } else {
            rest_entries.push(segments.clone());
            rest_entry_roots.push(root.clone());
        }
    }
    let part = |entries, created_roots, entry_roots, tag_changes| HistoryEntry {
        meta: entry.meta,
        record: OperationRecord::CreateDirs {
            fs: fs.clone(),
            parent: parent.clone(),
            entries,
            created_roots,
            entry_roots,
        },
        tag_changes,
        tag_spans: None,
    };
    HistoryOutcome::Partial {
        done: Box::new(part(done_entries, done_roots, done_entry_roots, Vec::new())),
        rest: Box::new(part(
            rest_entries,
            rest_roots,
            rest_entry_roots,
            entry.tag_changes.clone(),
        )),
    }
}

/// How to split the record when the Undo of a shortcut creation ended in failure (#2492). Of the
/// `.lnk` files that were created, those that could be sent to the Recycle Bin go to the Redo
/// side and those that remained go to the Undo side (the reason is the same as the Undo of
/// [`split_duplicate`]). A shortcut creation does not move tags, so `tag_changes` goes to the side
/// that remains (`rest`).
fn split_shortcut_undo(entry: &HistoryEntry, info: &TransferUndoInfo) -> HistoryOutcome {
    let OperationRecord::Shortcut { fs, items } = &entry.record else {
        return HistoryOutcome::Unchanged;
    };
    let trashed = trashed_set(info);
    let (done, rest): (Vec<_>, Vec<_>) = items
        .iter()
        .cloned()
        .partition(|(_, lnk): &(PathBuf, PathBuf)| trashed.contains(lnk.as_path()));
    if done.is_empty() {
        return HistoryOutcome::Unchanged;
    }
    if rest.is_empty() {
        return HistoryOutcome::Whole;
    }
    let part = |items, tag_changes| HistoryEntry {
        meta: entry.meta,
        record: OperationRecord::Shortcut {
            fs: fs.clone(),
            items,
        },
        tag_changes,
        tag_spans: None,
    };
    HistoryOutcome::Partial {
        done: Box::new(part(done, Vec::new())),
        rest: Box::new(part(rest, entry.tag_changes.clone())),
    }
}

/// How to split the record when the Undo / Redo of a copy ended with only some of the items (Undo
/// #2495 / Redo #2513; also on success when an item that was [Skip]ped remains #2514).
///
/// **Undo**: of the destinations that were created, those that could be sent to the Recycle Bin go
/// to the Redo side and those that remained go to the Undo side (the reason is the same as the
/// Undo of [`split_duplicate`]). The decision of "done" is the `deleted_paths` of the delete job.
///
/// **Redo**: the redo of a copy does not throw away the rest on one failure, and puts what could
/// be recreated into the results `(source, landing)`. Putting the whole record back on the Redo
/// side would leave **the recreated destinations in no record, impossible to undo**, and the next
/// redo would collide with those destinations (the same type as the Redo of a duplicate #2487).
/// What could be recreated goes to the Undo side and the rest to the Redo side. The decision of
/// "done" is the left of the results — the source `src` handed to the redo, which comes back as
/// the path that was handed over (the same as the Redo of [`split_move`]). An item whose landing
/// (the right of the results) differs from the destination of the record (a name changed by
/// collision avoidance) is also done, and [`rebuild_copy_landings`] corrects the destination to
/// the landing before it is stacked on Undo. An item that was [Skip]ped in the overwrite
/// confirmation is not in the results even on success, and becomes the rest (Redo side) (#2514).
/// The handling of a landing on an existing item (merge / overwrite) and of descent into a
/// colliding folder is in [`split_copy_redo`] (#2521).
///
/// The forward placement `placements` (source key) moves together with the item — the redo
/// carries again with the same placement. The mapping of tags (`Copied`) is sorted by the spans
/// `tag_spans` ([`partition_tag_changes`]). Matching by key cannot tell apart an item where only a
/// descendant has tags (there is no mapping of the top) or the same name in search results, so
/// they are split by the per-item counts recorded in the forward run (the same reason as
/// [`HistoryEntry::tag_spans`]).
fn split_copy(entry: &HistoryEntry, undo: bool, info: &TransferUndoInfo) -> HistoryOutcome {
    let OperationRecord::Copy {
        src_fs,
        dest_fs,
        dest_dir,
        items,
        placements,
        descendant_landings,
        src_names,
    } = &entry.record
    else {
        return HistoryOutcome::Unchanged;
    };
    if !undo {
        return split_copy_redo(entry, info);
    }
    let trashed = trashed_set(info);
    let is_done: Vec<bool> = items
        .iter()
        .map(|(_, dest)| trashed.contains(dest.as_path()))
        .collect();
    if let Some(outcome) = whole_or_unchanged(&is_done) {
        return outcome;
    }
    let (done_items, rest_items) = partition_by(items, &is_done);
    let (done_tags, rest_tags) = partition_tag_changes(entry, &is_done);
    let part = |items: Vec<(PathBuf, PathBuf)>, (tag_changes, tag_spans): TagPart| {
        let srcs: std::collections::HashSet<&Path> =
            items.iter().map(|(src, _)| src.as_path()).collect();
        HistoryEntry {
            meta: entry.meta,
            record: OperationRecord::Copy {
                src_fs: src_fs.clone(),
                dest_fs: dest_fs.clone(),
                dest_dir: dest_dir.clone(),
                placements: placements.only(&srcs),
                descendant_landings: descendant_landings
                    .iter()
                    .filter(|(src, _)| srcs.contains(src.as_path()))
                    .map(|(src, landed)| (src.clone(), landed.clone()))
                    .collect(),
                src_names: src_names
                    .iter()
                    .filter(|(src, _)| srcs.contains(src.as_path()))
                    .map(|(src, name)| (src.clone(), name.clone()))
                    .collect(),
                items,
            },
            tag_changes,
            tag_spans,
        }
    };
    HistoryOutcome::Partial {
        done: Box::new(part(done_items, done_tags)),
        rest: Box::new(part(rest_items, rest_tags)),
    }
}

/// What happened to one item of the record in the redo of a copy / the Undo / Redo of a move
/// ([`split_copy_redo`] / [`split_move`]). "The sending side" is the source for the Redo of a
/// copy and of a move, and the destination for the Undo of a move.
enum TransferStepFate {
    /// The sending side itself is in the results (including a landing under a different name).
    /// Goes to the stack on the other side.
    Done,
    /// Descended into a colliding folder and carried its descendants (#2521 / #2527). Expanded into
    /// the items of the children that were carried, `(child's source, child's destination)` (the
    /// side not in the results is the planned path), and goes to the other side.
    Expanded(Vec<(PathBuf, PathBuf)>),
    /// Could not be carried, or was [Skip]ped. Goes to the original stack.
    Rest,
    /// Landed on an existing item (overwrite / folder merge). Not put on either side (it cannot be
    /// undone).
    Landed,
}

/// How to split the record of the redo (Redo) of a copy (#2513 / #2514 / #2521). The Redo side of
/// [`split_copy`].
///
/// Each item is split in three ways ([`TransferStepFate`]):
///
/// - **Done**: the source itself is on the left of the results. An item that landed under a
///   different name is also done, and [`rebuild_copy_landings`] corrects the destination to the
///   landing before it is stacked on Undo.
/// - **Landed on an existing item** (`TransferUndoInfo::overwritten`): the folder merge was
///   approved in the OS's confirmation, or [Replace] was chosen. The results are `(d, D\d)` and
///   indistinguishable from done, but the destination of the record is **the user's existing
///   item**, and moving it to Undo would make the next `Z` send it to the Recycle Bin together
///   with the user's contents. Just as a forward merge / overwrite becomes `Opaque`, it is removed
///   from both records as **a fact that cannot be undone**. Leaving it in Redo would make the next
///   `Y` redo the same merge / overwrite (with an unattended overwrite, it would silently overwrite
///   again the user's later edits). When the done side becomes empty, an `Opaque` is stacked on
///   Undo — stacking nothing would make the immediately following `Z` undo an unrelated earlier
///   operation (a pillar of #541. Pre-PR self-review medium).
/// - **Descended**: unattended mode ([Skip] / [Keep both]) descends into the colliding folder and
///   carries the children (`expand_colliding_folders`). The left of the results is the
///   descendants, and the source itself is not in it. The record is expanded into the children
///   that were carried — treating the whole folder as done would let the next `Z` send the
///   destination of the record (the user's existing folder) to the Recycle Bin together with its
///   contents (PR#2520 review P1), and leaving it in Redo would make the carried children
///   impossible to undo. Children that were skipped are not in the results, so they are not
///   expanded (they are the user's existing items, so they are not put in).
///
/// The placement of an expanded child is held as a segment list from `dest_dir` so that the next
/// `Y` carries it to the same place: the folder's placement + the name of the folder's
/// destination + the intermediate segments on the source side. Splitting on the source side is
/// fine because descent into a colliding folder happens only in a shell transfer between locals
/// (`expand_colliding_folders`). A copy across file systems (#2781) merges into the existing folder
/// and ends up in `overwritten`.
///
/// The tag mappings are assigned to items by the per-item spans `tag_spans`, and for an expanded
/// item only those under the children that were carried are sorted per child
/// ([`tag_follow::partition_copies_under`]). The mappings of the folder that was descended into
/// and of the children that were skipped are discarded (tags are not put on the user's items).
fn split_copy_redo(entry: &HistoryEntry, info: &TransferUndoInfo) -> HistoryOutcome {
    let OperationRecord::Copy {
        src_fs,
        dest_fs,
        dest_dir,
        items,
        placements,
        descendant_landings,
        src_names,
    } = &entry.record
    else {
        return HistoryOutcome::Unchanged;
    };
    let actual = actual_index(info);
    let overwritten: std::collections::HashSet<&Path> =
        info.overwritten.iter().map(PathBuf::as_path).collect();
    let fates: Vec<TransferStepFate> = items
        .iter()
        .map(|(src, dest)| {
            if actual.contains_key(src.as_path()) {
                return if overwritten.contains(src.as_path()) {
                    TransferStepFate::Landed
                } else {
                    TransferStepFate::Done
                };
            }
            let children: Vec<(PathBuf, PathBuf)> = info
                .items
                .iter()
                .filter(|(from, _)| !overwritten.contains(from.as_path()))
                .filter_map(|(from, _)| {
                    let rel = from.strip_prefix(src).ok()?;
                    (!rel.as_os_str().is_empty()).then(|| (from.clone(), dest.join(rel)))
                })
                .collect();
            if children.is_empty() {
                TransferStepFate::Rest
            } else {
                TransferStepFate::Expanded(children)
            }
        })
        .collect();
    let expanded = fates
        .iter()
        .any(|f| matches!(f, TransferStepFate::Expanded(_)));
    // A landing on an existing item appears only in this job's results, so whether it is an item
    // of the record itself or a child under a folder that was descended into, if `overwritten` is
    // not empty a change that cannot be undone has occurred.
    let landed = !info.overwritten.is_empty();
    if !expanded && !landed {
        let is_done: Vec<bool> = fates
            .iter()
            .map(|f| matches!(f, TransferStepFate::Done))
            .collect();
        if let Some(outcome) = whole_or_unchanged(&is_done) {
            return outcome;
        }
    }

    // The per-item tag changes. If the spans are inconsistent, nothing is applied to the done
    // side and everything is put on the remaining side.
    let (spans_ok, slices) = item_tag_slices(entry, items.len());
    if !spans_ok && !entry.tag_changes.is_empty() {
        log::warn!(
            "The redo of a copy was split, but there are no tag change spans, so they are not applied to the done side"
        );
    }

    let mut done = TransferStepSide::default();
    let mut rest = TransferStepSide::default();
    let copy_placement = |to: &mut ItemPlacements, src: &PathBuf| {
        if let Some(rel) = placements.rel_dirs.get(src) {
            to.rel_dirs.insert(src.clone(), rel.clone());
        }
        if let Some(name) = placements.dest_names.get(src) {
            to.dest_names.insert(src.clone(), name.clone());
        }
    };
    for (((src, dest), fate), slice) in items.iter().zip(&fates).zip(&slices) {
        match fate {
            TransferStepFate::Landed => {}
            TransferStepFate::Done | TransferStepFate::Rest => {
                let side = if matches!(fate, TransferStepFate::Done) {
                    &mut done
                } else {
                    &mut rest
                };
                side.items.push((src.clone(), dest.clone()));
                copy_placement(&mut side.placements, src);
                if let Some(landed) = descendant_landings.get(src) {
                    side.descendant_landings.insert(src.clone(), landed.clone());
                }
                if let Some(name) = src_names.get(src) {
                    side.src_names.insert(src.clone(), name.clone());
                }
                side.tag_changes.extend_from_slice(slice);
                side.tag_spans.push(slice.len());
            }
            TransferStepFate::Expanded(children) => {
                let tops: Vec<PathBuf> = children.iter().map(|(_, at)| at.clone()).collect();
                let groups = tag_follow::partition_copies_under(slice, &tops);
                let mut base = placements.rel_dirs.get(src).cloned().unwrap_or_default();
                base.push(name_of(dest, String::new()));
                for ((child_src, child_dest), group) in children.iter().zip(groups) {
                    let mut rel = base.clone();
                    if let Some(mid) = child_src.parent().and_then(|p| p.strip_prefix(src).ok()) {
                        rel.extend(
                            mid.components()
                                .map(|c| c.as_os_str().to_string_lossy().into_owned()),
                        );
                    }
                    done.items.push((child_src.clone(), child_dest.clone()));
                    done.placements.rel_dirs.insert(child_src.clone(), rel);
                    done.tag_spans.push(group.len());
                    done.tag_changes.extend(group);
                }
            }
        }
    }
    let part = |side: TransferStepSide| HistoryEntry {
        meta: entry.meta,
        record: OperationRecord::Copy {
            src_fs: src_fs.clone(),
            dest_fs: dest_fs.clone(),
            dest_dir: dest_dir.clone(),
            items: side.items,
            placements: side.placements,
            descendant_landings: side.descendant_landings,
            src_names: side.src_names,
        },
        tag_changes: side.tag_changes,
        tag_spans: Some(side.tag_spans),
    };
    let done_is_empty = done.items.is_empty();
    finish_transfer_step(
        entry,
        part(done),
        part(rest),
        done_is_empty,
        spans_ok,
        file_op::COPY_ITEMS,
    )
}

/// The per-item slices of tag changes of the record (in the order of `tag_spans`), and whether the
/// spans were consistent. If they are not (missing, or the item count or total does not match),
/// it cannot be decided which change belongs to which item, so all slices are empty and it is
/// `false`.
fn item_tag_slices(entry: &HistoryEntry, item_count: usize) -> (bool, Vec<&[TagKeyChange]>) {
    let spans = entry
        .tag_spans
        .as_ref()
        .filter(|s| s.len() == item_count && s.iter().sum::<usize>() == entry.tag_changes.len());
    let mut offset = 0;
    let slices = (0..item_count)
        .map(|i| {
            let n = spans.map_or(0, |s| s[i]);
            let range = &entry.tag_changes[offset..offset + n];
            offset += n;
            range
        })
        .collect();
    (spans.is_some(), slices)
}

/// Decides the result from the records of both sides built by [`split_copy_redo`] /
/// [`split_move`].
///
/// If the done side is empty (only landings on existing items), an `Opaque` is stacked — stacking
/// nothing would make the immediately following operation undo an unrelated earlier operation. If
/// the spans are inconsistent, the tags of the done side are discarded and everything is put on
/// the remaining side (if the remaining side is empty there is nowhere to apply them, so they are
/// discarded). If the remaining side is empty it is `Rewritten`, otherwise `Partial`.
fn finish_transfer_step(
    entry: &HistoryEntry,
    mut done: HistoryEntry,
    mut rest: HistoryEntry,
    done_is_empty: bool,
    spans_ok: bool,
    op_type: usize,
) -> HistoryOutcome {
    if done_is_empty {
        // Reaching here happens only when there was a landing on an existing item (with a
        // descent expansion the children are on the done side).
        done = OperationRecord::Opaque { op_type }.into();
    }
    if !spans_ok {
        done.tag_changes.clear();
        done.tag_spans = None;
        // Without spans, put everything on the remaining side. If the remaining side is empty
        // (`Rewritten`) there is nowhere to apply them, so they are discarded.
        rest.tag_changes = entry.tag_changes.clone();
        rest.tag_spans = None;
    }
    if rest_is_empty(&rest) {
        return HistoryOutcome::Rewritten {
            done: Box::new(done),
        };
    }
    HistoryOutcome::Partial {
        done: Box::new(done),
        rest: Box::new(rest),
    }
}

/// The material of the record of one side (the done side or the remaining side) built by
/// [`split_copy_redo`] / [`split_move`]. `undo_placements` and `acl_snapshots` are used only by a
/// move.
#[derive(Default)]
struct TransferStepSide {
    items: Vec<(PathBuf, PathBuf)>,
    placements: ItemPlacements,
    undo_placements: ItemPlacements,
    acl_snapshots: Vec<crate::domain::acl::AclSnapshot>,
    tag_changes: Vec<TagKeyChange>,
    tag_spans: Vec<usize>,
    /// The landings of the descendants (#2781). Used only by a copy.
    descendant_landings: HashMap<PathBuf, Vec<crate::application::job_manager::DescendantLanding>>,
    /// The display name at the source (#2789; source key). Expanded children are not put in
    /// (descent into a colliding folder happens only in a shell transfer between locals — see the
    /// explanation of each split function — and the display takes the name from the path).
    src_names: HashMap<PathBuf, String>,
}

/// Whether the remaining side of [`split_copy_redo`] / [`split_move`] is empty (has no item at
/// all).
fn rest_is_empty(rest: &HistoryEntry) -> bool {
    matches!(
        &rest.record,
        OperationRecord::Copy { items, .. } | OperationRecord::Move { items, .. }
            if items.is_empty()
    )
}

/// The number of links that Undo cannot restore (created by overwriting) (#2380). 0 for anything
/// other than `Link`.
fn link_undo_overwritten_count(record: &OperationRecord) -> usize {
    match record {
        OperationRecord::Link { overwritten, .. } => overwritten.len(),
        _ => 0,
    }
}

/// The display name of `path`. `fallback` if no name can be obtained (a root, etc.).
fn name_of(path: &Path, fallback: String) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or(fallback)
}

/// Takes out only the **sources** from the recorded `(source, destination)` pairs. The side that
/// Redo (the redo of the forward run) touches.
fn srcs_of(items: &[(PathBuf, PathBuf)]) -> Vec<PathBuf> {
    items.iter().map(|(src, _)| src.clone()).collect()
}

/// Takes out only the **destinations** from the recorded `(source, destination)` pairs. The side
/// that Undo (revert / delete) touches.
fn dests_of(items: &[(PathBuf, PathBuf)]) -> Vec<PathBuf> {
    items.iter().map(|(_, dest)| dest.clone()).collect()
}

/// The display name **at the destination** for each item of a transfer record (#2789). Shown in the
/// progress of the Undo of a Copy (sending the destination to the Recycle Bin) and of the Undo of
/// a Move (return transfer), and in the target of the Undo history.
///
/// For a destination whose path speaks the real name (local, [`path_name`]) it is the last
/// component of the path — a name changed by collision avoidance (`a (2).txt`) appears only
/// there. Otherwise (Google Drive / Box / MEGA, where the last component of the boundary path is an
/// ID), it is the name given in the forward run (`placements.dest_names`), else the display name at
/// the source, else the last component of the path.
///
/// **Known limitation**: an item that landed under a name changed by collision avoidance
/// ([Keep both]'s `a (2).txt`) at a non-local destination shows up under its original name, not the
/// changed name. Only the streaming transfer (`copy_one_item`) knows the landed name, and the
/// results (`TransferUndoInfo::items`) carry only the boundary path of the destination. It falls
/// to the readable side rather than showing an ID.
fn names_at_dest(
    dest_fs: &Arc<dyn FileSystem>,
    items: &[(PathBuf, PathBuf)],
    placements: &ItemPlacements,
    src_names: &HashMap<PathBuf, String>,
) -> Vec<String> {
    items
        .iter()
        .map(|(src, dest)| {
            path_name(dest_fs, dest)
                .or_else(|| placements.dest_names.get(src).cloned())
                .or_else(|| src_names.get(src).cloned())
                .unwrap_or_else(|| name_of(dest, String::new()))
        })
        .collect()
}

/// The display name **at the source** for each item of a transfer record (#2789). Shown in the
/// progress of Redo (the redo of the forward run). The rule is the same as [`names_at_dest`] (the
/// last component if the path speaks the real name, otherwise the recorded name).
fn names_at_src(
    src_fs: &Arc<dyn FileSystem>,
    items: &[(PathBuf, PathBuf)],
    src_names: &HashMap<PathBuf, String>,
) -> Vec<String> {
    items
        .iter()
        .map(|(src, _)| {
            path_name(src_fs, src)
                .or_else(|| src_names.get(src).cloned())
                .unwrap_or_else(|| name_of(src, String::new()))
        })
        .collect()
}

/// The item list that the Undo of a Copy / Move submits (#2789). For a Copy, the destinations that
/// were created (sent to the Recycle Bin); for a Move, the destinations with the recorded
/// restore-destination placement (return transfer, #2030). In both, the name in the progress is
/// [`names_at_dest`]. Empty for a record that is not a transfer.
fn undo_transfer_sources(record: &OperationRecord) -> Vec<TransferSource> {
    match record {
        OperationRecord::Copy {
            dest_fs,
            items,
            placements,
            src_names,
            ..
        } => TransferSource::all_from(
            dests_of(items),
            names_at_dest(dest_fs, items, placements, src_names),
            dest_fs,
        ),
        // The source of the return transfer is one, "the destination file system where the created
        // items are" (that the record is reversible = a single-file-system transfer is guaranteed
        // by `build_transfer_record`, #1644).
        OperationRecord::Move {
            dest_fs,
            items,
            placements,
            undo_placements,
            src_names,
            ..
        } => placed_sources(
            dests_of(items),
            names_at_dest(dest_fs, items, placements, src_names),
            dest_fs,
            undo_placements,
        ),
        _ => Vec::new(),
    }
}

/// The item list that the Redo of a Copy / Move submits (#2789). The sources with the forward
/// placement (#1645), and the name in the progress is [`names_at_src`]. Empty for a record that is
/// not a transfer.
fn redo_transfer_sources(record: &OperationRecord) -> Vec<TransferSource> {
    match record {
        OperationRecord::Copy {
            src_fs,
            items,
            placements,
            src_names,
            ..
        }
        | OperationRecord::Move {
            src_fs,
            items,
            placements,
            src_names,
            ..
        } => placed_sources(
            srcs_of(items),
            names_at_src(src_fs, items, src_names),
            src_fs,
            placements,
        ),
        _ => Vec::new(),
    }
}

impl OperationRecord {
    /// The display name at the destination for each item of a Copy / Move (#2789.
    /// [`names_at_dest`]). Used by the target column of the Undo history. `None` for a record that
    /// is not a transfer.
    pub fn transfer_dest_names(&self) -> Option<Vec<String>> {
        match self {
            OperationRecord::Copy {
                dest_fs,
                items,
                placements,
                src_names,
                ..
            }
            | OperationRecord::Move {
                dest_fs,
                items,
                placements,
                src_names,
                ..
            } => Some(names_at_dest(dest_fs, items, placements, src_names)),
            _ => None,
        }
    }
}

/// Returns the display name (`file_name`) of each element of `paths`. Used only for the records of
/// a file system where the last component of the path speaks the real name — for transfer records
/// use [`names_at_dest`] / [`names_at_src`] (#2789).
fn file_names(paths: &[PathBuf]) -> Vec<String> {
    paths
        .iter()
        .map(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default()
        })
        .collect()
}

/// Undo（逆操作）か Redo（再適用）かの向き。投入前の対象存在チェックで参照する側が変わる（#561）。
#[derive(Clone, Copy)]
enum HistoryDirection {
    Undo,
    Redo,
}

/// スタック先頭レコードの投入前判定結果（#561）。
enum StepDecision {
    /// スタックが空（履歴端）。
    Empty,
    /// 先頭が非可逆（`is_undoable() == false`。`Opaque` のほか、可逆条件を満たさなかった
    /// `Delete` / `Rename` / `BatchRename` 等。判定は [`OperationRecord::is_undoable`]）。
    /// 古い操作を飛び越えない。
    NotReversible,
    /// 逆操作/再適用の対象がローカル上に不在。当該レコードを破棄して安全失敗する。
    TargetMissing,
    /// 実行可。投入する。
    Ready,
}

/// 投入前の存在チェックで「成功に必要なローカル対象」とその FS を返す（#561）。
///
/// Undo は逆操作が触る先（Rename=new_path、Create=created、Delete=ごみ箱内 trash_paths、
/// Copy/Move=生成 dest 群）、Redo は前向き再適用が触る元（Rename=old_path、Create=親/複製元、
/// Delete=復元済み paths、Copy/Move=src 群）を返す。`Opaque` はチェック対象外（`None`）。
fn target_paths(
    record: &OperationRecord,
    dir: HistoryDirection,
) -> Option<(&Arc<dyn FileSystem>, Vec<PathBuf>)> {
    use HistoryDirection::{Redo, Undo};
    let (dests, srcs) = (dests_of, srcs_of);
    match (record, dir) {
        (OperationRecord::Rename { fs, new_path, .. }, Undo) => Some((fs, vec![new_path.clone()])),
        (OperationRecord::Rename { fs, old_path, .. }, Redo) => Some((fs, vec![old_path.clone()])),
        (OperationRecord::Create { fs, created, .. }, Undo) => Some((fs, vec![created.clone()])),
        (OperationRecord::Create { fs, kind, .. }, Redo) => {
            // 再生成は「容れ物」が要る: Dir は親ディレクトリ、File/FromTemplate も親。
            let needed = match kind {
                CreateKind::Dir { parent }
                | CreateKind::File { parent }
                | CreateKind::FromTemplate { parent, .. } => Some(parent.clone()),
            };
            Some((fs, needed.into_iter().collect()))
        }
        // 複製（#1427）: Undo は生成物を消し、Redo は複製元が在ることを要する。
        (OperationRecord::Duplicate { fs, items, .. }, Undo) => {
            Some((fs, items.iter().map(|i| i.created.clone()).collect()))
        }
        (OperationRecord::Duplicate { fs, items, .. }, Redo) => {
            Some((fs, items.iter().map(|i| i.item.source.clone()).collect()))
        }
        // 一括フォルダー作成（#1365）: Undo は新規に作った根が在ることを要し、Redo は
        // 作成先の親が在ることを要する。
        (
            OperationRecord::CreateDirs {
                fs, created_roots, ..
            },
            Undo,
        ) => Some((fs, created_roots.clone())),
        (OperationRecord::CreateDirs { fs, parent, .. }, Redo) => Some((fs, vec![parent.clone()])),
        // ファイル一括作成（#2678）: Undo は生成物が在ることを要し、Redo は作成先が在ることを要する。
        (OperationRecord::CreateFiles { fs, created, .. }, Undo) => Some((fs, created.clone())),
        (OperationRecord::CreateFiles { fs, parent, .. }, Redo) => Some((fs, vec![parent.clone()])),
        // 仮想ごみ箱（#1434）の分は退避先（ローカル）に在ることを要する。期限切れで掃除された
        // 退避単位はここで不在になり、記録ごと破棄される（ジョブを投げて失敗し続けない）。
        // 同じ記録のシェルのごみ箱内パスは見ない——部分失敗で先に戻った分が不在になり、まだ
        // 戻せる退避の分まで記録ごと捨てることになる（シェル側の不在はジョブが失敗で返す）。
        (
            OperationRecord::Delete {
                virtual_trash: Some(v),
                ..
            },
            Undo,
        ) => Some((&v.local_fs, dests_of(&v.items))),
        (
            OperationRecord::Delete {
                fs, trash_paths, ..
            },
            Undo,
        ) => Some((fs, trash_paths.clone())),
        (OperationRecord::Delete { fs, paths, .. }, Redo) => Some((fs, paths.clone())),
        (OperationRecord::Copy { dest_fs, items, .. }, Undo) => Some((dest_fs, dests(items))),
        (OperationRecord::Copy { src_fs, items, .. }, Redo) => Some((src_fs, srcs(items))),
        (OperationRecord::Move { dest_fs, items, .. }, Undo) => Some((dest_fs, dests(items))),
        (OperationRecord::Move { src_fs, items, .. }, Redo) => Some((src_fs, srcs(items))),
        // Shortcut: Undo は生成した .lnk（dest）を削除、Redo はリンク先（src）が要る。
        (OperationRecord::Shortcut { fs, items }, Undo) => Some((fs, dests(items))),
        (OperationRecord::Shortcut { fs, items }, Redo) => Some((fs, srcs(items))),
        // リンク（#1342）: Redo はリンク先（src）が要る。Undo は事前に確かめない（#2369）——
        // Undo のジョブが項目ごとに控えと照合し、確かに無いものは片付いた扱いにする。ここで
        // 1 件の不在を理由に記録ごと捨てると、同じ記録の残りのリンク（巻き戻しで残ったか
        // 確かめられなかったリンクは実際に消えていることがある）まで取り消せなくなる。
        (OperationRecord::Link { .. }, Undo) => None,
        (OperationRecord::Link { fs, items, .. }, Redo) => {
            Some((fs, items.iter().map(|i| i.target.clone()).collect()))
        }
        // 一括リネーム（#935）: Undo は改名後の全パス、Redo は改名前の全パスが揃っている必要がある。
        (OperationRecord::BatchRename { fs, undo }, Undo) => Some((
            fs,
            undo.entries.iter().map(|e| e.new_path.clone()).collect(),
        )),
        (OperationRecord::BatchRename { fs, undo }, Redo) => Some((
            fs,
            undo.entries.iter().map(|e| e.old_path.clone()).collect(),
        )),
        // 属性/タイムスタンプ一括変更（#939）: Undo/Redo とも各項目のパスがその場に在ることが条件。
        (OperationRecord::SetAttributes { fs, items }, _) => {
            Some((fs, items.iter().map(|i| i.path.clone()).collect()))
        }
        (OperationRecord::UpdateTimestamps { fs, items }, _) => {
            Some((fs, items.iter().map(|i| i.path.clone()).collect()))
        }
        // 画像の回転（#2016）: Undo/Redo とも回したファイルがその場に在ることが条件。
        (OperationRecord::RotateImages { fs, items, .. }, _) => Some((fs, items.clone())),
        (OperationRecord::Opaque { .. }, _) => None,
    }
}

/// 逆操作/再適用の投入前に、対象がローカル FS 上に存在するか確認する（#561 堅牢化の中核）。
///
/// 外部要因で対象が消えている場合、ジョブを投入してもハード失敗し、`apply_completion` の押し戻しで
/// 同じレコードを無限リトライしてスタックが詰まる。投入前に検出して当該レコードを破棄するための判定。
/// クラウド FS（ごみ箱能力なし）は `exists()` がネットワーク I/O で UI を塞ぐため確認をスキップし
/// （`true` を返し）、従来どおりジョブ失敗経路に委ねる。存在確認のみで厳密な同一性確認はしない。
///
/// 存在確認は [`FileSystem::try_exists`](crate::domain::file_system::FileSystem::try_exists)
/// を使う。`Ok(false)`（確かに無い）だけを対象不在として
/// レコードを破棄する。`Err`（NAS の瞬断など「分からない」）はレコードを残し、従来どおりジョブ
/// 失敗経路に委ねる——失敗した Undo/Redo は `apply_completion` がレコードをスタックへ戻すので、
/// 接続が戻ってから再度 `Z` で取り消せる。`bool` の `exists` で畳むと瞬断の瞬間に履歴が恒久的に
/// 消えていた（#2140）。
fn targets_present(record: &OperationRecord, dir: HistoryDirection) -> bool {
    let Some((fs, paths)) = target_paths(record, dir) else {
        return true;
    };
    // ローカル（ごみ箱能力あり）のみ事前確認。クラウドはスキップ。
    if fs.as_shell_actionable().is_none() {
        return true;
    }
    paths.iter().all(|p| !matches!(fs.try_exists(p), Ok(false)))
}

/// move の Undo の戻し先となる「コピー元ディレクトリ」を FS 境界形で決める（#542）。
///
/// 選択経路でコピー元の親が異なる:
/// - **ListView**: 選択項目は現在ディレクトリの子なので、戻し先は現在ディレクトリ自身。
/// - **TreeView**: 選択ノード自体が move 対象なので、戻し先はその親。ツリー選択時はリストが
///   ノード自身へナビゲートしており `current_path` がノードと一致しうるため、ノードの
///   `VirtualPath::parent()` から親を導く（GD の segments も正しく辿れる）。親が取れない
///   （ルート選択等）場合は現在ディレクトリにフォールバックする。
///
/// 戻り値は転送ジョブの**宛先ディレクトリ**として source FS へ渡るので、必ず
/// [`VirtualPath::fs_boundary_path`] で落とす（#963）。`to_path_buf()` は接続型（SFTP / FTP /
/// WebDAV / S3）で**正規 URL**、アーカイブで `書庫.zip\内部パス` を返すため、そのまま渡すと
/// `sftp://user@host/upload` をサーバーパスとして送ることになる（#870 と同じ形。PR #1555 レビュー指摘）。
/// ローカル・ID ベース（GD は実フォルダー ID）では両者は同値なので挙動は変わらない。
pub(crate) fn source_parent_dir(
    focused: FocusedPane,
    current_path: &VirtualPath,
    tree_selected: Option<&VirtualPath>,
) -> PathBuf {
    source_parent_location(focused, current_path, tree_selected).fs_boundary_path()
}

/// 出所ディレクトリの**ロケーション**（#1319）。[`source_parent_dir`] はこれを FS 境界形へ
/// 落としたもの。
///
/// タグの同一性キーは境界パスからは組めない——接続型 FS の境界形は `/home/alice` で、
/// 正規 URL（`sftp://host/home/alice`）と別物だから。落とす前の値が要るのはそのため。
pub(crate) fn source_parent_location(
    focused: FocusedPane,
    current_path: &VirtualPath,
    tree_selected: Option<&VirtualPath>,
) -> VirtualPath {
    match focused {
        FocusedPane::TreeView => tree_selected
            .and_then(tree_node_parent_location)
            // セクション疑似ルート（cloud:// 等, #656）が親になるルート級ノードは、
            // 実 FS ディレクトリを戻し先にできないため現在ディレクトリへフォールバックする。
            .unwrap_or_else(|| current_path.clone()),
        FocusedPane::ListView => current_path.clone(),
    }
}

/// ツリーのノードの**親フォルダーのロケーション**（#542 / #2086）。
///
/// セクション疑似ルート（`drives://` / `cloud://` 等, #656）が親になるルート級ノードは、
/// 実 FS のディレクトリを親にできないので `None`。
pub(crate) fn tree_node_parent_location(node: &VirtualPath) -> Option<VirtualPath> {
    node.parent().filter(|p| {
        // サーバーだけの UNC（`\\server`）とシェルの「ネットワーク」ノードも実フォルダーでは
        // ないので戻し先にしない（UNC 共有ルートの親がサーバーになった, #1489）。
        !matches!(p, VirtualPath::Shell(s) if s == crate::domain::virtual_path::NETWORK_SHELL_PARSING_NAME)
            && !matches!(p, VirtualPath::Physical(pb)
                if pb.to_string_lossy().contains("://")
                    || crate::domain::virtual_path::unc_server_root(pb).is_some())
    })
}

/// 転送の項目列を、記録した配置ごと組み直す（#1645 / #1479 / #2030）。`paths` を引ける形で
/// `placements` を渡すこと（前向きなら出所パス、戻し転送なら宛先パス）。
///
/// **配置まで復元する。** `dest_dir` だけを渡すと階層再現の Redo が平坦化し、集中複写の Redo は
/// 元の名前へ戻る。どちらも別フォルダーの同名ファイルが 1 つの宛先で衝突する——この機能が防ぐ
/// はずのものが Redo でだけ起きる。戻し転送（#2030）でも同じで、配置を載せないと階層に散って
/// いた n 件が 1 か所へ畳んだ名前で吐き出される。記録に無いパス（従来の転送）は空のまま
/// ＝宛先直下・そのパスの名前。
///
/// `names` は `paths` と同順の進捗用の表示名（#2789。[`names_at_src`] / [`names_at_dest`]）。
/// パスの末尾からは作らない——ID ベース FS では末尾が ID で、進捗に ID が出る。
fn placed_sources(
    paths: Vec<PathBuf>,
    names: Vec<String>,
    fs: &Arc<dyn FileSystem>,
    placements: &ItemPlacements,
) -> Vec<TransferSource> {
    TransferSource::all_from(paths, names, fs)
        .into_iter()
        .map(|source| {
            let rel = placements
                .rel_dirs
                .get(&source.path)
                .cloned()
                .unwrap_or_default();
            let dest_name = placements.dest_names.get(&source.path).cloned();
            source.with_rel_segments(rel).with_dest_name(dest_name)
        })
        .collect()
}

/// 降下集約（#1984）を含む転送の**前向きの配置**（Redo 用）を実績から写す（#2033）。
///
/// 材料は展開時（`expand_descended`）に積まれた [`DescendedPlacement`]。投入時の
/// [`PendingTransfer::placements`] では引けない——あちらのキーは**展開前のフォルダー**で、
/// `items` の `src` は**展開後のファイル**なので必ず miss し、畳んだ名前を失って宛先直下へ
/// 平坦化する（#1645 の「記録・逆操作・再適用の 3 つを数える」）。
///
/// **実績に無い項目が 1 件でもあれば `None`。** ジョブが運んだのに配置を持ち帰らなかった
/// （＝この経路を通っていない）ということなので、導けたことにしない。
fn descended_forward(
    items: &[(PathBuf, PathBuf)],
    placements: &HashMap<PathBuf, DescendedPlacement>,
) -> Option<ItemPlacements> {
    let mut forward = ItemPlacements::default();
    for (src, _) in items {
        let placed = placements.get(src)?;
        if !placed.dest_rel_dir.is_empty() {
            forward
                .rel_dirs
                .insert(src.clone(), placed.dest_rel_dir.clone());
        }
        if let Some(name) = &placed.dest_name {
            forward.dest_names.insert(src.clone(), name.clone());
        }
    }
    Some(forward)
}

/// 降下集約（#1984）を含む move の**戻し先の配置**を実績から写す（#2030 / #2033）。
/// キーは宛先パスで、値は `src_parent` から元の親までのセグメント列と元の名前。
///
/// # 綴りを割って導かない
///
/// #2030 はここを実績パスの `strip_prefix` で導いていたが、それが成立するのは**境界パスの
/// セグメントが復号済みの実名である FS だけ**だった。倒れ方が 2 通りあり、どちらも
/// `None`（＝非可逆）へ倒すしかなかった:
///
/// - **フラット id のクラウド**（`gdrive://{id}` / `box://{id}`）… 境界形が末尾の id 単体なので
///   親子に包含関係が無く、`strip_prefix` が必ず外れる。
/// - **https:// URL のクラウド**（SharePoint / OneDrive / Dropbox）… 割れはするが、割れた
///   セグメントが**パーセントエンコード済みで実名ではない**（`Photo Album` は `Photo%20Album`）。
///   これを実名として `ensure_dest_subdir` へ渡すと Graph は**その綴りのフォルダーを作って
///   成功を返す**——「戻せない」より悪い「別の場所へ戻して成功を名乗る」になる。
///
/// **綴りを割るのをやめ、実名を実績として運ぶ形にした**（#2033）。展開時に FS が返した名前を
/// [`DescendedPlacement::origin`] がそのまま持っているので、境界パスの綴りを一度も読まない
/// ——上の 2 つはどちらも同じ経路で扱える。
///
/// 導けない項目（[`DescendedPlacement::origin`] が `None`）が 1 件でもあれば `None`。半端に
/// 導いた場所へ戻すのは、戻さないより悪い。判断の材料と理由は
/// `job_manager::flatten_descend::origin_of` に 1 か所だけ置いてある。
fn descended_backward(
    items: &[(PathBuf, PathBuf)],
    placements: &HashMap<PathBuf, DescendedPlacement>,
) -> Option<ItemPlacements> {
    let mut backward = ItemPlacements::default();
    for (src, dest) in items {
        let origin = placements.get(src)?.origin.as_ref()?;
        if !origin.rel_dir.is_empty() {
            backward
                .rel_dirs
                .insert(dest.clone(), origin.rel_dir.clone());
        }
        backward
            .dest_names
            .insert(dest.clone(), origin.name.clone());
    }
    Some(backward)
}

/// copy の記録が持つ**前向きの配置**を決める（#2033）。
///
/// 降下集約（#1984）を含む copy でも Redo は配置を要る——投入時の
/// [`PendingTransfer::placements`] のキーは**展開前のフォルダー**なので、展開後のファイルでは
/// 引けずに Redo だけが宛先直下へ元の名前で落ちる（別フォルダーの同名ファイルが 1 つの宛先で
/// 衝突する＝この機能が防ぐはずのもの）。move 側は #2030 が直したが、copy 側はそのままだった。
///
/// **導けなくても記録は落とさない**（move との違い）。copy の Undo は生成物をごみ箱送りする
/// だけで戻し先を要さないので、失われるのは Redo の配置だけ——そこで `Opaque` へ倒すと、
/// 取り消せるはずのコピーまで履歴から消える。
fn copy_placements(
    descended: bool,
    forward: ItemPlacements,
    items: &[(PathBuf, PathBuf)],
    placements: &HashMap<PathBuf, DescendedPlacement>,
) -> ItemPlacements {
    if !descended {
        return forward;
    }
    descended_forward(items, placements).unwrap_or(forward)
}

/// move の記録が持つ 2 つの配置（前向き / 戻し先）を決める（#2030 / #2033）。**どちらか片方でも
/// 導けなければ `None`** で、呼び出し側はそれを非可逆へ倒す。
///
/// 降下集約（#1984）を含まない転送は投入時の値をそのまま通し、戻し先は空＝従来の戻し方
/// （`src_parent` の直下へ宛先で名乗っていた名前のまま）。**そこへ導出を課してはいけない**
/// ——パスの包含関係を持たないフラット id のクラウドでは普通の move まで非可逆へ落ちる。
fn transfer_placements(
    descended: bool,
    forward: ItemPlacements,
    items: &[(PathBuf, PathBuf)],
    placements: &HashMap<PathBuf, DescendedPlacement>,
) -> Option<(ItemPlacements, ItemPlacements)> {
    if !descended {
        return Some((forward, ItemPlacements::default()));
    }
    Some((
        descended_forward(items, placements)?,
        descended_backward(items, placements)?,
    ))
}

/// 記録の項目ごとの出所での表示名を決める（#2789）。降下集約（#1984）で展開された項目は投入時の
/// 名前（キーが展開前のフォルダー）では引けないので、展開時に FS が返した実名
/// （[`DescendOrigin::name`](crate::domain::file_system::DescendOrigin::name)）を先に見る。
/// どちらも無い項目は載せない（表示はパスの末尾へ落ちる）。
fn record_src_names(
    items: &[(PathBuf, PathBuf)],
    submitted: &HashMap<PathBuf, String>,
    descended: &HashMap<PathBuf, DescendedPlacement>,
) -> HashMap<PathBuf, String> {
    items
        .iter()
        .filter_map(|(src, _)| {
            descended
                .get(src)
                .and_then(|p| p.origin.as_ref())
                .map(|o| o.name.clone())
                .or_else(|| submitted.get(src).cloned())
                .map(|name| (src.clone(), name))
        })
        .collect()
}

/// 移動の後始末（#2029）が消した出所フォルダーを、記録の [`RemovedDir`] へ写す（#2784）。
/// `rel_dir` は `src_parent` からの階層 `[top_name] + sub_dirs`。
fn removed_dirs_of(sources: &[crate::application::job_manager::RemovedSource]) -> Vec<RemovedDir> {
    sources
        .iter()
        .map(|r| RemovedDir {
            path: r.path.clone(),
            rel_dir: std::iter::once(r.top_name.clone())
                .chain(r.sub_dirs.iter().cloned())
                .collect(),
        })
        .collect()
}

/// `PendingTransfer` と完了時の `TransferUndoInfo` から Copy/Move レコードを確定する（#560）。
///
/// 可逆条件を満たさない場合は記録のみの `Opaque` を返す。move は同一 FS（ごみ箱能力あり,
/// #560）と FS 跨ぎ（戻し転送で取り消し, #542）の双方が可逆で、戻し先には投入時に捕捉した
/// `src_dir` を使う。copy は宛先が生成物を戻せるごみ箱へ送れる FS（[`restores_deleted_items`]）
/// なら出所の FS を問わず可逆（#2781）。WindowState を介さない純粋ロジック。
fn build_transfer_record(
    pt: PendingTransfer,
    undo_info: Option<TransferUndoInfo>,
) -> OperationRecord {
    let opaque = OperationRecord::Opaque {
        op_type: if pt.is_move {
            file_op::MOVE_ITEMS
        } else {
            file_op::COPY_ITEMS
        },
    };

    let Some(info) = undo_info else {
        return opaque;
    };
    // 完全コピー＆上書きゼロ（clean）かつ宛先が判明していること。上書き・部分失敗・捕捉漏れ等は
    // 記録のみ（上書きは OS 任せで旧内容を失い Undo 復元できないため非可逆, #576）。
    if !info.clean || info.items.is_empty() {
        return opaque;
    }

    let items = info.items;
    // 後始末で消えた出所フォルダー（#2784）。移動でしか埋まらない。
    let removed_dirs = removed_dirs_of(&info.removed_sources);
    // 調整前のアクセス権（#1583）。移動でしか埋まらず、設定が既定なら空。
    let acl_snapshots = info.acl_snapshots;
    // 配下の着地（#2781）。コピーの Redo が MEGA の配下のタグを付け替える材料。
    let descendant_landings = info.descendant_items;
    // 降下集約（#1984）で展開された項目ごとの配置（#2033）。降下を含まない転送では空。
    let descended_placements = info.descended_placements;
    // 出所での表示名（#2789）。Undo / Redo の進捗と取り消し履歴の対象に出す。
    let src_names = record_src_names(&items, &pt.src_names, &descended_placements);
    // 出所が複数 FS にまたがる転送（合成一覧, #1644）は逆操作の出所 FS が定まらないので非可逆。
    let Some(src_fs) = pt.src_fs else {
        return opaque;
    };
    let same_fs = is_same_filesystem(src_fs.as_ref(), pt.dest_fs.as_ref());
    if pt.is_move {
        // 出所が残った move（変換して書き出した項目を含む #1874）は、成功で返っても「宛先はできたが
        // 出所も残る」中間状態。dest を出所へ戻す Undo が現存する出所と衝突するため非可逆にする
        // （#2543）。失敗経路（`build_partial_transfer_record`）と同じ規則——`clean` は変換で落ちない
        // ので、ここで見ないと可逆 Move が積まれ、Undo が `.docx` をまだ在る Google ドキュメントの
        // 隣へ戻そうとする。
        if info.move_source_retained {
            return opaque;
        }
        // 同一 FS（#560）はごみ箱能力（ローカル）を要件とする。FS跨ぎ（#542）は逆 move が
        // 「戻し転送 → 戻せた項目のみ削除」の cross_fs 経路（`request_move_items` が自動選択）を
        // 通り、ごみ箱能力に依存せず双方向（local⇔cloud）で安全に取り消せるため許可する。
        // 別アカウント間も `is_same_filesystem == false` で同経路を通る。
        if same_fs && pt.dest_fs.as_shell_actionable().is_none() {
            return opaque;
        }
        // 戻し先が一意に定まらない（複数親の外部 move, #588）ときは非可逆。
        let Some(src_parent) = pt.src_dir else {
            return opaque;
        };
        let Some((placements, undo_placements)) =
            transfer_placements(pt.descended, pt.placements, &items, &descended_placements)
        else {
            return opaque;
        };
        OperationRecord::Move {
            src_fs,
            dest_fs: pt.dest_fs,
            dest_dir: pt.dest_dir,
            items,
            // 戻し先は投入時に捕捉した実ディレクトリ。ID ベース FS（GD）でも親フォルダーを
            // 正しく指すため、cloud→local 方向の Undo でも元の場所へ復元できる（#542）。
            src_parent,
            placements,
            undo_placements,
            acl_snapshots,
            verify: pt.verify,
            src_names,
            removed_dirs,
        }
    } else {
        // copy の Undo は生成した dest を宛先 FS のごみ箱へ送るだけで、出所を要さない（#2781）。
        // 要件は宛先の削除がごみ箱送りであること——シェルのごみ箱（ローカル）か、戻せるサーバー
        // 側ごみ箱（Google Drive・OneDrive 個人用・業務用・SharePoint（#2750）・Box・Dropbox・MEGA）。
        // 削除が恒久になる宛先
        // （SFTP / FTP / WebDAV / S3 / WPD）は非可逆のまま。`supports_permanent_delete` では
        // 判定しない——既定の `false` は「保証できない」で、恒久削除の WPD も `false` を返す。
        // 仮想ごみ箱（#1434）も使わない（`request_delete_items` が Undo の削除を退避しない理由）。
        if !restores_deleted_items(&pt.dest_fs) {
            return opaque;
        }
        let placements =
            copy_placements(pt.descended, pt.placements, &items, &descended_placements);
        OperationRecord::Copy {
            src_fs,
            dest_fs: pt.dest_fs,
            dest_dir: pt.dest_dir,
            items,
            placements,
            descendant_landings,
            src_names,
        }
    }
}

/// 途中失敗した copy/move（#544）の「完了済みの可逆な部分集合」から手動 Undo 用の
/// Copy/Move レコードを組む。`build_transfer_record` と異なり `clean` を要求しない（失敗時は
/// 常に非 clean だが、`info.items` は完全コピー済みのトップレベル項目のみを含むため）。
/// 無人モードの降下は実績に降りた子を載せるが、それは `overwrote` が立つ（#2528）ので下の
/// 抑止で落ちる。
///
/// Explorer 準拠で部分結果は保持し、取り消したいユーザーが `Z`（Undo）で消せるようにするのが目的。
/// 安全のため上書きを伴った操作（`overwrote`）は対象外とする（上書きで消えた旧ファイルの復元は
/// Phase 2）。可逆条件（copy=宛先の削除がごみ箱送り／move=同一 FS はごみ箱能力／FS 跨ぎは戻し転送で
/// 可）を満たさない、または完了済み項目が無いときは `None`（記録せず古い Undo を塞がない）。
/// WindowState を介さない純粋ロジック。
fn build_partial_transfer_record(
    pt: PendingTransfer,
    undo_info: Option<TransferUndoInfo>,
) -> Option<OperationRecord> {
    let info = undo_info?;
    if info.items.is_empty() || info.overwrote {
        return None;
    }
    let items = info.items;
    // 後始末で消えた出所フォルダー（#2784）。規約は `build_transfer_record` と同じ。
    let removed_dirs = removed_dirs_of(&info.removed_sources);
    // 途中失敗した転送でも、**そこまでに書き換えたぶんの**アクセス権は持ち帰る（#1583）。
    // 落とすと、部分 Undo が「移動は戻したのに権限は調整されたまま」を残す。
    let acl_snapshots = info.acl_snapshots;
    // 配下の着地（#2781）。規約は `build_transfer_record` と同じ。
    let descendant_landings = info.descendant_items;
    // 降下集約（#1984）で展開された項目ごとの配置（#2033）。規約は `build_transfer_record` と同じ。
    let descended_placements = info.descended_placements;
    // 出所での表示名（#2789）。規約は `build_transfer_record` と同じ。
    let src_names = record_src_names(&items, &pt.src_names, &descended_placements);
    // 出所が複数 FS にまたがる転送（合成一覧, #1644）は逆操作の出所 FS が定まらないので記録しない。
    let src_fs = pt.src_fs?;
    let same_fs = is_same_filesystem(src_fs.as_ref(), pt.dest_fs.as_ref());
    if pt.is_move {
        // 出所削除に失敗した move は「コピー済みだが出所も残る」中間状態。dest を出所へ戻す
        // Undo が現存する出所と衝突するため記録しない（#544 Phase 2, 中間状態を放置せず安全停止）。
        if info.move_source_retained {
            return None;
        }
        // 同一 FS の戻し move はごみ箱能力を要さないが、`build_transfer_record` と整合させ
        // 同一 FS かつごみ箱能力なし（クラウド同士）は対象外にする。FS 跨ぎは #542 経路で可。
        if same_fs && pt.dest_fs.as_shell_actionable().is_none() {
            return None;
        }
        // 戻し先が一意に定まらない（複数親の外部 move, #588）ときは記録しない。
        let src_parent = pt.src_dir?;
        // 降下集約（#1984）の扱いは `build_transfer_record` と同じ規則で（#2030 / #2033）。
        // 部分実行でも項目ごとの戻し先は要り、導けなければ記録しない。
        let (placements, undo_placements) =
            transfer_placements(pt.descended, pt.placements, &items, &descended_placements)?;
        Some(OperationRecord::Move {
            src_fs,
            dest_fs: pt.dest_fs,
            dest_dir: pt.dest_dir,
            items,
            src_parent,
            placements,
            undo_placements,
            acl_snapshots,
            verify: pt.verify,
            src_names,
            removed_dirs,
        })
    } else {
        // copy の可逆条件は `build_transfer_record` と同じ（宛先の削除がごみ箱送り, #2781）。
        if !restores_deleted_items(&pt.dest_fs) {
            return None;
        }
        let placements =
            copy_placements(pt.descended, pt.placements, &items, &descended_placements);
        Some(OperationRecord::Copy {
            src_fs,
            dest_fs: pt.dest_fs,
            dest_dir: pt.dest_dir,
            items,
            placements,
            descendant_landings,
            src_names,
        })
    }
}

/// 履歴の 1 段。操作そのものと、**その操作が実際に動かしたタグの付与**（#1319）。
///
/// タグの変更を記録に載せるのは、Undo / Redo の投入経路（[`UndoController::submit_reverse`] /
/// [`submit_forward`](UndoController::submit_forward)）が前向きの合流点
/// （`FileOperationController::submit_transfer` など）を**通らない**から。そこで逆向きの
/// キー導出をもう一度書くと、経路の数だけ取りこぼしが再発する。動かした対をそのまま覚えて
/// おけば、逆適用は [`TagKeyChange::revert`] を当てるだけで済む（FS の形の知識が要らない）。
#[derive(Clone)]
pub struct HistoryEntry {
    pub record: OperationRecord,
    /// この操作が付け替え／複写／消去したタグの付与。追従の対象が無ければ空。
    pub tag_changes: Vec<TagKeyChange>,
    /// `BatchRename` の `undo.entries`（#2358）・`Move` / `Copy` の `items`（#2496 / #2495）と 1 対 1・同順で、
    /// 各項目が `tag_changes` のうち何件を占めるか（連続区間。合計は `tag_changes.len()`）。
    /// それ以外の記録・不明のときは `None`。キー名の照合では、配下だけタグ付きの項目（頂点の変更が無い）や検索結果の
    /// 同名を区別できないので、前向きに記録する時点で項目ごとの件数を残す。
    pub tag_spans: Option<Vec<usize>>,
    /// 履歴の中での同一性と記録時刻（#1463）。値を振るのは `undo_stack` へ**新しく**積む
    /// [`UndoState::push_undo`] だけで、記録を組み立てる側は控えを運ぶだけ（取り消しに
    /// 失敗して戻る記録・部分失敗の残りは元の値のまま [`UndoState::reinsert_undo`] で戻る）。
    pub meta: EntryMeta,
}

/// 履歴の 1 段の同一性と記録時刻（#1463）。
///
/// `id` は `undo_stack` へ新しく積むたびに単調に増える。**`undo_stack` は常に `id` の昇順**
/// ——任意選択 Undo で途中の段を抜き出しても、失敗して戻る段は `id` で元の位置へ差し戻す。
/// 既定値（`id == 0`・時刻なし）は「まだ積まれていない」記録の印で、テストが直に積んだ段も
/// これになる。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EntryMeta {
    pub id: u64,
    /// `undo_stack` へ積んだ時刻（操作が完了した時刻。Redo なら再適用が完了した時刻）。
    pub recorded_at: Option<chrono::DateTime<chrono::Local>>,
}

impl From<OperationRecord> for HistoryEntry {
    fn from(record: OperationRecord) -> Self {
        Self {
            record,
            tag_changes: Vec::new(),
            tag_spans: None,
            meta: EntryMeta::default(),
        }
    }
}

impl HistoryEntry {
    /// この段が現在 Undo 可能か。判断材料は操作そのものだけで、タグの実績は関係しない
    /// （タグの付け替えは可逆性を増やしも減らしもしない）。
    pub fn is_undoable(&self) -> bool {
        self.record.is_undoable()
    }
}

/// 投入済みジョブ（`JobId`）が Undo/Redo 履歴のどの遷移に属するかを示す。
/// 完了通知受信時にこの文脈を見てスタック間でレコードを移動する。
pub enum JobHistoryContext {
    /// 通常の前向き操作。成功で `undo_stack` に push し、`redo_stack` をクリアする。
    Forward(OperationRecord),
    /// copy/move の前向き操作（#560）。成功時に完了通知の実宛先（`TransferUndoInfo`）と
    /// 突き合わせて Copy/Move か Opaque を確定し `undo_stack` へ push、`redo_stack` をクリアする。
    ForwardTransfer(PendingTransfer),
    /// delete の前向き操作（#563）。成功時に完了通知のごみ箱内パス（`TransferUndoInfo`）と
    /// 突き合わせて可逆/非可逆の Delete を確定し `undo_stack` へ push、`redo_stack` をクリアする。
    ForwardDelete(PendingDelete),
    /// 新規ファイル作成の前向き操作（#1079）。成功時に完了通知の生成パス（`TransferUndoInfo`）と
    /// 突き合わせて `Create` を確定し `undo_stack` へ push、`redo_stack` をクリアする。
    ForwardCreateFile(PendingCreateFile),
    /// 複製の前向き操作（#1427）。**成否に関わらず**完了通知の実績（`TransferUndoInfo`）と
    /// 突き合わせ、実際に作れた分だけの `Duplicate` を `undo_stack` へ push する。複数選択では
    /// 1 件ずつ独立に成否が決まるので、部分失敗でも作れた分を 1 バッチとして取り消せるように
    /// するため（一括リネームと同じ扱い）。
    ForwardDuplicate(PendingDuplicate),
    /// 一括フォルダー作成の前向き操作（#1365）。**成否に関わらず**完了通知の実績
    /// （`TransferUndoInfo.items` = 新規に作った根）があれば `CreateDirs` を `undo_stack` へ
    /// push する。部分失敗・キャンセルでも作れた分を 1 バッチとして取り消せるようにするため。
    ForwardCreateDirs(PendingCreateDirs),
    /// ファイル一括作成の前向き操作（#2678）。**成否に関わらず**完了通知の実績（作ったファイル）が
    /// あれば `CreateFiles` を `undo_stack` へ push する（一括フォルダー作成と同じ理由）。
    ForwardCreateFiles(PendingCreateFiles),
    /// リンク作成の前向き操作（#1342）。**成否に関わらず**完了通知の実績（`TransferUndoInfo`）と
    /// 突き合わせ、作れた分だけの `Link` を `undo_stack` へ push する。上書きして作った分は
    /// `Link` から外して名前だけ持ち（`overwritten`）、残りが無ければ `Opaque` を積む（#2380）。
    ForwardLink(PendingLink),
    /// 一括リネームの前向き操作（#935）。**成否に関わらず**完了通知の実績（`TransferUndoInfo`）と
    /// 突き合わせ、実際に改名できた分だけの `BatchRename` を `undo_stack` へ push する。
    /// 途中キャンセル・部分失敗でも成功分を 1 バッチとして取り消せるようにするため。
    ForwardBatchRename(PendingBatchRename),
    /// 属性/タイムスタンプ一括変更の前向き操作（#939）。**成否に関わらず**完了通知の実績
    /// （`TransferUndoInfo` = 実際に適用できたパス）と突き合わせ、その subset だけの
    /// `SetAttributes` / `UpdateTimestamps` を `undo_stack` へ push する。途中キャンセル・
    /// 部分失敗でも適用済み分を正確に取り消せるようにするため。
    ForwardBulkChange(OperationRecord),
    /// Undo の逆操作。成功で `redo_stack` へ、失敗で `undo_stack` へ戻す。
    Undo(HistoryEntry),
    /// Redo の再適用。成功で `undo_stack` へ、失敗で `redo_stack` へ戻す。
    Redo(HistoryEntry),
}

/// Undo/Redo の状態。`UIState` が 1 つ保持する。
#[derive(Default)]
pub struct UndoState {
    pub undo_stack: Vec<HistoryEntry>,
    pub redo_stack: Vec<HistoryEntry>,
    /// 投入中ジョブの履歴文脈。完了通知で参照して解決する。
    pub pending: HashMap<JobId, JobHistoryContext>,
    /// 投入中ジョブのタグ追従計画（#1319）。完了通知で**実績と突き合わせて**確定する。
    ///
    /// `pending` と別の表にしてあるのは、履歴文脈を持たない投入（恒久削除は `Opaque` として
    /// 積まれるので `pending` に載らない, #1758）にも追従が要るため。
    pub tag_follow: HashMap<JobId, TagFollowPlan>,
    /// 最後に振った [`EntryMeta::id`]（#1463）。0 は「未採番」の印なので 1 から振る。
    last_id: u64,
    /// 実行中の任意選択 Undo（#1463）。`None` ＝ 走っていない。
    pub selective: Option<selective::SelectiveUndo>,
}

impl UndoState {
    /// 新しく `undo_stack` の先頭へ積む（前向きの完了・やり直しの完了, #1463）。ここで
    /// [`EntryMeta`] を振り直すので、`undo_stack` は常に `id` の昇順になる。
    fn push_undo(&mut self, mut entry: HistoryEntry) {
        self.last_id += 1;
        entry.meta = EntryMeta {
            id: self.last_id,
            recorded_at: Some(chrono::Local::now()),
        };
        self.undo_stack.push(entry);
    }

    /// 取り消しに失敗した段・部分失敗の残りを、**元の `id` の位置へ**差し戻す（#1463）。
    ///
    /// 先頭へ積み直す形だと、任意選択 Undo で途中から抜いた段が新しい操作の上に来る。
    /// そうなると次の `Z` がそれを先に取り消し、依存の判定（新しい操作が同じ項目を変えて
    /// いないか）も逆向きに読まれる。`Z` で先頭から抜いた段は元々先頭なので、従来どおり
    /// 先頭へ戻る——ただし取り消しの最中に別の前向き操作が積まれたときは、その下へ戻る
    /// （完了順でなく操作順を保つ）。
    fn reinsert_undo(&mut self, entry: HistoryEntry) {
        let id = entry.meta.id;
        let at = self.undo_stack.partition_point(|e| e.meta.id <= id);
        self.undo_stack.insert(at, entry);
    }

    /// 完了したジョブの履歴文脈を解決し、成否に応じてスタック間でレコードを移動する。
    /// 当該ジョブが履歴に関与していれば（pending を消費したら）`true` を返す。無関係なら
    /// `false`（呼び出し側が非可逆操作の記録判断に使う）。WindowState を介さない純粋ロジック。
    ///
    /// `tag_changes` はこの操作が実際に動かしたタグの付与（#1319）。**前向きの記録にだけ**
    /// 載る——Undo / Redo は積み直すレコードが既に自分の分を持っており、逆適用そのものは
    /// 呼び出し側（[`UndoController::handle_completion`]）がストアへ当てる。
    ///
    /// **テスト専用**（#2358）。本番の完了は [`Self::apply_completion_with_tag_spans`] を通す
    /// ——こちらは一括リネームの項目ごとのタグ件数を渡さないので、本番で呼ぶと `tag_spans` が
    /// 記録されず、部分失敗した Undo / Redo でタグを項目ごとに分けられなくなる。
    #[cfg(test)]
    pub fn apply_completion(
        &mut self,
        job_id: JobId,
        success: bool,
        undo_info: Option<TransferUndoInfo>,
        tag_changes: Vec<TagKeyChange>,
    ) -> bool {
        self.apply_completion_with_tag_spans(job_id, success, undo_info, tag_changes, None)
    }

    /// [`apply_completion`](Self::apply_completion) に、項目ごとのタグ変更件数
    /// （`(実績の左, 件数)`）を足した本体。`BatchRename`（#2358）と `Move` / `Copy`（#2496 /
    /// #2495）の前向き記録だけが使い、[`HistoryEntry::tag_spans`] へ項目と同順に整列して載せる。
    pub fn apply_completion_with_tag_spans(
        &mut self,
        job_id: JobId,
        success: bool,
        undo_info: Option<TransferUndoInfo>,
        tag_changes: Vec<TagKeyChange>,
        tag_spans: Option<Vec<(PathBuf, usize)>>,
    ) -> bool {
        let Some(ctx) = self.pending.remove(&job_id) else {
            return false;
        };
        let entry = |record: OperationRecord| HistoryEntry {
            meta: EntryMeta::default(),
            record,
            tag_changes: tag_changes.clone(),
            tag_spans: None,
        };
        // 項目ごとに分ける部分失敗を持つ記録（一括リネーム・移動・コピー）は、区切りも一緒に積む。
        let entry_with_spans = |record: OperationRecord| HistoryEntry {
            meta: EntryMeta::default(),
            tag_spans: record_tag_spans(&record, tag_spans.as_deref(), tag_changes.len()),
            ..entry(record)
        };
        match ctx {
            JobHistoryContext::Forward(record) => {
                if success {
                    // 単独リネーム（#2353）と新規フォルダー（#2344）は実宛先で確定する
                    // （それ以外は素通し）。
                    let record = build_rename_record(record, undo_info.as_ref());
                    let record = build_create_dir_record(record, undo_info.as_ref());
                    self.push_undo(entry(record));
                    // 新規前向き操作で redo 系列は無効化する（標準的な undo セマンティクス）。
                    self.redo_stack.clear();
                } else if left_template_behind(&record, undo_info.as_ref()) {
                    // テンプレートからの作成（#884）が失敗しても、作りかけを消せずに残したなら
                    // （ジョブが実績へ載せる）その生成物を記録する。積まないと変更が履歴から漏れ、
                    // 次の Undo が 1 つ前の別の操作を取り消す（PR#2694 レビュー P2 の再指摘）。
                    self.push_undo(entry(record));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardTransfer(pt) => {
                if success {
                    // 実宛先から可逆なら Copy/Move、不可逆なら Opaque を積む（厳密逆順を維持）。
                    self.push_undo(entry_with_spans(build_transfer_record(pt, undo_info)));
                    self.redo_stack.clear();
                } else {
                    // 失敗でも実ファイルが部分的に変更されたか（完了済み項目／上書き／move 出所残存）。
                    // 可逆レコードを作れない失敗（cross-FS copy・上書きあり・move_source_retained）でも、
                    // 実変更が残るなら新たな前向き変更として redo 系列を無効化する。これを怠ると直前の
                    // Undo 後にこの失敗を挟んだとき古い Redo が不整合な状態に対して実行可能なまま残る。
                    //
                    // `changed_any` は `items` に載らない実変更（#2633）——途中で失敗した項目が宛先に
                    // 作ったフォルダー・書いた子。最初の項目で失敗すると他の印はどれも立たない。
                    let mutated = undo_info.as_ref().is_some_and(|i| {
                        !i.items.is_empty()
                            || i.overwrote
                            || i.move_source_retained
                            || i.changed_any
                    });
                    if let Some(record) = build_partial_transfer_record(pt, undo_info) {
                        // 完了済みの可逆な部分集合は手動 Undo（`Z`）で取り消せるよう記録する
                        // （#544, Explorer 準拠: 部分結果は保持し取り消しはユーザー起動）。可逆なレコードが
                        // 得られたときのみ積み、Opaque は積まない（古い Undo を塞がない）。
                        self.push_undo(entry_with_spans(record));
                        self.redo_stack.clear();
                    } else if mutated {
                        // 可逆レコードは作らないが実変更は残った。履歴の分岐破壊を防ぐため redo のみ無効化。
                        self.redo_stack.clear();
                    }
                }
            }
            JobHistoryContext::ForwardDelete(pd) => {
                // **成功・部分失敗のいずれでも、実際に消えた分を 1 バッチとして記録する**
                // （#1764）。成功時のみ記録にすると、2 件中 1 件がロックで残った削除が履歴に
                // 載らず、直後の `Z` が一つ前の無関係な操作を取り消す（#1720 / #1758 と同じ
                // 失敗条件）。逆に全件を記録すると、消えなかった項目まで Redo で消してしまう。
                //
                // 転送の失敗経路が `Opaque` を積まない（古い Undo を塞がない）のと分かれるのは、
                // **削除は取り返しがつかない側**だから（#541 の柱 / #1758）。
                // 1 件も消えなかった失敗は積まない（実変更が無いので履歴に載せる理由がない）。
                // 空のレコードを積むと `Z` が「取り消せません」で 1 段消費し、その手前の操作へ
                // 届かなくなる。成功は実績の有無に関わらず積む——通知を載せない経路でも
                // 操作は起きている。
                if success || deleted_something(&undo_info) {
                    self.push_undo(entry(build_delete_record(pd, undo_info)));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardCreateFile(pc) => {
                if success {
                    // 実際に作られたパスから Create を確定して積む（実績が無ければ Opaque）。
                    self.push_undo(entry(build_create_file_record(pc, undo_info)));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardDuplicate(pd) => {
                // 成功・部分失敗・キャンセルのいずれでも、実際に作れた分があれば 1 バッチとして
                // 記録する（#1427）。成功時のみ記録にすると、5 件中 4 件だけ作れた状態が履歴に
                // 載らず、次の Undo が「その 1 つ前の操作」を取り消してしまう（厳密逆順の破れ）。
                if let Some(record) = build_duplicate_record(pd, undo_info) {
                    self.push_undo(entry(record));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardCreateDirs(pc) => {
                // 成功・部分失敗・キャンセルのいずれでも、新規に作れた根があれば記録する
                // （#1365）。成功時のみ記録にすると、一部の項目が失敗した一括作成が履歴に
                // 載らず、次の Undo が「その 1 つ前の操作」を取り消してしまう（厳密逆順の破れ）。
                if let Some(record) = build_create_dirs_record(pc, undo_info) {
                    self.push_undo(entry(record));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardCreateFiles(pc) => {
                // 成功・部分失敗・キャンセルのいずれでも、作れたファイルがあれば記録する（#2678）。
                // 成功時のみにすると、一部が失敗した一括作成が履歴に載らず、次の Undo が
                // 「その 1 つ前の操作」を取り消してしまう（厳密逆順の破れ）。
                if let Some(record) = build_create_files_record(pc, undo_info.as_ref()) {
                    self.push_undo(entry(record));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardLink(pl) => {
                // 成功・部分失敗・キャンセルのいずれでも、実際に作れた分があれば記録する
                // （#1342）。成功時のみ記録にすると、途中キャンセルで一部だけ作れた状態が履歴に
                // 載らず、次の Undo が「その 1 つ前の操作」を取り消してしまう（厳密逆順の破れ）。
                if let Some(record) = build_link_record(pl, undo_info) {
                    self.push_undo(entry(record));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardBatchRename(pb) => {
                // 成功・部分失敗・キャンセルのいずれでも、実際に改名できた分があれば 1 バッチ
                // として記録する。成功時のみ記録にすると、途中キャンセルで半分改名された状態が
                // 履歴に載らず、次の Undo が「その 1 つ前の操作」を取り消してしまう
                // （厳密逆順の破れ）。1 件も改名できていなければ実変更が無いので記録しない。
                if let Some(record) = build_batch_rename_record(pb, undo_info) {
                    self.push_undo(entry_with_spans(record));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardBulkChange(record) => {
                // 成功・部分失敗・キャンセルのいずれでも、実際に適用できた分だけを記録する（#939）。
                // 成功時のみ記録にすると、途中でエラー／キャンセルして数件だけ変更が残ったときに
                // 履歴へ載らず、次の Undo が「その 1 つ前の操作」を取り消してしまう（厳密逆順の破れ）。
                // 逆に全件を記録すると、適用されなかった項目まで Redo で変更してしまう。
                if let Some(record) = build_bulk_change_record(record, undo_info) {
                    self.push_undo(entry(record));
                    self.redo_stack.clear();
                }
            }
            // 項目ごとの済み／未済が実績から分かる記録（一括リネーム・リンクの Undo・複製・
            // 一括作成とショートカットの Undo・移動とコピー・属性／タイムスタンプ一括変更）の部分失敗は、
            // 前向きが部分成功を実績の 1 バッチとして積む（`build_batch_rename_record`）のと対称に、
            // 実際に動いた分だけが向こうのスタックへ移り、残りが元のスタックに残る（#2358 / #2492 /
            // #2495 / #2513 / #2675）。移動とコピーのやり直しは成功でも、［スキップ］した項目が
            // 残れば同じく分かれる（#2502 / #2514）。判定は `follow_tags` と同じ `split_history_outcome`。
            JobHistoryContext::Undo(done) => {
                let to_redo = |done: HistoryEntry| {
                    // 戻しが衝突回避で別名になったら、やり直しがその名前から始まるよう直す（#2353）。
                    // タグも実際に当てたもの（`follow_tags` と同じ関数）で積み直す。
                    let tag_changes = history_tag_changes(&done, true, undo_info.as_ref());
                    // 区切りは不変（再構築も着地の付け替えも項目数と変更の件数・順序を保つ）。
                    HistoryEntry {
                        meta: done.meta,
                        record: rebuild_undone_record(done.record, undo_info.as_ref()),
                        tag_changes,
                        tag_spans: done.tag_spans,
                    }
                };
                match split_history_outcome(&done, true, success, undo_info.as_ref()) {
                    HistoryOutcome::Whole => self.redo_stack.push(to_redo(done)),
                    // 逆操作が失敗したらレコードを undo スタックへ戻し、状態整合を保つ。
                    HistoryOutcome::Unchanged => self.reinsert_undo(done),
                    HistoryOutcome::Partial { done, rest } => {
                        self.redo_stack.push(to_redo(*done));
                        self.reinsert_undo(*rest);
                    }
                    HistoryOutcome::Rewritten { done } => self.redo_stack.push(to_redo(*done)),
                    HistoryOutcome::Reduced { done, rest } => {
                        if let Some(done) = done {
                            self.redo_stack.push(to_redo(*done));
                        }
                        if let Some(rest) = rest {
                            self.reinsert_undo(*rest);
                        }
                    }
                }
            }
            JobHistoryContext::Redo(done) => {
                let to_undo = |done: HistoryEntry| {
                    // Delete の Redo（再削除）は新しいごみ箱位置（$R パス）を生むため、元レコードの
                    // 古い `trash_paths` をそのまま戻すと次の Undo が存在しないパスを復元しようとして
                    // 失敗する。再削除で捕捉した `undo_info` から `trash_paths` を更新する（#563）。
                    // リネームのやり直しが別名に着地したら、タグも実際に当てたもので積み直す（#2353）。
                    let tag_changes = history_tag_changes(&done, false, undo_info.as_ref());
                    HistoryEntry {
                        meta: done.meta,
                        record: rebuild_redo_record(done.record, undo_info.clone()),
                        tag_changes,
                        tag_spans: done.tag_spans,
                    }
                };
                match split_history_outcome(&done, false, success, undo_info.as_ref()) {
                    HistoryOutcome::Whole => self.push_undo(to_undo(done)),
                    HistoryOutcome::Unchanged => self.redo_stack.push(done),
                    HistoryOutcome::Partial { done, rest } => {
                        self.push_undo(to_undo(*done));
                        self.redo_stack.push(*rest);
                    }
                    HistoryOutcome::Rewritten { done } => self.push_undo(to_undo(*done)),
                    HistoryOutcome::Reduced { done, rest } => {
                        if let Some(done) = done {
                            self.push_undo(to_undo(*done));
                        }
                        if let Some(rest) = rest {
                            self.redo_stack.push(*rest);
                        }
                    }
                }
            }
        }
        true
    }

    /// Undo/Redo の逆操作・再適用ジョブが現在 in-flight か（#561）。
    ///
    /// in-flight 中の連続 `Z`/`Y` を抑止して履歴ナビゲーションを 1 件ずつ逐次適用させ、
    /// 並行投入による厳密逆順の乱れ・失敗時の押し戻し競合（スタック破綻）を防ぐ。前向き操作
    /// （Forward*）は履歴ナビゲーションではないため対象外。
    pub fn has_inflight_history_job(&self) -> bool {
        self.pending
            .values()
            .any(|c| matches!(c, JobHistoryContext::Undo(_) | JobHistoryContext::Redo(_)))
    }

    /// 非可逆な前向き操作（copy/move/compress/extract/恒久削除）を記録のみの
    /// `Opaque` として `undo_stack` に積む。これにより全操作が履歴に乗り、非可逆操作が
    /// 先頭にあるときの Undo は「何もしない」（厳密逆順を維持し、古い操作を飛び越えない）。
    fn record_opaque(&mut self, op_type: usize) {
        self.push_undo(OperationRecord::Opaque { op_type }.into());
        // 新規前向き操作なので redo 系列を無効化する。
        self.redo_stack.clear();
    }
}

/// Undo/Redo のコマンド投入・完了処理を担うコントローラー。
pub struct UndoController;

impl UndoController {
    /// 前向き操作の投入時にレコードを pending 登録する。`with_job_manager_recorded` 経由で
    /// 採番された `JobId` に紐付ける。完了成功で `undo_stack` へ昇格する。
    pub fn register_forward(state: &mut WindowState, job_id: JobId, record: OperationRecord) {
        Self::register_pending(state, job_id, JobHistoryContext::Forward(record));
    }

    /// 任意の履歴文脈を pending 登録する。`Forward` 以外の文脈（#939 の
    /// [`JobHistoryContext::ForwardBulkChange`] など）を投入側から登録するための入口。
    pub fn register_pending(state: &mut WindowState, job_id: JobId, ctx: JobHistoryContext) {
        state.ui.undo.pending.insert(job_id, ctx);
    }

    /// 完了通知受信時の履歴解決。
    ///
    /// 1. 当該ジョブが前向き/Undo/Redo に関与していればスタック間でレコードを移動する。
    /// 2. 関与せず成功し、かつ変更系の非可逆操作（copy/move/compress/extract/恒久削除）
    ///    なら `Opaque` として記録する。これで全操作が履歴に乗り、厳密逆順が保たれる。
    /// 3. **失敗でも、戻せない形で実体が失われていれば記録する**（#1757）。恒久削除は文脈を
    ///    持たない（#1758）ので、複数 FS にまたがる削除でグループ 1 が成功しグループ 2 が
    ///    失敗すると、`success` だけを見る形では実体が消えたのに履歴へ何も載らない。
    /// 4. **成功しても、実変更が無ければ記録しない操作がある**（#1784）。判定は
    ///    [`Self::has_mutation_evidence`] に集約する。
    pub fn handle_completion(
        state: &mut WindowState,
        job_id: JobId,
        op_type: usize,
        success: bool,
        undo_info: Option<TransferUndoInfo>,
    ) {
        let changed_any = undo_info.as_ref().is_some_and(|i| i.changed_any);
        // タグ追従は履歴文脈を**消費する前**に決める（向きが文脈で決まるため）。
        let (tag_changes, tag_spans) =
            Self::follow_tags(state, job_id, success, undo_info.as_ref());
        let consumed = state.ui.undo.apply_completion_with_tag_spans(
            job_id,
            success,
            undo_info,
            tag_changes,
            tag_spans,
        );
        if !consumed
            && Self::is_recordable_mutation(op_type)
            && Self::has_mutation_evidence(op_type, success, changed_any)
        {
            state.ui.undo.record_opaque(op_type);
        }
    }

    /// この完了通知に**実変更があった**と言えるか（#1784）。
    ///
    /// 大半の操作は `success` を実変更の代理にできる——ジョブが自分で実体を動かすので、成功は
    /// 「動かした」を意味する。**シェルに委ねる復元だけは代理にできない**:
    ///
    /// - 「すべて元に戻す」は**空のごみ箱でも実行できる**（`needs_recycle_bin` は選択も件数も
    ///   見ない）。1 件も無ければ `failed == 0` で成功する。
    /// - `undelete` verb は衝突ダイアログをキャンセルされても `Ok` を返す（#1765 で
    ///   `SHEmptyRecycleBin` / `delete` verb について実測したのと同じ形）。
    ///
    /// どちらも「何もしていない操作」で `Opaque` が積まれる。`Opaque` は取り消せないので
    /// [`Self::perform_undo`] が消費せず、**その手前の Undo へ永久に届かなくなる**。
    ///
    /// 逆向き（実際に戻したのに積まない）は `changed_any` が拾う——復元ジョブは実体を見て
    /// 印を立てるので、部分的にしか戻らず `Err` で終わった回も記録される。
    fn has_mutation_evidence(op_type: usize, success: bool, changed_any: bool) -> bool {
        use crate::application::job_manager::file_op as op;
        match op_type {
            op::RESTORE_ITEMS => changed_any,
            _ => success || changed_any,
        }
    }

    /// 完了通知を持たない**同期実行**の前向き操作を `Opaque` として記録する（#1765）。
    ///
    /// ごみ箱の項目の恒久削除（#1600）・「ごみ箱を空にする」（#1326）・選択項目の復元（#563）は
    /// シェルの API を UI スレッドで直接呼ぶ——シェルの確認がモーダルで出ている間、利用者は
    /// 他の操作をしない——のでジョブを起こさず、[`Self::handle_completion`] を通らない。記録の
    /// 規則（[`Self::is_recordable_mutation`]）は完了通知の側にあるため、**この経路は自分で積む
    /// しかない**。積まなければ、直後の `Z` が一つ前の無関係な操作を取り消す
    /// （#541 の柱・#1758 / #1784 と同じ失敗）。
    ///
    /// 呼ぶのは**実体が動いたと確かめたときだけ**。シェルの確認をキャンセルしても `Ok` が
    /// 返るので、戻り値ではなく実績（[`DeleteOutcome::deleted_any`] /
    /// [`RestoreOutcome::restored_any`]）で決める。
    ///
    /// [`RestoreOutcome::restored_any`]: crate::domain::file_system::RestoreOutcome::restored_any
    ///
    /// [`DeleteOutcome::deleted_any`]: crate::domain::file_system::DeleteOutcome::deleted_any
    pub fn record_forward_opaque(state: &mut WindowState, op_type: usize) {
        state.ui.undo.record_opaque(op_type);
    }

    /// 完了したジョブのタグ追従を確定してストアへ当て、前向きの記録に載せる分を返す（#1319）。
    ///
    /// 向きは履歴文脈が決める:
    ///
    /// - **前向き**: 投入時の計画（[`UndoState::tag_follow`]）を**実績**と突き合わせる。
    ///   成否に関わらず実績のぶんだけ追うのは、部分失敗でも実際に動いたものは動いたから。
    /// - **Undo / Redo**: 積まれているレコードが持つ実績を、逆向き／同じ向きへ当て直す。
    ///   ここで導出をやり直さないのが要点（[`HistoryEntry`] のドキュメント参照）。失敗時は
    ///   実体が動いていないので、ストアにも触らない（[`split_history_outcome`] が `Partial` を
    ///   返す部分失敗と、［スキップ］が残った移動の成功（#2502）だけは、動いた項目の分を当てる）。
    fn follow_tags(
        state: &mut WindowState,
        job_id: JobId,
        success: bool,
        undo_info: Option<&TransferUndoInfo>,
    ) -> (Vec<TagKeyChange>, Option<Vec<(PathBuf, usize)>>) {
        // 計画は成否に関わらず引き取る（残すと投入中ジョブの表が育つ）。
        let plan = state.ui.undo.tag_follow.remove(&job_id);
        let Some(store) = state.ui.tags.store().cloned() else {
            return (Vec::new(), None); // タグ機能が配線されていない（テスト等）。
        };
        // Undo / Redo は自分の実績を持っている。前向きの計画とは排他。リネームの着地が衝突回避で
        // 計画と違ったら、その分だけ実名へ直してから当てる（#2353）。
        //
        // 当てる範囲は `apply_completion` と同じ `split_history_outcome` で決める（片方だけだと
        // スタックとタグがずれる。`history_tag_changes` と同じ理由）。部分だけ動いた（`Partial`。
        // 部分失敗と、［スキップ］が残った移動・コピーのやり直しの成功 #2502 / #2514）は、実際に
        // 動いた項目の分だけ当てる（#2358 / #2492）。
        // 移動で既存物へ結合した項目は記録に載らないが、運んだ中身のタグは当てる（#2527）。
        let applicable = |e: &HistoryEntry, reverse: bool| {
            (
                reverse,
                history_applied_tag_changes(e, reverse, success, undo_info),
            )
        };
        let history = match state.ui.undo.pending.get(&job_id) {
            Some(JobHistoryContext::Undo(e)) => Some(applicable(e, true)),
            Some(JobHistoryContext::Redo(e)) => Some(applicable(e, false)),
            _ => None,
        };
        let (changes, spans, changed) = match history {
            Some((reverse, done)) => {
                let changed = if reverse {
                    tag_follow::revert_all(&store, &done)
                } else {
                    tag_follow::apply_all(&store, &done)
                };
                (Vec::new(), None, changed)
            }
            None => {
                let (changes, spans) = plan
                    .as_ref()
                    .map(|p| p.resolve_with_spans(&store, success, undo_info))
                    .unwrap_or_default();
                // 当てるが記録に積まない変更（#2784。Undo で作り直されないフォルダーのぶん）。
                // 記録へ積む変更と同じ、適用前のストアで組む。
                let unrecorded = plan
                    .as_ref()
                    .map(|p| p.unrecorded_changes(&store, undo_info))
                    .unwrap_or_default();
                let changed = tag_follow::apply_all(&store, &changes);
                let changed = tag_follow::apply_all(&store, &unrecorded) || changed;
                (changes, spans, changed)
            }
        };
        if changed {
            super::TagController::persist_and_refresh(state);
        }
        (changes, spans)
    }

    /// 操作の投入時にタグ追従計画を登録する（#1319）。対象が無ければ登録しない。
    pub fn register_tag_follow(state: &mut WindowState, job_id: JobId, plan: TagFollowPlan) {
        if plan.is_empty() {
            return;
        }
        state.ui.undo.tag_follow.insert(job_id, plan);
    }

    /// copy/move 投入時に `ForwardTransfer` 文脈を pending 登録する（#560）。完了成功で
    /// 実宛先（`TransferUndoInfo`）と突き合わせ、可逆なら Copy/Move として `undo_stack` へ積む。
    pub fn register_forward_transfer(
        state: &mut WindowState,
        job_id: JobId,
        pending: PendingTransfer,
    ) {
        state
            .ui
            .undo
            .pending
            .insert(job_id, JobHistoryContext::ForwardTransfer(pending));
    }

    /// delete 投入時に `ForwardDelete` 文脈を pending 登録する（#563）。完了成功で捕捉した
    /// ごみ箱内パス（`TransferUndoInfo`）と突き合わせ、可逆/非可逆の Delete を `undo_stack` へ積む。
    pub fn register_forward_delete(state: &mut WindowState, job_id: JobId, pending: PendingDelete) {
        state
            .ui
            .undo
            .pending
            .insert(job_id, JobHistoryContext::ForwardDelete(pending));
    }

    /// 一括リネーム投入時に `ForwardBatchRename` 文脈を pending 登録する（#935）。完了時に
    /// 実際に改名できた対（`TransferUndoInfo`）と突き合わせ、成功分だけの `BatchRename` を
    /// `undo_stack` へ積む（途中キャンセル・部分失敗でも成功分を取り消せるようにする）。
    pub fn register_forward_batch_rename(
        state: &mut WindowState,
        job_id: JobId,
        pending: PendingBatchRename,
    ) {
        state
            .ui
            .undo
            .pending
            .insert(job_id, JobHistoryContext::ForwardBatchRename(pending));
    }

    /// 履歴に記録すべき非可逆な変更系操作か（可逆系 create/rename/duplicate と、
    /// #939 の属性/タイムスタンプ一括変更は pending 経由で実レコードを記録するためここには
    /// 含めない）。
    fn is_recordable_mutation(op_type: usize) -> bool {
        use crate::application::job_manager::file_op as op;
        matches!(
            op_type,
            op::COPY_ITEMS
                | op::MOVE_ITEMS
                | op::COMPRESS_ITEMS
                | op::EXTRACT_ITEMS
                // 分割・結合は圧縮・展開と同じ扱い（#868）。元は消さないので失われるものは
                // 無いが、生成物を消す逆操作は持たないため「記録するだけ」に留める。
                | op::SPLIT_FILE
                | op::JOIN_FILES
                // チェックサムファイルの作成も同じ（#1391）。生成物を消す逆操作を持たないので
                // 記録だけ。積まないと直後の `Z` が一つ前の無関係な操作を取り消す。
                | op::CREATE_CHECKSUM
                // テキストの文字コード変換（#1369）も記録だけ。戻す手段は `.bak` で、逆操作は
                // 持たない（`.bak` を残さない選択もでき、書き戻す元が保証されない）。
                | op::CONVERT_TEXT
                // 画像の回転（#2016）でここへ来るのは**再エンコードで回した 2 本目だけ**。無劣化の
                // 前向き・Undo・Redo は pending 文脈を持ち `apply_completion` が消費するので二重記録に
                // ならない。再エンコードは画質が戻らないので逆操作を持たせず、記録だけ積む。
                | op::ROTATE_IMAGES
                // 削除でここへ来るのは**恒久削除（#862）だけ**（#1758）。通常削除・Undo/Redo
                // 由来の削除・仮想 move の元削除（#597）はいずれも pending 文脈を持ち
                // `apply_completion` が消費するので、ここまで来ない＝二重記録にならない。
                // 取り返しのつかない操作こそ履歴を飛び越えさせない（#541 の柱）ため、逆操作を
                // 持たない `Opaque` として積む。
                | op::DELETE_ITEMS
                // ごみ箱からの復元（#1784）。ここへ来るのは**「すべて元に戻す」だけ**——削除の
                // Undo は同じ `RESTORE_ITEMS` だが pending 文脈を持ち `apply_completion` が
                // 消費するので二重記録にならない。復元は取り返しがつくが、積まないと直後の
                // `Z` が一つ前の無関係な操作を取り消す（#541 の厳密逆順が破れる）。元の場所を
                // 取り出す機構が無く、対象もシェルの列挙結果なので逆操作は持たせられない。
                // **積む条件だけは他と違う**（[`Self::has_mutation_evidence`]）。
                | op::RESTORE_ITEMS
        )
    }

    /// 直近の可逆操作を取り消す（Ctrl 相当の単一キー `Z`）。
    ///
    /// 複数段化と堅牢化（#561）:
    /// - in-flight の Undo/Redo がある間は逐次化のため何もしない（厳密逆順・スタック整合の保証）。
    /// - 先頭が空 / 非可逆（`is_undoable() == false`）なら toast で通知し、古い操作を飛び越えない。
    /// - 逆操作の対象がローカル上に不在なら、投入せず当該レコードを破棄して toast で通知（安全失敗）。
    pub fn perform_undo(state: &mut WindowState, window: HWND) {
        if state.ui.undo.has_inflight_history_job() {
            return;
        }
        match Self::classify(state.ui.undo.undo_stack.last(), HistoryDirection::Undo) {
            StepDecision::Empty => Self::toast_info(state, crate::fl!("toast-undo-nothing")),
            StepDecision::NotReversible => {
                Self::toast_warning(state, crate::fl!("toast-undo-not-reversible"))
            }
            StepDecision::TargetMissing => {
                state.ui.undo.undo_stack.pop();
                Self::toast_warning(state, crate::fl!("toast-undo-target-missing"));
            }
            StepDecision::Ready => {
                let entry = state.ui.undo.undo_stack.pop().unwrap();
                Self::submit_reverse(state, window, entry);
            }
        }
    }

    /// 直近に取り消した操作を再適用する（単一キー `Y`）。挙動は [`Self::perform_undo`] と対称（#561）。
    pub fn perform_redo(state: &mut WindowState, window: HWND) {
        if state.ui.undo.has_inflight_history_job() {
            return;
        }
        match Self::classify(state.ui.undo.redo_stack.last(), HistoryDirection::Redo) {
            StepDecision::Empty => Self::toast_info(state, crate::fl!("toast-redo-nothing")),
            StepDecision::NotReversible => {
                Self::toast_warning(state, crate::fl!("toast-redo-not-reversible"))
            }
            StepDecision::TargetMissing => {
                state.ui.undo.redo_stack.pop();
                Self::toast_warning(state, crate::fl!("toast-redo-target-missing"));
            }
            StepDecision::Ready => {
                let entry = state.ui.undo.redo_stack.pop().unwrap();
                Self::submit_forward(state, window, entry);
            }
        }
    }

    /// スタック先頭レコードを投入前判定する（#561）。空・非可逆・対象不在・実行可を区別する。
    fn classify(top: Option<&HistoryEntry>, dir: HistoryDirection) -> StepDecision {
        match top.map(|e| &e.record) {
            None => StepDecision::Empty,
            Some(record) if !record.is_undoable() => StepDecision::NotReversible,
            Some(record) if !targets_present(record, dir) => StepDecision::TargetMissing,
            Some(_) => StepDecision::Ready,
        }
    }

    /// 情報 toast（履歴端に達した等）を表示する。`toast_manager` 未設定なら何もしない。
    fn toast_info(state: &mut WindowState, message: String) {
        use crate::presentation::components::toast_notification::ToastOptions;
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::info(message));
        }
    }

    /// 警告 toast（非可逆・対象不在等）を表示する。`toast_manager` 未設定なら何もしない。
    fn toast_warning(state: &mut WindowState, message: String) {
        use crate::presentation::components::toast_notification::ToastOptions;
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
    }

    /// レコードの逆操作を JobManager へ投入し、`Undo` 文脈で pending 登録する。
    fn submit_reverse(state: &mut WindowState, window: HWND, entry: HistoryEntry) {
        let hwnd = Some(window.into());
        // 戻し転送でも**フォルダーの更新日時は設定に従う**（#1486）。アクセス権と違って控えた
        // スナップショットが無く、前向きで揃えた値は宛先フォルダーが現に持っている——それを
        // 運び戻すと元の状態に戻る。設定に従わないと、ボリューム跨ぎの移動の Undo が
        // 「戻したのに日時だけ転送時刻」を作る。
        // 更新日時の許容差（#1485）も同じ 1 世代の設定から取る。読むのを 1 回にしないと、
        // 同じ戻し転送のなかで 2 つの世代の設定が混ざる。
        let policy = super::file_operation_controller::transfer_policy(state);
        let preserve_dir_timestamps = policy.preserve_dir_timestamps;
        let config_timestamp_tolerance = policy.timestamp_tolerance;
        // 上書きして作ったリンクは Undo で消さない。黙って一部だけ戻さず件数を知らせる（#2380）。
        // 投入できなかったときは取り消し自体が起きないので知らせない。
        let overwritten_links = link_undo_overwritten_count(&entry.record);
        let job_id = Self::with_jm(state, |jm| match &entry.record {
            OperationRecord::Rename {
                fs,
                old_name,
                new_path,
                ..
            } => jm.request_rename(
                new_path.clone(),
                old_name.clone(),
                crate::domain::file_system::RenameIntent::RestoreName,
                fs.clone(),
                hwnd,
            ),
            OperationRecord::Create {
                fs, created, name, ..
            } => jm.request_delete_items(
                TransferSource::all_from(vec![created.clone()], vec![name.clone()], fs),
                hwnd,
            ),
            // Delete の Undo: 捕捉したごみ箱内パス（trash_paths）へ restore_items（undelete verb）。
            // 元 paths では復元できない（消えている）ため、ごみ箱内シェルパスを使う（#563）。
            //
            // 仮想ごみ箱（#1434）へ退避した分があれば、退避先から戻すジョブへ回す。同じ削除で
            // シェルのごみ箱へ送った分も同じジョブが戻す（`Z` 1 回で両方）。
            OperationRecord::Delete {
                fs,
                trash_paths,
                virtual_trash: Some(v),
                ..
            } => jm.request_restore_virtual_trash(
                v.items.clone(),
                trash_paths.clone(),
                fs.clone(),
                v.local_fs.clone(),
                hwnd,
            ),
            OperationRecord::Delete {
                fs,
                paths,
                names,
                trash_paths,
                ..
            } => {
                // `restore_trashed` の進捗に実名を出すための表示名。この腕の記録は `subset` が
                // `paths` / `names` / `trash_paths` を同数で作るので通常は一致し、長さの確認は
                // 保険（ずれた名前を実名として出さないため）。
                let trash_names = (names.len() == trash_paths.len()).then(|| names.clone());
                jm.request_restore_items(
                    trash_paths.clone(),
                    paths.clone(),
                    trash_names,
                    fs.clone(),
                    hwnd,
                )
            }
            // Copy の Undo: 生成した dest 群を宛先 FS のごみ箱へ送る（#560）。クラウドの宛先は
            // サーバー側のごみ箱（#2781。記録は戻せるごみ箱の FS にしか作られない）。
            record @ OperationRecord::Copy { .. } => {
                jm.request_delete_items(undo_transfer_sources(record), hwnd)
            }
            // Move の Undo: dest 群を出所の親（src_parent）へ戻す（#560/#542）。
            record @ OperationRecord::Move {
                src_fs,
                src_parent,
                acl_snapshots,
                ..
            } => {
                // **項目ごとの戻し先を載せる**（#2030。`undo_transfer_sources`）。降下集約（#1984）で
                // 階層に散っていたものを集めた move は、これが無いと n 件を `src_parent` の直下へ
                // 畳んだ名前のまま吐き出す。`rel_dir` は転送側の `ensure_dest_subdir` が中間フォルダーへ
                // 起こすので、戻し転送の仕組みそのものは 1 行も変えなくてよい。降下を含まない
                // move では空＝従来どおり。
                //
                // アクセス権は**設定ではなく記録に従う**（#1583）。ここで設定を読み直すと、
                // 前向きの転送のあとに設定を変えた利用者の Undo が、戻したついでに権限を
                // 別の状態へ書き換えることになる。
                jm.request_move_items(
                    undo_transfer_sources(record),
                    src_parent.clone(),
                    src_fs.clone(),
                    hwnd,
                    crate::application::job_manager::TransferBehavior {
                        acl: crate::domain::acl::AclAction::Restore(acl_snapshots.clone()),
                        preserve_dir_timestamps,
                        // **戻し転送に無人モードは効かせない**（#1448）。戻し先に何かあるのは
                        // 「取り消したい操作が上書きしていた」ときで、そこを設定の方針で
                        // 黙って処理すると取り消しが 2 度目の破壊になる。ここは確認を出す。
                        unattended: None,
                        // 許容差（#1485）は**設定どおり**。無人モードと違って「何をするか」を
                        // 決めないので、戻し転送で黙らせる理由が無い——出す確認ダイアログの
                        // 「新しい」印が、前向きの転送と同じ規則で付くほうが読み違えない。
                        timestamp_tolerance: config_timestamp_tolerance,
                        // 移動の戻し転送に検証は無い（#1387。検証はコピーだけ）。
                        verify: false,
                    },
                )
            }
            // 複製の Undo: 生成物群をごみ箱送り（#1427）。単一複製の頃は `Create` の Undo が
            // 1 件を消していたのと同じ動作を、実際に作れた全件へ広げたもの。
            OperationRecord::Duplicate { fs, items, .. } => {
                let created: Vec<PathBuf> = items.iter().map(|i| i.created.clone()).collect();
                let names = items.iter().map(|i| i.item.new_name.clone()).collect();
                jm.request_delete_items(TransferSource::all_from(created, names, fs), hwnd)
            }
            // 一括フォルダー作成の Undo: 新規に作った根だけをごみ箱送り（#1365）。既存だった
            // 中間・葉は根の外なので消えない。
            OperationRecord::CreateDirs {
                fs, created_roots, ..
            } => {
                let names = file_names(created_roots);
                jm.request_delete_items(
                    TransferSource::all_from(created_roots.clone(), names, fs),
                    hwnd,
                )
            }
            // ファイル一括作成の Undo: 作ったファイル群をごみ箱送り（#2678）。
            OperationRecord::CreateFiles { fs, created, .. } => {
                let names = file_names(created);
                jm.request_delete_items(TransferSource::all_from(created.clone(), names, fs), hwnd)
            }
            // Shortcut の Undo: 生成した .lnk 群をごみ箱送り（#590）。
            OperationRecord::Shortcut { fs, items } => {
                let lnks: Vec<PathBuf> = items.iter().map(|(_, lnk)| lnk.clone()).collect();
                let names = file_names(&lnks);
                jm.request_delete_items(TransferSource::all_from(lnks, names, fs), hwnd)
            }
            // リンクの Undo: 生成したリンク群を、控えと照合してからごみ箱送り（#1342 / #2369）。
            OperationRecord::Link { fs, items, .. } => jm.request_undo_create_links(
                items.iter().map(|i| (i.link.clone(), i.identity)).collect(),
                fs.clone(),
                hwnd,
            ),
            // 一括リネームの Undo: 逆向きのプラン（new_path → old_name を逆順）を、前向きと
            // 同じ一括リネームジョブとして投入する（#935）。
            OperationRecord::BatchRename { fs, undo } => jm.request_batch_rename(
                undo.to_undo_plan(),
                crate::domain::file_system::RenameIntent::RestoreName,
                fs.clone(),
                hwnd,
            ),
            // 属性一括変更の Undo: その操作が変えたビットだけ旧属性へ戻す（#939 / #1464）。
            OperationRecord::SetAttributes { fs, items } => {
                let entries = items.iter().map(AttrChangeItem::undo_entry).collect();
                jm.request_change_attributes(entries, fs.clone())
            }
            // タイムスタンプ一括変更の Undo: 各項目を旧日時（変更した種別のみ）へ戻す（#939）。
            OperationRecord::UpdateTimestamps { fs, items } => {
                let entries = items.iter().map(|i| (i.path.clone(), i.old)).collect();
                let names = items.iter().map(|i| i.name.clone()).collect();
                jm.request_update_timestamps(entries, names, fs.clone(), hwnd)
            }
            // 画像の回転の Undo: 回したファイルを逆向きへ無劣化で回す（#2016）。
            OperationRecord::RotateImages { items, turn, .. } => {
                Self::request_rotate(jm, items, turn.inverse())
            }
            OperationRecord::Opaque { .. } => None,
        });
        // 上書きして作ったリンクは Undo で消さない。黙って一部だけ戻さず件数を知らせる（#2380）。
        if job_id.is_some() && overwritten_links > 0 {
            Self::toast_warning(
                state,
                crate::fl!("toast-undo-links-overwritten", count = overwritten_links),
            );
        }
        Self::finish_submit(
            state,
            job_id,
            JobHistoryContext::Undo(entry),
            OpLabel::new(crate::fl!("progress-operation-undo")),
        );
    }

    /// レコードの前向き操作を再適用し、`Redo` 文脈で pending 登録する。
    fn submit_forward(state: &mut WindowState, window: HWND, entry: HistoryEntry) {
        let hwnd = Some(window.into());
        // Redo は**前向きの転送**なので、アクセス権の調整も設定に従う（#1583）。記録に従う
        // のは Undo の戻し転送だけ。フォルダーの更新日時（#1486）も同じ設定から解く。
        let policy = super::file_operation_controller::transfer_policy(state);
        // 移動の振る舞いは `redo_move_behavior` が同じ `policy` から組む。
        let copy_acl = policy.copy_acl.clone();
        // 仮想ごみ箱へ退避した削除のやり直し（#1434）が、設定を切られていたときの方針の材料。
        let redo_config = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default();
        let job_id = Self::with_jm(state, |jm| match &entry.record {
            OperationRecord::Rename {
                fs,
                old_path,
                new_name,
                ..
            } => jm.request_rename(
                old_path.clone(),
                new_name.clone(),
                crate::domain::file_system::RenameIntent::NewName,
                fs.clone(),
                hwnd,
            ),
            OperationRecord::Create {
                fs,
                created,
                name,
                kind,
            } => match kind {
                CreateKind::Dir { parent } => {
                    jm.request_create_dir(parent.clone(), name.clone(), fs.clone(), hwnd)
                }
                CreateKind::File { parent } => {
                    jm.request_create_file(parent.clone(), name.clone(), fs.clone(), hwnd)
                }
                // テンプレート（#884）は中身ごと再生成する。`request_create_file` に流すと
                // 内容が失われて 0 バイトになる。
                CreateKind::FromTemplate { template, .. } => {
                    jm.request_create_from_template(template.clone(), created.clone())
                }
            },
            // 複製の Redo: 記録した項目を同じ名前で作り直す（#1427）。名前は解決済みのものを
            // そのまま使う——Undo でごみ箱へ送った後なので空いており、採番し直すと Redo の
            // 結果が元と別名になる。
            OperationRecord::Duplicate { fs, items } => jm.request_duplicate_items(
                items.iter().map(|i| i.item.clone()).collect(),
                fs.clone(),
                hwnd,
                copy_acl,
            ),
            // 一括フォルダー作成の Redo: 記録した項目を同じ親へ投げ直す（#1365）。Undo で
            // ごみ箱へ送った根は無いので作り直され、既存の段はスキップされる。結果は使い捨て。
            OperationRecord::CreateDirs {
                fs,
                parent,
                entries,
                ..
            } => jm.request_create_dirs(
                parent.clone(),
                entries.clone(),
                fs.clone(),
                hwnd,
                Default::default(),
            ),
            // ファイル一括作成の Redo: 記録した名前で同じ中身を作り直す（#2678）。採番し直さない
            // ——Undo で送った後なので空いており、別名にするとやり直しの結果が元と食い違う。
            // 埋まっていれば（利用者が同じ名前を作った）その項目だけ失敗する。結果は使い捨て。
            OperationRecord::CreateFiles {
                parent,
                template,
                created,
                ..
            } => jm.request_create_files_from_template(
                template.clone(),
                parent.clone(),
                file_names(created),
                Default::default(),
            ),
            // 仮想ごみ箱（#1434）へ退避した削除の Redo は、もう一度退避する。方針は
            // `for_redo`——設定を切ったあとでも恒久削除に化けさせない。
            OperationRecord::Delete {
                fs,
                paths,
                names,
                virtual_trash: Some(v),
                ..
            } => jm.request_delete_items_to_virtual_trash(
                TransferSource::all_from(paths.clone(), names.clone(), fs),
                hwnd,
                Some(jm.virtual_trash().unwrap_or_else(|| {
                    crate::domain::virtual_trash::VirtualTrashPolicy::for_redo(
                        &redo_config,
                        crate::infrastructure::app_paths::virtual_trash_dir(),
                        v.local_fs.clone(),
                    )
                })),
            ),
            // Delete の Redo: 元 paths を再度ごみ箱送り（Undo で復元済みのため元の場所にある）。
            OperationRecord::Delete {
                fs, paths, names, ..
            } => jm.request_delete_items(
                TransferSource::all_from(paths.clone(), names.clone(), fs),
                hwnd,
            ),
            // Copy の Redo: src 群を dest_dir へ**同じ配置で**再コピー（#1645）。
            record @ OperationRecord::Copy {
                dest_fs, dest_dir, ..
            } => jm.request_copy_items(
                redo_transfer_sources(record),
                dest_dir.clone(),
                dest_fs.clone(),
                hwnd,
                // Redo は前向きの転送のやり直しなので、前向きと同じ振る舞いで流す（#1448）。
                policy.behavior(copy_acl, false),
            ),
            // Move の Redo: src 群を dest_dir へ同じ配置で再移動。
            record @ OperationRecord::Move {
                dest_fs,
                dest_dir,
                verify,
                ..
            } => jm.request_move_items(
                redo_transfer_sources(record),
                dest_dir.clone(),
                dest_fs.clone(),
                hwnd,
                // Copy の Redo と同じ理由で前向きの振る舞いを使う（#1448）。照合だけは
                // 設定でなく元の移動の実効値に従う（#2621）。
                redo_move_behavior(&policy, *verify),
            ),
            // Shortcut の Redo: items（リンク先, .lnk）から再生成（#590）。
            OperationRecord::Shortcut { items, .. } => jm.request_create_shortcuts(items.clone()),
            // リンクの Redo: items（出所, 生成したリンク）から記録した名前で作り直す（#1342）。
            // **戻し転送と同じ理由で無人モードは効かせない**（#1448）——宛先に何かあるのは
            // 「取り消したい操作が上書きしていた」ときで、そこを設定の方針で黙って処理すると
            // 取り消しが 2 度目の破壊になる。
            OperationRecord::Link {
                fs,
                dest_dir,
                mode,
                items,
                ..
            } => {
                let sources: Vec<TransferSource> = items
                    .iter()
                    .map(|LinkRecordItem { target, link, .. }| {
                        let link_name = link
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default();
                        TransferSource {
                            path: target.clone(),
                            name: link_name.clone(),
                            fs: fs.clone(),
                            rel_dir: Vec::new(),
                            dest_name: Some(link_name),
                            descend: None,
                            subtree: None,
                        }
                    })
                    .collect();
                jm.request_redo_create_links(sources, dest_dir.clone(), fs.clone(), *mode)
            }
            // 一括リネームの Redo: 前向きのプラン（old_path → new_name）を再適用する（#935）。
            OperationRecord::BatchRename { fs, undo } => jm.request_batch_rename(
                undo.to_redo_plan(),
                crate::domain::file_system::RenameIntent::NewName,
                fs.clone(),
                hwnd,
            ),
            // 属性一括変更の Redo: その操作が変えたビットだけ付け直す（#939 / #1464）。
            OperationRecord::SetAttributes { fs, items } => {
                let entries = items.iter().map(AttrChangeItem::redo_entry).collect();
                jm.request_change_attributes(entries, fs.clone())
            }
            // タイムスタンプ一括変更の Redo: 各項目を新日時（変更した種別のみ）へ設定する（#939）。
            OperationRecord::UpdateTimestamps { fs, items } => {
                let entries = items.iter().map(|i| (i.path.clone(), i.new)).collect();
                let names = items.iter().map(|i| i.name.clone()).collect();
                jm.request_update_timestamps(entries, names, fs.clone(), hwnd)
            }
            // 画像の回転の Redo: 同じ向きへ無劣化で回し直す（#2016）。
            OperationRecord::RotateImages { items, turn, .. } => {
                Self::request_rotate(jm, items, *turn)
            }
            OperationRecord::Opaque { .. } => None,
        });
        Self::finish_submit(
            state,
            job_id,
            JobHistoryContext::Redo(entry),
            OpLabel::new(crate::fl!("progress-operation-redo")),
        );
    }

    /// 画像の回転の Undo / Redo を投げる（#2016）。無劣化だけで回す——記録に載るのは無劣化で
    /// 回せた項目だけで、その逆と回し直しも無劣化で回る。結果の受け皿は読まない（済み／未済は
    /// 実績の `(p, p)` から `split_bulk_change` が分ける）。
    fn request_rotate(
        jm: &crate::application::job_manager::JobManager,
        items: &[PathBuf],
        turn: crate::application::image_rotate::QuarterTurn,
    ) -> Option<JobId> {
        use crate::application::job_manager::{RotateImagesOutcome, RotateTarget};
        let targets = items
            .iter()
            .map(|p| RotateTarget {
                path: p.clone(),
                name: p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| p.display().to_string()),
            })
            .collect();
        jm.request_rotate_images(
            targets,
            turn,
            crate::application::image_rotate::RotateMode::LosslessOnly,
            Arc::new(crate::infrastructure::image_rotate::WicImageRotator),
            Arc::new(std::sync::Mutex::new(RotateImagesOutcome::default())),
        )
    }

    /// JobManager を借用してジョブ投入クロージャを実行する。未設定なら `None`。
    fn with_jm<F>(state: &WindowState, f: F) -> Option<JobId>
    where
        F: FnOnce(&JobManager) -> Option<JobId>,
    {
        state.services.job_manager.as_ref().and_then(f)
    }

    /// 投入結果を受けて処理中カウント・操作ラベル・pending 文脈を登録する。
    fn finish_submit(
        state: &mut WindowState,
        job_id: Option<JobId>,
        ctx: JobHistoryContext,
        label: OpLabel,
    ) {
        if let Some(id) = job_id {
            state.ui.undo.pending.insert(id, ctx);
            crate::presentation::windows::window_state::FileOperationController::record_job_submission(
                state,
                id,
                Some(label),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::Descend;
    use crate::tests::mocks::file_system_mock::MockFileSystem;
    use crate::tests::temp_files::TempConfig;

    fn opaque() -> OperationRecord {
        OperationRecord::Opaque { op_type: 999 }
    }

    /// ごみ箱内パスを `trash_paths` に持つ Delete レコード（捕捉済み）。`fs` は
    /// 渡されたものを使い、ごみ箱能力の有無で可逆性を切り替えてテストする。
    fn delete_record(fs: Arc<dyn FileSystem>, trash_paths: Vec<PathBuf>) -> OperationRecord {
        OperationRecord::Delete {
            virtual_trash: None,
            fs,
            paths: vec![PathBuf::from("C:\\a.txt")],
            names: vec!["a.txt".to_string()],
            trash_paths,
        }
    }

    #[test]
    fn forward_success_pushes_undo_and_clears_redo() {
        let mut s = UndoState::default();
        // 既存の redo 系列を用意し、前向き操作成功でクリアされることを確認する。
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(1);
        s.pending.insert(id, JobHistoryContext::Forward(opaque()));

        s.apply_completion(id, true, None, Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.redo_stack.is_empty());
        assert!(s.pending.is_empty());
    }

    /// 前向き操作を `n` 本完了させ、積まれた段の id を返す（#1463）。
    fn complete_forwards(s: &mut UndoState, n: u64) {
        for raw in 0..n {
            let id = JobId::from_raw(1000 + raw);
            s.pending.insert(id, JobHistoryContext::Forward(opaque()));
            s.apply_completion(id, true, None, Vec::new());
        }
    }

    fn stack_ids(stack: &[HistoryEntry]) -> Vec<u64> {
        stack.iter().map(|e| e.meta.id).collect()
    }

    #[test]
    fn forward_completion_stamps_increasing_id_and_time() {
        let mut s = UndoState::default();
        complete_forwards(&mut s, 3);
        assert_eq!(stack_ids(&s.undo_stack), vec![1, 2, 3]);
        assert!(s.undo_stack.iter().all(|e| e.meta.recorded_at.is_some()));
    }

    /// 任意選択 Undo で途中から抜いた段が失敗したら、先頭でなく元の位置へ戻る（#1463）。
    /// 先頭へ戻ると、次の `Z` が古い段を先に取り消し、依存の判定も逆向きに読まれる。
    #[test]
    fn reinsert_returns_failed_middle_undo_to_its_position() {
        let mut s = UndoState::default();
        complete_forwards(&mut s, 3);
        let middle = s.undo_stack.remove(1);
        let id = JobId::from_raw(1);
        s.pending.insert(id, JobHistoryContext::Undo(middle));

        s.apply_completion(id, false, None, Vec::new());

        assert_eq!(stack_ids(&s.undo_stack), vec![1, 2, 3]);
        assert!(s.redo_stack.is_empty());
    }

    /// `Z` の取り消しの最中に別の前向き操作が完了してから取り消しが失敗したら、戻る段は
    /// 新しい操作の**下**に入る（#1463。操作順を保つ）。
    #[test]
    fn forward_landing_during_undo_stays_above_failed_entry() {
        let mut s = UndoState::default();
        complete_forwards(&mut s, 2);
        let top = s.undo_stack.pop().unwrap();
        let id = JobId::from_raw(1);
        s.pending.insert(id, JobHistoryContext::Undo(top));
        complete_forwards(&mut s, 1);

        s.apply_completion(id, false, None, Vec::new());

        assert_eq!(stack_ids(&s.undo_stack), vec![1, 2, 3]);
    }

    #[test]
    fn forward_failure_records_nothing() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(2);
        s.pending.insert(id, JobHistoryContext::Forward(opaque()));

        s.apply_completion(id, false, None, Vec::new());

        assert!(s.undo_stack.is_empty());
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn undo_success_moves_to_redo() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(3);
        s.pending
            .insert(id, JobHistoryContext::Undo(opaque().into()));

        s.apply_completion(id, true, None, Vec::new());

        assert!(s.undo_stack.is_empty());
        assert_eq!(s.redo_stack.len(), 1);
    }

    #[test]
    fn undo_failure_restores_undo_stack() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(4);
        s.pending
            .insert(id, JobHistoryContext::Undo(opaque().into()));

        s.apply_completion(id, false, None, Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn redo_success_moves_to_undo() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(5);
        s.pending
            .insert(id, JobHistoryContext::Redo(opaque().into()));

        s.apply_completion(id, true, None, Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn unrelated_job_is_ignored() {
        let mut s = UndoState::default();
        let consumed = s.apply_completion(JobId::from_raw(42), true, None, Vec::new());
        assert!(!consumed);
        assert!(s.undo_stack.is_empty());
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn apply_completion_reports_consumed() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(7);
        s.pending.insert(id, JobHistoryContext::Forward(opaque()));
        assert!(s.apply_completion(id, true, None, Vec::new()));
    }

    #[test]
    fn opaque_record_is_not_undoable() {
        assert!(!opaque().is_undoable());
    }

    #[test]
    fn delete_with_trash_paths_is_undoable() {
        // ごみ箱内パスを捕捉済み＋ごみ箱能力ありのローカル FS → 復元可能（#563）。
        let rec = delete_record(
            local_fs(),
            vec![PathBuf::from("C:\\$Recycle.Bin\\x\\$R1.txt")],
        );
        assert!(rec.is_undoable());
    }

    #[test]
    fn delete_without_trash_paths_is_not_undoable() {
        // 捕捉漏れ／恒久削除で trash_paths が空なら、ごみ箱能力があっても Undo 不可（#563）。
        let rec = delete_record(local_fs(), vec![]);
        assert!(!rec.is_undoable());
    }

    #[test]
    fn delete_on_non_shell_actionable_fs_is_not_undoable() {
        // ごみ箱能力の無い FS（クラウド相当）は trash_paths があっても復元不可。
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let rec = delete_record(fs, vec![PathBuf::from("trash")]);
        assert!(!rec.is_undoable());
    }

    // ─── サーバー側ごみ箱の復元（#2712）の Undo の分け方 ───────────────────────

    fn trash_restorable_fs() -> Arc<dyn FileSystem> {
        let mock = MockFileSystem::new(vec![]);
        mock.set_trash_restore_support(true);
        Arc::new(mock)
    }

    /// `ids` を削除した記録（`trash == src`、名前は `<id>.txt`）。
    fn gd_delete_entry(ids: &[&str]) -> HistoryEntry {
        OperationRecord::Delete {
            fs: trash_restorable_fs(),
            paths: ids
                .iter()
                .map(|i| PathBuf::from(format!("gdrive://{i}")))
                .collect(),
            names: ids.iter().map(|i| format!("{i}.txt")).collect(),
            trash_paths: ids
                .iter()
                .map(|i| PathBuf::from(format!("gdrive://{i}")))
                .collect(),
            virtual_trash: None,
        }
        .into()
    }

    /// `restore_trashed` の実績（戻せた分と、ごみ箱にも無い分）。
    fn gd_restore_info(restored: &[&str], gone: &[&str]) -> TransferUndoInfo {
        let p = |i: &&str| PathBuf::from(format!("gdrive://{i}"));
        TransferUndoInfo {
            items: restored.iter().map(|i| (p(i), p(i))).collect(),
            trash_gone: gone.iter().map(p).collect(),
            clean: true,
            changed_any: !restored.is_empty(),
            ..Default::default()
        }
    }

    /// 記録の `(names)`。`paths` / `trash_paths` と同順同数であることも確かめる。
    fn gd_names(e: &HistoryEntry) -> Vec<String> {
        match &e.record {
            OperationRecord::Delete {
                paths,
                names,
                trash_paths,
                ..
            } => {
                assert_eq!(paths.len(), names.len());
                assert_eq!(paths, trash_paths);
                names.clone()
            }
            _ => panic!("Delete であること"),
        }
    }

    fn names_of(v: &[&str]) -> Vec<String> {
        v.iter().map(|i| format!("{i}.txt")).collect()
    }

    /// A は戻り B は一時的な失敗: 戻せた A は Redo 側、B は Undo 側に残る。実績を捨てて全体を
    /// Undo に戻すと、戻った A が Redo に載らず落ちる。
    #[test]
    fn trash_restore_undo_partial_moves_restored_to_redo() {
        let entry = gd_delete_entry(&["A", "B"]);
        match split_history_outcome(&entry, true, false, Some(&gd_restore_info(&["A"], &[]))) {
            HistoryOutcome::Partial { done, rest } => {
                assert_eq!(gd_names(&done), names_of(&["A"]));
                assert_eq!(gd_names(&rest), names_of(&["B"]));
            }
            _ => panic!("Partial であること"),
        }
        // 成功で全件戻れば Whole、何も戻らなければ Unchanged。
        assert!(matches!(
            split_history_outcome(&entry, true, true, Some(&gd_restore_info(&["A", "B"], &[]))),
            HistoryOutcome::Whole
        ));
        assert!(matches!(
            split_history_outcome(&entry, true, false, Some(&gd_restore_info(&[], &[]))),
            HistoryOutcome::Unchanged
        ));
    }

    /// A は戻り B はごみ箱にも無い: A は Redo 側、B は記録から外れる（どちらにも残らない）。
    #[test]
    fn trash_restore_undo_drops_gone_items() {
        let entry = gd_delete_entry(&["A", "B"]);
        match split_history_outcome(&entry, true, false, Some(&gd_restore_info(&["A"], &["B"]))) {
            HistoryOutcome::Reduced { done, rest } => {
                assert_eq!(gd_names(&done.expect("done")), names_of(&["A"]));
                assert!(rest.is_none());
            }
            _ => panic!("Reduced であること"),
        }
    }

    /// 全部ごみ箱にも無い: 記録ごと消える。残すと先頭に居座って `Z` が古い履歴へ届かない。
    #[test]
    fn trash_restore_undo_all_gone_discards_record() {
        let entry = gd_delete_entry(&["A", "B"]);
        assert!(matches!(
            split_history_outcome(
                &entry,
                true,
                false,
                Some(&gd_restore_info(&[], &["A", "B"]))
            ),
            HistoryOutcome::Reduced {
                done: None,
                rest: None
            }
        ));
    }

    /// A は無く B は一時的な失敗: A は捨て、B だけ Undo 側に残して再試行できる。
    #[test]
    fn trash_restore_undo_gone_and_failed_keeps_rest() {
        let entry = gd_delete_entry(&["A", "B"]);
        match split_history_outcome(&entry, true, false, Some(&gd_restore_info(&[], &["A"]))) {
            HistoryOutcome::Reduced { done, rest } => {
                assert!(done.is_none());
                assert_eq!(gd_names(&rest.expect("rest")), names_of(&["B"]));
            }
            _ => panic!("Reduced であること"),
        }
    }

    /// `apply_completion` を通して: 全部ごみ箱に無い Undo の完了後、その記録は Undo スタックから
    /// 消え、下の記録が先頭になる（Redo にも載らない）。`Unchanged` 扱いだと記録が居座って落ちる。
    #[test]
    fn trash_restore_undo_all_gone_unblocks_the_stack() {
        let mut s = UndoState::default();
        complete_forwards(&mut s, 1);
        let below = s.undo_stack[0].meta.id;
        let entry = gd_delete_entry(&["A"]);
        s.push_undo(entry);
        let top = s.undo_stack.pop().unwrap();
        let id = JobId::from_raw(1);
        s.pending.insert(id, JobHistoryContext::Undo(top));

        s.apply_completion(id, false, Some(gd_restore_info(&[], &["A"])), Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        assert_eq!(s.undo_stack.last().unwrap().meta.id, below);
        assert!(s.redo_stack.is_empty());
    }

    /// 削除ジョブ（Redo の再削除）の実績: `sent` をごみ箱へ送れた（`trash == src`）。
    fn gd_redelete_info(sent: &[&str]) -> TransferUndoInfo {
        let p = |i: &&str| PathBuf::from(format!("gdrive://{i}"));
        TransferUndoInfo {
            items: sent.iter().map(|i| (p(i), p(i))).collect(),
            deleted_paths: sent.iter().map(p).collect(),
            clean: true,
            changed_any: !sent.is_empty(),
            ..Default::default()
        }
    }

    /// Redo（再びごみ箱へ）の部分成功・途中キャンセル: 送れた A は Undo 側、B は Redo 側に残る。
    /// 分けずに全体を Redo へ戻すと、ごみ箱にある A がどの記録にも載らない（PR#2723 レビュー P2）。
    #[test]
    fn trash_delete_redo_partial_moves_sent_to_undo() {
        let entry = gd_delete_entry(&["A", "B"]);
        match split_history_outcome(&entry, false, false, Some(&gd_redelete_info(&["A"]))) {
            HistoryOutcome::Partial { done, rest } => {
                assert_eq!(gd_names(&done), names_of(&["A"]));
                assert_eq!(gd_names(&rest), names_of(&["B"]));
            }
            _ => panic!("Partial であること"),
        }
        // 全件送れれば Whole、何も送れなければ Unchanged。
        assert!(matches!(
            split_history_outcome(&entry, false, true, Some(&gd_redelete_info(&["A", "B"]))),
            HistoryOutcome::Whole
        ));
        assert!(matches!(
            split_history_outcome(&entry, false, false, Some(&gd_redelete_info(&[]))),
            HistoryOutcome::Unchanged
        ));
    }

    /// `apply_completion` を通して: A だけ送れて失敗した Redo の後、Undo の先頭は A だけの Delete
    /// （`trash_paths` も A）で、Redo には B だけが残る。直後の `Z` が A を戻せる。
    #[test]
    fn trash_delete_redo_partial_keeps_sent_item_undoable() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Redo(gd_delete_entry(&["A", "B"])));

        s.apply_completion(id, false, Some(gd_redelete_info(&["A"])), Vec::new());

        let top = s.undo_stack.last().expect("A の記録が Undo に載る");
        assert_eq!(gd_names(top), names_of(&["A"]));
        assert!(top.record.is_undoable());
        assert_eq!(s.redo_stack.len(), 1);
        assert_eq!(gd_names(&s.redo_stack[0]), names_of(&["B"]));
    }

    // ─── #935 一括リネーム Undo ──────────────────────────────────────────────

    /// `old1.txt -> new1.txt` / `old2.txt -> new2.txt` の実績を持つ一括リネームレコード。
    fn batch_rename_record(fs: Arc<dyn FileSystem>) -> OperationRecord {
        use crate::application::batch_rename::RenamedEntry;
        let entry = |n: u32| RenamedEntry {
            old_path: PathBuf::from(format!("C:\\d\\old{n}.txt")),
            old_name: format!("old{n}.txt"),
            new_path: PathBuf::from(format!("C:\\d\\new{n}.txt")),
            new_name: format!("new{n}.txt"),
        };
        OperationRecord::BatchRename {
            fs,
            undo: BatchRenameUndo {
                entries: vec![entry(1), entry(2)],
            },
        }
    }

    #[test]
    fn batch_rename_is_undoable_on_local_fs() {
        assert!(batch_rename_record(local_fs()).is_undoable());
    }

    #[test]
    fn batch_rename_is_not_undoable_on_non_shell_actionable_fs() {
        // ごみ箱能力の無い FS（クラウド相当）は単一 Rename と同様に Undo 対象外。
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        assert!(!batch_rename_record(fs).is_undoable());
    }

    #[test]
    fn batch_rename_with_no_entries_is_not_undoable() {
        // 実績 0 件（1 件も改名できなかった）レコードは戻す対象が無いため Undo 不可。
        let rec = OperationRecord::BatchRename {
            fs: local_fs(),
            undo: BatchRenameUndo::default(),
        };
        assert!(!rec.is_undoable());
    }

    // ─── #2376 元の名前を正確に戻せない改名 ─────────────────────────────────

    /// `C:\d\` 直下の `a<未対サロゲート>b.txt`。`String` では表せない（一覧の表示名は
    /// `a\u{FFFD}b.txt` に落ちる, #1563）。
    fn unpaired_surrogate_path() -> PathBuf {
        use std::os::windows::ffi::OsStringExt;
        let mut wide: Vec<u16> = "C:\\d\\a".encode_utf16().collect();
        wide.push(0xD800);
        wide.extend("b.txt".encode_utf16());
        PathBuf::from(std::ffi::OsString::from_wide(&wide))
    }

    /// 元の名前を `String` で表せない単独リネームは Undo できない（#2376）。表示名の
    /// `a\u{FFFD}b.txt` へ戻すと、元の名前ではない別のファイル名を黙って作る。
    #[test]
    fn rename_with_unpaired_surrogate_name_is_not_undoable() {
        let rename_from = |old_path: PathBuf| OperationRecord::Rename {
            fs: local_fs(),
            old_path,
            old_name: "a\u{FFFD}b.txt".to_string(),
            new_path: PathBuf::from("C:\\d\\x.txt"),
            new_name: "x.txt".to_string(),
        };
        assert!(
            !rename_from(unpaired_surrogate_path()).is_undoable(),
            "表せない名前へは戻せない"
        );
        // 対照: 名前そのものに U+FFFD を持つ（実名が表せる）なら戻せる。`old_name` ではなく
        // `old_path` で判定していることを固定する。
        assert!(rename_from(PathBuf::from("C:\\d\\a\u{FFFD}b.txt")).is_undoable());
    }

    /// 一括リネームは 1 件でも戻せない名前があれば全体を Undo 不可にする（#2376。1 バッチ =
    /// 1 操作なので一部だけ戻さない）。
    #[test]
    fn batch_rename_with_one_unrestorable_entry_is_not_undoable() {
        let mut rec = batch_rename_record(local_fs());
        let OperationRecord::BatchRename { undo, .. } = &mut rec else {
            unreachable!()
        };
        undo.entries[1].old_path = unpaired_surrogate_path();
        undo.entries[1].old_name = "a\u{FFFD}b.txt".to_string();
        assert!(!rec.is_undoable());
    }

    /// 投入時の「全件成功すればこうなる」リスト（old{n} -> new{n} を n 件）。
    fn pending_batch(fs: Arc<dyn FileSystem>, n: u32) -> PendingBatchRename {
        use crate::application::batch_rename::RenamedEntry;
        PendingBatchRename {
            fs,
            undo: BatchRenameUndo {
                entries: (1..=n)
                    .map(|i| RenamedEntry {
                        old_path: PathBuf::from(format!("C:\\d\\old{i}.txt")),
                        old_name: format!("old{i}.txt"),
                        new_path: PathBuf::from(format!("C:\\d\\new{i}.txt")),
                        new_name: format!("new{i}.txt"),
                    })
                    .collect(),
            },
        }
    }

    /// 実績（実際に改名できた対）を載せた完了通知。
    fn renamed_info(n: u32, clean: bool) -> TransferUndoInfo {
        TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: (1..=n)
                .map(|i| {
                    (
                        PathBuf::from(format!("C:\\d\\old{i}.txt")),
                        PathBuf::from(format!("C:\\d\\new{i}.txt")),
                    )
                })
                .collect(),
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
        }
    }

    /// 単独リネームの前向き記録（計画上は `C:\d\a.txt` -> `C:\d\b.txt`）。
    fn rename_record() -> OperationRecord {
        OperationRecord::Rename {
            fs: local_fs(),
            old_path: PathBuf::from("C:\\d\\a.txt"),
            old_name: "a.txt".to_string(),
            new_path: PathBuf::from("C:\\d\\b.txt"),
            new_name: "b.txt".to_string(),
        }
    }

    pub(super) fn rename_info(old: &str, new: &str) -> TransferUndoInfo {
        let mut info = renamed_info(0, true);
        info.items = vec![(PathBuf::from(old), PathBuf::from(new))];
        info
    }

    fn rename_dest(rec: &OperationRecord) -> (PathBuf, String) {
        match rec {
            OperationRecord::Rename {
                new_path, new_name, ..
            } => (new_path.clone(), new_name.clone()),
            _ => panic!("Rename が返るべき"),
        }
    }

    /// #2353: シェルが衝突回避で付けた実宛先（`b (2).txt`）が記録される。計画上の `b.txt` の
    /// ままだと、Undo が衝突した他人のファイルを改名する。
    #[test]
    fn build_rename_record_uses_actual_destination() {
        let info = rename_info("C:\\d\\a.txt", "C:\\d\\b (2).txt");
        let rec = build_rename_record(rename_record(), Some(&info));
        assert_eq!(
            rename_dest(&rec),
            (PathBuf::from("C:\\d\\b (2).txt"), "b (2).txt".to_string())
        );
    }

    /// #2353: 実宛先を運ばない FS（`None`）や旧パスの合わない対、`Rename` 以外は変えない。
    #[test]
    fn build_rename_record_keeps_plan_without_actual() {
        let planned = (PathBuf::from("C:\\d\\b.txt"), "b.txt".to_string());
        assert_eq!(
            rename_dest(&build_rename_record(rename_record(), None)),
            planned
        );
        let other = rename_info("C:\\d\\zzz.txt", "C:\\d\\b (2).txt");
        assert_eq!(
            rename_dest(&build_rename_record(rename_record(), Some(&other))),
            planned
        );
        assert!(matches!(
            build_rename_record(opaque(), Some(&other)),
            OperationRecord::Opaque { op_type: 999 }
        ));
    }

    /// #2353: 完了通知の実績が `apply_completion` を経て、積まれる Rename に反映される。
    #[test]
    fn forward_rename_completion_records_actual_destination() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Forward(rename_record()));
        let info = rename_info("C:\\d\\a.txt", "C:\\d\\b (2).txt");
        assert!(s.apply_completion(id, true, Some(info), Vec::new()));
        assert_eq!(
            rename_dest(&s.undo_stack.last().expect("積まれる").record),
            (PathBuf::from("C:\\d\\b (2).txt"), "b (2).txt".to_string())
        );
    }

    fn create_dir_rec(fs: Arc<dyn FileSystem>) -> OperationRecord {
        OperationRecord::Create {
            fs,
            created: PathBuf::from("C:\\d\\folder"),
            name: "folder".to_string(),
            kind: CreateKind::Dir {
                parent: PathBuf::from("C:\\d"),
            },
        }
    }

    fn created_of(rec: &OperationRecord) -> (PathBuf, String) {
        match rec {
            OperationRecord::Create { created, name, .. } => (created.clone(), name.clone()),
            _ => panic!("Create が返るべき"),
        }
    }

    /// #2344: 新規フォルダーは完了通知が運んだ実パス（シェルが衝突で付けた `folder (2)`）で
    /// 記録される。計画の `folder` のままだと、Undo が衝突した他人のフォルダーを消す。
    #[test]
    fn forward_create_dir_completion_records_actual_created_path() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Forward(create_dir_rec(fs)));
        let info = rename_info("C:\\d", "C:\\d\\folder (2)");
        assert!(s.apply_completion(id, true, Some(info), Vec::new()));
        assert_eq!(
            created_of(&s.undo_stack.last().expect("積まれる").record),
            (PathBuf::from("C:\\d\\folder (2)"), "folder (2)".to_string())
        );
    }

    /// #2344: やり直し（Redo）で作り直した新規フォルダーも実パスで積み直す。前向きだけ直すと、
    /// やり直しで `folder (2)` になったとき次の Undo が他人の `folder` を消す。
    #[test]
    fn redo_create_dir_completion_records_actual_created_path() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let info = rename_info("C:\\d", "C:\\d\\folder (2)");
        assert_eq!(
            created_of(&rebuild_redo_record(create_dir_rec(fs), Some(info))),
            (PathBuf::from("C:\\d\\folder (2)"), "folder (2)".to_string())
        );
    }

    /// #2344: 途中の階層を含む名前（`2024/Q1`）は最後のセグメントだけが実名になる。丸ごと
    /// `Q1` にすると Redo が親の直下に作る。
    #[test]
    fn build_create_dir_record_keeps_intermediate_segments_of_the_name() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let rec = OperationRecord::Create {
            fs,
            created: PathBuf::from("C:\\d\\2024\\Q1"),
            name: "2024/Q1".to_string(),
            kind: CreateKind::Dir {
                parent: PathBuf::from("C:\\d"),
            },
        };
        let info = rename_info("C:\\d", "C:\\d\\2024\\Q1");
        assert_eq!(
            created_of(&build_create_dir_record(rec, Some(&info))),
            (PathBuf::from("C:\\d\\2024\\Q1"), "2024/Q1".to_string())
        );
    }

    /// #2344: 実績が無い・取り消せない FS（クラウド）・`Dir` 以外は計画のまま。
    #[test]
    fn build_create_dir_record_keeps_plan_otherwise() {
        let planned = (PathBuf::from("C:\\d\\folder"), "folder".to_string());
        let local: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        assert_eq!(
            created_of(&build_create_dir_record(create_dir_rec(local), None)),
            planned
        );
        let cloud: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let info = rename_info("C:\\d", "id-chain/0xABC");
        assert_eq!(
            created_of(&build_create_dir_record(create_dir_rec(cloud), Some(&info))),
            planned
        );
        assert!(matches!(
            build_create_dir_record(opaque(), Some(&info)),
            OperationRecord::Opaque { op_type: 999 }
        ));
    }

    fn rename_source(rec: &OperationRecord) -> (PathBuf, String) {
        match rec {
            OperationRecord::Rename {
                old_path, old_name, ..
            } => (old_path.clone(), old_name.clone()),
            _ => panic!("Rename が返るべき"),
        }
    }

    /// `C:\d\a.txt -> C:\d\b.txt` と `C:\d\c.txt -> C:\d\e.txt` の一括リネーム。
    fn two_item_batch_rename() -> OperationRecord {
        use crate::application::batch_rename::RenamedEntry;
        let entry = |old: &str, new: &str| RenamedEntry {
            old_path: PathBuf::from(format!("C:\\d\\{old}")),
            old_name: old.to_string(),
            new_path: PathBuf::from(format!("C:\\d\\{new}")),
            new_name: new.to_string(),
        };
        OperationRecord::BatchRename {
            fs: local_fs(),
            undo: BatchRenameUndo {
                entries: vec![entry("a.txt", "b.txt"), entry("c.txt", "e.txt")],
            },
        }
    }

    fn batch_entries(rec: &OperationRecord) -> Vec<(String, String)> {
        match rec {
            OperationRecord::BatchRename { undo, .. } => undo
                .entries
                .iter()
                .map(|e| {
                    // パスと表示名が食い違っていないことも同時に見る。
                    assert_eq!(e.old_path.file_name().unwrap().to_str(), Some(&*e.old_name));
                    assert_eq!(e.new_path.file_name().unwrap().to_str(), Some(&*e.new_name));
                    (e.old_name.clone(), e.new_name.clone())
                })
                .collect(),
            _ => panic!("BatchRename が返るべき"),
        }
    }

    fn history(record: OperationRecord) -> HistoryEntry {
        HistoryEntry {
            meta: EntryMeta::default(),
            record,
            tag_changes: Vec::new(),
            tag_spans: None,
        }
    }

    /// #2353: 単独リネームの Undo（`b.txt -> a.txt`）が、改名後に利用者が作った `a.txt` と衝突して
    /// `a (2).txt` に戻ったら、Redo の出所を `a (2).txt` にする。`a.txt` のままだと Redo が
    /// **利用者のファイル**を改名する。
    #[test]
    fn undo_of_rename_that_collided_redoes_from_the_actual_name() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Undo(history(rename_record())));
        let info = rename_info("C:\\d\\b.txt", "C:\\d\\a (2).txt");
        assert!(s.apply_completion(id, true, Some(info), Vec::new()));
        let rec = &s.redo_stack.last().expect("Redo へ積まれる").record;
        assert_eq!(
            rename_source(rec),
            (PathBuf::from("C:\\d\\a (2).txt"), "a (2).txt".to_string())
        );
        assert_eq!(
            rename_dest(rec),
            (PathBuf::from("C:\\d\\b.txt"), "b.txt".to_string()),
            "改名後の側は変えない"
        );
    }

    /// #2353: 単独リネームの Redo（`a.txt -> b.txt`）が衝突して `b (2).txt` になったら、次の Undo が
    /// そこから戻るようにする。
    #[test]
    fn redo_of_rename_that_collided_undoes_from_the_actual_name() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Redo(history(rename_record())));
        let info = rename_info("C:\\d\\a.txt", "C:\\d\\b (2).txt");
        assert!(s.apply_completion(id, true, Some(info), Vec::new()));
        let rec = &s.undo_stack.last().expect("Undo へ積まれる").record;
        assert_eq!(
            rename_dest(rec),
            (PathBuf::from("C:\\d\\b (2).txt"), "b (2).txt".to_string())
        );
    }

    /// #2353: 一括リネームの Undo / Redo も、実績に現れた項目だけを実名へ直す（現れない項目は計画どおり）。
    #[test]
    fn undo_and_redo_of_batch_rename_follow_the_actual_names() {
        let mut s = UndoState::default();
        let undo_id = JobId::from_raw(1);
        s.pending.insert(
            undo_id,
            JobHistoryContext::Undo(history(two_item_batch_rename())),
        );
        // 戻しは `new_path -> old_name`。`b.txt` の戻しだけ衝突した。
        let info = rename_info("C:\\d\\b.txt", "C:\\d\\a (2).txt");
        assert!(s.apply_completion(undo_id, true, Some(info), Vec::new()));
        let undone = s.redo_stack.pop().expect("Redo へ積まれる").record;
        assert_eq!(
            batch_entries(&undone),
            vec![
                ("a (2).txt".to_string(), "b.txt".to_string()),
                ("c.txt".to_string(), "e.txt".to_string()),
            ]
        );

        let redo_id = JobId::from_raw(2);
        s.pending
            .insert(redo_id, JobHistoryContext::Redo(history(undone)));
        // やり直しは `old_path -> new_name`。今度は `c.txt` 側が衝突した。
        let info = rename_info("C:\\d\\c.txt", "C:\\d\\e (2).txt");
        assert!(s.apply_completion(redo_id, true, Some(info), Vec::new()));
        assert_eq!(
            batch_entries(&s.undo_stack.last().expect("Undo へ積まれる").record),
            vec![
                ("a (2).txt".to_string(), "b.txt".to_string()),
                ("c.txt".to_string(), "e (2).txt".to_string()),
            ]
        );
    }

    /// #2353（PR#2355 レビュー P1）: 一括リネームの前向きの記録も、完了通知の実績（実宛先）で
    /// 確定する。投入時のエントリは計画値で、プランの後に他プロセスが `b.txt` を作るとシェルは
    /// `b (2).txt` を付ける——計画のまま積むと次の Undo が衝突相手の `b.txt` を改名する。実績に
    /// 現れない項目は積まず、計画どおりの項目はそのまま。
    #[test]
    fn forward_batch_rename_completion_records_actual_destinations() {
        use crate::application::batch_rename::RenamedEntry;
        let entry = |old: &str, new: &str| RenamedEntry {
            old_path: PathBuf::from(format!("C:\\d\\{old}")),
            old_name: old.to_string(),
            new_path: PathBuf::from(format!("C:\\d\\{new}")),
            new_name: new.to_string(),
        };
        let pending = PendingBatchRename {
            fs: local_fs(),
            undo: BatchRenameUndo {
                entries: vec![
                    entry("a.txt", "b.txt"),
                    entry("c.txt", "e.txt"),
                    entry("f.txt", "g.txt"),
                ],
            },
        };
        let mut info = renamed_info(0, false);
        info.items = vec![
            (
                PathBuf::from("C:\\d\\a.txt"),
                PathBuf::from("C:\\d\\b (2).txt"),
            ),
            (PathBuf::from("C:\\d\\c.txt"), PathBuf::from("C:\\d\\e.txt")),
        ];
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::ForwardBatchRename(pending));
        assert!(s.apply_completion(id, false, Some(info), Vec::new()));
        assert_eq!(
            batch_entries(&s.undo_stack.last().expect("積まれる").record),
            vec![
                ("a.txt".to_string(), "b (2).txt".to_string()),
                ("c.txt".to_string(), "e.txt".to_string()),
            ]
        );
    }

    /// #2353: 戻しが `a (2).txt` に着地したら、当てるタグの付け替えも積み直す付け替えも
    /// `a (2).txt` へ向ける。記録どおり `a.txt` へ当てると、改名の後に利用者が作った `a.txt` に
    /// タグが付き、自分のファイルからは外れる。
    #[test]
    fn undo_of_rename_that_collided_retargets_the_tag_changes() {
        let key = |p: &str| {
            crate::domain::virtual_path::VirtualPath::Physical(PathBuf::from(p)).to_canonical_url()
        };
        let moved = |from: &str, to: &str| TagKeyChange::Moved {
            from: key(from),
            to: key(to),
            tags: Vec::new(),
        };
        let done = HistoryEntry {
            meta: EntryMeta::default(),
            record: rename_record(),
            tag_changes: vec![moved("C:\\d\\a.txt", "C:\\d\\b.txt")],
            tag_spans: None,
        };
        let info = rename_info("C:\\d\\b.txt", "C:\\d\\a (2).txt");
        let expected = vec![moved("C:\\d\\a (2).txt", "C:\\d\\b.txt")];
        assert_eq!(history_tag_changes(&done, true, Some(&info)), expected);

        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending.insert(id, JobHistoryContext::Undo(done));
        assert!(s.apply_completion(id, true, Some(info), Vec::new()));
        assert_eq!(
            s.redo_stack.last().expect("Redo へ積まれる").tag_changes,
            expected
        );
    }

    /// #2353: 実績を運ばない FS（`None`）の Undo / Redo では記録を変えない。
    #[test]
    fn undo_and_redo_of_rename_keep_the_record_without_actual() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Undo(history(rename_record())));
        assert!(s.apply_completion(id, true, None, Vec::new()));
        let rec = s.redo_stack.pop().expect("Redo へ積まれる").record;
        assert_eq!(
            rename_source(&rec),
            (PathBuf::from("C:\\d\\a.txt"), "a.txt".to_string())
        );
        let id = JobId::from_raw(2);
        s.pending.insert(id, JobHistoryContext::Redo(history(rec)));
        assert!(s.apply_completion(id, true, None, Vec::new()));
        assert_eq!(
            rename_dest(&s.undo_stack.last().expect("Undo へ積まれる").record),
            (PathBuf::from("C:\\d\\b.txt"), "b.txt".to_string())
        );
    }

    /// 3 件の一括リネーム記録（`old{i}.txt <-> new{i}.txt`、i = 1..=3）。
    fn batch3(tag_changes: Vec<TagKeyChange>, tag_spans: Option<Vec<usize>>) -> HistoryEntry {
        HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::BatchRename {
                fs: local_fs(),
                undo: pending_batch(local_fs(), 3).undo,
            },
            tag_changes,
            tag_spans,
        }
    }

    /// 戻し（`undo`）／やり直し（`!undo`）の実績。`done` は済んだ項目の 0 始まり番号、`back` は
    /// 着地名の上書き（番号 -> 名前）。戻しは `new_path -> old`、やり直しは `old_path -> new`。
    fn batch_progress(undo: bool, done: &[usize], back: &[(usize, &str)]) -> TransferUndoInfo {
        let mut info = renamed_info(0, false);
        info.items = done
            .iter()
            .map(|&i| {
                let n = i + 1;
                let (from, to) = if undo {
                    (format!("new{n}.txt"), format!("old{n}.txt"))
                } else {
                    (format!("old{n}.txt"), format!("new{n}.txt"))
                };
                let to = back
                    .iter()
                    .find(|(j, _)| *j == i)
                    .map_or(to, |(_, name)| (*name).to_string());
                (
                    PathBuf::from(format!("C:\\d\\{from}")),
                    PathBuf::from(format!("C:\\d\\{to}")),
                )
            })
            .collect();
        info
    }

    /// 記録の `old_name` を並べる（どの項目が載っているかの見分け用）。
    fn old_names(entry: &HistoryEntry) -> Vec<String> {
        match &entry.record {
            OperationRecord::BatchRename { undo, .. } => {
                undo.entries.iter().map(|e| e.old_name.clone()).collect()
            }
            _ => panic!("BatchRename が返るべき"),
        }
    }

    fn tag_moved(i: u32) -> TagKeyChange {
        TagKeyChange::Moved {
            from: format!("k{i}"),
            to: format!("n{i}"),
            tags: Vec::new(),
        }
    }

    fn complete_history(
        s: &mut UndoState,
        ctx: JobHistoryContext,
        success: bool,
        info: Option<TransferUndoInfo>,
    ) {
        let id = JobId::from_raw(77);
        s.pending.insert(id, ctx);
        assert!(s.apply_completion(id, success, info, Vec::new()));
    }

    /// #2358: 一括リネームの Undo が部分失敗したら、戻せた項目（0・2 番）だけが Redo へ、戻せな
    /// かった項目（1 番）は Undo に残る。全体を Undo へ戻すと、戻せなかった項目が次の Undo の
    /// 投入前チェックで記録ごと破棄され二度と戻せず、戻った項目は Redo できない。
    #[test]
    fn batch_rename_undo_partial_failure_moves_done_to_redo_and_rest_to_undo() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(batch3(Vec::new(), None)),
            false,
            Some(batch_progress(true, &[0, 2], &[])),
        );
        assert_eq!(s.undo_stack.len(), 1);
        assert_eq!(s.redo_stack.len(), 1);
        assert_eq!(old_names(&s.undo_stack[0]), vec!["old2.txt"]);
        assert_eq!(old_names(&s.redo_stack[0]), vec!["old1.txt", "old3.txt"]);
    }

    /// #2358: Redo 側も対称。やり直せた項目だけが Undo へ、残りは Redo に残る。
    #[test]
    fn batch_rename_redo_partial_failure_moves_done_to_undo_and_rest_to_redo() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(batch3(Vec::new(), None)),
            false,
            Some(batch_progress(false, &[1], &[])),
        );
        assert_eq!(old_names(&s.undo_stack[0]), vec!["old2.txt"]);
        assert_eq!(old_names(&s.redo_stack[0]), vec!["old1.txt", "old3.txt"]);
    }

    /// #2358: Redo へ積む済みの部分は、戻しの実績（`a (2).txt` 等）で作り直す（#2353 と同じ）。
    #[test]
    fn batch_rename_partial_undo_rebuilds_done_part_with_actual_destination() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(batch3(Vec::new(), None)),
            false,
            Some(batch_progress(true, &[0], &[(0, "old1 (2).txt")])),
        );
        let OperationRecord::BatchRename { undo, .. } = &s.redo_stack[0].record else {
            panic!("BatchRename が返るべき");
        };
        assert_eq!(undo.entries.len(), 1);
        assert_eq!(undo.entries[0].old_name, "old1 (2).txt");
        assert_eq!(
            undo.entries[0].old_path,
            PathBuf::from("C:\\d\\old1 (2).txt")
        );
        // 戻せなかった側は記録のまま。
        assert_eq!(old_names(&s.undo_stack[0]), vec!["old2.txt", "old3.txt"]);
    }

    /// #2358: 区切りが整合していれば、タグ変更は各項目の区間のまま done / rest へ振り分ける。
    #[test]
    fn batch_rename_partial_undo_splits_tag_changes_by_spans() {
        let entry = batch3(
            vec![tag_moved(1), tag_moved(2), tag_moved(3)],
            Some(vec![1, 0, 2]),
        );
        let info = batch_progress(true, &[0, 2], &[]);
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, false, Some(&info))
        else {
            panic!("Partial が返るべき");
        };
        assert_eq!(
            done.tag_changes,
            vec![tag_moved(1), tag_moved(2), tag_moved(3)]
        );
        assert_eq!(done.tag_spans, Some(vec![1, 2]));
        assert!(rest.tag_changes.is_empty());
        assert_eq!(rest.tag_spans, Some(vec![0]));

        // 済んだのが 1 番だけなら、その項目の区間（0 件）だけが done、残りは rest。
        let info = batch_progress(true, &[1], &[]);
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, false, Some(&info))
        else {
            panic!("Partial が返るべき");
        };
        assert!(done.tag_changes.is_empty());
        assert_eq!(done.tag_spans, Some(vec![0]));
        assert_eq!(
            rest.tag_changes,
            vec![tag_moved(1), tag_moved(2), tag_moved(3)]
        );
        assert_eq!(rest.tag_spans, Some(vec![1, 2]));
    }

    /// #2358: 区切りが無い（または合計が合わない）と、どの変更が戻った項目のものか決められない。
    /// done はタグ無し、全部を rest に残す。
    #[test]
    fn partial_split_without_spans_keeps_all_tags_on_rest() {
        let info = batch_progress(true, &[0], &[]);
        for spans in [None, Some(vec![1, 1, 1])] {
            let entry = batch3(vec![tag_moved(1), tag_moved(2)], spans);
            let HistoryOutcome::Partial { done, rest } =
                split_history_outcome(&entry, true, false, Some(&info))
            else {
                panic!("Partial が返るべき");
            };
            assert!(done.tag_changes.is_empty());
            assert_eq!(done.tag_spans, None);
            assert_eq!(rest.tag_changes, vec![tag_moved(1), tag_moved(2)]);
            assert_eq!(rest.tag_spans, None);
        }
    }

    /// #2358: 失敗通知でも全項目が済んでいれば成功と同じ扱い（Undo・Redo とも元に残さない）。
    #[test]
    fn batch_rename_failed_undo_with_all_items_done_is_treated_as_success() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(batch3(Vec::new(), None)),
            false,
            Some(batch_progress(true, &[0, 1, 2], &[])),
        );
        assert!(s.undo_stack.is_empty());
        assert_eq!(s.redo_stack.len(), 1);

        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(batch3(Vec::new(), None)),
            false,
            Some(batch_progress(false, &[0, 1, 2], &[])),
        );
        assert!(s.redo_stack.is_empty());
        assert_eq!(s.undo_stack.len(), 1);
    }

    /// #2366: 部分失敗で分けた残りの再試行が 1 件も進まなくても、元のスタックへ戻す（破棄しない）。
    /// #2358 はここで記録を捨てていたが、その理由（戻し先の異常名を検証が毎回弾く）は無くなり、
    /// 残る失敗はロック・スキップ・キャンセルのような一時的なものなので、捨てると後で戻せない。
    #[test]
    fn retrying_the_partial_rest_without_progress_keeps_it() {
        for undo in [true, false] {
            let ctx = |e: HistoryEntry| {
                if undo {
                    JobHistoryContext::Undo(e)
                } else {
                    JobHistoryContext::Redo(e)
                }
            };
            let origin = |s: &mut UndoState| {
                std::mem::take(if undo {
                    &mut s.undo_stack
                } else {
                    &mut s.redo_stack
                })
            };
            let mut s = UndoState::default();
            complete_history(
                &mut s,
                ctx(batch3(Vec::new(), None)),
                false,
                Some(batch_progress(undo, &[0, 2], &[])),
            );
            let rest = origin(&mut s).pop().expect("残りが元の側へ残る");
            complete_history(
                &mut s,
                ctx(rest),
                false,
                Some(batch_progress(undo, &[], &[])),
            );
            let kept = origin(&mut s);
            assert_eq!(kept.len(), 1, "undo={undo}: 進まなかった残りを捨てない");
            assert_eq!(old_names(&kept[0]), vec!["old2.txt"], "undo={undo}");
        }
    }

    /// #2358: 1 件も済んでいない失敗（実績なし・空の実績）は従来どおり元のスタックへ戻す。
    #[test]
    fn batch_rename_failed_undo_with_nothing_done_keeps_record() {
        for info in [None, Some(batch_progress(true, &[], &[]))] {
            let mut s = UndoState::default();
            complete_history(
                &mut s,
                JobHistoryContext::Undo(batch3(Vec::new(), None)),
                false,
                info,
            );
            assert!(s.redo_stack.is_empty());
            assert_eq!(old_names(&s.undo_stack[0]).len(), 3);
        }
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(batch3(Vec::new(), None)),
            false,
            None,
        );
        assert!(s.undo_stack.is_empty());
        assert_eq!(old_names(&s.redo_stack[0]).len(), 3);
    }

    /// #2358: `BatchRename` 以外の失敗は、実績があっても従来どおり元のスタックへ戻す。
    #[test]
    fn non_batch_rename_failure_keeps_record_even_with_actual() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(history(rename_record())),
            false,
            Some(rename_info("C:\\d\\b.txt", "C:\\d\\a.txt")),
        );
        assert!(s.redo_stack.is_empty());
        assert_eq!(s.undo_stack.len(), 1);

        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(history(opaque())),
            false,
            Some(renamed_info(1, false)),
        );
        assert!(s.undo_stack.is_empty());
        assert_eq!(s.redo_stack.len(), 1);
    }

    #[test]
    fn batch_rename_full_success_records_all_entries() {
        let rec =
            build_batch_rename_record(pending_batch(local_fs(), 3), Some(renamed_info(3, true)))
                .expect("record");
        match &rec {
            OperationRecord::BatchRename { undo, .. } => assert_eq!(undo.len(), 3),
            _ => panic!("BatchRename が返るべき"),
        }
    }

    /// 途中キャンセル・部分失敗でも、実際に改名できた分だけを 1 バッチとして記録する。
    /// これが無いと半分改名された状態が履歴に載らず、次の Undo が 1 つ前の操作を取り消す。
    #[test]
    fn batch_rename_partial_records_only_completed_entries() {
        // 3 件投入・2 件成功（キャンセル相当で clean=false）。
        let rec =
            build_batch_rename_record(pending_batch(local_fs(), 3), Some(renamed_info(2, false)))
                .expect("部分成功でも記録されるべき");
        match &rec {
            OperationRecord::BatchRename { undo, .. } => {
                assert_eq!(undo.len(), 2);
                assert_eq!(undo.entries[0].new_name, "new1.txt");
                assert_eq!(undo.entries[1].new_name, "new2.txt");
            }
            _ => panic!("BatchRename が返るべき"),
        }
        assert!(rec.is_undoable(), "成功分は取り消せるべき");
    }

    /// #2358: 一括リネームの前向き記録は、項目ごとのタグ変更件数を `entries` と同順で
    /// `tag_spans` に載せる。1 番が欠けても（実績が 2 件）、件数 0 の項目があっても、区切りは
    /// 確定した `entries` に揃い合計が変更件数に一致する。合計が合わない・順序が違う（区間が
    /// 別の項目を指す）・件数を持つ項目が記録に無いなら `None`。
    #[test]
    fn forward_batch_rename_records_tag_spans_aligned_to_entries() {
        let moved = |i: u32| TagKeyChange::Moved {
            from: format!("k{i}"),
            to: format!("n{i}"),
            tags: Vec::new(),
        };
        let old = |i: u32| PathBuf::from(format!("C:\\d\\old{i}.txt"));
        let run = |changes: Vec<TagKeyChange>, spans: Vec<(PathBuf, usize)>| {
            let mut info = renamed_info(3, false);
            info.items.remove(0); // 1 番は改名できなかった。
            let mut s = UndoState::default();
            let id = JobId::from_raw(1);
            s.pending.insert(
                id,
                JobHistoryContext::ForwardBatchRename(pending_batch(local_fs(), 3)),
            );
            assert!(s.apply_completion_with_tag_spans(id, false, Some(info), changes, Some(spans)));
            s.undo_stack.pop().expect("積まれるべき")
        };

        // 実績順。件数 0 の 2 番を含む。記録されない 1 番が件数 0 で混ざっても読み飛ばす。
        let entry = run(
            vec![moved(1), moved(2)],
            vec![(old(1), 0), (old(2), 0), (old(3), 2)],
        );
        let OperationRecord::BatchRename { undo, .. } = &entry.record else {
            panic!("BatchRename が返るべき");
        };
        assert_eq!(undo.entries.len(), 2);
        assert_eq!(entry.tag_spans, Some(vec![0, 2]));
        assert_eq!(entry.tag_changes.len(), 2);

        // 合計が変更件数と合わないなら区切りは持たない。
        assert_eq!(
            run(
                vec![moved(1), moved(2), moved(3)],
                vec![(old(2), 0), (old(3), 2)]
            )
            .tag_spans,
            None
        );
        // 順序が記録と違えば、件数だけ並べ替えても区間が別の項目を指すので持たない。
        assert_eq!(
            run(vec![moved(1), moved(2)], vec![(old(3), 2), (old(2), 0)]).tag_spans,
            None
        );
        // 件数を持つ項目が記録に無い（変更列に記録外の項目の分が混ざる）なら持たない。
        assert_eq!(
            run(
                vec![moved(1), moved(2)],
                vec![(old(1), 1), (old(2), 0), (old(3), 1)]
            )
            .tag_spans,
            None
        );

        // spans を渡さない経路（他の種別・不明）は None。
        let mut s = UndoState::default();
        let id = JobId::from_raw(2);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardBatchRename(pending_batch(local_fs(), 3)),
        );
        assert!(s.apply_completion(id, true, Some(renamed_info(3, true)), vec![moved(1)]));
        assert_eq!(s.undo_stack[0].tag_spans, None);
    }

    #[test]
    fn batch_rename_nothing_renamed_records_nothing() {
        // 1 件も改名できていない（即キャンセル等）なら実変更が無いので記録しない
        // （古い Undo を塞がない）。
        assert!(
            build_batch_rename_record(pending_batch(local_fs(), 3), Some(renamed_info(0, false)))
                .is_none()
        );
        assert!(build_batch_rename_record(pending_batch(local_fs(), 3), None).is_none());
    }

    /// 完了通知の実績が届けば、ジョブ失敗（キャンセル）でも `undo_stack` へ積まれる。
    #[test]
    fn forward_batch_rename_pushes_on_cancelled_job() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(40);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardBatchRename(pending_batch(local_fs(), 3)),
        );

        // success = false（OperationCancelled 相当）でも 2 件は改名済み。
        s.apply_completion(id, false, Some(renamed_info(2, false)), Vec::new());

        assert_eq!(s.undo_stack.len(), 1, "成功分が履歴へ積まれるべき");
        assert!(s.undo_stack[0].is_undoable());
        assert!(
            s.redo_stack.is_empty(),
            "新たな前向き変更なので redo は無効化"
        );
    }

    #[test]
    fn batch_rename_target_paths_flip_by_direction() {
        let rec = batch_rename_record(local_fs());
        // Undo は改名後のパスが、Redo は改名前のパスが揃っている必要がある。
        let (_, undo_targets) = target_paths(&rec, HistoryDirection::Undo).expect("undo targets");
        assert_eq!(
            undo_targets,
            vec![
                PathBuf::from("C:\\d\\new1.txt"),
                PathBuf::from("C:\\d\\new2.txt")
            ]
        );
        let (_, redo_targets) = target_paths(&rec, HistoryDirection::Redo).expect("redo targets");
        assert_eq!(
            redo_targets,
            vec![
                PathBuf::from("C:\\d\\old1.txt"),
                PathBuf::from("C:\\d\\old2.txt")
            ]
        );
    }

    /// ごみ箱内パス（復元の鍵）を組む。`$R` 名だけ渡せば済むようにしてある。
    fn trash(name: &str) -> PathBuf {
        PathBuf::from(format!("C:\\$Recycle.Bin\\x\\{name}"))
    }

    /// 削除の完了通知を組む。`captured` は `(元パス, ごみ箱内の $R 名)`。
    ///
    /// `changed_any` は**捕捉の有無と独立**に決まる（#1757）ので、材料が空でも真にできる形に
    /// してある——ここを件数から導くと、テストの側で欠陥を再現できなくなる。
    fn delete_info(captured: &[(&str, &str)]) -> TransferUndoInfo {
        // 捕捉できたものは当然「消えたもの」でもある（材料と同一性は別の枠だが、
        // ローカル FS の通常の削除では同じ集合になる）。
        let deleted: Vec<&str> = captured.iter().map(|(src, _)| *src).collect();
        TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: captured
                .iter()
                .map(|(src, name)| (PathBuf::from(src), trash(name)))
                .collect(),
            deleted_paths: deleted.iter().map(PathBuf::from).collect(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
            // 出所 FS は 1 つ（複数 FS を可逆にしないための二重ガード。#1757）。
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: true,
        }
    }

    /// **復元の材料を持たない FS**（捕捉非対応のクラウド・恒久削除）の完了通知。
    /// 消えた同一性だけを載せる。`deleted` が空なら「何かは消えたがどれとは言えない」。
    fn delete_info_without_material(deleted: &[&str]) -> TransferUndoInfo {
        TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: Vec::new(),
            deleted_paths: deleted.iter().map(PathBuf::from).collect(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: true,
        }
    }

    /// 全件捕捉＋ローカル FS → trash_paths を載せた可逆 Delete（従来どおり）。
    #[test]
    fn build_delete_record_clean_capture_is_undoable() {
        let fs = local_fs();
        let pd = PendingDelete {
            fs: Some(fs.clone()),
            paths: vec![PathBuf::from("C:\\a.txt")],
            names: vec!["a.txt".to_string()],
        };
        let rec = build_delete_record(pd, Some(delete_info(&[("C:\\a.txt", "$R1.txt")])));
        match &rec {
            OperationRecord::Delete {
                paths,
                names,
                trash_paths,
                ..
            } => {
                assert_eq!(paths, &vec![PathBuf::from("C:\\a.txt")]);
                assert_eq!(names, &vec!["a.txt".to_string()]);
                assert_eq!(trash_paths, &vec![trash("$R1.txt")]);
            }
            other => panic!("expected Delete, got {:?}", std::mem::discriminant(other)),
        }
        assert!(rec.is_undoable());
    }

    /// シェルを持たず `supports_trash_restore` を宣言する FS（Google Drive, #2712）の削除は、
    /// 捕捉したサーバー側ごみ箱のパス（`trash == src`）を載せた可逆 Delete になる。判定を
    /// シェル限定に戻すと `trash_paths` が空になり落ちる。
    #[test]
    fn delete_on_trash_restorable_remote_is_undoable() {
        let mock = MockFileSystem::new(vec![]);
        mock.set_trash_restore_support(true);
        assert!(mock.as_shell_actionable().is_none());
        let fs: Arc<dyn FileSystem> = Arc::new(mock);
        let pd = PendingDelete {
            fs: Some(fs),
            paths: vec![PathBuf::from("gdrive://A")],
            names: vec!["a.txt".to_string()],
        };
        let rec = build_delete_record(pd, Some(delete_info(&[("gdrive://A", "gdrive://A")])));
        match &rec {
            OperationRecord::Delete { trash_paths, .. } => {
                assert_eq!(trash_paths, &vec![trash("gdrive://A")]);
            }
            other => panic!("expected Delete, got {:?}", std::mem::discriminant(other)),
        }
        assert!(rec.is_undoable());
    }

    /// 対照: シェルも `supports_trash_restore` も無い FS（その他のクラウド）は、同じ材料が
    /// 来ても `trash_paths` を載せず Undo 不可のまま。
    #[test]
    fn delete_on_plain_remote_stays_not_undoable() {
        let mock = MockFileSystem::new(vec![]);
        assert!(mock.as_shell_actionable().is_none());
        let fs: Arc<dyn FileSystem> = Arc::new(mock);
        let pd = PendingDelete {
            fs: Some(fs),
            paths: vec![PathBuf::from("gdrive://A")],
            names: vec!["a.txt".to_string()],
        };
        let rec = build_delete_record(pd, Some(delete_info(&[("gdrive://A", "gdrive://A")])));
        match &rec {
            OperationRecord::Delete { trash_paths, .. } => assert!(trash_paths.is_empty()),
            other => panic!("expected Delete, got {:?}", std::mem::discriminant(other)),
        }
        assert!(!rec.is_undoable());
    }

    /// **部分的にしか消えなかった削除は、消えた分だけを可逆に記録する**（#1764）。
    ///
    /// 2 件選んで 1 件がロックで残ったとき、旧実装は全件を載せたうえで `trash_paths` を空に
    /// していた＝消えた側も復元できず、`Z` は「取り消せません」で 1 段消費するだけだった。
    /// `paths` / `names` も一緒に絞るのが要点——`trash_paths` だけ絞ると、Redo（再削除）が
    /// **消えなかった項目まで**消しにいく（`build_duplicate_record` / #1427 と同型）。
    #[test]
    fn build_delete_record_records_only_what_was_actually_deleted() {
        let fs = local_fs();
        let pd = PendingDelete {
            fs: Some(fs.clone()),
            paths: vec![
                PathBuf::from("C:\\gone.txt"),
                PathBuf::from("C:\\locked.txt"),
            ],
            names: vec!["gone.txt".to_string(), "locked.txt".to_string()],
        };
        // 捕捉できたのは 1 件だけ（もう 1 件はロックで残った）。
        let rec = build_delete_record(pd, Some(delete_info(&[("C:\\gone.txt", "$R1.txt")])));
        match &rec {
            OperationRecord::Delete {
                paths,
                names,
                trash_paths,
                ..
            } => {
                assert_eq!(
                    paths,
                    &vec![PathBuf::from("C:\\gone.txt")],
                    "残った側を Redo で巻き込まない"
                );
                assert_eq!(names, &vec!["gone.txt".to_string()]);
                assert_eq!(trash_paths, &vec![trash("$R1.txt")]);
            }
            other => panic!("expected Delete, got {:?}", std::mem::discriminant(other)),
        }
        assert!(rec.is_undoable(), "消えた側は Z で戻せる");
    }

    /// **材料が無いことは「消えなかった」ではない**（#1757）。捕捉非対応の FS は成功しても
    /// 実績が空なので、そこで実績分へ絞ると成功した削除が空のレコードになる。
    ///
    /// 同一性すら名指しできない（`deleted_paths` も空）ときは投入した全件を載せる。
    #[test]
    fn build_delete_record_without_material_keeps_every_submitted_path() {
        let fs = local_fs();
        let pd = PendingDelete {
            fs: Some(fs),
            paths: vec![PathBuf::from("C:\\a.txt"), PathBuf::from("C:\\b.txt")],
            names: vec!["a.txt".to_string(), "b.txt".to_string()],
        };
        let rec = build_delete_record(pd, Some(delete_info_without_material(&[])));
        match &rec {
            OperationRecord::Delete {
                paths, trash_paths, ..
            } => {
                assert_eq!(paths.len(), 2, "材料が無いだけで消えている");
                assert!(trash_paths.is_empty());
            }
            other => panic!("expected Delete, got {:?}", std::mem::discriminant(other)),
        }
        assert!(!rec.is_undoable(), "復元の鍵が無いので取り消せない");
    }

    /// **復元の鍵が無くても、同一性が分かれば実績分だけを記録する**（#1764 / PR#1776 レビュー）。
    ///
    /// 捕捉非対応の FS（クラウド・接続型）は 1 件ずつ消していくので途中で失敗しうる。鍵が
    /// 無いことを理由に投入した全件へ戻すと、**残っている項目まで「消した」という記録**になり、
    /// 履歴が実際の操作を表さなくなる。
    #[test]
    fn build_delete_record_without_material_still_narrows_to_what_was_deleted() {
        let fs = local_fs();
        let pd = PendingDelete {
            fs: Some(fs),
            paths: vec![PathBuf::from("C:\\gone.txt"), PathBuf::from("C:\\left.txt")],
            names: vec!["gone.txt".to_string(), "left.txt".to_string()],
        };
        let rec = build_delete_record(pd, Some(delete_info_without_material(&["C:\\gone.txt"])));
        match &rec {
            OperationRecord::Delete {
                paths,
                names,
                trash_paths,
                ..
            } => {
                assert_eq!(paths, &vec![PathBuf::from("C:\\gone.txt")]);
                assert_eq!(names, &vec!["gone.txt".to_string()]);
                assert!(trash_paths.is_empty(), "復元の鍵は無い");
            }
            other => panic!("expected Delete, got {:?}", std::mem::discriminant(other)),
        }
        assert!(!rec.is_undoable());
    }

    #[test]
    fn build_delete_record_missing_info_is_not_undoable() {
        // 捕捉情報なし（通知を載せない経路）→ 非可逆 Delete。
        let fs = local_fs();
        let pd = PendingDelete {
            fs: Some(fs),
            paths: vec![PathBuf::from("C:\\a.txt")],
            names: vec!["a.txt".to_string()],
        };
        let rec = build_delete_record(pd, None);
        assert!(!rec.is_undoable());
    }

    /// 投入時の文脈は、**ジョブへ渡すのと同じ項目列**から対象 FS と paths/names を導く（#1757）。
    ///
    /// 出所が割れていれば `fs` は `None`——代表 1 つを載せると、Redo（再削除）が別 FS のパスを
    /// その FS へ投げる（#1545 の事故形）。
    #[test]
    fn a_pending_delete_derives_its_fs_from_the_item_list() {
        let local = local_fs();
        let cloud: Arc<dyn FileSystem> = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]));
        let src = |path: &str, name: &str, fs: &Arc<dyn FileSystem>| TransferSource {
            path: PathBuf::from(path),
            name: name.to_string(),
            fs: fs.clone(),
            rel_dir: Vec::new(),
            dest_name: None,
            descend: None,
            subtree: None,
        };

        let single = PendingDelete::from_sources(&[
            src("C:\\a.txt", "a.txt", &local),
            src("C:\\b.txt", "b.txt", &local),
        ]);
        assert!(single.fs.is_some(), "同一 FS の選択なら対象 FS は定まる");
        assert_eq!(
            single.paths,
            vec![PathBuf::from("C:\\a.txt"), PathBuf::from("C:\\b.txt")]
        );
        assert_eq!(single.names, vec!["a.txt", "b.txt"]);

        let mixed = PendingDelete::from_sources(&[
            src("C:\\a.txt", "a.txt", &local),
            src("gdrive://x", "報告書", &cloud),
        ]);
        assert!(
            mixed.fs.is_none(),
            "複数 FS にまたがる削除は逆操作の材料を持たない"
        );
        assert_eq!(mixed.names, vec!["a.txt", "報告書"], "表示名は項目列のもの");
    }

    /// **失敗した削除でも、消えたものがあれば履歴に積む**（#1757 / PR#1773 レビュー P1）。
    ///
    /// 複数 FS にまたがる削除は FS ごとに順に実行するので、グループ 1 が成功しグループ 2 が
    /// 失敗する。ここを `success` だけで見ると、実体が消えているのに履歴へ何も載らず、直後の
    /// `Z` が**一つ前の無関係な操作**を取り消す（#1720 と同じ失敗条件）。
    #[test]
    fn a_failed_delete_that_trashed_something_still_lands_in_the_history() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(1757);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardDelete(PendingDelete {
                fs: None, // 複数 FS にまたがる削除
                paths: vec![PathBuf::from("C:\\a.txt"), PathBuf::from("gdrive://x")],
                names: vec!["a.txt".to_string(), "報告書".to_string()],
            }),
        );
        // グループ 1（ローカル）は消せた。グループ 2（クラウド）で失敗＝ジョブは Err。
        let info = TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: vec![(
                PathBuf::from("C:\\a.txt"),
                PathBuf::from("C:\\$Recycle.Bin\\x\\$R1.txt"),
            )],
            clean: false,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: true,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        };

        assert!(s.apply_completion(id, false, Some(info), Vec::new()));
        assert!(
            matches!(
                s.undo_stack.last().map(|e| &e.record),
                Some(OperationRecord::Opaque {
                    op_type: crate::application::job_manager::file_op::DELETE_ITEMS
                })
            ),
            "消えたものがあるなら失敗でも履歴に積む: {:?}",
            s.undo_stack.len()
        );
        assert!(
            s.redo_stack.is_empty(),
            "実変更があったので redo 系列は無効"
        );
    }

    /// **捕捉非対応の FS が先に成功した削除も履歴に載ること**（PR#1773 レビュー P1 の再指摘）。
    ///
    /// クラウド FS の `delete_items` は成功しても `Ok(Vec::new())` を返す。その後のグループが
    /// 失敗すると `items` は空のままなので、**捕捉件数で「消えたか」を測ると
    /// 「何も起きなかった」と読める**——サーバー側ごみ箱へ移動済みなのに履歴へ載らず、
    /// 直後の `Z` が一つ前の無関係な操作を取り消す。判定は `changed_any` に乗せる。
    #[test]
    fn a_failed_delete_lands_in_the_history_even_when_nothing_was_captured() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(1764);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardDelete(PendingDelete {
                fs: None,
                paths: vec![PathBuf::from("gdrive://x"), PathBuf::from("C:\\a.txt")],
                names: vec!["報告書".to_string(), "a.txt".to_string()],
            }),
        );
        // グループ 1（クラウド）は消せたが捕捉非対応で実績は空。グループ 2 で失敗。
        let info = TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: Vec::new(),
            clean: false,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: true,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        };

        assert!(s.apply_completion(id, false, Some(info), Vec::new()));
        assert_eq!(
            s.undo_stack.len(),
            1,
            "捕捉できていなくても、消えたなら履歴に積む"
        );
        assert!(!s.undo_stack[0].is_undoable(), "積まれるが取り消せない");
        assert!(
            s.redo_stack.is_empty(),
            "実変更があったので redo 系列は無効"
        );
    }

    /// **グループ内で部分的に失敗した削除は、消えた分を可逆に積む**（#1764）。
    ///
    /// 2 件選んで 1 件がロックで残った削除は `Err` で返るが、もう 1 件はごみ箱にある。旧実装は
    /// ここで何も積まず（`success` のときだけ積んでいた）、直後の `Z` が一つ前の無関係な操作を
    /// 取り消した。#1757 で `Opaque` は積むようになったが、それだと**消えた側も戻せない**。
    #[test]
    fn a_partially_failed_delete_is_still_undoable_for_what_it_removed() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(1764);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardDelete(PendingDelete {
                fs: Some(local_fs()),
                paths: vec![
                    PathBuf::from("C:\\gone.txt"),
                    PathBuf::from("C:\\locked.txt"),
                ],
                names: vec!["gone.txt".to_string(), "locked.txt".to_string()],
            }),
        );

        // 1 件だけ消えて（捕捉あり）、もう 1 件はロックで残った＝ジョブは Err。
        assert!(s.apply_completion(
            id,
            false,
            Some(delete_info(&[("C:\\gone.txt", "$R1.txt")])),
            Vec::new()
        ));
        let record = &s.undo_stack.last().expect("消えた分は履歴に積む").record;
        match record {
            OperationRecord::Delete {
                paths, trash_paths, ..
            } => {
                assert_eq!(
                    paths,
                    &vec![PathBuf::from("C:\\gone.txt")],
                    "Redo が残った側を巻き込まない"
                );
                assert_eq!(trash_paths.len(), 1);
            }
            other => panic!("expected Delete, got {:?}", std::mem::discriminant(other)),
        }
        assert!(record.is_undoable(), "消えた側は Z で戻せる");
        assert!(
            s.redo_stack.is_empty(),
            "実変更があったので redo 系列は無効"
        );
    }

    /// 1 件も消えなかった失敗は積まない（実変更が無いので履歴に載せる理由がない）。
    #[test]
    fn a_failed_delete_that_removed_nothing_is_not_recorded() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(1758);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardDelete(PendingDelete {
                fs: Some(local_fs()),
                paths: vec![PathBuf::from("C:\\a.txt")],
                names: vec!["a.txt".to_string()],
            }),
        );
        let info = TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: Vec::new(),
            clean: false,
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
        };

        assert!(s.apply_completion(id, false, Some(info), Vec::new()));
        assert!(s.undo_stack.is_empty(), "何も消えていない失敗は積まない");
        assert_eq!(s.redo_stack.len(), 1, "redo 系列もそのまま");
    }

    /// 対象 FS が 1 つに定まらない削除は `Opaque` として積む（#1757）。
    ///
    /// `trash_paths` を空にした `Delete` にすると、記録としては残るが **Redo が別 FS のパスを
    /// 1 つの FS へ投げる**。記録そのものは落とさない（#541 / #1758——`Opaque` なので直後の
    /// `Z` は「取り消せません」で止まり、一つ前の操作を飛び越えない）。
    #[test]
    fn a_multi_fs_delete_is_recorded_as_opaque() {
        let pd = PendingDelete {
            fs: None,
            paths: vec![PathBuf::from("C:\\a.txt"), PathBuf::from("gdrive://x")],
            names: vec!["a.txt".to_string(), "報告書".to_string()],
        };
        // 実績（ごみ箱内パス）が載っていても、可逆な Delete へは倒さない。
        let rec = build_delete_record(pd, Some(delete_info(&[("C:\\a.txt", "$R1.txt")])));
        assert!(
            matches!(
                rec,
                OperationRecord::Opaque {
                    op_type: crate::application::job_manager::file_op::DELETE_ITEMS
                }
            ),
            "複数 FS の削除は DELETE_ITEMS の Opaque として積む"
        );
        assert!(!rec.is_undoable());
    }

    #[test]
    fn redo_delete_refreshes_trash_paths() {
        // Delete の Redo（再削除）は新しい $R パスを捕捉する。次の Undo が使えるよう、戻すレコードの
        // trash_paths は古いものではなく再削除で捕捉した新しいパスに更新されること（#563）。
        let mut s = UndoState::default();
        let fs = local_fs();
        let stale = OperationRecord::Delete {
            virtual_trash: None,
            fs: fs.clone(),
            paths: vec![PathBuf::from("C:\\a.txt")],
            names: vec!["a.txt".to_string()],
            trash_paths: vec![PathBuf::from("C:\\$Recycle.Bin\\x\\$ROLD.txt")],
        };
        let id = JobId::from_raw(30);
        s.pending.insert(id, JobHistoryContext::Redo(stale.into()));
        let fresh = TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: vec![(
                PathBuf::from("C:\\a.txt"),
                PathBuf::from("C:\\$Recycle.Bin\\x\\$RNEW.txt"),
            )],
            clean: true,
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
        };

        s.apply_completion(id, true, Some(fresh), Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        match &s.undo_stack[0].record {
            OperationRecord::Delete { trash_paths, .. } => {
                assert_eq!(
                    trash_paths,
                    &vec![PathBuf::from("C:\\$Recycle.Bin\\x\\$RNEW.txt")],
                    "再削除で捕捉した新しい $R パスに更新されるべき"
                );
            }
            other => panic!("expected Delete, got {:?}", std::mem::discriminant(other)),
        }
        assert!(s.undo_stack[0].is_undoable());
    }

    #[test]
    fn forward_delete_clean_pushes_undoable_delete() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let fs = local_fs();
        let id = JobId::from_raw(20);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardDelete(PendingDelete {
                fs: Some(fs.clone()),
                paths: vec![PathBuf::from("C:\\a.txt")],
                names: vec!["a.txt".to_string()],
            }),
        );
        let info = TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: vec![(
                PathBuf::from("C:\\a.txt"),
                PathBuf::from("C:\\$Recycle.Bin\\x\\$R1.txt"),
            )],
            clean: true,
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
        };

        s.apply_completion(id, true, Some(info), Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.undo_stack[0].is_undoable());
        assert!(s.redo_stack.is_empty());
    }

    /// 仮想ごみ箱の片付け（#2714）は退避フォルダー（利用者の実体ではない）の恒久削除で、
    /// 取り消す対象が無い。記録対象に入れると直後の `Z` が履歴の空きを埋める。
    #[test]
    fn discard_virtual_trash_is_not_recorded() {
        use crate::application::job_manager::file_op as op;
        assert!(!UndoController::is_recordable_mutation(
            op::DISCARD_VIRTUAL_TRASH
        ));
    }

    #[test]
    fn record_opaque_is_recordable_mutation() {
        use crate::application::job_manager::file_op as op;
        assert!(UndoController::is_recordable_mutation(op::COPY_ITEMS));
        assert!(UndoController::is_recordable_mutation(op::MOVE_ITEMS));
        // 削除でここへ来るのは恒久削除だけ（通常削除は pending 文脈が消費する）。取り返しの
        // つかない操作を履歴から落とさないため記録対象に含める（#1758）。
        assert!(UndoController::is_recordable_mutation(op::DELETE_ITEMS));
        // 復元でここへ来るのは「すべて元に戻す」だけ（削除の Undo は pending 文脈が消費する）。
        // 積まないと直後の `Z` が一つ前の無関係な操作を取り消す（#1784）。
        assert!(UndoController::is_recordable_mutation(op::RESTORE_ITEMS));
        // チェックサムファイルの作成（#1391）は生成物を消す逆操作を持たないので記録だけ。
        // 積まないと直後の `Z` が一つ前の無関係な操作を取り消す。検証は何も変えない。
        assert!(UndoController::is_recordable_mutation(op::CREATE_CHECKSUM));
        assert!(UndoController::is_recordable_mutation(op::CONVERT_TEXT));
        // 画像の回転（#2016）は再エンコードの 2 本目だけが文脈なしで来る（記録だけ）。
        assert!(UndoController::is_recordable_mutation(op::ROTATE_IMAGES));
        assert!(!UndoController::is_recordable_mutation(
            op::VERIFY_CHECKSUMS
        ));
        // 可逆系（pending 経由で記録）は Opaque 記録対象に含めない。
        assert!(!UndoController::is_recordable_mutation(op::RENAME));
    }

    /// **復元だけは `success` を実変更の代理にしない**こと（#1784）。
    ///
    /// 規則を `is_recordable_mutation` と分けてあるのはここが op ごとに違うため。表と実装を
    /// 同じ入力から突き合わせる（#1197 の型）。
    #[test]
    fn only_the_restore_requires_real_evidence() {
        use crate::application::job_manager::file_op as op;
        // (op, success, changed_any, 積むか)
        let cases = [
            (op::RESTORE_ITEMS, true, false, false),
            (op::RESTORE_ITEMS, true, true, true),
            (op::RESTORE_ITEMS, false, true, true),
            (op::RESTORE_ITEMS, false, false, false),
            (op::DELETE_ITEMS, true, false, true),
            (op::DELETE_ITEMS, false, true, true),
            (op::DELETE_ITEMS, false, false, false),
            (op::COPY_ITEMS, true, false, true),
        ];
        for (op_type, success, changed_any, expected) in cases {
            assert_eq!(
                UndoController::has_mutation_evidence(op_type, success, changed_any),
                expected,
                "op={op_type} success={success} changed_any={changed_any}"
            );
        }
    }

    /// 恒久削除（#862）の完了は履歴に `Opaque` として載ること（#1758）。
    ///
    /// 恒久削除は `ForwardDelete` 文脈を登録しないので、完了通知はどの pending にも該当しない。
    /// ここで記録しないと直後の `Z` が**一つ前の無関係な操作**を取り消す（#541 の厳密逆順が破れる）。
    #[test]
    fn permanent_delete_completion_records_an_entry_that_blocks_undo() {
        let (mut state, _cfg) = make_window_state();
        // 一つ前の操作として「取り消せる」レコードを積んでおく。恒久削除が履歴に載らないと、
        // 直後の `Z` はこれを取り消してしまう。
        state.ui.undo.undo_stack.push(rename_rec(local_fs()).into());
        state.ui.undo.redo_stack.push(opaque().into());
        assert!(
            state.ui.undo.undo_stack[0].is_undoable(),
            "前提: 一つ前の操作は取り消せる（そうでないとこのテストのシナリオが成立しない）"
        );

        UndoController::handle_completion(
            &mut state,
            JobId::from_raw(1758),
            crate::application::job_manager::file_op::DELETE_ITEMS,
            true,
            None,
        );

        assert_eq!(
            state.ui.undo.undo_stack.len(),
            2,
            "恒久削除も履歴に積まれる（一つ前の操作を先頭から押し下げる）"
        );
        assert!(
            !state.ui.undo.undo_stack.last().unwrap().is_undoable(),
            "積まれるが取り消せない（`Opaque`）"
        );
        assert!(
            state.ui.undo.redo_stack.is_empty(),
            "新規の前向き操作なので redo 系列は無効化される"
        );
    }

    /// **失敗した恒久削除でも、戻せない形で失われていれば履歴に積む**
    /// （#1757 / PR#1773 レビュー P1）。
    ///
    /// 恒久削除は文脈を持たない（#1758）ので、`success` だけを見る形では、複数 FS にまたがる
    /// 削除でグループ 1 が消えてグループ 2 が失敗したときに履歴へ何も載らない。ごみ箱内パスは
    /// 生まれないので判定材料は [`TransferUndoInfo::changed_any`] のほう。
    #[test]
    fn a_failed_permanent_delete_that_destroyed_something_still_lands_in_the_history() {
        let (mut state, _cfg) = make_window_state();
        state.ui.undo.undo_stack.push(rename_rec(local_fs()).into());
        state.ui.undo.redo_stack.push(opaque().into());

        let changed_any = |changed_any: bool| TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: Vec::new(),
            clean: false,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any,
            // 恒久削除で「何かは消えたが、どれとは言えない」形（同一性を名指しできない）。
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        };

        // 1 件も消えていない失敗は積まない（実変更が無い）。
        UndoController::handle_completion(
            &mut state,
            JobId::from_raw(1),
            crate::application::job_manager::file_op::DELETE_ITEMS,
            false,
            Some(changed_any(false)),
        );
        assert_eq!(
            state.ui.undo.undo_stack.len(),
            1,
            "何も失われていない失敗は積まない"
        );

        // 消えたものがあれば、失敗でも `Opaque` を積む。
        UndoController::handle_completion(
            &mut state,
            JobId::from_raw(2),
            crate::application::job_manager::file_op::DELETE_ITEMS,
            false,
            Some(changed_any(true)),
        );
        assert_eq!(
            state.ui.undo.undo_stack.len(),
            2,
            "失われたものがあれば履歴に積む（一つ前の操作を飛び越えさせない）"
        );
        assert!(
            !state.ui.undo.undo_stack.last().unwrap().is_undoable(),
            "積まれるが取り消せない（`Opaque`）"
        );
        assert!(
            state.ui.undo.redo_stack.is_empty(),
            "redo 系列は無効化される"
        );
    }

    /// 通常削除は `ForwardDelete` 文脈が消費するので、`Opaque` と**二重には積まれない**こと（#1758）。
    #[test]
    fn trash_delete_completion_records_exactly_one_entry() {
        let (mut state, _cfg) = make_window_state();
        let fs = local_fs();
        let job_id = JobId::from_raw(1758);
        UndoController::register_forward_delete(
            &mut state,
            job_id,
            PendingDelete {
                fs: Some(fs),
                paths: vec![PathBuf::from("C:\\a.txt")],
                names: vec!["a.txt".to_string()],
            },
        );

        UndoController::handle_completion(
            &mut state,
            job_id,
            crate::application::job_manager::file_op::DELETE_ITEMS,
            true,
            Some(TransferUndoInfo {
                virtual_trash_fs: None,
                trash_gone: Vec::new(),
                removed_sources: Default::default(),
                ensured_dirs: Default::default(),
                virtual_trashed: Vec::new(),
                links: Default::default(),
                items: vec![(
                    PathBuf::from("C:\\a.txt"),
                    PathBuf::from("C:\\$Recycle.Bin\\x\\$R1.txt"),
                )],
                clean: true,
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
            }),
        );

        assert_eq!(
            state.ui.undo.undo_stack.len(),
            1,
            "文脈由来の `Delete` 1 件だけ（`Opaque` を重ねない）"
        );
        assert!(
            state.ui.undo.undo_stack[0].is_undoable(),
            "ごみ箱内パスを捕捉した通常削除は取り消せる"
        );
    }

    /// **投入側の門番**（#1758）。`Opaque` を積んでよいのは「文脈を持たない削除＝恒久削除だけ」
    /// という前提そのものを固定する。
    ///
    /// この前提が崩れる（恒久削除も文脈を登録する／通常削除が登録しなくなる）と、完了時の記録は
    /// 二重になるか消えるかのどちらかになるが、`handle_completion` 側のテストは投入側を通らない
    /// ので素通りする。実際の投入関数（`submit_delete`）を通して確かめる。
    #[test]
    fn only_the_permanent_delete_is_submitted_without_a_history_context() {
        for permanent in [false, true] {
            let (mut state, _cfg) = make_window_state();
            // ジョブが採番されないと文脈は登録されない（投入側の分岐より手前で落ちる）ため、
            // 実際に採番する JobManager を挿す。
            let _rx = crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager(&mut state);
            let fs = state.services.file_system.clone();
            crate::presentation::windows::window_state::FileOperationController::submit_delete(
                &mut state,
                TransferSource::all_from(
                    vec![PathBuf::from("C:\\a.txt")],
                    vec!["a.txt".to_string()],
                    &fs,
                ),
                Default::default(),
                HWND(std::ptr::null_mut()),
                permanent,
                true,
            );

            let registered = state
                .ui
                .undo
                .pending
                .values()
                .filter(|c| matches!(c, JobHistoryContext::ForwardDelete(_)))
                .count();
            if permanent {
                assert_eq!(
                    registered, 0,
                    "恒久削除は文脈を持たない（完了時に `Opaque` として積まれる側）"
                );
            } else {
                assert_eq!(
                    registered, 1,
                    "通常削除は文脈を持つ（完了時に `Delete` を確定する側）"
                );
            }
        }
    }

    // ─── #1784 ごみ箱からの復元の履歴 ───────────────────────────────────────

    /// 復元の完了通知に載せる `TransferUndoInfo`（材料は持たず、運ぶのは実変更の印だけ）。
    fn restore_info(restored_any: bool) -> TransferUndoInfo {
        TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: Vec::new(),
            clean: false,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: restored_any,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        }
    }

    /// 「すべて元に戻す」の完了は履歴に `Opaque` として載ること（#1784）。
    ///
    /// 載せないと、直後の `Z` が**一つ前の無関係な操作**を取り消す（#541 の厳密逆順が破れる）。
    #[test]
    fn restore_all_completion_records_an_entry_that_blocks_undo() {
        let (mut state, _cfg) = make_window_state();
        state.ui.undo.undo_stack.push(rename_rec(local_fs()).into());
        state.ui.undo.redo_stack.push(opaque().into());
        assert!(
            state.ui.undo.undo_stack[0].is_undoable(),
            "前提: 一つ前の操作は取り消せる"
        );

        UndoController::handle_completion(
            &mut state,
            JobId::from_raw(1784),
            crate::application::job_manager::file_op::RESTORE_ITEMS,
            true,
            Some(restore_info(true)),
        );

        assert_eq!(
            state.ui.undo.undo_stack.len(),
            2,
            "復元も履歴に積まれる（一つ前の操作を先頭から押し下げる）"
        );
        assert!(
            !state.ui.undo.undo_stack.last().unwrap().is_undoable(),
            "積まれるが取り消せない（`Opaque`）——元の場所を持たないので逆操作を作れない"
        );
        assert!(
            state.ui.undo.redo_stack.is_empty(),
            "新規の前向き操作なので redo 系列は無効化される"
        );
    }

    /// **1 件も戻らなかった復元は、成功していても積まない**（#1784）。
    ///
    /// 「すべて元に戻す」は空のごみ箱でも実行できる（`needs_recycle_bin` は選択も件数も見ない）。
    /// `undelete` は衝突ダイアログをキャンセルされても `Ok` を返すので、`success` を実変更の
    /// 代理にすると**何もしていない操作で `Z` が塞がれる**——`Opaque` は取り消せないので
    /// `perform_undo` が消費せず、その手前の Undo へ永久に届かなくなる。
    #[test]
    fn a_successful_restore_that_restored_nothing_is_not_recorded() {
        let (mut state, _cfg) = make_window_state();
        state.ui.undo.undo_stack.push(rename_rec(local_fs()).into());

        UndoController::handle_completion(
            &mut state,
            JobId::from_raw(1),
            crate::application::job_manager::file_op::RESTORE_ITEMS,
            true,
            Some(restore_info(false)),
        );

        assert_eq!(
            state.ui.undo.undo_stack.len(),
            1,
            "1 件も戻っていないなら積まない（手前の Undo を塞がない）"
        );
        assert!(
            state.ui.undo.undo_stack.last().unwrap().is_undoable(),
            "先頭は一つ前の取り消せる操作のまま"
        );
    }

    /// **部分的に失敗した復元でも、戻った分があれば積む**（#1784）。
    ///
    /// 元の場所が失われている項目は Explorer でも復元できず `failed > 0` になるが、戻った項目は
    /// 実際に動いている。`success` だけを見る形では実変更が履歴から落ちる（#1764 と同じ失敗）。
    #[test]
    fn a_failed_restore_that_moved_something_still_lands_in_the_history() {
        let (mut state, _cfg) = make_window_state();
        state.ui.undo.undo_stack.push(rename_rec(local_fs()).into());
        state.ui.undo.redo_stack.push(opaque().into());

        UndoController::handle_completion(
            &mut state,
            JobId::from_raw(1),
            crate::application::job_manager::file_op::RESTORE_ITEMS,
            false,
            Some(restore_info(true)),
        );

        assert_eq!(
            state.ui.undo.undo_stack.len(),
            2,
            "戻ったものがあれば失敗でも積む"
        );
        assert!(
            state.ui.undo.redo_stack.is_empty(),
            "redo 系列は無効化される"
        );
    }

    /// 実績を運ぶ `TransferUndoInfo` が付かない復元完了は積まないこと（#1784）。
    ///
    /// 能力の無い FS（`as_shell_actionable()` が `None`）で弾かれた回がこれで、実体は 1 ミリも
    /// 動いていない。`undo_info` の欠落を「測れなかった＝強気に積む」と読むと、ここで `Z` が塞がる。
    #[test]
    fn a_restore_completion_without_an_outcome_is_not_recorded() {
        let (mut state, _cfg) = make_window_state();
        state.ui.undo.undo_stack.push(rename_rec(local_fs()).into());

        UndoController::handle_completion(
            &mut state,
            JobId::from_raw(1),
            crate::application::job_manager::file_op::RESTORE_ITEMS,
            true,
            None,
        );

        assert_eq!(state.ui.undo.undo_stack.len(), 1, "実績が無いなら積まない");
    }

    /// **削除の Undo（`Z` による復元）は二重に積まれないこと**（#1784）。
    ///
    /// Undo 由来の復元は前向きの「すべて元に戻す」と**同じ `RESTORE_ITEMS`** を通るが、投入時に
    /// `Undo` 文脈を持つので `apply_completion` が消費する。ここで `Opaque` も重ねると、履歴が
    /// 1 操作ぶん膨らんだうえ Redo が塞がれる。
    #[test]
    fn an_undo_driven_restore_records_exactly_one_entry() {
        let (mut state, _cfg) = make_window_state();
        let job_id = JobId::from_raw(1784);
        let deleted = delete_record(
            local_fs(),
            vec![PathBuf::from("C:\\$Recycle.Bin\\x\\$R1.txt")],
        );
        state
            .ui
            .undo
            .pending
            .insert(job_id, JobHistoryContext::Undo(deleted.into()));

        UndoController::handle_completion(
            &mut state,
            job_id,
            crate::application::job_manager::file_op::RESTORE_ITEMS,
            true,
            // Undo 経路の `RestoreItemsJob` は実績を載せないが、載っていても結果は変わらない
            // ことを同時に固定する（文脈の消費が先に効く）。
            Some(restore_info(true)),
        );

        assert!(
            state.ui.undo.undo_stack.is_empty(),
            "取り消した操作は undo スタックから降りたまま（`Opaque` を重ねない）"
        );
        assert_eq!(
            state.ui.undo.redo_stack.len(),
            1,
            "取り消したレコードは redo 側へ移る"
        );
    }

    // ─── #560 copy/move Undo ────────────────────────────────────────────────

    /// ごみ箱能力あり（ローカル相当）の共有 FS を 1 つ返す。src/dest を同一 Arc にすると
    /// `is_same_filesystem`（ptr_eq）が true になり、同一 FS 条件を満たす。
    fn local_fs() -> Arc<dyn FileSystem> {
        Arc::new(MockFileSystem::new(vec![]).shell_actionable())
    }

    fn clean_info() -> TransferUndoInfo {
        TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: vec![(
                PathBuf::from("C:\\src\\a.txt"),
                PathBuf::from("C:\\dst\\a.txt"),
            )],
            clean: true,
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
        }
    }

    fn pending_copy(fs: &Arc<dyn FileSystem>, is_move: bool) -> PendingTransfer {
        PendingTransfer {
            is_move,
            src_fs: Some(fs.clone()),
            dest_fs: fs.clone(),
            dest_dir: PathBuf::from("C:\\dst"),
            src_dir: Some(PathBuf::from("C:\\src")),
            placements: ItemPlacements::default(),
            descended: false,
            verify: false,
            src_names: Default::default(),
        }
    }

    /// 移動の記録は、その転送が実際に使った照合の有無を持つ（#2621）。成功の記録・部分失敗の
    /// 記録のどちらでも。
    ///
    /// 落ちる条件: 記録へ写さない（Redo が設定から解き直し、ダイアログでその回だけ付けた検証が外れる）。
    #[test]
    fn a_move_record_carries_the_verify_flag() {
        let fs = local_fs();
        for verify in [true, false] {
            match build_transfer_record(
                pending_copy(&fs, true).with_verify(verify),
                Some(clean_info()),
            ) {
                OperationRecord::Move { verify: got, .. } => assert_eq!(got, verify),
                _ => panic!("Move になっていない"),
            }
            match build_partial_transfer_record(
                pending_copy(&fs, true).with_verify(verify),
                Some(clean_info()),
            ) {
                Some(OperationRecord::Move { verify: got, .. }) => assert_eq!(got, verify),
                _ => panic!("Move になっていない"),
            }
        }
    }

    /// Move の Redo は、照合だけ**記録の値**に従い、それ以外は設定から解いた前向きの振る舞い。
    ///
    /// 落ちる条件: 照合を設定から解き直す（記録 true・設定 false で外れる／記録 false・設定 true で
    /// 付く）、または照合以外まで記録で上書きする。
    #[test]
    fn redo_of_a_move_follows_the_recorded_verify_flag() {
        use crate::domain::config::{AppConfig, FileOperationsConfig};
        for setting in [true, false] {
            let policy =
                super::super::file_operation_controller::TransferPolicy::from_config(&AppConfig {
                    file_operations: Some(FileOperationsConfig {
                        verify_after_move: Some(setting),
                        ..Default::default()
                    }),
                    ..Default::default()
                });
            for recorded in [true, false] {
                let behavior = redo_move_behavior(&policy, recorded);
                assert_eq!(behavior.verify, recorded, "setting={setting}");
                let forward = policy.behavior(policy.move_acl.clone(), true);
                assert_eq!(behavior.unattended, forward.unattended);
                assert_eq!(
                    behavior.preserve_dir_timestamps,
                    forward.preserve_dir_timestamps
                );
            }
        }
    }

    /// 階層再現転送（#1645）の Redo は**同じ配置で**運び直す。
    ///
    /// レコードが持つのは `dest_dir` 1 つなので、配置を別に記録しないと Redo だけが平坦化し、
    /// 別フォルダーの同名ファイルが 1 つの宛先で衝突する——この機能が防ぐはずのものが
    /// Redo でだけ起きる。ここで見るのは `submit_forward` が使う項目列そのもの。
    #[test]
    fn redo_restores_the_recorded_placement() {
        let fs = local_fs();
        let items = vec![
            (
                PathBuf::from("C:\\proj\\src\\a\\x.txt"),
                PathBuf::from("C:\\dst\\src\\a\\x.txt"),
            ),
            (
                PathBuf::from("C:\\proj\\top.txt"),
                PathBuf::from("C:\\dst\\top.txt"),
            ),
        ];
        let rel_dirs = HashMap::from([(
            PathBuf::from("C:\\proj\\src\\a\\x.txt"),
            vec!["src".to_string(), "a".to_string()],
        )]);

        let placements = ItemPlacements {
            rel_dirs,
            dest_names: HashMap::new(),
        };
        let sources = placed_sources(srcs_of(&items), Vec::new(), &fs, &placements);
        assert_eq!(
            sources[0].rel_dir,
            vec!["src", "a"],
            "記録した所在を持つ項目は同じサブフォルダーへ戻す"
        );
        assert!(
            sources[1].rel_dir.is_empty(),
            "記録に無い項目は宛先直下（従来の平坦な転送）"
        );
    }

    /// 投入時の文脈は、**ジョブへ渡すのと同じ項目列**から出所 FS と配置の両方を導く
    /// （#1644 / #1645）。
    ///
    /// 配置を投入側（`submit_transfer`）で組み立てる形にしていた間は、そこを空にしても全テストが
    /// 緑のままだった——同じ材料から 2 度導く形は、片方だけ更新し忘れても誰も気付かない。
    #[test]
    fn a_pending_transfer_derives_both_the_source_fs_and_the_placement() {
        let fs = local_fs();
        let sources = vec![
            TransferSource {
                path: PathBuf::from("C:\\proj\\src\\a\\x.txt"),
                name: "x.txt".to_string(),
                fs: fs.clone(),
                rel_dir: Vec::new(),
                dest_name: None,
                descend: None,
                subtree: None,
            }
            .with_rel_dir(
                crate::domain::file_system::RelativeLocation::from_joined("src\\a", '\\').as_ref(),
            ),
            TransferSource {
                path: PathBuf::from("C:\\proj\\top.txt"),
                name: "top.txt".to_string(),
                fs: fs.clone(),
                rel_dir: Vec::new(),
                dest_name: None,
                descend: None,
                subtree: None,
            },
        ];
        let pt = PendingTransfer::from_sources(
            false,
            &sources,
            fs.clone(),
            PathBuf::from("C:\\dst"),
            None,
        );
        assert!(pt.src_fs.is_some(), "同一 FS の選択なら出所 FS は定まる");
        assert_eq!(
            pt.placements
                .rel_dirs
                .get(std::path::Path::new("C:\\proj\\src\\a\\x.txt")),
            Some(&vec!["src".to_string(), "a".to_string()]),
            "所在を持つ項目の配置が記録される"
        );
        assert_eq!(
            pt.placements.rel_dirs.len(),
            1,
            "宛先直下の項目は載せない（空マップ＝従来の平坦な転送）"
        );
    }

    /// 投入から記録までで配置が落ちないこと（#1645）。`build_transfer_record` は
    /// `PendingTransfer` の配置をそのままレコードへ載せる。
    #[test]
    fn a_transfer_record_carries_the_placement() {
        let fs = local_fs();
        let mut pt = pending_copy(&fs, false);
        pt.placements.rel_dirs = HashMap::from([(
            PathBuf::from("C:\\src\\a.txt"),
            vec!["src".to_string(), "a".to_string()],
        )]);
        match build_transfer_record(pt, Some(clean_info())) {
            OperationRecord::Copy { placements, .. } => {
                assert_eq!(
                    placements
                        .rel_dirs
                        .get(std::path::Path::new("C:\\src\\a.txt")),
                    Some(&vec!["src".to_string(), "a".to_string()])
                );
            }
            _ => panic!("Copy レコードになるべき（可逆条件は満たしている）"),
        }
    }

    /// 集中複写 / 集中移動（#1479）の**宛先名**も、投入 → 記録 → Redo の 3 段を往復する。
    ///
    /// 階層再現（#1645）の 3 つのテストと**同じ形で**見る。落ちる場所も同じで、どこか 1 段で
    /// 落ちると Redo だけが出所の名前へ戻り、別フォルダーの同名ファイルが 1 つの宛先で
    /// 衝突する——この機能が防ぐはずのものが Redo でだけ起きる。
    #[test]
    fn the_folded_name_round_trips_from_submission_to_redo() {
        let fs = local_fs();
        let folded = TransferSource::all_from(
            vec![PathBuf::from("C:\\proj\\src\\a\\x.txt")],
            vec!["x.txt".to_string()],
            &fs,
        )
        .remove(0)
        .with_flattened_name(
            crate::domain::file_system::RelativeLocation::from_joined("src\\a", '\\').as_ref(),
            "x.txt",
            '_',
        );
        let plain = TransferSource::all_from(
            vec![PathBuf::from("C:\\proj\\top.txt")],
            vec!["top.txt".to_string()],
            &fs,
        )
        .remove(0);

        // 1. 投入時の文脈は、ジョブへ渡すのと同じ項目列から宛先名を導く。
        let pt = PendingTransfer::from_sources(
            false,
            &[folded, plain],
            fs.clone(),
            PathBuf::from("C:\\dst"),
            None,
        );
        assert_eq!(
            pt.placements
                .dest_names
                .get(std::path::Path::new("C:\\proj\\src\\a\\x.txt")),
            Some(&"src_a_x.txt".to_string())
        );
        assert_eq!(
            pt.placements.dest_names.len(),
            1,
            "出所の名前のままの項目は載せない（空マップ＝従来の転送）"
        );

        // 2. 記録がそれを落とさない。
        let mut recorded = pending_copy(&fs, false);
        recorded.placements.dest_names = pt.placements.dest_names.clone();
        let placements = match build_transfer_record(recorded, Some(clean_info())) {
            OperationRecord::Copy { placements, .. } => placements,
            _ => panic!("Copy レコードになるべき（可逆条件は満たしている）"),
        };

        // 3. Redo が記録から同じ名前で組み直す。
        let items = vec![
            (
                PathBuf::from("C:\\proj\\src\\a\\x.txt"),
                PathBuf::from("C:\\dst\\src_a_x.txt"),
            ),
            (
                PathBuf::from("C:\\proj\\top.txt"),
                PathBuf::from("C:\\dst\\top.txt"),
            ),
        ];
        let sources = placed_sources(srcs_of(&items), Vec::new(), &fs, &placements);
        assert_eq!(sources[0].dest_name.as_deref(), Some("src_a_x.txt"));
        assert!(
            sources[1].dest_name.is_none(),
            "記録に無い項目は出所の名前のまま（従来の転送）"
        );
    }

    // ─── #2030 / #2033 降下集約を含む move の戻し先 ─────────────────────────

    /// 降下集約（#1984）を含む move の投入時の文脈。
    ///
    /// **配置は展開前のフォルダー 1 件しか指していない**——`expand_descended` はジョブ層で
    /// 走るので、投入時には配下のファイルがまだ現れていない。
    fn descending_move(fs: &Arc<dyn FileSystem>) -> PendingTransfer {
        PendingTransfer {
            src_dir: Some(PathBuf::from("C:\\proj")),
            placements: ItemPlacements {
                rel_dirs: HashMap::new(),
                dest_names: HashMap::from([(PathBuf::from("C:\\proj\\img"), "img".to_string())]),
            },
            descended: true,
            ..pending_copy(fs, true)
        }
    }

    /// 展開が積んだ配置 1 件（#2033）。`origin` は「戻し先から見た元の親の実名列」と「元の実名」。
    /// `top_src` は投入したトップレベル項目の FS 境界パス（#1319）。
    fn placed(
        dest_name: &str,
        origin_rel: &[&str],
        origin_name: &str,
        top_src: &str,
    ) -> crate::domain::file_system::DescendedPlacement {
        crate::domain::file_system::DescendedPlacement {
            dest_name: Some(dest_name.to_string()),
            dest_rel_dir: Vec::new(),
            origin: Some(crate::domain::file_system::DescendOrigin {
                rel_dir: origin_rel.iter().map(|s| s.to_string()).collect(),
                name: origin_name.to_string(),
            }),
            top_src: PathBuf::from(top_src),
        }
    }

    /// 展開後の実績。階層に散っていた 2 件が、畳んだ名前で 1 か所へ着いている。
    ///
    /// **配置は綴りから導かない**（#2033）——ジョブ層の `expand_descended` が展開時に FS から
    /// 受け取った実名をそのまま積んだもの。
    fn descended_info() -> TransferUndoInfo {
        TransferUndoInfo {
            links: Default::default(),
            items: vec![
                (
                    PathBuf::from("C:\\proj\\img\\a\\x.png"),
                    PathBuf::from("C:\\dst\\img_a_x.png"),
                ),
                (
                    PathBuf::from("C:\\proj\\img\\b\\x.png"),
                    PathBuf::from("C:\\dst\\img_b_x.png"),
                ),
            ],
            descended_placements: HashMap::from([
                (
                    PathBuf::from("C:\\proj\\img\\a\\x.png"),
                    placed("img_a_x.png", &["img", "a"], "x.png", r"C:\proj\img"),
                ),
                (
                    PathBuf::from("C:\\proj\\img\\b\\x.png"),
                    placed("img_b_x.png", &["img", "b"], "x.png", r"C:\proj\img"),
                ),
            ]),
            ..clean_info()
        }
    }

    /// パスの包含関係を持たない FS（フラット id のクラウド）の転送とその実績。
    ///
    /// `descended` のときは実績の配置も積む（#2033）。フラット id でも展開時の実名は取れるので、
    /// **綴りが割れないことは戻せないことを意味しない**。
    fn flat_id_move(
        fs: &Arc<dyn FileSystem>,
        descended: bool,
    ) -> (PendingTransfer, TransferUndoInfo) {
        let pt = PendingTransfer {
            src_dir: Some(PathBuf::from("gdrive://parent")),
            dest_dir: PathBuf::from("gdrive://dest"),
            descended,
            ..pending_copy(fs, true)
        };
        let placements = if descended {
            HashMap::from([(
                PathBuf::from("gdrive://child"),
                placed("img_x.png", &["img"], "x.png", "gdrive://img"),
            )])
        } else {
            HashMap::new()
        };
        let info = TransferUndoInfo {
            links: Default::default(),
            items: vec![(
                PathBuf::from("gdrive://child"),
                PathBuf::from("gdrive://landed"),
            )],
            descended_placements: placements,
            ..clean_info()
        };
        (pt, info)
    }

    /// 降下の印は**ジョブへ渡すのと同じ項目列**から導く（#2030 / #1645）。
    ///
    /// 落ちる条件: 印を導き忘れる——記録側が普通の move と見分けられなくなり、階層に散って
    /// いた n 件を `src_parent` の直下へ畳んだ名前のまま吐き出す誤復元をそのまま通す。
    #[test]
    fn a_pending_transfer_derives_the_descent_mark() {
        let fs = local_fs();
        let marked = TransferSource::all_from(
            vec![PathBuf::from("C:\\proj\\img")],
            vec!["img".to_string()],
            &fs,
        )
        .remove(0)
        .with_descend(Some(Descend::Flatten { separator: '_' }));
        let plain = TransferSource::all_from(
            vec![PathBuf::from("C:\\proj\\top.txt")],
            vec!["top.txt".to_string()],
            &fs,
        );

        let marked = PendingTransfer::from_sources(
            true,
            &[marked],
            fs.clone(),
            PathBuf::from("C:\\dst"),
            Some(PathBuf::from("C:\\proj")),
        );
        assert!(marked.descended, "降下の指示を含む転送は印が立つ");

        let plain = PendingTransfer::from_sources(
            true,
            &plain,
            fs.clone(),
            PathBuf::from("C:\\dst"),
            Some(PathBuf::from("C:\\proj")),
        );
        assert!(!plain.descended, "普通の転送に印は立たない");
    }

    /// 保持フィルターのマスク（#2229）だけが付いた転送も、降下集約と同じ印が立つ——
    /// `descend` は無いが `mask` が展開を起こすので、項目ごとの戻し先を要する点は同じ。
    ///
    /// 落ちる条件: `descend` の有無だけを見て `mask` を見ない（マスク付き転送の move が
    /// `src_parent` 直下へ誤って畳んだ名前で戻る）。
    #[test]
    fn a_masked_transfer_is_marked_descended() {
        let fs = local_fs();
        let masked = TransferSource::all_from(
            vec![PathBuf::from("C:\\proj\\img")],
            vec!["img".to_string()],
            &fs,
        )
        .remove(0)
        .with_subtree(Some(crate::domain::file_system::SubtreeFilter::Include(
            "*.jpg".to_string(),
        )));

        let masked = PendingTransfer::from_sources(
            true,
            &[masked],
            fs.clone(),
            PathBuf::from("C:\\dst"),
            Some(PathBuf::from("C:\\proj")),
        );
        assert!(masked.descended, "マスクだけの転送にも印が立つ");
    }

    /// 降下集約の move は、**項目ごとの戻し先**を持って可逆になる（#2030）。
    ///
    /// 落ちる条件: 戻し先の枠を作らない／キーを宛先でなく出所にする——どちらでも
    /// `submit_reverse` が引けず、n 件が `src_parent` の直下へ畳んだ名前のまま戻る。
    #[test]
    fn a_descending_move_records_where_each_item_came_from() {
        let fs = local_fs();
        let rec = build_transfer_record(descending_move(&fs), Some(descended_info()));
        let OperationRecord::Move {
            undo_placements, ..
        } = &rec
        else {
            panic!("降下集約の move も可逆に記録されるべき");
        };
        let dest = PathBuf::from("C:\\dst\\img_a_x.png");
        assert_eq!(
            undo_placements.rel_dirs.get(&dest),
            Some(&vec!["img".to_string(), "a".to_string()]),
            "戻し先は `src_parent` から元の親までのセグメント列"
        );
        assert_eq!(
            undo_placements.dest_names.get(&dest),
            Some(&"x.png".to_string()),
            "名前は畳む前のもの"
        );
    }

    /// 降下した move が消した出所フォルダーの実績を、`src_parent` からの階層
    /// `[top_name] + sub_dirs` で記録へ載せる（#2784）。完了・部分失敗のどちらの組み立てでも。
    ///
    /// 落ちる条件: 載せない／`top_name` を落として `sub_dirs` だけにする（Undo の戻し転送が
    /// 作り直すフォルダーの相対セグメント列と食い違い、作り直した ID への付け替えが外れる）。
    #[test]
    fn a_descending_move_records_the_removed_source_dirs() {
        let fs = local_fs();
        let removed =
            |path: &str, sub_dirs: &[&str]| crate::application::job_manager::RemovedSource {
                fs: crate::application::job_manager::SourceFs(fs.clone()),
                path: PathBuf::from(path),
                top_src: PathBuf::from("C:\\proj\\img"),
                top_name: "img".to_string(),
                sub_dirs: sub_dirs.iter().map(|s| s.to_string()).collect(),
            };
        let info = || TransferUndoInfo {
            removed_sources: vec![
                removed("C:\\proj\\img\\a", &["a"]),
                removed("C:\\proj\\img", &[]),
            ],
            ..descended_info()
        };
        let expected = vec![
            RemovedDir {
                path: PathBuf::from("C:\\proj\\img\\a"),
                rel_dir: vec!["img".to_string(), "a".to_string()],
            },
            RemovedDir {
                path: PathBuf::from("C:\\proj\\img"),
                rel_dir: vec!["img".to_string()],
            },
        ];

        let rec = build_transfer_record(descending_move(&fs), Some(info()));
        let OperationRecord::Move { removed_dirs, .. } = &rec else {
            panic!("降下集約の move は Move で記録されるべき");
        };
        assert_eq!(removed_dirs, &expected, "完了した move の記録");

        let rec = build_partial_transfer_record(descending_move(&fs), Some(info()))
            .expect("部分失敗でも完了分は記録される");
        let OperationRecord::Move { removed_dirs, .. } = &rec else {
            panic!("部分失敗の記録も Move であるべき");
        };
        assert_eq!(removed_dirs, &expected, "部分失敗の move の記録");
    }

    /// 降下集約の move は、**前向きの配置も実績から導き直す**（#2030 / #1645）。
    ///
    /// 投入時の配置は展開前のフォルダーを指しているので、展開後のファイルでは引けない。
    /// 落ちる条件: 投入時の値をそのまま載せる——Redo だけが畳んだ名前を失って宛先直下へ
    /// 元の名前で落ち、別フォルダーの同名ファイルが 1 つの宛先で衝突する。
    #[test]
    fn a_descending_move_rewrites_its_forward_placement_for_redo() {
        let fs = local_fs();
        let rec = build_transfer_record(descending_move(&fs), Some(descended_info()));
        let OperationRecord::Move { placements, .. } = &rec else {
            panic!("降下集約の move も可逆に記録されるべき");
        };
        assert_eq!(
            placements
                .dest_names
                .get(std::path::Path::new("C:\\proj\\img\\a\\x.png")),
            Some(&"img_a_x.png".to_string()),
            "Redo は展開後のファイルを畳んだ名前で運び直す"
        );
        assert!(
            !placements
                .dest_names
                .contains_key(std::path::Path::new("C:\\proj\\img")),
            "展開前のフォルダーを指す投入時の値は残さない"
        );
    }

    /// 降下集約を含む **copy** も、Redo のために前向きの配置を実績から導き直す（#2033）。
    ///
    /// copy の Undo は生成物をごみ箱送りするので戻し先は要らないが、**Redo は要る**——投入時の
    /// 配置は展開前のフォルダーを指しているので、展開後のファイルでは引けない。落ちる条件:
    /// move 側だけ直して copy を忘れる——Redo だけが畳んだ名前を失って宛先直下へ元の名前で
    /// 落ち、別フォルダーの同名ファイルが 1 つの宛先で衝突する。
    #[test]
    fn a_descending_copy_rewrites_its_forward_placement_for_redo() {
        let fs = local_fs();
        let pt = PendingTransfer {
            is_move: false,
            ..descending_move(&fs)
        };
        let OperationRecord::Copy { placements, .. } =
            build_transfer_record(pt, Some(descended_info()))
        else {
            panic!("同一 FS のごみ箱能力ありなので Copy レコードになる");
        };
        assert_eq!(
            placements
                .dest_names
                .get(std::path::Path::new("C:\\proj\\img\\a\\x.png")),
            Some(&"img_a_x.png".to_string()),
            "Redo は展開後のファイルを畳んだ名前で運び直す"
        );
        assert!(
            !placements
                .dest_names
                .contains_key(std::path::Path::new("C:\\proj\\img")),
            "展開前のフォルダーを指す投入時の値は残さない"
        );
    }

    /// 配置を導けない降下 copy は、**記録ごと落とさずに**投入時の値へ倒す（#2033）。
    ///
    /// copy の Undo は宛先をごみ箱送りするだけなので戻し先を要さない。落ちる条件: move と
    /// 同じ規則で `Opaque` にする——取り消せるはずのコピーが履歴から消え、直後の `Z` が
    /// 一つ前の無関係な操作を取り消す。
    #[test]
    fn a_descending_copy_without_recorded_placements_is_still_undoable() {
        let fs = local_fs();
        let pt = PendingTransfer {
            is_move: false,
            ..descending_move(&fs)
        };
        let info = TransferUndoInfo {
            links: Default::default(),
            descended_placements: HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            ..descended_info()
        };
        let rec = build_transfer_record(pt, Some(info));
        assert!(
            matches!(rec, OperationRecord::Copy { .. }),
            "配置を導けなくても copy は可逆のまま"
        );
        assert!(rec.is_undoable());
    }

    /// **パーセントエンコード済みの綴りを持つ FS でも戻せる**（#2033。本 Issue の主題）。
    ///
    /// SharePoint / OneDrive / Dropbox の境界パスは `build_graph_url` がエンコードしたもので、
    /// 割ったセグメントは実名ではない（`Photo Album` は `Photo%20Album`）。#2030 はそこを
    /// 検出して非可逆へ倒していたが、記録が**展開時の実名**を運ぶようになったので綴りを
    /// 一度も読まずに戻せる。
    ///
    /// 落ちる条件: 実績の配置を読まずに境界パスを割る形へ戻す——`%` 入りの名前が
    /// `ensure_dest_subdir` へ渡り、**元の場所ではないどこかへ戻して成功を名乗る**。
    #[test]
    fn a_descending_move_on_a_percent_encoded_cloud_is_reversible() {
        let fs = local_fs();
        let base = "https://tenant.sharepoint.com/sites/Team/Shared%20Documents";
        let src = PathBuf::from(format!("{base}/Photo%20Album/%E8%B3%87%E6%96%99.txt"));
        let dest = PathBuf::from(
            "https://tenant.sharepoint.com/sites/Team/Dst/Photo%20Album_%E8%B3%87%E6%96%99.txt",
        );
        let pt = PendingTransfer {
            src_dir: Some(PathBuf::from(base)),
            dest_dir: PathBuf::from("https://tenant.sharepoint.com/sites/Team/Dst"),
            descended: true,
            ..pending_copy(&fs, true)
        };
        let info = TransferUndoInfo {
            links: Default::default(),
            items: vec![(src.clone(), dest.clone())],
            descended_placements: HashMap::from([(
                src,
                placed(
                    "Photo Album_資料.txt",
                    &["Photo Album"],
                    "資料.txt",
                    "https://tenant.sharepoint.com/sites/Team/Shared%20Documents/Photo%20Album",
                ),
            )]),
            ..clean_info()
        };
        let OperationRecord::Move {
            undo_placements, ..
        } = build_transfer_record(pt, Some(info))
        else {
            panic!("実名を運んでいれば URL 型クラウドでも可逆");
        };
        assert_eq!(
            undo_placements.rel_dirs.get(&dest),
            Some(&vec!["Photo Album".to_string()]),
            "戻し先の階層は**デコード済みの実名**（`Photo%20Album` ではない）"
        );
        assert_eq!(
            undo_placements.dest_names.get(&dest),
            Some(&"資料.txt".to_string()),
            "名前も実名（`%E8%B3%87%E6%96%99.txt` ではない）"
        );
    }

    /// **親子に包含関係を持たない FS（フラット id）でも戻せる**（#2033）。
    ///
    /// `gdrive://{id}` の境界形は末尾 id 単体なので `strip_prefix` は必ず外れる。綴りを割らなく
    /// なったので、あちらも同じ経路に乗る。落ちる条件: 「割れないから戻せない」を残す。
    #[test]
    fn a_descending_move_on_a_flat_id_cloud_is_reversible() {
        let fs = local_fs();
        let (pt, info) = flat_id_move(&fs, true);
        let OperationRecord::Move {
            undo_placements, ..
        } = build_transfer_record(pt, Some(info))
        else {
            panic!("フラット id のクラウドでも可逆");
        };
        let dest = PathBuf::from("gdrive://landed");
        assert_eq!(
            undo_placements.rel_dirs.get(&dest),
            Some(&vec!["img".to_string()])
        );
        assert_eq!(
            undo_placements.dest_names.get(&dest),
            Some(&"x.png".to_string())
        );
    }

    /// 実績の配置を**持たない**降下転送は非可逆（#2033）。
    ///
    /// 落ちる条件: 引けなかったキーを黙って飛ばす——その項目だけ戻し先を失い、畳んだ名前の
    /// まま `src_parent` の直下へ落ちる。「導けなかった」を既定の場所へ化けさせない（#1947）。
    #[test]
    fn a_descending_move_without_recorded_placements_stays_opaque() {
        let fs = local_fs();
        let info = TransferUndoInfo {
            links: Default::default(),
            descended_placements: HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            ..descended_info()
        };
        assert!(matches!(
            build_transfer_record(descending_move(&fs), Some(info)),
            OperationRecord::Opaque { .. }
        ));
    }

    /// 出所での居場所を導けない項目が**1 件でも**混ざれば非可逆（#2033）。
    ///
    /// `origin` が `None` になるのは、一覧が所在を載せている（＝トップレベル項目が戻し先の
    /// 直下に居なかった）場合と、1 段の子として解釈できない綴りが混ざる場合。判断は
    /// `flatten_descend::origin_of` の 1 か所。落ちる条件: 導けた項目だけで記録を作る——
    /// バッチの一部だけが誤った親へ復元される。
    #[test]
    fn a_descending_move_with_one_underivable_origin_stays_opaque() {
        let fs = local_fs();
        let mut info = descended_info();
        info.descended_placements
            .get_mut(std::path::Path::new("C:\\proj\\img\\b\\x.png"))
            .expect("前提: 2 件とも配置を持つ")
            .origin = None;
        assert!(matches!(
            build_transfer_record(descending_move(&fs), Some(info)),
            OperationRecord::Opaque { .. }
        ));
    }

    /// 降下を含まない move には導出を課さない（#2030）。
    ///
    /// 落ちる条件: 全 move に「戻し先を導けなければ非可逆」を課す——パスの包含関係を持たない
    /// フラット id のクラウドでは、**普通の** move の Undo が軒並み失われる。
    #[test]
    fn a_plain_move_keeps_the_previous_way_of_going_back() {
        let fs = local_fs();
        let (pt, info) = flat_id_move(&fs, false);
        let OperationRecord::Move {
            undo_placements, ..
        } = build_transfer_record(pt, Some(info))
        else {
            panic!("普通の move は導出を課さずに可逆のまま");
        };
        assert!(undo_placements.is_empty(), "戻し先は空＝従来の戻し方");
    }

    /// 記録した戻し先は、**戻し転送の項目列に載る**（#2030）。`submit_reverse` が組むのと
    /// 同じヘルパーで見る。
    ///
    /// 落ちる条件: 枠は作ったのに載せ忘れる——記録だけが正しく、実際の Undo は畳んだ名前の
    /// まま `src_parent` の直下へ吐き出す。
    #[test]
    fn the_undo_transfer_carries_the_recorded_origin() {
        let fs = local_fs();
        let rec = build_transfer_record(descending_move(&fs), Some(descended_info()));
        let OperationRecord::Move {
            items,
            dest_fs,
            undo_placements,
            ..
        } = &rec
        else {
            panic!("降下集約の move も可逆に記録されるべき");
        };
        let sources = placed_sources(dests_of(items), Vec::new(), dest_fs, undo_placements);
        assert_eq!(sources[0].rel_dir, vec!["img", "a"]);
        assert_eq!(sources[0].dest_name.as_deref(), Some("x.png"));
        assert_eq!(sources[1].rel_dir, vec!["img", "b"]);
        assert_eq!(sources[1].dest_name.as_deref(), Some("x.png"));
    }

    /// 部分実行の記録（#544）でも同じ規則で判定する（#2030 / #2033）。
    ///
    /// 落ちる条件: 記録側 2 か所のうち一方だけ直す——途中で失敗した降下集約の move が、
    /// 誤った戻し先を持ったまま手動 Undo の対象になる。
    #[test]
    fn a_partial_descending_move_needs_the_same_placement() {
        let fs = local_fs();
        assert!(
            build_partial_transfer_record(descending_move(&fs), Some(descended_info())).is_some(),
            "導ける降下集約は部分 Undo も作る"
        );
        let info = TransferUndoInfo {
            links: Default::default(),
            descended_placements: HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            ..descended_info()
        };
        assert!(
            build_partial_transfer_record(descending_move(&fs), Some(info)).is_none(),
            "導けなければ部分 Undo も作らない"
        );
    }

    /// 戻し先の名前は「**その FS に現にあった名前**」なので、Windows が許さない綴りでも通す
    /// （#2030）。
    ///
    /// 落ちる条件: 前向きの生成規則（`is_generatable_name`）を戻し側にも課す——`a*b.txt` の
    /// ような名前は Google Drive / WebDAV では実在するので、1 件混ざるだけで**バッチ全体の
    /// Undo が無言で消える**。検査は展開側（`flatten_descend::origin_of`）にあるが、記録側が
    /// 受け取った値を再検査して落とさないこともここで見る。
    #[test]
    fn the_recorded_origin_keeps_a_name_only_the_source_fs_could_make() {
        let fs = local_fs();
        let src = PathBuf::from("C:\\proj\\img\\a*b.txt");
        let dest = PathBuf::from("C:\\dst\\img_a-b.txt");
        let info = TransferUndoInfo {
            links: Default::default(),
            items: vec![(src.clone(), dest.clone())],
            descended_placements: HashMap::from([(
                src,
                placed("img_a-b.txt", &["img"], "a*b.txt", r"C:\proj\img"),
            )]),
            ..clean_info()
        };
        let OperationRecord::Move {
            undo_placements, ..
        } = build_transfer_record(descending_move(&fs), Some(info))
        else {
            panic!("出所に現にあった名前なら戻せる");
        };
        assert_eq!(
            undo_placements.dest_names.get(&dest),
            Some(&"a*b.txt".to_string())
        );
        assert_eq!(
            undo_placements.rel_dirs.get(&dest),
            Some(&vec!["img".to_string()])
        );
    }

    /// 降下したフォルダーと**同時に選ばれた素のファイル**が同じバッチに混ざる形（#2030）。
    ///
    /// `apply_placement` の `Flatten` 腕は選択のうち**ディレクトリにだけ**降下の指示を載せる
    /// ので、これが実運用の普通の構成になる。落ちる条件: 降下分だけを見て配置を組む——素の
    /// ファイルが戻し先を持たず、宛先の名前のまま `src_parent` へ落ちる。
    #[test]
    fn a_descending_move_of_a_folder_and_a_loose_file_places_both() {
        let fs = local_fs();
        let mut info = descended_info();
        let loose_src = PathBuf::from("C:\\proj\\top.txt");
        let loose = PathBuf::from("C:\\dst\\top.txt");
        info.items.push((loose_src.clone(), loose.clone()));
        // 素のファイルも展開が配置を積む（降りなかった項目の枝）。畳んでいないので
        // `dest_name` は `None`、出所は戻し先の直下。
        info.descended_placements.insert(
            loose_src.clone(),
            crate::domain::file_system::DescendedPlacement {
                dest_name: None,
                dest_rel_dir: Vec::new(),
                origin: Some(crate::domain::file_system::DescendOrigin {
                    rel_dir: Vec::new(),
                    name: "top.txt".to_string(),
                }),
                top_src: loose_src.clone(),
            },
        );
        let rec = build_transfer_record(descending_move(&fs), Some(info));
        let OperationRecord::Move {
            placements,
            undo_placements,
            ..
        } = &rec
        else {
            panic!("混在バッチも可逆に記録されるべき");
        };
        assert!(
            !undo_placements.rel_dirs.contains_key(&loose),
            "出所の直下に居た項目に相対階層は載らない"
        );
        assert_eq!(
            undo_placements.dest_names.get(&loose),
            Some(&"top.txt".to_string()),
            "素のファイルも元の名前で戻す"
        );
        assert_eq!(
            undo_placements
                .rel_dirs
                .get(std::path::Path::new("C:\\dst\\img_a_x.png")),
            Some(&vec!["img".to_string(), "a".to_string()]),
            "同じバッチの降下分は階層を持ったまま"
        );
        assert!(
            !placements.dest_names.contains_key(&loose_src),
            "畳んでいない素のファイルは前向きの改名も持たない（出所の名前のまま）"
        );
    }

    // ─── #542 戻し先ディレクトリの決定（ListView / TreeView） ────────────────

    fn gd(segments: &[(&str, &str)]) -> VirtualPath {
        VirtualPath::GoogleDrive {
            segments: segments
                .iter()
                .map(|(id, name)| (id.to_string(), name.to_string()))
                .collect(),
        }
    }

    #[test]
    fn source_parent_dir_listview_uses_current_path() {
        // ListView 選択は現在ディレクトリの子。戻し先は現在ディレクトリ自身。
        let current = VirtualPath::Physical(PathBuf::from("C:\\src"));
        let dir = source_parent_dir(FocusedPane::ListView, &current, None);
        assert_eq!(dir, PathBuf::from("C:\\src"));
    }

    #[test]
    fn source_parent_dir_treeview_uses_selected_node_parent() {
        // TreeView 選択はノード自身が対象。current はノードと一致しうるため、ノードの親が戻し先。
        let node = VirtualPath::Physical(PathBuf::from("C:\\src\\dir"));
        let current = node.clone();
        let dir = source_parent_dir(FocusedPane::TreeView, &current, Some(&node));
        assert_eq!(
            dir,
            PathBuf::from("C:\\src"),
            "ノードの親（C:\\src）が戻し先になるべき"
        );
    }

    #[test]
    fn source_parent_dir_treeview_gd_uses_real_parent_folder_id() {
        // GD ツリーノードの親は VirtualPath::parent で segments を pop して実フォルダー ID を得る。
        let node = gd(&[
            ("root", "Drive"),
            ("folder_id", "Folder"),
            ("dir_id", "Dir"),
        ]);
        let current = node.clone();
        let dir = source_parent_dir(FocusedPane::TreeView, &current, Some(&node));
        // 親 = 末尾 segment を除いた GD パスの to_path_buf = 直近 segment の実 ID。
        assert_eq!(dir, PathBuf::from("folder_id"));
    }

    /// 戻し先は**FS 境界形**で返す（#963 / PR #1555 レビュー指摘）。
    ///
    /// この値は move の Undo で戻し転送の**宛先ディレクトリ**として source FS へ渡る。接続型
    /// （SFTP / FTP / WebDAV / S3）の `to_path_buf()` は正規 URL なので、そのまま渡すと
    /// `debug_assert_server_path` が鳴るか、サーバー上の別パスへ書き戻すことになる（#870 と同じ形）。
    /// ツリー（ノードの親）と一覧（カレント）の両分岐を通す——片方だけ直しても穴が残る。
    #[test]
    fn source_parent_dir_returns_fs_boundary_form() {
        // (VirtualPath 文字列, ツリーの戻し先, 一覧の戻し先, 説明)
        let cases: &[(&str, &str, &str, &str)] = &[
            (
                "sftp://user@host:22/upload/sub",
                "/upload",
                "/upload/sub",
                "SFTP はサーバー絶対パス（正規 URL を渡すと戻し転送が別パスになる）",
            ),
            (
                "webdav://user@host:8080/dav/docs",
                "/dav",
                "/dav/docs",
                "WebDAV も同じ（#963 の assert が鳴る形）",
            ),
            (
                "C:\\src\\dir",
                "C:\\src",
                "C:\\src\\dir",
                "ローカルは境界形と同値（従来経路の非回帰）",
            ),
        ];

        for (path, tree_expected, list_expected, why) in cases {
            let node = VirtualPath::from_string(path);
            assert_eq!(
                source_parent_dir(FocusedPane::TreeView, &node, Some(&node)),
                PathBuf::from(*tree_expected),
                "{why}（ツリー＝ノードの親）"
            );
            assert_eq!(
                source_parent_dir(FocusedPane::ListView, &node, None),
                PathBuf::from(*list_expected),
                "{why}（一覧＝カレント）"
            );
        }
    }

    #[test]
    fn source_parent_dir_treeview_root_falls_back_to_current() {
        // ルートノード（親なし）は現在ディレクトリにフォールバックする。
        let node = gd(&[("root", "Drive")]);
        let current = VirtualPath::Physical(PathBuf::from("C:\\fallback"));
        let dir = source_parent_dir(FocusedPane::TreeView, &current, Some(&node));
        assert_eq!(dir, PathBuf::from("C:\\fallback"));
    }

    #[test]
    fn tree_node_parent_location_rejects_section_pseudo_roots() {
        // ドライブ直下はセクション疑似ルート（drives://）が親になるので None。
        let drive_root = VirtualPath::Physical(PathBuf::from("C:\\"));
        assert_eq!(tree_node_parent_location(&drive_root), None);

        // 通常のディレクトリはそのまま親を返す。
        let node = VirtualPath::Physical(PathBuf::from("C:\\src\\dir"));
        assert_eq!(
            tree_node_parent_location(&node),
            Some(VirtualPath::Physical(PathBuf::from("C:\\src")))
        );

        // UNC 共有ルートの親はサーバー `\\server`（#1489。#2107 では parent() 自体が None）。
        // サーバールートは実フォルダーでないので戻し先にしない（#2086 の「ルート級として断る」）。
        let unc_share_root = VirtualPath::Physical(PathBuf::from(r"\\server\share"));
        assert_eq!(tree_node_parent_location(&unc_share_root), None);
    }

    /// 出所が複数 FS にまたがる転送は、完全成功でも非可逆（`Opaque`）として記録する（#1644）。
    ///
    /// 逆操作の出所 FS が 1 つに定まらないため、材料そのものを持たせない（`src_fs: None`）。
    /// 代表 1 つを載せると、逆 move が**別 FS のパスをその FS へ投げる**（#1545 の事故形）。
    /// **記録は落とさない**——履歴に乗らないと、直後の `Z` が一つ前の無関係な操作を取り消す。
    #[test]
    fn a_transfer_spanning_multiple_source_filesystems_is_not_reversible() {
        let fs = local_fs();
        for is_move in [false, true] {
            let pending = PendingTransfer {
                src_fs: None,
                ..pending_copy(&fs, is_move)
            };
            let rec = build_transfer_record(pending, Some(clean_info()));
            assert!(
                matches!(rec, OperationRecord::Opaque { .. }),
                "混在転送は Opaque（is_move={is_move}）"
            );
            assert!(!rec.is_undoable(), "is_move={is_move}");

            // 部分失敗の手動 Undo（#544）でも同じ——こちらは記録そのものを作らない。
            let partial = PendingTransfer {
                src_fs: None,
                ..pending_copy(&fs, is_move)
            };
            assert!(
                build_partial_transfer_record(partial, Some(clean_info())).is_none(),
                "混在転送は部分 Undo も作らない（is_move={is_move}）"
            );
        }
    }

    /// 調整前のアクセス権は**移動のレコードにだけ**載る（#1583）。
    ///
    /// 移動は同じオブジェクトの付け替えなので、戻し転送だけでは権限が戻らない——記録が落ちると
    /// 「取り消したのに私的フォルダーの遮断が外れたまま」が残る。コピーは宛先ごとごみ箱へ送るので
    /// 持たない（持たせると、消えた宛先へ書き戻そうとする記録が履歴に残る）。
    ///
    /// **部分失敗（`build_partial_transfer_record`）でも運ぶ**——そこまでに書き換えたぶんは
    /// 実際に変わっているので、手動 Undo でも戻せる必要がある。
    #[test]
    fn only_a_move_record_carries_the_permission_snapshots() {
        let fs = local_fs();
        let snapshot = crate::domain::acl::AclSnapshot {
            path: PathBuf::from("C:\\src\\a.txt"),
            acl: vec![1, 2, 3],
            protected: true,
        };
        let info = || TransferUndoInfo {
            links: Default::default(),
            acl_snapshots: vec![snapshot.clone()],
            ..clean_info()
        };

        match build_transfer_record(pending_copy(&fs, true), Some(info())) {
            OperationRecord::Move { acl_snapshots, .. } => {
                assert_eq!(
                    acl_snapshots,
                    vec![snapshot.clone()],
                    "移動が記録を落とした"
                );
            }
            _ => panic!("Move レコードにならない"),
        }
        match build_partial_transfer_record(pending_copy(&fs, true), Some(info())) {
            Some(OperationRecord::Move { acl_snapshots, .. }) => {
                assert_eq!(
                    acl_snapshots,
                    vec![snapshot.clone()],
                    "部分失敗の手動 Undo が記録を落とした"
                );
            }
            _ => panic!("部分 Move レコードにならない"),
        }
        // コピーはそもそも持てる枠が無い（型で担保）。ここでは Copy になることだけ確かめる。
        assert!(matches!(
            build_transfer_record(pending_copy(&fs, false), Some(info())),
            OperationRecord::Copy { .. }
        ));
    }

    /// 合成一覧の戻し先は `None`（#1644）。`pinned://` を戻し転送の宛先にしてはならない。
    ///
    /// ツリー側は疑似ルート（`"://"` を含む）を除外していたが、一覧側にその除外が無かった。
    /// 一覧の分岐そのものは `source_parent_dir` の外（`selection_src_parent`）が持つので、
    /// ここでは「除外が無ければ `pinned://` が返る」という**直さなければならなかった値**を
    /// 固定して、判定の置き場所を取り違えないようにする。
    #[test]
    fn source_parent_dir_of_a_pinned_listing_would_be_the_pseudo_root() {
        let pinned = VirtualPath::from_string("pinned://");
        assert_eq!(
            source_parent_dir(FocusedPane::ListView, &pinned, None),
            PathBuf::from("pinned://"),
            "合成一覧を素通しするとどこも指さない文字列が戻し先になる"
        );
    }

    #[test]
    fn clean_same_fs_copy_builds_copy_record() {
        let fs = local_fs();
        let rec = build_transfer_record(pending_copy(&fs, false), Some(clean_info()));
        assert!(matches!(rec, OperationRecord::Copy { .. }));
        assert!(rec.is_undoable());
    }

    #[test]
    fn clean_same_fs_move_builds_move_record() {
        let fs = local_fs();
        let rec = build_transfer_record(pending_copy(&fs, true), Some(clean_info()));
        match &rec {
            OperationRecord::Move { src_parent, .. } => {
                assert_eq!(src_parent, &PathBuf::from("C:\\src"));
            }
            other => panic!("expected Move, got {:?}", std::mem::discriminant(other)),
        }
        assert!(rec.is_undoable());
    }

    /// 出所が残った move（変換して書き出した項目を含む）は、**成功で返っても** `Opaque`（#2543）。
    /// `Converted` は `clean` を落とさないので、`move_source_retained` を見ないと可逆 Move が積まれ、
    /// Undo が `.docx` をまだ在る Google ドキュメントの隣へ戻そうとする。失敗経路
    /// （`partial_record_move_with_source_retained_is_none`）と同じ規則。
    /// 落ちる条件: 成功経路で `move_source_retained` を見ない。
    #[test]
    fn transfer_record_move_with_source_retained_is_opaque() {
        let fs = local_fs();
        let info = TransferUndoInfo {
            move_source_retained: true,
            ..clean_info()
        };
        let rec = build_transfer_record(pending_copy(&fs, true), Some(info));
        assert!(
            matches!(rec, OperationRecord::Opaque { .. }),
            "expected Opaque, got {:?}",
            std::mem::discriminant(&rec)
        );
        assert!(!rec.is_undoable());
    }

    #[test]
    fn overwrite_is_not_reversible() {
        let fs = local_fs();
        let info = TransferUndoInfo {
            links: Default::default(),
            clean: false,
            ..clean_info()
        };
        let rec = build_transfer_record(pending_copy(&fs, false), Some(info));
        assert!(matches!(rec, OperationRecord::Opaque { .. }));
    }

    // ─── #576 上書きは Explorer 準拠で OS 任せ・非可逆 ─────────────────────────

    /// 上書きが起きた（`overwrote == true`）copy/move 用 info（#576）。上書きは OS 任せで旧内容を
    /// 失うため非 clean かつ Undo 対象外になる。#544 の部分失敗テストでも使う。
    fn overwrite_info() -> TransferUndoInfo {
        TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: vec![(
                PathBuf::from("C:\\src\\a.txt"),
                PathBuf::from("C:\\dst\\a.txt"),
            )],
            clean: false,
            overwrote: true,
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
        }
    }

    #[test]
    fn overwrite_transfer_is_not_reversible() {
        // 上書きを伴う copy/move は OS 任せで旧内容を失い Undo 復元できないため記録のみ（#576）。
        let fs = local_fs();
        let rec = build_transfer_record(pending_copy(&fs, false), Some(overwrite_info()));
        assert!(matches!(rec, OperationRecord::Opaque { .. }));
    }

    #[test]
    fn missing_undo_info_is_not_reversible() {
        let fs = local_fs();
        let rec = build_transfer_record(pending_copy(&fs, false), None);
        assert!(matches!(rec, OperationRecord::Opaque { .. }));
    }

    /// 出所と宛先の FS が別インスタンスの copy（`pending_copy` の形で FS だけ分けたもの）。
    fn pending_cross_fs_copy(
        src: Arc<dyn FileSystem>,
        dest: Arc<dyn FileSystem>,
    ) -> PendingTransfer {
        PendingTransfer {
            src_fs: Some(src),
            dest_fs: dest,
            ..pending_copy(&local_fs(), false)
        }
    }

    /// サーバー側ごみ箱から戻せるクラウド相当（シェル不可・`supports_trash_restore`）のモック。
    fn trash_restorable_cloud_fs() -> Arc<dyn FileSystem> {
        let fs = MockFileSystem::new(vec![]);
        fs.set_trash_restore_support(true);
        Arc::new(fs)
    }

    /// #2781: 宛先がローカルなら出所が別 FS（クラウド→ローカル）でも copy は可逆。Undo は宛先を
    /// シェルのごみ箱へ送るだけで出所を要さない。同一 FS を要件に残すと落ちる。
    #[test]
    fn cross_fs_copy_into_local_is_reversible() {
        let src: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let rec = build_transfer_record(pending_cross_fs_copy(src, local_fs()), Some(clean_info()));
        assert!(matches!(rec, OperationRecord::Copy { .. }));
    }

    /// #2781: 宛先の削除が戻せるサーバー側ごみ箱へ入る FS（Google Drive・MEGA など）へのコピーは
    /// 可逆。宛先のシェル能力を要件に残すと落ちる。
    #[test]
    fn copy_into_trash_restorable_cloud_is_reversible() {
        let rec = build_transfer_record(
            pending_cross_fs_copy(local_fs(), trash_restorable_cloud_fs()),
            Some(clean_info()),
        );
        assert!(matches!(rec, OperationRecord::Copy { .. }));
    }

    /// #2781: 削除が恒久になる宛先（SFTP / WebDAV / WPD 相当。ごみ箱から戻せない）へのコピーは
    /// 非可逆のまま——Undo が恒久削除になる。`supports_permanent_delete` で判定する（既定の `false`
    /// を「ごみ箱送り」と読む）と、恒久削除の宛先まで取り消しの対象になって落ちる。
    #[test]
    fn copy_into_permanent_delete_fs_stays_opaque() {
        let dest = MockFileSystem::new(vec![]);
        dest.set_permanent_delete_support(false);
        let rec = build_transfer_record(
            pending_cross_fs_copy(local_fs(), Arc::new(dest)),
            Some(clean_info()),
        );
        assert!(matches!(rec, OperationRecord::Opaque { .. }));
    }

    // ─── #2789 転送の Undo / Redo の進捗と履歴の対象に出す名前 ──────────────

    /// 出所 1 件（表示名つき）を `dest_path` へ運んだ転送の文脈と実績。ID 型の FS なら境界パスの
    /// 末尾は ID。
    fn named_transfer(
        is_move: bool,
        src_fs: Arc<dyn FileSystem>,
        src: &str,
        name: &str,
        dest_fs: Arc<dyn FileSystem>,
        dest_path: &str,
    ) -> (PendingTransfer, TransferUndoInfo) {
        let source = TransferSource::all_from(vec![PathBuf::from(src)], vec![name.into()], &src_fs)
            .remove(0);
        let pt = PendingTransfer::from_sources(
            is_move,
            &[source],
            dest_fs,
            PathBuf::from("dest-root"),
            Some(PathBuf::from("src-root")),
        );
        let info = TransferUndoInfo {
            items: vec![(PathBuf::from(src), PathBuf::from(dest_path))],
            clean: true,
            ..Default::default()
        };
        (pt, info)
    }

    fn source_names(sources: &[TransferSource]) -> Vec<&str> {
        sources.iter().map(|s| s.name.as_str()).collect()
    }

    /// ID 型の宛先（Google Drive / Box / MEGA 相当。境界パスの末尾が ID）へのコピーの Undo は、
    /// 進捗にも取り消し履歴の対象にも出所での名前を出す。成功・途中失敗の両方の記録で。
    ///
    /// 落ちる条件: 名前を宛先パスの末尾から作る（`abc123` が出る）、または投入時の名前を記録へ
    /// 写さない。
    #[test]
    fn copy_into_an_id_based_cloud_names_the_item_by_its_source_name() {
        let transfer = || {
            named_transfer(
                false,
                local_fs(),
                r"C:\src\report.pdf",
                "report.pdf",
                trash_restorable_cloud_fs(),
                "gdrive://abc123",
            )
        };
        let (pt, info) = transfer();
        let whole = build_transfer_record(pt, Some(info));
        let (pt, info) = transfer();
        let partial = build_partial_transfer_record(pt, Some(info))
            .expect("途中失敗でも完了済みの分は記録される");
        for rec in [whole, partial] {
            assert!(matches!(rec, OperationRecord::Copy { .. }));
            assert_eq!(source_names(&undo_transfer_sources(&rec)), ["report.pdf"]);
            assert_eq!(rec.transfer_dest_names(), Some(vec!["report.pdf".into()]));
        }
    }

    /// ID 型の宛先への移動の Undo（戻し転送）も、進捗に出所での名前を出す。
    ///
    /// 落ちる条件: 戻し転送の項目列を宛先パスの末尾から名付ける（`placed_sources` が
    /// `file_names(&dests)` を使っていた形）。
    #[test]
    fn undo_of_a_move_into_an_id_based_cloud_names_the_item_by_its_source_name() {
        let (pt, info) = named_transfer(
            true,
            local_fs(),
            r"C:\src\report.pdf",
            "report.pdf",
            trash_restorable_cloud_fs(),
            "gdrive://abc123",
        );
        let rec = build_transfer_record(pt, Some(info));
        assert!(matches!(rec, OperationRecord::Move { .. }));
        assert_eq!(source_names(&undo_transfer_sources(&rec)), ["report.pdf"]);
        assert_eq!(rec.transfer_dest_names(), Some(vec!["report.pdf".into()]));
    }

    /// 出所が ID 型（クラウド→ローカル）の転送の Redo は出所での名前を出す。宛先がローカルなら
    /// Undo と履歴は宛先パスの末尾——衝突回避の別名（`photo (2).jpg`）はそこにしか現れない。
    ///
    /// 落ちる条件: Redo の項目列を出所パスの末尾から名付ける（`srcid` が出る）、または宛先が
    /// ローカルでも記録の名前を優先する（別名が元の名前に化ける）。
    #[test]
    fn redo_from_an_id_based_cloud_names_the_item_by_its_source_name() {
        for is_move in [false, true] {
            let (pt, info) = named_transfer(
                is_move,
                trash_restorable_cloud_fs(),
                "gdrive://srcid",
                "photo.jpg",
                local_fs(),
                r"C:\dst\photo (2).jpg",
            );
            let rec = build_transfer_record(pt, Some(info));
            assert!(!matches!(rec, OperationRecord::Opaque { .. }));
            assert_eq!(source_names(&redo_transfer_sources(&rec)), ["photo.jpg"]);
            assert_eq!(
                source_names(&undo_transfer_sources(&rec)),
                ["photo (2).jpg"]
            );
            assert_eq!(
                rec.transfer_dest_names(),
                Some(vec!["photo (2).jpg".into()])
            );
        }
    }

    /// **既知の制限の固定**（`names_at_dest`）: ローカル以外の宛先で衝突回避の別名に着地した項目は、
    /// 元の名前で出る。パス型のクラウド（URL の末尾はパーセントエンコード済み）でも末尾を名前に
    /// しない——エンコードされた綴りや ID を出すより読める側へ倒す。着地の名前をジョブから運ぶ
    /// 形にしたら、このテストを別名が出る形へ書き換える。
    ///
    /// 落ちる条件: ローカル以外でもパスの末尾を名前にする（`a%20(2).txt` が出る）。
    #[test]
    fn an_alias_landing_on_a_non_local_destination_shows_the_original_name() {
        let (pt, info) = named_transfer(
            false,
            local_fs(),
            r"C:\src\a b.txt",
            "a b.txt",
            trash_restorable_cloud_fs(),
            "https://cloud.example/root/a%20b%20(2).txt",
        );
        let rec = build_transfer_record(pt, Some(info));
        assert_eq!(rec.transfer_dest_names(), Some(vec!["a b.txt".into()]));
    }

    /// 降下集約（#1984）で展開された項目は、投入時の名前（キーが展開前のフォルダー）では引けない
    /// ので、展開時に FS が返した実名（`DescendOrigin::name`）を使う。
    ///
    /// 落ちる条件: 記録の名前を投入時の表だけから引く（展開した子が ID で出る）。
    #[test]
    fn a_descended_item_is_named_by_its_origin_name() {
        let (mut pt, mut info) = named_transfer(
            false,
            trash_restorable_cloud_fs(),
            "gdrive://folder",
            "folder",
            trash_restorable_cloud_fs(),
            "gdrive://landed",
        );
        pt.descended = true;
        info.items = vec![(
            PathBuf::from("gdrive://child"),
            PathBuf::from("gdrive://landed"),
        )];
        info.descended_placements.insert(
            PathBuf::from("gdrive://child"),
            DescendedPlacement {
                dest_name: None,
                dest_rel_dir: Vec::new(),
                origin: Some(crate::domain::file_system::DescendOrigin {
                    rel_dir: vec!["folder".into()],
                    name: "child.txt".into(),
                }),
                top_src: PathBuf::from("gdrive://folder"),
            },
        );
        let rec = build_transfer_record(pt, Some(info));
        assert_eq!(rec.transfer_dest_names(), Some(vec!["child.txt".into()]));
        assert_eq!(source_names(&redo_transfer_sources(&rec)), ["child.txt"]);
    }

    /// ローカルの 2 件を ID 型の宛先へ運んだコピー / 移動の記録。
    fn two_items_into_cloud(is_move: bool) -> OperationRecord {
        let src_fs = local_fs();
        let sources = TransferSource::all_from(
            vec![
                PathBuf::from(r"C:\src\a.txt"),
                PathBuf::from(r"C:\src\b.txt"),
            ],
            vec!["a.txt".into(), "b.txt".into()],
            &src_fs,
        );
        let pt = PendingTransfer::from_sources(
            is_move,
            &sources,
            trash_restorable_cloud_fs(),
            PathBuf::from("dest-root"),
            Some(PathBuf::from(r"C:\src")),
        );
        let info = TransferUndoInfo {
            items: vec![
                (
                    PathBuf::from(r"C:\src\a.txt"),
                    PathBuf::from("gdrive://ida"),
                ),
                (
                    PathBuf::from(r"C:\src\b.txt"),
                    PathBuf::from("gdrive://idb"),
                ),
            ],
            clean: true,
            ..Default::default()
        };
        build_transfer_record(pt, Some(info))
    }

    /// 分けた記録（済んだ側, 残る側）の対象の名前。
    fn partial_names(outcome: HistoryOutcome) -> (Option<Vec<String>>, Option<Vec<String>>) {
        let HistoryOutcome::Partial { done, rest } = outcome else {
            panic!("分かれるべき");
        };
        (
            done.record.transfer_dest_names(),
            rest.record.transfer_dest_names(),
        )
    }

    /// 途中で止まった Undo で記録を分けても、名前は項目と一緒に両側へ動く（コピー / 移動）。
    ///
    /// 落ちる条件: 分割で `src_names` を写さない（分けた側の名前が ID へ落ちる）、または取り違える。
    #[test]
    fn splitting_a_transfer_record_keeps_each_items_name() {
        let entry = HistoryEntry::from(two_items_into_cloud(false));
        let info = TransferUndoInfo {
            deleted_paths: vec![PathBuf::from("gdrive://ida")],
            ..Default::default()
        };
        assert_eq!(
            partial_names(split_copy(&entry, true, &info)),
            (Some(vec!["a.txt".into()]), Some(vec!["b.txt".into()]))
        );

        let entry = HistoryEntry::from(two_items_into_cloud(true));
        let info = TransferUndoInfo {
            items: vec![(
                PathBuf::from("gdrive://idb"),
                PathBuf::from(r"C:\src\b.txt"),
            )],
            ..Default::default()
        };
        assert_eq!(
            partial_names(split_move(&entry, true, false, &info)),
            (Some(vec!["b.txt".into()]), Some(vec!["a.txt".into()]))
        );
    }

    /// クラウドへ戻した移動の Undo で出所の ID が変わったら、名前のキーも新しい ID へ付け替える
    /// ——次の Redo の進捗が名前を引けるように。
    ///
    /// 落ちる条件: 戻しの着地で `src_names` を付け替えない（Redo の進捗に新しい ID が出る）。
    #[test]
    fn undoing_a_move_back_to_a_new_cloud_id_keeps_the_name() {
        let (pt, info) = named_transfer(
            true,
            trash_restorable_cloud_fs(),
            "gdrive://old",
            "a.txt",
            local_fs(),
            r"C:\dst\a.txt",
        );
        let rec = build_transfer_record(pt, Some(info));
        let undone = TransferUndoInfo {
            items: vec![(
                PathBuf::from(r"C:\dst\a.txt"),
                PathBuf::from("gdrive://new"),
            )],
            clean: true,
            ..Default::default()
        };
        let rec = rebuild_undone_record(rec, Some(&undone));
        let OperationRecord::Move { items, .. } = &rec else {
            panic!("Move のまま");
        };
        assert_eq!(items[0].0, PathBuf::from("gdrive://new"));
        assert_eq!(source_names(&redo_transfer_sources(&rec)), ["a.txt"]);
    }

    #[test]
    fn non_shell_actionable_fs_is_not_reversible() {
        // ごみ箱能力の無い FS（クラウド相当）の同一 FS copy は Undo 対象にしない。
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let pt = PendingTransfer {
            is_move: false,
            src_fs: Some(fs.clone()),
            dest_fs: fs,
            dest_dir: PathBuf::from("C:\\dst"),
            src_dir: Some(PathBuf::from("C:\\src")),
            placements: ItemPlacements::default(),
            descended: false,
            verify: false,
            src_names: Default::default(),
        };
        let rec = build_transfer_record(pt, Some(clean_info()));
        assert!(matches!(rec, OperationRecord::Opaque { .. }));
    }

    // ─── #542 FS 跨ぎ move Undo ──────────────────────────────────────────────

    #[test]
    fn cross_fs_clean_move_builds_move_record() {
        // src と dest が別インスタンス（ptr_eq=false）= FS 跨ぎ。clean move は逆転送で
        // 取り消せるため Move レコードを構築する（copy と異なり同一 FS 条件は不要）。
        let src: Arc<dyn FileSystem> = local_fs();
        let dest: Arc<dyn FileSystem> = local_fs();
        let pt = PendingTransfer {
            is_move: true,
            src_fs: Some(src),
            dest_fs: dest,
            dest_dir: PathBuf::from("C:\\dst"),
            src_dir: Some(PathBuf::from("C:\\src")),
            placements: ItemPlacements::default(),
            descended: false,
            verify: false,
            src_names: Default::default(),
        };
        let rec = build_transfer_record(pt, Some(clean_info()));
        match &rec {
            // 戻し先は捕捉した src_dir（出所ディレクトリ）。
            OperationRecord::Move { src_parent, .. } => {
                assert_eq!(src_parent, &PathBuf::from("C:\\src"));
            }
            other => panic!("expected Move, got {:?}", std::mem::discriminant(other)),
        }
        assert!(rec.is_undoable());
    }

    #[test]
    fn cross_fs_move_to_cloud_dest_builds_move_record() {
        // ローカル → クラウド（ごみ箱能力なし）の clean move。逆 move は戻し転送→移動先削除の
        // cross_fs 経路を通るため、宛先がごみ箱非対応でも Undo 可能（#542 中核ケース）。
        let src: Arc<dyn FileSystem> = local_fs();
        let cloud_dest: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let pt = PendingTransfer {
            is_move: true,
            src_fs: Some(src),
            dest_fs: cloud_dest,
            dest_dir: PathBuf::from("gdrive://folder"),
            src_dir: Some(PathBuf::from("C:\\src")),
            placements: ItemPlacements::default(),
            descended: false,
            verify: false,
            src_names: Default::default(),
        };
        let rec = build_transfer_record(pt, Some(clean_info()));
        assert!(matches!(rec, OperationRecord::Move { .. }));
        assert!(rec.is_undoable());
    }

    #[test]
    fn cross_fs_move_from_cloud_uses_captured_src_dir() {
        // クラウド → ローカルの move。src が ID ベース（gdrive://{id}）で `src.parent()` が
        // 親フォルダーを導けなくても、捕捉した src_dir（実フォルダー ID）を戻し先に使うため
        // Undo で元の場所へ復元できる（#542 cloud→local 方向のバグ修正）。
        let cloud_src: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let local_dest: Arc<dyn FileSystem> = local_fs();
        let info = TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: vec![(
                PathBuf::from("gdrive://file_a"),
                PathBuf::from("C:\\dst\\a.txt"),
            )],
            clean: true,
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
        };
        let pt = PendingTransfer {
            is_move: true,
            src_fs: Some(cloud_src),
            dest_fs: local_dest,
            dest_dir: PathBuf::from("C:\\dst"),
            // 投入時に捕捉した出所フォルダーの実 ID。
            src_dir: Some(PathBuf::from("parent_folder_id")),
            placements: ItemPlacements::default(),
            descended: false,
            verify: false,
            src_names: Default::default(),
        };
        let rec = build_transfer_record(pt, Some(info));
        match &rec {
            OperationRecord::Move { src_parent, .. } => {
                assert_eq!(src_parent, &PathBuf::from("parent_folder_id"));
            }
            other => panic!("expected Move, got {:?}", std::mem::discriminant(other)),
        }
        assert!(rec.is_undoable());
    }

    #[test]
    fn forward_transfer_clean_pushes_copy_record() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let fs = local_fs();
        let id = JobId::from_raw(10);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardTransfer(pending_copy(&fs, false)),
        );

        s.apply_completion(id, true, Some(clean_info()), Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        assert!(matches!(
            s.undo_stack[0].record,
            OperationRecord::Copy { .. }
        ));
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn forward_transfer_unclean_pushes_opaque() {
        let mut s = UndoState::default();
        let fs = local_fs();
        let id = JobId::from_raw(11);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardTransfer(pending_copy(&fs, false)),
        );
        let info = TransferUndoInfo {
            links: Default::default(),
            clean: false,
            ..clean_info()
        };

        s.apply_completion(id, true, Some(info), Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        assert!(matches!(
            s.undo_stack[0].record,
            OperationRecord::Opaque { .. }
        ));
    }

    // ─── #544 部分失敗ロールバック（Explorer 準拠の手動 Undo 記録） ─────────────

    #[test]
    fn forward_transfer_failure_with_completed_items_records_undoable_copy() {
        // 途中失敗でも完了済みの可逆な部分集合（clean_info の items）は手動 Undo 用に Copy として
        // 記録し、`Z`（Undo）で取り消せるようにする（#544, Explorer 準拠）。
        let mut s = UndoState::default();
        let fs = local_fs();
        let id = JobId::from_raw(12);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardTransfer(pending_copy(&fs, false)),
        );

        s.apply_completion(id, false, Some(clean_info()), Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        assert!(matches!(
            s.undo_stack[0].record,
            OperationRecord::Copy { .. }
        ));
        assert!(s.undo_stack[0].is_undoable());
    }

    #[test]
    fn forward_transfer_failure_with_no_completed_items_records_nothing() {
        // 完了済み項目が無い失敗（items 空）は記録せず、古い Undo を塞がない（#544）。
        let mut s = UndoState::default();
        let fs = local_fs();
        let id = JobId::from_raw(13);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardTransfer(pending_copy(&fs, false)),
        );
        let empty = TransferUndoInfo {
            links: Default::default(),
            items: Vec::new(),
            ..clean_info()
        };

        s.apply_completion(id, false, Some(empty), Vec::new());

        assert!(s.undo_stack.is_empty());
    }

    #[test]
    fn forward_transfer_failure_with_overwrite_records_nothing() {
        // 上書きを伴った失敗は、完了済み項目を取り消すと上書きで消えた旧ファイルを失い得るため
        // Phase 1 では記録しない（#544）。
        let mut s = UndoState::default();
        let fs = local_fs();
        let id = JobId::from_raw(14);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardTransfer(pending_copy(&fs, false)),
        );

        s.apply_completion(id, false, Some(overwrite_info()), Vec::new());

        assert!(s.undo_stack.is_empty());
    }

    /// #2633: 取り消せる記録（`items`）が空でも、途中で失敗した項目が宛先に残した物（`changed_any`）が
    /// あれば実変更で、Redo の系列を捨てる。`undo_stack` には何も積まない。
    /// 落ちる条件: `mutated` に `changed_any` を含めない（残した物があるのに古い Redo が生き残り、
    /// 次の Redo が実態とずれた状態へ適用される）／対照の `changed_any: false` まで捨てる。
    #[test]
    fn forward_transfer_failure_with_partial_landing_clears_redo() {
        for (changed_any, redo_len) in [(true, 0), (false, 1)] {
            let mut s = UndoState::default();
            s.redo_stack.push(opaque().into());
            let fs = local_fs();
            let id = JobId::from_raw(15);
            s.pending.insert(
                id,
                JobHistoryContext::ForwardTransfer(pending_copy(&fs, false)),
            );
            let info = TransferUndoInfo {
                items: Vec::new(),
                clean: false,
                overwrote: false,
                move_source_retained: false,
                changed_any,
                ..clean_info()
            };

            s.apply_completion(id, false, Some(info), Vec::new());

            assert_eq!(s.redo_stack.len(), redo_len, "changed_any={changed_any}");
            assert!(s.undo_stack.is_empty(), "changed_any={changed_any}");
        }
    }

    /// #2781: 途中失敗した FS 跨ぎ copy も、宛先が戻せるごみ箱を持てば完了済みの分を記録する
    /// （規則は `build_transfer_record` と同じ）。
    #[test]
    fn partial_record_copy_into_trash_restorable_cloud_is_built() {
        let pt = pending_cross_fs_copy(local_fs(), trash_restorable_cloud_fs());
        assert!(matches!(
            build_partial_transfer_record(pt, Some(clean_info())),
            Some(OperationRecord::Copy { .. })
        ));
    }

    /// #2781: 前向きのコピーの実績が控えた配下の着地（`descendant_items`）が、成功・途中失敗の
    /// どちらの記録の `descendant_landings` にも載る。
    /// 落ちる条件: 記録へ写さない（MEGA へコピー → `Z` → 初回の `Y` で前回の着地が空になり、配下の
    /// タグが頂点の接頭辞を差し替えただけの実在しないキーへ付く）。
    #[test]
    fn copy_record_keeps_forward_descendant_landings() {
        let landed = HashMap::from([(
            PathBuf::from("C:\\src\\a.txt"),
            vec![crate::application::job_manager::DescendantLanding {
                src: PathBuf::from("C:\\src\\a.txt\\x"),
                dest: PathBuf::from("/DIRA0001/TOP00001/FIL00001"),
                rel_dir: vec!["a.txt".to_string()],
            }],
        )]);
        let info = || TransferUndoInfo {
            descendant_items: landed.clone(),
            ..clean_info()
        };
        let pt = || pending_cross_fs_copy(local_fs(), trash_restorable_cloud_fs());
        let whole = build_transfer_record(pt(), Some(info()));
        let partial = build_partial_transfer_record(pt(), Some(info()));
        for (label, rec) in [("成功", Some(whole)), ("途中失敗", partial)] {
            let Some(OperationRecord::Copy {
                descendant_landings,
                ..
            }) = rec
            else {
                panic!("{label}: Copy が返るべき");
            };
            assert_eq!(descendant_landings, landed, "{label}");
        }
    }

    /// #2781: 削除が恒久になる宛先への途中失敗した copy は記録しない（Undo が恒久削除になる）。
    #[test]
    fn partial_record_copy_into_permanent_delete_fs_is_none() {
        let pt = pending_cross_fs_copy(local_fs(), Arc::new(MockFileSystem::new(vec![])));
        assert!(build_partial_transfer_record(pt, Some(clean_info())).is_none());
    }

    /// #2528: 無人モードの降下を含む転送が途中で失敗したとき、実績は降りた子 `(S\d\x, D\d\x)` で、
    /// `add_native` が `overwrote` を立てる。部分記録は積まない——積むと移動の Undo が `src_parent`
    /// 直下（`S\x`）へ戻し、コピーの Redo が宛先直下（`D\x`）へ落とす。
    #[test]
    fn partial_record_of_a_descended_merge_is_not_built() {
        for is_move in [false, true] {
            let fs: Arc<dyn FileSystem> = local_fs();
            let pt = PendingTransfer {
                is_move,
                src_fs: Some(fs.clone()),
                dest_fs: fs,
                dest_dir: PathBuf::from("C:\\dst"),
                src_dir: Some(PathBuf::from("C:\\src")),
                placements: ItemPlacements::default(),
                descended: false,
                verify: false,
                src_names: Default::default(),
            };
            let info = TransferUndoInfo {
                items: vec![(
                    PathBuf::from("C:\\src\\d\\x.txt"),
                    PathBuf::from("C:\\dst\\d\\x.txt"),
                )],
                clean: false,
                overwrote: true,
                ..clean_info()
            };
            assert!(
                build_partial_transfer_record(pt, Some(info)).is_none(),
                "降りた子を項目にした部分記録を積んだ（is_move={is_move}）"
            );
        }
    }

    #[test]
    fn partial_record_cross_fs_move_builds_move() {
        // FS 跨ぎ move の完了済み項目は戻し転送で取り消せる（#542 経路）ため Move を構築する。
        let src: Arc<dyn FileSystem> = local_fs();
        let dest: Arc<dyn FileSystem> = local_fs();
        let pt = PendingTransfer {
            is_move: true,
            src_fs: Some(src),
            dest_fs: dest,
            dest_dir: PathBuf::from("C:\\dst"),
            src_dir: Some(PathBuf::from("C:\\src")),
            placements: ItemPlacements::default(),
            descended: false,
            verify: false,
            src_names: Default::default(),
        };
        let rec = build_partial_transfer_record(pt, Some(clean_info()));
        match rec {
            Some(OperationRecord::Move { src_parent, .. }) => {
                assert_eq!(src_parent, PathBuf::from("C:\\src"));
            }
            other => panic!("expected Some(Move), got undoable={:?}", other.is_some()),
        }
    }

    #[test]
    fn partial_record_missing_info_is_none() {
        // 完了情報が無い（None）失敗は記録対象なし。
        let fs = local_fs();
        assert!(build_partial_transfer_record(pending_copy(&fs, false), None).is_none());
    }

    #[test]
    fn partial_record_move_with_source_retained_is_none() {
        // 出所削除失敗で出所が残った move は、Undo（dest を出所へ戻す）が現存出所と衝突するため
        // 記録しない（#544 Phase 2, 中間状態を放置せず安全停止）。
        let fs = local_fs();
        let info = TransferUndoInfo {
            links: Default::default(),
            move_source_retained: true,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
            ..clean_info()
        };
        assert!(build_partial_transfer_record(pending_copy(&fs, true), Some(info)).is_none());
    }

    #[test]
    fn partial_record_move_source_deleted_builds_move() {
        // 出所削除に成功した move（move_source_retained=false）は可逆 Move を構築する。
        let fs = local_fs();
        let rec = build_partial_transfer_record(pending_copy(&fs, true), Some(clean_info()));
        assert!(matches!(rec, Some(OperationRecord::Move { .. })));
    }

    #[test]
    fn forward_transfer_failure_with_partial_changes_clears_redo() {
        // 可逆レコードを作れない失敗（削除が恒久の宛先への copy = dest をごみ箱送りできない,
        // #2781）でも、完了済み項目が残るなら新たな前向き変更として redo を無効化する（履歴の
        // 分岐破壊を防ぐ）。
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let src: Arc<dyn FileSystem> = local_fs();
        let dest: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![])); // ごみ箱なし
        let id = JobId::from_raw(15);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardTransfer(PendingTransfer {
                is_move: false,
                src_fs: Some(src),
                dest_fs: dest,
                dest_dir: PathBuf::from("C:\\dst"),
                src_dir: Some(PathBuf::from("C:\\src")),
                placements: ItemPlacements::default(),
                descended: false,
                verify: false,
                src_names: Default::default(),
            }),
        );

        s.apply_completion(id, false, Some(clean_info()), Vec::new());

        assert!(
            s.undo_stack.is_empty(),
            "削除が恒久の宛先への copy は可逆レコードを積まない"
        );
        assert!(
            s.redo_stack.is_empty(),
            "実変更が残るので redo は無効化される"
        );
    }

    #[test]
    fn forward_transfer_failure_without_changes_keeps_redo() {
        // 実変更が無い失敗（items 空・上書きなし・出所残存なし）は redo を保持する。
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let fs = local_fs();
        let id = JobId::from_raw(16);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardTransfer(pending_copy(&fs, false)),
        );
        let empty = TransferUndoInfo {
            links: Default::default(),
            items: Vec::new(),
            ..clean_info()
        };

        s.apply_completion(id, false, Some(empty), Vec::new());

        assert!(s.undo_stack.is_empty());
        assert_eq!(s.redo_stack.len(), 1, "実変更が無い失敗は redo を保持する");
    }

    // ─── #561 複数段化と堅牢化 ───────────────────────────────────────────────

    /// `op_type` を識別子に使う Opaque を作り、スタック内の順序を検証できるようにする。
    fn tagged(n: usize) -> OperationRecord {
        OperationRecord::Opaque { op_type: n }
    }

    fn op_type_of(r: &OperationRecord) -> usize {
        match r {
            OperationRecord::Opaque { op_type } => *op_type,
            _ => panic!("expected Opaque"),
        }
    }

    /// 指定パスのみを「存在する」とみなすローカル（ごみ箱能力あり）FS。
    fn local_with(paths: Vec<&str>) -> Arc<dyn FileSystem> {
        Arc::new(MockFileSystem::new(paths).shell_actionable())
    }

    #[test]
    fn multi_step_undo_then_redo_round_trips_in_strict_order() {
        // 3 つの前向き操作（最新が 3）を積み、連続 Undo→連続 Redo で元の順序へ厳密復帰すること。
        let mut s = UndoState::default();
        for n in [1, 2, 3] {
            s.undo_stack.push(tagged(n).into());
        }
        // 連続 Undo: 先頭を pop して Undo 成功を適用。
        for _ in 0..3 {
            let rec = s.undo_stack.pop().unwrap();
            let id = JobId::from_raw(100);
            s.pending.insert(id, JobHistoryContext::Undo(rec));
            s.apply_completion(id, true, None, Vec::new());
        }
        // redo_stack は Undo した順（3,2,1）。
        assert_eq!(
            s.redo_stack
                .iter()
                .map(|e| op_type_of(&e.record))
                .collect::<Vec<_>>(),
            vec![3, 2, 1]
        );
        assert!(s.undo_stack.is_empty());
        // 連続 Redo: 先頭を pop して Redo 成功を適用。
        for _ in 0..3 {
            let rec = s.redo_stack.pop().unwrap();
            let id = JobId::from_raw(101);
            s.pending.insert(id, JobHistoryContext::Redo(rec));
            s.apply_completion(id, true, None, Vec::new());
        }
        // undo_stack は元の順序（1,2,3）に復帰。
        assert_eq!(
            s.undo_stack
                .iter()
                .map(|e| op_type_of(&e.record))
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn has_inflight_history_job_detects_only_undo_redo() {
        let mut s = UndoState::default();
        assert!(!s.has_inflight_history_job());
        // 前向き操作は履歴ナビゲーションではないので in-flight 扱いしない。
        s.pending
            .insert(JobId::from_raw(1), JobHistoryContext::Forward(opaque()));
        assert!(!s.has_inflight_history_job());
        // Undo/Redo は in-flight として検出される。
        s.pending
            .insert(JobId::from_raw(2), JobHistoryContext::Undo(opaque().into()));
        assert!(s.has_inflight_history_job());
    }

    #[test]
    fn opaque_record_has_no_target_to_check() {
        // Opaque は投入対象にならないため存在チェックは常に present。
        assert!(targets_present(&opaque(), HistoryDirection::Undo));
        assert!(targets_present(&opaque(), HistoryDirection::Redo));
    }

    fn rename_rec(fs: Arc<dyn FileSystem>) -> OperationRecord {
        OperationRecord::Rename {
            fs,
            old_path: PathBuf::from("C:\\old.txt"),
            old_name: "old.txt".to_string(),
            new_path: PathBuf::from("C:\\new.txt"),
            new_name: "new.txt".to_string(),
        }
    }

    #[test]
    fn undo_rename_present_when_new_path_exists() {
        // Undo は new_path を old_name へ戻すため new_path の存在が必要。
        let rec = rename_rec(local_with(vec!["C:\\new.txt"]));
        assert!(targets_present(&rec, HistoryDirection::Undo));
    }

    #[test]
    fn undo_rename_missing_when_new_path_absent() {
        // new_path が外部削除されていれば Undo 対象不在。
        let rec = rename_rec(local_with(vec![]));
        assert!(!targets_present(&rec, HistoryDirection::Undo));
    }

    /// NAS の瞬断など「分からない」（`try_exists` が `Err`）はレコードを残す（#2140）。
    ///
    /// `try_exists` を `exists` に戻す変異（`Err` が `false`＝無いに畳まれる）と
    /// `matches!(.., Ok(true))` にする変異で落ちる。
    #[test]
    fn undo_keeps_the_record_when_target_presence_is_unknown() {
        let fs: Arc<dyn FileSystem> = Arc::new(
            MockFileSystem::new(vec![])
                .presence_unknown(vec!["C:\\new.txt", "C:\\old.txt"])
                .shell_actionable(),
        );
        assert!(
            !fs.exists(std::path::Path::new("C:\\new.txt")),
            "bool の exists は Err を false に畳む＝これを見ていれば破棄される"
        );
        let rec = rename_rec(fs);
        assert!(
            targets_present(&rec, HistoryDirection::Undo),
            "分からないレコードは残す（ジョブ失敗経路に委ねる）"
        );
        assert!(
            targets_present(&rec, HistoryDirection::Redo),
            "Redo 側も同じ"
        );
    }

    #[test]
    fn redo_rename_checks_old_path() {
        // Redo は old_path を new_name へリネームするため old_path の存在が必要。
        let present = rename_rec(local_with(vec!["C:\\old.txt"]));
        assert!(targets_present(&present, HistoryDirection::Redo));
        let absent = rename_rec(local_with(vec![]));
        assert!(!targets_present(&absent, HistoryDirection::Redo));
    }

    #[test]
    fn undo_create_checks_created_path() {
        // Undo（created を削除）は created の存在が必要。
        let fs = local_with(vec!["C:\\dir"]);
        let rec = OperationRecord::Create {
            fs,
            created: PathBuf::from("C:\\dir"),
            name: "dir".to_string(),
            kind: CreateKind::Dir {
                parent: PathBuf::from("C:\\"),
            },
        };
        assert!(targets_present(&rec, HistoryDirection::Undo));
        let absent = OperationRecord::Create {
            fs: local_with(vec![]),
            created: PathBuf::from("C:\\dir"),
            name: "dir".to_string(),
            kind: CreateKind::Dir {
                parent: PathBuf::from("C:\\"),
            },
        };
        assert!(!targets_present(&absent, HistoryDirection::Undo));
    }

    /// Redo の容れ物は**記録した親**で、生成物から割り戻したものではない（#1855）。
    ///
    /// 名前に区切りを含むと両者は食い違う——`C:\dir` の下に `a/b` を作ると生成物は
    /// `C:\dir\a/b` で、`created.parent()` は `C:\dir\a`（誰も作っていない場所）になる。
    /// 割り戻す形へ戻ると、この Redo は「容れ物が無い」として止まる。
    #[test]
    fn redo_create_dir_needs_the_recorded_parent_not_the_split_one() {
        let rec = OperationRecord::Create {
            fs: local_with(vec!["C:\\dir"]),
            created: PathBuf::from("C:\\dir\\a/b"),
            name: "a/b".to_string(),
            kind: CreateKind::Dir {
                parent: PathBuf::from("C:\\dir"),
            },
        };
        assert!(
            targets_present(&rec, HistoryDirection::Redo),
            "記録した親（C:\\dir）が在れば Redo できるべき"
        );

        let elsewhere = OperationRecord::Create {
            fs: local_with(vec!["C:\\other"]),
            created: PathBuf::from("C:\\dir\\a/b"),
            name: "a/b".to_string(),
            kind: CreateKind::Dir {
                parent: PathBuf::from("C:\\dir"),
            },
        };
        assert!(
            !targets_present(&elsewhere, HistoryDirection::Redo),
            "記録した親が無ければ Redo は止まるべき"
        );
    }

    // ─── ファイル一括作成（#2678）─────────────────────────────────────────

    fn null_template() -> crate::domain::shell_new::ShellNewTemplate {
        crate::domain::shell_new::ShellNewTemplate {
            extension: ".txt".to_string(),
            display_name: "Text".to_string(),
            item_name: None,
            content: crate::domain::shell_new::ShellNewContent::NullFile,
        }
    }

    fn create_files_record(fs: Arc<dyn FileSystem>, created: &[&str]) -> OperationRecord {
        OperationRecord::CreateFiles {
            fs,
            parent: PathBuf::from("C:\\dir"),
            template: null_template(),
            created: created.iter().map(PathBuf::from).collect(),
        }
    }

    /// 実績 `(作ったパス, 作ったパス)` と、削除ジョブが消したパス。
    fn create_files_info(made: &[&str], deleted: &[&str]) -> TransferUndoInfo {
        TransferUndoInfo {
            items: made
                .iter()
                .map(|p| (PathBuf::from(p), PathBuf::from(p)))
                .collect(),
            deleted_paths: deleted.iter().map(PathBuf::from).collect(),
            ..create_dirs_undo_info(&[])
        }
    }

    fn files_created_of(entry: &HistoryEntry) -> Vec<PathBuf> {
        match &entry.record {
            OperationRecord::CreateFiles { created, .. } => created.clone(),
            _ => panic!("CreateFiles であること"),
        }
    }

    fn pending_create_files() -> JobHistoryContext {
        JobHistoryContext::ForwardCreateFiles(PendingCreateFiles {
            fs: local_with(vec![]),
            parent: PathBuf::from("C:\\dir"),
            template: null_template(),
        })
    }

    /// 前向きの記録は実績（実際に作れたファイル）だけを持つ。部分失敗でも作れた分があれば積み、
    /// 1 件も作れていなければ積まない（空のレコードは `Z` を 1 段無駄に消費する）。
    #[test]
    fn create_files_record_keeps_only_actual() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(1);
        s.pending.insert(id, pending_create_files());
        s.apply_completion(
            id,
            false,
            Some(create_files_info(
                &["C:\\dir\\a1.txt", "C:\\dir\\a3.txt"],
                &[],
            )),
            vec![],
        );
        assert_eq!(s.undo_stack.len(), 1, "失敗でも作れた分があれば積む");
        assert!(s.redo_stack.is_empty(), "前向きの操作で redo は無効化する");
        assert_eq!(
            files_created_of(&s.undo_stack[0]),
            vec![
                PathBuf::from("C:\\dir\\a1.txt"),
                PathBuf::from("C:\\dir\\a3.txt")
            ]
        );
    }

    #[test]
    fn create_files_empty_actual_records_nothing() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(1);
        s.pending.insert(id, pending_create_files());
        s.apply_completion(id, false, Some(create_files_info(&[], &[])), vec![]);
        assert!(s.undo_stack.is_empty());
        assert_eq!(
            s.redo_stack.len(),
            1,
            "何も作らなかったので redo は触らない"
        );
        let id = JobId::from_raw(2);
        s.pending.insert(id, pending_create_files());
        s.apply_completion(id, true, None, vec![]);
        assert!(s.undo_stack.is_empty(), "実績が無ければ成功でも積まない");
    }

    /// 可逆条件は一括フォルダー作成と同じ（ごみ箱送りなのでローカル FS 限定・実績が空なら不可）。
    /// Undo は生成物が在ること、Redo は作成先が在ることを要する。
    #[test]
    fn create_files_undoable_only_on_shell_fs_and_targets_are_created_then_parent() {
        assert!(create_files_record(local_with(vec![]), &["C:\\dir\\a1.txt"]).is_undoable());
        assert!(
            !create_files_record(Arc::new(MockFileSystem::new(vec![])), &["C:\\dir\\a1.txt"])
                .is_undoable()
        );
        assert!(!create_files_record(local_with(vec![]), &[]).is_undoable());

        let rec = create_files_record(local_with(vec![]), &["C:\\dir\\a1.txt", "C:\\dir\\a2.txt"]);
        let (_, undo) = target_paths(&rec, HistoryDirection::Undo).expect("対象あり");
        assert_eq!(
            undo,
            vec![
                PathBuf::from("C:\\dir\\a1.txt"),
                PathBuf::from("C:\\dir\\a2.txt")
            ]
        );
        let (_, redo) = target_paths(&rec, HistoryDirection::Redo).expect("対象あり");
        assert_eq!(redo, vec![PathBuf::from("C:\\dir")]);
    }

    /// Undo のごみ箱送りが一部で失敗したら、送れた分を Redo 側へ、残った分を Undo 側へ分ける。
    /// 全体を Undo 側へ戻すと、次の `Z` の投入前チェックが送り済みの項目で成り立たず、残った
    /// ファイルが二度と取り消せなくなる。
    #[test]
    fn create_files_undo_partial_splits_by_trashed() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        let rec = create_files_record(local_with(vec![]), &["C:\\dir\\a1.txt", "C:\\dir\\a2.txt"]);
        s.pending.insert(id, JobHistoryContext::Undo(rec.into()));
        s.apply_completion(
            id,
            false,
            Some(create_files_info(&[], &["C:\\dir\\a1.txt"])),
            vec![],
        );
        assert_eq!(
            files_created_of(&s.redo_stack[0]),
            vec![PathBuf::from("C:\\dir\\a1.txt")]
        );
        assert_eq!(
            files_created_of(&s.undo_stack[0]),
            vec![PathBuf::from("C:\\dir\\a2.txt")]
        );
    }

    /// やり直しが一部で失敗したら（Undo の後に利用者が同じ名前を作った）、作り直せた分を
    /// Undo 側へ、残りを Redo 側へ分ける。作れなかった名前を Undo 側へ載せると、次の `Z` が
    /// **利用者のファイル**をごみ箱へ送る。
    #[test]
    fn create_files_redo_partial_splits_by_created() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        let rec = create_files_record(local_with(vec![]), &["C:\\dir\\a1.txt", "C:\\dir\\a2.txt"]);
        s.pending.insert(id, JobHistoryContext::Redo(rec.into()));
        s.apply_completion(
            id,
            false,
            Some(create_files_info(&["C:\\dir\\a2.txt"], &[])),
            vec![],
        );
        assert_eq!(
            files_created_of(&s.undo_stack[0]),
            vec![PathBuf::from("C:\\dir\\a2.txt")]
        );
        assert_eq!(
            files_created_of(&s.redo_stack[0]),
            vec![PathBuf::from("C:\\dir\\a1.txt")]
        );

        // 1 件も作り直せなければ記録は Redo 側のまま。
        let mut s = UndoState::default();
        let id = JobId::from_raw(2);
        let rec = create_files_record(local_with(vec![]), &["C:\\dir\\a1.txt"]);
        s.pending.insert(id, JobHistoryContext::Redo(rec.into()));
        s.apply_completion(id, false, Some(create_files_info(&[], &[])), vec![]);
        assert!(s.undo_stack.is_empty());
        assert_eq!(
            files_created_of(&s.redo_stack[0]),
            vec![PathBuf::from("C:\\dir\\a1.txt")]
        );
    }

    /// 成功したやり直しは生成物を今回の実績から作り直す。実績が無い経路では元の記録を保つ。
    #[test]
    fn create_files_redo_record_rebuilt_from_actual() {
        let rec = create_files_record(local_with(vec![]), &["C:\\dir\\a1.txt", "C:\\dir\\a2.txt"]);
        let rebuilt = rebuild_redo_record(
            rec.clone(),
            Some(create_files_info(&["C:\\dir\\a2.txt"], &[])),
        );
        assert_eq!(
            files_created_of(&rebuilt.into()),
            vec![PathBuf::from("C:\\dir\\a2.txt")]
        );
        let kept = rebuild_redo_record(rec, None);
        assert_eq!(files_created_of(&kept.into()).len(), 2);
    }

    /// 一括作成の記録も他の前向き完了と同じく段の同一性（`EntryMeta.id`）を振られる。振られないと
    /// 取り消し履歴の一覧（#1463）で後の一括作成だけを選んでも、同じ id 0 の古い方へ解決して
    /// 選んでいない方のファイルをごみ箱へ送る（PR#2694 レビュー P2）。
    #[test]
    fn create_files_records_get_distinct_ids_and_resolve_to_the_selected_one() {
        let mut s = UndoState::default();
        for (n, file) in [(1, "C:\\dir\\a1.txt"), (2, "C:\\dir\\b1.txt")] {
            let id = JobId::from_raw(n);
            s.pending.insert(id, pending_create_files());
            s.apply_completion(id, true, Some(create_files_info(&[file], &[])), vec![]);
        }
        let (a, b) = (s.undo_stack[0].meta.id, s.undo_stack[1].meta.id);
        assert!(a != 0 && b > a, "採番されて昇順に並ぶ（{a}, {b}）");
        assert!(s.undo_stack.iter().all(|e| e.meta.recorded_at.is_some()));
        // 互いに独立な 2 バッチの後の方だけを選ぶと、その段だけに解決する。
        assert_eq!(
            selective::plan_selective_undo(&s.undo_stack, &[b]),
            Ok(vec![b])
        );

        // 作りかけを残した単一のテンプレート作成の記録も同じく採番される。
        let id = JobId::from_raw(3);
        s.pending
            .insert(id, JobHistoryContext::Forward(from_template_record()));
        let left = TransferUndoInfo {
            items: vec![(PathBuf::from("C:\\dir"), PathBuf::from("C:\\dir\\new.txt"))],
            ..create_dirs_undo_info(&[])
        };
        s.apply_completion(id, false, Some(left), vec![]);
        assert!(s.undo_stack[2].meta.id > b);
    }

    fn from_template_record() -> OperationRecord {
        OperationRecord::Create {
            fs: local_with(vec![]),
            created: PathBuf::from("C:\\dir\\new.txt"),
            name: "new.txt".to_string(),
            kind: CreateKind::FromTemplate {
                parent: PathBuf::from("C:\\dir"),
                template: null_template(),
            },
        }
    }

    /// テンプレートからの作成（#884）が失敗しても、作りかけを消せずに残した（ジョブが実績へ
    /// 載せた）なら記録を積む。実績が無い失敗は従来どおり積まない（PR#2694 レビュー P2 の再指摘）。
    #[test]
    fn failed_template_create_is_recorded_only_when_it_left_a_file_behind() {
        let left = TransferUndoInfo {
            items: vec![(PathBuf::from("C:\\dir"), PathBuf::from("C:\\dir\\new.txt"))],
            ..create_dirs_undo_info(&[])
        };
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Forward(from_template_record()));
        s.apply_completion(id, false, Some(left.clone()), vec![]);
        assert_eq!(s.undo_stack.len(), 1, "残した生成物は取り消せるよう積む");
        assert!(s.redo_stack.is_empty());

        let mut s = UndoState::default();
        let id = JobId::from_raw(2);
        s.pending
            .insert(id, JobHistoryContext::Forward(from_template_record()));
        s.apply_completion(id, false, None, vec![]);
        assert!(s.undo_stack.is_empty(), "何も残していない失敗は積まない");

        // やり直しが残した場合も、記録を Undo 側へ移す（Redo 側へ戻すと残った生成物が漏れる）。
        let mut s = UndoState::default();
        let id = JobId::from_raw(3);
        s.pending
            .insert(id, JobHistoryContext::Redo(from_template_record().into()));
        s.apply_completion(id, false, Some(left), vec![]);
        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.redo_stack.is_empty());
    }

    // ─── 一括フォルダー作成（#1365）─────────────────────────────────────────

    fn create_dirs_record(fs: Arc<dyn FileSystem>, roots: &[&str]) -> OperationRecord {
        OperationRecord::CreateDirs {
            fs,
            parent: PathBuf::from("C:\\dir"),
            entries: vec![vec!["a".to_string(), "x".to_string()]],
            created_roots: roots.iter().map(PathBuf::from).collect(),
            entry_roots: vec![roots.first().map(PathBuf::from)],
        }
    }

    fn entry_key(segments: &[&str]) -> PathBuf {
        let segments: Vec<String> = segments.iter().map(|s| s.to_string()).collect();
        crate::application::job_manager::create_dirs_entry_key(Path::new("C:\\dir"), &segments)
    }

    fn create_dirs_undo_info(roots: &[&str]) -> TransferUndoInfo {
        TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            // 先頭の根は項目 `a\x` に属し、残りは根自身をキーにする（`(項目のキー, 根)`）。
            items: roots
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    let key = if i == 0 {
                        entry_key(&["a", "x"])
                    } else {
                        PathBuf::from(r)
                    };
                    (key, PathBuf::from(r))
                })
                .collect(),
            clean: true,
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
        }
    }

    fn pending_create_dirs() -> JobHistoryContext {
        JobHistoryContext::ForwardCreateDirs(PendingCreateDirs {
            fs: local_with(vec![]),
            parent: PathBuf::from("C:\\dir"),
            entries: vec![vec!["a".to_string(), "x".to_string()]],
        })
    }

    /// Undo が確かめるのは**根だけ**（既存だった中間・葉は消さないので見ない）。Redo は
    /// 作り直す先の親が在ることだけを要する。
    #[test]
    fn create_dirs_record_undo_trashes_created_roots_only() {
        let roots = ["C:\\dir\\a\\x", "C:\\dir\\b"];
        let rec = create_dirs_record(local_with(vec![]), &roots);
        let (_, undo) = target_paths(&rec, HistoryDirection::Undo).expect("対象あり");
        assert_eq!(
            undo,
            roots.iter().map(PathBuf::from).collect::<Vec<_>>(),
            "Undo の対象は created_roots だけ"
        );
        let (_, redo) = target_paths(&rec, HistoryDirection::Redo).expect("対象あり");
        assert_eq!(redo, vec![PathBuf::from("C:\\dir")], "Redo の対象は親");

        assert!(targets_present(
            &create_dirs_record(local_with(roots.to_vec()), &roots),
            HistoryDirection::Undo
        ));
        assert!(!targets_present(
            &create_dirs_record(local_with(vec![roots[0]]), &roots),
            HistoryDirection::Undo
        ));
        assert!(targets_present(
            &create_dirs_record(local_with(vec!["C:\\dir"]), &roots),
            HistoryDirection::Redo
        ));
    }

    /// 可逆条件は `Duplicate` と同じ（ごみ箱送りなのでローカル FS 限定・実績が空なら不可）。
    #[test]
    fn create_dirs_is_undoable_only_on_a_shell_actionable_fs_with_roots() {
        assert!(create_dirs_record(local_with(vec![]), &["C:\\dir\\b"]).is_undoable());
        assert!(
            !create_dirs_record(Arc::new(MockFileSystem::new(vec![])), &["C:\\dir\\b"])
                .is_undoable()
        );
        assert!(!create_dirs_record(local_with(vec![]), &[]).is_undoable());
    }

    /// 前向きの記録は**失敗でも**実績（新規に作った根）があれば積む。成功時のみにすると、
    /// 一部の項目が失敗した一括作成が履歴に載らず、次の Undo が 1 つ前の操作を取り消す。
    /// 実績が空なら積まない（空のレコードは `Z` を 1 段無駄に消費する）。
    #[test]
    fn create_dirs_forward_is_recorded_even_on_partial_failure() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(1);
        s.pending.insert(id, pending_create_dirs());
        s.apply_completion(
            id,
            false,
            Some(create_dirs_undo_info(&["C:\\dir\\a\\x"])),
            vec![],
        );
        assert_eq!(s.undo_stack.len(), 1, "失敗でも根があれば積む");
        assert!(s.redo_stack.is_empty(), "前向きの操作で redo は無効化する");
        match &s.undo_stack[0].record {
            OperationRecord::CreateDirs { created_roots, .. } => {
                assert_eq!(created_roots, &vec![PathBuf::from("C:\\dir\\a\\x")]);
            }
            _ => panic!("CreateDirs であること"),
        }

        // 実績が空（全項目失敗・全部既存）なら積まず、redo も触らない。
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(2);
        s.pending.insert(id, pending_create_dirs());
        s.apply_completion(id, false, Some(create_dirs_undo_info(&[])), vec![]);
        assert!(s.undo_stack.is_empty());
        assert_eq!(s.redo_stack.len(), 1);
        let id = JobId::from_raw(3);
        s.pending.insert(id, pending_create_dirs());
        s.apply_completion(id, true, None, vec![]);
        assert!(s.undo_stack.is_empty(), "実績が無ければ成功でも積まない");
    }

    /// 一括作成のやり直しは根を**今回の実績**から作り直す（#1365）。Undo の後に利用者が `a` を
    /// 作っていると、`a\x` のやり直しで新しく作るのは `a\x` だけ。古い根 `a` のまま Undo
    /// 側へ積むと、次の Undo が利用者のフォルダー `a` ごとごみ箱へ送る。
    #[test]
    fn create_dirs_redo_rebuilds_roots_from_the_redo_result() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending.insert(
            id,
            JobHistoryContext::Redo(create_dirs_record(local_with(vec![]), &["C:\\dir\\a"]).into()),
        );
        s.apply_completion(
            id,
            true,
            Some(create_dirs_undo_info(&["C:\\dir\\a\\x"])),
            vec![],
        );
        match &s.undo_stack.last().expect("Undo 側へ積む").record {
            OperationRecord::CreateDirs { created_roots, .. } => {
                assert_eq!(created_roots, &vec![PathBuf::from("C:\\dir\\a\\x")]);
            }
            _ => panic!("CreateDirs であること"),
        }
    }

    /// やり直しが一部の項目で失敗しても、作れた根があれば Undo 側へ積む（#1365）。Redo 側へ
    /// 戻すと、作ったフォルダーがどの記録にも載らず取り消せなくなる。何も作れなかった失敗は
    /// 従来どおり Redo 側へ戻す。
    #[test]
    fn a_partially_failed_create_dirs_redo_moves_to_the_undo_side() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        let record = create_dirs_record(local_with(vec![]), &["C:\\dir\\a"]);
        s.pending
            .insert(id, JobHistoryContext::Redo(record.clone().into()));
        s.apply_completion(
            id,
            false,
            Some(create_dirs_undo_info(&["C:\\dir\\a"])),
            vec![],
        );
        assert_eq!(s.undo_stack.len(), 1, "作れた根があれば Undo 側");
        assert!(s.redo_stack.is_empty());

        let mut s = UndoState::default();
        let id = JobId::from_raw(2);
        s.pending.insert(id, JobHistoryContext::Redo(record.into()));
        s.apply_completion(id, false, None, vec![]);
        assert!(s.undo_stack.is_empty());
        assert_eq!(s.redo_stack.len(), 1, "何も作れなければ Redo 側へ戻す");
    }

    // ─── 複製（#1427）───────────────────────────────────────────────────────

    /// `(複製元, 生成する名前)` から投入項目を組む。複製先は複製元の親フォルダー（このテスト
    /// 群はすべて同じ親を持つ通常ビューの形なので、ここから導いてよい）。
    fn dup_item(source: &str, new_name: &str) -> crate::application::job_manager::DuplicateItem {
        let source = PathBuf::from(source);
        let dest_dir = crate::domain::virtual_path::VirtualPath::from_physical(
            source.parent().unwrap().to_path_buf(),
        );
        crate::application::job_manager::DuplicateItem {
            display_name: source.file_name().unwrap().to_string_lossy().into_owned(),
            source,
            new_name: new_name.to_string(),
            dest_dir,
        }
    }

    /// #1427: 記録するのは**実際に作れた分だけ**。
    ///
    /// 複数選択の複製は 1 件ずつ独立に成否が決まる。投入した一覧をそのまま積むと、失敗した
    /// 項目の生成物を Undo が消しに行き、`Z` が「対象がありません」で 1 段だけ進む。
    #[test]
    fn duplicate_record_keeps_only_the_items_that_were_created() {
        let pending = PendingDuplicate {
            fs: local_with(vec![]),
            items: vec![
                dup_item("C:\\dir\\a.txt", "a~1.txt"),
                dup_item("C:\\dir\\b.txt", "b~1.txt"),
            ],
        };
        // 実績は b だけ（a は異常名などで作れなかった）。
        let undo_info = TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: vec![(
                PathBuf::from("C:\\dir\\b.txt"),
                PathBuf::from("C:\\dir/b~1.txt"),
            )],
            clean: false,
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
        };
        let record =
            build_duplicate_record(pending, Some(undo_info)).expect("実績があれば記録する");
        match record {
            OperationRecord::Duplicate { items, .. } => {
                assert_eq!(items.len(), 1, "作れた分だけを記録すること");
                assert_eq!(items[0].item.new_name, "b~1.txt");
                assert_eq!(
                    items[0].created.to_string_lossy(),
                    "C:\\dir/b~1.txt",
                    "生成物はジョブの報告をそのまま持つこと"
                );
            }
            other => panic!("Duplicate であること: {:?}", other.is_undoable()),
        }
    }

    /// #1427: 1 件も作れていなければ記録しない。空のレコードを積むと `Z` が
    /// 「取り消せません」で 1 段消費し、その手前の操作へ届かなくなる。
    #[test]
    fn duplicate_record_is_absent_when_nothing_was_created() {
        let pending = PendingDuplicate {
            fs: local_with(vec![]),
            items: vec![dup_item("C:\\dir\\a.txt", "a~1.txt")],
        };
        assert!(build_duplicate_record(pending, None).is_none());
    }

    /// #1427: 可逆条件は `Create` と同じ（生成物のごみ箱送りなのでローカル FS 限定）。
    #[test]
    fn duplicate_is_undoable_only_on_a_shell_actionable_fs() {
        let items = vec![DuplicateRecordItem {
            item: dup_item("C:\\dir\\a.txt", "a~1.txt"),
            created: PathBuf::from("C:\\dir\\a~1.txt"),
        }];
        let local = OperationRecord::Duplicate {
            fs: local_with(vec![]),
            items: items.clone(),
        };
        assert!(local.is_undoable());
        // クラウド（ごみ箱能力なし）は Undo の削除が恒久削除になるため不可。
        let cloud = OperationRecord::Duplicate {
            fs: Arc::new(MockFileSystem::new(vec![])),
            items,
        };
        assert!(!cloud.is_undoable());
        // 実績が空なら消す対象が無い。
        let empty = OperationRecord::Duplicate {
            fs: local_with(vec![]),
            items: vec![],
        };
        assert!(!empty.is_undoable());
    }

    /// #1427: Undo は生成物、Redo は複製元の存在を要する。**全件**を見ること——片方だけ
    /// 数えると、外部で消された生成物を消しにいく／消えた複製元を作り直そうとして失敗する。
    #[test]
    fn undo_duplicate_checks_created_redo_checks_sources() {
        let items = vec![
            DuplicateRecordItem {
                item: dup_item("C:\\dir\\a.txt", "a~1.txt"),
                created: PathBuf::from("C:\\dir\\a~1.txt"),
            },
            DuplicateRecordItem {
                item: dup_item("C:\\dir\\b.txt", "b~1.txt"),
                created: PathBuf::from("C:\\dir\\b~1.txt"),
            },
        ];
        let rec = |fs| OperationRecord::Duplicate {
            fs,
            items: items.clone(),
        };
        let created = vec!["C:\\dir\\a~1.txt", "C:\\dir\\b~1.txt"];
        let sources = vec!["C:\\dir\\a.txt", "C:\\dir\\b.txt"];
        assert!(targets_present(
            &rec(local_with(created.clone())),
            HistoryDirection::Undo
        ));
        assert!(targets_present(
            &rec(local_with(sources.clone())),
            HistoryDirection::Redo
        ));
        // 片方だけ在る状態では成立しない。
        assert!(!targets_present(
            &rec(local_with(vec![created[0]])),
            HistoryDirection::Undo
        ));
        assert!(!targets_present(
            &rec(local_with(vec![sources[0]])),
            HistoryDirection::Redo
        ));
    }

    /// #2261: 複製の Redo は**項目ごとの** `dest_dir` を保って再投入すること。バッチの
    /// `dest_dir` を 1 つだけ持ち回っていた頃の形へ戻す変異では、2 件目が 1 件目の宛先へ
    /// 再投入されて赤になる。
    #[test]
    fn redo_of_duplicate_resubmits_each_items_dest_dir() {
        let (mut state, _cfg) = make_window_state();
        let window = HWND(std::ptr::null_mut());
        state.services.job_manager = Some(JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let fs =
            Arc::new(MockFileSystem::new(vec!["C:\\a\\x.txt", "C:\\b\\y.txt"]).shell_actionable());
        state.ui.undo.redo_stack.push(
            OperationRecord::Duplicate {
                fs: fs.clone(),
                items: vec![
                    DuplicateRecordItem {
                        item: dup_item("C:\\a\\x.txt", "x~1.txt"),
                        created: PathBuf::from("C:\\a\\x~1.txt"),
                    },
                    DuplicateRecordItem {
                        item: dup_item("C:\\b\\y.txt", "y~1.txt"),
                        created: PathBuf::from("C:\\b\\y~1.txt"),
                    },
                ],
            }
            .into(),
        );

        UndoController::perform_redo(&mut state, window);

        crate::tests::wait::until(
            || {
                fs.get_calls()
                    .iter()
                    .filter(|c| {
                        matches!(
                            c,
                            crate::tests::mocks::file_system_mock::CallLog::DuplicateItem(..)
                        )
                    })
                    .count()
                    >= 2
            },
            "複製の Redo による再作成ジョブ（2 件）",
        );
        let calls: Vec<(PathBuf, PathBuf, String)> = fs
            .get_calls()
            .into_iter()
            .filter_map(|c| match c {
                crate::tests::mocks::file_system_mock::CallLog::DuplicateItem(src, dest, name) => {
                    Some((src, dest, name))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            calls,
            vec![
                (
                    PathBuf::from("C:\\a\\x.txt"),
                    PathBuf::from("C:\\a"),
                    "x~1.txt".to_string()
                ),
                (
                    PathBuf::from("C:\\b\\y.txt"),
                    PathBuf::from("C:\\b"),
                    "y~1.txt".to_string()
                ),
            ],
            "各項目が自分の dest_dir へ再投入されること"
        );
    }

    fn dup_record_item(source: &str, new_name: &str, created: &str) -> DuplicateRecordItem {
        DuplicateRecordItem {
            item: dup_item(source, new_name),
            created: PathBuf::from(created),
        }
    }

    /// `a.txt → a~1.txt` と `b.txt → b~1.txt` の 2 件を複製した記録。
    fn two_dup_items() -> Vec<DuplicateRecordItem> {
        vec![
            dup_record_item("C:\\dir\\a.txt", "a~1.txt", "C:\\dir\\a~1.txt"),
            dup_record_item("C:\\dir\\b.txt", "b~1.txt", "C:\\dir\\b~1.txt"),
        ]
    }

    fn dup_undo_info(pairs: &[(&str, &str)]) -> TransferUndoInfo {
        link_undo_info(pairs.to_vec(), false, false)
    }

    fn dup_created(record: &OperationRecord) -> Vec<(String, PathBuf)> {
        match record {
            OperationRecord::Duplicate { items, .. } => items
                .iter()
                .map(|i| (i.item.new_name.clone(), i.created.clone()))
                .collect(),
            other => panic!("Duplicate であること: {:?}", other.is_undoable()),
        }
    }

    /// 項目の生成物（計画上）へ写すタグの変更。
    fn copied_to(item: &DuplicateRecordItem, created: &str, tag: &str) -> TagKeyChange {
        TagKeyChange::Copied {
            to: duplicate_top_key(item, Path::new(created)).expect("ローカルはキーを組める"),
            tags: vec![crate::domain::tag::TagId::new(tag)],
        }
    }

    /// #2487: 複製のやり直しは記録を**今回の実績**で作り直す。ローカルの複製は一時名からの改名に
    /// 失敗すると一時名のまま完成品を返すので、記録の `created` のまま Undo 側へ積むと、次の
    /// Undo がその名前を後から使った別の項目を消しに行く。実績が無ければ元の記録を保つ。
    ///
    /// 一時名が返るのは改名が失敗した `Err` のときだけ（`duplicate_item`）なので、完了は失敗で
    /// 届く。全件が実績にあれば記録は丸ごと Undo 側へ移る（`split_duplicate` の `Whole`）。
    #[test]
    fn duplicate_redo_rebuilds_created_from_the_redo_result() {
        let record = OperationRecord::Duplicate {
            fs: local_with(vec![]),
            items: two_dup_items(),
        };
        let info = dup_undo_info(&[
            ("C:\\dir\\a.txt", "C:\\dir\\a~1.txt.nfdup-1-2"),
            ("C:\\dir\\b.txt", "C:\\dir\\b~1.txt"),
        ]);
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Redo(record.clone().into()));
        s.apply_completion(id, false, Some(info), vec![]);
        assert_eq!(s.undo_stack.len(), 1, "全件が実績にあれば 1 レコードのまま");
        assert!(s.redo_stack.is_empty(), "Redo 側に何も残さない");
        assert_eq!(
            dup_created(&s.undo_stack[0].record),
            vec![
                (
                    "a~1.txt".to_string(),
                    PathBuf::from("C:\\dir\\a~1.txt.nfdup-1-2")
                ),
                ("b~1.txt".to_string(), PathBuf::from("C:\\dir\\b~1.txt")),
            ],
            "生成物は実績のパスで、Redo の投入名は記録のまま"
        );

        // 実績が無い（通知を載せない経路）なら元の記録を保つ。
        assert_eq!(
            dup_created(&rebuild_redo_record(record.clone(), None)),
            dup_created(&record)
        );
    }

    /// #2487: やり直しが一部で失敗したら、作り直せた分を Undo 側へ、残りを Redo 側へ分ける。
    /// 記録の全体を Redo 側へ戻すと、作り直した項目はどの記録にも載らず取り消せない。何も
    /// 作れなかった失敗は従来どおり全体を Redo 側へ戻す。
    #[test]
    fn a_partially_failed_duplicate_redo_splits_done_and_rest() {
        let record = OperationRecord::Duplicate {
            fs: local_with(vec![]),
            items: two_dup_items(),
        };
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Redo(record.clone().into()));
        // b は利用者が同名を作っていて `AlreadyExists`。a だけ作り直せた。
        s.apply_completion(
            id,
            false,
            Some(dup_undo_info(&[("C:\\dir\\a.txt", "C:\\dir\\a~1.txt")])),
            vec![],
        );
        assert_eq!(s.undo_stack.len(), 1, "作り直せた分は Undo 側");
        assert_eq!(
            dup_created(&s.undo_stack[0].record),
            vec![("a~1.txt".to_string(), PathBuf::from("C:\\dir\\a~1.txt"))]
        );
        assert_eq!(s.redo_stack.len(), 1, "作れなかった分は Redo 側に残す");
        assert_eq!(
            dup_created(&s.redo_stack[0].record),
            vec![("b~1.txt".to_string(), PathBuf::from("C:\\dir\\b~1.txt"))]
        );

        let mut s = UndoState::default();
        let id = JobId::from_raw(2);
        s.pending.insert(id, JobHistoryContext::Redo(record.into()));
        s.apply_completion(id, false, Some(dup_undo_info(&[])), vec![]);
        assert!(s.undo_stack.is_empty());
        assert_eq!(
            dup_created(&s.redo_stack[0].record).len(),
            2,
            "何も作れなければ記録の全体を Redo 側へ戻す"
        );
    }

    /// 1 つの複製元から作った連番（#2677）。
    fn series_dup_items() -> Vec<DuplicateRecordItem> {
        vec![
            dup_record_item("C:\\dir\\a.txt", "a~1.txt", "C:\\dir\\a~1.txt"),
            dup_record_item("C:\\dir\\a.txt", "a~2.txt", "C:\\dir\\a~2.txt"),
            dup_record_item("C:\\dir\\a.txt", "a~3.txt", "C:\\dir\\a~3.txt"),
        ]
    }

    /// #2677: 同じ複製元から作った連番は、実績と**出現順に**対にする。`source` の `find` で最初の
    /// 1 件を引くと、3 件とも 1 個目の生成物に結び付き、`Z` が同じものを 3 回消しに行く。
    /// 連番は失敗した時点で残りを作らない（`DuplicateJob`）ので、実績は先頭からの連続になる。
    #[test]
    fn duplicate_record_pairs_copies_of_one_source_in_order() {
        let pending = PendingDuplicate {
            fs: local_with(vec![]),
            items: vec![
                dup_item("C:\\dir\\a.txt", "a~1.txt"),
                dup_item("C:\\dir\\a.txt", "a~2.txt"),
                dup_item("C:\\dir\\a.txt", "a~3.txt"),
            ],
        };
        let info = dup_undo_info(&[
            ("C:\\dir\\a.txt", "C:\\dir\\a~1.txt"),
            ("C:\\dir\\a.txt", "C:\\dir\\a~2.txt"),
        ]);
        let record = build_duplicate_record(pending, Some(info)).expect("実績があれば記録する");
        assert_eq!(
            dup_created(&record),
            vec![
                ("a~1.txt".to_string(), PathBuf::from("C:\\dir\\a~1.txt")),
                ("a~2.txt".to_string(), PathBuf::from("C:\\dir\\a~2.txt")),
            ],
            "作れた 2 個を、それぞれの名前と生成物の組で記録すること"
        );
    }

    /// #2677: 連番のやり直しが途中で失敗したら、作り直せた先頭側を Undo 側へ、残りを Redo 側へ
    /// 分ける。済みの判定を `source` の有無で行うと、1 個でも作れれば 3 個とも「済み」になり、
    /// 作れなかった `a~3` がどの記録からも消える。
    #[test]
    fn a_partially_failed_series_redo_splits_by_occurrence() {
        let record = OperationRecord::Duplicate {
            fs: local_with(vec![]),
            items: series_dup_items(),
        };
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Redo(record.clone().into()));
        s.apply_completion(
            id,
            false,
            Some(dup_undo_info(&[
                ("C:\\dir\\a.txt", "C:\\dir\\a~1.txt"),
                ("C:\\dir\\a.txt", "C:\\dir\\a~2.txt"),
            ])),
            vec![],
        );
        assert_eq!(
            dup_created(&s.undo_stack[0].record),
            vec![
                ("a~1.txt".to_string(), PathBuf::from("C:\\dir\\a~1.txt")),
                ("a~2.txt".to_string(), PathBuf::from("C:\\dir\\a~2.txt")),
            ]
        );
        assert_eq!(
            dup_created(&s.redo_stack[0].record),
            vec![("a~3.txt".to_string(), PathBuf::from("C:\\dir\\a~3.txt"))]
        );
    }

    /// #2677: 連番のやり直しで 2 個目だけ一時名に着地したら、付け替えるのは 2 個目のキーだけ。
    /// `source` の `find` だと全項目が 1 個目の実績（記録どおり）を見て、付け替えが起きない。
    #[test]
    fn series_redo_landing_tops_follow_each_copy() {
        let items = series_dup_items();
        let info = dup_undo_info(&[
            ("C:\\dir\\a.txt", "C:\\dir\\a~1.txt"),
            ("C:\\dir\\a.txt", "C:\\dir\\a~2.txt.nfdup-1-2"),
            ("C:\\dir\\a.txt", "C:\\dir\\a~3.txt"),
        ]);
        let tops = duplicate_landing_tops(&items, &info);
        assert_eq!(tops.len(), 1, "着地が違うのは 2 個目だけ: {tops:?}");
        assert_eq!(
            tops[0].0,
            duplicate_top_key(&items[1], Path::new("C:\\dir\\a~2.txt")).unwrap()
        );
        assert_eq!(
            tops[0].1,
            duplicate_top_key(&items[1], Path::new("C:\\dir\\a~2.txt.nfdup-1-2")).unwrap()
        );
    }

    /// #2487: 部分失敗の分割はタグの写しも項目ごとに振り分ける。全部を作り直せた側へ寄せると、
    /// 作れなかった項目の宛先——**利用者が作った同名項目**——にタグが付く。
    #[test]
    fn partial_duplicate_redo_splits_tag_changes_by_item() {
        let items = two_dup_items();
        let a = copied_to(&items[0], "C:\\dir\\a~1.txt", "red");
        let b = copied_to(&items[1], "C:\\dir\\b~1.txt", "blue");
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Duplicate {
                fs: local_with(vec![]),
                items,
            },
            tag_changes: vec![a.clone(), b.clone()],
            tag_spans: None,
        };
        let info = dup_undo_info(&[("C:\\dir\\a.txt", "C:\\dir\\a~1.txt")]);
        match split_history_outcome(&entry, false, false, Some(&info)) {
            HistoryOutcome::Partial { done, rest } => {
                assert_eq!(done.tag_changes, vec![a], "作り直せた a の写しだけ");
                assert_eq!(rest.tag_changes, vec![b], "b の写しは Redo 側に残す");
            }
            _ => panic!("Partial であること"),
        }
    }

    /// 生成物をごみ箱へ送る Undo の削除ジョブの実績。`deleted` は消えたと確かに言える項目。
    fn trash_undo_info(deleted: &[&str]) -> TransferUndoInfo {
        TransferUndoInfo {
            deleted_paths: deleted.iter().map(PathBuf::from).collect(),
            changed_any: !deleted.is_empty(),
            ..dup_undo_info(&[])
        }
    }

    /// #2492: 複製の Undo が一部で失敗したら（使用中のロック等）、ごみ箱へ送れた分を Redo 側へ、
    /// 残りを Undo 側へ分ける。全体を Undo 側へ戻すと、次の `Z` の投入前チェックが送り済みの
    /// 項目で成り立たず記録ごと破棄される。何も送れなければ全体を Undo 側へ、全部送れたら
    /// 全体を Redo 側へ。
    #[test]
    fn a_partially_failed_duplicate_undo_splits_trashed_and_rest() {
        let record = OperationRecord::Duplicate {
            fs: local_with(vec![]),
            items: two_dup_items(),
        };
        let undo_once = |deleted: &[&str]| {
            let mut s = UndoState::default();
            let id = JobId::from_raw(1);
            s.pending
                .insert(id, JobHistoryContext::Undo(record.clone().into()));
            s.apply_completion(id, false, Some(trash_undo_info(deleted)), vec![]);
            s
        };

        // b~1 はロックされていて残った。
        let s = undo_once(&["C:\\dir\\a~1.txt"]);
        assert_eq!(s.redo_stack.len(), 1, "送れた分は Redo 側");
        assert_eq!(
            dup_created(&s.redo_stack[0].record),
            vec![("a~1.txt".to_string(), PathBuf::from("C:\\dir\\a~1.txt"))]
        );
        assert_eq!(s.undo_stack.len(), 1, "残った分は Undo 側");
        assert_eq!(
            dup_created(&s.undo_stack[0].record),
            vec![("b~1.txt".to_string(), PathBuf::from("C:\\dir\\b~1.txt"))]
        );

        let s = undo_once(&[]);
        assert!(s.redo_stack.is_empty());
        assert_eq!(
            dup_created(&s.undo_stack[0].record).len(),
            2,
            "何も送れなければ記録の全体を Undo 側へ戻す"
        );

        let s = undo_once(&["C:\\dir\\a~1.txt", "C:\\dir\\b~1.txt"]);
        assert!(s.undo_stack.is_empty());
        assert_eq!(
            dup_created(&s.redo_stack[0].record).len(),
            2,
            "全部送れていれば（キャンセルが最後の後に立った等）全体を Redo 側へ"
        );
    }

    /// #2492: Undo の分割もタグの写しを項目ごとに振り分ける。`done`（送れた a）の写しだけを
    /// 打ち消し、残った b の写しは b に付いたまま Undo 側の記録に残す。
    #[test]
    fn partial_duplicate_undo_splits_tag_changes_by_item() {
        let items = two_dup_items();
        let a = copied_to(&items[0], "C:\\dir\\a~1.txt", "red");
        let b = copied_to(&items[1], "C:\\dir\\b~1.txt", "blue");
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Duplicate {
                fs: local_with(vec![]),
                items,
            },
            tag_changes: vec![a.clone(), b.clone()],
            tag_spans: None,
        };
        let info = trash_undo_info(&["C:\\dir\\a~1.txt"]);
        match split_history_outcome(&entry, true, false, Some(&info)) {
            HistoryOutcome::Partial { done, rest } => {
                assert_eq!(done.tag_changes, vec![a], "送れた a の写しだけ打ち消す");
                assert_eq!(rest.tag_changes, vec![b], "b の写しは Undo 側に残す");
            }
            _ => panic!("Partial であること"),
        }
    }

    /// #2492: 分けた後の次の `Z` は**残った生成物だけ**を対象にする。修正前は記録の全体が
    /// Undo 側に残り、送り済みの a~1 が無いことで `targets_present` が偽になって記録ごと
    /// 破棄されていた。
    #[test]
    fn after_a_partial_duplicate_undo_the_next_undo_targets_only_the_rest() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending.insert(
            id,
            JobHistoryContext::Undo(
                OperationRecord::Duplicate {
                    // a~1 はごみ箱へ送られ、b~1 だけが残っている。
                    fs: local_with(vec!["C:\\dir\\b~1.txt"]),
                    items: two_dup_items(),
                }
                .into(),
            ),
        );
        s.apply_completion(
            id,
            false,
            Some(trash_undo_info(&["C:\\dir\\a~1.txt"])),
            vec![],
        );
        let rest = &s.undo_stack.last().expect("残りは Undo 側").record;
        let (_, targets) = target_paths(rest, HistoryDirection::Undo).expect("対象あり");
        assert_eq!(targets, vec![PathBuf::from("C:\\dir\\b~1.txt")]);
        assert!(
            targets_present(rest, HistoryDirection::Undo),
            "次の Z は残った b~1 を取り消せる"
        );
    }

    /// #2492: 一括作成の Undo の部分失敗は、送れた根と残った根で分け、投入した項目も根の配下で
    /// 振り分ける。
    #[test]
    fn a_partially_failed_create_dirs_undo_splits_roots_and_entries() {
        let entry: HistoryEntry = OperationRecord::CreateDirs {
            fs: local_with(vec![]),
            parent: PathBuf::from("C:\\dir"),
            entries: vec![
                vec!["a".to_string(), "x".to_string()],
                vec!["b".to_string()],
            ],
            created_roots: vec![PathBuf::from("C:\\dir\\a"), PathBuf::from("C:\\dir\\b")],
            entry_roots: vec![
                Some(PathBuf::from("C:\\dir\\a")),
                Some(PathBuf::from("C:\\dir\\b")),
            ],
        }
        .into();
        let parts = |o: &HistoryEntry| match &o.record {
            OperationRecord::CreateDirs {
                entries,
                created_roots,
                ..
            } => (entries.clone(), created_roots.clone()),
            _ => panic!("CreateDirs であること"),
        };
        let info = trash_undo_info(&["C:\\dir\\a"]);
        match split_history_outcome(&entry, true, false, Some(&info)) {
            HistoryOutcome::Partial { done, rest } => {
                assert_eq!(
                    parts(&done),
                    (
                        vec![vec!["a".to_string(), "x".to_string()]],
                        vec![PathBuf::from("C:\\dir\\a")]
                    ),
                    "送れた根 a と、その配下の項目 a\\x は Redo 側"
                );
                assert_eq!(
                    parts(&rest),
                    (
                        vec![vec!["b".to_string()]],
                        vec![PathBuf::from("C:\\dir\\b")]
                    ),
                    "残った根 b は Undo 側"
                );
            }
            _ => panic!("Partial であること"),
        }
        assert!(matches!(
            split_history_outcome(&entry, true, false, Some(&trash_undo_info(&[]))),
            HistoryOutcome::Unchanged
        ));
        assert!(matches!(
            split_history_outcome(
                &entry,
                true,
                false,
                Some(&trash_undo_info(&["C:\\dir\\a", "C:\\dir\\b"]))
            ),
            HistoryOutcome::Whole
        ));
    }

    /// #2492: ショートカットの Undo の部分失敗は、送れた `.lnk` と残った `.lnk` で分ける。
    #[test]
    fn a_partially_failed_shortcut_undo_splits_lnks() {
        let items = vec![
            (
                PathBuf::from("C:\\t\\a.txt"),
                PathBuf::from("C:\\dir\\a.txt.lnk"),
            ),
            (
                PathBuf::from("C:\\t\\b.txt"),
                PathBuf::from("C:\\dir\\b.txt.lnk"),
            ),
        ];
        let entry: HistoryEntry = OperationRecord::Shortcut {
            fs: local_with(vec![]),
            items: items.clone(),
        }
        .into();
        let lnks = |o: &HistoryEntry| match &o.record {
            OperationRecord::Shortcut { items, .. } => items.clone(),
            _ => panic!("Shortcut であること"),
        };
        let info = trash_undo_info(&["C:\\dir\\a.txt.lnk"]);
        match split_history_outcome(&entry, true, false, Some(&info)) {
            HistoryOutcome::Partial { done, rest } => {
                assert_eq!(lnks(&done), vec![items[0].clone()], "送れた a は Redo 側");
                assert_eq!(lnks(&rest), vec![items[1].clone()], "残った b は Undo 側");
            }
            _ => panic!("Partial であること"),
        }
        assert!(matches!(
            split_history_outcome(&entry, true, false, Some(&trash_undo_info(&[]))),
            HistoryOutcome::Unchanged
        ));
        assert!(matches!(
            split_history_outcome(
                &entry,
                true,
                false,
                Some(&trash_undo_info(&[
                    "C:\\dir\\a.txt.lnk",
                    "C:\\dir\\b.txt.lnk"
                ]))
            ),
            HistoryOutcome::Whole
        ));
    }

    /// #2492: 一括作成の Undo の部分失敗を完了処理に通すと、送れた根は Redo 側、残った根は
    /// Undo 側に積まれる。作成ジョブは根を大文字小文字無視で畳むので、`A | a\b | C` の
    /// `a\b` は根 `A` の配下——`Path::starts_with` で引くと `a\b` が残り側へ落ち、`A` の
    /// やり直しがごみ箱へ送った `A\b` を作り直さない。分けた後の次の `Z` は残った `C` だけを見る。
    #[test]
    fn partial_create_dirs_undo_keeps_case_folded_entries_with_their_root() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending.insert(
            id,
            JobHistoryContext::Undo(
                OperationRecord::CreateDirs {
                    // A はごみ箱へ送られ、C だけが残っている。
                    fs: local_with(vec!["C:\\dir\\C"]),
                    parent: PathBuf::from("C:\\dir"),
                    entries: vec![
                        vec!["A".to_string()],
                        vec!["a".to_string(), "b".to_string()],
                        vec!["C".to_string()],
                    ],
                    created_roots: vec![PathBuf::from("C:\\dir\\A"), PathBuf::from("C:\\dir\\C")],
                    entry_roots: vec![
                        Some(PathBuf::from("C:\\dir\\A")),
                        Some(PathBuf::from("C:\\dir\\A")),
                        Some(PathBuf::from("C:\\dir\\C")),
                    ],
                }
                .into(),
            ),
        );
        s.apply_completion(id, false, Some(trash_undo_info(&["C:\\dir\\A"])), vec![]);
        let parts = |r: &OperationRecord| match r {
            OperationRecord::CreateDirs {
                entries,
                created_roots,
                ..
            } => (entries.clone(), created_roots.clone()),
            _ => panic!("CreateDirs であること"),
        };
        assert_eq!(s.redo_stack.len(), 1);
        assert_eq!(
            parts(&s.redo_stack[0].record),
            (
                vec![
                    vec!["A".to_string()],
                    vec!["a".to_string(), "b".to_string()]
                ],
                vec![PathBuf::from("C:\\dir\\A")]
            ),
            "a\\b は A と一緒にやり直す"
        );
        assert_eq!(s.undo_stack.len(), 1);
        let rest = &s.undo_stack[0].record;
        assert_eq!(
            parts(rest),
            (
                vec![vec!["C".to_string()]],
                vec![PathBuf::from("C:\\dir\\C")]
            )
        );
        assert!(
            targets_present(rest, HistoryDirection::Undo),
            "次の Z は残った C を取り消せる"
        );

        // 逆に A が残り C が送れたなら、a\b は A と一緒に Undo 側に残る（配下の判定が大文字
        // 小文字を区別すると a\b が C の側へ流れ、残った A の記録から外れる）。
        let entry: HistoryEntry = OperationRecord::CreateDirs {
            fs: local_with(vec![]),
            parent: PathBuf::from("C:\\dir"),
            entries: vec![
                vec!["A".to_string()],
                vec!["a".to_string(), "b".to_string()],
                vec!["C".to_string()],
            ],
            created_roots: vec![PathBuf::from("C:\\dir\\A"), PathBuf::from("C:\\dir\\C")],
            entry_roots: vec![
                Some(PathBuf::from("C:\\dir\\A")),
                Some(PathBuf::from("C:\\dir\\A")),
                Some(PathBuf::from("C:\\dir\\C")),
            ],
        }
        .into();
        let info = trash_undo_info(&["C:\\dir\\C"]);
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, false, Some(&info))
        else {
            panic!("Partial であること");
        };
        assert_eq!(
            parts(&done.record),
            (
                vec![vec!["C".to_string()]],
                vec![PathBuf::from("C:\\dir\\C")]
            )
        );
        assert_eq!(
            parts(&rest.record),
            (
                vec![
                    vec!["A".to_string()],
                    vec!["a".to_string(), "b".to_string()]
                ],
                vec![PathBuf::from("C:\\dir\\A")]
            ),
            "a\\b は残った A と一緒に Undo 側"
        );
    }

    /// #2492: 根がシェルの作り直し（#2344）で別名（`A (2)`）になっても、項目は入力の綴りでなく
    /// 実際に辿った根で振り分ける。`A\x | B` で B だけ送れたとき、入力から合成した `A\x` は
    /// 残った根 `A (2)` に一致しないので、合成パスで引くと `A\x` が送れた側へ入って残った記録の
    /// 項目が空になる（後で Redo しても何も作れない）。
    #[test]
    fn partial_create_dirs_undo_keeps_entries_with_a_renamed_root() {
        let a2 = PathBuf::from("C:\\dir\\A (2)");
        let b = PathBuf::from("C:\\dir\\B");
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending.insert(
            id,
            JobHistoryContext::Undo(
                OperationRecord::CreateDirs {
                    fs: local_with(vec!["C:\\dir\\A (2)"]),
                    parent: PathBuf::from("C:\\dir"),
                    entries: vec![
                        vec!["A".to_string(), "x".to_string()],
                        vec!["B".to_string()],
                    ],
                    created_roots: vec![a2.clone(), b.clone()],
                    entry_roots: vec![Some(a2.clone()), Some(b.clone())],
                }
                .into(),
            ),
        );
        s.apply_completion(id, false, Some(trash_undo_info(&["C:\\dir\\B"])), vec![]);
        let parts = |r: &OperationRecord| match r {
            OperationRecord::CreateDirs {
                entries,
                created_roots,
                entry_roots,
                ..
            } => (entries.clone(), created_roots.clone(), entry_roots.clone()),
            _ => panic!("CreateDirs であること"),
        };
        assert_eq!(s.redo_stack.len(), 1);
        assert_eq!(
            parts(&s.redo_stack[0].record),
            (
                vec![vec!["B".to_string()]],
                vec![b.clone()],
                vec![Some(b.clone())]
            )
        );
        assert_eq!(s.undo_stack.len(), 1);
        assert_eq!(
            parts(&s.undo_stack[0].record),
            (
                vec![vec!["A".to_string(), "x".to_string()]],
                vec![a2.clone()],
                vec![Some(a2.clone())]
            ),
            "A\\x は残った根 A (2) と一緒に Undo 側に残る"
        );
    }

    /// #2492: `entry_roots` が `entries` と同数でない記録は分けない（契約違反の防御）。
    #[test]
    fn create_dirs_undo_with_mismatched_entry_roots_is_not_split() {
        let entry: HistoryEntry = OperationRecord::CreateDirs {
            fs: local_with(vec![]),
            parent: PathBuf::from("C:\\dir"),
            entries: vec![vec!["A".to_string()], vec!["B".to_string()]],
            created_roots: vec![PathBuf::from("C:\\dir\\A"), PathBuf::from("C:\\dir\\B")],
            entry_roots: vec![Some(PathBuf::from("C:\\dir\\A"))],
        }
        .into();
        assert!(matches!(
            split_history_outcome(&entry, true, false, Some(&trash_undo_info(&["C:\\dir\\A"]))),
            HistoryOutcome::Unchanged
        ));
    }

    /// #2492: 実績 `(項目のキー, 根)` から、`created_roots`（重複除去）と項目ごとの `entry_roots`
    /// （何も作らなかった項目は `None`）を組む。やり直しの作り直しも同じ対応を作る。
    #[test]
    fn create_dirs_record_maps_each_entry_to_its_root() {
        let root_a = PathBuf::from("C:\\dir\\A");
        let root_c2 = PathBuf::from("C:\\dir\\C (2)");
        let entries = vec![
            vec!["A".to_string()],
            vec!["A".to_string(), "b".to_string()],
            vec!["C".to_string()],
            vec!["D".to_string()],
        ];
        let mut info = create_dirs_undo_info(&[]);
        info.items = vec![
            (entry_key(&["A"]), root_a.clone()),
            (entry_key(&["A", "b"]), root_a.clone()),
            (entry_key(&["C"]), root_c2.clone()),
        ];
        let expected_roots = vec![root_a.clone(), root_c2.clone()];
        let expected_entry_roots = vec![
            Some(root_a.clone()),
            Some(root_a.clone()),
            Some(root_c2.clone()),
            None,
        ];
        let facts = |r: &OperationRecord| match r {
            OperationRecord::CreateDirs {
                created_roots,
                entry_roots,
                ..
            } => (created_roots.clone(), entry_roots.clone()),
            _ => panic!("CreateDirs であること"),
        };

        let built = build_create_dirs_record(
            PendingCreateDirs {
                fs: local_with(vec![]),
                parent: PathBuf::from("C:\\dir"),
                entries: entries.clone(),
            },
            Some(info.clone()),
        )
        .expect("根があれば記録する");
        assert_eq!(
            facts(&built),
            (expected_roots.clone(), expected_entry_roots.clone())
        );

        // やり直し: 古い対応（別の根）を実績から作り直す。
        let stale = OperationRecord::CreateDirs {
            fs: local_with(vec![]),
            parent: PathBuf::from("C:\\dir"),
            entries,
            created_roots: vec![PathBuf::from("C:\\dir\\old")],
            entry_roots: vec![None, None, None, None],
        };
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending.insert(id, JobHistoryContext::Redo(stale.into()));
        s.apply_completion(id, true, Some(info), vec![]);
        assert_eq!(
            facts(&s.undo_stack.last().expect("Undo 側へ積む").record),
            (expected_roots, expected_entry_roots)
        );
    }

    /// #2492: ショートカットの Undo の部分失敗を完了処理に通すと、送れた `.lnk` は Redo 側、
    /// 残った `.lnk` は Undo 側に積まれ、次の `Z` は残りだけを見る。
    #[test]
    fn partial_shortcut_undo_stacks_trashed_and_rest() {
        let items = vec![
            (
                PathBuf::from("C:\\t\\a.txt"),
                PathBuf::from("C:\\dir\\a.txt.lnk"),
            ),
            (
                PathBuf::from("C:\\t\\b.txt"),
                PathBuf::from("C:\\dir\\b.txt.lnk"),
            ),
        ];
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending.insert(
            id,
            JobHistoryContext::Undo(
                OperationRecord::Shortcut {
                    fs: local_with(vec!["C:\\dir\\b.txt.lnk"]),
                    items: items.clone(),
                }
                .into(),
            ),
        );
        s.apply_completion(
            id,
            false,
            Some(trash_undo_info(&["C:\\dir\\a.txt.lnk"])),
            vec![],
        );
        let lnks = |r: &OperationRecord| match r {
            OperationRecord::Shortcut { items, .. } => items.clone(),
            _ => panic!("Shortcut であること"),
        };
        assert_eq!(s.redo_stack.len(), 1);
        assert_eq!(lnks(&s.redo_stack[0].record), vec![items[0].clone()]);
        assert_eq!(s.undo_stack.len(), 1);
        let rest = &s.undo_stack[0].record;
        assert_eq!(lnks(rest), vec![items[1].clone()]);
        assert!(targets_present(rest, HistoryDirection::Undo));
    }

    /// #2487: 分割と着地の付け替えが重なる部分失敗——a は一時名に着地し、b は `AlreadyExists` で
    /// 失敗する。振り分けは**計画上の**キーで行い、付け替えはその後。順序を逆にすると a の写しが
    /// Redo 側へ落ち、Redo 側の b は計画上のキー（利用者の同名項目ではなく、次に作り直す宛先）を保つ。
    #[test]
    fn partial_duplicate_redo_with_a_moved_landing_keeps_each_items_tags() {
        let items = two_dup_items();
        let a_planned = copied_to(&items[0], "C:\\dir\\a~1.txt", "red");
        let a_actual = copied_to(&items[0], "C:\\dir\\a~1.txt.nfdup-1-2", "red");
        let b_planned = copied_to(&items[1], "C:\\dir\\b~1.txt", "blue");
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending.insert(
            id,
            JobHistoryContext::Redo(HistoryEntry {
                meta: EntryMeta::default(),
                record: OperationRecord::Duplicate {
                    fs: local_with(vec![]),
                    items,
                },
                tag_changes: vec![a_planned, b_planned.clone()],
                tag_spans: None,
            }),
        );
        s.apply_completion(
            id,
            false,
            Some(dup_undo_info(&[(
                "C:\\dir\\a.txt",
                "C:\\dir\\a~1.txt.nfdup-1-2",
            )])),
            vec![],
        );
        assert_eq!(s.undo_stack.len(), 1);
        assert_eq!(
            s.undo_stack[0].tag_changes,
            vec![a_actual],
            "Undo 側は a の写しを実際の着地のキーで持つ"
        );
        assert_eq!(s.redo_stack.len(), 1);
        assert_eq!(
            s.redo_stack[0].tag_changes,
            vec![b_planned],
            "Redo 側は b の写しだけを計画上のキーで持つ"
        );
    }

    /// #2487: やり直しの着地が記録と違った項目は、写すタグも実際の着地へ当てる（当てる変更と
    /// 積み直す変更の両方が `history_tag_changes` を通る）。着地が同じ項目はそのまま。
    #[test]
    fn duplicate_redo_retargets_copied_tags_to_the_actual_landing() {
        let items = two_dup_items();
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Duplicate {
                fs: local_with(vec![]),
                items: items.clone(),
            },
            tag_changes: vec![
                copied_to(&items[0], "C:\\dir\\a~1.txt", "red"),
                copied_to(&items[1], "C:\\dir\\b~1.txt", "blue"),
            ],
            tag_spans: None,
        };
        let info = dup_undo_info(&[
            ("C:\\dir\\a.txt", "C:\\dir\\a~1.txt.nfdup-1-2"),
            ("C:\\dir\\b.txt", "C:\\dir\\b~1.txt"),
        ]);
        assert_eq!(
            history_tag_changes(&entry, false, Some(&info)),
            vec![
                copied_to(&items[0], "C:\\dir\\a~1.txt.nfdup-1-2", "red"),
                copied_to(&items[1], "C:\\dir\\b~1.txt", "blue"),
            ]
        );
        // Undo（生成物をごみ箱へ送る）は記録をそのまま打ち消す。
        assert_eq!(
            history_tag_changes(&entry, true, Some(&info)),
            entry.tag_changes
        );
    }

    // ─── リンク（#1342）───────────────────────────────────────────────────────

    fn pending_link(mode: crate::domain::link::LinkMode) -> PendingLink {
        PendingLink {
            fs: local_with(vec![]),
            dest_dir: PathBuf::from("C:\\dst"),
            mode,
        }
    }

    fn link_item(target: &str, link: &str) -> LinkRecordItem {
        LinkRecordItem {
            target: PathBuf::from(target),
            link: PathBuf::from(link),
            identity: None,
        }
    }

    fn link_undo_info(items: Vec<(&str, &str)>, clean: bool, overwrote: bool) -> TransferUndoInfo {
        TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: items
                .into_iter()
                .map(|(src, dst)| (PathBuf::from(src), PathBuf::from(dst)))
                .collect(),
            clean,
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
        }
    }

    /// #1342: 記録するのは**実際に作れた分だけ**。`undo_info` が無い、または実績が空なら記録
    /// しない。
    #[test]
    fn build_link_record_keeps_only_created_items() {
        let pl = pending_link(crate::domain::link::LinkMode::Symbolic { relative: false });
        let undo_info = link_undo_info(vec![("C:\\src\\a.txt", "C:\\dst\\a.txt")], true, false);
        let record = build_link_record(pl, Some(undo_info)).expect("実績があれば記録する");
        match record {
            OperationRecord::Link {
                dest_dir, items, ..
            } => {
                assert_eq!(dest_dir, PathBuf::from("C:\\dst"));
                assert_eq!(items, vec![link_item("C:\\src\\a.txt", "C:\\dst\\a.txt")]);
            }
            other => panic!("Link であること: {:?}", other.is_undoable()),
        }

        let empty_items = pending_link(crate::domain::link::LinkMode::HardOrJunction);
        assert!(
            build_link_record(empty_items, Some(link_undo_info(vec![], true, false))).is_none(),
            "実績が空なら記録しない"
        );

        let no_info = pending_link(crate::domain::link::LinkMode::HardOrJunction);
        assert!(
            build_link_record(no_info, None).is_none(),
            "undo_info が無ければ記録しない"
        );
    }

    /// #1342: 途中失敗・キャンセルで作れた分だけの実績（`clean == false` かつ `overwrote ==
    /// false`）は、作れたリンクを消せば戻るので `Link` のまま扱う。
    #[test]
    fn a_partially_failed_link_result_keeps_the_created_links() {
        let pl = pending_link(crate::domain::link::LinkMode::HardOrJunction);
        let undo_info = link_undo_info(vec![("C:\\src\\a.txt", "C:\\dst\\a.txt")], false, false);
        let record = build_link_record(pl, Some(undo_info)).expect("実績があれば記録する");
        match record {
            OperationRecord::Link { items, .. } => assert_eq!(items.len(), 1),
            other => panic!("Link であること: {:?}", other.is_undoable()),
        }
    }

    /// #1342: リンクの Undo は生成したリンク群だけをごみ箱送りする。リンク先を巻き込まない。
    #[test]
    fn undo_of_links_trashes_the_created_links_only() {
        let (mut state, _cfg) = make_window_state();
        let window = HWND(std::ptr::null_mut());
        state.services.job_manager = Some(JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]).shell_actionable());
        state.ui.undo.undo_stack.push(
            OperationRecord::Link {
                fs: fs.clone(),
                dest_dir: PathBuf::from("C:\\dst"),
                mode: crate::domain::link::LinkMode::Symbolic { relative: false },
                items: vec![link_item("C:\\src\\a.txt", "C:\\dst\\a.txt")],
                overwritten: Vec::new(),
            }
            .into(),
        );

        UndoController::perform_undo(&mut state, window);

        crate::tests::wait::until(
            || {
                fs.get_calls().iter().any(|c| {
                    matches!(
                        c,
                        crate::tests::mocks::file_system_mock::CallLog::DeleteItems(_)
                    )
                })
            },
            "リンクの Undo による削除ジョブ",
        );
        let deleted = fs
            .get_calls()
            .into_iter()
            .find_map(|c| match c {
                crate::tests::mocks::file_system_mock::CallLog::DeleteItems(paths) => Some(paths),
                _ => None,
            })
            .expect("削除ジョブが投入されるべき");
        assert_eq!(
            deleted,
            vec![PathBuf::from("C:\\dst\\a.txt")],
            "生成したリンクだけをごみ箱へ送ること（リンク先は含まない）"
        );
    }

    /// 作成日時が `secs` 秒の項目から取った控え（#2369）。
    fn link_identity(secs: u64) -> crate::domain::link::LinkIdentity {
        use crate::tests::mocks::GetItemStep::Created;
        let at = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        let probe = MockFileSystem::new(vec![]);
        probe.script_get_item(PathBuf::from("C:\\probe"), vec![Created(at)]);
        crate::domain::link::LinkIdentity::of(&probe.get_item(Path::new("C:\\probe")).unwrap())
            .expect("日時のある項目から控えが取れる")
    }

    fn link_record(items: Vec<LinkRecordItem>) -> OperationRecord {
        OperationRecord::Link {
            fs: local_with(vec![]),
            dest_dir: PathBuf::from("C:\\dst"),
            mode: crate::domain::link::LinkMode::HardOrJunction,
            items,
            overwritten: Vec::new(),
        }
    }

    fn link_paths(record: &OperationRecord) -> Vec<PathBuf> {
        match record {
            OperationRecord::Link { items, .. } => items.iter().map(|i| i.link.clone()).collect(),
            other => panic!("Link であること: {:?}", other.is_undoable()),
        }
    }

    /// #2369: 記録の各項目は作成直後の控えを持つ。控えが取れなかったリンクは `None`
    /// （Undo は照合せずに消す）。取り違えると Undo の照合が別のリンクの控えで外れる。
    #[test]
    fn build_link_record_attaches_identities() {
        let pl = pending_link(crate::domain::link::LinkMode::HardOrJunction);
        let mut info = link_undo_info(
            vec![
                ("C:\\src\\a.txt", "C:\\dst\\a.txt"),
                ("C:\\src\\b.txt", "C:\\dst\\b.txt"),
            ],
            true,
            false,
        );
        info.links
            .identities
            .insert(PathBuf::from("C:\\dst\\a.txt"), link_identity(2));
        match build_link_record(pl, Some(info)).expect("実績があれば記録する") {
            OperationRecord::Link { items, .. } => assert_eq!(
                items,
                vec![
                    LinkRecordItem {
                        identity: Some(link_identity(2)),
                        ..link_item("C:\\src\\a.txt", "C:\\dst\\a.txt")
                    },
                    link_item("C:\\src\\b.txt", "C:\\dst\\b.txt"),
                ]
            ),
            other => panic!("Link であること: {:?}", other.is_undoable()),
        }
    }

    /// リンクの記録で `overwritten` が持つ名前（Link 以外は panic）。
    fn link_overwritten_names(record: &OperationRecord) -> Vec<String> {
        match record {
            OperationRecord::Link { overwritten, .. } => overwritten.clone(),
            other => panic!("Link であること: {:?}", other.is_undoable()),
        }
    }

    /// `record`（Link）の `overwritten` を差し替える。
    fn with_overwritten(record: OperationRecord, names: &[&str]) -> OperationRecord {
        match record {
            OperationRecord::Link {
                fs,
                dest_dir,
                mode,
                items,
                ..
            } => OperationRecord::Link {
                fs,
                dest_dir,
                mode,
                items,
                overwritten: names.iter().map(|n| n.to_string()).collect(),
            },
            other => other,
        }
    }

    /// #2380: 置き換えて作ったリンクは `items`（Undo で消す）から外し、名前だけを `overwritten`
    /// に持つ。外さないと、戻せない上書きを Undo が消してしまう。
    #[test]
    fn build_link_record_excludes_overwritten_links_and_keeps_their_names() {
        let pl = pending_link(crate::domain::link::LinkMode::HardOrJunction);
        let mut info = link_undo_info(
            vec![
                ("C:\\src\\a.txt", "C:\\dst\\a.txt"),
                ("C:\\src\\b.txt", "C:\\dst\\b.txt"),
            ],
            true,
            true,
        );
        info.links.overwritten = vec![PathBuf::from("C:\\dst\\a.txt")];
        let record = build_link_record(pl, Some(info)).expect("実績があれば記録する");
        assert_eq!(link_paths(&record), vec![PathBuf::from("C:\\dst\\b.txt")]);
        assert_eq!(link_overwritten_names(&record), vec!["a.txt".to_string()]);
    }

    /// #2380: 既存の a.txt を 1 つ目が置き換え、同名の 2 つ目がそのリンクを置き換えると、実績に
    /// 同じパスが 2 回載る（`overwritten` には 1 つ目の分だけ）。残るリンクは 1 つなので、両方を
    /// 外し、知らせる件数も 1。
    #[test]
    fn build_link_record_counts_a_twice_replaced_name_once() {
        let pl = pending_link(crate::domain::link::LinkMode::HardOrJunction);
        let mut info = link_undo_info(
            vec![
                ("C:\\src1\\a.txt", "C:\\dst\\a.txt"),
                ("C:\\src2\\a.txt", "C:\\dst\\a.txt"),
                ("C:\\src\\b.txt", "C:\\dst\\b.txt"),
            ],
            true,
            true,
        );
        info.links.overwritten = vec![PathBuf::from("C:\\dst\\a.txt")];
        let record = build_link_record(pl, Some(info)).expect("実績があれば記録する");
        assert_eq!(link_paths(&record), vec![PathBuf::from("C:\\dst\\b.txt")]);
        assert_eq!(link_overwritten_names(&record), vec!["a.txt".to_string()]);
    }

    /// #2380: 新規に作った a.txt を同名の 2 つ目が置き換えると（自分のリンクの置き換えは上書きに
    /// 数えない）、実績に同じパスが 2 回載る。今あるのは後のリンクなので、後の出所と控えで
    /// 1 項目に畳む。畳まないと Undo が同じパスを 2 度照合し、Redo が同名を 2 度作る。
    #[test]
    fn build_link_record_folds_a_link_path_recorded_twice() {
        let pl = pending_link(crate::domain::link::LinkMode::HardOrJunction);
        let mut info = link_undo_info(
            vec![
                ("C:\\src1\\a.txt", "C:\\dst\\a.txt"),
                ("C:\\src2\\a.txt", "C:\\dst\\a.txt"),
            ],
            true,
            true,
        );
        info.links
            .identities
            .insert(PathBuf::from("C:\\dst\\a.txt"), link_identity(7));
        let record = build_link_record(pl, Some(info)).expect("実績があれば記録する");
        match record {
            OperationRecord::Link {
                items, overwritten, ..
            } => {
                assert_eq!(
                    items,
                    vec![LinkRecordItem {
                        identity: Some(link_identity(7)),
                        ..link_item("C:\\src2\\a.txt", "C:\\dst\\a.txt")
                    }]
                );
                assert!(overwritten.is_empty());
            }
            other => panic!("Link であること: {:?}", other.is_undoable()),
        }
    }

    /// #2380: 置き換えたリンクしか無ければ Undo で消せるものが無いので `Opaque`。
    #[test]
    fn build_link_record_with_only_overwritten_links_is_opaque() {
        let pl = pending_link(crate::domain::link::LinkMode::HardOrJunction);
        let mut info = link_undo_info(vec![("C:\\src\\a.txt", "C:\\dst\\a.txt")], true, true);
        info.links.overwritten = vec![PathBuf::from("C:\\dst\\a.txt")];
        assert!(matches!(
            build_link_record(pl, Some(info)),
            Some(OperationRecord::Opaque {
                op_type: crate::application::job_manager::file_op::CREATE_LINKS
            })
        ));
    }

    /// #2380: 置き換えの隣で巻き戻しで残ったリンク（survivor）は、`Link` に載せて Undo で消せる。
    #[test]
    fn build_link_record_keeps_a_survivor_next_to_a_replacement() {
        let pl = pending_link(crate::domain::link::LinkMode::HardOrJunction);
        let mut info = link_undo_info(
            vec![
                ("C:\\src\\a.txt", "C:\\dst\\a.txt"),
                ("C:\\src\\b.txt", "C:\\dst\\b.txt"),
            ],
            false,
            true,
        );
        info.links.overwritten = vec![PathBuf::from("C:\\dst\\a.txt")];
        info.links
            .identities
            .insert(PathBuf::from("C:\\dst\\b.txt"), link_identity(3));
        match build_link_record(pl, Some(info)).expect("実績があれば記録する") {
            OperationRecord::Link {
                items, overwritten, ..
            } => {
                assert_eq!(
                    items,
                    vec![LinkRecordItem {
                        identity: Some(link_identity(3)),
                        ..link_item("C:\\src\\b.txt", "C:\\dst\\b.txt")
                    }]
                );
                assert_eq!(overwritten, vec!["a.txt".to_string()]);
            }
            other => panic!("Link であること: {:?}", other.is_undoable()),
        }
    }

    /// #2380: Redo の完了で記録を作り直しても、元の記録の「上書きして作った」名前は消えない。
    /// Redo で新たに上書きした分は重複なく足す。
    #[test]
    fn rebuild_redo_record_keeps_the_overwritten_names() {
        let record = with_overwritten(
            link_record(vec![link_item("C:\\src\\b.txt", "C:\\dst\\b.txt")]),
            &["a.txt"],
        );
        let info = link_undo_info(vec![("C:\\src\\b.txt", "C:\\dst\\b.txt")], true, false);
        let rebuilt = rebuild_redo_record(record.clone(), Some(info));
        assert_eq!(link_overwritten_names(&rebuilt), vec!["a.txt".to_string()]);

        // Undo のあとに他のプロセスが b.txt を作り、Redo の衝突確認で上書きした: b.txt は
        // `items` から外れて元の a.txt のあとに足され、c.txt は残りの項目。
        let record = with_overwritten(
            link_record(vec![
                link_item("C:\\src\\b.txt", "C:\\dst\\b.txt"),
                link_item("C:\\src\\c.txt", "C:\\dst\\c.txt"),
            ]),
            &["a.txt"],
        );
        let mut info = link_undo_info(
            vec![
                ("C:\\src\\b.txt", "C:\\dst\\b.txt"),
                ("C:\\src\\c.txt", "C:\\dst\\c.txt"),
            ],
            true,
            true,
        );
        info.links.overwritten = vec![PathBuf::from("C:\\dst\\b.txt")];
        let rebuilt = rebuild_redo_record(record, Some(info));
        assert_eq!(
            link_overwritten_names(&rebuilt),
            vec!["a.txt".to_string(), "b.txt".to_string()],
            "元→新の順で、重複なし"
        );
        assert_eq!(link_paths(&rebuilt), vec![PathBuf::from("C:\\dst\\c.txt")]);
    }

    /// #2380: リンク Undo が部分失敗で記録を分けても、`overwritten` は done・rest の両方が持つ
    /// （どちらの側の Undo でも件数を知らせられる）。
    #[test]
    fn split_link_undo_carries_overwritten_to_both_parts() {
        let entry: HistoryEntry = with_overwritten(
            link_record(vec![
                link_item("C:\\src\\a.txt", "C:\\dst\\a.txt"),
                link_item("C:\\src\\b.txt", "C:\\dst\\b.txt"),
            ]),
            &["z.txt"],
        )
        .into();
        let mut info = link_undo_info(vec![], true, false);
        info.links.settled = vec![PathBuf::from("C:\\dst\\a.txt")];
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, false, Some(&info))
        else {
            panic!("片付いた分と残した分に分かれること");
        };
        assert_eq!(
            link_overwritten_names(&done.record),
            vec!["z.txt".to_string()]
        );
        assert_eq!(
            link_overwritten_names(&rest.record),
            vec!["z.txt".to_string()]
        );
    }

    /// #2380: トーストで知らせる件数は `Link` の `overwritten` だけ。他の記録は 0。
    #[test]
    fn link_undo_overwritten_count_counts_only_link_records() {
        let with_two = with_overwritten(
            link_record(vec![link_item("C:\\src\\a.txt", "C:\\dst\\a.txt")]),
            &["x", "y"],
        );
        assert_eq!(link_undo_overwritten_count(&with_two), 2);
        assert_eq!(
            link_undo_overwritten_count(&link_record(vec![link_item("a", "b")])),
            0
        );
        assert_eq!(
            link_undo_overwritten_count(&OperationRecord::Opaque {
                op_type: crate::application::job_manager::file_op::CREATE_LINKS
            }),
            0
        );
    }

    /// #2369: リンクの Undo が照会できずに残した項目は undo 側へ、片付いた項目は redo 側へ
    /// 分ける。全体を undo 側へ戻すと送り済みまで照合し直し、全体を redo 側へ移すと残した
    /// リンクを二度と消せない。
    #[test]
    fn link_undo_partial_keeps_held_on_undo_stack() {
        let entry: HistoryEntry = link_record(vec![
            link_item("C:\\src\\a.txt", "C:\\dst\\a.txt"),
            link_item("C:\\src\\b.txt", "C:\\dst\\b.txt"),
        ])
        .into();
        let mut info = link_undo_info(vec![], true, false);
        info.links.settled = vec![PathBuf::from("C:\\dst\\a.txt")];

        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, false, Some(&info))
        else {
            panic!("片付いた分と残した分に分かれること");
        };
        assert_eq!(
            link_paths(&done.record),
            vec![PathBuf::from("C:\\dst\\a.txt")]
        );
        assert_eq!(
            link_paths(&rest.record),
            vec![PathBuf::from("C:\\dst\\b.txt")]
        );

        // 全件片付いていれば成功と同じ扱い、何も片付いていなければ記録はそのまま。
        info.links.settled = vec![
            PathBuf::from("C:\\dst\\a.txt"),
            PathBuf::from("C:\\dst\\b.txt"),
        ];
        assert!(matches!(
            split_history_outcome(&entry, true, false, Some(&info)),
            HistoryOutcome::Whole
        ));
        info.links.settled.clear();
        assert!(matches!(
            split_history_outcome(&entry, true, false, Some(&info)),
            HistoryOutcome::Unchanged
        ));
        // Redo の失敗は分けない（Redo は `settled` を書かない）。
        info.links.settled = vec![PathBuf::from("C:\\dst\\a.txt")];
        assert!(matches!(
            split_history_outcome(&entry, false, false, Some(&info)),
            HistoryOutcome::Unchanged
        ));
    }

    /// #2369: リンクの Undo は投入前に存在を確かめない。1 件の不在で記録ごと捨てると、
    /// 同じ記録の残りのリンクまで取り消せなくなる（照合と不在の扱いはジョブが項目ごとに行う）。
    #[test]
    fn link_undo_skips_presence_precheck() {
        let fs: Arc<dyn FileSystem> =
            Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]).shell_actionable());
        let record = OperationRecord::Link {
            fs,
            dest_dir: PathBuf::from("C:\\dst"),
            mode: crate::domain::link::LinkMode::HardOrJunction,
            items: vec![
                link_item("C:\\src\\a.txt", "C:\\dst\\a.txt"),
                link_item("C:\\src\\b.txt", "C:\\dst\\missing.txt"),
            ],
            overwritten: Vec::new(),
        };
        assert!(targets_present(&record, HistoryDirection::Undo));
    }

    /// #2369: Redo の完了は作り直したリンクの控えで記録を作り直す。古い控えのままだと次の
    /// Undo の照合が「入れ替わった」と判定し、リンクを消せない。
    #[test]
    fn link_redo_refreshes_identity() {
        let record = link_record(vec![LinkRecordItem {
            identity: Some(link_identity(2)),
            ..link_item("C:\\src\\a.txt", "C:\\dst\\a.txt")
        }]);
        let mut info = link_undo_info(vec![("C:\\src\\a.txt", "C:\\dst\\a.txt")], true, false);
        info.links
            .identities
            .insert(PathBuf::from("C:\\dst\\a.txt"), link_identity(5));
        match rebuild_redo_record(record.clone(), Some(info)) {
            OperationRecord::Link { items, .. } => {
                assert_eq!(items[0].identity, Some(link_identity(5)));
            }
            other => panic!("Link であること: {:?}", other.is_undoable()),
        }
        // 実績が無ければ元の記録を保つ（Undo 対象を取りこぼさない）。
        match rebuild_redo_record(record, None) {
            OperationRecord::Link { items, .. } => {
                assert_eq!(items[0].identity, Some(link_identity(2)));
            }
            other => panic!("Link であること: {:?}", other.is_undoable()),
        }
    }

    /// #1342: リンクの Redo は記録した名前で同じ `dest_dir` へ作り直す。
    #[test]
    fn redo_of_links_recreates_with_the_recorded_names() {
        let (mut state, _cfg) = make_window_state();
        let window = HWND(std::ptr::null_mut());
        state.services.job_manager = Some(JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\src\\a.txt"]).shell_actionable());
        state.ui.undo.redo_stack.push(
            OperationRecord::Link {
                fs: fs.clone(),
                dest_dir: PathBuf::from("C:\\dst"),
                mode: crate::domain::link::LinkMode::HardOrJunction,
                items: vec![link_item("C:\\src\\a.txt", "C:\\dst\\renamed.txt")],
                overwritten: Vec::new(),
            }
            .into(),
        );

        UndoController::perform_redo(&mut state, window);

        crate::tests::wait::until(
            || {
                fs.get_calls().iter().any(|c| {
                    matches!(
                        c,
                        crate::tests::mocks::file_system_mock::CallLog::CreateLink(..)
                    )
                })
            },
            "リンクの Redo による作成ジョブ",
        );
        let created = fs.get_calls().into_iter().find_map(|c| match c {
            crate::tests::mocks::file_system_mock::CallLog::CreateLink(dir, name, target, kind) => {
                Some((dir, name, target, kind))
            }
            _ => None,
        });
        assert_eq!(
            created,
            Some((
                PathBuf::from("C:\\dst"),
                "renamed.txt".to_string(),
                PathBuf::from("C:\\src\\a.txt"),
                crate::domain::link::LinkKind::Hard,
            )),
            "記録した名前でリンクを作り直すこと"
        );
    }

    #[test]
    fn undo_delete_checks_trash_paths() {
        // Undo（ごみ箱から復元）は捕捉した trash_paths の存在が必要。
        let trash = "C:\\$Recycle.Bin\\x\\$R1.txt";
        let present = delete_record(local_with(vec![trash]), vec![PathBuf::from(trash)]);
        assert!(targets_present(&present, HistoryDirection::Undo));
        // ごみ箱内のシェル項目が外部削除（ごみ箱を空にした等）されていれば不在。
        let absent = delete_record(local_with(vec![]), vec![PathBuf::from(trash)]);
        assert!(!targets_present(&absent, HistoryDirection::Undo));
    }

    #[test]
    fn undo_copy_checks_dest_redo_checks_src() {
        let src = "C:\\src\\a.txt";
        let dst = "C:\\dst\\a.txt";
        let items = vec![(PathBuf::from(src), PathBuf::from(dst))];
        // Undo は生成 dest をごみ箱送りするため dest の存在が必要。
        let undo_present = OperationRecord::Copy {
            src_fs: local_with(vec![dst]),
            dest_fs: local_with(vec![dst]),
            dest_dir: PathBuf::from("C:\\dst"),
            items: items.clone(),
            placements: ItemPlacements::default(),
            descendant_landings: Default::default(),
            src_names: Default::default(),
        };
        assert!(targets_present(&undo_present, HistoryDirection::Undo));
        let undo_missing = OperationRecord::Copy {
            src_fs: local_with(vec![]),
            dest_fs: local_with(vec![]),
            dest_dir: PathBuf::from("C:\\dst"),
            items: items.clone(),
            placements: ItemPlacements::default(),
            descendant_landings: Default::default(),
            src_names: Default::default(),
        };
        assert!(!targets_present(&undo_missing, HistoryDirection::Undo));
        // Redo は src を再コピーするため src の存在が必要。
        let redo_present = OperationRecord::Copy {
            src_fs: local_with(vec![src]),
            dest_fs: local_with(vec![src]),
            dest_dir: PathBuf::from("C:\\dst"),
            items,
            placements: ItemPlacements::default(),
            descendant_landings: Default::default(),
            src_names: Default::default(),
        };
        assert!(targets_present(&redo_present, HistoryDirection::Redo));
    }

    #[test]
    fn cloud_target_skips_existence_check() {
        // ごみ箱能力なし（クラウド相当）の dest_fs は exists を見ず present 扱い（UI ブロック回避）。
        let cloud: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let rec = OperationRecord::Move {
            src_fs: local_fs(),
            dest_fs: cloud,
            dest_dir: PathBuf::from("gdrive://folder"),
            items: vec![(
                PathBuf::from("C:\\src\\a.txt"),
                PathBuf::from("gdrive://file_a"),
            )],
            src_parent: PathBuf::from("C:\\src"),
            placements: ItemPlacements::default(),
            undo_placements: ItemPlacements::default(),
            acl_snapshots: Vec::new(),
            verify: false,
            src_names: Default::default(),
            removed_dirs: Vec::new(),
        };
        assert!(targets_present(&rec, HistoryDirection::Undo));
    }

    // ─── #2496 移動の Undo / Redo の部分失敗 ──────────────────────────────────

    fn src_of(i: usize) -> PathBuf {
        PathBuf::from(format!("C:\\src\\a{}.txt", i + 1))
    }

    fn dest_of(i: usize) -> PathBuf {
        PathBuf::from(format!("C:\\dst\\a{}.txt", i + 1))
    }

    /// 3 件の移動記録（`C:\src\a{n}.txt -> C:\dst\a{n}.txt`）。項目ごとの付随情報を持たせる:
    /// 前向きの配置（出所キー: 0・1 番に階層、2 番に名前）、戻し先の配置（宛先キー: 0 番に階層、
    /// 1・2 番に名前）、アクセス権の控え（0・1 番と、どの項目にも属さない 1 件）。
    fn move3(tag_changes: Vec<TagKeyChange>, tag_spans: Option<Vec<usize>>) -> HistoryEntry {
        let snapshot = |p: &str| crate::domain::acl::AclSnapshot {
            path: PathBuf::from(p),
            acl: Vec::new(),
            protected: false,
        };
        HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Move {
                src_fs: local_fs(),
                dest_fs: local_fs(),
                dest_dir: PathBuf::from("C:\\dst"),
                items: (0..3).map(|i| (src_of(i), dest_of(i))).collect(),
                src_parent: PathBuf::from("C:\\src"),
                placements: ItemPlacements {
                    rel_dirs: HashMap::from([
                        (src_of(0), vec!["s1".to_string()]),
                        (src_of(1), vec!["s2".to_string()]),
                    ]),
                    dest_names: HashMap::from([(src_of(2), "n3.txt".to_string())]),
                },
                undo_placements: ItemPlacements {
                    rel_dirs: HashMap::from([(dest_of(0), vec!["u1".to_string()])]),
                    dest_names: HashMap::from([
                        (dest_of(1), "orig2.txt".to_string()),
                        (dest_of(2), "orig3.txt".to_string()),
                    ]),
                },
                acl_snapshots: vec![
                    snapshot("C:\\src\\a1.txt"),
                    snapshot("C:\\src\\a2.txt"),
                    snapshot("C:\\src\\other.txt"),
                ],
                verify: false,
                src_names: Default::default(),
                removed_dirs: Vec::new(),
            },
            tag_changes,
            tag_spans,
        }
    }

    /// 戻し（`undo`）／やり直しの実績。`done` は運べた項目の 0 始まり番号、`landed` は着地の
    /// 上書き（番号 -> 着地パス）。戻しは `dest -> src`、やり直しは `src -> dest`。
    fn move_progress(undo: bool, done: &[usize], landed: &[(usize, &str)]) -> TransferUndoInfo {
        let mut info = renamed_info(0, false);
        info.items = done
            .iter()
            .map(|&i| {
                let (from, to) = if undo {
                    (dest_of(i), src_of(i))
                } else {
                    (src_of(i), dest_of(i))
                };
                let to = landed
                    .iter()
                    .find(|(j, _)| *j == i)
                    .map_or(to, |(_, p)| PathBuf::from(*p));
                (from, to)
            })
            .collect();
        info
    }

    fn move_items(entry: &HistoryEntry) -> Vec<(PathBuf, PathBuf)> {
        match &entry.record {
            OperationRecord::Move { items, .. } => items.clone(),
            _ => panic!("Move が返るべき"),
        }
    }

    /// #2496: 移動の Undo（戻し転送）が部分失敗したら、戻せた項目（0・2 番）だけが Redo へ、
    /// 戻せなかった項目（1 番）は Undo に残る。全体を Undo へ戻すと、次の `Z` の投入前チェックが
    /// 戻し済みの宛先で成り立たず記録ごと破棄され、残りは二度と戻せず戻せた分もやり直せない。
    #[test]
    fn move_undo_partial_failure_splits_done_to_redo_and_rest_to_undo() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(move3(Vec::new(), None)),
            false,
            Some(move_progress(true, &[0, 2], &[])),
        );
        assert_eq!(s.redo_stack.len(), 1);
        assert_eq!(s.undo_stack.len(), 1);
        assert_eq!(
            move_items(&s.redo_stack[0]),
            vec![(src_of(0), dest_of(0)), (src_of(2), dest_of(2))]
        );
        assert_eq!(move_items(&s.undo_stack[0]), vec![(src_of(1), dest_of(1))]);
    }

    /// #2496: 分けた後の次の `Z` は残りの宛先だけを確かめる（戻し済みの宛先で破棄されない）。
    #[test]
    fn after_a_partial_move_undo_the_next_undo_targets_only_the_rest() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(move3(Vec::new(), None)),
            false,
            Some(move_progress(true, &[0, 2], &[])),
        );
        let (_, paths) = target_paths(&s.undo_stack[0].record, HistoryDirection::Undo)
            .expect("Move は対象を持つ");
        assert_eq!(paths, vec![dest_of(1)]);
    }

    /// #2496: Redo（やり直し）も対称。運べた項目だけが Undo へ、残りは Redo に残る。
    #[test]
    fn move_redo_partial_failure_splits_done_to_undo_and_rest_to_redo() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(move3(Vec::new(), None)),
            false,
            Some(move_progress(false, &[1], &[])),
        );
        assert_eq!(move_items(&s.undo_stack[0]), vec![(src_of(1), dest_of(1))]);
        assert_eq!(
            move_items(&s.redo_stack[0]),
            vec![(src_of(0), dest_of(0)), (src_of(2), dest_of(2))]
        );
        let (_, paths) = target_paths(&s.redo_stack[0].record, HistoryDirection::Redo)
            .expect("Move は対象を持つ");
        assert_eq!(paths, vec![src_of(0), src_of(2)]);
    }

    /// #2496: 項目ごとの付随情報（前向きの配置・戻し先の配置・アクセス権の控え・タグ）は項目と
    /// 一緒に動く。どの項目にも属さない控えは残る側（これから戻す側）へ。
    #[test]
    fn partial_move_undo_carries_placements_acl_and_tags_with_items() {
        let entry = move3(
            vec![tag_moved(1), tag_moved(2), tag_moved(3), tag_moved(4)],
            Some(vec![1, 1, 2]),
        );
        let info = move_progress(true, &[0, 2], &[]);
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, false, Some(&info))
        else {
            panic!("Partial が返るべき");
        };
        let parts = |e: &HistoryEntry| match &e.record {
            OperationRecord::Move {
                placements,
                undo_placements,
                acl_snapshots,
                ..
            } => {
                let mut fwd: Vec<PathBuf> = placements
                    .rel_dirs
                    .keys()
                    .chain(placements.dest_names.keys())
                    .cloned()
                    .collect();
                fwd.sort();
                let mut back: Vec<PathBuf> = undo_placements
                    .rel_dirs
                    .keys()
                    .chain(undo_placements.dest_names.keys())
                    .cloned()
                    .collect();
                back.sort();
                let acl: Vec<PathBuf> = acl_snapshots.iter().map(|s| s.path.clone()).collect();
                (fwd, back, acl)
            }
            _ => panic!("Move が返るべき"),
        };
        assert_eq!(
            parts(&done),
            (
                vec![src_of(0), src_of(2)],
                vec![dest_of(0), dest_of(2)],
                vec![src_of(0)],
            )
        );
        assert_eq!(
            parts(&rest),
            (
                vec![src_of(1)],
                vec![dest_of(1)],
                vec![src_of(1), PathBuf::from("C:\\src\\other.txt")],
            )
        );
        assert_eq!(
            done.tag_changes,
            vec![tag_moved(1), tag_moved(3), tag_moved(4)]
        );
        assert_eq!(done.tag_spans, Some(vec![1, 2]));
        assert_eq!(rest.tag_changes, vec![tag_moved(2)]);
        assert_eq!(rest.tag_spans, Some(vec![1]));
    }

    /// #2496: 区切りが無ければ、どの変更が戻った項目のものか決められないので全部を残す側へ。
    #[test]
    fn partial_move_without_spans_keeps_all_tags_on_rest() {
        let entry = move3(vec![tag_moved(1), tag_moved(2)], None);
        let info = move_progress(true, &[0], &[]);
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, false, Some(&info))
        else {
            panic!("Partial が返るべき");
        };
        assert!(done.tag_changes.is_empty());
        assert_eq!(rest.tag_changes, vec![tag_moved(1), tag_moved(2)]);
    }

    /// #2496: 出所が残った（FS 跨ぎの戻しで出所の削除に失敗した）ときは分けない。運べた項目が
    /// 両側に在り、どちらへ寄せても次の操作が残った実体と衝突する。全件・0 件も分けない。
    #[test]
    fn move_undo_with_source_retained_is_not_split() {
        let entry = move3(Vec::new(), None);
        let mut info = move_progress(true, &[0], &[]);
        info.move_source_retained = true;
        assert!(matches!(
            split_history_outcome(&entry, true, false, Some(&info)),
            HistoryOutcome::Unchanged
        ));
        let none = move_progress(true, &[], &[]);
        assert!(matches!(
            split_history_outcome(&entry, true, false, Some(&none)),
            HistoryOutcome::Unchanged
        ));
        let all = move_progress(true, &[0, 1, 2], &[]);
        assert!(matches!(
            split_history_outcome(&entry, true, false, Some(&all)),
            HistoryOutcome::Whole
        ));
    }

    /// #2502: 戻し転送でシェルの確認に［スキップ］と答えた項目は、転送が**成功**で返っても
    /// 実績に載らない。成功だけで全体を Redo へ移すと、スキップして宛先に残った 1 番で次の `Y`
    /// の投入前チェックが成り立たず記録ごと破棄される。戻せた分だけ Redo へ、残りは Undo に残す。
    #[test]
    fn move_undo_success_with_a_skipped_item_splits_done_to_redo_and_rest_to_undo() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(move3(Vec::new(), None)),
            true,
            Some(move_progress(true, &[0, 2], &[])),
        );
        assert_eq!(
            move_items(&s.redo_stack[0]),
            vec![(src_of(0), dest_of(0)), (src_of(2), dest_of(2))]
        );
        assert_eq!(move_items(&s.undo_stack[0]), vec![(src_of(1), dest_of(1))]);
        let (_, paths) = target_paths(&s.undo_stack[0].record, HistoryDirection::Undo)
            .expect("Move は対象を持つ");
        assert_eq!(paths, vec![dest_of(1)]);
    }

    /// #2502: やり直しも対称。成功でもスキップした項目は Redo に残り、運べた分だけが Undo へ。
    #[test]
    fn move_redo_success_with_a_skipped_item_splits_done_to_undo_and_rest_to_redo() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(move3(Vec::new(), None)),
            true,
            Some(move_progress(false, &[1], &[])),
        );
        assert_eq!(move_items(&s.undo_stack[0]), vec![(src_of(1), dest_of(1))]);
        assert_eq!(
            move_items(&s.redo_stack[0]),
            vec![(src_of(0), dest_of(0)), (src_of(2), dest_of(2))]
        );
    }

    /// #2502: 全件をスキップした戻し転送は、成功で返っても何も動いていない。記録は Undo に残す
    /// （Redo へ移すと、宛先に残った実体で次の `Y` が成り立たず破棄される）。
    #[test]
    fn move_undo_success_with_every_item_skipped_stays_on_undo() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(move3(Vec::new(), None)),
            true,
            Some(move_progress(true, &[], &[])),
        );
        assert!(s.redo_stack.is_empty());
        assert_eq!(move_items(&s.undo_stack[0]).len(), 3);
    }

    /// #2502 / #2527: 成功したのに実績が記録のどの項目とも（自身でも配下でも）突き合わないときは、
    /// 従来どおり全体を移す。`Unchanged` にすると運び終えた記録が Redo に居残る。
    #[test]
    fn move_redo_success_unrelated_to_the_record_items_moves_whole() {
        let entry = move3(Vec::new(), None);
        let mut info = move_progress(false, &[], &[]);
        info.items = vec![(
            PathBuf::from("C:\\elsewhere\\x.txt"),
            PathBuf::from("C:\\dest\\x.txt"),
        )];
        assert!(matches!(
            split_history_outcome(&entry, false, true, Some(&info)),
            HistoryOutcome::Whole
        ));
        // 失敗なら突き合った項目が無い＝何も運べていないので、元のスタックに残す。
        assert!(matches!(
            split_history_outcome(&entry, false, false, Some(&info)),
            HistoryOutcome::Unchanged
        ));
    }

    /// #2502 / #2527: 無人モードのやり直しが、宛先の同名フォルダー（0 番）へ降りて子を運んだ形。
    /// 実績の左は子のパスで、記録の項目と突き合わない。全体を移すと記録の宛先（利用者の既存
    /// フォルダー）が Undo に載るので、運んだ子へ展開して Undo へ、降りなかった項目（1・2 番。
    /// ここでは実績に載らない）は Redo に残す。
    #[test]
    fn move_redo_success_reported_below_the_record_items_expands_the_folder() {
        let entry = move3(Vec::new(), None);
        let mut info = move_progress(false, &[], &[]);
        info.items = vec![(src_of(0).join("child.txt"), dest_of(0).join("child.txt"))];
        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
        assert_eq!(
            move_items(&s.undo_stack[0]),
            vec![(src_of(0).join("child.txt"), dest_of(0).join("child.txt"))]
        );
        assert_eq!(
            move_items(&s.redo_stack[0]),
            vec![(src_of(1), dest_of(1)), (src_of(2), dest_of(2))]
        );
    }

    /// #2502: 出所が残った**成功**（変換して書き出した等）は従来どおり全体を移す。成功でも
    /// `split_move` へ渡すと、出所残存で分けずに `Unchanged` を返し、成功した取り消しが Undo に
    /// 居残る。
    #[test]
    fn move_undo_success_with_source_retained_moves_whole() {
        let entry = move3(Vec::new(), None);
        let mut info = move_progress(true, &[0], &[]);
        info.move_source_retained = true;
        assert!(matches!(
            split_history_outcome(&entry, true, true, Some(&info)),
            HistoryOutcome::Whole
        ));
    }

    /// #2496: 戻しが別名（OS の［両方残す］）に着地したら、Redo の出所をその着地へ直す。古い
    /// 出所のままだと次の `Y` が**利用者が作った同名の項目**を移動する。記録は実体の在りかを
    /// 語る——やり直しはちょうど記録の宛先へ（前向きの配置を着地のキーへ付け替える）、次の戻しは
    /// ちょうど着地へ（戻し先の名前を着地の名前に）着く。アクセス権の控えも着地へ付け替える
    /// （書き戻しは着地のパスで突き合わせる）。成功・部分失敗のどちらでも。
    #[test]
    fn move_undo_renamed_landing_rebuilds_redo_source() {
        let landed = PathBuf::from("C:\\src\\a1 (2).txt");
        for success in [true, false] {
            let mut s = UndoState::default();
            let done: &[usize] = if success { &[0, 1, 2] } else { &[0] };
            complete_history(
                &mut s,
                JobHistoryContext::Undo(move3(Vec::new(), None)),
                success,
                Some(move_progress(true, done, &[(0, "C:\\src\\a1 (2).txt")])),
            );
            let redo = s.redo_stack.last().expect("Redo へ積まれる");
            let OperationRecord::Move {
                items,
                placements,
                undo_placements,
                acl_snapshots,
                ..
            } = &redo.record
            else {
                panic!("Move が返るべき");
            };
            assert_eq!(items[0], (landed.clone(), dest_of(0)), "success={success}");
            assert_eq!(
                placements.dest_names.get(&landed).map(String::as_str),
                Some("a1.txt")
            );
            assert_eq!(
                placements.rel_dirs.get(&landed),
                Some(&vec!["s1".to_string()])
            );
            assert!(!placements.rel_dirs.contains_key(&src_of(0)));
            assert_eq!(
                undo_placements
                    .dest_names
                    .get(&dest_of(0))
                    .map(String::as_str),
                Some("a1 (2).txt"),
                "次の戻しがまた元の名前を狙う"
            );
            assert!(acl_snapshots.iter().any(|s| s.path == landed));
            assert!(acl_snapshots.iter().all(|s| s.path != src_of(0)));
            // 着地が記録どおりの項目は触らない。
            if success {
                assert_eq!(items[1], (src_of(1), dest_of(1)));
                assert_eq!(
                    placements.dest_names.get(&src_of(2)).map(String::as_str),
                    Some("n3.txt")
                );
            }
        }
    }

    /// #2496: やり直しが別名に着地したら、Undo 側の宛先をその着地へ直す。戻し先の配置（宛先キー）
    /// も付け替え、戻しはちょうど記録の出所へ、次のやり直しはちょうど着地へ着く。
    #[test]
    fn move_redo_renamed_landing_rebuilds_dest() {
        let landed = PathBuf::from("C:\\dst\\a2 (2).txt");
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(move3(Vec::new(), None)),
            true,
            Some(move_progress(
                false,
                &[0, 1, 2],
                &[(1, "C:\\dst\\a2 (2).txt")],
            )),
        );
        let OperationRecord::Move {
            items,
            placements,
            undo_placements,
            ..
        } = &s.undo_stack.last().expect("Undo へ積まれる").record
        else {
            panic!("Move が返るべき");
        };
        assert_eq!(items[1], (src_of(1), landed.clone()));
        assert_eq!(
            undo_placements.dest_names.get(&landed).map(String::as_str),
            Some("a2.txt")
        );
        assert!(!undo_placements.dest_names.contains_key(&dest_of(1)));
        assert_eq!(
            placements.dest_names.get(&src_of(1)).map(String::as_str),
            Some("a2 (2).txt"),
            "次のやり直しがまた元の名前を狙う"
        );
        // 戻し先の階層を持つ項目が別名に着地したら、階層ごと着地のキーへ付け替える。
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(move3(Vec::new(), None)),
            true,
            Some(move_progress(
                false,
                &[0, 1, 2],
                &[(0, "C:\\dst\\a1 (2).txt")],
            )),
        );
        let OperationRecord::Move {
            undo_placements, ..
        } = &s.undo_stack.last().expect("Undo へ積まれる").record
        else {
            panic!("Move が返るべき");
        };
        let landed = PathBuf::from("C:\\dst\\a1 (2).txt");
        assert_eq!(
            undo_placements.dest_names.get(&landed).map(String::as_str),
            Some("a1.txt")
        );
        assert_eq!(
            undo_placements.rel_dirs.get(&landed),
            Some(&vec!["u1".to_string()])
        );
    }

    /// #2496: ある項目の着地（`a (2).txt`）が同じ記録の別の項目の出所と同じでも、配置が項目の
    /// 間で入れ替わらない（1 件ずつ付け替えると、後の取り出しが先に入れた値を奪う）。
    #[test]
    fn move_undo_landing_on_another_items_key_keeps_each_placement() {
        let p = |s: &str| PathBuf::from(s);
        let entry = HistoryEntry::from(OperationRecord::Move {
            src_fs: local_fs(),
            dest_fs: local_fs(),
            dest_dir: p("C:\\dst"),
            items: vec![
                (p("C:\\src\\a.txt"), p("C:\\dst\\a.txt")),
                (p("C:\\src\\a (2).txt"), p("C:\\dst\\a (2).txt")),
            ],
            src_parent: p("C:\\src"),
            placements: ItemPlacements {
                rel_dirs: HashMap::from([
                    (p("C:\\src\\a.txt"), vec!["r0".to_string()]),
                    (p("C:\\src\\a (2).txt"), vec!["r1".to_string()]),
                ]),
                dest_names: HashMap::new(),
            },
            undo_placements: ItemPlacements::default(),
            acl_snapshots: Vec::new(),
            verify: false,
            src_names: Default::default(),
            removed_dirs: Vec::new(),
        });
        let mut info = renamed_info(0, false);
        info.items = vec![
            (p("C:\\dst\\a.txt"), p("C:\\src\\a (2).txt")),
            (p("C:\\dst\\a (2).txt"), p("C:\\src\\a (3).txt")),
        ];
        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Undo(entry), true, Some(info));
        let OperationRecord::Move {
            items, placements, ..
        } = &s.redo_stack[0].record
        else {
            panic!("Move が返るべき");
        };
        assert_eq!(items[0].0, p("C:\\src\\a (2).txt"));
        assert_eq!(items[1].0, p("C:\\src\\a (3).txt"));
        assert_eq!(
            placements.rel_dirs.get(&p("C:\\src\\a (2).txt")),
            Some(&vec!["r0".to_string()])
        );
        assert_eq!(
            placements.rel_dirs.get(&p("C:\\src\\a (3).txt")),
            Some(&vec!["r1".to_string()])
        );
        assert_eq!(
            placements
                .dest_names
                .get(&p("C:\\src\\a (2).txt"))
                .map(String::as_str),
            Some("a.txt")
        );
        assert_eq!(
            placements
                .dest_names
                .get(&p("C:\\src\\a (3).txt"))
                .map(String::as_str),
            Some("a (2).txt")
        );
    }

    /// #2496（PR#2501 レビュー P2）: クラウド側の着地は ID が変わるだけで、パスの末尾は名前では
    /// ない。やり直し・戻しで ID が変わっても、ID を名前として配置へ入れない（入れると
    /// `copy_one_item` が実名より優先し、戻ったファイルの名前が ID に化ける）。ローカル側の
    /// 名前は従来どおり実名で入る。
    #[test]
    fn a_cloud_landing_does_not_turn_its_id_into_a_name() {
        let p = |s: &str| PathBuf::from(s);
        let cloud: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let names = |r: &OperationRecord| match r {
            OperationRecord::Move {
                items,
                placements,
                undo_placements,
                ..
            } => (
                items[0].clone(),
                placements.dest_names.clone(),
                undo_placements.dest_names.clone(),
            ),
            _ => panic!("Move が返るべき"),
        };

        // local → Drive の移動のやり直し。宛先の ID が変わる。
        let to_cloud = HistoryEntry::from(OperationRecord::Move {
            src_fs: local_fs(),
            dest_fs: cloud.clone(),
            dest_dir: p("gdrive://folder"),
            items: vec![(p("C:\\src\\a.txt"), p("gdrive://old_id"))],
            src_parent: p("C:\\src"),
            placements: ItemPlacements::default(),
            undo_placements: ItemPlacements::default(),
            acl_snapshots: Vec::new(),
            verify: false,
            src_names: Default::default(),
            removed_dirs: Vec::new(),
        });
        let mut info = renamed_info(0, false);
        info.items = vec![(p("C:\\src\\a.txt"), p("gdrive://new_id"))];
        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(to_cloud), true, Some(info));
        let (item, forward, back) = names(&s.undo_stack[0].record);
        assert_eq!(item, (p("C:\\src\\a.txt"), p("gdrive://new_id")));
        assert!(
            forward.values().all(|n| n != "new_id"),
            "ID が名前になった: {forward:?}"
        );
        assert_eq!(
            back.get(&p("gdrive://new_id")).map(String::as_str),
            Some("a.txt")
        );

        // Drive → local の移動の戻し。出所の ID が変わる。
        let from_cloud = HistoryEntry::from(OperationRecord::Move {
            src_fs: cloud,
            dest_fs: local_fs(),
            dest_dir: p("C:\\dst"),
            items: vec![(p("gdrive://old_id"), p("C:\\dst\\a.txt"))],
            src_parent: p("gdrive://folder"),
            placements: ItemPlacements::default(),
            undo_placements: ItemPlacements::default(),
            acl_snapshots: Vec::new(),
            verify: false,
            src_names: Default::default(),
            removed_dirs: Vec::new(),
        });
        let mut info = renamed_info(0, false);
        info.items = vec![(p("C:\\dst\\a.txt"), p("gdrive://new_id"))];
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(from_cloud),
            true,
            Some(info),
        );
        let (item, forward, back) = names(&s.redo_stack[0].record);
        assert_eq!(item, (p("gdrive://new_id"), p("C:\\dst\\a.txt")));
        assert!(
            back.values().all(|n| n != "new_id"),
            "ID が名前になった: {back:?}"
        );
        assert_eq!(
            forward.get(&p("gdrive://new_id")).map(String::as_str),
            Some("a.txt")
        );
    }

    /// #2496 / #2495: 前向きの移動とコピーは、項目ごとのタグ変更の区切りを記録に載せる（部分
    /// 失敗でタグを項目と一緒に分ける材料）。
    #[test]
    fn forward_transfer_records_tag_spans_aligned_with_items() {
        let fs = local_fs();
        for is_move in [true, false] {
            let mut s = UndoState::default();
            let id = JobId::from_raw(1);
            s.pending.insert(
                id,
                JobHistoryContext::ForwardTransfer(pending_copy(&fs, is_move)),
            );
            assert!(s.apply_completion_with_tag_spans(
                id,
                true,
                Some(clean_info()),
                vec![tag_moved(1)],
                Some(vec![(PathBuf::from("C:\\src\\a.txt"), 1)]),
            ));
            assert_eq!(
                s.undo_stack[0].tag_spans,
                Some(vec![1]),
                "is_move={is_move}"
            );
        }
    }

    // ─── #2495 コピーの Undo の部分失敗 ──────────────────────────────────────

    /// 3 件のコピー記録（`C:\src\a{n}.txt -> C:\dst\a{n}.txt`）。前向きの配置（出所キー: 0 番に
    /// 階層、2 番に名前）を持たせる。
    fn copy3(tag_changes: Vec<TagKeyChange>, tag_spans: Option<Vec<usize>>) -> HistoryEntry {
        HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Copy {
                src_fs: local_fs(),
                dest_fs: local_fs(),
                dest_dir: PathBuf::from("C:\\dst"),
                items: (0..3).map(|i| (src_of(i), dest_of(i))).collect(),
                placements: ItemPlacements {
                    rel_dirs: HashMap::from([(src_of(0), vec!["s1".to_string()])]),
                    dest_names: HashMap::from([(src_of(2), "n3.txt".to_string())]),
                },
                descendant_landings: Default::default(),
                src_names: Default::default(),
            },
            tag_changes,
            tag_spans,
        }
    }

    /// コピーの Undo（宛先のごみ箱送り）の実績。`trashed` は送れた項目の 0 始まり番号。
    fn copy_undo_progress(trashed: &[usize]) -> TransferUndoInfo {
        let mut info = renamed_info(0, false);
        info.deleted_paths = trashed.iter().map(|&i| dest_of(i)).collect();
        info
    }

    fn copy_items(entry: &HistoryEntry) -> Vec<(PathBuf, PathBuf)> {
        match &entry.record {
            OperationRecord::Copy { items, .. } => items.clone(),
            _ => panic!("Copy が返るべき"),
        }
    }

    fn tag_copied(i: u32) -> TagKeyChange {
        TagKeyChange::Copied {
            to: format!("n{i}"),
            tags: Vec::new(),
        }
    }

    /// #2495: コピーの Undo が部分失敗したら、ごみ箱へ送れた宛先（0・2 番）だけが Redo へ、
    /// 残った宛先（1 番）は Undo に残る。全体を Undo へ戻すと、次の `Z` の投入前チェックが送り
    /// 済みの宛先で成り立たず記録ごと破棄され、残りは二度と取り消せず送れた分もやり直せない。
    #[test]
    fn copy_undo_partial_failure_splits_done_to_redo_and_rest_to_undo() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(copy3(Vec::new(), None)),
            false,
            Some(copy_undo_progress(&[0, 2])),
        );
        assert_eq!(s.redo_stack.len(), 1);
        assert_eq!(s.undo_stack.len(), 1);
        assert_eq!(
            copy_items(&s.redo_stack[0]),
            vec![(src_of(0), dest_of(0)), (src_of(2), dest_of(2))]
        );
        assert_eq!(copy_items(&s.undo_stack[0]), vec![(src_of(1), dest_of(1))]);
    }

    /// #2495: 分けた後の次の `Z` は残りの宛先だけを確かめ、`Y` は送れた分の出所だけを運び直す。
    #[test]
    fn after_a_partial_copy_undo_the_next_undo_targets_only_the_rest() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(copy3(Vec::new(), None)),
            false,
            Some(copy_undo_progress(&[0, 2])),
        );
        let (_, undo_paths) = target_paths(&s.undo_stack[0].record, HistoryDirection::Undo)
            .expect("Copy は対象を持つ");
        assert_eq!(undo_paths, vec![dest_of(1)]);
        let (_, redo_paths) = target_paths(&s.redo_stack[0].record, HistoryDirection::Redo)
            .expect("Copy は対象を持つ");
        assert_eq!(redo_paths, vec![src_of(0), src_of(2)]);
    }

    /// #2495: 前向きの配置とタグの写しは項目と一緒に動く。区切りが無ければ、どの写しが送れた
    /// 項目のものか決められないので全部を残す側へ。
    #[test]
    fn partial_copy_undo_carries_placements_and_tags_with_items() {
        let entry = copy3(
            vec![tag_copied(1), tag_copied(2), tag_copied(3), tag_copied(4)],
            Some(vec![1, 1, 2]),
        );
        let info = copy_undo_progress(&[0, 2]);
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, false, Some(&info))
        else {
            panic!("Partial が返るべき");
        };
        let placed = |e: &HistoryEntry| match &e.record {
            OperationRecord::Copy { placements, .. } => {
                let mut keys: Vec<PathBuf> = placements
                    .rel_dirs
                    .keys()
                    .chain(placements.dest_names.keys())
                    .cloned()
                    .collect();
                keys.sort();
                keys
            }
            _ => panic!("Copy が返るべき"),
        };
        assert_eq!(placed(&done), vec![src_of(0), src_of(2)]);
        assert!(placed(&rest).is_empty());
        assert_eq!(
            done.tag_changes,
            vec![tag_copied(1), tag_copied(3), tag_copied(4)]
        );
        assert_eq!(done.tag_spans, Some(vec![1, 2]));
        assert_eq!(rest.tag_changes, vec![tag_copied(2)]);
        assert_eq!(rest.tag_spans, Some(vec![1]));

        let entry = copy3(vec![tag_copied(1), tag_copied(2)], None);
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, false, Some(&info))
        else {
            panic!("Partial が返るべき");
        };
        assert!(done.tag_changes.is_empty());
        assert_eq!(rest.tag_changes, vec![tag_copied(1), tag_copied(2)]);
    }

    /// #2495: 1 件も送れなかったら記録はそのまま Undo 側へ、全件送れていたら全体を Redo 側へ。
    #[test]
    fn copy_undo_none_or_all_trashed_is_not_split() {
        let entry = copy3(Vec::new(), None);
        assert!(matches!(
            split_history_outcome(&entry, true, false, Some(&copy_undo_progress(&[]))),
            HistoryOutcome::Unchanged
        ));
        assert!(matches!(
            split_history_outcome(&entry, true, false, Some(&copy_undo_progress(&[0, 1, 2]))),
            HistoryOutcome::Whole
        ));
    }

    // ─── #2513 コピーの Redo の部分失敗 ──────────────────────────────────────

    /// コピーのやり直しの実績。`redone` は作り直せた項目の 0 始まり番号。実績の左はやり直しへ
    /// 渡した出所のまま返る。
    fn copy_redo_progress(redone: &[usize]) -> TransferUndoInfo {
        let mut info = renamed_info(0, false);
        info.items = redone.iter().map(|&i| (src_of(i), dest_of(i))).collect();
        info
    }

    /// #2513: コピーの Redo が部分失敗したら、作り直せた宛先（0・2 番）だけが Undo へ、作れ
    /// なかった項目（1 番）は Redo に残る。全体を Redo へ戻すと、作り直した宛先はどの記録にも
    /// 載らず取り消せないうえ、次の `Y` がその宛先と衝突する。
    #[test]
    fn copy_redo_partial_failure_splits_done_to_undo_and_rest_to_redo() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(copy3(Vec::new(), None)),
            false,
            Some(copy_redo_progress(&[0, 2])),
        );
        assert_eq!(s.undo_stack.len(), 1);
        assert_eq!(s.redo_stack.len(), 1);
        assert_eq!(
            copy_items(&s.undo_stack[0]),
            vec![(src_of(0), dest_of(0)), (src_of(2), dest_of(2))]
        );
        assert_eq!(copy_items(&s.redo_stack[0]), vec![(src_of(1), dest_of(1))]);
    }

    /// #2513: 分けた後の次の `Z` は作り直した宛先だけを確かめ、`Y` は残りの出所だけを運び直す。
    #[test]
    fn after_a_partial_copy_redo_the_next_steps_target_only_their_side() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(copy3(Vec::new(), None)),
            false,
            Some(copy_redo_progress(&[0, 2])),
        );
        let (_, undo_paths) = target_paths(&s.undo_stack[0].record, HistoryDirection::Undo)
            .expect("Copy は対象を持つ");
        assert_eq!(undo_paths, vec![dest_of(0), dest_of(2)]);
        let (_, redo_paths) = target_paths(&s.redo_stack[0].record, HistoryDirection::Redo)
            .expect("Copy は対象を持つ");
        assert_eq!(redo_paths, vec![src_of(1)]);
    }

    /// #2513: Redo の分割でも、前向きの配置とタグの写しは項目と一緒に動く。
    #[test]
    fn partial_copy_redo_carries_placements_and_tags_with_items() {
        let entry = copy3(
            vec![tag_copied(1), tag_copied(2), tag_copied(3), tag_copied(4)],
            Some(vec![1, 1, 2]),
        );
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, false, false, Some(&copy_redo_progress(&[1])))
        else {
            panic!("Partial が返るべき");
        };
        let placed = |e: &HistoryEntry| match &e.record {
            OperationRecord::Copy { placements, .. } => {
                let mut keys: Vec<PathBuf> = placements
                    .rel_dirs
                    .keys()
                    .chain(placements.dest_names.keys())
                    .cloned()
                    .collect();
                keys.sort();
                keys
            }
            _ => panic!("Copy が返るべき"),
        };
        assert!(placed(&done).is_empty());
        assert_eq!(placed(&rest), vec![src_of(0), src_of(2)]);
        assert_eq!(done.tag_changes, vec![tag_copied(2)]);
        assert_eq!(done.tag_spans, Some(vec![1]));
        assert_eq!(
            rest.tag_changes,
            vec![tag_copied(1), tag_copied(3), tag_copied(4)]
        );
        assert_eq!(rest.tag_spans, Some(vec![1, 2]));
    }

    /// #2513 / #2514: 部分失敗のやり直しで別名（`a2 (2).txt`）に着地した項目も済みで、Undo へ
    /// 積む記録の宛先は着地へ作り直す。記録の宛先 `a2.txt`（衝突した利用者のファイル）のまま
    /// だと、次の `Z` がそれをごみ箱へ送る。大小文字だけの違いは同じ着地とみなして書き換えない。
    #[test]
    fn partial_copy_redo_rebuilds_items_that_landed_under_another_name() {
        let mut info = copy_redo_progress(&[]);
        info.items = vec![
            (src_of(0), PathBuf::from("C:\\DST\\A1.TXT")),
            (src_of(1), PathBuf::from("C:\\dst\\a2 (2).txt")),
        ];
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(copy3(Vec::new(), None)),
            false,
            Some(info),
        );
        assert_eq!(
            copy_items(&s.undo_stack[0]),
            vec![
                (src_of(0), dest_of(0)),
                (src_of(1), PathBuf::from("C:\\dst\\a2 (2).txt")),
            ]
        );
        assert_eq!(copy_items(&s.redo_stack[0]), vec![(src_of(2), dest_of(2))]);
    }

    /// #2513: 1 件も作り直せなかったら記録はそのまま Redo 側へ、全件作り直せていたら全体を
    /// Undo 側へ。成功でも同じ（#2514）。
    #[test]
    fn copy_redo_none_or_all_redone_is_not_split() {
        let entry = copy3(Vec::new(), None);
        for success in [false, true] {
            assert!(matches!(
                split_history_outcome(&entry, false, success, Some(&copy_redo_progress(&[]))),
                HistoryOutcome::Unchanged
            ));
            assert!(matches!(
                split_history_outcome(
                    &entry,
                    false,
                    success,
                    Some(&copy_redo_progress(&[0, 1, 2]))
                ),
                HistoryOutcome::Whole
            ));
        }
    }

    // ─── #2514 コピーの Redo の［スキップ］と別名着地 ─────────────────────────

    /// #2514: 上書きの確認で［スキップ］した項目（1 番）は、やり直しが成功で返っても実績に載らない。
    /// 作り直せた宛先（0・2 番）だけが Undo へ、スキップした項目は Redo に残る。全体を Undo へ
    /// 移すと、1 番の宛先——スキップの原因になった利用者の同名ファイル——を次の `Z` がごみ箱へ送る。
    #[test]
    fn copy_redo_skip_on_success_keeps_the_skipped_item_on_redo() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(copy3(Vec::new(), None)),
            true,
            Some(copy_redo_progress(&[0, 2])),
        );
        let (_, undo_paths) = target_paths(&s.undo_stack[0].record, HistoryDirection::Undo)
            .expect("Copy は対象を持つ");
        assert_eq!(undo_paths, vec![dest_of(0), dest_of(2)]);
        assert_eq!(copy_items(&s.redo_stack[0]), vec![(src_of(1), dest_of(1))]);
    }

    /// #2514 / #2521: 無人モードのやり直しが衝突したフォルダー（0 番）へ降りて子を運び、同じ
    /// ジョブで最上位のファイル（1 番）をスキップした。実績が記録の項目より細かい成功でも分ける
    /// ——全体を Undo へ移すと、1 番の宛先（利用者の同名ファイル）を次の `Z` がごみ箱へ送る
    /// （セルフレビュー medium）。降りたフォルダーは済みにせず、運んだ子へ展開する——記録の宛先
    /// （利用者の既存フォルダー）を Undo に載せると、次の `Z` が利用者の中身ごとごみ箱へ送る
    /// （PR#2520 レビュー P1）。成功でも失敗でも同じ。
    #[test]
    fn copy_redo_descended_folder_expands_and_skipped_file_stays_on_redo() {
        let mut info = copy_redo_progress(&[2]);
        info.items
            .push((src_of(0).join("x.txt"), dest_of(0).join("x.txt")));
        for success in [true, false] {
            let mut s = UndoState::default();
            complete_history(
                &mut s,
                JobHistoryContext::Redo(copy3(Vec::new(), None)),
                success,
                Some(info.clone()),
            );
            let (_, undo_paths) = target_paths(&s.undo_stack[0].record, HistoryDirection::Undo)
                .expect("Copy は対象を持つ");
            assert_eq!(
                undo_paths,
                vec![dest_of(0).join("x.txt"), dest_of(2)],
                "success={success}"
            );
            assert_eq!(
                copy_items(&s.redo_stack[0]),
                vec![(src_of(1), dest_of(1))],
                "success={success}"
            );
        }
    }

    /// 降りたフォルダー（`C:\src\a1.txt` を `C:\dst\a1.txt` へ）の配下を運んだ実績。`children` は
    /// フォルダーからの相対パス。
    fn copy_redo_descended_progress(children: &[&str]) -> TransferUndoInfo {
        let mut info = copy_redo_progress(&[1, 2]);
        info.items.extend(
            children
                .iter()
                .map(|c| (src_of(0).join(c), dest_of(0).join(c))),
        );
        info
    }

    /// #2521: 降りたフォルダー（0 番）は運んだ子（`x.txt`・`sub\y.txt`）へ展開して Undo へ積む。
    /// 次の `Z` の対象は子だけで、利用者の既存フォルダー（`C:\dst\a1.txt`）自身は載らない。
    /// 他の項目（1・2 番）は記録どおり。
    #[test]
    fn copy_redo_descended_folder_expands_to_carried_children() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(copy3(Vec::new(), None)),
            true,
            Some(copy_redo_descended_progress(&["x.txt", "sub\\y.txt"])),
        );
        assert!(s.redo_stack.is_empty());
        let (_, undo_paths) = target_paths(&s.undo_stack[0].record, HistoryDirection::Undo)
            .expect("Copy は対象を持つ");
        assert_eq!(
            undo_paths,
            vec![
                dest_of(0).join("x.txt"),
                dest_of(0).join("sub\\y.txt"),
                dest_of(1),
                dest_of(2),
            ]
        );
    }

    /// #2521: 展開した子の次の `Y` は、宛先の同じ場所（`C:\dst\s1\a1.txt\sub\y.txt`）へ運ぶ。
    /// 配置はフォルダーの配置（`s1`）＋ フォルダーの宛先の名前 ＋ 出所側の中間セグメント。
    /// 配置を持たないと `C:\dst\y.txt` へ平坦に落ちる。他の項目の配置は記録どおり残る。
    #[test]
    fn copy_redo_descended_children_redo_into_the_same_place() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(copy3(Vec::new(), None)),
            true,
            Some(copy_redo_descended_progress(&["x.txt", "sub\\y.txt"])),
        );
        let OperationRecord::Copy {
            src_fs,
            items,
            placements,
            ..
        } = &s.undo_stack[0].record
        else {
            panic!("Copy が返るべき");
        };
        let sources = placed_sources(srcs_of(items), Vec::new(), src_fs, placements);
        let rel = |i: usize| sources[i].rel_dir.clone();
        assert_eq!(rel(0), vec!["s1".to_string(), "a1.txt".to_string()]);
        assert_eq!(
            rel(1),
            vec!["s1".to_string(), "a1.txt".to_string(), "sub".to_string()]
        );
        assert_eq!(sources[3].dest_name.as_deref(), Some("n3.txt"));
    }

    /// #2521: 全項目が済み、そのうちフォルダーが降りた展開なら、Redo には何も残さない。空の
    /// 記録を積むと、次の `Y` が何も運ばずに 1 段消費する。
    #[test]
    fn copy_redo_all_done_with_descent_leaves_no_empty_redo() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(copy3(Vec::new(), None)),
            true,
            Some(copy_redo_descended_progress(&["x.txt"])),
        );
        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.redo_stack.is_empty());
    }

    /// #2521: OS の確認でフォルダーの結合（または［置き換え］）を承認した項目（0 番）は、実績が
    /// `(出所, 記録の宛先)` で済みと見分けがつかないが、既存物へ着地した（`overwritten`）ので
    /// Undo に載せない——記録の宛先は利用者の既存フォルダーで、次の `Z` が中身ごとごみ箱へ送る。
    /// Redo にも残さない——次の `Y` が同じ結合・上書きをやり直す（前向きの結合も取り消せない）。
    /// 作れなかった項目（1 番）は Redo に残る。成功でも失敗でも同じ。
    #[test]
    fn copy_redo_merged_folder_leaves_both_records() {
        let mut info = copy_redo_progress(&[0, 2]);
        info.overwrote = true;
        info.overwritten = vec![src_of(0)];
        for success in [true, false] {
            let mut s = UndoState::default();
            complete_history(
                &mut s,
                JobHistoryContext::Redo(copy3(Vec::new(), None)),
                success,
                Some(info.clone()),
            );
            let (_, undo_paths) = target_paths(&s.undo_stack[0].record, HistoryDirection::Undo)
                .expect("Copy は対象を持つ");
            assert_eq!(undo_paths, vec![dest_of(2)], "success={success}");
            assert_eq!(
                copy_items(&s.redo_stack[0]),
                vec![(src_of(1), dest_of(1))],
                "success={success}"
            );
        }
    }

    /// #2521: 全項目が既存物へ着地した（結合・上書き）やり直しは、取り消せない変更として `Opaque`
    /// を Undo へ積み、Redo には何も残さない。何も積まないと、直後の `Z` が一つ前の無関係な操作を
    /// 取り消し、Redo に残すと次の `Y` が同じ上書きをやり直す（セルフレビュー medium）。
    #[test]
    fn copy_redo_all_landed_on_existing_records_opaque() {
        let mut info = copy_redo_progress(&[0, 1, 2]);
        info.overwrote = true;
        info.overwritten = (0..3).map(src_of).collect();
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(copy3(Vec::new(), None)),
            true,
            Some(info),
        );
        assert!(s.redo_stack.is_empty());
        assert_eq!(s.undo_stack.len(), 1);
        assert!(matches!(
            s.undo_stack[0].record,
            OperationRecord::Opaque {
                op_type: file_op::COPY_ITEMS
            }
        ));
    }

    /// #2521: 無人モードの［両方残す］で降りた子が衝突して別名（`x (2).txt`）に着地したら、次の
    /// `Z` の対象はその着地で、計画上の `x.txt`（利用者の既存ファイル）ではない。次の `Y` の名前も
    /// 着地へそろい、写したタグも着地へ付け替わる。展開した子が後段の作り直し
    /// （`rebuild_copy_landings`）を通ることを固定する。
    #[test]
    fn copy_redo_descended_child_renamed_landing_is_rebuilt() {
        let copied = |p: &Path| TagKeyChange::Copied {
            to: path_key(p),
            tags: Vec::new(),
        };
        let planned = dest_of(0).join("x.txt");
        let landed = dest_of(0).join("x (2).txt");
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            tag_changes: vec![copied(&planned)],
            tag_spans: Some(vec![1, 0, 0]),
            ..copy3(Vec::new(), None)
        };
        let mut info = copy_redo_progress(&[1, 2]);
        info.items.push((src_of(0).join("x.txt"), landed.clone()));
        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
        let done = &s.undo_stack[0];
        let (_, undo_paths) =
            target_paths(&done.record, HistoryDirection::Undo).expect("Copy は対象を持つ");
        assert_eq!(undo_paths, vec![landed.clone(), dest_of(1), dest_of(2)]);
        let OperationRecord::Copy { placements, .. } = &done.record else {
            panic!("Copy が返るべき");
        };
        assert_eq!(
            placements
                .dest_names
                .get(&src_of(0).join("x.txt"))
                .map(String::as_str),
            Some("x (2).txt")
        );
        assert_eq!(done.tag_changes, vec![copied(&landed)]);
    }

    /// #2521: 展開した項目のタグの写しは、運んだ子の配下のものだけを子ごとの区切りで Undo へ
    /// 積む。降りたフォルダー自身（利用者の既存フォルダー）とスキップした子（`y.txt`。利用者の
    /// 既存ファイル）への写しは捨てる——当てると利用者の物にタグが付く。
    #[test]
    fn copy_redo_descended_tags_only_on_carried_children() {
        let copied = |p: &Path| TagKeyChange::Copied {
            to: path_key(p),
            tags: Vec::new(),
        };
        let folder = dest_of(0);
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            tag_changes: vec![
                copied(&folder),
                copied(&folder.join("x.txt")),
                copied(&folder.join("y.txt")),
                copied(&folder.join("sub\\z.txt")),
                copied(&dest_of(1)),
            ],
            tag_spans: Some(vec![4, 1, 0]),
            ..copy3(Vec::new(), None)
        };
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(entry),
            true,
            Some(copy_redo_descended_progress(&["x.txt", "sub"])),
        );
        let done = &s.undo_stack[0];
        assert_eq!(
            done.tag_changes,
            vec![
                copied(&folder.join("x.txt")),
                copied(&folder.join("sub\\z.txt")),
                copied(&dest_of(1)),
            ]
        );
        assert_eq!(done.tag_spans, Some(vec![1, 1, 1, 0]));
    }

    /// #2514: ［スキップ］で分けた成功でも、写したタグは済んだ側だけを着地へ直して当て、区切りを
    /// 保って Undo へ積む。スキップした項目の写しは Redo 側に残る（利用者のファイルへ当てない）。
    #[test]
    fn copy_redo_skip_retargets_tags_only_on_the_done_side() {
        let copied = |p: &Path| TagKeyChange::Copied {
            to: path_key(p),
            tags: Vec::new(),
        };
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            tag_changes: (0..3).map(|i| copied(&dest_of(i))).collect(),
            tag_spans: Some(vec![1, 1, 1]),
            ..copy3(Vec::new(), None)
        };
        let landed = PathBuf::from("C:\\dst\\a1 (2).txt");
        let mut info = copy_redo_progress(&[0, 2]);
        info.items[0].1 = landed.clone();
        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
        let done = &s.undo_stack[0];
        assert_eq!(done.tag_changes, vec![copied(&landed), copied(&dest_of(2))]);
        assert_eq!(done.tag_spans, Some(vec![1, 1]));
        let rest = &s.redo_stack[0];
        assert_eq!(rest.tag_changes, vec![copied(&dest_of(1))]);
        assert_eq!(rest.tag_spans, Some(vec![1]));
    }

    /// #2514: やり直しが別名（`a2 (2).txt`）に着地したら、次の Undo の対象は着地のパスになり、
    /// 前向きの配置の名前も着地へそろう（次の `Y` がまた `a2.txt` を狙って利用者のファイルと
    /// 衝突しない）。他の項目の配置はそのまま。
    #[test]
    fn copy_redo_landing_under_another_name_is_rebuilt_to_the_landing() {
        let mut info = copy_redo_progress(&[0, 1, 2]);
        info.items[1].1 = PathBuf::from("C:\\dst\\a2 (2).txt");
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(copy3(Vec::new(), None)),
            true,
            Some(info),
        );
        assert!(s.redo_stack.is_empty());
        let (_, undo_paths) = target_paths(&s.undo_stack[0].record, HistoryDirection::Undo)
            .expect("Copy は対象を持つ");
        assert_eq!(
            undo_paths,
            vec![dest_of(0), PathBuf::from("C:\\dst\\a2 (2).txt"), dest_of(2)]
        );
        let OperationRecord::Copy { placements, .. } = &s.undo_stack[0].record else {
            panic!("Copy が返るべき");
        };
        assert_eq!(
            placements.dest_names.get(&src_of(1)).map(String::as_str),
            Some("a2 (2).txt")
        );
        assert_eq!(
            placements.dest_names.get(&src_of(2)).map(String::as_str),
            Some("n3.txt")
        );
        assert!(!placements.dest_names.contains_key(&src_of(0)));
    }

    /// #2514: やり直しが別名に着地したら、写したタグを着地のキーへ当て、Undo へ積む変更も同じ
    /// ものにする。記録どおり `a2.txt` へ当てると、利用者の同名ファイルに写しのタグが付く。
    #[test]
    fn copy_redo_retargets_copied_tags_to_the_actual_landing() {
        let copied = |p: &Path| TagKeyChange::Copied {
            to: path_key(p),
            tags: Vec::new(),
        };
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            tag_changes: (0..3).map(|i| copied(&dest_of(i))).collect(),
            tag_spans: Some(vec![1, 1, 1]),
            ..copy3(Vec::new(), None)
        };
        let mut info = copy_redo_progress(&[0, 1, 2]);
        let landed = PathBuf::from("C:\\dst\\a2 (2).txt");
        info.items[1].1 = landed.clone();
        let expected = vec![copied(&dest_of(0)), copied(&landed), copied(&dest_of(2))];
        assert_eq!(history_tag_changes(&entry, false, Some(&info)), expected);

        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
        assert_eq!(
            s.undo_stack.last().expect("Undo へ積まれる").tag_changes,
            expected
        );
    }

    // ─── #2781 MEGA へコピーしたフォルダーの Redo と配下のタグ ──────────────

    fn dl(src: &str, dest: &str) -> crate::application::job_manager::DescendantLanding {
        crate::application::job_manager::DescendantLanding {
            src: PathBuf::from(src),
            dest: PathBuf::from(dest),
            rel_dir: vec!["Sub".to_string()],
        }
    }

    fn descendant_landings_of(
        entry: &HistoryEntry,
    ) -> HashMap<PathBuf, Vec<crate::application::job_manager::DescendantLanding>> {
        match &entry.record {
            OperationRecord::Copy {
                descendant_landings,
                ..
            } => descendant_landings.clone(),
            _ => panic!("Copy が返るべき"),
        }
    }

    /// `copy3` の記録に配下の着地を持たせる。
    fn with_descendant_landings(
        mut entry: HistoryEntry,
        landings: HashMap<PathBuf, Vec<crate::application::job_manager::DescendantLanding>>,
    ) -> HistoryEntry {
        match &mut entry.record {
            OperationRecord::Copy {
                descendant_landings,
                ..
            } => *descendant_landings = landings,
            _ => panic!("Copy が返るべき"),
        }
        entry
    }

    /// MEGA へコピーした `Sub`（頂点 `OLDTOP01`・子 `OLDFIL01`）の前向きの記録。
    fn mega_copy_entry() -> HistoryEntry {
        let mega_key = |tail: &str| {
            crate::domain::virtual_path::VirtualPath::from_string(&format!(
                "mega://me@example.com/DIRA0001/{tail}"
            ))
            .to_canonical_url()
        };
        HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Copy {
                src_fs: local_fs(),
                dest_fs: local_fs(),
                dest_dir: PathBuf::from("/DIRA0001"),
                items: vec![(
                    PathBuf::from("C:\\src\\Sub"),
                    PathBuf::from("/DIRA0001/OLDTOP01"),
                )],
                placements: ItemPlacements::default(),
                descendant_landings: HashMap::from([(
                    PathBuf::from("C:\\src\\Sub"),
                    vec![dl("C:\\src\\Sub\\a.txt", "/DIRA0001/OLDTOP01/OLDFIL01")],
                )]),
                src_names: Default::default(),
            },
            tag_changes: vec![
                TagKeyChange::Copied {
                    to: mega_key("OLDTOP01"),
                    tags: Vec::new(),
                },
                TagKeyChange::Copied {
                    to: mega_key("OLDTOP01/OLDFIL01"),
                    tags: Vec::new(),
                },
            ],
            tag_spans: Some(vec![2]),
        }
    }

    fn mega_copy_redo_info() -> TransferUndoInfo {
        let mut info = renamed_info(0, true);
        info.items = vec![(
            PathBuf::from("C:\\src\\Sub"),
            PathBuf::from("/DIRA0001/NEWTOP01"),
        )];
        info.descendant_items = HashMap::from([(
            PathBuf::from("C:\\src\\Sub"),
            vec![dl("C:\\src\\Sub\\a.txt", "/DIRA0001/NEWTOP01/NEWFIL01")],
        )]);
        info
    }

    /// #2781: MEGA へコピーしたフォルダーの Redo は作り直すのでハンドルが変わる。頂点は実績の着地、
    /// 配下は記録が控えた前回の着地と今回の着地の対から、新しいハンドルのキーへ付け替える。
    /// 落ちる条件: 記録の `descendant_landings` を読まない（配下が旧キーのまま残骸になる、または
    /// 頂点の接頭辞差し替えで実在しない `…/NEWTOP01/OLDFIL01` になる）。
    #[test]
    fn copy_redo_into_mega_retargets_descendant_tags() {
        let mega_key = |tail: &str| {
            crate::domain::virtual_path::VirtualPath::from_string(&format!(
                "mega://me@example.com/DIRA0001/{tail}"
            ))
            .to_canonical_url()
        };
        let entry = mega_copy_entry();
        let info = mega_copy_redo_info();
        assert_eq!(
            history_tag_changes(&entry, false, Some(&info)),
            vec![
                TagKeyChange::Copied {
                    to: mega_key("NEWTOP01"),
                    tags: Vec::new(),
                },
                TagKeyChange::Copied {
                    to: mega_key("NEWTOP01/NEWFIL01"),
                    tags: Vec::new(),
                },
            ]
        );
    }

    /// #2781: Redo の完了で、記録の配下の着地は今回の着地へ作り直される。
    /// 落ちる条件: 作り直しを忘れる（2 回目の Redo が古い着地から付け替えようとする）。
    #[test]
    fn copy_redo_rebuilds_descendant_landings() {
        let entry = mega_copy_entry();
        let info = mega_copy_redo_info();
        let rebuilt = rebuild_copy_landings(entry.record.clone(), &info);
        let rebuilt = HistoryEntry::from(rebuilt);
        assert_eq!(
            descendant_landings_of(&rebuilt),
            info.descendant_items,
            "記録の配下の着地が今回の着地になる"
        );
        // 実績に現れない項目のエントリはそのまま残る。
        let untouched = rebuild_copy_landings(entry.record.clone(), &renamed_info(0, true));
        assert_eq!(
            descendant_landings_of(&HistoryEntry::from(untouched)),
            descendant_landings_of(&entry)
        );
    }

    /// #2781: 部分分割では、配下の着地は自分の項目の側へ付いていく（Undo の分割・Redo の分割とも）。
    /// 落ちる条件: 分割で `descendant_landings` を落とす／両側に同じものを持たせる。
    #[test]
    fn split_copy_partitions_descendant_landings() {
        let landings = HashMap::from([
            (src_of(0), vec![dl("C:\\src\\a1\\x", "/P/X0")]),
            (src_of(1), vec![dl("C:\\src\\a2\\x", "/P/X1")]),
        ]);
        let only = |i: usize| HashMap::from([(src_of(i), landings[&src_of(i)].clone())]);
        let entry = with_descendant_landings(copy3(Vec::new(), None), landings.clone());

        // Undo: 0 番だけがごみ箱へ送れた。
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, false, Some(&copy_undo_progress(&[0])))
        else {
            panic!("Partial が返るべき");
        };
        assert_eq!(descendant_landings_of(&done), only(0));
        assert_eq!(
            descendant_landings_of(&rest),
            HashMap::from([(src_of(1), landings[&src_of(1)].clone())])
        );

        // Redo: 1 番だけが作り直せた。
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, false, false, Some(&copy_redo_progress(&[1])))
        else {
            panic!("Partial が返るべき");
        };
        assert_eq!(descendant_landings_of(&done), only(1));
        assert_eq!(descendant_landings_of(&rest), only(0));
    }

    // ─── #2784 移動の後始末で消えた出所フォルダーのタグ ─────────────────────

    /// 前向きの後始末（#2029）が消したフォルダー `C:\src\Sub` の付与を落とす変更。
    fn forgotten_folder(tags: Vec<crate::domain::tag::TagId>) -> TagKeyChange {
        TagKeyChange::Forgotten {
            key: path_key(Path::new("C:\\src\\Sub")),
            tags,
        }
    }

    /// #2784: 移動のやり直しは、消えた出所フォルダーの付与を落とさない（戻しが作り直したフォルダーは
    /// やり直しの後も残る）。件数と順序は保ち、付与を空にした変更へ置き換える。当てる変更と、Undo へ
    /// 積み直す変更の両方。
    ///
    /// 落ちる条件: やり直しで `Forgotten` をそのまま当てる（実在するフォルダーのタグが消える）／
    /// 取り除いて区切り `tag_spans` と件数がずれる。
    #[test]
    fn move_redo_keeps_the_tag_of_a_folder_the_undo_recreated() {
        let red = vec![crate::domain::tag::TagId::new("red")];
        let entry = move3(
            vec![
                moved_item(0),
                forgotten_folder(red.clone()),
                moved_item(1),
                moved_item(2),
            ],
            Some(vec![2, 1, 1]),
        );
        let info = move_progress(false, &[0, 1, 2], &[]);
        let expected = vec![
            moved_item(0),
            forgotten_folder(Vec::new()),
            moved_item(1),
            moved_item(2),
        ];
        assert_eq!(history_tag_changes(&entry, false, Some(&info)), expected);

        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
        let pushed = s.undo_stack.last().expect("Undo へ積まれる");
        assert_eq!(pushed.tag_changes, expected);
        assert_eq!(pushed.tag_spans, Some(vec![2, 1, 1]));
    }

    /// #2784: 移動の戻しは消えたフォルダーの付与を記録どおり打ち消す（`revert` で `Copied` に
    /// なり、作り直されたフォルダーへタグが戻る）。
    ///
    /// 落ちる条件: 戻しでも付与を空にする（フォルダーのタグが戻らない）。
    #[test]
    fn move_undo_restores_the_tag_of_a_removed_folder() {
        let red = vec![crate::domain::tag::TagId::new("red")];
        let entry = move3(
            vec![
                moved_item(0),
                forgotten_folder(red),
                moved_item(1),
                moved_item(2),
            ],
            Some(vec![2, 1, 1]),
        );
        let info = move_progress(true, &[0, 1, 2], &[]);
        assert_eq!(
            history_tag_changes(&entry, true, Some(&info)),
            entry.tag_changes
        );
    }

    /// #2784（PR#2793 レビュー P2）: Box など ID 型 FS の出所で消えたフォルダーは、Undo の戻し転送が
    /// 作り直すと新しい ID になる。落としたタグの戻し先（`Forgotten::key`）を、戻し転送が `src_parent`
    /// の下へ同じ階層で作り直した先（`ensured_dirs`）へ付け替える。パス型の消えたフォルダーと、
    /// 作り直した先の分からないフォルダーは記録どおり。
    ///
    /// 落ちる条件: 旧 ID のキーへ戻す（作り直したフォルダーが未タグのまま旧キーが残骸として蘇る）／
    /// やり直しでも付け替える。
    #[test]
    fn move_undo_rekeys_a_removed_flat_id_folder_to_the_recreated_id() {
        let key = |s: &str| VirtualPath::from_string(s).to_canonical_url();
        let red = vec![crate::domain::tag::TagId::new("red")];
        let forgotten = |k: String| TagKeyChange::Forgotten {
            key: k,
            tags: red.clone(),
        };
        let mut entry = move3(
            vec![
                moved_item(0),
                forgotten(key("box://old_sub")),
                forgotten(key("box://old_s")),
                forgotten(path_key(Path::new("C:\\src\\Local"))),
                moved_item(1),
                moved_item(2),
            ],
            Some(vec![4, 1, 1]),
        );
        let OperationRecord::Move { removed_dirs, .. } = &mut entry.record else {
            unreachable!()
        };
        let dir = |path: &str, rel: &[&str]| RemovedDir {
            path: PathBuf::from(path),
            rel_dir: rel.iter().map(|s| s.to_string()).collect(),
        };
        *removed_dirs = vec![
            dir("box://old_sub", &["Sub"]),
            dir("box://old_s", &["Sub", "S"]),
            dir("C:\\src\\Local", &["Local"]),
        ];
        let mut info = move_progress(true, &[0, 1, 2], &[]);
        info.ensured_dirs = HashMap::from([
            (vec!["Sub".to_string()], PathBuf::from("box://new_sub")),
            // 作り直した ID が裸で返る形（#2508 の 2 回目以降の戻しと同じ）。
            (
                vec!["Sub".to_string(), "S".to_string()],
                PathBuf::from("new_s"),
            ),
            (vec!["Local".to_string()], PathBuf::from("C:\\src\\Local")),
        ]);

        assert_eq!(
            history_tag_changes(&entry, true, Some(&info)),
            vec![
                moved_item(0),
                forgotten(key("box://new_sub")),
                forgotten(key("box://new_s")),
                forgotten(path_key(Path::new("C:\\src\\Local"))),
                moved_item(1),
                moved_item(2),
            ]
        );
        // 作り直した先が実績に無ければ記録どおり。
        info.ensured_dirs.clear();
        assert_eq!(
            history_tag_changes(&entry, true, Some(&info)),
            entry.tag_changes
        );
    }

    // ─── #2499 移動の Undo / Redo が別名に着地したときのタグ ─────────────────

    fn path_key(p: &Path) -> String {
        crate::domain::virtual_path::VirtualPath::Physical(p.to_path_buf()).to_canonical_url()
    }

    /// 項目 `i` の付け替え（`src -> dest`）。
    fn moved_item(i: usize) -> TagKeyChange {
        TagKeyChange::Moved {
            from: path_key(&src_of(i)),
            to: path_key(&dest_of(i)),
            tags: Vec::new(),
        }
    }

    fn moved_keys(from: &str, to: &str) -> TagKeyChange {
        TagKeyChange::Moved {
            from: path_key(Path::new(from)),
            to: path_key(Path::new(to)),
            tags: Vec::new(),
        }
    }

    /// #2499: 戻しが `a1 (2).txt` に着地したら、当てる付け替えも積み直す付け替えも着地へ向ける。
    /// 記録どおり `a1.txt` へ当てると、戻し先に利用者が作った同名の `a1.txt` にタグが付き、戻った
    /// 実体からは外れる。着地が計画どおりの項目（1・2 番）はそのまま。
    #[test]
    fn move_undo_retargets_tags_to_the_actual_landing() {
        let entry = move3(
            vec![moved_item(0), moved_item(1), moved_item(2)],
            Some(vec![1, 1, 1]),
        );
        let info = move_progress(true, &[0, 1, 2], &[(0, "C:\\src\\a1 (2).txt")]);
        let expected = vec![
            moved_keys("C:\\src\\a1 (2).txt", "C:\\dst\\a1.txt"),
            moved_item(1),
            moved_item(2),
        ];
        assert_eq!(history_tag_changes(&entry, true, Some(&info)), expected);

        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Undo(entry), true, Some(info));
        assert_eq!(
            s.redo_stack.last().expect("Redo へ積まれる").tag_changes,
            expected,
            "積み直す付け替えも着地へ向く（次の Redo が着地から運ぶ）"
        );
    }

    /// #2508: Google Drive からローカルへ移した項目の Undo は、戻し転送がクラウドへ作り直すので
    /// ID が変わる（実績の着地は新しい裸の ID）。当てる付け替えも積み直す付け替えも新しい ID の
    /// キーへ向ける——記録どおり旧 ID のキーへ戻すと、戻った実体にタグが付かず旧キーは残骸になる。
    #[test]
    fn move_undo_from_gdrive_rekeys_the_tag_to_the_new_id() {
        let gd_key = |id: &str| {
            crate::domain::virtual_path::VirtualPath::from_string(&format!("gdrive://{id}"))
                .to_canonical_url()
        };
        let landed = PathBuf::from("C:\\dst\\a.txt");
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Move {
                src_fs: Arc::new(MockFileSystem::new(vec![])),
                dest_fs: local_fs(),
                dest_dir: PathBuf::from("C:\\dst"),
                items: vec![(PathBuf::from("gdrive://old_a"), landed.clone())],
                src_parent: PathBuf::from("gdrive://folder"),
                placements: ItemPlacements::default(),
                undo_placements: ItemPlacements::default(),
                acl_snapshots: Vec::new(),
                verify: false,
                src_names: Default::default(),
                removed_dirs: Vec::new(),
            },
            tag_changes: vec![TagKeyChange::Moved {
                from: gd_key("old_a"),
                to: path_key(&landed),
                tags: Vec::new(),
            }],
            tag_spans: Some(vec![1]),
        };
        let mut info = renamed_info(0, false);
        info.items = vec![(landed.clone(), PathBuf::from("new_a"))];
        let expected = vec![TagKeyChange::Moved {
            from: gd_key("new_a"),
            to: path_key(&landed),
            tags: Vec::new(),
        }];
        assert_eq!(history_tag_changes(&entry, true, Some(&info)), expected);

        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Undo(entry), true, Some(info));
        let redo = s.redo_stack.last().expect("Redo へ積まれる");
        assert_eq!(
            redo.tag_changes, expected,
            "積み直す付け替えも新しい ID（次の Redo が新しい ID のキーから外す）"
        );
        assert_eq!(
            move_items(redo),
            vec![(PathBuf::from("new_a"), landed)],
            "前提: 記録も新しい ID へ作り直される（次の戻しの計画上の着地は裸の ID）"
        );
    }

    /// #2531: Google Drive からローカルへ移したフォルダーの Undo は、配下も作り直すので子の ID も
    /// 変わる。子の付け替えは頂点の配下に無いので、ジョブが控えた配下の着地
    /// （`descendant_items`）から新しい ID のキーへ向ける。落ちる条件: 配下の着地を渡さない
    /// （子のタグが旧 ID のキーへ戻って残骸になる）。
    #[test]
    fn move_undo_retargets_descendant_tags_to_new_flat_ids() {
        let gd_key = |id: &str| {
            crate::domain::virtual_path::VirtualPath::from_string(&format!("gdrive://{id}"))
                .to_canonical_url()
        };
        let landed = PathBuf::from("C:\\dst\\Top");
        let child = PathBuf::from("C:\\dst\\Top\\b.txt");
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Move {
                src_fs: Arc::new(MockFileSystem::new(vec![])),
                dest_fs: local_fs(),
                dest_dir: PathBuf::from("C:\\dst"),
                items: vec![(PathBuf::from("gdrive://old_top"), landed.clone())],
                src_parent: PathBuf::from("gdrive://folder"),
                placements: ItemPlacements::default(),
                undo_placements: ItemPlacements::default(),
                acl_snapshots: Vec::new(),
                verify: false,
                src_names: Default::default(),
                removed_dirs: Vec::new(),
            },
            tag_changes: vec![TagKeyChange::Moved {
                from: gd_key("old_b"),
                to: path_key(&child),
                tags: Vec::new(),
            }],
            tag_spans: Some(vec![1]),
        };
        let mut info = renamed_info(0, false);
        info.items = vec![(landed.clone(), PathBuf::from("new_top"))];
        info.descendant_items = HashMap::from([(
            landed,
            vec![crate::application::job_manager::DescendantLanding {
                src: child.clone(),
                dest: PathBuf::from("new_b"),
                rel_dir: vec!["Top".to_string()],
            }],
        )]);
        assert_eq!(
            history_tag_changes(&entry, true, Some(&info)),
            vec![TagKeyChange::Moved {
                from: gd_key("new_b"),
                to: path_key(&child),
                tags: Vec::new(),
            }]
        );
    }

    /// #2764: MEGA からローカルへ移したフォルダーの Undo は、戻し転送が MEGA へ作り直すので頂点も
    /// 配下もハンドルが変わる。頂点は実績の着地、配下は控えた着地から、新しいハンドルのキーへ向ける。
    /// 落ちる条件: 頂点を旧ハンドルのまま／配下を頂点の接頭辞差し替え（`…/NEWTOP01/FILE0002`）で
    /// 済ませる（実在しないキーになる）。
    #[test]
    fn move_undo_retargets_mega_tags_to_new_handles() {
        let mega_key = |tail: &str| {
            crate::domain::virtual_path::VirtualPath::from_string(&format!(
                "mega://me@example.com/DIRA0001/{tail}"
            ))
            .to_canonical_url()
        };
        let landed = PathBuf::from("C:\\dst\\Sub");
        let child = PathBuf::from("C:\\dst\\Sub\\a.txt");
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Move {
                src_fs: Arc::new(MockFileSystem::new(vec![])),
                dest_fs: local_fs(),
                dest_dir: PathBuf::from("C:\\dst"),
                items: vec![(PathBuf::from("/DIRA0001/SUBC0003"), landed.clone())],
                src_parent: PathBuf::from("/DIRA0001"),
                placements: ItemPlacements::default(),
                undo_placements: ItemPlacements::default(),
                acl_snapshots: Vec::new(),
                verify: false,
                src_names: Default::default(),
                removed_dirs: Vec::new(),
            },
            tag_changes: vec![
                TagKeyChange::Moved {
                    from: mega_key("SUBC0003"),
                    to: path_key(&landed),
                    tags: Vec::new(),
                },
                TagKeyChange::Moved {
                    from: mega_key("SUBC0003/FILE0002"),
                    to: path_key(&child),
                    tags: Vec::new(),
                },
            ],
            tag_spans: Some(vec![2]),
        };
        let mut info = renamed_info(0, false);
        info.items = vec![(landed.clone(), PathBuf::from("/DIRA0001/NEWTOP01"))];
        info.descendant_items = HashMap::from([(
            landed.clone(),
            vec![crate::application::job_manager::DescendantLanding {
                src: child.clone(),
                dest: PathBuf::from("/DIRA0001/NEWTOP01/NEWFIL01"),
                rel_dir: vec!["Sub".to_string()],
            }],
        )]);
        assert_eq!(
            history_tag_changes(&entry, true, Some(&info)),
            vec![
                TagKeyChange::Moved {
                    from: mega_key("NEWTOP01"),
                    to: path_key(&landed),
                    tags: Vec::new(),
                },
                TagKeyChange::Moved {
                    from: mega_key("NEWTOP01/NEWFIL01"),
                    to: path_key(&child),
                    tags: Vec::new(),
                },
            ]
        );
    }

    /// #2499: やり直しが `C:\dst\a2 (2).txt` に着地したら、`to` 側を着地へ直して Undo へ積む。
    #[test]
    fn move_redo_retargets_tags_to_the_actual_landing() {
        let entry = move3(
            vec![moved_item(0), moved_item(1), moved_item(2)],
            Some(vec![1, 1, 1]),
        );
        let info = move_progress(false, &[0, 1, 2], &[(1, "C:\\dst\\a2 (2).txt")]);
        let expected = vec![
            moved_item(0),
            moved_keys("C:\\src\\a2.txt", "C:\\dst\\a2 (2).txt"),
            moved_item(2),
        ];
        assert_eq!(history_tag_changes(&entry, false, Some(&info)), expected);

        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
        assert_eq!(
            s.undo_stack.last().expect("Undo へ積まれる").tag_changes,
            expected
        );
    }

    /// #2499: 項目 `a1.txt` の戻しが、同じ記録のもう 1 件の計画上の着地 `a2.txt` の名前に
    /// 着地し、`a2.txt` の戻しは `a2 (2).txt` に着地した。付け替えは連鎖しない——`a1` のタグは
    /// `a2.txt` へ、`a2` のタグは `a2 (2).txt` へ（入れ替わったり両方が `a2 (2).txt` へ寄ったり
    /// しない）。
    #[test]
    fn move_undo_landing_on_another_items_name_does_not_swap_tags() {
        let entry = move3(
            vec![moved_item(0), moved_item(1), moved_item(2)],
            Some(vec![1, 1, 1]),
        );
        let info = move_progress(
            true,
            &[0, 1, 2],
            &[(0, "C:\\src\\a2.txt"), (1, "C:\\src\\a2 (2).txt")],
        );
        assert_eq!(
            history_tag_changes(&entry, true, Some(&info)),
            vec![
                moved_keys("C:\\src\\a2.txt", "C:\\dst\\a1.txt"),
                moved_keys("C:\\src\\a2 (2).txt", "C:\\dst\\a2.txt"),
                moved_item(2),
            ]
        );
    }

    /// #2499（PR#2505 レビュー P2）: 小文字で開いた `c:\work\a.txt` の移動を Undo して、シェルが
    /// 実体の綴り `C:\Work\a (2).txt` へ戻す → Redo（衝突なし）→ 戻し先に `a (2).txt` を作って
    /// もう一度 Undo（`C:\Work\a (3).txt`）。記録は作り直しで実体の綴りになり、タグのキーは
    /// 利用者の綴りのまま——2 回目の Undo でも付け替えが着地へ届く。
    #[test]
    fn move_undo_redo_undo_with_a_differently_spelled_parent_keeps_following_the_landing() {
        let src = PathBuf::from("c:\\work\\a.txt");
        let dest = PathBuf::from("C:\\dst\\a.txt");
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Move {
                src_fs: local_fs(),
                dest_fs: local_fs(),
                dest_dir: PathBuf::from("C:\\dst"),
                items: vec![(src.clone(), dest.clone())],
                src_parent: PathBuf::from("c:\\work"),
                placements: ItemPlacements::default(),
                undo_placements: ItemPlacements::default(),
                acl_snapshots: Vec::new(),
                verify: false,
                src_names: Default::default(),
                removed_dirs: Vec::new(),
            },
            tag_changes: vec![moved_keys("c:\\work\\a.txt", "C:\\dst\\a.txt")],
            tag_spans: Some(vec![1]),
        };
        let info = |from: &Path, to: &str| {
            let mut info = renamed_info(0, false);
            info.items = vec![(from.to_path_buf(), PathBuf::from(to))];
            info
        };
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(entry),
            true,
            Some(info(&dest, "C:\\Work\\a (2).txt")),
        );
        let redo = s.redo_stack.pop().expect("Redo へ積まれる");
        assert_eq!(
            move_items(&redo),
            vec![(PathBuf::from("C:\\Work\\a (2).txt"), dest.clone())],
            "前提: 記録は実体の綴りへ作り直される"
        );
        complete_history(
            &mut s,
            JobHistoryContext::Redo(redo),
            true,
            Some(info(Path::new("C:\\Work\\a (2).txt"), "C:\\dst\\a.txt")),
        );
        let undo = s.undo_stack.pop().expect("Undo へ積まれる");
        complete_history(
            &mut s,
            JobHistoryContext::Undo(undo),
            true,
            Some(info(&dest, "C:\\Work\\a (3).txt")),
        );
        assert_eq!(
            s.redo_stack.last().expect("Redo へ積まれる").tag_changes,
            vec![moved_keys("c:\\work\\a (3).txt", "C:\\dst\\a.txt")]
        );
    }

    /// 移動記録の付随情報（項目・配置・アクセス権の控えのパス）を比べられる形で取り出す。
    #[allow(clippy::type_complexity)]
    fn move_parts(
        entry: &HistoryEntry,
    ) -> (
        Vec<(PathBuf, PathBuf)>,
        HashMap<PathBuf, Vec<String>>,
        HashMap<PathBuf, String>,
        HashMap<PathBuf, Vec<String>>,
        HashMap<PathBuf, String>,
        Vec<PathBuf>,
    ) {
        let OperationRecord::Move {
            items,
            placements,
            undo_placements,
            acl_snapshots,
            ..
        } = &entry.record
        else {
            panic!("Move が返るべき");
        };
        (
            items.clone(),
            placements.rel_dirs.clone(),
            placements.dest_names.clone(),
            undo_placements.rel_dirs.clone(),
            undo_placements.dest_names.clone(),
            acl_snapshots.iter().map(|s| s.path.clone()).collect(),
        )
    }

    /// #2507: 戻し・やり直しの着地が記録と大小文字だけ違う（シェルは実体の綴りで返す）なら、
    /// 同じ着地とみなして記録を作り直さない。別名として扱うと、記録だけが実体の綴りへ書き換わって
    /// タグのキーとずれ、要らない配置の付け替えが走る（`rebuild_copy_landings` と同じ見方）。
    #[test]
    fn move_case_only_landing_keeps_the_record() {
        for (undo, landed) in [(true, "C:\\SRC\\A1.TXT"), (false, "C:\\DST\\A1.TXT")] {
            let original = move_parts(&move3(Vec::new(), None));
            let mut s = UndoState::default();
            let ctx = if undo {
                JobHistoryContext::Undo(move3(Vec::new(), None))
            } else {
                JobHistoryContext::Redo(move3(Vec::new(), None))
            };
            complete_history(
                &mut s,
                ctx,
                true,
                Some(move_progress(undo, &[0, 1, 2], &[(0, landed)])),
            );
            let moved = if undo {
                s.redo_stack.last()
            } else {
                s.undo_stack.last()
            }
            .expect("向こう側へ積まれる");
            assert_eq!(move_parts(moved), original, "undo={undo}");
        }
    }

    /// #2507: 大小文字だけ違う着地では、当てるタグの付け替えも記録どおり（名前の綴りを着地から
    /// 拾ってキーを書き換えない）。
    #[test]
    fn move_case_only_landing_keeps_the_recorded_tag_changes() {
        let entry = move3(
            vec![moved_item(0), moved_item(1), moved_item(2)],
            Some(vec![1, 1, 1]),
        );
        for (undo, landed) in [(true, "C:\\SRC\\A1.TXT"), (false, "C:\\DST\\A1.TXT")] {
            let info = move_progress(undo, &[0, 1, 2], &[(0, landed)]);
            assert_eq!(
                history_tag_changes(&entry, undo, Some(&info)),
                entry.tag_changes,
                "undo={undo}"
            );
        }
    }

    /// #2499: 部分失敗でも、運べた側（`done`）の付け替えを着地へ向けて当てる。運べなかった
    /// 項目の付け替えは元のスタックに記録どおり残る。
    #[test]
    fn partial_move_undo_retargets_only_the_done_tags() {
        let entry = move3(
            vec![moved_item(0), moved_item(1), moved_item(2)],
            Some(vec![1, 1, 1]),
        );
        let info = move_progress(true, &[0, 2], &[(0, "C:\\src\\a1 (2).txt")]);
        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Undo(entry), false, Some(info));
        assert_eq!(
            s.redo_stack[0].tag_changes,
            vec![
                moved_keys("C:\\src\\a1 (2).txt", "C:\\dst\\a1.txt"),
                moved_item(2),
            ]
        );
        assert_eq!(s.undo_stack[0].tag_changes, vec![moved_item(1)]);
    }

    // ─── #2527 移動の Undo / Redo の結合と降下 ───────────────────────────────

    fn move_dir_src() -> PathBuf {
        PathBuf::from("C:\\S\\a")
    }

    fn move_dir_dest() -> PathBuf {
        PathBuf::from("C:\\D\\a")
    }

    /// フォルダー 1 件の移動記録（`C:\S\a -> C:\D\a`）。付随情報は空。
    fn move_dir_entry() -> HistoryEntry {
        OperationRecord::Move {
            src_fs: local_fs(),
            dest_fs: local_fs(),
            dest_dir: PathBuf::from("C:\\D"),
            items: vec![(move_dir_src(), move_dir_dest())],
            src_parent: PathBuf::from("C:\\S"),
            placements: ItemPlacements::default(),
            undo_placements: ItemPlacements::default(),
            acl_snapshots: Vec::new(),
            verify: false,
            src_names: Default::default(),
            removed_dirs: Vec::new(),
        }
        .into()
    }

    /// 実績 `items`（左は送ったパス）と、既存物へ着地した `overwritten` を載せた完了通知。
    fn move_info(items: Vec<(PathBuf, PathBuf)>, overwritten: Vec<PathBuf>) -> TransferUndoInfo {
        let mut info = renamed_info(0, false);
        info.items = items;
        info.overwrote = !overwritten.is_empty();
        info.overwritten = overwritten;
        info
    }

    fn is_move_opaque(entry: &HistoryEntry) -> bool {
        matches!(
            entry.record,
            OperationRecord::Opaque {
                op_type: file_op::MOVE_ITEMS
            }
        )
    }

    type RelDirs = Vec<(PathBuf, Vec<String>)>;

    /// 移動記録の前向きの配置と戻し先の配置（`rel_dirs`）を、キーを並べ替えて取り出す。
    fn move_rel_dirs(entry: &HistoryEntry) -> (RelDirs, RelDirs) {
        let (_, fwd, fwd_names, back, back_names, _) = move_parts(entry);
        assert!(
            fwd_names.is_empty() && back_names.is_empty(),
            "子に dest_names は入れない"
        );
        let sorted = |m: HashMap<PathBuf, Vec<String>>| {
            let mut v: Vec<_> = m.into_iter().collect();
            v.sort();
            v
        };
        (sorted(fwd), sorted(back))
    }

    /// #2527: シェルが既存フォルダーへ無言で結合した移動の Redo（実績は `(S\a, D\a)` で
    /// `overwritten` に `S\a`）は、取り消せない変更。記録の宛先 `D\a` は利用者の既存フォルダーで、
    /// Undo へ移すと次の `Z` が利用者の `D\a\u.txt` まで `S\a` へ運ぶ。`Opaque` を積み、Redo にも
    /// 残さない（次の `Y` が同じ結合をやり直す）。何も積まないと直後の `Z` が無関係な操作を取り消す。
    #[test]
    fn move_redo_merged_into_existing_folder_is_not_undoable() {
        let info = move_info(
            vec![(move_dir_src(), move_dir_dest())],
            vec![move_dir_src()],
        );
        for success in [true, false] {
            let mut s = UndoState::default();
            complete_history(
                &mut s,
                JobHistoryContext::Redo(move_dir_entry()),
                success,
                Some(info.clone()),
            );
            assert_eq!(s.undo_stack.len(), 1, "success={success}");
            assert!(is_move_opaque(&s.undo_stack[0]), "success={success}");
            assert!(s.redo_stack.is_empty(), "success={success}");
        }
    }

    /// FS 跨ぎの移動記録（#2532）。出所はローカル、宛先はローカルでない FS（`as_shell_actionable()`
    /// が `None`、WebDAV 等のサーバーパス）。項目は `(S\a, /D/a)` と `(S\b, /D/b)`。
    fn cross_fs_move_entry() -> HistoryEntry {
        let dest_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        assert!(
            dest_fs.as_shell_actionable().is_none(),
            "宛先がローカルでない前提"
        );
        OperationRecord::Move {
            src_fs: local_fs(),
            dest_fs,
            dest_dir: PathBuf::from("/D"),
            items: vec![
                (PathBuf::from("C:\\S\\a"), PathBuf::from("/D/a")),
                (PathBuf::from("C:\\S\\b"), PathBuf::from("/D/b")),
            ],
            src_parent: PathBuf::from("C:\\S"),
            placements: ItemPlacements::default(),
            undo_placements: ItemPlacements::default(),
            acl_snapshots: Vec::new(),
            verify: false,
            src_names: Default::default(),
            removed_dirs: Vec::new(),
        }
        .into()
    }

    /// #2532: FS 跨ぎの移動のやり直しで、2 項目のうち `S\a` だけが既存フォルダー `/D/a` へ結合した
    /// （ストリーミング経路が `overwritten` に出所を積む）。結合した項目だけが記録から外れ、
    /// 新しく運んだ `S\b` は Undo へ移る。落ちる条件: FS 跨ぎの実績で着地の突き合わせを外す
    /// （`/D/a` が Undo に載り、次の `Z` が利用者の中身ごと `S\a` へ運ぶ）／全体を `Opaque` に倒す
    /// （取り消せる `S\b` まで Undo できなくなる）。
    #[test]
    fn cross_fs_move_redo_drops_only_the_landed_item() {
        let info = move_info(
            vec![
                (PathBuf::from("C:\\S\\a"), PathBuf::from("/D/a")),
                (PathBuf::from("C:\\S\\b"), PathBuf::from("/D/b")),
            ],
            vec![PathBuf::from("C:\\S\\a")],
        );
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(cross_fs_move_entry()),
            true,
            Some(info),
        );
        assert_eq!(s.undo_stack.len(), 1);
        assert_eq!(
            move_items(&s.undo_stack[0]),
            vec![(PathBuf::from("C:\\S\\b"), PathBuf::from("/D/b"))]
        );
        assert!(s.redo_stack.is_empty());
    }

    /// #2532: Undo の向き。戻し転送（宛先 FS → ローカル）の出所は記録の宛先なので、ストリーミング
    /// 経路が `overwritten` に積むのは `/D/a`（送った側）で、戻し先 `S\a` に利用者が置いた物へ
    /// 結合している。両項目とも結合なら Redo には `Opaque` を積み、Undo には残さない。落ちる条件:
    /// Undo の向きで送った側（宛先パス）との突き合わせを外す（次の `Y` が利用者の `S\a` の中身まで
    /// `/D` へ運ぶ）。
    #[test]
    fn cross_fs_move_undo_landed_into_existing_source_is_not_redoable() {
        let info = move_info(
            vec![
                (PathBuf::from("/D/a"), PathBuf::from("C:\\S\\a")),
                (PathBuf::from("/D/b"), PathBuf::from("C:\\S\\b")),
            ],
            vec![PathBuf::from("/D/a"), PathBuf::from("/D/b")],
        );
        for success in [true, false] {
            let mut s = UndoState::default();
            complete_history(
                &mut s,
                JobHistoryContext::Undo(cross_fs_move_entry()),
                success,
                Some(info.clone()),
            );
            assert_eq!(s.redo_stack.len(), 1, "success={success}");
            assert!(is_move_opaque(&s.redo_stack[0]), "success={success}");
            assert!(s.undo_stack.is_empty(), "success={success}");
        }
    }

    /// #2527: 2 項目のうち結合した 1 件（`S\a`）だけが記録から外れ、普通に運べた項目は Undo へ移る。
    #[test]
    fn move_redo_drops_only_the_merged_item() {
        let mut entry = move_dir_entry();
        let OperationRecord::Move { items, .. } = &mut entry.record else {
            panic!("Move が返るべき");
        };
        items.push((PathBuf::from("C:\\S\\b"), PathBuf::from("C:\\D\\b")));
        let info = move_info(
            vec![
                (move_dir_src(), move_dir_dest()),
                (PathBuf::from("C:\\S\\b"), PathBuf::from("C:\\D\\b")),
            ],
            vec![move_dir_src()],
        );
        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
        assert_eq!(
            move_items(&s.undo_stack[0]),
            vec![(PathBuf::from("C:\\S\\b"), PathBuf::from("C:\\D\\b"))]
        );
        assert!(s.redo_stack.is_empty());
    }

    /// 降りた Redo の実績（`S\a` 自身は載らず、配下の子だけが載る）。
    fn move_redo_descended_info(children: &[&str]) -> TransferUndoInfo {
        move_info(
            children
                .iter()
                .map(|c| (move_dir_src().join(c), move_dir_dest().join(c)))
                .collect(),
            Vec::new(),
        )
    }

    /// #2527: 無人モードの Redo が衝突したフォルダーへ降りて子を運んだ。記録は運んだ子へ展開して
    /// Undo へ積む——`(S\a, D\a)` のままだと、次の `Z` が利用者の既存フォルダー `D\a` を中身ごと
    /// `S\a` へ運ぶ。子の配置は次の `Y` / `Z` が同じ場所へ運ぶよう `a`（`sub`）のセグメントを持つ
    /// （前向きは出所キー、戻し先は宛先キー）。Redo には何も残さない。
    #[test]
    fn move_redo_descended_folder_expands_to_moved_children() {
        let info = move_redo_descended_info(&["x.txt", "sub\\y.txt"]);
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(move_dir_entry()),
            true,
            Some(info),
        );
        assert!(s.redo_stack.is_empty());
        let done = &s.undo_stack[0];
        let x = (move_dir_src().join("x.txt"), move_dir_dest().join("x.txt"));
        let y = (
            move_dir_src().join("sub\\y.txt"),
            move_dir_dest().join("sub\\y.txt"),
        );
        assert_eq!(move_items(done), vec![x.clone(), y.clone()]);
        let rel = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let (fwd, back) = move_rel_dirs(done);
        let sorted = |mut v: RelDirs| {
            v.sort();
            v
        };
        assert_eq!(
            fwd,
            sorted(vec![
                (x.0.clone(), rel(&["a"])),
                (y.0.clone(), rel(&["a", "sub"]))
            ])
        );
        assert_eq!(
            back,
            sorted(vec![(x.1, rel(&["a"])), (y.1, rel(&["a", "sub"]))])
        );
    }

    /// #2527: フォルダー自身が別の名前で置かれる配置（`dest_names`）なら、子のセグメントはその名前
    /// （前向きは `placements.dest_names`、戻しは `undo_placements.dest_names`）。宛先のパスの末尾は
    /// 使わない——記録の宛先と配置の名前が食い違うときも、次の `Y` / `Z` は配置どおりに運ぶ。
    #[test]
    fn move_redo_descended_keeps_folder_placement_names() {
        let mut entry = move_dir_entry();
        let OperationRecord::Move {
            items,
            placements,
            undo_placements,
            ..
        } = &mut entry.record
        else {
            panic!("Move が返るべき");
        };
        items[0].1 = PathBuf::from("C:\\D\\b (2)");
        placements
            .dest_names
            .insert(move_dir_src(), "b".to_string());
        undo_placements
            .dest_names
            .insert(PathBuf::from("C:\\D\\b (2)"), "a-orig".to_string());
        let info = move_info(
            vec![(
                move_dir_src().join("x.txt"),
                PathBuf::from("C:\\D\\b (2)\\x.txt"),
            )],
            Vec::new(),
        );
        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
        let (fwd, back) = move_rel_dirs(&s.undo_stack[0]);
        assert_eq!(
            fwd,
            vec![(move_dir_src().join("x.txt"), vec!["b".to_string()])]
        );
        assert_eq!(
            back,
            vec![(
                PathBuf::from("C:\\D\\b (2)\\x.txt"),
                vec!["a-orig".to_string()]
            )]
        );
    }

    /// #2527: 降りた先の子が［両方残す］で別名（`x - コピー.txt`）に着地したら、次の `Z` の対象は
    /// その着地で、次の戻し先の名前は元の名前（`x.txt`）。展開した子が後段の作り直し
    /// （`rebuild_move_landings`）を通ることを固定する（配置のキーも着地へ付け替わる）。
    #[test]
    fn move_redo_descended_leaf_renamed_restores_original_name() {
        let landed = move_dir_dest().join("x - コピー.txt");
        let info = move_info(
            vec![(move_dir_src().join("x.txt"), landed.clone())],
            Vec::new(),
        );
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(move_dir_entry()),
            true,
            Some(info),
        );
        let done = &s.undo_stack[0];
        assert_eq!(
            move_items(done),
            vec![(move_dir_src().join("x.txt"), landed.clone())]
        );
        let (_, _, _, back_rel, back_names, _) = move_parts(done);
        assert_eq!(back_names.get(&landed).map(String::as_str), Some("x.txt"));
        assert_eq!(back_rel.get(&landed), Some(&vec!["a".to_string()]));
    }

    /// #2527: 降りて 1 件だけ運び、他の子はスキップした。スキップした子は実績に載らず展開されない
    /// ——記録は運んだ 1 件だけで、Redo には何も残らない（`S\a` を残すと次の `Y` が運び済みの
    /// 子を含めて投入前チェックで破棄される）。
    #[test]
    fn move_redo_descended_skipped_children_stay_out() {
        let info = move_redo_descended_info(&["x.txt"]);
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(move_dir_entry()),
            true,
            Some(info),
        );
        assert_eq!(
            move_items(&s.undo_stack[0]),
            vec![(move_dir_src().join("x.txt"), move_dir_dest().join("x.txt"))]
        );
        assert!(s.redo_stack.is_empty());
    }

    /// #2527: Undo も同型。戻し先 `S\a` に利用者が置いた物があり、シェルが無言で結合した
    /// （実績 `(D\a, S\a)`、`overwritten` に `D\a`）。Redo へ移すと次の `Y` が利用者の `S\a\v.txt`
    /// まで `D` へ運ぶ。`Opaque` を Redo へ積み、Undo には残さない。
    #[test]
    fn move_undo_merged_into_existing_source_is_not_redoable() {
        let info = move_info(
            vec![(move_dir_dest(), move_dir_src())],
            vec![move_dir_dest()],
        );
        for success in [true, false] {
            let mut s = UndoState::default();
            complete_history(
                &mut s,
                JobHistoryContext::Undo(move_dir_entry()),
                success,
                Some(info.clone()),
            );
            assert_eq!(s.redo_stack.len(), 1, "success={success}");
            assert!(is_move_opaque(&s.redo_stack[0]), "success={success}");
            assert!(s.undo_stack.is_empty(), "success={success}");
        }
    }

    /// #2527: Undo が降りた（戻し先の同名フォルダーへ子を運んだ）場合も展開する。子は
    /// `(S\a\x.txt, D\a\x.txt)` で、Redo へ積む。
    #[test]
    fn move_undo_descended_folder_expands_to_moved_children() {
        let info = move_info(
            vec![(move_dir_dest().join("x.txt"), move_dir_src().join("x.txt"))],
            Vec::new(),
        );
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(move_dir_entry()),
            true,
            Some(info),
        );
        assert!(s.undo_stack.is_empty());
        assert_eq!(
            move_items(&s.redo_stack[0]),
            vec![(move_dir_src().join("x.txt"), move_dir_dest().join("x.txt"))]
        );
    }

    /// #2527: 降りた Redo のタグの付け替えは、運んだ子の配下のものだけを Undo へ積む。降りた
    /// フォルダー自身（`S\a -> D\a`）とスキップした子（`skip.txt`）の付け替えは捨てる——当てると
    /// 利用者の既存フォルダー・ファイルにタグが付く。区切りは子ごと（1 件）。当てるタグ
    /// （`follow_tags` が使う `history_tag_changes`）も同じ。
    #[test]
    fn move_redo_descended_partitions_tags_to_children() {
        let moved =
            |from: PathBuf, to: PathBuf| moved_keys(from.to_str().unwrap(), to.to_str().unwrap());
        let x = moved(move_dir_src().join("x.txt"), move_dir_dest().join("x.txt"));
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            tag_changes: vec![
                moved(move_dir_src(), move_dir_dest()),
                x.clone(),
                moved(
                    move_dir_src().join("skip.txt"),
                    move_dir_dest().join("skip.txt"),
                ),
            ],
            tag_spans: Some(vec![3]),
            ..move_dir_entry()
        };
        let info = move_redo_descended_info(&["x.txt"]);
        let applied = history_applied_tag_changes(&entry, false, true, Some(&info));
        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
        let done = &s.undo_stack[0];
        assert_eq!(done.tag_changes, vec![x]);
        assert_eq!(done.tag_spans, Some(vec![1]));
        assert_eq!(applied, done.tag_changes);
    }

    /// `S\a -> D\a` の移動記録に、フォルダー自身と配下 `x.txt` の付け替えを 1 項目ぶん載せたもの。
    fn move_dir_entry_with_tags() -> (HistoryEntry, Vec<TagKeyChange>) {
        let moved =
            |from: PathBuf, to: PathBuf| moved_keys(from.to_str().unwrap(), to.to_str().unwrap());
        let changes = vec![
            moved(move_dir_src(), move_dir_dest()),
            moved(move_dir_src().join("x.txt"), move_dir_dest().join("x.txt")),
        ];
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            tag_changes: changes.clone(),
            tag_spans: Some(vec![2]),
            ..move_dir_entry()
        };
        (entry, changes)
    }

    /// #2527（セルフレビュー medium）: 結合した項目は記録に載せないが、中身は実際に運ばれている。
    /// 今回の完了では付け替えを当てる——当てないと、運んだ `x.txt` のタグがもう無い `S\a\x.txt` の
    /// キーに残る。記録（Undo に積んだ `Opaque`）には残さない。Undo 向きの結合も同じ。
    #[test]
    fn move_merged_item_tags_follow_the_moved_content() {
        let (entry, changes) = move_dir_entry_with_tags();
        let redo = move_info(
            vec![(move_dir_src(), move_dir_dest())],
            vec![move_dir_src()],
        );
        assert_eq!(
            history_applied_tag_changes(&entry, false, true, Some(&redo)),
            changes
        );
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(entry.clone()),
            true,
            Some(redo),
        );
        assert!(s.undo_stack[0].tag_changes.is_empty());

        let undo = move_info(
            vec![(move_dir_dest(), move_dir_src())],
            vec![move_dir_dest()],
        );
        assert_eq!(
            history_applied_tag_changes(&entry, true, true, Some(&undo)),
            changes
        );
    }

    /// #2527: 結合した項目と普通に運べた項目が混ざっても、当てるのは両方のぶん（運べた項目は記録
    /// 経由、結合した項目は記録の外から）。区切りが整合しなければ結合した項目のぶんは当てない。
    #[test]
    fn move_merged_item_tags_are_applied_alongside_done_items() {
        let (mut entry, changes) = move_dir_entry_with_tags();
        let b = moved_keys("C:\\S\\b", "C:\\D\\b");
        let OperationRecord::Move { items, .. } = &mut entry.record else {
            panic!("Move が返るべき");
        };
        items.push((PathBuf::from("C:\\S\\b"), PathBuf::from("C:\\D\\b")));
        entry.tag_changes.push(b.clone());
        entry.tag_spans = Some(vec![2, 1]);
        let info = move_info(
            vec![
                (move_dir_src(), move_dir_dest()),
                (PathBuf::from("C:\\S\\b"), PathBuf::from("C:\\D\\b")),
            ],
            vec![move_dir_src()],
        );
        let mut want = vec![b.clone()];
        want.extend(changes);
        assert_eq!(
            history_applied_tag_changes(&entry, false, true, Some(&info)),
            want
        );
        entry.tag_spans = None;
        assert!(history_applied_tag_changes(&entry, false, true, Some(&info)).is_empty());
    }

    /// #2527（セルフレビュー medium）: 降りた Redo は子ごとに権限を調整し、調整前の控えを子の出所
    /// キーで実績に積む。展開した記録へ写さないと、次の `Z` で子の権限が戻らない。降りたフォルダー
    /// 自身の控え（記録側）と、展開しなかった子の控えは載せない。
    #[test]
    fn move_redo_descended_carries_the_children_acl_snapshots() {
        let snapshot = |p: PathBuf| crate::domain::acl::AclSnapshot {
            path: p,
            acl: Vec::new(),
            protected: true,
        };
        let mut entry = move_dir_entry();
        let OperationRecord::Move { acl_snapshots, .. } = &mut entry.record else {
            panic!("Move が返るべき");
        };
        acl_snapshots.push(snapshot(move_dir_src()));
        let mut info = move_redo_descended_info(&["x.txt"]);
        info.acl_snapshots = vec![
            snapshot(move_dir_src().join("x.txt")),
            snapshot(PathBuf::from("C:\\elsewhere\\z.txt")),
        ];
        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
        let OperationRecord::Move { acl_snapshots, .. } = &s.undo_stack[0].record else {
            panic!("Move が返るべき");
        };
        let paths: Vec<&PathBuf> = acl_snapshots.iter().map(|s| &s.path).collect();
        assert_eq!(paths, vec![&move_dir_src().join("x.txt")]);
    }

    // ─── #2366 リネームの Undo / Redo が FS へ運ぶ意図 ──────────────────────

    /// `perform_undo` / `perform_redo` で `record` を走らせ、FS の `rename_batch` が受け取った
    /// 意図を返す。単独リネームも `RenameJob` が `rename_batch` 1 件として走らせるので同じ
    /// 観測点で見える。
    fn intents_after(
        record: impl FnOnce(Arc<MockFileSystem>) -> OperationRecord,
        redo: bool,
    ) -> Vec<crate::domain::file_system::RenameIntent> {
        let (mut state, _cfg) = make_window_state();
        let window = HWND(std::ptr::null_mut());
        state.services.job_manager = Some(JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        // 投入前判定（`targets_present`）が対象の実在を見るので、記録に出てくるパスは置いておく。
        let fs = Arc::new(
            MockFileSystem::new(vec![
                "C:\\d\\dot.",
                "C:\\d\\dot._x",
                "C:\\d\\old1.txt",
                "C:\\d\\old2.txt",
                "C:\\d\\new1.txt",
                "C:\\d\\new2.txt",
            ])
            .shell_actionable(),
        );
        let record = record(fs.clone());
        if redo {
            state.ui.undo.redo_stack.push(record.into());
            UndoController::perform_redo(&mut state, window);
        } else {
            state.ui.undo.undo_stack.push(record.into());
            UndoController::perform_undo(&mut state, window);
        }
        crate::tests::wait::until(
            || !fs.rename_batch_intents().is_empty(),
            "リネームの Undo / Redo ジョブ",
        );
        fs.rename_batch_intents()
    }

    /// #2366: Undo の戻しは `RestoreName`（改名前に実在した名前。異常名でも弾かない）、
    /// Redo は `NewName`。`submit_reverse` に `NewName` を渡すと戻し先の検証で毎回失敗する。
    #[test]
    fn single_rename_undo_restores_and_redo_creates() {
        use crate::domain::file_system::RenameIntent;
        let record = |fs: Arc<MockFileSystem>| OperationRecord::Rename {
            fs,
            old_path: PathBuf::from("C:\\d\\dot."),
            old_name: "dot.".to_string(),
            new_path: PathBuf::from("C:\\d\\dot._x"),
            new_name: "dot._x".to_string(),
        };
        assert_eq!(
            intents_after(record, false),
            vec![RenameIntent::RestoreName]
        );
        assert_eq!(intents_after(record, true), vec![RenameIntent::NewName]);
    }

    /// #2366: 一括リネームも同じ（Undo は `RestoreName`、Redo は `NewName`）。
    #[test]
    fn batch_rename_undo_restores_and_redo_creates() {
        use crate::domain::file_system::RenameIntent;
        let record = |fs: Arc<MockFileSystem>| batch_rename_record(fs);
        assert_eq!(
            intents_after(record, false),
            vec![RenameIntent::RestoreName]
        );
        assert_eq!(intents_after(record, true), vec![RenameIntent::NewName]);
    }

    // ─── #703 perform_undo/perform_redo の in-flight ガード統合テスト ─────────────

    /// `perform_undo`/`perform_redo` を叩くための最小 `WindowState` を組む。
    /// `command_handler` テストの `TestSetup` を踏襲した重量級コンストラクタ。一時ファイルは
    /// config ストアの実体がテスト中に生存する必要があるため呼び出し側で保持する。
    pub(super) fn make_window_state() -> (WindowState, TempConfig) {
        use crate::domain::config::AppConfig;
        use crate::tests::mocks::{CapturingFileOperationNotifier, MockFactory};

        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let config = AppConfig::default();
        let history_manager = Arc::new(crate::application::history_manager::HistoryManager::new());
        let registered_folder_manager =
            Arc::new(crate::application::registered_folder_manager::RegisteredFolderManager::new());
        let config_file = TempConfig::new();
        let config_store = config_file.shared();

        let state = WindowState::new(
            &config,
            fs.clone(),
            fs.clone(), // shell_fs
            None,       // sharepoint_fs
            history_manager,
            registered_folder_manager,
            config_store,
            Box::new(MockFactory),
            vec![], // providers
            Arc::new(crate::application::archive_encoding::ArchiveEncoding::default()),
            Arc::new(crate::application::archive_password::ArchivePassword::new()),
            Arc::new(CapturingFileOperationNotifier::new()),
            Arc::new(crate::application::job_manager::NoopListDirectoryNotifier),
            Arc::new(crate::application::job_manager::NoopTreeExpansionNotifier),
            Arc::new(crate::application::job_manager::NoopRoleResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
            Arc::new(crate::application::job_manager::NoopPreviewReadyNotifier),
            Arc::new(crate::application::job_manager::NoopShortcutResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopDuplicateNameResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopFolderSizeNotifier),
            Arc::new(crate::application::auth_services::AuthServices::new()),
            crate::domain::google_export::ExportFormatCell::default(),
            None, // onedrive_business_fs
            None, // onedrive_personal_fs
            None, // google_drive_fs
            None, // dropbox_fs
            None, // box_fs
        );
        (state, config_file)
    }

    #[test]
    fn perform_undo_is_noop_while_history_job_in_flight() {
        // in-flight な Undo ジョブがある間は、実行可能（Ready）なレコードが先頭にあっても
        // `perform_undo` はガードで即 return し、スタック/pending を一切変更しない（#561/#703）。
        // ガードの early-return を除去すると classify が Ready を返して undo_stack.pop() が走り、
        // 下の `undo_stack` 長の assert が失敗する（退行検出）。
        let (mut state, _cfg) = make_window_state();
        let window = HWND(std::ptr::null_mut());

        // Ready 判定になるレコード（ローカル FS＋new_path 存在の Rename）を先頭へ。
        state
            .ui
            .undo
            .undo_stack
            .push(rename_rec(local_with(vec!["C:\\new.txt"])).into());
        // in-flight な Undo ジョブを pending に登録（ガードのトリガ）。
        state.ui.undo.pending.insert(
            JobId::from_raw(700),
            JobHistoryContext::Undo(opaque().into()),
        );

        UndoController::perform_undo(&mut state, window);

        assert_eq!(
            state.ui.undo.undo_stack.len(),
            1,
            "ガードで no-op のため undo_stack は pop されない"
        );
        assert_eq!(
            state.ui.undo.pending.len(),
            1,
            "新規ジョブは投入されず pending は in-flight ジョブ 1 件のまま"
        );
    }

    #[test]
    fn perform_redo_is_noop_while_history_job_in_flight() {
        // perform_undo と対称。in-flight な履歴ジョブがある間は `perform_redo` もガードで即 return し、
        // redo_stack/pending を変更しない（#561/#703）。ガード除去で redo_stack.pop() が走り失敗する。
        let (mut state, _cfg) = make_window_state();
        let window = HWND(std::ptr::null_mut());

        // Ready 判定になるレコード（Redo は old_path を参照するため old_path 存在の Rename）。
        state
            .ui
            .undo
            .redo_stack
            .push(rename_rec(local_with(vec!["C:\\old.txt"])).into());
        // in-flight な Redo ジョブを pending に登録（ガードのトリガ）。
        state.ui.undo.pending.insert(
            JobId::from_raw(701),
            JobHistoryContext::Redo(opaque().into()),
        );

        UndoController::perform_redo(&mut state, window);

        assert_eq!(
            state.ui.undo.redo_stack.len(),
            1,
            "ガードで no-op のため redo_stack は pop されない"
        );
        assert_eq!(
            state.ui.undo.pending.len(),
            1,
            "新規ジョブは投入されず pending は in-flight ジョブ 1 件のまま"
        );
    }

    /// #1427: 複製の Undo は生成物を**全件**ごみ箱へ送る。
    ///
    /// 1 件目だけ／最後の 1 件だけを消す形へ変えるとここが赤になる。単一複製の頃は `Create` の
    /// Undo が 1 件を消していたので、件数を数えていない実装でも緑になってしまう。
    #[test]
    fn undo_of_a_duplicate_deletes_every_created_item() {
        let (mut state, _cfg) = make_window_state();
        let window = HWND(std::ptr::null_mut());
        state.services.job_manager = Some(JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let created = ["C:\\dir\\a~1.txt", "C:\\dir\\b~1.txt"];
        let fs = Arc::new(MockFileSystem::new(created.to_vec()).shell_actionable());
        state.ui.undo.undo_stack.push(
            OperationRecord::Duplicate {
                fs: fs.clone(),
                items: vec![
                    DuplicateRecordItem {
                        item: dup_item("C:\\dir\\a.txt", "a~1.txt"),
                        created: PathBuf::from(created[0]),
                    },
                    DuplicateRecordItem {
                        item: dup_item("C:\\dir\\b.txt", "b~1.txt"),
                        created: PathBuf::from(created[1]),
                    },
                ],
            }
            .into(),
        );

        UndoController::perform_undo(&mut state, window);

        crate::tests::wait::until(
            || {
                fs.get_calls().iter().any(|c| {
                    matches!(
                        c,
                        crate::tests::mocks::file_system_mock::CallLog::DeleteItems(_)
                    )
                })
            },
            "複製の Undo による削除ジョブ",
        );
        let deleted = fs
            .get_calls()
            .into_iter()
            .find_map(|c| match c {
                crate::tests::mocks::file_system_mock::CallLog::DeleteItems(paths) => Some(paths),
                _ => None,
            })
            .expect("削除ジョブが投入されるべき");
        assert_eq!(
            deleted,
            created.iter().map(PathBuf::from).collect::<Vec<_>>(),
            "生成物を全件ごみ箱へ送ること"
        );
    }

    // ─── 属性/タイムスタンプ一括変更（#939）───────────────────────────────

    fn attr_item(path: &str, old: u32, new: u32) -> AttrChangeItem {
        AttrChangeItem {
            path: PathBuf::from(path),
            old_attributes: old,
            new_attributes: new,
        }
    }

    /// Undo/Redo は `old ^ new`（変えたビット）を mask にしてジョブを組む（#1464）。
    /// mask の外（例: 外部で後から付いた暗号化 E）を古い記録の値で上書きしないため。
    #[test]
    fn attr_undo_redo_entries_carry_changed_bits_as_mask() {
        const H: u32 = 0x2;
        const E: u32 = 0x4000;
        // 隠しを付けた操作（旧: 0 → 新: H）。
        let it = attr_item("C:\\a.txt", 0, H);
        assert_eq!(it.undo_entry(), (PathBuf::from("C:\\a.txt"), 0, H));
        assert_eq!(it.redo_entry(), (PathBuf::from("C:\\a.txt"), H, H));
        // E は触っていないので mask に入らない。
        assert_eq!(it.undo_entry().2 & E, 0);
        assert_eq!(it.redo_entry().2 & E, 0);
    }

    /// 属性は対象が空でなければ可逆。タイムスタンプ側（#1621）と**揃えない**のは意図的。
    ///
    /// 旧属性は必ず実測値（列挙の `dwFileAttributes`）で、`FILE_ATTRIBUTE_NORMAL`（0x80）が
    /// 立つため 0 にはならない（`local_filesystem::tests::enumerated_attributes_are_never_zero`）。
    /// そのうえ 0 を書き戻す Undo も「全属性クリア」という実変更で、日時側のような黙った no-op に
    /// ならない。だから「旧値が空か」を見る判定を足す余地が無い。
    #[test]
    fn set_attributes_undoable_only_when_nonempty() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        // 0x20 = FILE_ATTRIBUTE_ARCHIVE, 0x21 = + READONLY
        let nonempty = OperationRecord::SetAttributes {
            fs: fs.clone(),
            items: vec![attr_item("C:\\a.txt", 0x20, 0x21)],
        };
        assert!(nonempty.is_undoable());

        assert!(
            OperationRecord::SetAttributes {
                fs: fs.clone(),
                items: vec![attr_item("C:\\a.txt", 0, 0x21)],
            }
            .is_undoable(),
            "旧属性 0 も「全属性を落とす」実変更なので可逆のまま（日時側と揃えない）"
        );

        let empty = OperationRecord::SetAttributes { fs, items: vec![] };
        assert!(!empty.is_undoable());
    }

    fn ts(secs: u64) -> Option<std::time::SystemTime> {
        Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
    }

    fn ts_item(path: &str, old: FileTimestamps, new: FileTimestamps) -> TimestampChangeItem {
        TimestampChangeItem {
            path: PathBuf::from(path),
            name: path.to_string(),
            old,
            new,
        }
    }

    fn ts_record(items: Vec<TimestampChangeItem>) -> OperationRecord {
        OperationRecord::UpdateTimestamps {
            fs: Arc::new(MockFileSystem::new(vec![])),
            items,
        }
    }

    /// #1621: 可逆条件は「対象が空でない」だけでは足りず、**変更した種別の旧値がある**こと。
    ///
    /// 旧値の無い項目を可逆と見なすと、Undo は `update_timestamps(None, None, None)` ＝成功扱いの
    /// no-op になり、失敗もエラーも出ないまま履歴だけが 1 段進む（利用者には「取り消した」と見える）。
    /// 変更しなかった種別の旧値は要らない（ジョブが据え置くだけで戻すものが無い）。
    #[test]
    fn update_timestamps_undoable_only_when_changed_kinds_have_old_values() {
        let changed_modified = FileTimestamps {
            modified: ts(200),
            ..Default::default()
        };

        assert!(
            ts_record(vec![ts_item(
                "C:\\a.txt",
                FileTimestamps {
                    modified: ts(100),
                    ..Default::default()
                },
                changed_modified,
            )])
            .is_undoable(),
            "変更した種別の旧値があれば可逆（未変更の created/accessed が None でも構わない）"
        );

        assert!(
            !ts_record(vec![ts_item(
                "C:\\a.txt",
                FileTimestamps::default(),
                changed_modified,
            )])
            .is_undoable(),
            "旧値が無ければ不可（GD が modifiedTime を返さない項目の形）"
        );

        assert!(!ts_record(vec![]).is_undoable(), "対象が空なら不可（#939）");
    }

    /// #1621: 判定は 3 種それぞれに効く。1 種でも旧値が欠ければ可逆と見なさない。
    ///
    /// ローカル FS でも `read_timestamps` は「取得できない種別のみ `None`」を返す契約なので、
    /// 作成/アクセス日時だけが欠ける形は起こりうる。
    #[test]
    fn update_timestamps_old_value_is_required_for_each_kind() {
        let new = FileTimestamps {
            created: ts(10),
            modified: ts(20),
            accessed: ts(30),
        };
        let full_old = FileTimestamps {
            created: ts(1),
            modified: ts(2),
            accessed: ts(3),
        };
        let rec = |old| ts_record(vec![ts_item("C:\\a.txt", old, new)]);

        assert!(rec(full_old).is_undoable(), "3 種とも旧値があれば可逆");

        for (kind, old) in [
            (
                "created",
                FileTimestamps {
                    created: None,
                    ..full_old
                },
            ),
            (
                "modified",
                FileTimestamps {
                    modified: None,
                    ..full_old
                },
            ),
            (
                "accessed",
                FileTimestamps {
                    accessed: None,
                    ..full_old
                },
            ),
        ] {
            assert!(
                !rec(old).is_undoable(),
                "{kind} の旧値が欠けたら可逆と見なしてはならない"
            );
        }
    }

    /// #1621: 1 件でも旧値が欠けたら**操作ごと**不可。
    ///
    /// 欠けた項目だけ落として残りを戻すと、黙って一部を残す点で no-op と同じ不誠実になる。
    /// 記録自体は残るので厳密逆順は保たれ、`Z` は「取り消せません」と返す。
    #[test]
    fn update_timestamps_not_undoable_when_any_item_lacks_its_old_value() {
        let new = FileTimestamps {
            modified: ts(200),
            ..Default::default()
        };
        let with_old = FileTimestamps {
            modified: ts(100),
            ..Default::default()
        };

        assert!(
            ts_record(vec![
                ts_item("C:\\a.txt", with_old, new),
                ts_item("C:\\b.txt", with_old, new),
            ])
            .is_undoable(),
            "全項目に旧値があれば可逆"
        );

        assert!(
            !ts_record(vec![
                ts_item("C:\\a.txt", with_old, new),
                ts_item("C:\\b.txt", FileTimestamps::default(), new),
            ])
            .is_undoable(),
            "2 件中 1 件でも旧値が欠けたら操作ごと不可"
        );
    }

    #[test]
    fn bulk_change_target_paths_are_item_paths_both_directions() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let rec = OperationRecord::SetAttributes {
            fs,
            items: vec![attr_item("C:\\a.txt", 0, 1), attr_item("C:\\b.txt", 0, 2)],
        };
        let expected = vec![PathBuf::from("C:\\a.txt"), PathBuf::from("C:\\b.txt")];
        for dir in [HistoryDirection::Undo, HistoryDirection::Redo] {
            let (_, paths) = target_paths(&rec, dir).expect("bulk change は対象パスを返す");
            assert_eq!(paths, expected);
        }
    }

    /// 失敗・キャンセルで終わった一括変更の実績。ジョブは適用できたパスを載せ、`clean` を偽で返す
    /// （`write_applied_subset`）。
    fn failed_info(paths: &[&str]) -> TransferUndoInfo {
        TransferUndoInfo {
            clean: false,
            ..applied_info(paths)
        }
    }

    /// 全件適用できたときの実績（`TransferUndoInfo`）。一括変更は `(path, path)` 対で運ぶ。
    fn applied_info(paths: &[&str]) -> TransferUndoInfo {
        TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: paths
                .iter()
                .map(|p| (PathBuf::from(p), PathBuf::from(p)))
                .collect(),
            clean: true,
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
        }
    }

    #[test]
    fn set_attributes_lifecycle_forward_then_undo_then_redo() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let rec = OperationRecord::SetAttributes {
            fs,
            items: vec![attr_item("C:\\a.txt", 0, 1)],
        };
        let mut s = UndoState::default();

        // Forward 成功 → undo_stack へ昇格（Opaque ではなく実レコード）。
        let fwd = JobId::from_raw(940);
        s.pending
            .insert(fwd, JobHistoryContext::ForwardBulkChange(rec));
        s.apply_completion(fwd, true, Some(applied_info(&["C:\\a.txt"])), Vec::new());
        assert_eq!(s.undo_stack.len(), 1);
        assert!(matches!(
            s.undo_stack.last().map(|e| &e.record),
            Some(OperationRecord::SetAttributes { .. })
        ));

        // Undo 成功 → redo_stack へ移動。
        let undo_id = JobId::from_raw(941);
        let popped = s.undo_stack.pop().unwrap();
        s.pending.insert(undo_id, JobHistoryContext::Undo(popped));
        s.apply_completion(undo_id, true, None, Vec::new());
        assert!(s.undo_stack.is_empty());
        assert_eq!(s.redo_stack.len(), 1);

        // Redo 成功 → undo_stack へ戻る。
        let redo_id = JobId::from_raw(942);
        let popped = s.redo_stack.pop().unwrap();
        s.pending.insert(redo_id, JobHistoryContext::Redo(popped));
        s.apply_completion(redo_id, true, None, Vec::new());
        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn bulk_change_records_only_applied_subset_on_partial_failure() {
        // 3 件投入し 2 件だけ適用できて失敗したケース。**失敗でも**適用済み 2 件だけを記録する。
        // 記録しないと部分変更が履歴に残らず次の Undo が 1 つ前の操作を取り消し、全件記録すると
        // 適用されなかった項目まで Redo で変更してしまう（#939）。
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let rec = OperationRecord::SetAttributes {
            fs,
            items: vec![
                attr_item("C:\\a.txt", 0, 1),
                attr_item("C:\\b.txt", 0, 1),
                attr_item("C:\\c.txt", 0, 1),
            ],
        };
        let mut s = UndoState::default();
        let id = JobId::from_raw(950);
        s.pending
            .insert(id, JobHistoryContext::ForwardBulkChange(rec));

        s.apply_completion(
            id,
            false,
            Some(applied_info(&["C:\\a.txt", "C:\\b.txt"])),
            Vec::new(),
        );

        assert_eq!(s.undo_stack.len(), 1, "失敗でも適用済み分は記録する");
        match s.undo_stack.last().map(|e| &e.record) {
            Some(OperationRecord::SetAttributes { items, .. }) => {
                let paths: Vec<&PathBuf> = items.iter().map(|i| &i.path).collect();
                assert_eq!(
                    paths,
                    vec![&PathBuf::from("C:\\a.txt"), &PathBuf::from("C:\\b.txt")],
                    "適用できた 2 件だけに絞られる"
                );
            }
            other => panic!("unexpected record: {}", other.is_some()),
        }
    }

    #[test]
    fn bulk_change_records_nothing_when_no_item_applied() {
        // 1 件も適用できていなければ実変更が無いので記録しない（古い Undo を塞がない）。
        let rec = ts_record(vec![ts_item(
            "C:\\a.txt",
            FileTimestamps {
                modified: ts(100),
                ..Default::default()
            },
            FileTimestamps {
                modified: ts(200),
                ..Default::default()
            },
        )]);
        let mut s = UndoState::default();
        let id = JobId::from_raw(951);
        s.pending
            .insert(id, JobHistoryContext::ForwardBulkChange(rec));

        s.apply_completion(id, false, Some(applied_info(&[])), Vec::new());

        assert!(s.undo_stack.is_empty());
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn bulk_change_cancelled_keeps_applied_subset_undoable() {
        // 途中キャンセル（成功扱いでない完了）でも適用済み分は取り消せる（#939）。
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let rec = OperationRecord::SetAttributes {
            fs,
            items: vec![attr_item("C:\\a.txt", 0, 1), attr_item("C:\\b.txt", 0, 1)],
        };
        let mut s = UndoState::default();
        // 既存の redo 系列は新たな前向き変更で無効化される。
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(952);
        s.pending
            .insert(id, JobHistoryContext::ForwardBulkChange(rec));

        s.apply_completion(id, false, Some(applied_info(&["C:\\a.txt"])), Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.undo_stack[0].is_undoable());
        assert!(s.redo_stack.is_empty(), "実変更があったので redo は無効化");
    }

    /// 一括変更の記録が持つ項目のパス（`SetAttributes` / `UpdateTimestamps`）。
    fn bulk_change_paths(record: &OperationRecord) -> Vec<PathBuf> {
        match record {
            OperationRecord::SetAttributes { items, .. } => {
                items.iter().map(|i| i.path.clone()).collect()
            }
            OperationRecord::UpdateTimestamps { items, .. } => {
                items.iter().map(|i| i.path.clone()).collect()
            }
            OperationRecord::RotateImages { items, .. } => items.clone(),
            _ => panic!("一括変更の記録ではない"),
        }
    }

    /// a / b / c の 3 件を持つ属性・タイムスタンプの一括変更記録。
    fn bulk_change_records_abc() -> Vec<OperationRecord> {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let paths = ["C:\\a.txt", "C:\\b.txt", "C:\\c.txt"];
        let old = FileTimestamps {
            modified: ts(100),
            ..Default::default()
        };
        let new = FileTimestamps {
            modified: ts(200),
            ..Default::default()
        };
        vec![
            OperationRecord::SetAttributes {
                fs,
                items: paths.iter().map(|p| attr_item(p, 0, 1)).collect(),
            },
            ts_record(paths.iter().map(|p| ts_item(p, old, new)).collect()),
            // 画像の回転（#2016）も同じ「適用できたパスの (p, p)」で分ける。
            OperationRecord::RotateImages {
                fs: Arc::new(MockFileSystem::new(vec![])),
                items: paths.iter().map(PathBuf::from).collect(),
                turn: crate::application::image_rotate::QuarterTurn::Clockwise,
            },
        ]
    }

    /// 画像の回転（#2016）の前向き: 回せた分だけに絞り、向きはそのまま持つ。1 件も回せなければ
    /// 積まない。落ちる条件: 無劣化で回せず触らなかった項目まで Undo で逆へ回す／向きを落とす。
    #[test]
    fn rotate_images_records_only_rotated_items_with_the_turn() {
        use crate::application::image_rotate::QuarterTurn;
        let rec = OperationRecord::RotateImages {
            fs: local_fs(),
            items: vec![PathBuf::from("C:\\a.jpg"), PathBuf::from("C:\\b.jpg")],
            turn: QuarterTurn::CounterClockwise,
        };
        let mut s = UndoState::default();
        let id = JobId::from_raw(2016);
        s.pending
            .insert(id, JobHistoryContext::ForwardBulkChange(rec.clone()));
        s.apply_completion(id, true, Some(applied_info(&["C:\\b.jpg"])), Vec::new());
        match s.undo_stack.last().map(|e| &e.record) {
            Some(OperationRecord::RotateImages { items, turn, .. }) => {
                assert_eq!(items, &vec![PathBuf::from("C:\\b.jpg")]);
                assert_eq!(*turn, QuarterTurn::CounterClockwise);
            }
            _ => panic!("回転の記録が積まれていない"),
        }
        assert!(s.undo_stack[0].is_undoable());

        let mut s = UndoState::default();
        let id = JobId::from_raw(2017);
        s.pending
            .insert(id, JobHistoryContext::ForwardBulkChange(rec));
        s.apply_completion(id, true, Some(applied_info(&[])), Vec::new());
        assert!(s.undo_stack.is_empty(), "1 件も回せなければ積まない");
    }

    /// 回転の Undo / Redo は**成功で返っても**実績で分ける（セルフレビュー M1）。外部で向きの
    /// タグや形式が変わって回らなかった項目は失敗に数えられず、全体を移すと回っていない項目が
    /// 向こうの記録に載る。落ちる条件: 成功のときに `Whole` を返す。
    #[test]
    fn rotate_images_undo_redo_splits_even_on_success() {
        use crate::application::image_rotate::QuarterTurn;
        let entry = HistoryEntry::from(OperationRecord::RotateImages {
            fs: local_fs(),
            items: vec![PathBuf::from("C:\\a.jpg"), PathBuf::from("C:\\b.jpg")],
            turn: QuarterTurn::Clockwise,
        });
        let info = applied_info(&["C:\\a.jpg"]);
        for undo in [true, false] {
            let HistoryOutcome::Partial { done, rest } =
                split_history_outcome(&entry, undo, true, Some(&info))
            else {
                panic!("成功でも実績で分ける（undo = {undo}）");
            };
            assert_eq!(
                bulk_change_paths(&done.record),
                vec![PathBuf::from("C:\\a.jpg")]
            );
            assert_eq!(
                bulk_change_paths(&rest.record),
                vec![PathBuf::from("C:\\b.jpg")]
            );
        }
        let all = applied_info(&["C:\\a.jpg", "C:\\b.jpg"]);
        assert!(matches!(
            split_history_outcome(&entry, true, true, Some(&all)),
            HistoryOutcome::Whole
        ));
    }

    /// 書き戻しは実ファイルへの `ReplaceFileW` なので、ローカル FS の記録だけが可逆。
    #[test]
    fn rotate_images_undoable_only_locally_and_when_nonempty() {
        use crate::application::image_rotate::QuarterTurn;
        let rec = |fs, items: Vec<PathBuf>| OperationRecord::RotateImages {
            fs,
            items,
            turn: QuarterTurn::Clockwise,
        };
        assert!(rec(local_fs(), vec![PathBuf::from("C:\\a.jpg")]).is_undoable());
        assert!(!rec(local_fs(), vec![]).is_undoable());
        assert!(
            !rec(
                Arc::new(MockFileSystem::new(vec![])),
                vec![PathBuf::from("C:\\a.jpg")]
            )
            .is_undoable()
        );
    }

    #[test]
    fn bulk_change_undo_redo_partial_failure_splits_done_and_rest() {
        // #2675: 一括変更の Undo / Redo が b だけで失敗し a と c が適用できたら、a と c を向こう側、
        // b を元の側へ分ける。全体を元へ戻すと、動いた a と c がどの記録にも載らない。
        let info = failed_info(&["C:\\a.txt", "C:\\c.txt"]);
        for record in bulk_change_records_abc() {
            for undo in [true, false] {
                let entry = HistoryEntry::from(record.clone());
                let HistoryOutcome::Partial { done, rest } =
                    split_history_outcome(&entry, undo, false, Some(&info))
                else {
                    panic!("部分失敗は分ける（undo = {undo}）");
                };
                assert_eq!(
                    bulk_change_paths(&done.record),
                    vec![PathBuf::from("C:\\a.txt"), PathBuf::from("C:\\c.txt")],
                    "適用できた a と c が向こう側（undo = {undo}）"
                );
                assert_eq!(
                    bulk_change_paths(&rest.record),
                    vec![PathBuf::from("C:\\b.txt")],
                    "失敗した b が元の側（undo = {undo}）"
                );
            }
        }
    }

    #[test]
    fn bulk_change_undo_redo_failure_with_none_or_all_done_is_unchanged_or_whole() {
        // 0 件は従来どおり記録全体を元へ（`Unchanged`）、全件は全体を向こうへ（`Whole`）。
        let none = failed_info(&[]);
        let all = failed_info(&["C:\\a.txt", "C:\\b.txt", "C:\\c.txt"]);
        for record in bulk_change_records_abc() {
            for undo in [true, false] {
                let entry = HistoryEntry::from(record.clone());
                assert!(
                    matches!(
                        split_history_outcome(&entry, undo, false, Some(&none)),
                        HistoryOutcome::Unchanged
                    ),
                    "0 件は Unchanged（undo = {undo}）"
                );
                assert!(
                    matches!(
                        split_history_outcome(&entry, undo, false, Some(&all)),
                        HistoryOutcome::Whole
                    ),
                    "全件は Whole（undo = {undo}）"
                );
            }
        }
    }

    #[test]
    fn bulk_change_partial_undo_redo_moves_done_across_stacks() {
        // #2675: Redo が一部だけ通ったら、やり直せた分が Undo スタックへ積まれ、次の `Z` が
        // 1 つ前の操作でなくそれを取り消す。Undo の一部成功も対称に、戻せた分が Redo へ。
        let info = failed_info(&["C:\\a.txt", "C:\\c.txt"]);
        for record in bulk_change_records_abc() {
            // Redo の部分成功。
            let mut s = UndoState::default();
            s.undo_stack.push(opaque().into()); // 一括変更より前の操作。
            let id = JobId::from_raw(2675);
            s.pending.insert(
                id,
                JobHistoryContext::Redo(HistoryEntry::from(record.clone())),
            );
            s.apply_completion(id, false, Some(info.clone()), Vec::new());
            assert_eq!(
                s.undo_stack.len(),
                2,
                "やり直せた分が Undo スタックの先頭へ"
            );
            assert_eq!(
                bulk_change_paths(&s.undo_stack[1].record),
                vec![PathBuf::from("C:\\a.txt"), PathBuf::from("C:\\c.txt")]
            );
            assert_eq!(s.redo_stack.len(), 1);
            assert_eq!(
                bulk_change_paths(&s.redo_stack[0].record),
                vec![PathBuf::from("C:\\b.txt")]
            );

            // Undo の部分成功。
            let mut s = UndoState::default();
            let id = JobId::from_raw(2676);
            s.pending
                .insert(id, JobHistoryContext::Undo(HistoryEntry::from(record)));
            s.apply_completion(id, false, Some(info.clone()), Vec::new());
            assert_eq!(s.redo_stack.len(), 1, "戻せた分が Redo スタックへ");
            assert_eq!(
                bulk_change_paths(&s.redo_stack[0].record),
                vec![PathBuf::from("C:\\a.txt"), PathBuf::from("C:\\c.txt")]
            );
            assert_eq!(
                s.undo_stack.len(),
                1,
                "戻せなかった分が Undo スタックに残る"
            );
            assert_eq!(
                bulk_change_paths(&s.undo_stack[0].record),
                vec![PathBuf::from("C:\\b.txt")]
            );
        }
    }

    // ─── #1079 新規ファイル作成（完了時にレコード確定） ──────────────────────

    fn pending_create(fs: Arc<dyn FileSystem>) -> PendingCreateFile {
        PendingCreateFile {
            fs,
            parent: PathBuf::from("C:\\dir"),
            base_name: "New File".to_string(),
        }
    }

    /// ジョブが載せた `(親ディレクトリ, 生成物の実パス)` の実績。
    fn created_info(created: &str) -> TransferUndoInfo {
        TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: vec![(PathBuf::from("C:\\dir"), PathBuf::from(created))],
            clean: true,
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
        }
    }

    /// 一意名の解決がワーカースレッドへ移っても、Undo は生成物を特定できること（#541 の要件）。
    /// 特定するのは合成パスではなく **FS が返した実パス**。
    #[test]
    fn create_file_record_uses_path_reported_by_job() {
        let rec = build_create_file_record(
            pending_create(local_fs()),
            Some(created_info("C:\\dir\\New File (2)")),
        );
        match &rec {
            OperationRecord::Create {
                created,
                name,
                kind,
                ..
            } => {
                assert_eq!(created, &PathBuf::from("C:\\dir\\New File (2)"));
                assert_eq!(name, "New File (2)", "Redo 用の名前は実パス由来");
                assert!(
                    matches!(kind, CreateKind::File { parent } if parent == &PathBuf::from("C:\\dir"))
                );
            }
            _ => panic!("Create が返るべき"),
        }
        assert!(rec.is_undoable(), "ローカル FS の生成は取り消せるべき");
    }

    /// id 系クラウド（Box/GD）では実パスが id になる。`dir.join(name)` で合成していた旧実装は
    /// `box://0\New File` という無効パスを記録していた（#774 / #1079）。
    #[test]
    fn create_file_record_keeps_id_based_path_intact() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let rec = build_create_file_record(
            PendingCreateFile {
                fs,
                parent: PathBuf::from("box://0"),
                base_name: "New File".to_string(),
            },
            Some(TransferUndoInfo {
                virtual_trash_fs: None,
                trash_gone: Vec::new(),
                removed_sources: Default::default(),
                ensured_dirs: Default::default(),
                virtual_trashed: Vec::new(),
                links: Default::default(),
                items: vec![(PathBuf::from("box://0"), PathBuf::from("box://12345"))],
                clean: true,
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
            }),
        );
        match &rec {
            OperationRecord::Create { created, .. } => {
                assert_eq!(created, &PathBuf::from("box://12345"));
            }
            _ => panic!("Create が返るべき"),
        }
    }

    /// 実績が取れなければ生成物を特定できないので `Opaque` にとどめる。**記録は落とさない**
    /// ——落とすと履歴に穴が空き、次の `Z` が 1 つ前の操作を取り消す。
    #[test]
    fn create_file_without_outcome_records_opaque() {
        let rec = build_create_file_record(pending_create(local_fs()), None);
        assert!(matches!(
            rec,
            OperationRecord::Opaque {
                op_type: crate::application::job_manager::file_op::CREATE_FILE
            }
        ));
        assert!(!rec.is_undoable());
    }

    #[test]
    fn create_file_success_pushes_record_and_clears_redo() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(1079);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardCreateFile(pending_create(local_fs())),
        );

        assert!(s.apply_completion(
            id,
            true,
            Some(created_info("C:\\dir\\New File")),
            Vec::new()
        ));

        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.undo_stack[0].is_undoable());
        assert!(s.redo_stack.is_empty(), "前向き操作で redo 系列は無効化");
    }

    /// Redo（再作成）で別名になったら、レコードの `created` も追随すること（#1079）。
    ///
    /// Undo と Redo の間にユーザーが同名ファイルを作っていると、一意名の解決はジョブ側なので
    /// 生まれるのは `New File (2)`。追随しないと次の `Z` が**ユーザーのファイルの方**を
    /// ごみ箱へ送る。
    #[test]
    fn create_file_redo_follows_the_newly_resolved_name() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1081);
        let record = OperationRecord::Create {
            fs: local_fs(),
            created: PathBuf::from("C:\\dir\\New File"),
            name: "New File".to_string(),
            kind: CreateKind::File {
                parent: PathBuf::from("C:\\dir"),
            },
        };
        s.pending.insert(id, JobHistoryContext::Redo(record.into()));

        // 再作成では既存の "New File" を避けて "New File (2)" が生まれた。
        s.apply_completion(
            id,
            true,
            Some(created_info("C:\\dir\\New File (2)")),
            Vec::new(),
        );

        match &s.undo_stack[0].record {
            OperationRecord::Create { created, name, .. } => {
                assert_eq!(created, &PathBuf::from("C:\\dir\\New File (2)"));
                assert_eq!(name, "New File (2)");
            }
            _ => panic!("Create が返るべき"),
        }
    }

    /// 実績を載せない完了で Redo レコードを取り落とさないこと。`Opaque` へ落とすと、まだ
    /// 生きている Undo 対象が履歴から消える。
    #[test]
    fn create_file_redo_without_outcome_keeps_original_record() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1082);
        s.pending.insert(
            id,
            JobHistoryContext::Redo(
                OperationRecord::Create {
                    fs: local_fs(),
                    created: PathBuf::from("C:\\dir\\New File"),
                    name: "New File".to_string(),
                    kind: CreateKind::File {
                        parent: PathBuf::from("C:\\dir"),
                    },
                }
                .into(),
            ),
        );

        s.apply_completion(id, true, None, Vec::new());

        match &s.undo_stack[0].record {
            OperationRecord::Create { created, .. } => {
                assert_eq!(created, &PathBuf::from("C:\\dir\\New File"));
            }
            _ => panic!("元の Create が保たれるべき"),
        }
    }

    /// 作成に失敗したら生成物は無いので何も積まない（`Z` が存在しないパスを消しにいかない）。
    #[test]
    fn create_file_failure_records_nothing() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1080);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardCreateFile(pending_create(local_fs())),
        );

        assert!(s.apply_completion(id, false, None, Vec::new()));

        assert!(s.undo_stack.is_empty());
        assert!(s.redo_stack.is_empty());
    }

    // ─── 仮想ごみ箱（#1434）───────────────────────────────────────────

    /// 退避の実績を載せた削除の完了通知。`virtual_trashed` は `(元パス, 退避先)`。
    fn virtual_delete_info(
        virtual_trashed: &[(&str, &str)],
        local: Arc<dyn FileSystem>,
    ) -> TransferUndoInfo {
        TransferUndoInfo {
            virtual_trashed: virtual_trashed
                .iter()
                .map(|(s, t)| (PathBuf::from(s), PathBuf::from(t)))
                .collect(),
            virtual_trash_fs: Some(crate::application::job_manager::SourceFs(local)),
            trash_gone: Vec::new(),
            deleted_paths: virtual_trashed
                .iter()
                .map(|(s, _)| PathBuf::from(s))
                .collect(),
            clean: true,
            changed_any: true,
            ..Default::default()
        }
    }

    fn virtual_delete_record(
        fs: Arc<dyn FileSystem>,
        local: Arc<dyn FileSystem>,
        items: &[(&str, &str)],
    ) -> OperationRecord {
        OperationRecord::Delete {
            fs,
            paths: items.iter().map(|(s, _)| PathBuf::from(s)).collect(),
            names: items
                .iter()
                .map(|(s, _)| name_of(Path::new(s), String::new()))
                .collect(),
            trash_paths: Vec::new(),
            virtual_trash: Some(VirtualTrashRecord {
                local_fs: local,
                items: items
                    .iter()
                    .map(|(s, t)| (PathBuf::from(s), PathBuf::from(t)))
                    .collect(),
            }),
        }
    }

    /// ごみ箱能力の無い FS の削除でも、退避できた分は可逆な記録になり、記録は退避できた分へ
    /// 絞られる。退避の材料を捨てる（取り消せない）・投入した全件を載せる、で落ちる。
    #[test]
    fn build_delete_record_virtual_items_are_undoable_without_shell() {
        let remote: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let local: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        assert!(remote.as_shell_actionable().is_none());
        let pd = PendingDelete {
            fs: Some(remote.clone()),
            paths: vec![PathBuf::from("/r/a.txt"), PathBuf::from("/r/locked.txt")],
            names: vec!["a.txt".into(), "locked.txt".into()],
        };
        let rec = build_delete_record(
            pd,
            Some(virtual_delete_info(
                &[("/r/a.txt", "C:\\vt\\e\\0\\a.txt")],
                local,
            )),
        );
        match &rec {
            OperationRecord::Delete {
                paths,
                names,
                trash_paths,
                virtual_trash: Some(v),
                ..
            } => {
                assert_eq!(paths, &vec![PathBuf::from("/r/a.txt")]);
                assert_eq!(names, &vec!["a.txt".to_string()]);
                assert!(trash_paths.is_empty());
                assert_eq!(
                    v.items,
                    vec![(
                        PathBuf::from("/r/a.txt"),
                        PathBuf::from("C:\\vt\\e\\0\\a.txt")
                    )]
                );
            }
            _ => panic!("退避の材料を持つ Delete になるべき"),
        }
        assert!(rec.is_undoable(), "ごみ箱能力が無くても退避分は戻せる");
    }

    /// 戻し転送で［スキップ］された項目（成功で返る）は Undo 側に残し、戻せた分だけを Redo 側へ
    /// 移す。全体を移す（残った項目が取り消せなくなる）で落ちる。
    #[test]
    fn virtual_delete_undo_splits_skipped_items_even_on_success() {
        let remote: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let local: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let entry = history(virtual_delete_record(
            remote,
            local,
            &[
                ("/r/a.txt", "C:\\vt\\e\\0\\a.txt"),
                ("/r/b.txt", "C:\\vt\\e\\0\\b.txt"),
            ],
        ));
        let info = TransferUndoInfo {
            items: vec![(
                PathBuf::from("/r/a.txt"),
                PathBuf::from("C:\\vt\\e\\0\\a.txt"),
            )],
            changed_any: true,
            clean: true,
            ..Default::default()
        };
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, true, Some(&info))
        else {
            panic!("戻せた分と残りに分かれるべき");
        };
        let paths_of = |e: &HistoryEntry| match &e.record {
            OperationRecord::Delete {
                paths,
                virtual_trash: Some(v),
                ..
            } => (paths.clone(), v.items.len()),
            _ => panic!("Delete のまま"),
        };
        assert_eq!(paths_of(&done), (vec![PathBuf::from("/r/a.txt")], 1));
        assert_eq!(paths_of(&rest), (vec![PathBuf::from("/r/b.txt")], 1));
    }

    /// 投入前の存在確認は**退避先**で行う（期限切れで掃除された退避単位の記録は破棄する）。
    /// 元の FS（リモート）で確かめる・確かめない、で落ちる。
    #[test]
    fn virtual_delete_undo_checks_the_trash_copy_on_the_local_fs() {
        let remote: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let local: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let rec = virtual_delete_record(
            remote,
            local.clone(),
            &[("/r/a.txt", "C:\\vt\\e\\0\\a.txt")],
        );
        let (fs, paths) = target_paths(&rec, HistoryDirection::Undo).expect("確かめる対象");
        assert!(Arc::ptr_eq(fs, &local), "退避先の FS で確かめる");
        assert_eq!(paths, vec![PathBuf::from("C:\\vt\\e\\0\\a.txt")]);
        assert!(
            !targets_present(&rec, HistoryDirection::Undo),
            "退避先に無ければ不在"
        );
    }

    /// `Z` は退避先から元の場所へ戻すジョブを投入する。シェルの `restore_items` へ回す・
    /// 何も投入しない、で落ちる。
    #[test]
    fn undo_virtual_delete_dispatches_restore_virtual_trash() {
        let (mut state, _cfg) = make_window_state();
        let window = HWND(std::ptr::null_mut());
        state.services.job_manager = Some(JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let dir = tempfile::tempdir().unwrap();
        let trash = dir.path().join("e").join("0").join("a.txt");
        std::fs::create_dir_all(trash.parent().unwrap()).unwrap();
        std::fs::write(&trash, b"hi").unwrap();
        let remote = Arc::new(MockFileSystem::new(vec![]));
        let local: Arc<dyn FileSystem> =
            Arc::new(crate::infrastructure::local_filesystem::LocalFileSystem::new());
        state.ui.undo.undo_stack.push(
            virtual_delete_record(
                remote.clone(),
                local,
                &[("/r/a.txt", trash.to_str().unwrap())],
            )
            .into(),
        );

        UndoController::perform_undo(&mut state, window);

        crate::tests::wait::until(
            || remote.get_write_data(Path::new("/r/a.txt")).is_some(),
            "退避先からの戻し",
        );
        assert_eq!(
            remote.get_write_data(Path::new("/r/a.txt")).as_deref(),
            Some(&b"hi"[..])
        );
        assert!(
            !remote.get_calls().iter().any(|c| matches!(
                c,
                crate::tests::mocks::file_system_mock::CallLog::RestoreItems(_)
            )),
            "シェルの復元へは回さない"
        );
    }

    /// 別名に着地した戻し（［両方残す］）は、やり直しの対象を**着地したパス**へ付け替えて
    /// Redo 側へ移す。元パス（利用者が残した既存物）のまま移す、で落ちる。
    #[test]
    fn virtual_delete_undo_relands_the_redo_target_on_a_renamed_restore() {
        let remote: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let local: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let trash = PathBuf::from("C:/vt/e/0/a.txt");
        let entry = history(virtual_delete_record(
            remote,
            local,
            &[("/r/a.txt", trash.to_str().unwrap())],
        ));
        let info = TransferUndoInfo {
            items: vec![(PathBuf::from("/r/a~1.txt"), trash)],
            changed_any: true,
            clean: true,
            ..Default::default()
        };
        let HistoryOutcome::Rewritten { done } =
            split_history_outcome(&entry, true, true, Some(&info))
        else {
            panic!("付け替えた記録で Redo 側へ移るべき");
        };
        match &done.record {
            OperationRecord::Delete { paths, names, .. } => {
                assert_eq!(paths, &vec![PathBuf::from("/r/a~1.txt")]);
                assert_eq!(names, &vec!["a~1.txt".to_string()]);
            }
            _ => panic!("Delete のまま"),
        }
    }
}
