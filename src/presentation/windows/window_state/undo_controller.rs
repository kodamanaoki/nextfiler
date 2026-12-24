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
use crate::application::job_manager::{JobId, JobManager, SourceProbe, TransferUndoInfo};
use crate::application::tag_follow::{self, TagFollowPlan, TagKeyChange};
use crate::domain::FileSystem;
use crate::domain::file_system::{
    DescendedPlacement, FileTimestamps, TransferSource, is_same_filesystem,
};
use crate::domain::fs_boundary_path::boundary_name;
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
    /// The base name passed at submission (`new-file-default-name`). Used as a fallback when the
    /// display name cannot be derived from the real path (id-based clouds).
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
///
/// The results are gone through once, by source, and not once for each item (PR #3499 review).
fn duplicate_actuals<'a, 'i>(
    items: impl IntoIterator<Item = &'i crate::application::job_manager::DuplicateItem>,
    created: &'a [(PathBuf, PathBuf)],
) -> Vec<Option<&'a PathBuf>> {
    let results = created.iter().inspect(|_| {
        #[cfg(test)]
        tag_follow::comparisons::count();
    });
    let mut by_source: HashMap<&Path, std::collections::VecDeque<&PathBuf>> = HashMap::new();
    for (source, at) in results {
        by_source.entry(source).or_default().push_back(at);
    }
    items
        .into_iter()
        .map(|item| by_source.get_mut(item.source.as_path())?.pop_front())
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
/// name. A file system that does not carry the actual destination (`undo_info` is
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
            new_name: name_of(actual, new_name),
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
    let landed_below = info.landings_below();
    let all_noted = notes_every_arrival(&src_fs, &dest_fs);
    for (src, dest) in &mut items {
        let Some(at) = actual.get(src.as_path()) else {
            continue;
        };
        // The landings of the descendants are also replaced with this time's (#2781). They are
        // replaced even for an item with the same landing — so that the next Redo does not try to
        // re-point from the old landings. The renamed ones of a path-based end too (#3451).
        // A child that did not arrive this time keeps its noted pair (#3461, PR #3464 review): its
        // change stays in the record for a later Redo, and only this pair ties that key to the
        // source (an ID or a handle, a renamed name). The key goes along with the item
        // (`retarget_redone_copy`), so the pair does too (#3468).
        let mut landed = landed_below.get(src).cloned().unwrap_or_default();
        let left: Vec<_> = descendant_landings
            .get(src)
            .map(|previous| pairs_left(previous, &landed, info, all_noted, at))
            .unwrap_or_default()
            .into_iter()
            .map(|pair| crate::application::job_manager::DescendantLanding {
                dest: moved_with_item(&pair.dest, dest, at),
                ..pair.clone()
            })
            .collect();
        landed.extend(left);
        if landed.is_empty() {
            descendant_landings.remove(src);
        } else {
            descendant_landings.insert(src.clone(), landed);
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

/// Whether the job notes every arrival below an item copied from `src_fs` to `dest_fs`, and not only the
/// renamed ones, because the keys of one of them go by identity (`job_manager::records_descendants`).
fn notes_every_arrival(src_fs: &Arc<dyn FileSystem>, dest_fs: &Arc<dyn FileSystem>) -> bool {
    [src_fs, dest_fs]
        .iter()
        .any(|fs| crate::application::job_manager::keys_go_by_identity(fs.as_ref()))
}

/// Those of `previous`, the noted pairs below an item of a copy, whose child did not arrive in the Redo
/// that landed the item at `at` with the pairs `landed` below it (#3468).
///
/// Where every arrival is noted (`all_noted`, [`notes_every_arrival`]), those are all without a pair now.
/// Elsewhere a child without one normally arrived under its own name, so only those that the job found
/// gone from the source.
fn pairs_left<'a>(
    previous: &'a [crate::application::job_manager::DescendantLanding],
    landed: &[crate::application::job_manager::DescendantLanding],
    info: &TransferUndoInfo,
    all_noted: bool,
    at: &Path,
) -> Vec<&'a crate::application::job_manager::DescendantLanding> {
    if !all_noted && info.gone_sources.is_empty() {
        return Vec::new();
    }
    let landed: std::collections::HashSet<&Path> = landed.iter().map(|l| l.src.as_path()).collect();
    let gone: std::collections::HashSet<&Path> = info
        .gone_sources
        .iter()
        .filter(|g| g.is_missing_in(at))
        .map(|g| g.item.path.as_path())
        .collect();
    previous
        .iter()
        .filter(|pair| {
            let src = pair.src.as_path();
            !landed.contains(src) && (all_noted || gone.contains(src))
        })
        .collect()
}

/// `path`, a place below the item landed at `planned`, below its landing `at` instead. As it is where
/// the item landed at the same place, or `path` is not below it (a flat ID).
fn moved_with_item(path: &Path, planned: &Path, at: &Path) -> PathBuf {
    use crate::infrastructure::path_identity::same_path;
    // Rebuilt from the components, so that `/` of a cloud and `\` compare as the same separator.
    let depth = planned.components().count();
    let top: PathBuf = path.components().take(depth).collect();
    if same_path(at, planned) || !same_path(&top, &planned.components().collect::<PathBuf>()) {
        return path.to_path_buf();
    }
    // `join_child` takes text, which would change a local name that is not valid Unicode.
    path.components()
        .skip(depth)
        .fold(at.to_path_buf(), |at, name| match at.is_absolute() {
            true => at.join(name),
            false => crate::domain::fs_boundary_path::join_child(
                &at,
                &name.as_os_str().to_string_lossy(),
            ),
        })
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
        // The names below each item that this transfer carried, which can differ from the record
        // where the forward move gave a child another name (#3451). The landings of the tops below
        // then re-point the prefix as before.
        let tops = items.iter().map(|(src, dest)| {
            if undo {
                (dest.as_path(), src.as_path())
            } else {
                (src.as_path(), dest.as_path())
            }
        });
        let carried = tag_follow::CarriedNames::new(
            info.renamed_below.values().flatten(),
            !undo,
            &info.exact_sent_dirs,
        )
        .below(&entry.tag_changes, tops);
        let mut landings: Vec<tag_follow::MoveLanding> = items
            .iter()
            .zip(item_tag_ranges(entry, items.len()))
            .filter_map(|((src, dest), change_range)| {
                let (sent, planned) = if undo { (dest, src) } else { (src, dest) };
                let at = actual.get(sent.as_path())?;
                // A difference only in letter case is the same landing (the same view as
                // `rebuild_move_landings`. #2507).
                (!crate::infrastructure::path_identity::same_path(at, planned)).then(|| {
                    tag_follow::MoveLanding {
                        planned: planned.clone(),
                        actual: (*at).clone(),
                        change_range,
                    }
                })
            })
            .collect();
        // Descendants restored to a flat-ID cloud (#2531) or MEGA (#2764) are recreated and their
        // IDs / handles change. Re-pointing the top does not fix that, so the landings of the
        // descendants that the job noted are added. The changes of the files that did not go back
        // are left out, so that a carried `a.txt` does not stand in for an `A.txt` left behind
        // (#3401).
        if !info.descendant_items.is_empty() {
            landings.extend(tag_follow::descendant_flat_landings(
                &tag_follow::UnarrivedRows::new(&info.unarrived)
                    .drop_changes(entry.tag_changes.clone(), undo),
                info.descendant_items.values().flatten(),
                !undo,
                &info.exact_sent_dirs,
            ));
        }
        let changes = tag_follow::retarget_move_landings(&carried, &landings, !undo);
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
                    change_range: None,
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
            src_fs,
            dest_fs,
            items,
            descendant_landings,
            ..
        } = &entry.record
    {
        let mut landings = item_landings(entry, items, &actual);
        // A difference only in letter case is the same landing (the same view as
        // `rebuild_copy_landings`; a move does the same).
        landings
            .retain(|l| !crate::infrastructure::path_identity::same_path(&l.actual, &l.planned));
        // Descendants recreated in MEGA (#2781). `Copied` has no key for the departure side, so
        // the previous landing noted by the record and this time's landing are matched by the
        // child's source to make a landing per child.
        let mut below =
            tag_follow::relanded_copy_descendants(descendant_landings, &info.descendant_items);
        // The renamed children of a path-based end (#3451), whose lists name only those: a child
        // that only one of the two runs renamed is on one side only. Where the pairs name every
        // child, one on one side only is one that did not arrive.
        let all_noted = notes_every_arrival(src_fs, dest_fs);
        let tops: Vec<(&Path, &Path, &Path)> = items
            .iter()
            .filter(|(src, _)| !all_noted && !info.descendant_items.contains_key(src))
            .map(|(src, dest)| {
                let now = actual.get(src.as_path()).copied().unwrap_or(dest);
                (src.as_path(), dest.as_path(), now.as_path())
            })
            .collect();
        below.extend(tag_follow::relanded_renamed_copy_descendants(
            &entry.tag_changes,
            descendant_landings,
            &info.renamed_below,
            &tops,
        ));
        // The children that did not arrive this time (#3468), as `rebuild_copy_landings` keeps them.
        let landed_below = info.landings_below();
        let left: Vec<&Path> = items
            .iter()
            .filter_map(|(src, _)| {
                let at = actual.get(src.as_path())?;
                let landed = landed_below.get(src).map_or(&[][..], Vec::as_slice);
                let previous = descendant_landings.get(src)?;
                Some(pairs_left(previous, landed, info, all_noted, at))
            })
            .flatten()
            .map(|pair| pair.dest.as_path())
            .collect();
        return tag_follow::retarget_redone_copy(&entry.tag_changes, landings, below, &left);
    }
    let landing = |from: &Path, depart_name: &str, planned: &str| {
        let actual = Some(boundary_name(actual.get(from)?)).filter(|name| !name.is_empty())?;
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

/// The planned and the actual landing of each of `items` `(sent, planned landing)` that is in the
/// results (`actual`), with its own tag changes in `entry`.
fn item_landings(
    entry: &HistoryEntry,
    items: &[(PathBuf, PathBuf)],
    actual: &HashMap<&Path, &PathBuf>,
) -> Vec<tag_follow::MoveLanding> {
    items
        .iter()
        .zip(item_tag_ranges(entry, items.len()))
        .filter_map(|((sent, planned), change_range)| {
            Some(tag_follow::MoveLanding {
                planned: planned.clone(),
                actual: (*actual.get(sent.as_path())?).clone(),
                change_range,
            })
        })
        .collect()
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
    tag_follow::retarget_duplicates(changes, &duplicate_landing_tops(items, info))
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
///
/// Only what is in the results follows ([`tag_follow::landed_moves`], #3446), also after a
/// cancellation (the owner's decision): a file that was gone from the sending side or whose turn did
/// not come leaves no row that did not arrive, and an unrelated file can have its name.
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
    let OperationRecord::Move { items, .. } = &entry.record else {
        return Vec::new();
    };
    if !spans_ok {
        return Vec::new();
    }
    let actual = actual_index(info);
    let merged = info.merged_index();
    items
        .iter()
        .zip(&fates)
        .zip(slices)
        .filter(|((_, fate), _)| matches!(fate, TransferStepFate::Landed))
        .flat_map(|(((src, dest), _), slice)| {
            let (sent, planned) = if undo { (dest, src) } else { (src, dest) };
            let at = actual.get(sent.as_path()).copied().unwrap_or(planned);
            landed_moves(info, merged.at(sent), slice, sent, (planned, at), undo)
        })
        .collect()
}

/// [`tag_follow::landed_moves`] for the item `sent` of the results, below which `merged` arrived.
fn landed_moves(
    info: &TransferUndoInfo,
    merged: Option<&crate::application::job_manager::MergedArrival>,
    changes: &[TagKeyChange],
    sent: &Path,
    landing: (&Path, &Path),
    undo: bool,
) -> Vec<TagKeyChange> {
    tag_follow::landed_moves(changes, sent, landing, merged, !undo, &info.exact_sent_dirs)
}

/// The children carried out of the opened folder `sent` that landed on an existing item, as
/// `(child, planned landing under arrival)` (#3429).
///
/// When a merge is taken apart because a file and a folder collide inside it (#3409), its children
/// are carried one by one, and one that overwrote a file or merged into a folder is in no record
/// either. An item of the record in its own right is left out: it has its own landing.
fn landed_children(
    info: &TransferUndoInfo,
    sent: &Path,
    arrival: &Path,
    own_items: &std::collections::HashSet<&Path>,
) -> Vec<(PathBuf, PathBuf)> {
    info.overwritten
        .iter()
        .filter(|from| !own_items.contains(from.as_path()))
        .filter_map(|from| {
            let rel = from.strip_prefix(sent).ok()?;
            (!rel.as_os_str().is_empty()).then(|| (from.clone(), arrival.join(rel)))
        })
        .collect()
}

/// The tag changes of the children of an opened folder that landed on an existing item in the Undo /
/// Redo of a move ([`landed_children`], #3429). The entity was moved, so without them the tags would
/// stay on a key that no longer exists.
fn landed_child_move_tag_changes(
    entry: &HistoryEntry,
    undo: bool,
    info: &TransferUndoInfo,
) -> Vec<TagKeyChange> {
    let OperationRecord::Move {
        src_fs,
        dest_fs,
        items,
        ..
    } = &entry.record
    else {
        return Vec::new();
    };
    // As in `move_step_fates`, a folder is opened only between local file systems.
    let local = src_fs.as_shell_actionable().is_some() && dest_fs.as_shell_actionable().is_some();
    if !local || info.move_source_retained || info.overwritten.is_empty() {
        return Vec::new();
    }
    let actual = actual_index(info);
    let merged = info.merged_index();
    let (_, slices) = item_tag_slices(entry, items.len());
    let directed: Vec<(&PathBuf, &PathBuf)> = items
        .iter()
        .map(|(src, dest)| if undo { (dest, src) } else { (src, dest) })
        .collect();
    let own_items = directed.iter().map(|(sent, _)| sent.as_path()).collect();
    let mut out = Vec::new();
    for ((sent, arrival), slice) in directed.into_iter().zip(slices) {
        if actual.contains_key(sent.as_path()) {
            continue;
        }
        for (child, planned) in landed_children(info, sent, arrival, &own_items) {
            let Some(at) = actual.get(child.as_path()) else {
                continue;
            };
            let changes = tag_follow::partition_moves_under(
                slice,
                std::slice::from_ref(&planned),
                &[descended_exact(info, sent, &child, &planned)],
                &[arrived_names(info, &child)],
                !undo,
            )
            .concat();
            let merged = merged.at(&child);
            out.extend(landed_moves(
                info,
                merged,
                &changes,
                &child,
                (&planned, at),
                undo,
            ));
        }
    }
    out
}

/// The tag changes of what landed on an existing item in the Redo of a copy (#3429): the items of the
/// record ([`TransferStepFate::Landed`]) and the children of an opened folder ([`landed_children`]).
///
/// The same as [`landed_move_tag_changes`]: they are put in no record ([`split_copy_redo`]), but the
/// contents were carried, so the tags are copied at this completion only, for the files in the results
/// ([`tag_follow::arrived_copies`]). When the spans are inconsistent, it cannot be decided which
/// changes belong to them, so nothing is applied.
fn landed_copy_tag_changes(entry: &HistoryEntry, info: &TransferUndoInfo) -> Vec<TagKeyChange> {
    let OperationRecord::Copy {
        items,
        descendant_landings,
        ..
    } = &entry.record
    else {
        return Vec::new();
    };
    if info.overwritten.is_empty() {
        return Vec::new();
    }
    let actual = actual_index(info);
    let merged = info.merged_index();
    let arrived = |src: &Path, sent: &Path, planned: &Path, changes: &[TagKeyChange]| {
        let Some(at) = actual.get(sent) else {
            return Vec::new();
        };
        let merged = merged.at(sent);
        tag_follow::arrived_copies(
            changes,
            &tag_follow::CarriedItem {
                sent,
                planned,
                actual: at,
                arrived: merged.map_or(&[], |m| &m.descendants),
                previous: descendant_landings.get(src).map_or(&[], Vec::as_slice),
                only_renamed: merged.is_some_and(|m| m.whole),
            },
            &info.exact_sent_dirs,
        )
    };
    let (_, slices) = item_tag_slices(entry, items.len());
    let own_items = items.iter().map(|(src, _)| src.as_path()).collect();
    let mut out = Vec::new();
    for (((src, dest), fate), slice) in items.iter().zip(copy_step_fates(items, info)).zip(slices) {
        match fate {
            TransferStepFate::Done => {}
            TransferStepFate::Landed => out.extend(arrived(src, src, dest, slice)),
            TransferStepFate::Expanded(_) | TransferStepFate::Rest => {
                for (child, planned) in landed_children(info, src, dest, &own_items) {
                    let changes = tag_follow::partition_copies_under(
                        slice,
                        std::slice::from_ref(&planned),
                        &[descended_exact(info, src, &child, &planned)],
                        &[arrived_names(info, &child)],
                    )
                    .concat();
                    out.extend(arrived(src, &child, &planned, &changes));
                }
            }
        }
    }
    out
}

/// The tag changes of the folders that arrived only in part in the Redo of a copy or the Undo / Redo
/// of a move (`TransferUndoInfo::partly_arrived`, #3444), in the form that `undo` applies.
///
/// Such a folder stays in its record ([`TransferStepFate::Rest`]), because the operation can be tried
/// again, and what arrived is in none. So its tags are copied at this completion only.
///
/// In a folder created anew, the files that did not arrive are left out by their rows, and in the Redo of
/// a copy also those gone from the source (#3475), as for a folder that arrived completely
/// ([`without_unarrived_copies`]). A move has left the latter out already ([`without_gone_moves`]).
fn partly_arrived_tag_changes(
    entry: &HistoryEntry,
    undo: bool,
    info: &TransferUndoInfo,
) -> Vec<TagKeyChange> {
    let no_landings = HashMap::new();
    let (items, descendant_landings) = match &entry.record {
        OperationRecord::Copy {
            items,
            descendant_landings,
            ..
        } if !undo => (items, descendant_landings),
        OperationRecord::Move { items, .. } => (items, &no_landings),
        _ => return Vec::new(),
    };
    if info.partly_arrived.is_empty() {
        return Vec::new();
    }
    let gone_sources = match &entry.record {
        OperationRecord::Copy { .. } => info.gone_sources.as_slice(),
        _ => &[],
    };
    let mut partials = HashMap::new();
    for partial in &info.partly_arrived {
        partials.entry(partial.src.as_path()).or_insert(partial);
    }
    let (_, slices) = item_tag_slices(entry, items.len());
    let partly: Vec<_> = items
        .iter()
        .zip(slices)
        .filter_map(|((src, dest), slice)| {
            let (sent, planned) = if undo { (dest, src) } else { (src, dest) };
            Some((src, planned, slice, *partials.get(sent.as_path())?))
        })
        .collect();
    // Where all that arrived is noted, the rows are not looked at (PR #3496 review).
    let (dests, landings): (Vec<&Path>, Vec<(&Path, &Path)>) = partly
        .iter()
        .filter(|(.., partial)| !partial.paired)
        .map(|(_, planned, _, partial)| {
            let landing = (partial.src.as_path(), planned.as_path());
            (partial.dest.as_path(), landing)
        })
        .unzip();
    let rows = tag_follow::UnarrivedRows::landed_under_each(
        info.unarrived
            .iter()
            .chain(gone_sources.iter().map(|gone| &gone.item)),
        &landings,
        // One restored in time for this item arrived with it (PR #3472 review).
        |row, item| {
            row.checked_sub(info.unarrived.len())
                .is_none_or(|gone| gone_sources[gone].is_missing_in(dests[item]))
        },
    );
    let no_rows = tag_follow::UnarrivedRows::default();
    let mut rows = rows.iter();
    let names = matches!(entry.record, OperationRecord::Move { .. }).then(|| {
        tag_follow::CarriedNames::new(
            info.renamed_below.values().flatten(),
            !undo,
            &info.exact_sent_dirs,
        )
    });
    let mut out = Vec::new();
    for (src, planned, slice, partial) in partly {
        let rows = if partial.paired {
            &no_rows
        } else {
            rows.next().unwrap_or(&no_rows)
        };
        // A child that the forward move renamed comes back under that name here too (#3451): its
        // pair is not in `partial` unless this transfer renamed it again.
        let carried;
        let slice = if let Some(names) = &names {
            carried = names.below(slice, [(partial.src.as_path(), planned.as_path())]);
            carried.as_slice()
        } else {
            slice
        };
        out.extend(tag_follow::partly_arrived_copies(
            slice,
            partial,
            planned,
            descendant_landings.get(src).map_or(&[], Vec::as_slice),
            !undo,
            rows,
            &info.exact_sent_dirs,
        ));
    }
    if undo {
        // An Undo applies the reverse of each change.
        out = out.iter().map(TagKeyChange::revert).collect();
    }
    out
}

/// `entry`, the record of a copy, without the tag changes of the files that the Redo did not bring to
/// the destination (`TransferUndoInfo::unarrived`, #3429). The place of such a file can hold an
/// unrelated file of the same name, or nothing.
///
/// Where the keys of the destination go by identity (MEGA), every arrival below an item is noted, and the
/// key of what did not arrive is a handle that no row spells. So a change is kept only for a noted arrival
/// there, whatever kept the others from arriving (#3468).
///
/// Only what is applied now is narrowed. The record on the stack keeps the changes, so that the next
/// Redo, which can bring the file, copies its tags.
fn without_unarrived_copies(entry: &HistoryEntry, info: &TransferUndoInfo) -> HistoryEntry {
    let OperationRecord::Copy {
        dest_fs,
        items,
        descendant_landings,
        ..
    } = &entry.record
    else {
        return entry.clone();
    };
    if crate::application::job_manager::keys_go_by_identity(dest_fs.as_ref()) {
        return only_noted_arrivals(entry, items, descendant_landings, info);
    }
    if (info.unarrived.is_empty() && info.gone_sources.is_empty()) || entry.tag_changes.is_empty() {
        return entry.clone();
    }
    // A file that was already gone from the source when the Redo ran leaves no row on any route,
    // and the folder created anew holds nothing of that name (#3461). The job asked the source
    // for each of them (`redo_probe_sources`), and those certainly absent are matched like rows,
    // spelled by the landing the record holds for them.
    let gone = gone_at_recorded_landings(info, items, descendant_landings);
    let actual = actual_index(info);
    let landings: Vec<(&Path, &Path)> = items
        .iter()
        .map(|(src, dest)| (src.as_path(), dest.as_path()))
        .collect();
    let rows = tag_follow::UnarrivedRows::landed_under_each(
        info.unarrived.iter().chain(&gone),
        &landings,
        // One restored in time for this item arrived with it (PR #3472 review).
        |row, item| {
            row.checked_sub(info.unarrived.len())
                .is_none_or(|gone| is_gone_from(info, gone, actual.get(landings[item].0).copied()))
        },
    );
    let (spans_ok, slices) = item_tag_slices(entry, items.len());
    let mut narrowed = entry.clone();
    if !spans_ok {
        // It is not known which item a change belongs to, so the rows of every item are looked at.
        narrowed
            .tag_changes
            .retain(|c| !rows.iter().any(|r| r.covers_copy(c)));
        narrowed.tag_spans = None;
        return narrowed;
    }
    narrowed.tag_changes.clear();
    let mut spans = Vec::with_capacity(items.len());
    for (slice, rows) in slices.iter().zip(&rows) {
        let before = narrowed.tag_changes.len();
        narrowed
            .tag_changes
            .extend(slice.iter().filter(|c| !rows.covers_copy(c)).cloned());
        spans.push(narrowed.tag_changes.len() - before);
    }
    narrowed.tag_spans = Some(spans);
    narrowed
}

/// `entry`, the record of a copy to a destination whose keys go by identity, with the tag changes of its
/// `items` and of what arrived below them only ([`tag_follow::copies_of_noted_arrivals`], #3468).
fn only_noted_arrivals(
    entry: &HistoryEntry,
    items: &[(PathBuf, PathBuf)],
    descendant_landings: &HashMap<PathBuf, Vec<crate::application::job_manager::DescendantLanding>>,
    info: &TransferUndoInfo,
) -> HistoryEntry {
    let (spans_ok, slices) = item_tag_slices(entry, items.len());
    let kept = |changes: &[TagKeyChange], (src, dest): &(PathBuf, PathBuf)| {
        tag_follow::copies_of_noted_arrivals(
            changes,
            dest,
            descendant_landings.get(src).map_or(&[], Vec::as_slice),
            info.descendant_items.get(src).map_or(&[], Vec::as_slice),
        )
    };
    let kept: Vec<Vec<TagKeyChange>> = if spans_ok {
        slices
            .iter()
            .zip(items)
            .map(|(slice, item)| kept(slice, item))
            .collect()
    } else {
        // It is not known which item a change belongs to, but a handle is below one item only.
        items
            .iter()
            .map(|item| kept(&entry.tag_changes, item))
            .collect()
    };
    HistoryEntry {
        tag_spans: spans_ok.then(|| kept.iter().map(Vec::len).collect()),
        tag_changes: kept.concat(),
        ..entry.clone()
    }
}

/// Whether the item of the results that landed at `dest` does not hold the gone source number `gone`
/// ([`TransferUndoInfo::gone_sources`]); always for an item that has no result.
fn is_gone_from(info: &TransferUndoInfo, gone: usize, dest: Option<&PathBuf>) -> bool {
    dest.is_none_or(|dest| info.gone_sources[gone].is_missing_in(dest))
}

/// The sources found gone ([`TransferUndoInfo::gone_sources`], #3461), each at or below a child that
/// the record notes under another name (`descendant_landings`, #3451) rewritten so that
/// [`tag_follow::UnarrivedRows::landed_under_each`], which only swaps the item's source for its
/// destination, arrives at that landing (`src\a.txt` noted at `dest\a~1.txt` becomes
/// `src\a~1.txt`). The others are kept as they are. This is the reverse of how
/// [`redo_probe_sources`] turned the landing back into the source.
fn gone_at_recorded_landings(
    info: &TransferUndoInfo,
    items: &[(PathBuf, PathBuf)],
    descendant_landings: &HashMap<PathBuf, Vec<crate::application::job_manager::DescendantLanding>>,
) -> Vec<crate::application::job_manager::UnarrivedItem> {
    // The noted landings by source, with the number of their item: a search through all of them for
    // each gone file would hold up the UI thread (#3492).
    let mut noted: HashMap<&Path, Vec<_>> = HashMap::new();
    for (n, (src, dest)) in items.iter().enumerate() {
        for landing in descendant_landings.get(src).into_iter().flatten() {
            noted
                .entry(landing.src.as_path())
                .or_default()
                .push((n, src, dest, landing));
        }
    }
    info.gone_sources
        .iter()
        .map(|gone| &gone.item)
        .map(|gone| {
            // The first item that has one, and there the deepest, which is the first of `ancestors`.
            let mut respelled: Option<(usize, PathBuf)> = None;
            for above in gone.path.ancestors() {
                for (n, src, dest, landing) in noted.get(above).into_iter().flatten().rev() {
                    if respelled.as_ref().is_some_and(|(first, _)| first <= n) {
                        continue;
                    }
                    let (Ok(rest), Ok(below)) = (
                        gone.path.strip_prefix(&landing.src),
                        landing.dest.strip_prefix(dest),
                    ) else {
                        continue;
                    };
                    // `join("")` would add a separator, so an empty rest is not joined.
                    let at = src
                        .join(below)
                        .components()
                        .chain(rest.components())
                        .collect();
                    respelled = Some((*n, at));
                }
            }
            match respelled {
                // The landing is a name of its own, so it is matched as spelled.
                Some((_, path)) => crate::application::job_manager::UnarrivedItem {
                    exact_components: vec![true; path.components().count()],
                    fs: gone.fs.clone(),
                    path,
                },
                None => gone.clone(),
            }
        })
        .collect()
}

/// The items of a duplicate by their created items, as the record spells them. A search through the
/// items for each tag change would hold up the UI thread (#3492).
struct DuplicateOwners<'a>(HashMap<&'a Path, usize>);

impl<'a> DuplicateOwners<'a> {
    fn new(items: &'a [DuplicateRecordItem]) -> Self {
        Self(
            items
                .iter()
                .enumerate()
                .map(|(n, i)| (i.created.as_path(), n))
                .collect(),
        )
    }

    /// The index of the item whose created item is at or above the path `at` (components compared
    /// exactly; the deepest such item wins). `None` when no item's created item is a prefix of it.
    fn of(&self, at: &Path) -> Option<usize> {
        at.ancestors().find_map(|above| self.0.get(above).copied())
    }
}

/// `entry`, the record of a duplicate, without the tag changes of the files that were already gone
/// from the source when its Redo ran (`TransferUndoInfo::gone_sources`, #3465). The item created
/// anew holds nothing of that name, so the tag would go to a key with no file. Each gone source is
/// carried over to the item's created item (`UnarrivedRows::landed_under_each`), and matched by the case
/// rule the job noted for it.
///
/// Only what is applied now is narrowed. The record on the stack keeps the changes, so that the
/// next Redo, after the file is back, copies its tags (as for a copy, [`without_unarrived_copies`]).
fn without_gone_duplicates(entry: &HistoryEntry, info: &TransferUndoInfo) -> HistoryEntry {
    let OperationRecord::Duplicate { items, .. } = &entry.record else {
        return entry.clone();
    };
    if info.gone_sources.is_empty() || entry.tag_changes.is_empty() {
        return entry.clone();
    }
    let actual = duplicate_actuals(items.iter().map(|i| &i.item), &info.items);
    let landings: Vec<(&Path, &Path)> = items
        .iter()
        .map(|i| (i.item.source.as_path(), i.created.as_path()))
        .collect();
    let rows = tag_follow::UnarrivedRows::landed_under_each(
        info.gone_sources.iter().map(|gone| &gone.item),
        &landings,
        |gone, item| is_gone_from(info, gone, actual[item]),
    );
    let owners = DuplicateOwners::new(items);
    // Each change is matched only against the rows of the item whose created item the record
    // spells at its head (PR #3470 review): `covers_copy` folds case below the destination, so
    // `A\F~1\x.txt` gone would otherwise take the tag of `a\F~1\x.txt`, another product of the
    // same duplicate in a folder that tells case apart. A change under no item as spelled is
    // matched against every item, as before.
    let mut narrowed = entry.clone();
    narrowed.tag_changes.retain(|c| {
        let owner = match c {
            TagKeyChange::Copied { to, .. } => {
                owners.of(&VirtualPath::from_string(to).fs_boundary_path())
            }
            _ => None,
        };
        match owner {
            Some(i) => !rows[i].covers_copy(c),
            None => !rows.iter().any(|r| r.covers_copy(c)),
        }
    });
    // A duplicate does not split its changes by span (`split_duplicate` goes by the created
    // items), so a count that no longer matches is dropped rather than kept.
    narrowed.tag_spans = None;
    narrowed
}

/// `entry`, the record of a move or a rename, without the tag changes of the files that were already
/// gone from the sending side when its Undo / Redo ran (`TransferUndoInfo::gone_sources`, #3467, #3476). Such a file
/// leaves no row, and its key is to stay where restoring it from the Recycle Bin brings it back.
/// `None` for another record, or if nothing was gone.
///
/// Such a change holds its sending side, so it is matched there (the record's `from`, or `to` for an
/// Undo).
///
/// Only what is applied now is narrowed. An item that stays in a record ([`split_move`]) keeps these
/// changes there, so that a later step, after the file is back, takes its tags along (as for a copy,
/// [`without_unarrived_copies`]).
fn without_gone_moves(
    entry: &HistoryEntry,
    undo: bool,
    info: &TransferUndoInfo,
) -> Option<HistoryEntry> {
    let items = moved_items(&entry.record)?;
    let gone = tag_follow::never_carried(info);
    if gone.is_empty() {
        return None;
    }
    let (spans_ok, slices) = item_tag_slices(entry, items.len());
    let kept: Vec<Vec<TagKeyChange>> = if spans_ok {
        slices
            .into_iter()
            .map(|slice| gone.drop_changes(slice.to_vec(), undo))
            .collect()
    } else {
        vec![gone.drop_changes(entry.tag_changes.clone(), undo)]
    };
    Some(HistoryEntry {
        tag_spans: spans_ok.then(|| kept.iter().map(Vec::len).collect()),
        tag_changes: kept.concat(),
        ..entry.clone()
    })
}

/// The changes applied to the tag store on the completion of an Undo / Redo (`follow_tags`). The
/// range is decided by the same [`split_history_outcome`] as `apply_completion` (if only one did,
/// the stack and the tags would drift apart), and the part for the items merged into an existing
/// one (not in a record) is added ([`landed_move_tag_changes`], #2527; [`landed_copy_tag_changes`]
/// and [`landed_child_move_tag_changes`], #3429), and that for the folders that arrived in part
/// ([`partly_arrived_tag_changes`], #3444).
fn history_applied_tag_changes(
    entry: &HistoryEntry,
    undo: bool,
    end: impl Into<JobEnd>,
    undo_info: Option<&TransferUndoInfo>,
) -> Vec<TagKeyChange> {
    let end = end.into();
    // Taken out before anything else, so that no part below carries them (#3467).
    let narrowed = undo_info.and_then(|info| without_gone_moves(entry, undo, info));
    let entry = narrowed.as_ref().unwrap_or(entry);
    let done_changes = |done: &HistoryEntry| match undo_info {
        // The change of a copy has no key of the sending side, so what did not arrive is taken out
        // here, while it is known which item each change belongs to (#3429).
        Some(info) if !undo && matches!(done.record, OperationRecord::Copy { .. }) => {
            history_tag_changes(&without_unarrived_copies(done, info), undo, undo_info)
        }
        // Taken out before the landings are re-pointed, while the keys still spell the record's
        // created items (#3465).
        Some(info) if !undo && matches!(done.record, OperationRecord::Duplicate { .. }) => {
            history_tag_changes(&without_gone_duplicates(done, info), undo, undo_info)
        }
        _ => history_tag_changes(done, undo, undo_info),
    };
    let mut changes = match split_history_outcome(entry, undo, end == JobEnd::Success, undo_info) {
        HistoryOutcome::Whole => done_changes(entry),
        HistoryOutcome::Partial { done, .. } | HistoryOutcome::Rewritten { done } => {
            done_changes(&done)
        }
        HistoryOutcome::Reduced { done, .. } => {
            done.map(|done| done_changes(&done)).unwrap_or_default()
        }
        HistoryOutcome::Unchanged => Vec::new(),
    };
    let Some(info) = undo_info else {
        return changes;
    };
    changes.extend(landed_move_tag_changes(entry, undo, info));
    changes.extend(landed_child_move_tag_changes(entry, undo, info));
    // The owner's decisions: a canceled Redo of a copy tags nothing that merged into an existing item
    // (#3429), but in a move what arrived before the cancellation keeps its tags (#3446).
    if end != JobEnd::Cancelled || matches!(entry.record, OperationRecord::Move { .. }) {
        changes.extend(partly_arrived_tag_changes(entry, undo, info));
        if !undo {
            changes.extend(landed_copy_tag_changes(entry, info));
        }
    }
    // The files that were skipped or failed stay on the sending side, and so do their tags
    // (#3403): under a merged item, the shell reports the folder as carried, and under a carried
    // one a child can still fail. The record holds a single file system per side, so the rows are
    // matched by path alone. What is pushed to the other stack keeps these changes; applying them
    // again later finds the tags already where they point, so the two do not drift apart.
    tag_follow::UnarrivedRows::new(&info.unarrived).drop_changes(changes, undo)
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
                let sent = if undo { dest } else { src };
                let exact: Vec<Vec<bool>> = children
                    .iter()
                    .zip(&tops)
                    .map(|((c_src, c_dest), top)| {
                        descended_exact(info, sent, if undo { c_dest } else { c_src }, top)
                    })
                    .collect();
                let arrived: Vec<&[String]> = children
                    .iter()
                    .map(|(c_src, c_dest)| arrived_names(info, if undo { c_dest } else { c_src }))
                    .collect();
                let groups =
                    tag_follow::partition_moves_under(slice, &tops, &exact, &arrived, !undo);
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

/// What happened to each item of the record in the Redo of a copy. Shared by [`split_copy_redo`] and
/// [`landed_copy_tag_changes`], as [`move_step_fates`] is for a move.
fn copy_step_fates(items: &[(PathBuf, PathBuf)], info: &TransferUndoInfo) -> Vec<TransferStepFate> {
    let actual = actual_index(info);
    let overwritten: std::collections::HashSet<&Path> =
        info.overwritten.iter().map(PathBuf::as_path).collect();
    items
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
        .collect()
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
    let fates = copy_step_fates(items, info);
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
                let exact: Vec<Vec<bool>> = children
                    .iter()
                    .map(|(c_src, c_dest)| descended_exact(info, src, c_src, c_dest))
                    .collect();
                let arrived: Vec<&[String]> = children
                    .iter()
                    .map(|(c_src, _)| arrived_names(info, c_src))
                    .collect();
                let groups = tag_follow::partition_copies_under(slice, &tops, &exact, &arrived);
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

/// The real names of the folders that `child` arrived in (`TransferUndoInfo::arrived_names`, #3401).
fn arrived_names<'a>(info: &'a TransferUndoInfo, child: &Path) -> &'a [String] {
    child
        .parent()
        .and_then(|from| info.arrived_names.get(from))
        .map_or(&[], Vec::as_slice)
}

/// Which components of `landing` — the planned landing of `child`, carried from under the opened
/// folder `sent` — must be matched as spelled (`TransferUndoInfo::exact_sent_dirs`, #3401). Only
/// the part below `sent` is common to both paths; the rest folds case.
fn descended_exact(
    info: &TransferUndoInfo,
    sent: &Path,
    child: &Path,
    landing: &Path,
) -> Vec<bool> {
    let flags = tag_follow::exact_components(child, &info.exact_sent_dirs);
    let below = flags.get(sent.components().count()..).unwrap_or_default();
    let mut exact = vec![false; landing.components().count().saturating_sub(below.len())];
    exact.extend_from_slice(below);
    exact
}

/// Where the tag changes of each item are in the record (in the order of `tag_spans`). All `None`
/// if the spans are not consistent (missing, or the item count or total does not match): it cannot
/// be decided which change belongs to which item.
fn item_tag_ranges(entry: &HistoryEntry, item_count: usize) -> Vec<Option<std::ops::Range<usize>>> {
    let spans = entry
        .tag_spans
        .as_ref()
        .filter(|s| s.len() == item_count && s.iter().sum::<usize>() == entry.tag_changes.len());
    let mut offset = 0;
    (0..item_count)
        .map(|i| {
            let start = offset;
            offset += spans?[i];
            Some(start..offset)
        })
        .collect()
}

/// The per-item slices of tag changes of the record ([`item_tag_ranges`]), and whether the spans
/// were consistent. If they are not, all slices are empty and it is `false`.
fn item_tag_slices(entry: &HistoryEntry, item_count: usize) -> (bool, Vec<&[TagKeyChange]>) {
    let ranges = item_tag_ranges(entry, item_count);
    let consistent = ranges.iter().all(Option::is_some);
    let slices = ranges
        .into_iter()
        .map(|range| &entry.tag_changes[range.unwrap_or(0..0)])
        .collect();
    (consistent, slices)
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
    Some(boundary_name(path))
        .filter(|name| !name.is_empty())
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

/// The source paths of the files that the Redo of a copy is to tag below its items (#3461), for
/// the job to ask before the transfer ([`TransferUndoInfo::gone_sources`]).
///
/// The record of a copy holds only the landing of each tag (`Copied { to }`), as it was when the
/// copy was made. A file deleted from the source since then is not sent and leaves no row, so
/// without asking, its tag would go to a name with no file in the folder the Redo creates. The
/// landing is turned back into the source through the landing noted below the item
/// (`descendant_landings`: a name changed on the way, #3451) or else by its path below the item's
/// destination. Only the pair of the file itself is taken, not that of a folder above it: what is below
/// a renamed folder has pairs of its own, and where `sub` went into `Sub`, a file without one was in `Sub`
/// (#3475). A key that is neither (an ID-based landing) is not asked about and keeps its tag;
/// so is the item itself, which the pre-submission check and the job look at.
///
/// Nothing is asked where the keys of the destination go by identity: every arrival below an item is
/// noted there, and only those are tagged ([`without_unarrived_copies`], #3468).
fn redo_probe_sources(entry: &HistoryEntry) -> Vec<SourceProbe> {
    let OperationRecord::Copy {
        src_fs,
        dest_fs,
        items,
        descendant_landings,
        ..
    } = &entry.record
    else {
        return Vec::new();
    };
    if crate::application::job_manager::keys_go_by_identity(dest_fs.as_ref()) {
        return Vec::new();
    }
    // Below a flat ID or a handle, a child is not its item's path plus a name: only the landings
    // the record notes can be turned back (#3461, PR #3464 review).
    let by_identity = crate::application::job_manager::keys_go_by_identity(src_fs.as_ref());
    let mut probes = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for change in &entry.tag_changes {
        let TagKeyChange::Copied { to, .. } = change else {
            continue;
        };
        let at = VirtualPath::from_string(to).fs_boundary_path();
        let probe = items.iter().find_map(|(src, dest)| {
            let noted = descendant_landings
                .get(src)
                .into_iter()
                .flatten()
                .find(|landing| landing.dest == at)
                // Without a separator at the end, which the file system reads as a folder.
                .map(|landing| landing.src.components().collect::<PathBuf>());
            let source = noted.or_else(|| {
                let rest = at.strip_prefix(dest).ok()?;
                (!by_identity && !rest.as_os_str().is_empty()).then(|| src.join(rest))
            })?;
            Some(SourceProbe {
                item: src.clone(),
                path: source,
            })
        });
        if let Some(probe) = probe
            && seen.insert(probe.clone())
        {
            probes.push(probe);
        }
    }
    probes
}

/// The source paths of the files that the Redo of a duplicate is to tag below its items (#3465),
/// for the job to ask before duplicating ([`TransferUndoInfo::gone_sources`]); the same reason as
/// [`redo_probe_sources`] for a copy. The landing (`Copied { to }`) is turned back into the
/// source by its path below the item's created item. A duplicate notes no landing below an item,
/// so on a file system whose keys go by identity nothing is asked and the tags are kept; so is the
/// item itself, which the job looks at.
fn redo_duplicate_probe_sources(entry: &HistoryEntry) -> Vec<SourceProbe> {
    let OperationRecord::Duplicate { fs, items } = &entry.record else {
        return Vec::new();
    };
    if crate::application::job_manager::keys_go_by_identity(fs.as_ref()) {
        return Vec::new();
    }
    let owners = DuplicateOwners::new(items);
    let mut probes = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for change in &entry.tag_changes {
        let TagKeyChange::Copied { to, .. } = change else {
            continue;
        };
        let at = VirtualPath::from_string(to).fs_boundary_path();
        let probe = owners.of(&at).and_then(|n| {
            let i = &items[n];
            let rest = at.strip_prefix(&i.created).ok()?;
            (!rest.as_os_str().is_empty()).then(|| SourceProbe {
                item: i.item.source.clone(),
                path: i.item.source.join(rest),
            })
        });
        if let Some(probe) = probe
            && seen.insert(probe.clone())
        {
            probes.push(probe);
        }
    }
    probes
}

/// The `(source, destination)` of each item of a record whose tag changes move keys from one to the
/// other: a move, a rename and a batch rename (#3476). `None` for another record.
fn moved_items(record: &OperationRecord) -> Option<Vec<(&PathBuf, &PathBuf)>> {
    match record {
        OperationRecord::Move { items, .. } => {
            Some(items.iter().map(|(src, dest)| (src, dest)).collect())
        }
        OperationRecord::Rename {
            old_path, new_path, ..
        } => Some(vec![(old_path, new_path)]),
        OperationRecord::BatchRename { undo, .. } => Some(
            undo.entries
                .iter()
                .map(|e| (&e.old_path, &e.new_path))
                .collect(),
        ),
        _ => None,
    }
}

/// The paths on the sending side of the files whose tags the Undo / Redo of a move or a rename is to
/// carry below its items (#3467, #3476), for the job to ask before the transfer ([`TransferUndoInfo::gone_sources`]);
/// the same reason as [`redo_probe_sources`] for a copy. Such a change holds the key of the
/// sending side, so nothing has to be turned back, and a key that is an ID of its own is asked about
/// too. The item itself is not: the pre-submission check and the job look at it.
///
/// Below an ID the path does not tell the item, so the owner is the one whose changes hold the key.
/// If the spans are lost, it is the item above the key, or else any: the owner only tells the file
/// system, which is one for the whole record.
fn move_probe_sources(entry: &HistoryEntry, undo: bool) -> Vec<SourceProbe> {
    let Some(items) = moved_items(&entry.record) else {
        return Vec::new();
    };
    let sent: Vec<&PathBuf> = items
        .iter()
        .map(|(src, dest)| if undo { *dest } else { *src })
        .collect();
    let tops: std::collections::HashSet<&Path> = sent.iter().map(|top| top.as_path()).collect();
    let ranges = item_tag_ranges(entry, items.len());
    let mut owners = sent
        .iter()
        .zip(ranges)
        .flat_map(|(top, range)| range.unwrap_or(0..0).map(move |_| *top));
    let mut probes = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for change in &entry.tag_changes {
        let owner = owners.next();
        let TagKeyChange::Moved { from, to, .. } = change else {
            continue;
        };
        let key = if undo { to } else { from };
        let path = VirtualPath::from_string(key).fs_boundary_path();
        let owner = owner
            .or_else(|| sent.iter().copied().find(|top| path.starts_with(top)))
            .or_else(|| sent.first().copied());
        let Some(owner) = owner else {
            continue;
        };
        if !tops.contains(path.as_path()) && seen.insert(path.clone()) {
            probes.push(SourceProbe {
                item: owner.clone(),
                path,
            });
        }
    }
    probes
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

/// The direction, Undo (the reverse operation) or Redo (the re-application). Which side the
/// pre-submission target-existence check looks at depends on it (#561).
#[derive(Clone, Copy)]
enum HistoryDirection {
    Undo,
    Redo,
}

/// The pre-submission decision for the record on top of the stack (#561).
enum StepDecision {
    /// The stack is empty (the end of the history).
    Empty,
    /// The top is irreversible (`is_undoable() == false`: besides `Opaque`, a `Delete` / `Rename` /
    /// `BatchRename` etc. that did not meet the reversibility condition; the decision is
    /// [`OperationRecord::is_undoable`]). It does not skip over older operations.
    NotReversible,
    /// The target of the reverse operation / re-application is missing locally. The record is
    /// discarded and the step fails safely.
    TargetMissing,
    /// Runnable. It is submitted.
    Ready,
}

/// Returns the "local targets needed for success" and their file system for the pre-submission
/// existence check (#561).
///
/// For Undo it returns what the reverse operation touches (Rename=new_path, Create=created,
/// Delete=trash_paths in the Recycle Bin, Copy/Move=the created dest items); for Redo, what the
/// forward re-application touches (Rename=old_path, Create=parent/duplicate source, Delete=the
/// restored paths, Copy/Move=the src items). `Opaque` is outside the check (`None`).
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
            // Re-creation needs the "container": the parent directory for Dir, and the parent for
            // File/FromTemplate too.
            let needed = match kind {
                CreateKind::Dir { parent }
                | CreateKind::File { parent }
                | CreateKind::FromTemplate { parent, .. } => Some(parent.clone()),
            };
            Some((fs, needed.into_iter().collect()))
        }
        // Duplicate (#1427): Undo deletes the created items, and Redo needs the duplicate sources
        // to exist.
        (OperationRecord::Duplicate { fs, items, .. }, Undo) => {
            Some((fs, items.iter().map(|i| i.created.clone()).collect()))
        }
        (OperationRecord::Duplicate { fs, items, .. }, Redo) => {
            Some((fs, items.iter().map(|i| i.item.source.clone()).collect()))
        }
        // Batch folder creation (#1365): Undo needs the newly created roots to exist, and Redo
        // needs the parent of the creation destination to exist.
        (
            OperationRecord::CreateDirs {
                fs, created_roots, ..
            },
            Undo,
        ) => Some((fs, created_roots.clone())),
        (OperationRecord::CreateDirs { fs, parent, .. }, Redo) => Some((fs, vec![parent.clone()])),
        // Batch file creation (#2678): Undo needs the created items to exist, and Redo needs the
        // creation destination to exist.
        (OperationRecord::CreateFiles { fs, created, .. }, Undo) => Some((fs, created.clone())),
        (OperationRecord::CreateFiles { fs, parent, .. }, Redo) => Some((fs, vec![parent.clone()])),
        // The part in the Virtual Trash (#1434) needs to exist at the set-aside destination
        // (local). A set-aside unit that was cleaned up on expiry is missing here, and the whole
        // record is discarded (a job is not submitted only to keep failing). The paths in the
        // shell's Recycle Bin of the same record are not looked at — the part that was already
        // reverted by a partial failure would be missing, and the whole record would be thrown
        // away even though the set-aside items that can still be reverted remain (a missing item
        // on the shell side is returned by the job as a failure).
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
        // Shortcut: Undo deletes the created .lnk (dest), and Redo needs the link target (src).
        (OperationRecord::Shortcut { fs, items }, Undo) => Some((fs, dests(items))),
        (OperationRecord::Shortcut { fs, items }, Redo) => Some((fs, srcs(items))),
        // Link (#1342): Redo needs the link target (src). Undo does not check beforehand
        // (#2369) — the Undo job checks each item against its note, and treats what is surely
        // missing as settled. If the whole record were thrown away here because of one missing
        // item, the remaining links of the same record (a link that remained after a rollback, or
        // one that could not be confirmed, may actually be gone) could no longer be undone.
        (OperationRecord::Link { .. }, Undo) => None,
        (OperationRecord::Link { fs, items, .. }, Redo) => {
            Some((fs, items.iter().map(|i| i.target.clone()).collect()))
        }
        // Batch rename (#935): Undo needs all the paths after the rename to be present, and Redo
        // needs all the paths before the rename.
        (OperationRecord::BatchRename { fs, undo }, Undo) => Some((
            fs,
            undo.entries.iter().map(|e| e.new_path.clone()).collect(),
        )),
        (OperationRecord::BatchRename { fs, undo }, Redo) => Some((
            fs,
            undo.entries.iter().map(|e| e.old_path.clone()).collect(),
        )),
        // Batch change of attributes / timestamps (#939): for both Undo and Redo, the path of each
        // item must be present where it is.
        (OperationRecord::SetAttributes { fs, items }, _) => {
            Some((fs, items.iter().map(|i| i.path.clone()).collect()))
        }
        (OperationRecord::UpdateTimestamps { fs, items }, _) => {
            Some((fs, items.iter().map(|i| i.path.clone()).collect()))
        }
        // Image rotation (#2016): for both Undo and Redo, the rotated file must be present where it
        // is.
        (OperationRecord::RotateImages { fs, items, .. }, _) => Some((fs, items.clone())),
        (OperationRecord::Opaque { .. }, _) => None,
    }
}

/// Before submitting a reverse operation / re-application, checks that the targets exist on the
/// local file system (the core of the #561 hardening).
///
/// When a target has disappeared for an external reason, submitting the job would still fail hard,
/// and the push-back of `apply_completion` would retry the same record forever and jam the stack.
/// This is the decision for detecting that before submission and discarding the record. For a
/// cloud file system (no Recycle Bin capability), `exists()` would block the UI with network I/O,
/// so the check is skipped (returns `true`) and left to the usual job-failure route. It only
/// checks existence and does not check identity strictly.
///
/// The existence check uses
/// [`FileSystem::try_exists`](crate::domain::file_system::FileSystem::try_exists). Only `Ok(false)`
/// (surely missing) counts as a missing target and discards the record. `Err` ("unknown", such as
/// a momentary drop of a NAS) keeps the record and leaves it to the usual job-failure route — a
/// failed Undo/Redo is put back on the stack by `apply_completion`, so it can be undone with `Z`
/// again after the connection returns. Folding it with the `bool` `exists` made the history
/// vanish permanently at the moment of a momentary drop (#2140).
fn targets_present(record: &OperationRecord, dir: HistoryDirection) -> bool {
    let Some((fs, paths)) = target_paths(record, dir) else {
        return true;
    };
    // Pre-check only for local (with Recycle Bin capability). Cloud is skipped.
    if fs.as_shell_actionable().is_none() {
        return true;
    }
    paths.iter().all(|p| !matches!(fs.try_exists(p), Ok(false)))
}

/// Decides the "copy source directory", the revert destination of the Undo of a move, in the
/// file-system boundary form (#542).
///
/// The parent of the copy source differs by the selection route:
/// - **ListView**: the selected items are children of the current directory, so the revert
///   destination is the current directory itself.
/// - **TreeView**: the selected node itself is the move target, so the revert destination is its
///   parent. On a tree selection the list has navigated to the node itself and `current_path` may
///   equal the node, so the parent is derived from the node's `VirtualPath::parent()` (the
///   segments of GD are followed correctly too). When no parent can be taken (a root selection,
///   etc.), it falls back to the current directory.
///
/// The return value goes to the source file system as the **destination directory** of the
/// transfer job, so it must always be lowered with [`VirtualPath::fs_boundary_path`] (#963).
/// `to_path_buf()` returns the **canonical URL** for the connection file systems (SFTP / FTP /
/// WebDAV / S3) and `archive.zip\internal\path` for an archive, so passing it as is would send
/// `sftp://user@host/upload` as a server path (the same shape as #870; PR #1555 review finding).
/// For local and ID-based file systems (GD uses the real folder ID) the two are equal, so the
/// behavior does not change.
pub(crate) fn source_parent_dir(
    focused: FocusedPane,
    current_path: &VirtualPath,
    tree_selected: Option<&VirtualPath>,
) -> PathBuf {
    source_parent_location(focused, current_path, tree_selected).fs_boundary_path()
}

/// The **location** of the source directory (#1319). [`source_parent_dir`] is this lowered to the
/// file-system boundary form.
///
/// The identity key of a tag cannot be built from the boundary path — the boundary form of a
/// connection file system is `/home/alice`, which is different from the canonical URL
/// (`sftp://host/home/alice`). That is why the value before lowering is needed.
pub(crate) fn source_parent_location(
    focused: FocusedPane,
    current_path: &VirtualPath,
    tree_selected: Option<&VirtualPath>,
) -> VirtualPath {
    match focused {
        FocusedPane::TreeView => tree_selected
            .and_then(tree_node_parent_location)
            // A root-level node whose parent is a section pseudo root (cloud:// etc., #656) cannot
            // use a real file-system directory as the revert destination, so it falls back to the
            // current directory.
            .unwrap_or_else(|| current_path.clone()),
        FocusedPane::ListView => current_path.clone(),
    }
}

/// The **location of the parent folder** of a tree node (#542 / #2086).
///
/// A root-level node whose parent is a section pseudo root (`drives://` / `cloud://` etc., #656)
/// cannot have a real file-system directory as its parent, so it is `None`.
pub(crate) fn tree_node_parent_location(node: &VirtualPath) -> Option<VirtualPath> {
    node.parent().filter(|p| {
        // A server-only UNC (`\\server`) and the shell's "Network" node are not real folders
        // either, so they are not used as the revert destination (the parent of a UNC share root
        // became the server, #1489).
        !matches!(p, VirtualPath::Shell(s) if s == crate::domain::virtual_path::NETWORK_SHELL_PARSING_NAME)
            && !matches!(p, VirtualPath::Physical(pb)
                if pb.to_string_lossy().contains("://")
                    || crate::domain::virtual_path::unc_server_root(pb).is_some())
    })
}

/// Rebuilds the item list of a transfer, including the recorded placement (#1645 / #1479 / #2030).
/// Pass `placements` in a form that `paths` can look up (the source paths for the forward
/// direction, the destination paths for a return transfer).
///
/// **It restores the placement too.** Passing only `dest_dir` would flatten the Redo of a
/// hierarchy-preserving copy, and the Redo of a flatten copy would go back to the original name.
/// Either way, same-named files from different folders collide in one destination — what this
/// feature is meant to prevent would happen only in Redo. The same holds for a return transfer
/// (#2030): without the placement, n items that were scattered over the hierarchy are spilled
/// into one place under the folded name. A path not in the record (a conventional transfer) stays
/// empty = directly under the destination, with the name of that path.
///
/// `names` are the display names for the progress, in the same order as `paths` (#2789;
/// [`names_at_src`] / [`names_at_dest`]). They are not built from the end of the path — in an
/// ID-based file system the end is an ID, and the ID would appear in the progress.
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

/// Maps the **forward placement** (for Redo) of a transfer that includes descent aggregation
/// (#1984) from the results (#2033).
///
/// The material is the [`DescendedPlacement`] queued at expansion time (`expand_descended`). It
/// cannot be looked up with [`PendingTransfer::placements`] at submission time — the keys there
/// are the **folders before expansion** while the `src` of `items` is the **file after
/// expansion**, so it always misses, loses the folded name, and flattens to directly under the
/// destination (#1645, "count the three: the record, the reverse operation and the
/// re-application").
///
/// **`None` if even one item is not in the results.** It means the job carried the item but did
/// not bring back a placement (= it did not go through this route), so it is not treated as
/// derived.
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

/// Maps the **placement of the revert destination** of a move that includes descent aggregation
/// (#1984) from the results (#2030 / #2033). The key is the destination path, and the value is
/// the segment sequence from `src_parent` to the original parent plus the original name.
///
/// # Do not derive it by splitting the spelling
///
/// #2030 derived this with `strip_prefix` on the result paths, but that holds **only for file
/// systems whose boundary-path segments are decoded real names**. It failed in two ways, and both
/// had no choice but to fall to `None` (= irreversible):
///
/// - **Flat-id clouds** (`gdrive://{id}` / `box://{id}`) ... the boundary form is the trailing id
///   alone, so parent and child have no containment relation, and `strip_prefix` always misses.
/// - **https:// URL clouds** (SharePoint / OneDrive / Dropbox) ... it does split, but the split
///   segments are **percent-encoded and not real names** (`Photo Album` is `Photo%20Album`).
///   Passing that to `ensure_dest_subdir` as a real name makes Graph **create a folder with that
///   spelling and return success** — worse than "cannot be reverted": "reverted to a different
///   place while claiming success".
///
/// **We stopped splitting the spelling and made it carry the real name as a result** (#2033).
/// [`DescendedPlacement::origin`] holds the name the file system returned at expansion time as
/// is, so the spelling of the boundary path is never read — both cases above are handled by the
/// same route.
///
/// `None` if even one item cannot be derived ([`DescendedPlacement::origin`] is `None`). Reverting
/// to a half-derived place is worse than not reverting. The material and reasons for the decision
/// are kept in exactly one place, `job_manager::flatten_descend::origin_of`.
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

/// Decides the **forward placement** that the record of a copy holds (#2033).
///
/// Even a copy that includes descent aggregation (#1984) needs the placement in Redo — the keys
/// of [`PendingTransfer::placements`] at submission time are the **folders before expansion**, so
/// they cannot be looked up with the files after expansion, and only Redo lands directly under the
/// destination with the original name (same-named files from different folders collide in one
/// destination = what this feature is meant to prevent). #2030 fixed the move side, but the copy
/// side was left as it was.
///
/// **The record is not dropped even if it cannot be derived** (the difference from a move). The
/// Undo of a copy only sends the created items to the Recycle Bin and does not need a revert
/// destination, so only the placement of Redo is lost — and falling to `Opaque` there would erase
/// from the history even a copy that could have been undone.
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

/// Decides the two placements (forward / revert destination) that the record of a move holds
/// (#2030 / #2033). **`None` if either one cannot be derived**, and the caller falls to
/// irreversible.
///
/// A transfer that does not include descent aggregation (#1984) passes the value at submission
/// time as is, and the revert destination is empty = the conventional way of reverting (directly
/// under `src_parent`, with the name used at the destination). **Do not impose the derivation
/// there** — in a flat-id cloud, which has no path containment relation, even an ordinary move
/// would fall to irreversible.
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

/// Decides the display name at the source for each item of the record (#2789). An item expanded
/// by descent aggregation (#1984) cannot be looked up with the name at submission time (whose key
/// is the folder before expansion), so the real name the file system returned at expansion time
/// ([`DescendOrigin::name`](crate::domain::file_system::DescendOrigin::name)) is looked at first.
/// An item with neither is not included (the display falls back to the end of the path).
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

/// Maps the source folders removed by the cleanup of a move (#2029) to the [`RemovedDir`] of the
/// record (#2784). `rel_dir` is the hierarchy from `src_parent`, `[top_name] + sub_dirs`.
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

/// Finalizes the Copy/Move record from the `PendingTransfer` and the `TransferUndoInfo` at
/// completion (#560).
///
/// When the reversibility condition is not met, it returns a record-only `Opaque`. A move is
/// reversible both within the same file system (with Recycle Bin capability, #560) and across file
/// systems (undone with a return transfer, #542), and the revert destination uses the `src_dir`
/// captured at submission time. A copy is reversible regardless of the source file system as long
/// as the destination file system can send the created items to a Recycle Bin that can restore
/// them ([`restores_deleted_items`], #2781). Pure logic that does not go through WindowState.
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
    // The copy must be complete with zero overwrites (clean) and the destination must be known.
    // Overwrites, partial failures, missed captures and the like are record-only (an overwrite is
    // left to the OS and loses the old content, which Undo cannot restore, so it is irreversible,
    // #576).
    if !info.clean || info.items.is_empty() {
        return opaque;
    }

    // Taken before the fields are moved out of `info`.
    let landed_below = info.landings_below();
    let items = info.items;
    // The source folders removed by the cleanup (#2784). Filled only by a move.
    let removed_dirs = removed_dirs_of(&info.removed_sources);
    // The access rights before the adjustment (#1583). Filled only by a move, and empty when the
    // setting is at its default.
    let acl_snapshots = info.acl_snapshots;
    // The landings of the descendants (#2781). The material by which the Redo of a copy re-points
    // the tags under MEGA, and finds a child that landed under another name (#3451).
    let descendant_landings = landed_below;
    // The placement of each item expanded by descent aggregation (#1984) (#2033). Empty for a
    // transfer that does not include descent.
    let descended_placements = info.descended_placements;
    // The display name at the source (#2789). Shown in the progress of Undo / Redo and as the
    // target in the Undo history.
    let src_names = record_src_names(&items, &pt.src_names, &descended_placements);
    // A transfer whose sources span several file systems (synthetic listing, #1644) has no
    // determinate source file system for the reverse operation, so it is irreversible.
    let Some(src_fs) = pt.src_fs else {
        return opaque;
    };
    let same_fs = is_same_filesystem(src_fs.as_ref(), pt.dest_fs.as_ref());
    if pt.is_move {
        // A move whose source remained (including an item written out after conversion, #1874) is
        // in the intermediate state "the destination was created but the source remains" even if it
        // returns success. The Undo that moves dest back to the source would collide with the
        // existing source, so it is made irreversible (#2543). The same rule as the failure route
        // (`build_partial_transfer_record`) — `clean` does not drop on conversion, so without
        // looking here a reversible Move would be queued, and Undo would try to return the `.docx`
        // next to the Google document that is still there.
        if info.move_source_retained {
            return opaque;
        }
        // The same file system (#560) requires Recycle Bin capability (local). Across file
        // systems (#542), the reverse move goes through the cross_fs route "return transfer, then
        // delete only the items that could be returned" (`request_move_items` selects it
        // automatically), and can be undone safely in both directions (local<->cloud) without
        // depending on Recycle Bin capability, so it is allowed. Between different accounts it also
        // goes through the same route with `is_same_filesystem == false`.
        if same_fs && pt.dest_fs.as_shell_actionable().is_none() {
            return opaque;
        }
        // Irreversible when the revert destination is not uniquely determined (an external move
        // from multiple parents, #588).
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
            // The revert destination is the real directory captured at submission time. It points
            // at the parent folder correctly even in an ID-based file system (GD), so the Undo in
            // the cloud->local direction can restore to the original place too (#542).
            src_parent,
            placements,
            undo_placements,
            acl_snapshots,
            verify: pt.verify,
            src_names,
            removed_dirs,
        }
    } else {
        // The Undo of a copy only sends the created dest to the Recycle Bin of the destination file
        // system, and does not need the source (#2781). The requirement is that deletion at the
        // destination is a move to a Recycle Bin — the shell's Recycle Bin (local), or a
        // server-side bin that can restore (Google Drive, OneDrive personal / business,
        // SharePoint (#2750), Box, Dropbox, MEGA). A destination where deletion is permanent
        // (SFTP / FTP / WebDAV / S3 / WPD) stays irreversible. It is not decided by
        // `supports_permanent_delete` — the default `false` means "cannot be guaranteed", and WPD,
        // whose deletion is permanent, also returns `false`. The Virtual Trash (#1434) is not used
        // either (the reason `request_delete_items` does not set aside the deletion of Undo).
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

/// Builds the Copy/Move record for a manual Undo from the "completed reversible subset" of a
/// copy/move that failed midway (#544). Unlike `build_transfer_record`, it does not require
/// `clean` (a failure is always non-clean, but `info.items` contains only top-level items that
/// were copied completely). The descent of unattended mode puts the children it descended into in
/// the results, but that raises `overwrote` (#2528), so it drops at the suppression below.
///
/// The purpose is to keep the partial results, following Explorer, so that a user who wants to
/// undo them can remove them with `Z` (Undo). For safety, an operation that involved an overwrite
/// (`overwrote`) is excluded (restoring the old file lost to an overwrite is Phase 2). When the
/// reversibility condition is not met (copy = deletion at the destination goes to a Recycle Bin /
/// move = Recycle Bin capability for the same file system, a return transfer is OK across file
/// systems), or there are no completed items, it is `None` (nothing is recorded, so an older Undo
/// is not blocked). Pure logic that does not go through WindowState.
fn build_partial_transfer_record(
    pt: PendingTransfer,
    undo_info: Option<TransferUndoInfo>,
) -> Option<OperationRecord> {
    let info = undo_info?;
    if info.items.is_empty() || info.overwrote {
        return None;
    }
    // Taken before the fields are moved out of `info`.
    let landed_below = info.landings_below();
    let items = info.items;
    // The source folders removed by the cleanup (#2784). The convention is the same as
    // `build_transfer_record`.
    let removed_dirs = removed_dirs_of(&info.removed_sources);
    // Even for a transfer that failed midway, **the access rights rewritten up to that point** are
    // brought back (#1583). Dropping them would leave the partial Undo with "the move was
    // reverted but the permissions are still adjusted".
    let acl_snapshots = info.acl_snapshots;
    // The landings of the descendants (#2781). The convention is the same as
    // `build_transfer_record`.
    let descendant_landings = landed_below;
    // The placement of each item expanded by descent aggregation (#1984) (#2033). The convention
    // is the same as `build_transfer_record`.
    let descended_placements = info.descended_placements;
    // The display name at the source (#2789). The convention is the same as
    // `build_transfer_record`.
    let src_names = record_src_names(&items, &pt.src_names, &descended_placements);
    // A transfer whose sources span several file systems (synthetic listing, #1644) has no
    // determinate source file system for the reverse operation, so it is not recorded.
    let src_fs = pt.src_fs?;
    let same_fs = is_same_filesystem(src_fs.as_ref(), pt.dest_fs.as_ref());
    if pt.is_move {
        // A move whose source deletion failed is in the intermediate state "copied but the source
        // remains". The Undo that moves dest back to the source would collide with the existing
        // source, so it is not recorded (#544 Phase 2; the intermediate state is not left alone
        // but stopped safely).
        if info.move_source_retained {
            return None;
        }
        // A reverse move within the same file system does not need Recycle Bin capability, but to
        // stay consistent with `build_transfer_record`, the same file system without Recycle Bin
        // capability (cloud to cloud) is excluded. Across file systems it is OK via the #542 route.
        if same_fs && pt.dest_fs.as_shell_actionable().is_none() {
            return None;
        }
        // Not recorded when the revert destination is not uniquely determined (an external move
        // from multiple parents, #588).
        let src_parent = pt.src_dir?;
        // Descent aggregation (#1984) is handled by the same rule as `build_transfer_record`
        // (#2030 / #2033). Even for a partial run the revert destination of each item is needed,
        // and it is not recorded if it cannot be derived.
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
        // The reversibility condition of a copy is the same as `build_transfer_record` (deletion at
        // the destination is a move to a Recycle Bin, #2781).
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

/// One step of the history. The operation itself, and **the tag assignments that the operation
/// actually moved** (#1319).
///
/// Tag changes are put on the record because the submission routes of Undo / Redo
/// ([`UndoController::submit_reverse`] / [`submit_forward`](UndoController::submit_forward)) do
/// **not** go through the forward merge point (`FileOperationController::submit_transfer` etc.).
/// Writing the reverse key derivation there once more would bring back misses as many times as
/// there are routes. If the moved pairs are remembered as they are, the reverse application only
/// has to apply [`TagKeyChange::revert`] (no knowledge of the shape of the file system is needed).
#[derive(Clone)]
pub struct HistoryEntry {
    pub record: OperationRecord,
    /// The tag assignments that this operation re-pointed / copied / erased. Empty when there is
    /// nothing to follow.
    pub tag_changes: Vec<TagKeyChange>,
    /// One-to-one and in the same order as `undo.entries` of `BatchRename` (#2358) and `items` of
    /// `Move` / `Copy` (#2496 / #2495): how many of `tag_changes` each item occupies (contiguous
    /// spans; the total is `tag_changes.len()`). `None` for any other record, or when unknown.
    /// Matching by key name cannot tell apart an item whose only tags are underneath (no change at
    /// the top) or same-named items in search results, so the count per item is left at the time
    /// of the forward recording.
    pub tag_spans: Option<Vec<usize>>,
    /// The identity within the history and the recording time (#1463). The only thing that assigns
    /// the values is [`UndoState::push_undo`], which **newly** pushes onto `undo_stack`; the side
    /// that builds the record only carries the note (a record that goes back after a failed Undo,
    /// and the remainder of a partial failure, return with their original values via
    /// [`UndoState::reinsert_undo`]).
    pub meta: EntryMeta,
}

/// The identity and recording time of one step of the history (#1463).
///
/// `id` increases monotonically each time a step is newly pushed onto `undo_stack`. **`undo_stack`
/// is always in ascending `id` order** — even if a step in the middle is pulled out by a selective
/// Undo, a step that fails and goes back is put back at its original position by `id`. The default
/// (`id == 0`, no time) is the mark of a record that "has not been pushed yet", and a step that a
/// test pushes directly has it too.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EntryMeta {
    pub id: u64,
    /// The time it was pushed onto `undo_stack` (the time the operation completed; for Redo, the
    /// time the re-application completed).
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
    /// Whether this step can be undone now. The only material for the decision is the operation
    /// itself, and the tag results are irrelevant (re-pointing tags neither adds nor removes
    /// reversibility).
    pub fn is_undoable(&self) -> bool {
        self.record.is_undoable()
    }
}

/// Shows which transition of the Undo/Redo history a submitted job (`JobId`) belongs to. When the
/// completion notification is received, this context is consulted to move the record between the
/// stacks.
pub enum JobHistoryContext {
    /// An ordinary forward operation. On success it is pushed onto `undo_stack` and `redo_stack`
    /// is cleared.
    Forward(OperationRecord),
    /// A forward copy/move operation (#560). On success it is matched against the actual
    /// destination of the completion notification (`TransferUndoInfo`) to determine Copy/Move or
    /// Opaque, pushed onto `undo_stack`, and `redo_stack` is cleared.
    ForwardTransfer(PendingTransfer),
    /// A forward delete operation (#563). On success it is matched against the paths in the
    /// Recycle Bin of the completion notification (`TransferUndoInfo`) to determine a reversible /
    /// irreversible Delete, pushed onto `undo_stack`, and `redo_stack` is cleared.
    ForwardDelete(PendingDelete),
    /// A forward new-file-creation operation (#1079). On success it is matched against the created
    /// paths of the completion notification (`TransferUndoInfo`) to determine `Create`, pushed onto
    /// `undo_stack`, and `redo_stack` is cleared.
    ForwardCreateFile(PendingCreateFile),
    /// A forward duplicate operation (#1427). **Regardless of success or failure** it is matched
    /// against the results of the completion notification (`TransferUndoInfo`), and a `Duplicate`
    /// with only the items actually created is pushed onto `undo_stack`. With multiple selection,
    /// success is decided for each item independently, so this lets the created items be undone as
    /// one batch even after a partial failure (the same treatment as batch rename).
    ForwardDuplicate(PendingDuplicate),
    /// A forward batch-folder-creation operation (#1365). **Regardless of success or failure**, if
    /// the results of the completion notification (`TransferUndoInfo.items` = the newly created
    /// roots) exist, a `CreateDirs` is pushed onto `undo_stack`. This lets the created items be
    /// undone as one batch even after a partial failure or a cancel.
    ForwardCreateDirs(PendingCreateDirs),
    /// A forward batch-file-creation operation (#2678). **Regardless of success or failure**, if
    /// the results of the completion notification (the created files) exist, a `CreateFiles` is
    /// pushed onto `undo_stack` (the same reason as batch folder creation).
    ForwardCreateFiles(PendingCreateFiles),
    /// A forward link-creation operation (#1342). **Regardless of success or failure** it is
    /// matched against the results of the completion notification (`TransferUndoInfo`), and a
    /// `Link` with only the links created is pushed onto `undo_stack`. The links created by
    /// overwriting are taken out of the `Link` and only their names are held (`overwritten`), and
    /// if nothing remains an `Opaque` is pushed (#2380).
    ForwardLink(PendingLink),
    /// A forward batch-rename operation (#935). **Regardless of success or failure** it is matched
    /// against the results of the completion notification (`TransferUndoInfo`), and a
    /// `BatchRename` with only the items actually renamed is pushed onto `undo_stack`. This lets
    /// the succeeded items be undone as one batch even after a cancel midway or a partial failure.
    ForwardBatchRename(PendingBatchRename),
    /// A forward batch change of attributes / timestamps (#939). **Regardless of success or
    /// failure** it is matched against the results of the completion notification
    /// (`TransferUndoInfo` = the paths actually applied), and a `SetAttributes` /
    /// `UpdateTimestamps` with only that subset is pushed onto `undo_stack`. This lets the applied
    /// part be undone exactly even after a cancel midway or a partial failure.
    ForwardBulkChange(OperationRecord),
    /// The reverse operation of Undo. On success it goes back to `redo_stack`, on failure to
    /// `undo_stack`.
    Undo(HistoryEntry),
    /// The re-application of Redo. On success it goes back to `undo_stack`, on failure to
    /// `redo_stack`.
    Redo(HistoryEntry),
}

/// The state of Undo/Redo. One is held by `UIState`.
#[derive(Default)]
pub struct UndoState {
    pub undo_stack: Vec<HistoryEntry>,
    pub redo_stack: Vec<HistoryEntry>,
    /// The history context of jobs being submitted. Consulted and resolved by the completion
    /// notification.
    pub pending: HashMap<JobId, JobHistoryContext>,
    /// The tag following plan of jobs being submitted (#1319). Determined by the completion
    /// notification **matched against the results**.
    ///
    /// It is a separate table from `pending` because a submission that has no history context
    /// (a permanent deletion is pushed as `Opaque`, so it is not in `pending`, #1758) needs
    /// following too.
    pub tag_follow: HashMap<JobId, TagFollowPlan>,
    /// The last [`EntryMeta::id`] assigned (#1463). 0 is the mark of "not numbered", so numbering
    /// starts from 1.
    last_id: u64,
    /// The selective Undo in progress (#1463). `None` = not running.
    pub selective: Option<selective::SelectiveUndo>,
}

impl UndoState {
    /// Newly pushes onto the top of `undo_stack` (the completion of a forward operation / the
    /// completion of a redo, #1463). [`EntryMeta`] is assigned anew here, so `undo_stack` is always
    /// in ascending `id` order.
    fn push_undo(&mut self, mut entry: HistoryEntry) {
        self.last_id += 1;
        entry.meta = EntryMeta {
            id: self.last_id,
            recorded_at: Some(chrono::Local::now()),
        };
        self.undo_stack.push(entry);
    }

    /// Puts a step whose Undo failed, or the remainder of a partial failure, back **at the position
    /// of its original `id`** (#1463).
    ///
    /// If it were pushed onto the top again, a step pulled out of the middle by a selective Undo
    /// would end up above newer operations. Then the next `Z` would undo it first, and the
    /// dependency decision (whether a newer operation changed the same item) would also be read
    /// the wrong way round. A step pulled off the top by `Z` was on top originally, so it goes back
    /// to the top as before — but when another forward operation was pushed while the Undo was in
    /// progress, it goes back below that one (this keeps the order of operations, not the order of
    /// completion).
    fn reinsert_undo(&mut self, entry: HistoryEntry) {
        let id = entry.meta.id;
        let at = self.undo_stack.partition_point(|e| e.meta.id <= id);
        self.undo_stack.insert(at, entry);
    }

    /// Resolves the history context of a completed job and, depending on success or failure, moves
    /// the record between the stacks. Returns `true` if the job was involved in the history (if it
    /// consumed the pending entry). `false` if unrelated (the caller uses it to decide whether to
    /// record an irreversible operation). Pure logic that does not go through WindowState.
    ///
    /// `tag_changes` are the tag assignments this operation actually moved (#1319). They are put
    /// **only on the forward record** — for Undo / Redo the record that is pushed again already
    /// holds its own part, and the caller ([`UndoController::handle_completion`]) applies the
    /// reverse application itself to the store.
    ///
    /// **Test only** (#2358). The production completion goes through
    /// [`Self::apply_completion_with_tag_spans`] — this one does not pass the per-item tag counts
    /// of a batch rename, so calling it in production would leave `tag_spans` unrecorded, and a
    /// partially failed Undo / Redo could no longer separate the tags item by item.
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

    /// The body of [`apply_completion`](Self::apply_completion) with the per-item tag change counts
    /// (`(left side of the results, count)`) added. Only the forward records of `BatchRename`
    /// (#2358) and `Move` / `Copy` (#2496 / #2495) use it, and it puts the counts onto
    /// [`HistoryEntry::tag_spans`] aligned in the same order as the items.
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
        // A record that has a partial failure split by item (batch rename, move, copy) is pushed
        // together with its spans.
        let entry_with_spans = |record: OperationRecord| HistoryEntry {
            meta: EntryMeta::default(),
            tag_spans: record_tag_spans(&record, tag_spans.as_deref(), tag_changes.len()),
            ..entry(record)
        };
        match ctx {
            JobHistoryContext::Forward(record) => {
                if success {
                    // A single rename (#2353) and a new folder (#2344) are determined by the actual
                    // destination (anything else passes through).
                    let record = build_rename_record(record, undo_info.as_ref());
                    let record = build_create_dir_record(record, undo_info.as_ref());
                    self.push_undo(entry(record));
                    // A new forward operation invalidates the redo sequence (standard undo
                    // semantics).
                    self.redo_stack.clear();
                } else if left_template_behind(&record, undo_info.as_ref()) {
                    // Even if creation from a template (#884) fails, if the half-made item could
                    // not be removed and was left behind, that created item (which the job puts in
                    // the results) is recorded. Without pushing it, the change leaks out of the
                    // history and the next Undo undoes a different earlier operation (the PR#2694
                    // review P2 pointed this out again).
                    self.push_undo(entry(record));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardTransfer(pt) => {
                if success {
                    // Push Copy/Move if reversible from the actual destination, and Opaque if
                    // irreversible (this keeps the strict reverse order).
                    self.push_undo(entry_with_spans(build_transfer_record(pt, undo_info)));
                    self.redo_stack.clear();
                } else {
                    // Whether the real files were partially changed even on failure (completed
                    // items / overwrite / move source remaining). Even for a failure that cannot
                    // build a reversible record (cross-FS copy, with overwrite,
                    // move_source_retained), if a real change remains it invalidates the redo
                    // sequence as a new forward change. Neglecting this, when this failure is
                    // sandwiched after the previous Undo, the old Redo stays runnable against an
                    // inconsistent state.
                    //
                    // `changed_any` is a real change that is not in `items` (#2633) — the folders
                    // that an item that failed midway created at the destination, and the children
                    // it wrote. When the first item fails, none of the other marks is raised.
                    let mutated = undo_info.as_ref().is_some_and(|i| {
                        !i.items.is_empty()
                            || i.overwrote
                            || i.move_source_retained
                            || i.changed_any
                    });
                    if let Some(record) = build_partial_transfer_record(pt, undo_info) {
                        // The completed reversible subset is recorded so it can be undone with a
                        // manual Undo (`Z`) (#544, following Explorer: the partial results are kept
                        // and the Undo is user-initiated). It is pushed only when a reversible
                        // record was obtained, and Opaque is not pushed (so an older Undo is not
                        // blocked).
                        self.push_undo(entry_with_spans(record));
                        self.redo_stack.clear();
                    } else if mutated {
                        // No reversible record is built but a real change remained. Only redo is
                        // invalidated, to prevent the history from branching and breaking.
                        self.redo_stack.clear();
                    }
                }
            }
            JobHistoryContext::ForwardDelete(pd) => {
                // **On both success and partial failure, the items that actually disappeared are
                // recorded as one batch** (#1764). If it were recorded only on success, a deletion
                // in which 1 of 2 items was left by a lock would not appear in the history, and the
                // immediately following `Z` would undo the previous unrelated operation (the same
                // failure condition as #1720 / #1758). Conversely, recording all items would make
                // Redo delete even the items that did not disappear.
                //
                // It differs from the failure route of a transfer, which does not push `Opaque`
                // (so an older Undo is not blocked), because **deletion is on the side that cannot
                // be taken back** (the pillar of #541 / #1758). A failure in which no item
                // disappeared is not pushed (there is no real change, so no reason to put it in the
                // history). Pushing an empty record would make `Z` consume one step with "The last
                // operation cannot be undone", and the operation before it would become
                // unreachable. A success is pushed whether or not there are results — the
                // operation happened even on a route that carries no notification.
                if success || deleted_something(&undo_info) {
                    self.push_undo(entry(build_delete_record(pd, undo_info)));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardCreateFile(pc) => {
                if success {
                    // Determine Create from the paths actually created and push it (Opaque if there
                    // are no results).
                    self.push_undo(entry(build_create_file_record(pc, undo_info)));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardDuplicate(pd) => {
                // On success, partial failure and cancel alike, if anything was actually created it
                // is recorded as one batch (#1427). If it were recorded only on success, a state in
                // which only 4 of 5 items were created would not be in the history, and the next
                // Undo would undo "the operation before that" (breaking the strict reverse order).
                if let Some(record) = build_duplicate_record(pd, undo_info) {
                    self.push_undo(entry(record));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardCreateDirs(pc) => {
                // On success, partial failure and cancel alike, if any root was newly created it is
                // recorded (#1365). If it were recorded only on success, a batch creation in which
                // some items failed would not appear in the history, and the next Undo would undo
                // "the operation before that" (a break of the strict reverse order).
                if let Some(record) = build_create_dirs_record(pc, undo_info) {
                    self.push_undo(entry(record));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardCreateFiles(pc) => {
                // On success, partial failure and cancel alike, if any file was created it is
                // recorded (#2678). If it were only on success, a batch creation in which some
                // failed would not appear in the history, and the next Undo would undo "the
                // operation before that" (a break of the strict reverse order).
                if let Some(record) = build_create_files_record(pc, undo_info.as_ref()) {
                    self.push_undo(entry(record));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardLink(pl) => {
                // On success, partial failure and cancel alike, if anything was actually created it
                // is recorded (#1342). If it were recorded only on success, a state in which only
                // some items were created by a cancel midway would not appear in the history, and
                // the next Undo would undo "the operation before that" (a break of the strict
                // reverse order).
                if let Some(record) = build_link_record(pl, undo_info) {
                    self.push_undo(entry(record));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardBatchRename(pb) => {
                // On success, partial failure and cancel alike, if any item was actually renamed it
                // is recorded as one batch. If it were recorded only on success, a state in which
                // half the items were renamed by a cancel midway would not appear in the history,
                // and the next Undo would undo "the operation before that" (a break of the strict
                // reverse order). If no item was renamed there is no real change, so nothing is
                // recorded.
                if let Some(record) = build_batch_rename_record(pb, undo_info) {
                    self.push_undo(entry_with_spans(record));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardBulkChange(record) => {
                // On success, partial failure and cancel alike, only the items actually applied are
                // recorded (#939). If it were recorded only on success, when an error / cancel
                // midway left the change on just a few items it would not appear in the history,
                // and the next Undo would undo "the operation before that" (a break of the strict
                // reverse order). Conversely, recording all items would make Redo change even the
                // items that were not applied.
                if let Some(record) = build_bulk_change_record(record, undo_info) {
                    self.push_undo(entry(record));
                    self.redo_stack.clear();
                }
            }
            // For a record whose done / not done state per item is known from the results (batch
            // rename, the Undo of a link, duplicate, the Undo of batch creation and shortcut, move
            // and copy, batch change of attributes / timestamps), on a partial failure — symmetric
            // with the forward side pushing a partial success as one batch of results
            // (`build_batch_rename_record`) — only the items that actually moved go over to the
            // other stack, and the rest stays on the original stack (#2358 / #2492 / #2495 / #2513
            // / #2675). Even when the redo of a move or copy succeeds, it is split the same way if
            // an item that was [Skip]ped remains (#2502 / #2514). The decision is
            // `split_history_outcome`, the same as `follow_tags`.
            JobHistoryContext::Undo(done) => {
                let to_redo = |done: HistoryEntry| {
                    // If the revert landed under another name to avoid a collision, fix it so that
                    // the redo starts from that name (#2353). The tags are also pushed again with
                    // what was actually applied (the same function as `follow_tags`).
                    let tag_changes = history_tag_changes(&done, true, undo_info.as_ref());
                    // The spans are unchanged (neither the rebuild nor the re-pointing of landings
                    // changes the number of items, or the count and order of changes).
                    HistoryEntry {
                        meta: done.meta,
                        record: rebuild_undone_record(done.record, undo_info.as_ref()),
                        tag_changes,
                        tag_spans: done.tag_spans,
                    }
                };
                match split_history_outcome(&done, true, success, undo_info.as_ref()) {
                    HistoryOutcome::Whole => self.redo_stack.push(to_redo(done)),
                    // If the reverse operation fails, the record returns to the undo stack to keep
                    // the state consistent.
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
                    // The Redo of a Delete (deleting again) makes a new Recycle Bin location (the
                    // $R path), so putting the old `trash_paths` of the original record back as
                    // they are would make the next Undo try to restore a path that does not exist
                    // and fail. `trash_paths` is updated from the `undo_info` captured by the
                    // second deletion (#563). If the redo of a rename landed under another name,
                    // the tags are also pushed again with what was actually applied (#2353).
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

    /// Whether a reverse-operation / re-application job of Undo/Redo is currently in flight (#561).
    ///
    /// It suppresses consecutive `Z`/`Y` while a job is in flight so that history navigation is
    /// applied one step at a time, and prevents a disturbed strict reverse order caused by parallel
    /// submission and a push-back race on failure (a broken stack). Forward operations (Forward*)
    /// are not history navigation, so they are excluded.
    pub fn has_inflight_history_job(&self) -> bool {
        self.pending
            .values()
            .any(|c| matches!(c, JobHistoryContext::Undo(_) | JobHistoryContext::Redo(_)))
    }

    /// Pushes an irreversible forward operation (copy/move/compress/extract/permanent deletion)
    /// onto `undo_stack` as a record-only `Opaque`. This puts every operation on the history, and
    /// an Undo while an irreversible operation is on top "does nothing" (it keeps the strict
    /// reverse order and does not skip over older operations).
    fn record_opaque(&mut self, op_type: usize) {
        self.push_undo(OperationRecord::Opaque { op_type }.into());
        // It is a new forward operation, so the redo sequence is invalidated.
        self.redo_stack.clear();
    }
}

/// How a job ended, as far as the history and tag following need to know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobEnd {
    Success,
    /// It failed, or some of its items did.
    Failed,
    /// The user stopped it. [`TransferUndoInfo::unarrived`] is **not complete**: the items whose turn
    /// did not come leave no row (#3429).
    Cancelled,
}

impl JobEnd {
    pub fn of<T>(result: &Result<T, crate::domain::error::AppError>) -> Self {
        match result {
            Ok(_) => Self::Success,
            Err(crate::domain::error::AppError::OperationCancelled) => Self::Cancelled,
            Err(_) => Self::Failed,
        }
    }
}

/// For the tests that know only whether it succeeded. The job has to say whether it was canceled.
#[cfg(test)]
impl From<bool> for JobEnd {
    fn from(success: bool) -> Self {
        if success { Self::Success } else { Self::Failed }
    }
}

/// The controller that handles the submission and completion of Undo/Redo commands.
pub struct UndoController;

impl UndoController {
    /// Registers the record as pending when a forward operation is submitted. It is tied to the
    /// `JobId` numbered via `with_job_manager_recorded`. On a successful completion it is promoted
    /// to `undo_stack`.
    pub fn register_forward(state: &mut WindowState, job_id: JobId, record: OperationRecord) {
        Self::register_pending(state, job_id, JobHistoryContext::Forward(record));
    }

    /// Registers an arbitrary history context as pending. The entry point for the submitting side
    /// to register a context other than `Forward` (such as [`JobHistoryContext::ForwardBulkChange`]
    /// of #939).
    pub fn register_pending(state: &mut WindowState, job_id: JobId, ctx: JobHistoryContext) {
        state.ui.undo.pending.insert(job_id, ctx);
    }

    /// History resolution when a completion notification is received.
    ///
    /// 1. If the job was involved in a forward operation / Undo / Redo, the record is moved between
    ///    the stacks.
    /// 2. If it was not involved, succeeded, and is a modifying irreversible operation
    ///    (copy/move/compress/extract/permanent deletion), it is recorded as `Opaque`. This puts
    ///    every operation on the history and keeps the strict reverse order.
    /// 3. **Even on failure, it is recorded if the real entity was lost in a way that cannot be
    ///    taken back** (#1757). A permanent deletion has no context (#1758), so when a deletion
    ///    spanning several file systems succeeds for group 1 and fails for group 2, a form that
    ///    looks only at `success` puts nothing on the history although the real entity is gone.
    /// 4. **Some operations are not recorded even on success if there was no real change**
    ///    (#1784). The decision is gathered in [`Self::has_mutation_evidence`].
    pub fn handle_completion(
        state: &mut WindowState,
        job_id: JobId,
        op_type: usize,
        end: impl Into<JobEnd>,
        undo_info: Option<TransferUndoInfo>,
    ) {
        let end = end.into();
        let success = end == JobEnd::Success;
        let changed_any = undo_info.as_ref().is_some_and(|i| i.changed_any);
        // Tag following is decided **before** the history context is consumed (because the
        // direction is determined by the context).
        let (tag_changes, tag_spans) = Self::follow_tags(state, job_id, end, undo_info.as_ref());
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

    /// Whether this completion notification can be said to have **had a real change** (#1784).
    ///
    /// For most operations `success` can stand in for a real change — the job moves the real
    /// entity itself, so success means "it moved". **Only a restore delegated to the shell cannot
    /// be stood in for**:
    ///
    /// - "Restore All" **can run even on an empty Recycle Bin** (`needs_recycle_bin` looks at
    ///   neither the selection nor the count). If there is no item it succeeds with `failed == 0`.
    /// - The `undelete` verb returns `Ok` even when the collision dialog is canceled (the same
    ///   shape as what #1765 measured for `SHEmptyRecycleBin` / the `delete` verb).
    ///
    /// Both are "operations that did nothing" for which an `Opaque` would be pushed. An `Opaque`
    /// cannot be undone, so [`Self::perform_undo`] does not consume it, and **the Undo before it
    /// becomes unreachable forever**.
    ///
    /// The reverse direction (it actually reverted but nothing is pushed) is caught by
    /// `changed_any` — the restore job raises the mark by looking at the real entity, so a run
    /// that only partially reverted and ended with `Err` is also recorded.
    fn has_mutation_evidence(op_type: usize, success: bool, changed_any: bool) -> bool {
        use crate::application::job_manager::file_op as op;
        match op_type {
            op::RESTORE_ITEMS => changed_any,
            _ => success || changed_any,
        }
    }

    /// Records a **synchronously executed** forward operation that has no completion notification
    /// as an `Opaque` (#1765).
    ///
    /// The permanent deletion of Recycle Bin items (#1600), "Empty Recycle Bin" (#1326) and the
    /// restore of selected items (#563) call the shell API directly on the UI thread
    /// (`FileOperationController::run_recycle_bin_shell_op`, which lets one run at a time per
    /// thread, #3092), so they do not start a job and do not go through
    /// [`Self::handle_completion`]. The recording rule
    /// ([`Self::is_recordable_mutation`]) lives on the completion-notification side, so **this
    /// route has no choice but to push by itself**. If it did not, the immediately following `Z`
    /// would undo the previous unrelated operation (the pillar of #541, the same failure as #1758
    /// / #1784).
    ///
    /// Call it **only when it has been confirmed that the real entity moved**. `Ok` is returned
    /// even when the shell's confirmation is canceled, so decide it not by the return value but by
    /// the results ([`DeleteOutcome::deleted_any`] / [`RestoreOutcome::restored_any`]).
    ///
    /// [`RestoreOutcome::restored_any`]: crate::domain::file_system::RestoreOutcome::restored_any
    ///
    /// [`DeleteOutcome::deleted_any`]: crate::domain::file_system::DeleteOutcome::deleted_any
    pub fn record_forward_opaque(state: &mut WindowState, op_type: usize) {
        state.ui.undo.record_opaque(op_type);
    }

    /// Determines the tag following of a completed job, applies it to the store, and returns the
    /// part to put on the forward record (#1319).
    ///
    /// The direction is decided by the history context:
    ///
    /// - **Forward**: the plan at submission time ([`UndoState::tag_follow`]) is matched against
    ///   the **results**. It follows by the results whether the job succeeded or failed, because
    ///   even in a partial failure what actually moved has moved.
    /// - **Undo / Redo**: the results held by the record on the stack are applied again in the
    ///   reverse / same direction. The point is not to redo the derivation here (see the
    ///   documentation of [`HistoryEntry`]). On failure the real entity did not move, so the store
    ///   is not touched either (only a partial failure for which [`split_history_outcome`] returns
    ///   `Partial`, and the success of a move that left a [Skip]ped item (#2502), apply the part
    ///   for the items that moved).
    fn follow_tags(
        state: &mut WindowState,
        job_id: JobId,
        end: JobEnd,
        undo_info: Option<&TransferUndoInfo>,
    ) -> (Vec<TagKeyChange>, Option<Vec<(PathBuf, usize)>>) {
        // The plan is taken whether the job succeeded or failed (leaving it would let the table
        // of jobs being submitted grow).
        let plan = state.ui.undo.tag_follow.remove(&job_id);
        let Some(store) = state.ui.tags.store().cloned() else {
            return (Vec::new(), None); // The tag feature is not wired (tests etc.).
        };
        // Undo / Redo hold their own results. This is exclusive with the forward plan. If the
        // landing of a rename differs from the plan because of collision avoidance, the real name
        // is fixed for that part before applying (#2353).
        //
        // The range to apply is decided by `split_history_outcome`, the same as in
        // `apply_completion` (if only one of them did, the stack and the tags would diverge; the
        // same reason as `history_tag_changes`). When only a part moved (`Partial`: a partial
        // failure, and the success of the redo of a move / copy that left a [Skip]ped item, #2502
        // / #2514), only the items that actually moved are applied (#2358 / #2492).
        // An item merged into an existing one is not put on the record, but the tags of the
        // contents that were carried are applied (#2527 / #3429).
        let applicable = |e: &HistoryEntry, reverse: bool| {
            (
                reverse,
                history_applied_tag_changes(e, reverse, end, undo_info),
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
                    .map(|p| p.resolve_with_spans(&store, end == JobEnd::Success, undo_info))
                    .unwrap_or_default();
                // Changes that are applied but not put on the record (#2784; the part for folders
                // that Undo does not recreate). Built from the store before applying, the same as
                // the changes put on the record.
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

    /// Registers the tag following plan when an operation is submitted (#1319). Not registered if
    /// there is no target.
    pub fn register_tag_follow(state: &mut WindowState, job_id: JobId, plan: TagFollowPlan) {
        if plan.is_empty() {
            return;
        }
        state.ui.undo.tag_follow.insert(job_id, plan);
    }

    /// Registers the `ForwardTransfer` context as pending when a copy/move is submitted (#560). On
    /// a successful completion it is matched against the actual destination (`TransferUndoInfo`),
    /// and if reversible it is pushed onto `undo_stack` as Copy/Move.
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

    /// Registers the `ForwardDelete` context as pending when a delete is submitted (#563). On a
    /// successful completion it is matched against the captured paths in the Recycle Bin
    /// (`TransferUndoInfo`), and a reversible / irreversible Delete is pushed onto `undo_stack`.
    pub fn register_forward_delete(state: &mut WindowState, job_id: JobId, pending: PendingDelete) {
        state
            .ui
            .undo
            .pending
            .insert(job_id, JobHistoryContext::ForwardDelete(pending));
    }

    /// Registers the `ForwardBatchRename` context as pending when a batch rename is submitted
    /// (#935). On completion it is matched against the pairs that were actually renamed
    /// (`TransferUndoInfo`), and a `BatchRename` with only the succeeded part is pushed onto
    /// `undo_stack` (so the succeeded part can be undone even after a cancel midway or a partial
    /// failure).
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

    /// Whether this is an irreversible modifying operation that should be recorded on the history
    /// (the reversible create/rename/duplicate, and the batch change of attributes / timestamps of
    /// #939, record a real record via pending, so they are not included here).
    fn is_recordable_mutation(op_type: usize) -> bool {
        use crate::application::job_manager::file_op as op;
        matches!(
            op_type,
            op::COPY_ITEMS
                | op::MOVE_ITEMS
                | op::COMPRESS_ITEMS
                | op::EXTRACT_ITEMS
                // Split and join are treated the same as compress and extract (#868). The original
                // is not deleted so nothing is lost, but there is no reverse operation that deletes
                // the created items, so it stays "record only".
                | op::SPLIT_FILE
                | op::JOIN_FILES
                // The creation of a checksum file is the same (#1391). It has no reverse operation
                // that deletes the created item, so it is record only. If it were not pushed, the
                // immediately following `Z` would undo the previous unrelated operation.
                | op::CREATE_CHECKSUM
                // The text encoding conversion (#1369) is also record only. The way to revert it
                // is the `.bak`, and it has no reverse operation (one can choose not to leave a
                // `.bak`, and then the source to write back from is not guaranteed).
                | op::CONVERT_TEXT
                // What comes here for an image rotation (#2016) is **only the second one, rotated
                // by re-encoding**. The lossless forward operation, Undo and Redo hold a pending
                // context and `apply_completion` consumes them, so they are not recorded twice.
                // Re-encoding does not bring the image quality back, so it is given no reverse
                // operation and only a record is pushed.
                | op::ROTATE_IMAGES
                // What comes here for a deletion is **only a permanent deletion (#862)** (#1758).
                // An ordinary deletion, a deletion derived from Undo/Redo, and the source deletion
                // of a virtual move (#597) all hold a pending context and `apply_completion`
                // consumes them, so they do not get here = no double recording. It is exactly an
                // operation that cannot be taken back that must not let the history be skipped over
                // (the pillar of #541), so it is pushed as an `Opaque` that has no reverse
                // operation.
                | op::DELETE_ITEMS
                // Restoring from the Recycle Bin (#1784). What comes here is **only "Restore All"**
                // — the Undo of a deletion is the same `RESTORE_ITEMS`, but it holds a pending
                // context and `apply_completion` consumes it, so it is not recorded twice. A
                // restore can be taken back, but if it were not pushed the immediately following
                // `Z` would undo the previous unrelated operation (the strict reverse order of
                // #541 would break). There is no mechanism to retrieve the original location, and
                // the target is the shell's enumeration result, so a reverse operation cannot be
                // given. **Only the condition for pushing differs from the others**
                // ([`Self::has_mutation_evidence`]).
                | op::RESTORE_ITEMS
        )
    }

    /// Undoes the most recent reversible operation (the single key `Z`, equivalent to Ctrl).
    ///
    /// Multiple steps and hardening (#561):
    /// - While an Undo/Redo is in flight, nothing is done, to serialize them (this guarantees the
    ///   strict reverse order and stack consistency).
    /// - If the top is empty / irreversible (`is_undoable() == false`), a toast notifies and the
    ///   older operations are not skipped over.
    /// - If the target of the reverse operation is missing locally, nothing is submitted, the
    ///   record is discarded, and a toast notifies (a safe failure).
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

    /// Re-applies the most recently undone operation (the single key `Y`). The behavior is
    /// symmetric with [`Self::perform_undo`] (#561).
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

    /// Makes the pre-submission decision for the record on top of the stack (#561). It tells apart
    /// empty, irreversible, target missing and runnable.
    fn classify(top: Option<&HistoryEntry>, dir: HistoryDirection) -> StepDecision {
        match top.map(|e| &e.record) {
            None => StepDecision::Empty,
            Some(record) if !record.is_undoable() => StepDecision::NotReversible,
            Some(record) if !targets_present(record, dir) => StepDecision::TargetMissing,
            Some(_) => StepDecision::Ready,
        }
    }

    /// Shows an info toast (the end of the history was reached, etc.). Does nothing if
    /// `toast_manager` is not set.
    fn toast_info(state: &mut WindowState, message: String) {
        use crate::presentation::components::toast_notification::ToastOptions;
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::info(message));
        }
    }

    /// Shows a warning toast (irreversible, target missing, etc.). Does nothing if `toast_manager`
    /// is not set.
    fn toast_warning(state: &mut WindowState, message: String) {
        use crate::presentation::components::toast_notification::ToastOptions;
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
    }

    /// Submits the reverse operation of the record to the JobManager and registers it as pending
    /// with the `Undo` context.
    fn submit_reverse(state: &mut WindowState, window: HWND, entry: HistoryEntry) {
        let hwnd = Some(window.into());
        // Even for a return transfer, **the modification time of folders follows the setting**
        // (#1486). Unlike access rights there is no noted snapshot, and the value set in the
        // forward direction is what the destination folder actually has now — carrying it back
        // restores the original state. If the setting were not followed, the Undo of a move across
        // volumes would produce "reverted, but only the time is the transfer time".
        // The tolerance for the modification time (#1485) is also taken from the same one
        // generation of the setting. If it were not read only once, settings of two generations
        // would be mixed within the same return transfer.
        let policy = super::file_operation_controller::transfer_policy(state);
        let preserve_dir_timestamps = policy.preserve_dir_timestamps;
        let config_timestamp_tolerance = policy.timestamp_tolerance;
        // Links created by overwriting are not deleted by Undo. Instead of silently reverting only
        // part, the count is reported (#2380). When the submission failed, the Undo itself does not
        // happen, so nothing is reported.
        let overwritten_links = link_undo_overwritten_count(&entry.record);
        let job_id = Self::with_jm(state, |jm| match &entry.record {
            OperationRecord::Rename {
                fs,
                old_name,
                new_path,
                ..
            } => jm.request_rename_probing(
                new_path.clone(),
                old_name.clone(),
                // The same as the Undo of a Move below (#3476).
                move_probe_sources(&entry, true),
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
            // The Undo of a Delete: restore_items (the undelete verb) on the captured paths in the
            // Recycle Bin (trash_paths). The original paths cannot be restored (they are gone), so
            // the shell paths in the Recycle Bin are used (#563).
            //
            // If some items were set aside into the Virtual Trash (#1434), they go to the job that
            // reverts from the set-aside destination. The items that the same deletion sent to the
            // shell's Recycle Bin are also reverted by the same job (both with one `Z`).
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
                // The display names for showing the real names in the progress of
                // `restore_trashed`. The record of this arm is built by `subset` with `paths` /
                // `names` / `trash_paths` of the same count, so they normally match, and the length
                // check is insurance (so that misaligned names are not shown as real names).
                let trash_names = (names.len() == trash_paths.len()).then(|| names.clone());
                jm.request_restore_items(
                    trash_paths.clone(),
                    paths.clone(),
                    trash_names,
                    fs.clone(),
                    hwnd,
                )
            }
            // The Undo of a Copy: sends the created dest items to the Recycle Bin of the
            // destination file system (#560). A cloud destination uses the server-side bin (#2781;
            // a record is only built for a file system whose bin can restore).
            record @ OperationRecord::Copy { .. } => {
                jm.request_delete_items(undo_transfer_sources(record), hwnd)
            }
            // The Undo of a Move: reverts the dest items to the parent of the source (src_parent)
            // (#560/#542).
            record @ OperationRecord::Move {
                src_fs,
                src_parent,
                acl_snapshots,
                ..
            } => {
                // **Carry the revert destination of each item** (#2030; `undo_transfer_sources`). A
                // move that gathered what was scattered over the hierarchy by descent aggregation
                // (#1984) would, without this, spill n items directly under `src_parent` with the
                // folded name. `rel_dir` is turned into intermediate folders by
                // `ensure_dest_subdir` on the transfer side, so the return-transfer mechanism
                // itself does not need to change by even one line. Empty for a move that does not
                // include descent = as before.
                //
                // The access rights **follow the record, not the setting** (#1583). If the setting
                // were read again here, the Undo of a user who changed the setting after the
                // forward transfer would rewrite the permissions to a different state as a side
                // effect of reverting.
                jm.request_move_items_probing(
                    undo_transfer_sources(record),
                    // The tagged files below the items, so that the key of one gone since the move
                    // stays where it is (#3467).
                    move_probe_sources(&entry, true),
                    src_parent.clone(),
                    src_fs.clone(),
                    hwnd,
                    crate::application::job_manager::TransferBehavior {
                        acl: crate::domain::acl::AclAction::Restore(acl_snapshots.clone()),
                        preserve_dir_timestamps,
                        // **Unattended mode is not applied to a return transfer** (#1448).
                        // Something being at the revert destination means "the operation to undo
                        // had overwritten it", and handling that silently by the setting's policy
                        // would make the Undo a second destruction. A confirmation is shown here.
                        unattended: None,
                        // The tolerance (#1485) is **as set**. Unlike unattended mode it does not
                        // decide "what to do", so there is no reason to silence it in a return
                        // transfer — the "newer" mark in the confirmation dialog it shows is less
                        // misleading when it is attached by the same rule as the forward transfer.
                        timestamp_tolerance: config_timestamp_tolerance,
                        // A return transfer of a move has no verification (#1387; verification is
                        // for copies only).
                        verify: false,
                    },
                )
            }
            // The Undo of a Duplicate: sends the created items to the Recycle Bin (#1427). It
            // extends to all items actually created the same behavior by which the Undo of a
            // `Create` deleted one item back when duplicating was single.
            OperationRecord::Duplicate { fs, items, .. } => {
                let created: Vec<PathBuf> = items.iter().map(|i| i.created.clone()).collect();
                let names = items.iter().map(|i| i.item.new_name.clone()).collect();
                jm.request_delete_items(TransferSource::all_from(created, names, fs), hwnd)
            }
            // The Undo of a batch folder creation: sends only the newly created roots to the
            // Recycle Bin (#1365). The intermediate folders and leaves that already existed are
            // outside the roots, so they are not deleted.
            OperationRecord::CreateDirs {
                fs, created_roots, ..
            } => {
                let names = file_names(created_roots);
                jm.request_delete_items(
                    TransferSource::all_from(created_roots.clone(), names, fs),
                    hwnd,
                )
            }
            // The Undo of a batch file creation: sends created files to the Recycle Bin (#2678).
            OperationRecord::CreateFiles { fs, created, .. } => {
                let names = file_names(created);
                jm.request_delete_items(TransferSource::all_from(created.clone(), names, fs), hwnd)
            }
            // The Undo of a Shortcut: sends the created .lnk files to the Recycle Bin (#590).
            OperationRecord::Shortcut { fs, items } => {
                let lnks: Vec<PathBuf> = items.iter().map(|(_, lnk)| lnk.clone()).collect();
                let names = file_names(&lnks);
                jm.request_delete_items(TransferSource::all_from(lnks, names, fs), hwnd)
            }
            // The Undo of a Link: sends the created links to the Recycle Bin after checking them
            // against the notes (#1342 / #2369).
            OperationRecord::Link { fs, items, .. } => jm.request_undo_create_links(
                items.iter().map(|i| (i.link.clone(), i.identity)).collect(),
                fs.clone(),
                hwnd,
            ),
            // The Undo of a batch rename: submits the reverse plan (new_path -> old_name in reverse
            // order) as the same batch rename job as the forward one (#935).
            OperationRecord::BatchRename { fs, undo } => jm.request_batch_rename_probing(
                undo.to_undo_plan(),
                move_probe_sources(&entry, true),
                crate::domain::file_system::RenameIntent::RestoreName,
                fs.clone(),
                hwnd,
            ),
            // The Undo of a batch attribute change: reverts only the bits that the operation
            // changed to the old attributes (#939 / #1464).
            OperationRecord::SetAttributes { fs, items } => {
                let entries = items.iter().map(AttrChangeItem::undo_entry).collect();
                jm.request_change_attributes(entries, fs.clone())
            }
            // The Undo of a batch timestamp change: reverts each item to its old time (only the
            // kinds that were changed) (#939).
            OperationRecord::UpdateTimestamps { fs, items } => {
                let entries = items.iter().map(|i| (i.path.clone(), i.old)).collect();
                let names = items.iter().map(|i| i.name.clone()).collect();
                jm.request_update_timestamps(entries, names, fs.clone(), hwnd)
            }
            // The Undo of an image rotation: rotates the rotated files in the reverse direction
            // losslessly (#2016).
            OperationRecord::RotateImages { items, turn, .. } => {
                Self::request_rotate(jm, items, turn.inverse())
            }
            OperationRecord::Opaque { .. } => None,
        });
        // Links created by overwriting are not deleted by Undo. Instead of silently reverting only
        // part, the count is reported (#2380).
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

    /// Re-applies the forward operation of the record and registers it as pending with the `Redo`
    /// context.
    fn submit_forward(state: &mut WindowState, window: HWND, entry: HistoryEntry) {
        let hwnd = Some(window.into());
        // Redo is a **forward transfer**, so the adjustment of access rights also follows the
        // setting (#1583). Only the return transfer of Undo follows the record. The modification
        // time of folders (#1486) is also resolved from the same setting.
        let policy = super::file_operation_controller::transfer_policy(state);
        // The behavior of a move is built by `redo_move_behavior` from the same `policy`.
        let copy_acl = policy.copy_acl.clone();
        // The material for the policy when the setting has been turned off on the redo of a
        // deletion that was set aside into the Virtual Trash (#1434).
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
            } => jm.request_rename_probing(
                old_path.clone(),
                new_name.clone(),
                // The same as the Redo of a Move below (#3476).
                move_probe_sources(&entry, false),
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
                // A template (#884) is regenerated together with its contents. Routing it into
                // `request_create_file` would lose the contents and leave 0 bytes.
                CreateKind::FromTemplate { template, .. } => {
                    jm.request_create_from_template(template.clone(), created.clone())
                }
            },
            // The Redo of a Duplicate: recreates the recorded items under the same names (#1427).
            // The already resolved names are used as they are — they are free because the items
            // were sent to the Recycle Bin by Undo, and numbering them again would make the result
            // of Redo have a different name from the original.
            OperationRecord::Duplicate { fs, items } => jm.request_duplicate_items_probing(
                items.iter().map(|i| i.item.clone()).collect(),
                // The sources of the tagged files below the items, so that those gone since the
                // duplicate get no tag in the created item (#3465).
                redo_duplicate_probe_sources(&entry),
                fs.clone(),
                hwnd,
                copy_acl,
            ),
            // The Redo of a batch folder creation: resubmits the recorded items to the same parent
            // (#1365). The roots sent to the Recycle Bin by Undo are gone, so they are recreated,
            // and levels that already exist are skipped. The result is thrown away.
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
            // The Redo of a batch file creation: recreates the same contents under the recorded
            // names (#2678). It does not number them again — they are free because the items were
            // sent away by Undo, and giving another name would make the result of the redo differ
            // from the original. If a name is taken (the user created the same name), only that
            // item fails. The result is thrown away.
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
            // The Redo of a deletion set aside into the Virtual Trash (#1434) sets it aside again.
            // The policy is `for_redo` — it is not turned into a permanent deletion even after the
            // setting has been turned off.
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
            // The Redo of a Delete: sends the original paths to the Recycle Bin again (they are at
            // their original location because Undo restored them).
            OperationRecord::Delete {
                fs, paths, names, ..
            } => jm.request_delete_items(
                TransferSource::all_from(paths.clone(), names.clone(), fs),
                hwnd,
            ),
            // The Redo of a Copy: copies the src items again to dest_dir **with the same
            // placement** (#1645).
            record @ OperationRecord::Copy {
                dest_fs, dest_dir, ..
            } => jm.request_copy_items_probing(
                redo_transfer_sources(record),
                // The sources of the tagged files below the items, so that those gone since the
                // copy get no tag at the destination (#3461).
                redo_probe_sources(&entry),
                dest_dir.clone(),
                dest_fs.clone(),
                hwnd,
                // Redo is a redo of the forward transfer, so it runs with the same behavior as the
                // forward one (#1448).
                policy.behavior(copy_acl, false),
            ),
            // The Redo of a Move: moves the src items again to dest_dir with the same placement.
            record @ OperationRecord::Move {
                dest_fs,
                dest_dir,
                verify,
                ..
            } => jm.request_move_items_probing(
                redo_transfer_sources(record),
                // The same as the Undo of a Move (#3467).
                move_probe_sources(&entry, false),
                dest_dir.clone(),
                dest_fs.clone(),
                hwnd,
                // The forward behavior is used for the same reason as the Redo of a Copy (#1448).
                // Only the verification follows the effective value of the original move rather
                // than the setting (#2621).
                redo_move_behavior(&policy, *verify),
            ),
            // The Redo of a Shortcut: regenerates from items (link target, .lnk) (#590).
            OperationRecord::Shortcut { items, .. } => jm.request_create_shortcuts(items.clone()),
            // The Redo of a Link: recreates from items (source, created link) under the recorded
            // names (#1342). **Unattended mode is not applied, for the same reason as a return
            // transfer** (#1448) — something being at the destination means "the operation to undo
            // had overwritten it", and handling that silently by the setting's policy would make
            // the Undo a second destruction.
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
            // The Redo of a batch rename: re-applies the forward plan old_path -> new_name (#935).
            OperationRecord::BatchRename { fs, undo } => jm.request_batch_rename_probing(
                undo.to_redo_plan(),
                move_probe_sources(&entry, false),
                crate::domain::file_system::RenameIntent::NewName,
                fs.clone(),
                hwnd,
            ),
            // The Redo of a batch attribute change: sets again only the bits that the operation
            // changed (#939 / #1464).
            OperationRecord::SetAttributes { fs, items } => {
                let entries = items.iter().map(AttrChangeItem::redo_entry).collect();
                jm.request_change_attributes(entries, fs.clone())
            }
            // The Redo of a batch timestamp change: sets each item to its new time (only the kinds
            // that were changed) (#939).
            OperationRecord::UpdateTimestamps { fs, items } => {
                let entries = items.iter().map(|i| (i.path.clone(), i.new)).collect();
                let names = items.iter().map(|i| i.name.clone()).collect();
                jm.request_update_timestamps(entries, names, fs.clone(), hwnd)
            }
            // The Redo of an image rotation: rotates again the same way, losslessly (#2016).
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

    /// Submits the Undo / Redo of an image rotation (#2016). It rotates only losslessly — only the
    /// items that could be rotated losslessly are on the record, and their reverse and re-rotation
    /// also rotate losslessly. The receiver of the result is not read (done / not done is split by
    /// `split_bulk_change` from the `(p, p)` of the results).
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

    /// Borrows the JobManager and runs the job-submission closure. `None` if it is not set.
    fn with_jm<F>(state: &WindowState, f: F) -> Option<JobId>
    where
        F: FnOnce(&JobManager) -> Option<JobId>,
    {
        state.services.job_manager.as_ref().and_then(f)
    }

    /// Takes the submission result and registers the in-progress count, the operation label and the
    /// pending context.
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

    /// A Delete record that has paths in the Recycle Bin in `trash_paths` (captured). `fs` uses
    /// what is passed, and the tests switch reversibility by the presence of Recycle Bin
    /// capability.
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
        // Prepare an existing redo sequence and confirm that it is cleared by a successful forward
        // operation.
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(1);
        s.pending.insert(id, JobHistoryContext::Forward(opaque()));

        s.apply_completion(id, true, None, Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.redo_stack.is_empty());
        assert!(s.pending.is_empty());
    }

    /// Completes `n` forward operations and returns the ids of the pushed steps (#1463).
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

    /// If a step pulled out of the middle by a selective Undo fails, it goes back to its original
    /// position, not to the top (#1463). If it went back to the top, the next `Z` would undo the
    /// older step first, and the dependency decision would also be read the wrong way round.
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

    /// If another forward operation completes during the Undo by `Z` and then the Undo fails, the
    /// step that goes back enters **below** the new operation (#1463; this keeps the order of
    /// operations).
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
        // Paths in the Recycle Bin captured + a local file system with Recycle Bin capability ->
        // restorable (#563).
        let rec = delete_record(
            local_fs(),
            vec![PathBuf::from("C:\\$Recycle.Bin\\x\\$R1.txt")],
        );
        assert!(rec.is_undoable());
    }

    #[test]
    fn delete_without_trash_paths_is_not_undoable() {
        // If trash_paths is empty because of a missed capture / permanent deletion, it cannot be
        // undone even with Recycle Bin capability (#563).
        let rec = delete_record(local_fs(), vec![]);
        assert!(!rec.is_undoable());
    }

    #[test]
    fn delete_on_non_shell_actionable_fs_is_not_undoable() {
        // A file system without Recycle Bin capability (equivalent to a cloud) cannot be restored
        // even with trash_paths.
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let rec = delete_record(fs, vec![PathBuf::from("trash")]);
        assert!(!rec.is_undoable());
    }

    // ─── How the Undo of a restore from the server-side bin (#2712) is split ───────────

    fn trash_restorable_fs() -> Arc<dyn FileSystem> {
        let mock = MockFileSystem::new(vec![]);
        mock.set_trash_restore_support(true);
        Arc::new(mock)
    }

    /// A record of having deleted `ids` (`trash == src`, the name is `<id>.txt`).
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

    /// The results of `restore_trashed` (what could be reverted, and what is not in the bin
    /// either).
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

    /// The `(names)` of the record. It also checks that they are in the same order and count as
    /// `paths` / `trash_paths`.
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
            _ => panic!("must be a Delete"),
        }
    }

    fn names_of(v: &[&str]) -> Vec<String> {
        v.iter().map(|i| format!("{i}.txt")).collect()
    }

    /// A is reverted and B has a transient failure: the reverted A stays on the Redo side and B on
    /// the Undo side. If the results were discarded and the whole thing went back to Undo, the
    /// reverted A would not be put on Redo and would fall through.
    #[test]
    fn trash_restore_undo_partial_moves_restored_to_redo() {
        let entry = gd_delete_entry(&["A", "B"]);
        match split_history_outcome(&entry, true, false, Some(&gd_restore_info(&["A"], &[]))) {
            HistoryOutcome::Partial { done, rest } => {
                assert_eq!(gd_names(&done), names_of(&["A"]));
                assert_eq!(gd_names(&rest), names_of(&["B"]));
            }
            _ => panic!("must be Partial"),
        }
        // Whole if everything was reverted on success, Unchanged if nothing was reverted.
        assert!(matches!(
            split_history_outcome(&entry, true, true, Some(&gd_restore_info(&["A", "B"], &[]))),
            HistoryOutcome::Whole
        ));
        assert!(matches!(
            split_history_outcome(&entry, true, false, Some(&gd_restore_info(&[], &[]))),
            HistoryOutcome::Unchanged
        ));
    }

    /// A is reverted and B is not in the bin either: A goes to the Redo side and B drops out of the
    /// record (it stays in neither).
    #[test]
    fn trash_restore_undo_drops_gone_items() {
        let entry = gd_delete_entry(&["A", "B"]);
        match split_history_outcome(&entry, true, false, Some(&gd_restore_info(&["A"], &["B"]))) {
            HistoryOutcome::Reduced { done, rest } => {
                assert_eq!(gd_names(&done.expect("done")), names_of(&["A"]));
                assert!(rest.is_none());
            }
            _ => panic!("must be Reduced"),
        }
    }

    /// None is in the bin either: the whole record disappears. If it were kept, it would sit on top
    /// and `Z` could not reach the older history.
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

    /// A is gone and B has a transient failure: A is discarded and only B stays on the Undo side so
    /// it can be retried.
    #[test]
    fn trash_restore_undo_gone_and_failed_keeps_rest() {
        let entry = gd_delete_entry(&["A", "B"]);
        match split_history_outcome(&entry, true, false, Some(&gd_restore_info(&[], &["A"]))) {
            HistoryOutcome::Reduced { done, rest } => {
                assert!(done.is_none());
                assert_eq!(gd_names(&rest.expect("rest")), names_of(&["B"]));
            }
            _ => panic!("must be Reduced"),
        }
    }

    /// Through `apply_completion`: after the completion of an Undo in which none of the items is in
    /// the bin, the record disappears from the Undo stack and the record below becomes the top (it
    /// is not put on Redo either). Treated as `Unchanged`, the record would sit there and fall
    /// through.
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

    /// The results of a delete job (the second deletion of Redo): `sent` could be sent to the bin
    /// (`trash == src`).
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

    /// Partial success / cancel midway of Redo (to the bin again): the A that was sent stays on the
    /// Undo side and B on the Redo side. If the whole thing went back to Redo without splitting, A
    /// in the bin would be on no record (PR#2723 review P2).
    #[test]
    fn trash_delete_redo_partial_moves_sent_to_undo() {
        let entry = gd_delete_entry(&["A", "B"]);
        match split_history_outcome(&entry, false, false, Some(&gd_redelete_info(&["A"]))) {
            HistoryOutcome::Partial { done, rest } => {
                assert_eq!(gd_names(&done), names_of(&["A"]));
                assert_eq!(gd_names(&rest), names_of(&["B"]));
            }
            _ => panic!("must be Partial"),
        }
        // Whole if every item could be sent, Unchanged if none could.
        assert!(matches!(
            split_history_outcome(&entry, false, true, Some(&gd_redelete_info(&["A", "B"]))),
            HistoryOutcome::Whole
        ));
        assert!(matches!(
            split_history_outcome(&entry, false, false, Some(&gd_redelete_info(&[]))),
            HistoryOutcome::Unchanged
        ));
    }

    /// Through `apply_completion`: after a Redo that sent only A and failed, the top of Undo is a
    /// Delete of A only (`trash_paths` is also A), and only B remains in Redo. The immediately
    /// following `Z` can revert A.
    #[test]
    fn trash_delete_redo_partial_keeps_sent_item_undoable() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Redo(gd_delete_entry(&["A", "B"])));

        s.apply_completion(id, false, Some(gd_redelete_info(&["A"])), Vec::new());

        let top = s.undo_stack.last().expect("the record of A is on Undo");
        assert_eq!(gd_names(top), names_of(&["A"]));
        assert!(top.record.is_undoable());
        assert_eq!(s.redo_stack.len(), 1);
        assert_eq!(gd_names(&s.redo_stack[0]), names_of(&["B"]));
    }

    // ─── #935 Undo of a batch rename ─────────────────────────────────────────

    /// A batch rename record that has the results `old1.txt -> new1.txt` / `old2.txt -> new2.txt`.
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
        // A file system without Recycle Bin capability (equivalent to a cloud) is excluded from
        // Undo, the same as a single Rename.
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        assert!(!batch_rename_record(fs).is_undoable());
    }

    #[test]
    fn batch_rename_with_no_entries_is_not_undoable() {
        // A record with 0 results (no item could be renamed) has nothing to revert, so it cannot be
        // undone.
        let rec = OperationRecord::BatchRename {
            fs: local_fs(),
            undo: BatchRenameUndo::default(),
        };
        assert!(!rec.is_undoable());
    }

    // ─── #2376 Renames whose original name cannot be reverted exactly ───────

    /// `a<lone surrogate>b.txt` directly under `C:\d\`. It cannot be represented as a `String` (the
    /// display name in the list falls to `a\u{FFFD}b.txt`, #1563).
    fn unpaired_surrogate_path() -> PathBuf {
        use std::os::windows::ffi::OsStringExt;
        let mut wide: Vec<u16> = "C:\\d\\a".encode_utf16().collect();
        wide.push(0xD800);
        wide.extend("b.txt".encode_utf16());
        PathBuf::from(std::ffi::OsString::from_wide(&wide))
    }

    /// A single rename whose original name cannot be represented as a `String` cannot be undone
    /// (#2376). Reverting to the display name `a\u{FFFD}b.txt` would silently create a different
    /// file name that is not the original one.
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
            "cannot revert to a name that cannot be represented"
        );
        // Control: it can be reverted if the name itself contains U+FFFD (the real name can be
        // represented). This pins that the decision uses `old_path`, not `old_name`.
        assert!(rename_from(PathBuf::from("C:\\d\\a\u{FFFD}b.txt")).is_undoable());
    }

    /// A batch rename becomes entirely non-undoable if even one name cannot be reverted (#2376;
    /// 1 batch = 1 operation, so only part is not reverted).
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

    /// The list at submission time of "this is what it becomes if every item succeeds" (n items of
    /// old{n} -> new{n}).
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

    /// A completion notification carrying the results (the pairs that were actually renamed).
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
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
        }
    }

    /// The forward record of a single rename (in the plan, `C:\d\a.txt` -> `C:\d\b.txt`).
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
            _ => panic!("a Rename should be returned"),
        }
    }

    /// #2353: The actual destination (`b (2).txt`) that the shell attached to avoid a collision is
    /// recorded. If it stayed at the planned `b.txt`, Undo would rename someone else's colliding
    /// file.
    #[test]
    fn build_rename_record_uses_actual_destination() {
        let info = rename_info("C:\\d\\a.txt", "C:\\d\\b (2).txt");
        let rec = build_rename_record(rename_record(), Some(&info));
        assert_eq!(
            rename_dest(&rec),
            (PathBuf::from("C:\\d\\b (2).txt"), "b (2).txt".to_string())
        );
    }

    /// #2353: A file system that does not carry the actual destination (`None`), a pair whose old
    /// path does not match, and anything other than `Rename` are not changed.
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

    /// #2353: The results of the completion notification go through `apply_completion` and are
    /// reflected in the Rename that is pushed.
    #[test]
    fn forward_rename_completion_records_actual_destination() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Forward(rename_record()));
        let info = rename_info("C:\\d\\a.txt", "C:\\d\\b (2).txt");
        assert!(s.apply_completion(id, true, Some(info), Vec::new()));
        assert_eq!(
            rename_dest(&s.undo_stack.last().expect("is pushed").record),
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
            _ => panic!("a Create should be returned"),
        }
    }

    /// #2344: A new folder is recorded with the actual path carried by the completion notification
    /// (`folder (2)`, which the shell attached on a collision). If it stayed at the planned
    /// `folder`, Undo would delete someone else's colliding folder.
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
            created_of(&s.undo_stack.last().expect("is pushed").record),
            (PathBuf::from("C:\\d\\folder (2)"), "folder (2)".to_string())
        );
    }

    /// #2344: A new folder recreated by a redo (Redo) is also pushed again with its actual path. If
    /// only the forward direction were fixed, when the redo produced `folder (2)` the next Undo
    /// would delete someone else's `folder`.
    #[test]
    fn redo_create_dir_completion_records_actual_created_path() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let info = rename_info("C:\\d", "C:\\d\\folder (2)");
        assert_eq!(
            created_of(&rebuild_redo_record(create_dir_rec(fs), Some(info))),
            (PathBuf::from("C:\\d\\folder (2)"), "folder (2)".to_string())
        );
    }

    /// #2344: For a name that includes intermediate levels (`2024/Q1`), only the last segment
    /// becomes the real name. If the whole name became `Q1`, Redo would create it directly under
    /// the parent.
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

    /// #2344: With no results, a file system that cannot be undone (cloud), or anything other than
    /// `Dir`, the plan is kept.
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
            _ => panic!("a Rename should be returned"),
        }
    }

    /// A batch rename of `C:\d\a.txt -> C:\d\b.txt` and `C:\d\c.txt -> C:\d\e.txt`.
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
                    // Also check at the same time that the path and the display name do not
                    // disagree.
                    assert_eq!(e.old_path.file_name().unwrap().to_str(), Some(&*e.old_name));
                    assert_eq!(e.new_path.file_name().unwrap().to_str(), Some(&*e.new_name));
                    (e.old_name.clone(), e.new_name.clone())
                })
                .collect(),
            _ => panic!("a BatchRename should be returned"),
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

    /// A landing on a cloud is a path with an encoded name, and the record takes the name itself from it
    /// (#3483). Fails when: the end of the path is taken for the name.
    #[test]
    fn a_landing_with_an_encoded_path_gives_the_name_itself() {
        let at = |name: &str| format!("https://contoso.sharepoint.com/sites/a/Docs/{name}");
        let record = OperationRecord::Rename {
            fs: local_fs(),
            old_path: PathBuf::from(at("a.txt")),
            old_name: "a.txt".to_string(),
            new_path: PathBuf::from(at("b.txt")),
            new_name: "b.txt".to_string(),
        };
        let info = rename_info(&at("a.txt"), &at("my%20file%20%282%29.txt"));
        let want = (
            PathBuf::from(at("my%20file%20%282%29.txt")),
            "my file (2).txt".to_string(),
        );
        assert_eq!(rename_dest(&build_rename_record(record, Some(&info))), want);
    }

    /// #2353: If the Undo of a single rename (`b.txt -> a.txt`) collides with an `a.txt` the user
    /// created after the rename and reverts to `a (2).txt`, the source of Redo becomes
    /// `a (2).txt`. If it stayed `a.txt`, Redo would rename **the user's file**.
    #[test]
    fn undo_of_rename_that_collided_redoes_from_the_actual_name() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Undo(history(rename_record())));
        let info = rename_info("C:\\d\\b.txt", "C:\\d\\a (2).txt");
        assert!(s.apply_completion(id, true, Some(info), Vec::new()));
        let rec = &s.redo_stack.last().expect("pushed onto Redo").record;
        assert_eq!(
            rename_source(rec),
            (PathBuf::from("C:\\d\\a (2).txt"), "a (2).txt".to_string())
        );
        assert_eq!(
            rename_dest(rec),
            (PathBuf::from("C:\\d\\b.txt"), "b.txt".to_string()),
            "the post-rename side is not changed"
        );
    }

    /// #2353: If the Redo of a single rename (`a.txt -> b.txt`) collides and becomes `b (2).txt`,
    /// the next Undo reverts from there.
    #[test]
    fn redo_of_rename_that_collided_undoes_from_the_actual_name() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Redo(history(rename_record())));
        let info = rename_info("C:\\d\\a.txt", "C:\\d\\b (2).txt");
        assert!(s.apply_completion(id, true, Some(info), Vec::new()));
        let rec = &s.undo_stack.last().expect("pushed onto Undo").record;
        assert_eq!(
            rename_dest(rec),
            (PathBuf::from("C:\\d\\b (2).txt"), "b (2).txt".to_string())
        );
    }

    /// #2353: The Undo / Redo of a batch rename also fix to the real names only the items that
    /// appear in the results (items that do not appear stay as planned).
    #[test]
    fn undo_and_redo_of_batch_rename_follow_the_actual_names() {
        let mut s = UndoState::default();
        let undo_id = JobId::from_raw(1);
        s.pending.insert(
            undo_id,
            JobHistoryContext::Undo(history(two_item_batch_rename())),
        );
        // The revert is `new_path -> old_name`. Only the revert of `b.txt` collided.
        let info = rename_info("C:\\d\\b.txt", "C:\\d\\a (2).txt");
        assert!(s.apply_completion(undo_id, true, Some(info), Vec::new()));
        let undone = s.redo_stack.pop().expect("pushed onto Redo").record;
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
        // The redo is `old_path -> new_name`. This time the `c.txt` side collided.
        let info = rename_info("C:\\d\\c.txt", "C:\\d\\e (2).txt");
        assert!(s.apply_completion(redo_id, true, Some(info), Vec::new()));
        assert_eq!(
            batch_entries(&s.undo_stack.last().expect("pushed onto Undo").record),
            vec![
                ("a (2).txt".to_string(), "b.txt".to_string()),
                ("c.txt".to_string(), "e (2).txt".to_string()),
            ]
        );
    }

    /// #2353 (PR#2355 review P1): The forward record of a batch rename is also determined by the
    /// results of the completion notification (the actual destinations). The entries at submission
    /// time are planned values, and if another process creates `b.txt` after the plan, the shell
    /// attaches `b (2).txt` — pushing it as planned would make the next Undo rename the colliding
    /// `b.txt`. Items that do not appear in the results are not pushed, and items as planned stay
    /// as they are.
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
            batch_entries(&s.undo_stack.last().expect("is pushed").record),
            vec![
                ("a.txt".to_string(), "b (2).txt".to_string()),
                ("c.txt".to_string(), "e.txt".to_string()),
            ]
        );
    }

    /// #2353: If the revert lands on `a (2).txt`, both the tag re-pointing that is applied and the
    /// re-pointing that is pushed again are directed to `a (2).txt`. Applying it to `a.txt` as
    /// recorded would put the tag on the `a.txt` the user created after the rename, and take it off
    /// their own file.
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
            s.redo_stack.last().expect("pushed onto Redo").tag_changes,
            expected
        );
    }

    /// #2353: In the Undo / Redo of a file system that does not carry results (`None`), the record
    /// is not changed.
    #[test]
    fn undo_and_redo_of_rename_keep_the_record_without_actual() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Undo(history(rename_record())));
        assert!(s.apply_completion(id, true, None, Vec::new()));
        let rec = s.redo_stack.pop().expect("pushed onto Redo").record;
        assert_eq!(
            rename_source(&rec),
            (PathBuf::from("C:\\d\\a.txt"), "a.txt".to_string())
        );
        let id = JobId::from_raw(2);
        s.pending.insert(id, JobHistoryContext::Redo(history(rec)));
        assert!(s.apply_completion(id, true, None, Vec::new()));
        assert_eq!(
            rename_dest(&s.undo_stack.last().expect("pushed onto Undo").record),
            (PathBuf::from("C:\\d\\b.txt"), "b.txt".to_string())
        );
    }

    /// A batch rename record of 3 items (`old{i}.txt <-> new{i}.txt`, i = 1..=3).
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

    /// The results of a revert (`undo`) / redo (`!undo`). `done` is the 0-based numbers of the
    /// items that are done, and `back` overrides the landing names (number -> name). A revert is
    /// `new_path -> old`, and a redo is `old_path -> new`.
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

    /// Lists the `old_name` of the record (to tell which items are on it).
    fn old_names(entry: &HistoryEntry) -> Vec<String> {
        match &entry.record {
            OperationRecord::BatchRename { undo, .. } => {
                undo.entries.iter().map(|e| e.old_name.clone()).collect()
            }
            _ => panic!("a BatchRename should be returned"),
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

    /// #2358: If the Undo of a batch rename partially fails, only the items that could be reverted
    /// (numbers 0 and 2) go to Redo, and the item that could not be reverted (number 1) stays on
    /// Undo. If the whole thing went back to Undo, the item that could not be reverted would be
    /// discarded with the whole record by the pre-submission check of the next Undo and could never
    /// be reverted, and the items that were reverted could not be redone.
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

    /// #2358: The Redo side is symmetric. Only the items that could be redone go to Undo, and the
    /// rest stays on Redo.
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

    /// #2358: The done part pushed onto Redo is rebuilt from the results of the revert
    /// (`a (2).txt` etc.), the same as #2353.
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
            panic!("a BatchRename should be returned");
        };
        assert_eq!(undo.entries.len(), 1);
        assert_eq!(undo.entries[0].old_name, "old1 (2).txt");
        assert_eq!(
            undo.entries[0].old_path,
            PathBuf::from("C:\\d\\old1 (2).txt")
        );
        // The side that could not be reverted stays as recorded.
        assert_eq!(old_names(&s.undo_stack[0]), vec!["old2.txt", "old3.txt"]);
    }

    /// #2358: If the spans are consistent, the tag changes are distributed to done / rest with the
    /// span of each item kept.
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
            panic!("Partial should be returned");
        };
        assert_eq!(
            done.tag_changes,
            vec![tag_moved(1), tag_moved(2), tag_moved(3)]
        );
        assert_eq!(done.tag_spans, Some(vec![1, 2]));
        assert!(rest.tag_changes.is_empty());
        assert_eq!(rest.tag_spans, Some(vec![0]));

        // If only number 1 is done, only the span of that item (0 changes) is done, and the rest is
        // rest.
        let info = batch_progress(true, &[1], &[]);
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, false, Some(&info))
        else {
            panic!("Partial should be returned");
        };
        assert!(done.tag_changes.is_empty());
        assert_eq!(done.tag_spans, Some(vec![0]));
        assert_eq!(
            rest.tag_changes,
            vec![tag_moved(1), tag_moved(2), tag_moved(3)]
        );
        assert_eq!(rest.tag_spans, Some(vec![1, 2]));
    }

    /// #2358: Without spans (or when the total does not match), it cannot be decided which changes
    /// belong to the items that were reverted. done gets no tags, and everything stays on rest.
    #[test]
    fn partial_split_without_spans_keeps_all_tags_on_rest() {
        let info = batch_progress(true, &[0], &[]);
        for spans in [None, Some(vec![1, 1, 1])] {
            let entry = batch3(vec![tag_moved(1), tag_moved(2)], spans);
            let HistoryOutcome::Partial { done, rest } =
                split_history_outcome(&entry, true, false, Some(&info))
            else {
                panic!("Partial should be returned");
            };
            assert!(done.tag_changes.is_empty());
            assert_eq!(done.tag_spans, None);
            assert_eq!(rest.tag_changes, vec![tag_moved(1), tag_moved(2)]);
            assert_eq!(rest.tag_spans, None);
        }
    }

    /// #2358: Even with a failure notification, if every item is done it is treated the same as a
    /// success (neither Undo nor Redo leaves it on the original side).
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

    /// #2366: Even if the retry of the rest split off by a partial failure makes no progress on any
    /// item, it goes back to the original stack (it is not discarded). #2358 discarded the record
    /// here, but its reason (the verification rejected the abnormal name at the revert destination
    /// every time) is gone, and the remaining failures are transient ones such as a lock, a skip or
    /// a cancel, so discarding it would make it impossible to revert later.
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
            let rest = origin(&mut s)
                .pop()
                .expect("the rest stays on the original side");
            complete_history(
                &mut s,
                ctx(rest),
                false,
                Some(batch_progress(undo, &[], &[])),
            );
            let kept = origin(&mut s);
            assert_eq!(
                kept.len(),
                1,
                "undo={undo}: a rest with no progress is not dropped"
            );
            assert_eq!(old_names(&kept[0]), vec!["old2.txt"], "undo={undo}");
        }
    }

    /// #2358: A failure in which no item is done (no results, empty results) goes back to the
    /// original stack as before.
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

    /// #2358: A failure of anything other than `BatchRename` goes back to the original stack as
    /// before, even with results.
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
            _ => panic!("a BatchRename should be returned"),
        }
    }

    /// Even after a cancel midway or a partial failure, only the items that were actually renamed
    /// are recorded as one batch. Without this, a half-renamed state would not appear in the
    /// history, and the next Undo would undo the previous operation.
    #[test]
    fn batch_rename_partial_records_only_completed_entries() {
        // 3 items submitted, 2 succeeded (clean=false, equivalent to a cancel).
        let rec =
            build_batch_rename_record(pending_batch(local_fs(), 3), Some(renamed_info(2, false)))
                .expect("a partial success should be recorded too");
        match &rec {
            OperationRecord::BatchRename { undo, .. } => {
                assert_eq!(undo.len(), 2);
                assert_eq!(undo.entries[0].new_name, "new1.txt");
                assert_eq!(undo.entries[1].new_name, "new2.txt");
            }
            _ => panic!("a BatchRename should be returned"),
        }
        assert!(rec.is_undoable(), "the succeeded part should be undoable");
    }

    /// #2358: The forward record of a batch rename puts the per-item tag change counts on
    /// `tag_spans` in the same order as `entries`. Even if number 1 is missing (2 results) or an
    /// item has a count of 0, the spans align with the determined `entries` and the total matches
    /// the number of changes. `None` if the total does not match, the order differs (a span would
    /// point at another item), or an item that has a count is not on the record.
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
            info.items.remove(0); // Number 1 could not be renamed.
            let mut s = UndoState::default();
            let id = JobId::from_raw(1);
            s.pending.insert(
                id,
                JobHistoryContext::ForwardBatchRename(pending_batch(local_fs(), 3)),
            );
            assert!(s.apply_completion_with_tag_spans(id, false, Some(info), changes, Some(spans)));
            s.undo_stack.pop().expect("should be pushed")
        };

        // In the order of the results. Includes number 2 with a count of 0. Number 1, which is not
        // recorded, is skipped even if it is mixed in with a count of 0.
        let entry = run(
            vec![moved(1), moved(2)],
            vec![(old(1), 0), (old(2), 0), (old(3), 2)],
        );
        let OperationRecord::BatchRename { undo, .. } = &entry.record else {
            panic!("a BatchRename should be returned");
        };
        assert_eq!(undo.entries.len(), 2);
        assert_eq!(entry.tag_spans, Some(vec![0, 2]));
        assert_eq!(entry.tag_changes.len(), 2);

        // If the total does not match the number of changes, no spans are held.
        assert_eq!(
            run(
                vec![moved(1), moved(2), moved(3)],
                vec![(old(2), 0), (old(3), 2)]
            )
            .tag_spans,
            None
        );
        // If the order differs from the record, no spans are held, because even reordering only the
        // counts would make a span point at another item.
        assert_eq!(
            run(vec![moved(1), moved(2)], vec![(old(3), 2), (old(2), 0)]).tag_spans,
            None
        );
        // If an item that has a count is not on the record (the change sequence is mixed with the
        // part of an item outside the record), no spans are held.
        assert_eq!(
            run(
                vec![moved(1), moved(2)],
                vec![(old(1), 1), (old(2), 0), (old(3), 1)]
            )
            .tag_spans,
            None
        );

        // A route that does not pass spans (other kinds, unknown) gets None.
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
        // If no item could be renamed (an immediate cancel, etc.), there is no real change, so
        // nothing is recorded (an older Undo is not blocked).
        assert!(
            build_batch_rename_record(pending_batch(local_fs(), 3), Some(renamed_info(0, false)))
                .is_none()
        );
        assert!(build_batch_rename_record(pending_batch(local_fs(), 3), None).is_none());
    }

    /// If the results of the completion notification arrive, it is pushed onto `undo_stack` even
    /// when the job failed (was canceled).
    #[test]
    fn forward_batch_rename_pushes_on_cancelled_job() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(40);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardBatchRename(pending_batch(local_fs(), 3)),
        );

        // Even with success = false (equal to OperationCancelled), 2 items are already renamed.
        s.apply_completion(id, false, Some(renamed_info(2, false)), Vec::new());

        assert_eq!(
            s.undo_stack.len(),
            1,
            "the succeeded part should be pushed onto the history"
        );
        assert!(s.undo_stack[0].is_undoable());
        assert!(
            s.redo_stack.is_empty(),
            "redo is invalidated because it is a new forward change"
        );
    }

    #[test]
    fn batch_rename_target_paths_flip_by_direction() {
        let rec = batch_rename_record(local_fs());
        // Undo needs the post-rename paths to be present, and Redo needs the pre-rename paths.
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

    /// Builds a path in the Recycle Bin (the key for restoring). It is made so that passing only
    /// the `$R` name is enough.
    fn trash(name: &str) -> PathBuf {
        PathBuf::from(format!("C:\\$Recycle.Bin\\x\\{name}"))
    }

    /// Builds the completion notification of a deletion. `captured` is `(original path, the $R name
    /// in the Recycle Bin)`.
    ///
    /// `changed_any` is decided **independently of whether anything was captured** (#1757), so it
    /// is made so that it can be true even when the material is empty — deriving it from the count
    /// here would make it impossible for the test side to reproduce the defect.
    fn delete_info(captured: &[(&str, &str)]) -> TransferUndoInfo {
        // What could be captured is of course also "what disappeared" (the material and the
        // identity are separate slots, but for an ordinary deletion on a local file system they
        // are the same set).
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
            // The source file system is one (a double guard so that several file systems are not
            // made reversible; #1757).
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: true,
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
        }
    }

    /// The completion notification of a **file system that has no restore material** (a cloud that
    /// does not support capture, permanent deletion). It carries only the identity of what
    /// disappeared. If `deleted` is empty, it means "something disappeared but which one cannot be
    /// said".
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
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
        }
    }

    /// All items captured + a local file system -> a reversible Delete carrying trash_paths (as
    /// before).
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

    /// The deletion on a file system that has no shell and declares `supports_trash_restore`
    /// (Google Drive, #2712) becomes a reversible Delete carrying the captured paths in the
    /// server-side bin (`trash == src`). If the decision were restored to shell-only,
    /// `trash_paths` would be empty and this would fail.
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

    /// Control: a file system with neither a shell nor `supports_trash_restore` (other clouds)
    /// carries no `trash_paths` even if the same material arrives, and stays non-undoable.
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

    /// **A deletion that only partially disappeared records only the part that disappeared as
    /// reversible** (#1764).
    ///
    /// When 2 items were selected and 1 was left by a lock, the old implementation put all items
    /// on the record and emptied `trash_paths` = the part that disappeared could not be restored
    /// either, and `Z` only consumed one step with "The last operation cannot be undone". The
    /// point is to narrow `paths` / `names` together — if only `trash_paths` were narrowed, Redo
    /// (deleting again) would go and delete **even the item that had not disappeared** (the same
    /// shape as `build_duplicate_record` / #1427).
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
        // Only 1 item could be captured (the other was left by a lock).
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
                    "the side that was left is not dragged in by Redo"
                );
                assert_eq!(names, &vec!["gone.txt".to_string()]);
                assert_eq!(trash_paths, &vec![trash("$R1.txt")]);
            }
            other => panic!("expected Delete, got {:?}", std::mem::discriminant(other)),
        }
        assert!(
            rec.is_undoable(),
            "the side that disappeared can be reverted with Z"
        );
    }

    /// **Having no material does not mean "it did not disappear"** (#1757). A file system that does
    /// not support capture has empty results even on success, so narrowing to the results there
    /// would turn a successful deletion into an empty record.
    ///
    /// When even the identity cannot be named (`deleted_paths` is also empty), all submitted items
    /// are carried.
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
                assert_eq!(paths.len(), 2, "they are gone, there is just no material");
                assert!(trash_paths.is_empty());
            }
            other => panic!("expected Delete, got {:?}", std::mem::discriminant(other)),
        }
        assert!(
            !rec.is_undoable(),
            "it cannot be undone because there is no restore key"
        );
    }

    /// **Even without a restore key, if the identity is known, only the results are recorded**
    /// (#1764 / PR#1776 review).
    ///
    /// A file system that does not support capture (cloud, connection file system) deletes one item
    /// at a time and can fail midway. If it went back to all submitted items because there is no
    /// key, the record would say **"deleted" even for the items that remain**, and the history
    /// would no longer represent the actual operation.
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
                assert!(trash_paths.is_empty(), "there is no restore key");
            }
            other => panic!("expected Delete, got {:?}", std::mem::discriminant(other)),
        }
        assert!(!rec.is_undoable());
    }

    #[test]
    fn build_delete_record_missing_info_is_not_undoable() {
        // No capture information (a route that carries no notification) -> an irreversible Delete.
        let fs = local_fs();
        let pd = PendingDelete {
            fs: Some(fs),
            paths: vec![PathBuf::from("C:\\a.txt")],
            names: vec!["a.txt".to_string()],
        };
        let rec = build_delete_record(pd, None);
        assert!(!rec.is_undoable());
    }

    /// The context at submission time derives the target file system and paths/names from **the
    /// same item list that is passed to the job** (#1757).
    ///
    /// If the sources are split, `fs` is `None` — carrying one representative would make Redo
    /// (deleting again) throw the path of another file system at that file system (the accident
    /// shape of #1545).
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
        assert!(
            single.fs.is_some(),
            "the target file system is determined for a selection on one file system"
        );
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
            "a deletion spanning several file systems has no material for the reverse operation"
        );
        assert_eq!(
            mixed.names,
            vec!["a.txt", "報告書"],
            "the display names are those of the item list"
        );
    }

    /// **Even a failed deletion is pushed onto the history if something disappeared** (#1757 /
    /// PR#1773 review P1).
    ///
    /// A deletion spanning several file systems runs per file system in turn, so group 1 succeeds
    /// and group 2 fails. If this looked only at `success`, nothing would appear in the history
    /// although the real entity is gone, and the immediately following `Z` would undo **the
    /// previous unrelated operation** (the same failure condition as #1720).
    #[test]
    fn a_failed_delete_that_trashed_something_still_lands_in_the_history() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(1757);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardDelete(PendingDelete {
                fs: None, // A deletion spanning several file systems
                paths: vec![PathBuf::from("C:\\a.txt"), PathBuf::from("gdrive://x")],
                names: vec!["a.txt".to_string(), "報告書".to_string()],
            }),
        );
        // Group 1 (local) could be deleted. It fails at group 2 (cloud) = the job is Err.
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
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
        };

        assert!(s.apply_completion(id, false, Some(info), Vec::new()));
        assert!(
            matches!(
                s.undo_stack.last().map(|e| &e.record),
                Some(OperationRecord::Opaque {
                    op_type: crate::application::job_manager::file_op::DELETE_ITEMS
                })
            ),
            "if something disappeared, it is pushed onto the history even on failure: {:?}",
            s.undo_stack.len()
        );
        assert!(
            s.redo_stack.is_empty(),
            "the redo sequence is invalid because there was a real change"
        );
    }

    /// **A deletion that a capture-unsupported file system completed first must also appear in the
    /// history** (PR#1773 review P1, pointed out again).
    ///
    /// The `delete_items` of a cloud file system returns `Ok(Vec::new())` even on success. If a
    /// later group fails, `items` stays empty, so **measuring "did it disappear" by the capture
    /// count reads as "nothing happened"** — although it was already moved to the server-side bin
    /// it would not appear in the history, and the immediately following `Z` would undo the
    /// previous unrelated operation. The decision rides on `changed_any`.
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
        // Group 1 (cloud) could be deleted but the capture is unsupported, so the results are
        // empty. It fails at group 2.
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
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
        };

        assert!(s.apply_completion(id, false, Some(info), Vec::new()));
        assert_eq!(
            s.undo_stack.len(),
            1,
            "if it disappeared, it is pushed onto the history even if it was not captured"
        );
        assert!(
            !s.undo_stack[0].is_undoable(),
            "it is pushed but cannot be undone"
        );
        assert!(
            s.redo_stack.is_empty(),
            "the redo sequence is invalid because there was a real change"
        );
    }

    /// **A deletion that partially failed within a group pushes the part that disappeared as
    /// reversible** (#1764).
    ///
    /// A deletion in which 2 items were selected and 1 was left by a lock returns `Err`, but the
    /// other item is in the Recycle Bin. The old implementation pushed nothing here (it pushed only
    /// on `success`), and the immediately following `Z` undid the previous unrelated operation.
    /// #1757 made it push an `Opaque`, but then **the part that disappeared cannot be reverted
    /// either**.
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

        // Only 1 item disappeared (captured), and the other was left by a lock = the job is Err.
        assert!(s.apply_completion(
            id,
            false,
            Some(delete_info(&[("C:\\gone.txt", "$R1.txt")])),
            Vec::new()
        ));
        let record = &s.undo_stack.last().expect("deleted part is pushed").record;
        match record {
            OperationRecord::Delete {
                paths, trash_paths, ..
            } => {
                assert_eq!(
                    paths,
                    &vec![PathBuf::from("C:\\gone.txt")],
                    "Redo does not drag in the side that was left"
                );
                assert_eq!(trash_paths.len(), 1);
            }
            other => panic!("expected Delete, got {:?}", std::mem::discriminant(other)),
        }
        assert!(
            record.is_undoable(),
            "the side that disappeared can be reverted with Z"
        );
        assert!(
            s.redo_stack.is_empty(),
            "the redo sequence is invalid because there was a real change"
        );
    }

    /// A failure in which no item disappeared is not pushed (there is no real change, so no reason
    /// to put it in the history).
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
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
        };

        assert!(s.apply_completion(id, false, Some(info), Vec::new()));
        assert!(
            s.undo_stack.is_empty(),
            "a failure in which nothing disappeared is not pushed"
        );
        assert_eq!(s.redo_stack.len(), 1, "the redo sequence is left as it is");
    }

    /// A deletion whose target file system is not determined as one is pushed as an `Opaque`
    /// (#1757).
    ///
    /// Making it a `Delete` with empty `trash_paths` would keep it as a record, but **Redo would
    /// throw the paths of different file systems at one file system**. The record itself is not
    /// dropped (#541 / #1758 — being an `Opaque`, the immediately following `Z` stops at "The last
    /// operation cannot be undone" and does not skip over the previous operation).
    #[test]
    fn a_multi_fs_delete_is_recorded_as_opaque() {
        let pd = PendingDelete {
            fs: None,
            paths: vec![PathBuf::from("C:\\a.txt"), PathBuf::from("gdrive://x")],
            names: vec!["a.txt".to_string(), "報告書".to_string()],
        };
        // Even if the results (paths in the Recycle Bin) are carried, it does not fall to a
        // reversible Delete.
        let rec = build_delete_record(pd, Some(delete_info(&[("C:\\a.txt", "$R1.txt")])));
        assert!(
            matches!(
                rec,
                OperationRecord::Opaque {
                    op_type: crate::application::job_manager::file_op::DELETE_ITEMS
                }
            ),
            "a deletion on several file systems is pushed as an Opaque of DELETE_ITEMS"
        );
        assert!(!rec.is_undoable());
    }

    #[test]
    fn redo_delete_refreshes_trash_paths() {
        // The Redo of a Delete (deleting again) captures a new $R path. So that the next Undo can
        // use it, the trash_paths of the record that goes back must be updated to the new path
        // captured by the second deletion, not the old one (#563).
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
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
        };

        s.apply_completion(id, true, Some(fresh), Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        match &s.undo_stack[0].record {
            OperationRecord::Delete { trash_paths, .. } => {
                assert_eq!(
                    trash_paths,
                    &vec![PathBuf::from("C:\\$Recycle.Bin\\x\\$RNEW.txt")],
                    "should be updated to the new $R path captured by the second deletion"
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
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
        };

        s.apply_completion(id, true, Some(info), Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.undo_stack[0].is_undoable());
        assert!(s.redo_stack.is_empty());
    }

    /// The cleanup of the Virtual Trash (#2714) is a permanent deletion of the set-aside folder
    /// (not the user's real entity), and there is nothing to undo. If it were made a recording
    /// target, the immediately following `Z` would fill the gap in the history.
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
        // What comes here for a deletion is only a permanent deletion (an ordinary deletion is
        // consumed by the pending context). It is included in the recording targets so that an
        // operation that cannot be taken back is not dropped from the history (#1758).
        assert!(UndoController::is_recordable_mutation(op::DELETE_ITEMS));
        // What comes here for a restore is only "Restore All" (the Undo of a deletion is consumed
        // by the pending context). If it were not pushed, the immediately following `Z` would undo
        // the previous unrelated operation (#1784).
        assert!(UndoController::is_recordable_mutation(op::RESTORE_ITEMS));
        // The creation of a checksum file (#1391) has no reverse operation that deletes the created
        // item, so it is record only. If it were not pushed, the immediately following `Z` would
        // undo the previous unrelated operation. A verification changes nothing.
        assert!(UndoController::is_recordable_mutation(op::CREATE_CHECKSUM));
        assert!(UndoController::is_recordable_mutation(op::CONVERT_TEXT));
        // Only the second one of an image rotation (#2016), by re-encoding, comes without a
        // context (record only).
        assert!(UndoController::is_recordable_mutation(op::ROTATE_IMAGES));
        assert!(!UndoController::is_recordable_mutation(
            op::VERIFY_CHECKSUMS
        ));
        // Reversible ones (recorded via pending) are not included in the Opaque recording targets.
        assert!(!UndoController::is_recordable_mutation(op::RENAME));
    }

    /// **Only a restore does not let `success` stand in for a real change** (#1784).
    ///
    /// The rule is kept apart from `is_recordable_mutation` because it differs per op here. The
    /// table and the implementation are matched from the same input (the pattern of #1197).
    #[test]
    fn only_the_restore_requires_real_evidence() {
        use crate::application::job_manager::file_op as op;
        // (op, success, changed_any, whether it is pushed)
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

    /// The completion of a permanent deletion (#862) appears on the history as an `Opaque`
    /// (#1758).
    ///
    /// A permanent deletion does not register a `ForwardDelete` context, so the completion
    /// notification matches no pending entry. If it were not recorded here, the immediately
    /// following `Z` would undo **the previous unrelated operation** (the strict reverse order of
    /// #541 would break).
    #[test]
    fn permanent_delete_completion_records_an_entry_that_blocks_undo() {
        let (mut state, _cfg) = make_window_state();
        // Push a record that "can be undone" as the previous operation. If the permanent deletion
        // did not appear in the history, the immediately following `Z` would undo it.
        state.ui.undo.undo_stack.push(rename_rec(local_fs()).into());
        state.ui.undo.redo_stack.push(opaque().into());
        assert!(
            state.ui.undo.undo_stack[0].is_undoable(),
            "premise: the previous operation can be undone (else this scenario does not hold)"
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
            "a permanent deletion is pushed too (pushing the previous operation down from the top)"
        );
        assert!(
            !state.ui.undo.undo_stack.last().unwrap().is_undoable(),
            "it is pushed but cannot be undone (`Opaque`)"
        );
        assert!(
            state.ui.undo.redo_stack.is_empty(),
            "the redo sequence is invalidated because it is a new forward operation"
        );
    }

    /// **Even a failed permanent deletion is pushed onto the history if it was lost in a way that
    /// cannot be taken back** (#1757 / PR#1773 review P1).
    ///
    /// A permanent deletion has no context (#1758), so a form that looks only at `success` puts
    /// nothing on the history when, in a deletion spanning several file systems, group 1 is deleted
    /// and group 2 fails. No paths in the Recycle Bin are produced, so the material for the
    /// decision is [`TransferUndoInfo::changed_any`].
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
            // The form of a permanent deletion where "something disappeared but which one cannot be
            // said" (the identity cannot be named).
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
        };

        // A failure in which no item disappeared is not pushed (there is no real change).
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
            "a failure in which nothing was lost is not pushed"
        );

        // If something disappeared, an `Opaque` is pushed even on failure.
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
            "if something was lost it is pushed (the previous operation is not skipped over)"
        );
        assert!(
            !state.ui.undo.undo_stack.last().unwrap().is_undoable(),
            "it is pushed but cannot be undone (`Opaque`)"
        );
        assert!(
            state.ui.undo.redo_stack.is_empty(),
            "the redo sequence is invalidated"
        );
    }

    /// An ordinary deletion is consumed by the `ForwardDelete` context, so it is **not pushed
    /// twice** together with an `Opaque` (#1758).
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
                unarrived: Vec::new(),
                exact_sent_dirs: Default::default(),
                arrived_names: Default::default(),
                partly_arrived: Vec::new(),
                merged_arrivals: Vec::new(),
                renamed_below: Default::default(),
                gone_sources: Vec::new(),
            }),
        );

        assert_eq!(
            state.ui.undo.undo_stack.len(),
            1,
            "only the one context-derived `Delete` (no `Opaque` is stacked on top)"
        );
        assert!(
            state.ui.undo.undo_stack[0].is_undoable(),
            "an ordinary deletion that captured the paths in the Recycle Bin can be undone"
        );
    }

    /// **The gatekeeper on the submission side** (#1758). It pins the premise itself that an
    /// `Opaque` may be pushed only for "a deletion that has no context = only a permanent
    /// deletion".
    ///
    /// If this premise breaks (a permanent deletion also registers a context / an ordinary
    /// deletion stops registering one), the record at completion becomes either doubled or gone,
    /// but the tests on the `handle_completion` side do not go through the submission side, so they
    /// would pass. This is confirmed through the actual submission function (`submit_delete`).
    #[test]
    fn only_the_permanent_delete_is_submitted_without_a_history_context() {
        for permanent in [false, true] {
            let (mut state, _cfg) = make_window_state();
            // The context is not registered unless the job is numbered (it drops before the branch
            // on the submission side), so a JobManager that actually numbers jobs is attached.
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
                    "a permanent deletion has no context (pushed as an `Opaque` at completion)"
                );
            } else {
                assert_eq!(
                    registered, 1,
                    "an ordinary deletion has a context (determines a `Delete` at completion)"
                );
            }
        }
    }

    // ─── #1784 History of restoring from the Recycle Bin ────────────────────

    /// The `TransferUndoInfo` carried by the completion notification of a restore (it holds no
    /// material and carries only the mark of a real change).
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
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
        }
    }

    /// The completion of "Restore All" appears on the history as an `Opaque` (#1784).
    ///
    /// If it were not put there, the immediately following `Z` would undo **the previous unrelated
    /// operation** (the strict reverse order of #541 would break).
    #[test]
    fn restore_all_completion_records_an_entry_that_blocks_undo() {
        let (mut state, _cfg) = make_window_state();
        state.ui.undo.undo_stack.push(rename_rec(local_fs()).into());
        state.ui.undo.redo_stack.push(opaque().into());
        assert!(
            state.ui.undo.undo_stack[0].is_undoable(),
            "premise: the previous operation can be undone"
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
            "a restore is pushed too (pushing the previous operation down from the top)"
        );
        assert!(
            !state.ui.undo.undo_stack.last().unwrap().is_undoable(),
            "pushed but not undoable (`Opaque`): no original location to build a reverse operation"
        );
        assert!(
            state.ui.undo.redo_stack.is_empty(),
            "the redo sequence is invalidated because it is a new forward operation"
        );
    }

    /// **A restore in which no item was reverted is not pushed even if it succeeded** (#1784).
    ///
    /// "Restore All" can run even on an empty Recycle Bin (`needs_recycle_bin` looks at neither the
    /// selection nor the count). `undelete` returns `Ok` even when the collision dialog is
    /// canceled, so letting `success` stand in for a real change would **block `Z` with an
    /// operation that did nothing** — an `Opaque` cannot be undone, so `perform_undo` does not
    /// consume it, and the Undo before it becomes unreachable forever.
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
            "if no item was reverted it is not pushed (the Undo before it is not blocked)"
        );
        assert!(
            state.ui.undo.undo_stack.last().unwrap().is_undoable(),
            "the top stays the previous operation that can be undone"
        );
    }

    /// **Even a partially failed restore is pushed if anything was reverted** (#1784).
    ///
    /// An item whose original location is lost cannot be restored even by Explorer and gives
    /// `failed > 0`, but the items that were reverted have actually moved. A form that looks
    /// only at `success` drops the real change from the history (the same failure as #1764).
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
            "if anything was reverted it is pushed even on failure"
        );
        assert!(
            state.ui.undo.redo_stack.is_empty(),
            "the redo sequence is invalidated"
        );
    }

    /// A restore completion that carries no `TransferUndoInfo` with results is not pushed (#1784).
    ///
    /// This is the case rejected by a file system without the capability (`as_shell_actionable()`
    /// is `None`), where the real entity has not moved at all. If the absence of `undo_info` were
    /// read as "could not be measured = push boldly", `Z` would be blocked here.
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

        assert_eq!(
            state.ui.undo.undo_stack.len(),
            1,
            "if there are no results it is not pushed"
        );
    }

    /// **The Undo of a deletion (restoring via `Z`) must not be pushed twice** (#1784).
    ///
    /// A restore derived from Undo goes through **the same `RESTORE_ITEMS`** as the forward
    /// "Restore All", but it holds an `Undo` context at submission time, so `apply_completion`
    /// consumes it. If an `Opaque` were also stacked here, the history would grow by one operation
    /// and Redo would be blocked.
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
            // The `RestoreItemsJob` of the Undo route does not carry results, but this also pins
            // that the outcome does not change even if it does (the consumption of the context
            // takes effect first).
            Some(restore_info(true)),
        );

        assert!(
            state.ui.undo.undo_stack.is_empty(),
            "the undone operation stays off the undo stack (no `Opaque` is stacked on top)"
        );
        assert_eq!(
            state.ui.undo.redo_stack.len(),
            1,
            "the undone record moves to the redo side"
        );
    }

    // ─── #560 Undo of a copy/move ───────────────────────────────────────────

    /// Returns one shared file system with Recycle Bin capability (equivalent to local). Making
    /// src/dest the same Arc makes `is_same_filesystem` (ptr_eq) true, which meets the
    /// same-file-system condition.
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
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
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

    /// The record of a move holds whether the verification that the transfer actually used was on
    /// (#2621). For both the record of a success and the record of a partial failure.
    ///
    /// Fails when: it is not copied into the record (Redo re-resolves it from the settings, and the
    /// verification attached only that time via the dialog drops).
    #[test]
    fn a_move_record_carries_the_verify_flag() {
        let fs = local_fs();
        for verify in [true, false] {
            match build_transfer_record(
                pending_copy(&fs, true).with_verify(verify),
                Some(clean_info()),
            ) {
                OperationRecord::Move { verify: got, .. } => assert_eq!(got, verify),
                _ => panic!("it is not a Move"),
            }
            match build_partial_transfer_record(
                pending_copy(&fs, true).with_verify(verify),
                Some(clean_info()),
            ) {
                Some(OperationRecord::Move { verify: got, .. }) => assert_eq!(got, verify),
                _ => panic!("it is not a Move"),
            }
        }
    }

    /// The Redo of a Move follows **the recorded value** only for the verification, and otherwise
    /// the forward behavior resolved from the settings.
    ///
    /// Fails when: the verification is re-resolved from the settings (it drops with record true /
    /// setting false, and is attached with record false / setting true), or even things other than
    /// the verification are overwritten by the record.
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

    /// The Redo of a hierarchy-preserving transfer (#1645) carries again **with the same
    /// placement**.
    ///
    /// The record holds only one `dest_dir`, so unless the placement is recorded separately only
    /// Redo flattens, and same-named files from different folders collide in one destination — what
    /// this feature is meant to prevent happens only in Redo. What is checked here is the very item
    /// list that `submit_forward` uses.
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
            "an item with a recorded location goes back to the same subfolder"
        );
        assert!(
            sources[1].rel_dir.is_empty(),
            "an unrecorded item goes directly under the destination (conventional flat transfer)"
        );
    }

    /// The context at submission time derives both the source file system and the placement from
    /// **the same item list that is passed to the job** (#1644 / #1645).
    ///
    /// While the placement was built on the submission side (`submit_transfer`), all tests stayed
    /// green even when it was emptied — a form that derives twice from the same material goes
    /// unnoticed even if only one of them is forgotten when updating.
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
        assert!(
            pt.src_fs.is_some(),
            "the source file system is determined for a selection on one file system"
        );
        assert_eq!(
            pt.placements
                .rel_dirs
                .get(std::path::Path::new("C:\\proj\\src\\a\\x.txt")),
            Some(&vec!["src".to_string(), "a".to_string()]),
            "the placement of an item with a location is recorded"
        );
        assert_eq!(
            pt.placements.rel_dirs.len(),
            1,
            "an item directly under the destination is not carried (empty map = as before)"
        );
    }

    /// The placement must not drop between submission and the record (#1645).
    /// `build_transfer_record` puts the placement of the `PendingTransfer` on the record as is.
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
            _ => panic!("should be a Copy record (the reversibility condition is met)"),
        }
    }

    /// The **destination name** of a flatten copy / flatten move (#1479) also makes a round trip
    /// through the 3 stages of submission -> record -> Redo.
    ///
    /// It is checked **in the same form** as the 3 tests of the hierarchy-preserving copy (#1645).
    /// The place where it fails is the same too: if it drops at any one stage, only Redo goes back
    /// to the source's name, and same-named files from different folders collide in one
    /// destination — what this feature is meant to prevent happens only in Redo.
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

        // 1. The context at submission time derives the destination name from the same item list
        //    that is passed to the job.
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
            "an item keeping the source's name is not carried (empty map = as before)"
        );

        // 2. The record does not drop it.
        let mut recorded = pending_copy(&fs, false);
        recorded.placements.dest_names = pt.placements.dest_names.clone();
        let placements = match build_transfer_record(recorded, Some(clean_info())) {
            OperationRecord::Copy { placements, .. } => placements,
            _ => panic!("should be a Copy record (the reversibility condition is met)"),
        };

        // 3. Redo rebuilds from the record under the same name.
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
            "an item not on the record keeps the source's name (a conventional transfer)"
        );
    }

    // ─── #2030 / #2033 Revert destination of a move that includes descent aggregation ───

    /// The context at submission time of a move that includes descent aggregation (#1984).
    ///
    /// **The placement points at only the 1 folder before expansion** — `expand_descended` runs in
    /// the job layer, so the files underneath have not appeared yet at submission time.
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

    /// One placement queued by the expansion (#2033). `origin` is "the sequence of real names of
    /// the original parent as seen from the revert destination" and "the original real name".
    /// `top_src` is the file-system boundary path of the submitted top-level item (#1319).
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

    /// The results after expansion. The 2 items that were scattered over the hierarchy have landed
    /// in one place under the folded name.
    ///
    /// **The placement is not derived from the spelling** (#2033) — it is the real names that
    /// `expand_descended` in the job layer received from the file system at expansion time,
    /// queued as they are.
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

    /// A transfer on a file system with no path containment relation (a flat-id cloud) and its
    /// results.
    ///
    /// When `descended`, the placement of the results is also queued (#2033). Even with flat ids
    /// the real name at expansion time can be obtained, so **the spelling not being splittable does
    /// not mean it cannot be reverted**.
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

    /// The descent mark is derived from **the same item list that is passed to the job** (#2030 /
    /// #1645).
    ///
    /// Fails when: the mark is forgotten — the record side can no longer tell it from an ordinary
    /// move, and a wrong revert that spills the n items scattered over the hierarchy directly under
    /// `src_parent` with the folded name goes through as it is.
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
        assert!(
            marked.descended,
            "a transfer that includes a descent instruction gets the mark"
        );

        let plain = PendingTransfer::from_sources(
            true,
            &plain,
            fs.clone(),
            PathBuf::from("C:\\dst"),
            Some(PathBuf::from("C:\\proj")),
        );
        assert!(
            !plain.descended,
            "an ordinary transfer does not get the mark"
        );
    }

    /// A transfer with only the mask of a held filter (#2229) also gets the same mark as descent
    /// aggregation — there is no `descend`, but the `mask` causes the expansion, so it is the same
    /// in that the revert destination of each item is needed.
    ///
    /// Fails when: only the presence of `descend` is looked at and `mask` is not (the move of a
    /// masked transfer wrongly goes back directly under `src_parent` with the folded name).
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
        assert!(
            masked.descended,
            "a transfer with only a mask also gets the mark"
        );
    }

    /// A move with descent aggregation becomes reversible by holding **the revert destination of
    /// each item** (#2030).
    ///
    /// Fails when: the slot for the revert destination is not built, or the key is made the source
    /// instead of the destination — either way `submit_reverse` cannot look it up, and the n items
    /// go back directly under `src_parent` with the folded name.
    #[test]
    fn a_descending_move_records_where_each_item_came_from() {
        let fs = local_fs();
        let rec = build_transfer_record(descending_move(&fs), Some(descended_info()));
        let OperationRecord::Move {
            undo_placements, ..
        } = &rec
        else {
            panic!("a move with descent aggregation should also be recorded as reversible");
        };
        let dest = PathBuf::from("C:\\dst\\img_a_x.png");
        assert_eq!(
            undo_placements.rel_dirs.get(&dest),
            Some(&vec!["img".to_string(), "a".to_string()]),
            "the revert destination is the segment list from `src_parent` to the original parent"
        );
        assert_eq!(
            undo_placements.dest_names.get(&dest),
            Some(&"x.png".to_string()),
            "the name is the one before folding"
        );
    }

    /// Puts the results of the source folders removed by a descended move on the record as the
    /// hierarchy `[top_name] + sub_dirs` from `src_parent` (#2784). For both the completed and the
    /// partial-failure build.
    ///
    /// Fails when: they are not put on the record, or `top_name` is dropped leaving only `sub_dirs`
    /// (it would disagree with the relative segment sequence of the folders that the return
    /// transfer of Undo recreates, and the re-pointing to the recreated ID would drop).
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
            panic!("a move with descent aggregation should be recorded as a Move");
        };
        assert_eq!(removed_dirs, &expected, "the record of a completed move");

        let rec = build_partial_transfer_record(descending_move(&fs), Some(info()))
            .expect("the completed part is recorded even on a partial failure");
        let OperationRecord::Move { removed_dirs, .. } = &rec else {
            panic!("the record of a partial failure should also be a Move");
        };
        assert_eq!(
            removed_dirs, &expected,
            "the record of a partially failed move"
        );
    }

    /// A move with descent aggregation **also re-derives the forward placement from the results**
    /// (#2030 / #1645).
    ///
    /// The placement at submission time points at the folder before expansion, so it cannot be
    /// looked up with the files after expansion. Fails when: the value at submission time is put
    /// on the record as it is — only Redo loses the folded name and lands directly under the
    /// destination with the original name, and same-named files from different folders collide in
    /// one destination.
    #[test]
    fn a_descending_move_rewrites_its_forward_placement_for_redo() {
        let fs = local_fs();
        let rec = build_transfer_record(descending_move(&fs), Some(descended_info()));
        let OperationRecord::Move { placements, .. } = &rec else {
            panic!("a move with descent aggregation should also be recorded as reversible");
        };
        assert_eq!(
            placements
                .dest_names
                .get(std::path::Path::new("C:\\proj\\img\\a\\x.png")),
            Some(&"img_a_x.png".to_string()),
            "Redo carries the file after expansion again under the folded name"
        );
        assert!(
            !placements
                .dest_names
                .contains_key(std::path::Path::new("C:\\proj\\img")),
            "the value at submission time that points at the folder before expansion is not kept"
        );
    }

    /// A **copy** that includes descent aggregation also re-derives the forward placement from the
    /// results for Redo (#2033).
    ///
    /// The Undo of a copy sends the created items to the Recycle Bin, so it needs no revert
    /// destination, but **Redo does** — the placement at submission time points at the folder
    /// before expansion, so it cannot be looked up with the files after expansion. Fails when: only
    /// the move side is fixed and the copy is forgotten — only Redo loses the folded name and lands
    /// directly under the destination with the original name, and same-named files from different
    /// folders collide in one destination.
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
            panic!("a Copy record, as the same file system has Recycle Bin capability");
        };
        assert_eq!(
            placements
                .dest_names
                .get(std::path::Path::new("C:\\proj\\img\\a\\x.png")),
            Some(&"img_a_x.png".to_string()),
            "Redo carries the file after expansion again under the folded name"
        );
        assert!(
            !placements
                .dest_names
                .contains_key(std::path::Path::new("C:\\proj\\img")),
            "the value at submission time that points at the folder before expansion is not kept"
        );
    }

    /// A descent copy whose placement cannot be derived falls to the value at submission time,
    /// **without dropping the whole record** (#2033).
    ///
    /// The Undo of a copy only sends the destination to the Recycle Bin, so it needs no revert
    /// destination. Fails when: it is made an `Opaque` by the same rule as a move — a copy that
    /// could have been undone vanishes from the history, and the immediately following `Z` undoes
    /// the previous unrelated operation.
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
            "a copy stays reversible even if the placement cannot be derived"
        );
        assert!(rec.is_undoable());
    }

    /// **It can be reverted even on a file system whose spelling is percent-encoded** (#2033; the
    /// subject of this Issue).
    ///
    /// The boundary paths of SharePoint / OneDrive / Dropbox are encoded by `build_graph_url`, and
    /// the split segments are not real names (`Photo Album` is `Photo%20Album`). #2030 detected
    /// that and fell to irreversible, but now that the record carries **the real name at expansion
    /// time**, it can be reverted without reading the spelling at all.
    ///
    /// Fails when: it goes back to splitting the boundary path without reading the placement of the
    /// results — a name containing `%` is passed to `ensure_dest_subdir`, and **it reverts to
    /// somewhere that is not the original place while claiming success**.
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
            panic!("with the real name carried, even a URL-type cloud is reversible");
        };
        assert_eq!(
            undo_placements.rel_dirs.get(&dest),
            Some(&vec!["Photo Album".to_string()]),
            "the revert hierarchy is the **decoded real name** (not `Photo%20Album`)"
        );
        assert_eq!(
            undo_placements.dest_names.get(&dest),
            Some(&"資料.txt".to_string()),
            "the name is also the real name (not `%E8%B3%87%E6%96%99.txt`)"
        );
    }

    /// **It can be reverted even on a file system with no containment relation between parent and
    /// child (flat id)** (#2033).
    ///
    /// The boundary form of `gdrive://{id}` is the trailing id alone, so `strip_prefix` always
    /// misses. Now that the spelling is no longer split, that case also takes the same route.
    /// Fails when: "it cannot be split so it cannot be reverted" is kept.
    #[test]
    fn a_descending_move_on_a_flat_id_cloud_is_reversible() {
        let fs = local_fs();
        let (pt, info) = flat_id_move(&fs, true);
        let OperationRecord::Move {
            undo_placements, ..
        } = build_transfer_record(pt, Some(info))
        else {
            panic!("reversible even on a flat-id cloud");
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

    /// A descent transfer that **does not have** the placement in the results is irreversible
    /// (#2033).
    ///
    /// Fails when: a key that could not be looked up is silently skipped — only that item loses its
    /// revert destination and lands directly under `src_parent` with the folded name. "Could not be
    /// derived" must not be turned into a default place (#1947).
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

    /// If an item whose place at the source cannot be derived is mixed in, **even one**, it is
    /// irreversible (#2033).
    ///
    /// `origin` becomes `None` when the listing carries a location (= the top-level item was not
    /// directly under the revert destination), and when a spelling that cannot be interpreted as a
    /// one-level child is mixed in. The decision is in exactly one place,
    /// `flatten_descend::origin_of`. Fails when: the record is built with only the items that could
    /// be derived — only part of the batch is restored to a wrong parent.
    #[test]
    fn a_descending_move_with_one_underivable_origin_stays_opaque() {
        let fs = local_fs();
        let mut info = descended_info();
        info.descended_placements
            .get_mut(std::path::Path::new("C:\\proj\\img\\b\\x.png"))
            .expect("premise: both items have a placement")
            .origin = None;
        assert!(matches!(
            build_transfer_record(descending_move(&fs), Some(info)),
            OperationRecord::Opaque { .. }
        ));
    }

    /// The derivation is not imposed on a move that does not include descent (#2030).
    ///
    /// Fails when: "irreversible if the revert destination cannot be derived" is imposed on every
    /// move — on a flat-id cloud, which has no path containment relation, the Undo of **ordinary**
    /// moves is lost across the board.
    #[test]
    fn a_plain_move_keeps_the_previous_way_of_going_back() {
        let fs = local_fs();
        let (pt, info) = flat_id_move(&fs, false);
        let OperationRecord::Move {
            undo_placements, ..
        } = build_transfer_record(pt, Some(info))
        else {
            panic!("an ordinary move stays reversible without the derivation being imposed");
        };
        assert!(
            undo_placements.is_empty(),
            "the revert destination is empty = the conventional way of reverting"
        );
    }

    /// The recorded revert destination **is carried in the item list of the return transfer**
    /// (#2030). It is checked with the same helper that `submit_reverse` builds with.
    ///
    /// Fails when: the slot was built but carrying it is forgotten — only the record is correct,
    /// and the actual Undo spills directly under `src_parent` with the folded name.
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
            panic!("a move with descent aggregation should also be recorded as reversible");
        };
        let sources = placed_sources(dests_of(items), Vec::new(), dest_fs, undo_placements);
        assert_eq!(sources[0].rel_dir, vec!["img", "a"]);
        assert_eq!(sources[0].dest_name.as_deref(), Some("x.png"));
        assert_eq!(sources[1].rel_dir, vec!["img", "b"]);
        assert_eq!(sources[1].dest_name.as_deref(), Some("x.png"));
    }

    /// The record of a partial run (#544) is also decided by the same rule (#2030 / #2033).
    ///
    /// Fails when: only one of the 2 places on the record side is fixed — a move with descent
    /// aggregation that failed midway becomes a target of the manual Undo while holding a wrong
    /// revert destination.
    #[test]
    fn a_partial_descending_move_needs_the_same_placement() {
        let fs = local_fs();
        assert!(
            build_partial_transfer_record(descending_move(&fs), Some(descended_info())).is_some(),
            "descent aggregation that can be derived builds a partial Undo too"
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
            "if it cannot be derived, no partial Undo is built either"
        );
    }

    /// The name of the revert destination is "**the name that actually existed on that file
    /// system**", so a spelling that Windows does not allow is let through (#2030).
    ///
    /// Fails when: the forward generation rule (`is_generatable_name`) is also imposed on the
    /// revert side — a name like `a*b.txt` really exists on Google Drive / WebDAV, so just one such
    /// item **silently erases the Undo of the whole batch**. The check is on the expansion side
    /// (`flatten_descend::origin_of`), but this also verifies that the record side does not
    /// re-check the value it receives and drop it.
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
            panic!("a name that actually existed at the source can be reverted");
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

    /// The shape where a descended folder and a **plain file selected at the same time** are mixed
    /// in the same batch (#2030).
    ///
    /// The `Flatten` arm of `apply_placement` puts the descent instruction **only on directories**
    /// of the selection, so this is the ordinary configuration in real use. Fails when: the
    /// placement is built looking only at the descended part — the plain file has no revert
    /// destination and lands in `src_parent` under its destination name.
    #[test]
    fn a_descending_move_of_a_folder_and_a_loose_file_places_both() {
        let fs = local_fs();
        let mut info = descended_info();
        let loose_src = PathBuf::from("C:\\proj\\top.txt");
        let loose = PathBuf::from("C:\\dst\\top.txt");
        info.items.push((loose_src.clone(), loose.clone()));
        // The expansion queues a placement for the plain file too (the branch for items that were
        // not descended into). It is not folded, so `dest_name` is `None`, and the source is
        // directly under the revert destination.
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
            panic!("a mixed batch should also be recorded as reversible");
        };
        assert!(
            !undo_placements.rel_dirs.contains_key(&loose),
            "no relative hierarchy is put on an item that was directly under the source"
        );
        assert_eq!(
            undo_placements.dest_names.get(&loose),
            Some(&"top.txt".to_string()),
            "the plain file is also reverted under its original name"
        );
        assert_eq!(
            undo_placements
                .rel_dirs
                .get(std::path::Path::new("C:\\dst\\img_a_x.png")),
            Some(&vec!["img".to_string(), "a".to_string()]),
            "the descended part of the same batch keeps its hierarchy"
        );
        assert!(
            !placements.dest_names.contains_key(&loose_src),
            "a plain file that was not folded has no forward rename (it keeps the source's name)"
        );
    }

    // ─── #542 Deciding the revert destination directory (ListView / TreeView) ───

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
        // A ListView selection is a child of the current directory. The revert destination is the
        // current directory itself.
        let current = VirtualPath::Physical(PathBuf::from("C:\\src"));
        let dir = source_parent_dir(FocusedPane::ListView, &current, None);
        assert_eq!(dir, PathBuf::from("C:\\src"));
    }

    #[test]
    fn source_parent_dir_treeview_uses_selected_node_parent() {
        // In a TreeView selection the node itself is the target. current may equal the node, so the
        // parent of the node is the revert destination.
        let node = VirtualPath::Physical(PathBuf::from("C:\\src\\dir"));
        let current = node.clone();
        let dir = source_parent_dir(FocusedPane::TreeView, &current, Some(&node));
        assert_eq!(
            dir,
            PathBuf::from("C:\\src"),
            "the parent of the node (C:\\src) should be the revert destination"
        );
    }

    #[test]
    fn source_parent_dir_treeview_gd_uses_real_parent_folder_id() {
        // The parent of a GD tree node gets the real folder ID by popping the segments in
        // VirtualPath::parent.
        let node = gd(&[
            ("root", "Drive"),
            ("folder_id", "Folder"),
            ("dir_id", "Dir"),
        ]);
        let current = node.clone();
        let dir = source_parent_dir(FocusedPane::TreeView, &current, Some(&node));
        // Parent = the to_path_buf of the GD path without the last segment = the real ID of the
        // nearest segment.
        assert_eq!(dir, PathBuf::from("folder_id"));
    }

    /// The revert destination is returned in the **file-system boundary form** (#963 / PR #1555
    /// review finding).
    ///
    /// In the Undo of a move, this value is passed to the source file system as the **destination
    /// directory** of the return transfer. The `to_path_buf()` of a connection file system (SFTP /
    /// FTP / WebDAV / S3) is the canonical URL, so passing it as is would either trip
    /// `debug_assert_server_path` or write back to a different path on the server (the same shape
    /// as #870). Both branches, the tree (the parent of the node) and the list (the current
    /// directory), are exercised — fixing only one leaves a hole.
    #[test]
    fn source_parent_dir_returns_fs_boundary_form() {
        // (VirtualPath string, tree revert destination, list revert destination, description)
        let cases: &[(&str, &str, &str, &str)] = &[
            (
                "sftp://user@host:22/upload/sub",
                "/upload",
                "/upload/sub",
                "SFTP: a server absolute path (a canonical URL would redirect the return transfer)",
            ),
            (
                "webdav://user@host:8080/dav/docs",
                "/dav",
                "/dav/docs",
                "WebDAV is the same (the shape that trips the assert of #963)",
            ),
            (
                "C:\\src\\dir",
                "C:\\src",
                "C:\\src\\dir",
                "local is equal to the boundary form (no regression of the conventional route)",
            ),
        ];

        for (path, tree_expected, list_expected, why) in cases {
            let node = VirtualPath::from_string(path);
            assert_eq!(
                source_parent_dir(FocusedPane::TreeView, &node, Some(&node)),
                PathBuf::from(*tree_expected),
                "{why} (tree = the parent of the node)"
            );
            assert_eq!(
                source_parent_dir(FocusedPane::ListView, &node, None),
                PathBuf::from(*list_expected),
                "{why} (list = the current directory)"
            );
        }
    }

    #[test]
    fn source_parent_dir_treeview_root_falls_back_to_current() {
        // A root node (no parent) falls back to the current directory.
        let node = gd(&[("root", "Drive")]);
        let current = VirtualPath::Physical(PathBuf::from("C:\\fallback"));
        let dir = source_parent_dir(FocusedPane::TreeView, &current, Some(&node));
        assert_eq!(dir, PathBuf::from("C:\\fallback"));
    }

    #[test]
    fn tree_node_parent_location_rejects_section_pseudo_roots() {
        // Directly under a drive, the parent is the section pseudo root (drives://), so None.
        let drive_root = VirtualPath::Physical(PathBuf::from("C:\\"));
        assert_eq!(tree_node_parent_location(&drive_root), None);

        // An ordinary directory returns its parent as is.
        let node = VirtualPath::Physical(PathBuf::from("C:\\src\\dir"));
        assert_eq!(
            tree_node_parent_location(&node),
            Some(VirtualPath::Physical(PathBuf::from("C:\\src")))
        );

        // The parent of a UNC share root is the server `\\server` (#1489; in #2107 parent() itself
        // is None). A server root is not a real folder, so it is not used as the revert destination
        // (#2086, "refused as root-level").
        let unc_share_root = VirtualPath::Physical(PathBuf::from(r"\\server\share"));
        assert_eq!(tree_node_parent_location(&unc_share_root), None);
    }

    /// A transfer whose sources span several file systems is recorded as irreversible (`Opaque`)
    /// even on a complete success (#1644).
    ///
    /// The source file system of the reverse operation is not determined as one, so the material
    /// itself is not held (`src_fs: None`). Carrying one representative would make the reverse move
    /// **throw the path of another file system at that file system** (the accident shape of #1545).
    /// **The record is not dropped** — if it did not appear on the history, the immediately
    /// following `Z` would undo the previous unrelated operation.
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
                "a mixed transfer is an Opaque (is_move={is_move})"
            );
            assert!(!rec.is_undoable(), "is_move={is_move}");

            // The same for the manual Undo of a partial failure (#544) — this one builds no record
            // at all.
            let partial = PendingTransfer {
                src_fs: None,
                ..pending_copy(&fs, is_move)
            };
            assert!(
                build_partial_transfer_record(partial, Some(clean_info())).is_none(),
                "a mixed transfer builds no partial Undo either (is_move={is_move})"
            );
        }
    }

    /// The access rights before the adjustment are carried **only on the record of a move**
    /// (#1583).
    ///
    /// A move is a re-pointing of the same object, so the return transfer alone does not bring the
    /// permissions back — if the record dropped them, "the inheritance block of the private folder
    /// stays removed although it was undone" would remain. A copy sends the destination itself to
    /// the Recycle Bin, so it holds none (if it did, a record that tries to write back to a
    /// destination that is gone would remain in the history).
    ///
    /// **They are carried on a partial failure (`build_partial_transfer_record`) too** — what was
    /// rewritten up to that point has actually changed, so the manual Undo must be able to revert
    /// it as well.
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
                    "the move dropped the record"
                );
            }
            _ => panic!("it does not become a Move record"),
        }
        match build_partial_transfer_record(pending_copy(&fs, true), Some(info())) {
            Some(OperationRecord::Move { acl_snapshots, .. }) => {
                assert_eq!(
                    acl_snapshots,
                    vec![snapshot.clone()],
                    "the manual Undo of a partial failure dropped the record"
                );
            }
            _ => panic!("it does not become a partial Move record"),
        }
        // A copy has no slot to hold them in the first place (guaranteed by the type). Here it is
        // only checked that it becomes a Copy.
        assert!(matches!(
            build_transfer_record(pending_copy(&fs, false), Some(info())),
            OperationRecord::Copy { .. }
        ));
    }

    /// The revert destination of a synthetic listing is `None` (#1644). `pinned://` must not become
    /// the destination of a return transfer.
    ///
    /// The tree side excluded pseudo roots (those containing `"://"`), but the list side had no
    /// such exclusion. The list branch itself is held outside `source_parent_dir`
    /// (`selection_src_parent`), so here **the value that had to be fixed**, "`pinned://` is
    /// returned if there is no exclusion", is pinned, so that the place of the decision is not
    /// mixed up.
    #[test]
    fn source_parent_dir_of_a_pinned_listing_would_be_the_pseudo_root() {
        let pinned = VirtualPath::from_string("pinned://");
        assert_eq!(
            source_parent_dir(FocusedPane::ListView, &pinned, None),
            PathBuf::from("pinned://"),
            "a synthetic listing passed straight through yields a destination that points nowhere"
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

    /// A move whose source remained (including an item written out after conversion) is an `Opaque`
    /// **even if it returned success** (#2543). `Converted` does not drop `clean`, so without
    /// looking at `move_source_retained` a reversible Move would be queued, and Undo would try to
    /// return the `.docx` next to the Google document that is still there. The same rule as the
    /// failure route (`partial_record_move_with_source_retained_is_none`).
    /// Fails when: `move_source_retained` is not looked at on the success route.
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

    // ─── #576 Overwrites are left to the OS and irreversible, following Explorer ────────

    /// The info for a copy/move in which an overwrite happened (`overwrote == true`) (#576). An
    /// overwrite is left to the OS and loses the old content, so it is non-clean and excluded from
    /// Undo. Also used by the partial-failure tests of #544.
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
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
        }
    }

    #[test]
    fn overwrite_transfer_is_not_reversible() {
        // A copy/move that involves an overwrite is left to the OS, loses the old content and
        // cannot be restored by Undo, so it is record only (#576).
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

    /// A copy whose source and destination file systems are different instances (the shape of
    /// `pending_copy` with only the file systems separated).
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

    /// A mock equivalent to a cloud that can restore from a server-side bin (no shell,
    /// `supports_trash_restore`).
    fn trash_restorable_cloud_fs() -> Arc<dyn FileSystem> {
        let fs = MockFileSystem::new(vec![]);
        fs.set_trash_restore_support(true);
        Arc::new(fs)
    }

    /// #2781: If the destination is local, a copy is reversible even when the source is a different
    /// file system (cloud -> local). Undo only sends the destination to the shell's Recycle Bin and
    /// does not need the source. Fails if the same file system is kept as a requirement.
    #[test]
    fn cross_fs_copy_into_local_is_reversible() {
        let src: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let rec = build_transfer_record(pending_cross_fs_copy(src, local_fs()), Some(clean_info()));
        assert!(matches!(rec, OperationRecord::Copy { .. }));
    }

    /// #2781: A copy to a file system whose deletion goes into a server-side bin that can restore
    /// (Google Drive, MEGA, etc.) is reversible. Fails if the shell capability of the destination
    /// is kept as a requirement.
    #[test]
    fn copy_into_trash_restorable_cloud_is_reversible() {
        let rec = build_transfer_record(
            pending_cross_fs_copy(local_fs(), trash_restorable_cloud_fs()),
            Some(clean_info()),
        );
        assert!(matches!(rec, OperationRecord::Copy { .. }));
    }

    /// #2781: A copy to a destination where deletion is permanent (equivalent to SFTP / WebDAV /
    /// WPD; cannot be restored from a bin) stays irreversible — Undo would become a permanent
    /// deletion. Fails if it is decided by `supports_permanent_delete` (reading the default `false`
    /// as "sent to a bin"), because then even a permanent-deletion destination becomes a target of
    /// Undo.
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

    // ─── #2789 Names shown in the progress and history target of a transfer's Undo / Redo ───

    /// The context and results of a transfer that carried 1 source item (with a display name) to
    /// `dest_path`. On an ID-type file system the end of the boundary path is an ID.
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

    /// The Undo of a copy to an ID-type destination (equivalent to Google Drive / Box / MEGA; the
    /// end of the boundary path is an ID) shows the name at the source in both the progress and the
    /// target of the Undo history. For the records of both a success and a failure midway.
    ///
    /// Fails when: the name is built from the end of the destination path (`abc123` shows up), or
    /// the name at submission time is not copied into the record.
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
            .expect("the completed part is recorded even on a failure midway");
        for rec in [whole, partial] {
            assert!(matches!(rec, OperationRecord::Copy { .. }));
            assert_eq!(source_names(&undo_transfer_sources(&rec)), ["report.pdf"]);
            assert_eq!(rec.transfer_dest_names(), Some(vec!["report.pdf".into()]));
        }
    }

    /// The Undo of a move to an ID-type destination (the return transfer) also shows the name at
    /// the source in the progress.
    ///
    /// Fails when: the item list of the return transfer is named from the end of the destination
    /// path (the form where `placed_sources` used `file_names(&dests)`).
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

    /// The Redo of a transfer whose source is an ID type (cloud -> local) shows the name at the
    /// source. If the destination is local, Undo and the history use the end of the destination
    /// path — the collision-avoidance alias (`photo (2).jpg`) appears only there.
    ///
    /// Fails when: the item list of Redo is named from the end of the source path (`srcid` shows
    /// up), or the recorded name is preferred even when the destination is local (the alias turns
    /// into the original name).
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

    /// **Pinning a known limitation** (`names_at_dest`): an item that landed under a
    /// collision-avoidance alias on a non-local destination is shown under its original name. Even
    /// on a path-type cloud (the end of the URL is percent-encoded) the end is not used as the
    /// name — it falls to the readable side rather than showing an encoded spelling or an ID. Once
    /// the landing name is carried from the job, rewrite this test into a form where the alias
    /// appears.
    ///
    /// Fails when: the end of the path is used as the name even for a non-local destination
    /// (`a%20(2).txt` shows up).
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

    /// An item expanded by descent aggregation (#1984) cannot be looked up with the name at
    /// submission time (whose key is the folder before expansion), so the real name that the file
    /// system returned at expansion time (`DescendOrigin::name`) is used.
    ///
    /// Fails when: the name of the record is looked up only from the table at submission time (the
    /// expanded child shows up as an ID).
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

    /// The record of a copy / move that carried 2 local items to an ID-type destination.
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

    /// The target names of the split records (the done side, the remaining side).
    fn partial_names(outcome: HistoryOutcome) -> (Option<Vec<String>>, Option<Vec<String>>) {
        let HistoryOutcome::Partial { done, rest } = outcome else {
            panic!("it should be split");
        };
        (
            done.record.transfer_dest_names(),
            rest.record.transfer_dest_names(),
        )
    }

    /// Even when an Undo that stopped midway splits the record, the names move to both sides
    /// together with the items (copy / move).
    ///
    /// Fails when: the split does not copy `src_names` (the name of a split side falls to an ID),
    /// or mixes them up.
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

    /// When the ID of the source changes in the Undo of a move reverted to the cloud, the key of
    /// the name is also re-keyed to the new ID — so that the progress of the next Redo can look up
    /// the name.
    ///
    /// Fails when: `src_names` is not re-keyed at the landing of the revert (the new ID shows up in
    /// the progress of Redo).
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
            panic!("it stays a Move");
        };
        assert_eq!(items[0].0, PathBuf::from("gdrive://new"));
        assert_eq!(source_names(&redo_transfer_sources(&rec)), ["a.txt"]);
    }

    #[test]
    fn non_shell_actionable_fs_is_not_reversible() {
        // A same-file-system copy on a file system without Recycle Bin capability (equivalent to a
        // cloud) is not made a target of Undo.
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

    // ─── #542 Undo of a move across file systems ────────────────────────────

    #[test]
    fn cross_fs_clean_move_builds_move_record() {
        // src and dest are different instances (ptr_eq=false) = across file systems. A clean move
        // can be undone with a reverse transfer, so a Move record is built (unlike a copy, the
        // same-file-system condition is not needed).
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
            // The revert destination is the captured src_dir (the source directory).
            OperationRecord::Move { src_parent, .. } => {
                assert_eq!(src_parent, &PathBuf::from("C:\\src"));
            }
            other => panic!("expected Move, got {:?}", std::mem::discriminant(other)),
        }
        assert!(rec.is_undoable());
    }

    #[test]
    fn cross_fs_move_to_cloud_dest_builds_move_record() {
        // A clean move from local to a cloud (no Recycle Bin capability). The reverse move goes
        // through the cross_fs route "return transfer -> delete at the move destination", so it can
        // be undone even if the destination does not support a Recycle Bin (the core case of #542).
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
        // A move from cloud to local. Even if src is ID-based (gdrive://{id}) and `src.parent()`
        // cannot derive the parent folder, the captured src_dir (the real folder ID) is used as the
        // revert destination, so Undo can restore to the original place (the fix of the #542
        // cloud->local direction bug).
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
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
        };
        let pt = PendingTransfer {
            is_move: true,
            src_fs: Some(cloud_src),
            dest_fs: local_dest,
            dest_dir: PathBuf::from("C:\\dst"),
            // The real ID of the source folder captured at submission time.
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

    // ─── #544 Partial-failure rollback (manual Undo record, following Explorer) ─────────

    #[test]
    fn forward_transfer_failure_with_completed_items_records_undoable_copy() {
        // Even on a failure midway, the completed reversible subset (the items of clean_info) is
        // recorded as a Copy for a manual Undo, so that it can be undone with `Z` (Undo) (#544,
        // following Explorer).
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
        // A failure with no completed items (items empty) is not recorded, so an older Undo is not
        // blocked (#544).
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
        // A failure that involved an overwrite is not recorded in Phase 1, because undoing the
        // completed items could lose the old file lost to the overwrite (#544).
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

    /// #2633: Even if the undoable record (`items`) is empty, if the item that failed midway left
    /// something at the destination (`changed_any`), that is a real change and the Redo sequence is
    /// discarded. Nothing is pushed onto `undo_stack`.
    /// Fails when: `changed_any` is not included in `mutated` (an old Redo survives although
    /// something was left, and the next Redo is applied to a state that has diverged from reality)
    /// / even the control `changed_any: false` is discarded.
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

    /// #2781: A cross-file-system copy that failed midway also records the completed part if the
    /// destination has a bin that can restore (the rule is the same as `build_transfer_record`).
    #[test]
    fn partial_record_copy_into_trash_restorable_cloud_is_built() {
        let pt = pending_cross_fs_copy(local_fs(), trash_restorable_cloud_fs());
        assert!(matches!(
            build_partial_transfer_record(pt, Some(clean_info())),
            Some(OperationRecord::Copy { .. })
        ));
    }

    /// #2781: The landings of the descendants (`descendant_items`) noted by the results of the
    /// forward copy are carried in the `descendant_landings` of the records of both a success and a
    /// failure midway.
    /// Fails when: they are not copied into the record (copy to MEGA -> `Z` -> on the first `Y` the
    /// previous landings are empty, and the tags of the descendants are attached to a nonexistent
    /// key made by merely swapping the prefix of the top).
    #[test]
    fn copy_record_keeps_forward_descendant_landings() {
        let landed = HashMap::from([(
            PathBuf::from("C:\\src\\a.txt"),
            vec![crate::application::job_manager::DescendantLanding {
                whole: false,
                src: PathBuf::from("C:\\src\\a.txt\\x"),
                dest: PathBuf::from("/DIRA0001/TOP00001/FIL00001"),
                rel_dir: vec!["a.txt".to_string()],
            }],
        )]);
        // #3451: the renamed children of a path-based end are kept the same way, so that a Redo that
        // merges finds `a~1.txt` of the record by its source.
        for renamed in [false, true] {
            let info = || {
                let mut info = clean_info();
                if renamed {
                    info.renamed_below = landed.clone();
                } else {
                    info.descendant_items = landed.clone();
                }
                info
            };
            let pt = || pending_cross_fs_copy(local_fs(), trash_restorable_cloud_fs());
            let whole = build_transfer_record(pt(), Some(info()));
            let partial = build_partial_transfer_record(pt(), Some(info()));
            for (label, rec) in [("success", Some(whole)), ("failure midway", partial)] {
                let Some(OperationRecord::Copy {
                    descendant_landings,
                    ..
                }) = rec
                else {
                    panic!("{label}: a Copy should be returned");
                };
                assert_eq!(descendant_landings, landed, "{label} renamed={renamed}");
            }
        }
    }

    /// #2781: A copy that failed midway to a destination where deletion is permanent is not
    /// recorded (Undo would become a permanent deletion).
    #[test]
    fn partial_record_copy_into_permanent_delete_fs_is_none() {
        let pt = pending_cross_fs_copy(local_fs(), Arc::new(MockFileSystem::new(vec![])));
        assert!(build_partial_transfer_record(pt, Some(clean_info())).is_none());
    }

    /// #2528: When a transfer that includes the descent of unattended mode fails midway, the
    /// results are the descended children `(S\d\x, D\d\x)`, and `add_native` raises `overwrote`. A
    /// partial record is not pushed — if it were, the Undo of a move would revert directly under
    /// `src_parent` (`S\x`), and the Redo of a copy would drop directly under the destination
    /// (`D\x`).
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
                "a partial record of the descended children was pushed (is_move={is_move})"
            );
        }
    }

    #[test]
    fn partial_record_cross_fs_move_builds_move() {
        // The completed items of a cross-file-system move can be undone with a return transfer
        // (the #542 route), so a Move is built.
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
        // A failure with no completion information (None) has nothing to record.
        let fs = local_fs();
        assert!(build_partial_transfer_record(pending_copy(&fs, false), None).is_none());
    }

    #[test]
    fn partial_record_move_with_source_retained_is_none() {
        // A move whose source remained because the source deletion failed is not recorded, because
        // the Undo (moving dest back to the source) would collide with the existing source (#544
        // Phase 2; the intermediate state is not left alone but stopped safely).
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
        // A move whose source deletion succeeded (move_source_retained=false) builds a reversible
        // Move.
        let fs = local_fs();
        let rec = build_partial_transfer_record(pending_copy(&fs, true), Some(clean_info()));
        assert!(matches!(rec, Some(OperationRecord::Move { .. })));
    }

    #[test]
    fn forward_transfer_failure_with_partial_changes_clears_redo() {
        // Even for a failure that cannot build a reversible record (a copy to a destination where
        // deletion is permanent = dest cannot be sent to a Recycle Bin, #2781), if completed items
        // remain, redo is invalidated as a new forward change (this prevents the history from
        // branching and breaking).
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let src: Arc<dyn FileSystem> = local_fs();
        let dest: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![])); // No Recycle Bin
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
            "a copy to a destination where deletion is permanent pushes no reversible record"
        );
        assert!(
            s.redo_stack.is_empty(),
            "redo is invalidated because a real change remains"
        );
    }

    #[test]
    fn forward_transfer_failure_without_changes_keeps_redo() {
        // A failure with no real change (items empty, no overwrite, no source remaining) keeps
        // redo.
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
        assert_eq!(
            s.redo_stack.len(),
            1,
            "a failure with no real change keeps redo"
        );
    }

    // ─── #561 Multiple steps and hardening ───────────────────────────────────

    /// Builds an Opaque that uses `op_type` as its identifier, so the order within the stack can be
    /// verified.
    fn tagged(n: usize) -> OperationRecord {
        OperationRecord::Opaque { op_type: n }
    }

    fn op_type_of(r: &OperationRecord) -> usize {
        match r {
            OperationRecord::Opaque { op_type } => *op_type,
            _ => panic!("expected Opaque"),
        }
    }

    /// A local file system (with Recycle Bin capability) that treats only the given paths as
    /// "existing".
    fn local_with(paths: Vec<&str>) -> Arc<dyn FileSystem> {
        Arc::new(MockFileSystem::new(paths).shell_actionable())
    }

    #[test]
    fn multi_step_undo_then_redo_round_trips_in_strict_order() {
        // Push three forward operations (the newest is 3); consecutive Undos followed by
        // consecutive Redos must return to the original order exactly.
        let mut s = UndoState::default();
        for n in [1, 2, 3] {
            s.undo_stack.push(tagged(n).into());
        }
        // Consecutive Undos: pop the top and apply a successful Undo.
        for _ in 0..3 {
            let rec = s.undo_stack.pop().unwrap();
            let id = JobId::from_raw(100);
            s.pending.insert(id, JobHistoryContext::Undo(rec));
            s.apply_completion(id, true, None, Vec::new());
        }
        // redo_stack is in the order of the Undos (3, 2, 1).
        assert_eq!(
            s.redo_stack
                .iter()
                .map(|e| op_type_of(&e.record))
                .collect::<Vec<_>>(),
            vec![3, 2, 1]
        );
        assert!(s.undo_stack.is_empty());
        // Consecutive Redos: pop the top and apply a successful Redo.
        for _ in 0..3 {
            let rec = s.redo_stack.pop().unwrap();
            let id = JobId::from_raw(101);
            s.pending.insert(id, JobHistoryContext::Redo(rec));
            s.apply_completion(id, true, None, Vec::new());
        }
        // undo_stack returns to the original order (1, 2, 3).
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
        // A forward operation is not history navigation, so it does not count as in-flight.
        s.pending
            .insert(JobId::from_raw(1), JobHistoryContext::Forward(opaque()));
        assert!(!s.has_inflight_history_job());
        // Undo/Redo is detected as in-flight.
        s.pending
            .insert(JobId::from_raw(2), JobHistoryContext::Undo(opaque().into()));
        assert!(s.has_inflight_history_job());
    }

    #[test]
    fn opaque_record_has_no_target_to_check() {
        // Opaque is never a submission target, so the existence check is always present.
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
        // Undo reverts new_path to old_name, so new_path must exist.
        let rec = rename_rec(local_with(vec!["C:\\new.txt"]));
        assert!(targets_present(&rec, HistoryDirection::Undo));
    }

    #[test]
    fn undo_rename_missing_when_new_path_absent() {
        // If new_path was deleted externally, the Undo target is missing.
        let rec = rename_rec(local_with(vec![]));
        assert!(!targets_present(&rec, HistoryDirection::Undo));
    }

    /// An "unknown" result (`try_exists` returns `Err`), such as a momentary drop of a NAS, keeps
    /// the record (#2140).
    ///
    /// Fails under the mutation that reverts `try_exists` to `exists` (`Err` folds into `false`,
    /// i.e. "absent") and under the mutation that turns it into `matches!(.., Ok(true))`.
    #[test]
    fn undo_keeps_the_record_when_target_presence_is_unknown() {
        let fs: Arc<dyn FileSystem> = Arc::new(
            MockFileSystem::new(vec![])
                .presence_unknown(vec!["C:\\new.txt", "C:\\old.txt"])
                .shell_actionable(),
        );
        assert!(
            !fs.exists(std::path::Path::new("C:\\new.txt")),
            "the bool exists folds Err into false, i.e. a record that relied on it would be dropped"
        );
        let rec = rename_rec(fs);
        assert!(
            targets_present(&rec, HistoryDirection::Undo),
            "keep a record whose presence is unknown (leave it to the job-failure route)"
        );
        assert!(
            targets_present(&rec, HistoryDirection::Redo),
            "same for the Redo side"
        );
    }

    #[test]
    fn redo_rename_checks_old_path() {
        // Redo renames old_path to new_name, so old_path must exist.
        let present = rename_rec(local_with(vec!["C:\\old.txt"]));
        assert!(targets_present(&present, HistoryDirection::Redo));
        let absent = rename_rec(local_with(vec![]));
        assert!(!targets_present(&absent, HistoryDirection::Redo));
    }

    #[test]
    fn undo_create_checks_created_path() {
        // Undo (which deletes created) requires created to exist.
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

    /// The container for a Redo is the **recorded parent**, not one derived back from the created
    /// item (#1855).
    ///
    /// When the name contains a separator the two disagree — creating `a/b` under `C:\dir` gives a
    /// created item `C:\dir\a/b`, and `created.parent()` is `C:\dir\a` (a place nobody created).
    /// If the code reverts to deriving it back, this Redo stops because "the container is
    /// missing".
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
            "Redo should be possible when the recorded parent (C:\\dir) exists"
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
            "Redo should stop when the recorded parent is missing"
        );
    }

    // ─── Batch file creation (#2678) ─────────────────────────────────────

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

    /// The results `(created path, created path)` and the paths the delete job removed.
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
            _ => panic!("expected CreateFiles"),
        }
    }

    fn pending_create_files() -> JobHistoryContext {
        JobHistoryContext::ForwardCreateFiles(PendingCreateFiles {
            fs: local_with(vec![]),
            parent: PathBuf::from("C:\\dir"),
            template: null_template(),
        })
    }

    /// The forward record holds only the results (the files actually created). Even on a partial
    /// failure it is pushed if anything was created, and it is not pushed if nothing was created
    /// (an empty record would waste one step of `Z`).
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
        assert_eq!(
            s.undo_stack.len(),
            1,
            "push it if anything was created, even on failure"
        );
        assert!(
            s.redo_stack.is_empty(),
            "a forward operation invalidates the Redo stack"
        );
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
            "nothing was created, so leave the Redo stack alone"
        );
        let id = JobId::from_raw(2);
        s.pending.insert(id, pending_create_files());
        s.apply_completion(id, true, None, vec![]);
        assert!(
            s.undo_stack.is_empty(),
            "do not push without results, even on success"
        );
    }

    /// The reversibility condition is the same as for batch folder creation (the items go to the
    /// Recycle Bin, so local file systems only; not reversible when the results are empty). Undo
    /// requires the created items to exist, and Redo requires the creation destination to exist.
    #[test]
    fn create_files_undoable_only_on_shell_fs_and_targets_are_created_then_parent() {
        assert!(create_files_record(local_with(vec![]), &["C:\\dir\\a1.txt"]).is_undoable());
        assert!(
            !create_files_record(Arc::new(MockFileSystem::new(vec![])), &["C:\\dir\\a1.txt"])
                .is_undoable()
        );
        assert!(!create_files_record(local_with(vec![]), &[]).is_undoable());

        let rec = create_files_record(local_with(vec![]), &["C:\\dir\\a1.txt", "C:\\dir\\a2.txt"]);
        let (_, undo) = target_paths(&rec, HistoryDirection::Undo).expect("has a target");
        assert_eq!(
            undo,
            vec![
                PathBuf::from("C:\\dir\\a1.txt"),
                PathBuf::from("C:\\dir\\a2.txt")
            ]
        );
        let (_, redo) = target_paths(&rec, HistoryDirection::Redo).expect("has a target");
        assert_eq!(redo, vec![PathBuf::from("C:\\dir")]);
    }

    /// If sending to the Recycle Bin fails for some items in an Undo, the items that were sent go
    /// to the Redo side and the remaining ones go to the Undo side. Putting the whole record back
    /// on the Undo side would make the pre-submission check of the next `Z` fail on the items
    /// already sent, and the remaining files could never be undone again.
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

    /// If a Redo fails for some items (the user created the same name after the Undo), the items
    /// that could be recreated go to the Undo side and the rest go to the Redo side. Putting a
    /// name that could not be created on the Undo side would make the next `Z` send the **user's
    /// file** to the Recycle Bin.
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

        // If nothing could be recreated, the record stays on the Redo side.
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

    /// A successful Redo rebuilds the created items from this run's results. A route with no
    /// results keeps the original record.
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

    /// The batch creation record also gets a step identity (`EntryMeta.id`), like every other
    /// forward completion. Without one, selecting only the later batch creation in the Undo
    /// history list (#1463) would resolve to the older one with the same id 0 and send the files
    /// of the unselected one to the Recycle Bin (PR#2694 review P2).
    #[test]
    fn create_files_records_get_distinct_ids_and_resolve_to_the_selected_one() {
        let mut s = UndoState::default();
        for (n, file) in [(1, "C:\\dir\\a1.txt"), (2, "C:\\dir\\b1.txt")] {
            let id = JobId::from_raw(n);
            s.pending.insert(id, pending_create_files());
            s.apply_completion(id, true, Some(create_files_info(&[file], &[])), vec![]);
        }
        let (a, b) = (s.undo_stack[0].meta.id, s.undo_stack[1].meta.id);
        assert!(
            a != 0 && b > a,
            "numbered and in ascending order ({a}, {b})"
        );
        assert!(s.undo_stack.iter().all(|e| e.meta.recorded_at.is_some()));
        // Selecting only the later of two independent batches resolves to that step alone.
        assert_eq!(
            selective::plan_selective_undo(&s.undo_stack, &[b]),
            Ok(vec![b])
        );

        // The record of a single template creation that left a partial file behind is numbered too.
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

    /// Even if creation from a template (#884) fails, the record is pushed when it could not
    /// delete the partial file and left it behind (the job put it in the results). A failure with
    /// no results is not pushed, as before (PR#2694 review P2, raised again).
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
        assert_eq!(
            s.undo_stack.len(),
            1,
            "push the item left behind so it can be undone"
        );
        assert!(s.redo_stack.is_empty());

        let mut s = UndoState::default();
        let id = JobId::from_raw(2);
        s.pending
            .insert(id, JobHistoryContext::Forward(from_template_record()));
        s.apply_completion(id, false, None, vec![]);
        assert!(
            s.undo_stack.is_empty(),
            "do not push a failure that left nothing behind"
        );

        // When a Redo leaves something behind, the record also moves to the Undo side (putting it
        // back on the Redo side would leak the created item that was left).
        let mut s = UndoState::default();
        let id = JobId::from_raw(3);
        s.pending
            .insert(id, JobHistoryContext::Redo(from_template_record().into()));
        s.apply_completion(id, false, Some(left), vec![]);
        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.redo_stack.is_empty());
    }

    // ─── Batch folder creation (#1365) ───────────────────────────────────────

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
            // The first root belongs to the item `a\x`, and the rest are keyed by the root itself
            // (`(item key, root)`).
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
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
        }
    }

    fn pending_create_dirs() -> JobHistoryContext {
        JobHistoryContext::ForwardCreateDirs(PendingCreateDirs {
            fs: local_with(vec![]),
            parent: PathBuf::from("C:\\dir"),
            entries: vec![vec!["a".to_string(), "x".to_string()]],
        })
    }

    /// Undo checks **only the roots** (intermediate folders and leaves that already existed are not
    /// deleted, so they are not looked at). Redo requires only that the parent where it recreates
    /// the folders exists.
    #[test]
    fn create_dirs_record_undo_trashes_created_roots_only() {
        let roots = ["C:\\dir\\a\\x", "C:\\dir\\b"];
        let rec = create_dirs_record(local_with(vec![]), &roots);
        let (_, undo) = target_paths(&rec, HistoryDirection::Undo).expect("has a target");
        assert_eq!(
            undo,
            roots.iter().map(PathBuf::from).collect::<Vec<_>>(),
            "the Undo target is created_roots only"
        );
        let (_, redo) = target_paths(&rec, HistoryDirection::Redo).expect("has a target");
        assert_eq!(
            redo,
            vec![PathBuf::from("C:\\dir")],
            "the Redo target is the parent"
        );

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

    /// The reversibility condition is the same as for `Duplicate` (the items go to the Recycle Bin,
    /// so local file systems only; not reversible when the results are empty).
    #[test]
    fn create_dirs_is_undoable_only_on_a_shell_actionable_fs_with_roots() {
        assert!(create_dirs_record(local_with(vec![]), &["C:\\dir\\b"]).is_undoable());
        assert!(
            !create_dirs_record(Arc::new(MockFileSystem::new(vec![])), &["C:\\dir\\b"])
                .is_undoable()
        );
        assert!(!create_dirs_record(local_with(vec![]), &[]).is_undoable());
    }

    /// The forward record is pushed **even on failure** if there are results (newly created
    /// roots). If it were pushed only on success, a batch creation where some items failed would
    /// not appear in the history, and the next Undo would undo the operation before it. It is not
    /// pushed when the results are empty (an empty record would waste one step of `Z`).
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
        assert_eq!(
            s.undo_stack.len(),
            1,
            "push it if there is a root, even on failure"
        );
        assert!(
            s.redo_stack.is_empty(),
            "a forward operation invalidates the Redo stack"
        );
        match &s.undo_stack[0].record {
            OperationRecord::CreateDirs { created_roots, .. } => {
                assert_eq!(created_roots, &vec![PathBuf::from("C:\\dir\\a\\x")]);
            }
            _ => panic!("expected CreateDirs"),
        }

        // With empty results (every item failed, or all already existed) nothing is pushed and the
        // Redo stack is left alone.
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
        assert!(
            s.undo_stack.is_empty(),
            "do not push without results, even on success"
        );
    }

    /// The Redo of a batch creation rebuilds the roots from **this run's results** (#1365). If the
    /// user created `a` after the Undo, the Redo of `a\x` newly creates only `a\x`. Pushing it to
    /// the Undo side with the old root `a` would make the next Undo send the user's folder `a` to
    /// the Recycle Bin along with it.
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
        match &s.undo_stack.last().expect("pushed to the Undo side").record {
            OperationRecord::CreateDirs { created_roots, .. } => {
                assert_eq!(created_roots, &vec![PathBuf::from("C:\\dir\\a\\x")]);
            }
            _ => panic!("expected CreateDirs"),
        }
    }

    /// Even if a Redo fails for some items, it is pushed to the Undo side when there are roots that
    /// could be created (#1365). Putting it back on the Redo side would leave the created folders
    /// in no record, so they could not be undone. A failure that created nothing goes back to the
    /// Redo side, as before.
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
        assert_eq!(
            s.undo_stack.len(),
            1,
            "the Undo side when a root could be created"
        );
        assert!(s.redo_stack.is_empty());

        let mut s = UndoState::default();
        let id = JobId::from_raw(2);
        s.pending.insert(id, JobHistoryContext::Redo(record.into()));
        s.apply_completion(id, false, None, vec![]);
        assert!(s.undo_stack.is_empty());
        assert_eq!(
            s.redo_stack.len(),
            1,
            "back to the Redo side when nothing could be created"
        );
    }

    // ─── Duplicate (#1427) ───────────────────────────────────────────────────

    /// Builds a submission item from `(duplicate source, name to create)`. The duplicate
    /// destination is the parent folder of the source (every test in this group has the shape of
    /// an ordinary view with the same parent, so it may be derived from here).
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

    /// #1427: Only **what was actually created** is recorded.
    ///
    /// In a multi-selection duplicate, success or failure is decided per item. Pushing the
    /// submitted list as it is would make the Undo go delete the created items of the failed
    /// ones, and `Z` would advance a single step with "Target not found".
    #[test]
    fn duplicate_record_keeps_only_the_items_that_were_created() {
        let pending = PendingDuplicate {
            fs: local_with(vec![]),
            items: vec![
                dup_item("C:\\dir\\a.txt", "a~1.txt"),
                dup_item("C:\\dir\\b.txt", "b~1.txt"),
            ],
        };
        // The results contain only b (a could not be created, for example because of an abnormal
        // name).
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
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
        };
        let record =
            build_duplicate_record(pending, Some(undo_info)).expect("records when results exist");
        match record {
            OperationRecord::Duplicate { items, .. } => {
                assert_eq!(items.len(), 1, "record only what was created");
                assert_eq!(items[0].item.new_name, "b~1.txt");
                assert_eq!(
                    items[0].created.to_string_lossy(),
                    "C:\\dir/b~1.txt",
                    "the created item holds the job's report as it is"
                );
            }
            other => panic!("expected Duplicate: {:?}", other.is_undoable()),
        }
    }

    /// #1427: Nothing is recorded if nothing was created. Pushing an empty record would make `Z`
    /// consume one step with "Cannot undo" and never reach the operation before it.
    #[test]
    fn duplicate_record_is_absent_when_nothing_was_created() {
        let pending = PendingDuplicate {
            fs: local_with(vec![]),
            items: vec![dup_item("C:\\dir\\a.txt", "a~1.txt")],
        };
        assert!(build_duplicate_record(pending, None).is_none());
    }

    /// #1427: The reversibility condition is the same as for `Create` (the created items go to the
    /// Recycle Bin, so local file systems only).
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
        // A cloud file system (no Recycle Bin capability) is not reversible, because the deletion
        // in the Undo would become a permanent deletion.
        let cloud = OperationRecord::Duplicate {
            fs: Arc::new(MockFileSystem::new(vec![])),
            items,
        };
        assert!(!cloud.is_undoable());
        // With empty results there is nothing to delete.
        let empty = OperationRecord::Duplicate {
            fs: local_with(vec![]),
            items: vec![],
        };
        assert!(!empty.is_undoable());
    }

    /// #1427: Undo requires the created items to exist and Redo requires the duplicate sources to
    /// exist. **All** of them must be checked — counting only one side makes it go delete created
    /// items that were removed externally, or fail trying to recreate from sources that are gone.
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
        // It does not hold when only one of them exists.
        assert!(!targets_present(
            &rec(local_with(vec![created[0]])),
            HistoryDirection::Undo
        ));
        assert!(!targets_present(
            &rec(local_with(vec![sources[0]])),
            HistoryDirection::Redo
        ));
    }

    /// #2261: The Redo of a duplicate must resubmit while keeping the **per-item** `dest_dir`. The
    /// mutation that reverts to the old shape, where a single batch `dest_dir` was carried around,
    /// resubmits the second item to the destination of the first and turns this test red.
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
            "the two recreate jobs from the Redo of a duplicate",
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
            "each item must be resubmitted to its own dest_dir"
        );
    }

    fn dup_record_item(source: &str, new_name: &str, created: &str) -> DuplicateRecordItem {
        DuplicateRecordItem {
            item: dup_item(source, new_name),
            created: PathBuf::from(created),
        }
    }

    /// A record of duplicating two items, `a.txt → a~1.txt` and `b.txt → b~1.txt`.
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
            other => panic!("expected Duplicate: {:?}", other.is_undoable()),
        }
    }

    /// The tag change that copies to the item's created item (as planned).
    fn copied_to(item: &DuplicateRecordItem, created: &str, tag: &str) -> TagKeyChange {
        TagKeyChange::Copied {
            to: duplicate_top_key(item, Path::new(created)).expect("a local path can build a key"),
            tags: vec![crate::domain::tag::TagId::new(tag)],
        }
    }

    /// #2487: The Redo of a duplicate rebuilds the record from **this run's results**. A local
    /// duplicate returns the finished product under the temporary name if renaming from the
    /// temporary name fails, so pushing the record to the Undo side with its recorded `created`
    /// would make the next Undo go delete another item that later used that name. Without results,
    /// the original record is kept.
    ///
    /// The temporary name is returned only on the `Err` where the rename failed
    /// (`duplicate_item`), so the completion arrives as a failure. If every item is in the
    /// results, the whole record moves to the Undo side (`Whole` of `split_duplicate`).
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
        assert_eq!(
            s.undo_stack.len(),
            1,
            "stays one record when every item is in the results"
        );
        assert!(s.redo_stack.is_empty(), "leave nothing on the Redo side");
        assert_eq!(
            dup_created(&s.undo_stack[0].record),
            vec![
                (
                    "a~1.txt".to_string(),
                    PathBuf::from("C:\\dir\\a~1.txt.nfdup-1-2")
                ),
                ("b~1.txt".to_string(), PathBuf::from("C:\\dir\\b~1.txt")),
            ],
            "created is the path from the results; the Redo submission name stays as recorded"
        );

        // Without results (a route that carries no notification) the original record is kept.
        assert_eq!(
            dup_created(&rebuild_redo_record(record.clone(), None)),
            dup_created(&record)
        );
    }

    /// #2487: If a Redo fails for some items, the items that could be recreated go to the Undo
    /// side and the rest go to the Redo side. Putting the whole record back on the Redo side would
    /// leave the recreated items in no record, so they could not be undone. A failure that created
    /// nothing puts the whole record back on the Redo side, as before.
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
        // The user had created the same name as b, giving `AlreadyExists`. Only a could be
        // recreated.
        s.apply_completion(
            id,
            false,
            Some(dup_undo_info(&[("C:\\dir\\a.txt", "C:\\dir\\a~1.txt")])),
            vec![],
        );
        assert_eq!(
            s.undo_stack.len(),
            1,
            "the items that could be recreated go to the Undo side"
        );
        assert_eq!(
            dup_created(&s.undo_stack[0].record),
            vec![("a~1.txt".to_string(), PathBuf::from("C:\\dir\\a~1.txt"))]
        );
        assert_eq!(
            s.redo_stack.len(),
            1,
            "the items that could not be created stay on the Redo side"
        );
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
            "if nothing could be created, the whole record goes back to the Redo side"
        );
    }

    /// A numbered series made from one duplicate source (#2677).
    fn series_dup_items() -> Vec<DuplicateRecordItem> {
        vec![
            dup_record_item("C:\\dir\\a.txt", "a~1.txt", "C:\\dir\\a~1.txt"),
            dup_record_item("C:\\dir\\a.txt", "a~2.txt", "C:\\dir\\a~2.txt"),
            dup_record_item("C:\\dir\\a.txt", "a~3.txt", "C:\\dir\\a~3.txt"),
        ]
    }

    /// #2677: A numbered series made from the same duplicate source is paired with the results
    /// **in order of appearance**. Looking up the first match with `find` on `source` would tie all
    /// three items to the first created item, and `Z` would go delete the same one three times.
    /// The series stops creating the rest as soon as one fails (`DuplicateJob`), so the results
    /// are a run from the start.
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
        let record =
            build_duplicate_record(pending, Some(info)).expect("records when results exist");
        assert_eq!(
            dup_created(&record),
            vec![
                ("a~1.txt".to_string(), PathBuf::from("C:\\dir\\a~1.txt")),
                ("a~2.txt".to_string(), PathBuf::from("C:\\dir\\a~2.txt")),
            ],
            "record the two that were created, each as a pair of its name and its created item"
        );
    }

    /// #2677: If the Redo of a numbered series fails partway, the leading items that could be
    /// recreated go to the Undo side and the rest go to the Redo side. Deciding "done" by whether
    /// `source` is present would mark all three as "done" as soon as one was created, and the
    /// `a~3` that could not be created would vanish from every record.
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

    /// #2677: If only the second item of a numbered series lands under a temporary name in a Redo,
    /// only the key of the second item is re-keyed. With `find` on `source`, every item would see
    /// the result of the first item (as recorded), and no re-keying would happen.
    #[test]
    fn series_redo_landing_tops_follow_each_copy() {
        let items = series_dup_items();
        let info = dup_undo_info(&[
            ("C:\\dir\\a.txt", "C:\\dir\\a~1.txt"),
            ("C:\\dir\\a.txt", "C:\\dir\\a~2.txt.nfdup-1-2"),
            ("C:\\dir\\a.txt", "C:\\dir\\a~3.txt"),
        ]);
        let tops = duplicate_landing_tops(&items, &info);
        assert_eq!(
            tops.len(),
            1,
            "only the second item lands differently: {tops:?}"
        );
        assert_eq!(
            tops[0].0,
            duplicate_top_key(&items[1], Path::new("C:\\dir\\a~2.txt")).unwrap()
        );
        assert_eq!(
            tops[0].1,
            duplicate_top_key(&items[1], Path::new("C:\\dir\\a~2.txt.nfdup-1-2")).unwrap()
        );
    }

    /// #2487: The split on a partial failure also distributes the tag mappings per item. Putting
    /// all of them on the side that could be recreated would attach the tags to the destination of
    /// the item that could not be created — **the same-name item the user made**.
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
                assert_eq!(
                    done.tag_changes,
                    vec![a],
                    "only the mapping of a, which was recreated"
                );
                assert_eq!(
                    rest.tag_changes,
                    vec![b],
                    "the mapping of b stays on the Redo side"
                );
            }
            _ => panic!("expected Partial"),
        }
    }

    /// The results of the Undo delete job that sends the created items to the Recycle Bin.
    /// `deleted` holds the items that can be said with certainty to be gone.
    fn trash_undo_info(deleted: &[&str]) -> TransferUndoInfo {
        TransferUndoInfo {
            deleted_paths: deleted.iter().map(PathBuf::from).collect(),
            changed_any: !deleted.is_empty(),
            ..dup_undo_info(&[])
        }
    }

    /// #2492: If the Undo of a duplicate fails for some items (a lock held by another process,
    /// for example), the items that could be sent to the Recycle Bin go to the Redo side and the
    /// rest go to the Undo side. Putting the whole record back on the Undo side would make the
    /// pre-submission check of the next `Z` fail on the items already sent, and the whole record
    /// would be discarded. If nothing could be sent, the whole record goes to the Undo side; if
    /// everything was sent, the whole record goes to the Redo side.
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

        // b~1 was locked and stayed behind.
        let s = undo_once(&["C:\\dir\\a~1.txt"]);
        assert_eq!(
            s.redo_stack.len(),
            1,
            "the items that were sent go to the Redo side"
        );
        assert_eq!(
            dup_created(&s.redo_stack[0].record),
            vec![("a~1.txt".to_string(), PathBuf::from("C:\\dir\\a~1.txt"))]
        );
        assert_eq!(
            s.undo_stack.len(),
            1,
            "the items that remained go to the Undo side"
        );
        assert_eq!(
            dup_created(&s.undo_stack[0].record),
            vec![("b~1.txt".to_string(), PathBuf::from("C:\\dir\\b~1.txt"))]
        );

        let s = undo_once(&[]);
        assert!(s.redo_stack.is_empty());
        assert_eq!(
            dup_created(&s.undo_stack[0].record).len(),
            2,
            "if nothing could be sent, the whole record goes back to the Undo side"
        );

        let s = undo_once(&["C:\\dir\\a~1.txt", "C:\\dir\\b~1.txt"]);
        assert!(s.undo_stack.is_empty());
        assert_eq!(
            dup_created(&s.redo_stack[0].record).len(),
            2,
            "if everything was sent (e.g. the cancel came after the last item), the whole record goes to the Redo side"
        );
    }

    /// #2492: The split of an Undo also distributes the tag mappings per item. Only the mapping of
    /// `done` (a, which was sent) is canceled out, and the mapping of the remaining b stays in the
    /// record on the Undo side, still attached to b.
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
                assert_eq!(
                    done.tag_changes,
                    vec![a],
                    "cancel out only the mapping of a, which was sent"
                );
                assert_eq!(
                    rest.tag_changes,
                    vec![b],
                    "the mapping of b stays on the Undo side"
                );
            }
            _ => panic!("expected Partial"),
        }
    }

    /// #2492: After the split, the next `Z` targets **only the remaining created items**. Before
    /// the fix the whole record stayed on the Undo side, `targets_present` became false because
    /// the already-sent a~1 was gone, and the whole record was discarded.
    #[test]
    fn after_a_partial_duplicate_undo_the_next_undo_targets_only_the_rest() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending.insert(
            id,
            JobHistoryContext::Undo(
                OperationRecord::Duplicate {
                    // a~1 was sent to the Recycle Bin and only b~1 remains.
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
        let rest = &s
            .undo_stack
            .last()
            .expect("the rest is on the Undo side")
            .record;
        let (_, targets) = target_paths(rest, HistoryDirection::Undo).expect("has a target");
        assert_eq!(targets, vec![PathBuf::from("C:\\dir\\b~1.txt")]);
        assert!(
            targets_present(rest, HistoryDirection::Undo),
            "the next Z can undo the remaining b~1"
        );
    }

    /// #2492: A partial failure of the Undo of a batch creation splits by the roots that were sent
    /// and the roots that remained, and distributes the submitted items by the root they sit
    /// under.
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
            _ => panic!("expected CreateDirs"),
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
                    "the root a that was sent and its item a\\x go to the Redo side"
                );
                assert_eq!(
                    parts(&rest),
                    (
                        vec![vec!["b".to_string()]],
                        vec![PathBuf::from("C:\\dir\\b")]
                    ),
                    "the root b that remained goes to the Undo side"
                );
            }
            _ => panic!("expected Partial"),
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

    /// #2492: A partial failure of the Undo of a shortcut splits by the `.lnk` that was sent and
    /// the `.lnk` that remained.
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
            _ => panic!("expected Shortcut"),
        };
        let info = trash_undo_info(&["C:\\dir\\a.txt.lnk"]);
        match split_history_outcome(&entry, true, false, Some(&info)) {
            HistoryOutcome::Partial { done, rest } => {
                assert_eq!(
                    lnks(&done),
                    vec![items[0].clone()],
                    "a, which was sent, goes to the Redo side"
                );
                assert_eq!(
                    lnks(&rest),
                    vec![items[1].clone()],
                    "b, which remained, goes to the Undo side"
                );
            }
            _ => panic!("expected Partial"),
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

    /// #2492: When a partial failure of the Undo of a batch creation goes through completion
    /// handling, the roots that were sent are pushed to the Redo side and the roots that remained
    /// to the Undo side. The creation job case-folds the roots (case-insensitively), so in
    /// `A | a\b | C` the `a\b` sits under the root `A` — looking it up with `Path::starts_with`
    /// would drop `a\b` to the remaining side, and the Redo of `A` would not recreate the `A\b`
    /// that was sent to the Recycle Bin. After the split, the next `Z` looks only at the remaining
    /// `C`.
    #[test]
    fn partial_create_dirs_undo_keeps_case_folded_entries_with_their_root() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending.insert(
            id,
            JobHistoryContext::Undo(
                OperationRecord::CreateDirs {
                    // A was sent to the Recycle Bin and only C remains.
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
            _ => panic!("expected CreateDirs"),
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
            "a\\b is redone together with A"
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
            "the next Z can undo the remaining C"
        );

        // Conversely, if A remained and C was sent, a\b stays on the Undo side together with A (if
        // the check for "sits under" were case-sensitive, a\b would flow to the side of C and drop
        // out of the record of the remaining A).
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
            panic!("expected Partial");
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
            "a\\b goes to the Undo side together with the remaining A"
        );
    }

    /// #2492: Even when the shell's recreation (#2344) gives a root another name (`A (2)`), the
    /// items are distributed by the root that was actually followed, not by the spelling of the
    /// input. When only B was sent in `A\x | B`, the `A\x` composed from the input does not match
    /// the remaining root `A (2)`, so looking it up by the composed path would put `A\x` on the
    /// side that was sent and leave the items of the remaining record empty (a later Redo would
    /// create nothing).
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
            _ => panic!("expected CreateDirs"),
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
            "A\\x stays on the Undo side together with the remaining root A (2)"
        );
    }

    /// #2492: A record whose `entry_roots` does not have the same count as `entries` is not split
    /// (a defense against a contract violation).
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

    /// #2492: From the results `(item key, root)`, builds `created_roots` (deduplicated) and the
    /// per-item `entry_roots` (`None` for an item that created nothing). The rebuild in a Redo
    /// builds the same mapping.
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
            _ => panic!("expected CreateDirs"),
        };

        let built = build_create_dirs_record(
            PendingCreateDirs {
                fs: local_with(vec![]),
                parent: PathBuf::from("C:\\dir"),
                entries: entries.clone(),
            },
            Some(info.clone()),
        )
        .expect("records when there is a root");
        assert_eq!(
            facts(&built),
            (expected_roots.clone(), expected_entry_roots.clone())
        );

        // Redo: rebuild the stale mapping (to other roots) from the results.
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
            facts(&s.undo_stack.last().expect("pushed to the Undo side").record),
            (expected_roots, expected_entry_roots)
        );
    }

    /// #2492: When a partial failure of the Undo of a shortcut goes through completion handling,
    /// the `.lnk` that was sent is pushed to the Redo side and the `.lnk` that remained to the
    /// Undo side, and the next `Z` looks only at the remaining one.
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
            _ => panic!("expected Shortcut"),
        };
        assert_eq!(s.redo_stack.len(), 1);
        assert_eq!(lnks(&s.redo_stack[0].record), vec![items[0].clone()]);
        assert_eq!(s.undo_stack.len(), 1);
        let rest = &s.undo_stack[0].record;
        assert_eq!(lnks(rest), vec![items[1].clone()]);
        assert!(targets_present(rest, HistoryDirection::Undo));
    }

    /// #2487: A partial failure where the split and the re-keying of the landing overlap — a
    /// lands under a temporary name, and b fails with `AlreadyExists`. The distribution is done by
    /// the **planned** key, and the re-keying comes after it. In the reverse order the mapping of
    /// a would fall to the Redo side, whereas the b on the Redo side keeps the planned key (the
    /// destination it will recreate next, not the user's same-name item).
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
            "the Undo side holds the mapping of a under the key of the actual landing"
        );
        assert_eq!(s.redo_stack.len(), 1);
        assert_eq!(
            s.redo_stack[0].tag_changes,
            vec![b_planned],
            "the Redo side holds only the mapping of b, under the planned key"
        );
    }

    /// #2487: For an item whose landing in a Redo differs from the record, the tags to copy are
    /// also applied to the actual landing (both the change to apply and the change to re-push go
    /// through `history_tag_changes`). An item whose landing is the same is left as it is.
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
        // Undo (which sends the created items to the Recycle Bin) cancels out the record as it is.
        assert_eq!(
            history_tag_changes(&entry, true, Some(&info)),
            entry.tag_changes
        );
    }

    /// The record of duplicating the folder `C:\dir\F` as `F - Copy`, with the tags of the folder
    /// itself, `A.txt`, `b.txt` and `sub\c.txt` copied below it (#3465).
    fn dup_dir_entry() -> HistoryEntry {
        let item = dup_record_item("C:\\dir\\F", "F - Copy", "C:\\dir\\F - Copy");
        HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Duplicate {
                fs: local_with(vec![]),
                items: vec![item],
            },
            tag_changes: ["", "\\A.txt", "\\b.txt", "\\sub\\c.txt"]
                .iter()
                .map(|rest| copied_at(Path::new(&format!("C:\\dir\\F - Copy{rest}"))))
                .collect(),
            tag_spans: None,
        }
    }

    /// #3465 (the reproduction of the Issue): the Redo of a duplicate creates the folder anew, and
    /// `A.txt` was deleted from the source after the Undo. Only the job's probe tells; its tag must
    /// not go to a name with no file. The others follow, also where the item landed under another
    /// name than the record (#2487), and a folder gone below takes the tags of what was in it
    /// along. Fails when: `gone_sources` is not read for a duplicate, or read after the landing is
    /// re-pointed.
    #[test]
    fn a_duplicate_redo_skips_files_gone_from_the_source() {
        let entry = dup_dir_entry();
        let at = |landing: &str, rest: &str| copied_at(Path::new(&format!("{landing}{rest}")));
        let planned = "C:\\dir\\F - Copy";
        let redone = |landing: &str, gone: &str| {
            let info = with_gone(
                dup_undo_info(&[("C:\\dir\\F", landing)]),
                &[(PathBuf::from(gone), false)],
            );
            history_applied_tag_changes(&entry, false, true, Some(&info))
        };
        assert_eq!(
            redone(planned, "C:\\dir\\F\\A.txt"),
            vec![
                at(planned, ""),
                at(planned, "\\b.txt"),
                at(planned, "\\sub\\c.txt")
            ]
        );
        let actual = "C:\\dir\\F - Copy.nfdup-1-2";
        assert_eq!(
            redone(actual, "C:\\dir\\F\\A.txt"),
            vec![
                at(actual, ""),
                at(actual, "\\b.txt"),
                at(actual, "\\sub\\c.txt")
            ]
        );
        assert_eq!(
            redone(planned, "C:\\dir\\F\\sub"),
            vec![
                at(planned, ""),
                at(planned, "\\A.txt"),
                at(planned, "\\b.txt")
            ]
        );
    }

    /// #3465: where the source folder tells names apart by case, `a.txt` being gone says nothing
    /// about `A.txt`. Elsewhere it is the same file. Fails when: case is always folded, or never.
    #[test]
    fn a_duplicate_redo_reads_a_gone_source_by_the_case_rule_of_its_folder() {
        let entry = dup_dir_entry();
        let gone = |exact| {
            let info = with_gone(
                dup_undo_info(&[("C:\\dir\\F", "C:\\dir\\F - Copy")]),
                &[(PathBuf::from("C:\\dir\\F\\a.txt"), exact)],
            );
            history_applied_tag_changes(&entry, false, true, Some(&info))
        };
        let mut without_a = entry.tag_changes.clone();
        without_a.remove(1);
        assert_eq!(gone(false), without_a);
        assert_eq!(gone(true), entry.tag_changes);
    }

    /// #3465 (PR #3470 review): in a folder that tells case apart, `A\F` and `a\F` are duplicated
    /// in one operation, and only `A\F\x.txt` is gone. The tag of `a\F~1\x.txt`, the other
    /// product, stays: each change is matched only against the rows of its own item. Fails when:
    /// the rows of every item are matched against every change (the destination is compared with
    /// case folded).
    #[test]
    fn a_duplicate_redo_keeps_the_tag_of_another_product_that_differs_only_in_case() {
        let upper = dup_record_item("C:\\s\\A\\F", "F~1", "C:\\s\\A\\F~1");
        let lower = dup_record_item("C:\\s\\a\\F", "F~1", "C:\\s\\a\\F~1");
        let upper_x = copied_at(Path::new("C:\\s\\A\\F~1\\x.txt"));
        let lower_x = copied_at(Path::new("C:\\s\\a\\F~1\\x.txt"));
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Duplicate {
                fs: local_with(vec![]),
                items: vec![upper, lower],
            },
            tag_changes: vec![upper_x, lower_x.clone()],
            tag_spans: None,
        };
        let mut info = dup_undo_info(&[
            ("C:\\s\\A\\F", "C:\\s\\A\\F~1"),
            ("C:\\s\\a\\F", "C:\\s\\a\\F~1"),
        ]);
        // The job asks the folder of every component: below `C:\s` each tells case apart.
        let gone = PathBuf::from("C:\\s\\A\\F\\x.txt");
        info.gone_sources = vec![crate::application::job_manager::GoneSource {
            item: crate::application::job_manager::UnarrivedItem {
                fs: crate::application::job_manager::SourceFs(local_fs()),
                exact_components: vec![true; gone.components().count()],
                path: gone,
            },
            arrived_in: Vec::new(),
        }];
        assert_eq!(
            history_applied_tag_changes(&entry, false, true, Some(&info)),
            vec![lower_x]
        );
    }

    /// PR #3472 review: a file restored while the Redo of a numbered duplicate ran is in the second
    /// product only, so only that one gets the tag. Fails when: `arrived_in` is not read, or is matched
    /// with the wrong product.
    #[test]
    fn a_duplicate_redo_tags_a_restored_file_only_where_it_arrived() {
        let first = dup_record_item("C:\\dir\\F", "F~1", "C:\\dir\\F~1");
        let second = dup_record_item("C:\\dir\\F", "F~2", "C:\\dir\\F~2");
        let in_second = copied_at(Path::new("C:\\dir\\F~2\\x.txt"));
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Duplicate {
                fs: local_with(vec![]),
                items: vec![first, second],
            },
            tag_changes: vec![
                copied_at(Path::new("C:\\dir\\F~1\\x.txt")),
                in_second.clone(),
            ],
            tag_spans: None,
        };
        let mut info = with_gone(
            dup_undo_info(&[
                ("C:\\dir\\F", "C:\\dir\\F~1"),
                ("C:\\dir\\F", "C:\\dir\\F~2"),
            ]),
            &[(PathBuf::from("C:\\dir\\F\\x.txt"), false)],
        );
        info.gone_sources[0].arrived_in = vec![PathBuf::from("C:\\dir\\F~2")];
        assert_eq!(
            history_applied_tag_changes(&entry, false, true, Some(&info)),
            vec![in_second]
        );
    }

    /// #3465: only what is applied now is narrowed. The record put on the Undo keeps the change, so
    /// that a later Redo, after the file is back, tags it. Fails when: the record is narrowed too.
    #[test]
    fn a_duplicate_redo_without_a_gone_file_keeps_its_change_in_the_record() {
        let entry = dup_dir_entry();
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(entry.clone()),
            true,
            Some(with_gone(
                dup_undo_info(&[("C:\\dir\\F", "C:\\dir\\F - Copy")]),
                &[(PathBuf::from("C:\\dir\\F\\A.txt"), false)],
            )),
        );
        assert_eq!(s.undo_stack[0].tag_changes, entry.tag_changes);
    }

    /// #3465: the Redo of a duplicate asks about the sources of the tagged files below its created
    /// items, by the path below each. Not the items themselves, not a key outside every item, and
    /// each source once, also in a numbered series (#2677) that duplicates one source twice. On a
    /// file system whose keys go by identity nothing is asked. Fails when: one of those is asked,
    /// or a child is turned back by a prefix of the source instead of the created item.
    #[test]
    fn the_redo_of_a_duplicate_probes_the_sources_of_the_tagged_files_below_its_items() {
        let mut entry = dup_dir_entry();
        let second = dup_record_item("C:\\dir\\F", "F - Copy (2)", "C:\\dir\\F - Copy (2)");
        entry
            .tag_changes
            .push(copied_at(Path::new("C:\\dir\\F - Copy (2)\\b.txt")));
        entry
            .tag_changes
            .push(copied_at(Path::new("C:\\dir\\other.txt")));
        if let OperationRecord::Duplicate { items, .. } = &mut entry.record {
            items.push(second);
        }
        let below = |rest: &str| SourceProbe {
            item: PathBuf::from("C:\\dir\\F"),
            path: PathBuf::from(format!("C:\\dir\\F\\{rest}")),
        };
        assert_eq!(
            redo_duplicate_probe_sources(&entry),
            vec![below("A.txt"), below("b.txt"), below("sub\\c.txt")]
        );
        if let OperationRecord::Duplicate { fs, .. } = &mut entry.record {
            *fs = Arc::new(
                MockFileSystem::new(Vec::new()).with_flat_id_children("/IDFOLDER", vec![]),
            );
        }
        assert!(redo_duplicate_probe_sources(&entry).is_empty());
    }

    // ─── Links (#1342) ───────────────────────────────────────────────────────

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
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
        }
    }

    /// #1342: Only **what was actually created** is recorded. Nothing is recorded if `undo_info`
    /// is missing or the results are empty.
    #[test]
    fn build_link_record_keeps_only_created_items() {
        let pl = pending_link(crate::domain::link::LinkMode::Symbolic { relative: false });
        let undo_info = link_undo_info(vec![("C:\\src\\a.txt", "C:\\dst\\a.txt")], true, false);
        let record = build_link_record(pl, Some(undo_info)).expect("records when results exist");
        match record {
            OperationRecord::Link {
                dest_dir, items, ..
            } => {
                assert_eq!(dest_dir, PathBuf::from("C:\\dst"));
                assert_eq!(items, vec![link_item("C:\\src\\a.txt", "C:\\dst\\a.txt")]);
            }
            other => panic!("expected Link: {:?}", other.is_undoable()),
        }

        let empty_items = pending_link(crate::domain::link::LinkMode::HardOrJunction);
        assert!(
            build_link_record(empty_items, Some(link_undo_info(vec![], true, false))).is_none(),
            "do not record when the results are empty"
        );

        let no_info = pending_link(crate::domain::link::LinkMode::HardOrJunction);
        assert!(
            build_link_record(no_info, None).is_none(),
            "do not record without undo_info"
        );
    }

    /// #1342: Results that hold only what was created before a failure partway or a cancel
    /// (`clean == false` and `overwrote == false`) are still handled as a `Link`, because deleting
    /// the created links reverts them.
    #[test]
    fn a_partially_failed_link_result_keeps_the_created_links() {
        let pl = pending_link(crate::domain::link::LinkMode::HardOrJunction);
        let undo_info = link_undo_info(vec![("C:\\src\\a.txt", "C:\\dst\\a.txt")], false, false);
        let record = build_link_record(pl, Some(undo_info)).expect("records when results exist");
        match record {
            OperationRecord::Link { items, .. } => assert_eq!(items.len(), 1),
            other => panic!("expected Link: {:?}", other.is_undoable()),
        }
    }

    /// #1342: The Undo of links sends only the created links to the Recycle Bin. It does not drag
    /// in the link targets.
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
            "the delete job from the Undo of links",
        );
        let deleted = fs
            .get_calls()
            .into_iter()
            .find_map(|c| match c {
                crate::tests::mocks::file_system_mock::CallLog::DeleteItems(paths) => Some(paths),
                _ => None,
            })
            .expect("a delete job should be submitted");
        assert_eq!(
            deleted,
            vec![PathBuf::from("C:\\dst\\a.txt")],
            "send only the created links to the Recycle Bin (not the link targets)"
        );
    }

    /// The note taken from an item whose creation time is `secs` seconds (#2369).
    fn link_identity(secs: u64) -> crate::domain::link::LinkIdentity {
        use crate::tests::mocks::GetItemStep::Created;
        let at = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        let probe = MockFileSystem::new(vec![]);
        probe.script_get_item(PathBuf::from("C:\\probe"), vec![Created(at)]);
        crate::domain::link::LinkIdentity::of(&probe.get_item(Path::new("C:\\probe")).unwrap())
            .expect("a note can be taken from an item with a timestamp")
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
            other => panic!("expected Link: {:?}", other.is_undoable()),
        }
    }

    /// #2369: Each item of the record holds the note taken right after creation. A link whose note
    /// could not be taken has `None` (the Undo deletes it without checking). If they were mixed
    /// up, the check in the Undo would fail against the note of another link.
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
        match build_link_record(pl, Some(info)).expect("records when results exist") {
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
            other => panic!("expected Link: {:?}", other.is_undoable()),
        }
    }

    /// The names held by `overwritten` in a link record (panics for anything but a Link).
    fn link_overwritten_names(record: &OperationRecord) -> Vec<String> {
        match record {
            OperationRecord::Link { overwritten, .. } => overwritten.clone(),
            other => panic!("expected Link: {:?}", other.is_undoable()),
        }
    }

    /// Replaces the `overwritten` of `record` (a Link).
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

    /// #2380: A link made by replacing something is removed from `items` (what the Undo deletes),
    /// and only its name is held in `overwritten`. Without that, the Undo would delete an
    /// overwrite that cannot be reverted.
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
        let record = build_link_record(pl, Some(info)).expect("records when results exist");
        assert_eq!(link_paths(&record), vec![PathBuf::from("C:\\dst\\b.txt")]);
        assert_eq!(link_overwritten_names(&record), vec!["a.txt".to_string()]);
    }

    /// #2380: If the first item replaces an existing a.txt and the second item with the same name
    /// replaces that link, the same path appears twice in the results (`overwritten` holds only
    /// the first one's). Only one link remains, so both are removed and the count to report is
    /// also 1.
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
        let record = build_link_record(pl, Some(info)).expect("records when results exist");
        assert_eq!(link_paths(&record), vec![PathBuf::from("C:\\dst\\b.txt")]);
        assert_eq!(link_overwritten_names(&record), vec!["a.txt".to_string()]);
    }

    /// #2380: If the second item with the same name replaces a newly created a.txt (replacing its
    /// own link does not count as an overwrite), the same path appears twice in the results. What
    /// exists now is the later link, so the two are merged into one item using the later source
    /// and note. Without the merge, the Undo would check the same path twice and the Redo would
    /// create the same name twice.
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
        let record = build_link_record(pl, Some(info)).expect("records when results exist");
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
            other => panic!("expected Link: {:?}", other.is_undoable()),
        }
    }

    /// #2380: If there are only replaced links, there is nothing the Undo can delete, so the
    /// record is an `Opaque`.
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

    /// #2380: A link left by a rollback next to a replacement (a survivor) is put in the `Link`
    /// so the Undo can delete it.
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
        match build_link_record(pl, Some(info)).expect("records when results exist") {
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
            other => panic!("expected Link: {:?}", other.is_undoable()),
        }
    }

    /// #2380: Even when the record is rebuilt on the completion of a Redo, the names the original
    /// record made "by overwriting" are not lost. What the Redo newly overwrote is added without
    /// duplicates.
    #[test]
    fn rebuild_redo_record_keeps_the_overwritten_names() {
        let record = with_overwritten(
            link_record(vec![link_item("C:\\src\\b.txt", "C:\\dst\\b.txt")]),
            &["a.txt"],
        );
        let info = link_undo_info(vec![("C:\\src\\b.txt", "C:\\dst\\b.txt")], true, false);
        let rebuilt = rebuild_redo_record(record.clone(), Some(info));
        assert_eq!(link_overwritten_names(&rebuilt), vec!["a.txt".to_string()]);

        // After the Undo, another process created b.txt and the Redo overwrote it at the conflict
        // prompt: b.txt leaves `items` and is added after the original a.txt, and c.txt is the
        // remaining item.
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
            "original first, then new, without duplicates"
        );
        assert_eq!(link_paths(&rebuilt), vec![PathBuf::from("C:\\dst\\c.txt")]);
    }

    /// #2380: Even when the Undo of links splits the record on a partial failure, `overwritten` is
    /// held by both done and rest (so the count can be reported by the Undo on either side).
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
            panic!("expected a split into the settled part and the held part");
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

    /// #2380: The count reported in the toast comes only from the `overwritten` of a `Link`. Any
    /// other record gives 0.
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

    /// #2369: Items that the Undo of links left because it could not query them go to the undo
    /// side, and items that were settled go to the redo side. Putting the whole record back on
    /// the undo side would re-check even the items already sent, and moving the whole record to
    /// the redo side would leave the held links impossible to delete ever again.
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
            panic!("expected a split into the settled part and the held part");
        };
        assert_eq!(
            link_paths(&done.record),
            vec![PathBuf::from("C:\\dst\\a.txt")]
        );
        assert_eq!(
            link_paths(&rest.record),
            vec![PathBuf::from("C:\\dst\\b.txt")]
        );

        // If every item is settled it is treated the same as a success, and if nothing is settled
        // the record is left as it is.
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
        // A failure of a Redo is not split (a Redo does not write `settled`).
        info.links.settled = vec![PathBuf::from("C:\\dst\\a.txt")];
        assert!(matches!(
            split_history_outcome(&entry, false, false, Some(&info)),
            HistoryOutcome::Unchanged
        ));
    }

    /// #2369: The Undo of links does not check for existence before submission. Discarding the
    /// whole record because one item is missing would make the remaining links of the same record
    /// impossible to undo (the job handles the check and the missing items per item).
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

    /// #2369: The completion of a Redo rebuilds the record with the note of the recreated link.
    /// With the old note, the check in the next Undo would judge it "swapped" and could not delete
    /// the link.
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
            other => panic!("expected Link: {:?}", other.is_undoable()),
        }
        // Without results the original record is kept (so no Undo target is missed).
        match rebuild_redo_record(record, None) {
            OperationRecord::Link { items, .. } => {
                assert_eq!(items[0].identity, Some(link_identity(2)));
            }
            other => panic!("expected Link: {:?}", other.is_undoable()),
        }
    }

    /// #1342: The Redo of links recreates them under the recorded names in the same `dest_dir`.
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
            "the create job from the Redo of links",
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
            "recreate the links under the recorded names"
        );
    }

    #[test]
    fn undo_delete_checks_trash_paths() {
        // Undo (which restores from the Recycle Bin) requires the captured trash_paths to exist.
        let trash = "C:\\$Recycle.Bin\\x\\$R1.txt";
        let present = delete_record(local_with(vec![trash]), vec![PathBuf::from(trash)]);
        assert!(targets_present(&present, HistoryDirection::Undo));
        // If the shell item in the Recycle Bin was deleted externally (the Recycle Bin was emptied,
        // for example), it is missing.
        let absent = delete_record(local_with(vec![]), vec![PathBuf::from(trash)]);
        assert!(!targets_present(&absent, HistoryDirection::Undo));
    }

    #[test]
    fn undo_copy_checks_dest_redo_checks_src() {
        let src = "C:\\src\\a.txt";
        let dst = "C:\\dst\\a.txt";
        let items = vec![(PathBuf::from(src), PathBuf::from(dst))];
        // Undo sends the created dest to the Recycle Bin, so dest must exist.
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
        // Redo copies src again, so src must exist.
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
        // A dest_fs with no Recycle Bin capability (the cloud equivalent) is treated as present
        // without looking at exists (to avoid blocking the UI).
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

    // ─── #2496 Partial failure of the Undo / Redo of a move ──────────────────

    fn src_of(i: usize) -> PathBuf {
        PathBuf::from(format!("C:\\src\\a{}.txt", i + 1))
    }

    fn dest_of(i: usize) -> PathBuf {
        PathBuf::from(format!("C:\\dst\\a{}.txt", i + 1))
    }

    /// A move record of three items (`C:\src\a{n}.txt -> C:\dst\a{n}.txt`). Each item carries
    /// accompanying information: the forward placements (source key: hierarchy for items 0 and 1,
    /// a name for item 2), the restore-destination placements (destination key: hierarchy for item
    /// 0, names for items 1 and 2), and the notes of the access rights (items 0 and 1, plus one
    /// that belongs to no item).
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

    /// The results of a revert (`undo`) / Redo. `done` holds the 0-based numbers of the items that
    /// were carried, and `landed` holds landing overrides (number -> landing path). A revert goes
    /// `dest -> src`, and a Redo goes `src -> dest`.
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
            _ => panic!("a Move should be returned"),
        }
    }

    /// #2496: If the Undo of a move (the return transfer) partially fails, only the items that
    /// were reverted (items 0 and 2) go to the Redo, and the item that could not be reverted
    /// (item 1) stays in the Undo. Putting the whole record back into the Undo would make the
    /// pre-submission check of the next `Z` fail on the destinations already reverted and the
    /// whole record would be discarded, so the rest could never be reverted and the reverted ones
    /// could not be redone either.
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

    /// #2496: After the split, the next `Z` checks only the destinations of the rest (it is not
    /// discarded because of the destinations already reverted).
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
            .expect("a Move has targets");
        assert_eq!(paths, vec![dest_of(1)]);
    }

    /// #2496: The Redo is symmetric. Only the items that were carried go to the Undo, and the rest
    /// stay in the Redo.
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
            .expect("a Move has targets");
        assert_eq!(paths, vec![src_of(0), src_of(2)]);
    }

    /// #2496: The per-item accompanying information (the forward placements, the
    /// restore-destination placements, the notes of the access rights, and the tags) moves with
    /// the items. A note that belongs to no item goes to the side that remains (the side that will
    /// be reverted next).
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
            panic!("a Partial should be returned");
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
            _ => panic!("a Move should be returned"),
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

    /// #2496: Without spans, it cannot be decided which changes belong to the items that were
    /// reverted, so all of them go to the side that remains.
    #[test]
    fn partial_move_without_spans_keeps_all_tags_on_rest() {
        let entry = move3(vec![tag_moved(1), tag_moved(2)], None);
        let info = move_progress(true, &[0], &[]);
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, false, Some(&info))
        else {
            panic!("a Partial should be returned");
        };
        assert!(done.tag_changes.is_empty());
        assert_eq!(rest.tag_changes, vec![tag_moved(1), tag_moved(2)]);
    }

    /// #2496: When the source remained (a revert across file systems failed to delete the source),
    /// the record is not split. The items that were carried exist on both sides, and whichever side
    /// they are moved to, the next operation collides with the real entity that remained. Neither
    /// all items nor zero items are split either.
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

    /// #2502: An item for which the shell's confirmation was answered with [Skip] in a return
    /// transfer does not appear in the results even if the transfer returns **success**. Moving the
    /// whole record to the Redo on success alone would make the pre-submission check of the next
    /// `Y` fail on item 1, which was skipped and remains at the destination, and the whole record
    /// would be discarded. Only the items that were reverted go to the Redo, and the rest stay in
    /// the Undo.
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
            .expect("a Move has targets");
        assert_eq!(paths, vec![dest_of(1)]);
    }

    /// #2502: The Redo is symmetric. Even on success, an item that was skipped stays in the Redo,
    /// and only the items that were carried go to the Undo.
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

    /// #2502: A return transfer that skipped every item has moved nothing even if it returns
    /// success. The record stays in the Undo (moving it to the Redo would make the next `Y` fail on
    /// the real entities remaining at the destination and be discarded).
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

    /// #2502 / #2527: When it succeeded but the results match none of the items of the record
    /// (neither the item itself nor anything under it), the whole record is moved, as before.
    /// Returning `Unchanged` would leave the record that has finished carrying in the Redo.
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
        // On failure no item matched, i.e. nothing was carried, so it stays in the original stack.
        assert!(matches!(
            split_history_outcome(&entry, false, false, Some(&info)),
            HistoryOutcome::Unchanged
        ));
    }

    /// #2502 / #2527: The shape of a Redo in unattended mode that descended into the same-name
    /// folder at the destination (item 0) and carried its children. The left side of the results
    /// is the path of a child and does not match the items of the record. Moving the whole record
    /// would put the destination of the record (the user's existing folder) in the Undo, so it is
    /// expanded into the children that were carried and goes to the Undo, and the items that were
    /// not descended into (items 1 and 2, which do not appear in the results here) stay in the
    /// Redo.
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

    /// #2502: A **success** where the source remained (it was converted and written out, for
    /// example) moves the whole record, as before. Passing even a success to `split_move` would
    /// return `Unchanged` without splitting because the source remains, and the Undo that
    /// succeeded would remain on the Undo stack.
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

    /// #2496: When a revert lands under another name (the OS's [Keep both]), the source of the
    /// Redo is re-pointed to that landing. With the old source, the next `Y` would move **the
    /// same-name item the user made**. The record tells where the real entity is — the Redo goes
    /// exactly to the destination of the record (the forward placements are re-keyed to the key of
    /// the landing), and the next revert arrives exactly at the landing (the restore-destination
    /// name becomes the name of the landing). The notes of the access rights are re-pointed to the
    /// landing as well (the write-back matches by the landing path). This holds for both success
    /// and partial failure.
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
            let redo = s.redo_stack.last().expect("pushed to the Redo");
            let OperationRecord::Move {
                items,
                placements,
                undo_placements,
                acl_snapshots,
                ..
            } = &redo.record
            else {
                panic!("a Move should be returned");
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
                "the next revert again aims at the original name"
            );
            assert!(acl_snapshots.iter().any(|s| s.path == landed));
            assert!(acl_snapshots.iter().all(|s| s.path != src_of(0)));
            // An item whose landing is as recorded is left alone.
            if success {
                assert_eq!(items[1], (src_of(1), dest_of(1)));
                assert_eq!(
                    placements.dest_names.get(&src_of(2)).map(String::as_str),
                    Some("n3.txt")
                );
            }
        }
    }

    /// #2496: When a Redo lands under another name, the destination on the Undo side is re-pointed
    /// to that landing. The restore-destination placements (destination key) are re-keyed as well,
    /// so the revert goes exactly to the source of the record and the next Redo arrives exactly at
    /// the landing.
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
        } = &s.undo_stack.last().expect("pushed to the Undo").record
        else {
            panic!("a Move should be returned");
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
            "the next Redo again aims at the original name"
        );
        // When an item that has a restore-destination hierarchy lands under another name, the
        // whole hierarchy is re-keyed to the key of the landing.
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
        } = &s.undo_stack.last().expect("pushed to the Undo").record
        else {
            panic!("a Move should be returned");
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

    /// #2496: Even if the landing of one item (`a (2).txt`) equals the source of another item of
    /// the same record, the placements do not get swapped between the items (re-keying one item at
    /// a time would let a later removal take the value inserted earlier).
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
            panic!("a Move should be returned");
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

    /// #2496 (PR#2501 review P2): A landing on the cloud side only changes the ID, and the last
    /// segment of the path is not a name. Even if the ID changes in a Redo or a revert, the ID is
    /// not put into the placements as a name (if it were, `copy_one_item` would prefer it over the
    /// real name, and the name of the file that came back would turn into the ID). The name on the
    /// local side is put in as the real name, as before.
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
            _ => panic!("a Move should be returned"),
        };

        // A Redo of a move from local to Drive. The ID of the destination changes.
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
            "the ID became a name: {forward:?}"
        );
        assert_eq!(
            back.get(&p("gdrive://new_id")).map(String::as_str),
            Some("a.txt")
        );

        // A revert of a move from Drive to local. The ID of the source changes.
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
            "the ID became a name: {back:?}"
        );
        assert_eq!(
            forward.get(&p("gdrive://new_id")).map(String::as_str),
            Some("a.txt")
        );
    }

    /// #2496 / #2495: A forward move and copy put the per-item spans of tag changes in the record
    /// (the material for splitting the tags together with the items on a partial failure).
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

    // ─── #2495 Partial failure of the Undo of a copy ─────────────────────────

    /// A copy record of three items (`C:\src\a{n}.txt -> C:\dst\a{n}.txt`). It carries the forward
    /// placements (source key: hierarchy for item 0, a name for item 2).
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

    /// The results of the Undo of a copy (sending the destinations to the Recycle Bin). `trashed`
    /// holds the 0-based numbers of the items that could be sent.
    fn copy_undo_progress(trashed: &[usize]) -> TransferUndoInfo {
        let mut info = renamed_info(0, false);
        info.deleted_paths = trashed.iter().map(|&i| dest_of(i)).collect();
        info
    }

    fn copy_items(entry: &HistoryEntry) -> Vec<(PathBuf, PathBuf)> {
        match &entry.record {
            OperationRecord::Copy { items, .. } => items.clone(),
            _ => panic!("a Copy should be returned"),
        }
    }

    fn tag_copied(i: u32) -> TagKeyChange {
        TagKeyChange::Copied {
            to: format!("n{i}"),
            tags: Vec::new(),
        }
    }

    /// #2495: If the Undo of a copy partially fails, only the destinations that could be sent to
    /// the Recycle Bin (items 0 and 2) go to the Redo, and the destination that remained (item 1)
    /// stays in the Undo. Putting the whole record back into the Undo would make the
    /// pre-submission check of the next `Z` fail on the destinations already sent and the whole
    /// record would be discarded, so the rest could never be undone and the ones that were sent
    /// could not be redone either.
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

    /// #2495: After the split, the next `Z` checks only the destinations of the rest, and `Y`
    /// carries again only the sources of the items that were sent.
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
            .expect("a Copy has targets");
        assert_eq!(undo_paths, vec![dest_of(1)]);
        let (_, redo_paths) = target_paths(&s.redo_stack[0].record, HistoryDirection::Redo)
            .expect("a Copy has targets");
        assert_eq!(redo_paths, vec![src_of(0), src_of(2)]);
    }

    /// #2495: The forward placements and the tag mappings move with the items. Without spans, it
    /// cannot be decided which mappings belong to the items that were sent, so all of them go to
    /// the side that remains.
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
            panic!("a Partial should be returned");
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
            _ => panic!("a Copy should be returned"),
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
            panic!("a Partial should be returned");
        };
        assert!(done.tag_changes.is_empty());
        assert_eq!(rest.tag_changes, vec![tag_copied(1), tag_copied(2)]);
    }

    /// #2495: If nothing could be sent, the record goes back to the Undo side as it is, and if
    /// every item was sent, the whole record goes to the Redo side.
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

    // ─── #2513 Partial failure of the Redo of a copy ─────────────────────────

    /// The results of the Redo of a copy. `redone` holds the 0-based numbers of the items that
    /// could be recreated. The left side of the results comes back as the source that was handed
    /// to the Redo.
    fn copy_redo_progress(redone: &[usize]) -> TransferUndoInfo {
        let mut info = renamed_info(0, false);
        info.items = redone.iter().map(|&i| (src_of(i), dest_of(i))).collect();
        info
    }

    /// #2513: If the Redo of a copy partially fails, only the destinations that could be
    /// recreated (items 0 and 2) go to the Undo, and the item that could not be created (item 1)
    /// stays in the Redo. Putting the whole record back into the Redo would leave the recreated
    /// destinations in no record, so they could not be undone, and the next `Y` would collide with
    /// those destinations.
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

    /// #2513: After the split, the next `Z` checks only the destinations that were recreated, and
    /// `Y` carries again only the sources of the rest.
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
            .expect("a Copy has targets");
        assert_eq!(undo_paths, vec![dest_of(0), dest_of(2)]);
        let (_, redo_paths) = target_paths(&s.redo_stack[0].record, HistoryDirection::Redo)
            .expect("a Copy has targets");
        assert_eq!(redo_paths, vec![src_of(1)]);
    }

    /// #2513: In the split of a Redo too, the forward placements and the tag mappings move with
    /// the items.
    #[test]
    fn partial_copy_redo_carries_placements_and_tags_with_items() {
        let entry = copy3(
            vec![tag_copied(1), tag_copied(2), tag_copied(3), tag_copied(4)],
            Some(vec![1, 1, 2]),
        );
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, false, false, Some(&copy_redo_progress(&[1])))
        else {
            panic!("a Partial should be returned");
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
            _ => panic!("a Copy should be returned"),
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

    /// #2513 / #2514: An item that landed under another name (`a2 (2).txt`) in a partially failed
    /// Redo is also done, and the destination of the record pushed to the Undo is rebuilt to the
    /// landing. With the recorded destination `a2.txt` (the user's file that it collided with),
    /// the next `Z` would send it to the Recycle Bin. A difference in letter case alone is
    /// regarded as the same landing and is not rewritten.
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

    /// #2513: If nothing could be recreated, the record goes back to the Redo side as it is, and
    /// if every item was recreated, the whole record goes to the Undo side. The same holds on
    /// success (#2514).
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

    // ─── #2514 [Skip] and landing under another name in the Redo of a copy ───

    /// #2514: An item (item 1) that was [Skip]ped at the overwrite confirmation does not appear in
    /// the results even if the Redo returns success. Only the destinations that could be recreated
    /// (items 0 and 2) go to the Undo, and the skipped item stays in the Redo. Moving the whole
    /// record to the Undo would let the next `Z` send the destination of item 1 — the user's
    /// same-name file that caused the skip — to the Recycle Bin.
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
            .expect("a Copy has targets");
        assert_eq!(undo_paths, vec![dest_of(0), dest_of(2)]);
        assert_eq!(copy_items(&s.redo_stack[0]), vec![(src_of(1), dest_of(1))]);
    }

    /// #2514 / #2521: A Redo in unattended mode descended into the colliding folder (item 0) and
    /// carried its children, and in the same job skipped the top-level file (item 1). The record
    /// is split even on a success whose results are finer than the items of the record — moving
    /// the whole record to the Undo would let the next `Z` send the destination of item 1 (the
    /// user's same-name file) to the Recycle Bin (self-review medium). The folder that was
    /// descended into is not counted as done and is expanded into the children that were carried —
    /// putting the destination of the record (the user's existing folder) in the Undo would let
    /// the next `Z` send the user's contents to the Recycle Bin along with it (PR#2520 review P1).
    /// The same holds on success and on failure.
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
                .expect("a Copy has targets");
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

    /// The results of carrying what is under a folder that was descended into (`C:\src\a1.txt` to
    /// `C:\dst\a1.txt`). `children` are paths relative to the folder.
    fn copy_redo_descended_progress(children: &[&str]) -> TransferUndoInfo {
        let mut info = copy_redo_progress(&[1, 2]);
        info.items.extend(
            children
                .iter()
                .map(|c| (src_of(0).join(c), dest_of(0).join(c))),
        );
        info
    }

    /// #2521: The folder that was descended into (item 0) is expanded into the children that were
    /// carried (`x.txt` and `sub\y.txt`) and pushed to the Undo. The target of the next `Z` is the
    /// children only; the user's existing folder (`C:\dst\a1.txt`) itself is not included. The
    /// other items (items 1 and 2) are as recorded.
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
            .expect("a Copy has targets");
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

    /// #2521: The next `Y` of an expanded child carries it to the same place at the destination
    /// (`C:\dst\s1\a1.txt\sub\y.txt`). The placement is the placement of the folder (`s1`) + the
    /// name of the folder's destination + the intermediate segments on the source side. Without a
    /// placement it would land flat at `C:\dst\y.txt`. The placements of the other items remain as
    /// recorded.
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
            panic!("a Copy should be returned");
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

    /// #2521: If every item is done and some of them are expansions of folders that were descended
    /// into, nothing is left in the Redo. Pushing an empty record would make the next `Y` consume
    /// one step without carrying anything.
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

    /// #2521: An item (item 0) for which the folder merge (or [Replace]) was approved at the OS
    /// confirmation cannot be told apart from done, because its results are `(source, destination
    /// of the record)`, but it landed on an existing entity (`overwritten`), so it is not put in
    /// the Undo — the destination of the record is the user's existing folder, and the next `Z`
    /// would send it to the Recycle Bin with its contents. It is not left in the Redo either — the
    /// next `Y` would redo the same merge or overwrite (the forward merge cannot be undone
    /// either). The item that could not be created (item 1) stays in the Redo. The same holds on
    /// success and on failure.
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
                .expect("a Copy has targets");
            assert_eq!(undo_paths, vec![dest_of(2)], "success={success}");
            assert_eq!(
                copy_items(&s.redo_stack[0]),
                vec![(src_of(1), dest_of(1))],
                "success={success}"
            );
        }
    }

    /// #2521: A Redo in which every item landed on an existing entity (merge or overwrite) pushes
    /// an `Opaque` to the Undo as a change that cannot be undone, and leaves nothing in the Redo.
    /// If nothing were pushed, the `Z` right after would undo an unrelated earlier operation, and
    /// if it were left in the Redo, the next `Y` would redo the same overwrite (self-review
    /// medium).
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

    /// #2521: If a child descended into with [Keep both] in unattended mode collides and lands
    /// under another name (`x (2).txt`), the target of the next `Z` is that landing, not the
    /// planned `x.txt` (the user's existing file). The name for the next `Y` is aligned to the
    /// landing as well, and the tag mappings are re-keyed to the landing. This pins that the
    /// expanded children go through the later rebuild (`rebuild_copy_landings`).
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
            target_paths(&done.record, HistoryDirection::Undo).expect("a Copy has targets");
        assert_eq!(undo_paths, vec![landed.clone(), dest_of(1), dest_of(2)]);
        let OperationRecord::Copy { placements, .. } = &done.record else {
            panic!("a Copy should be returned");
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

    /// #2521: Of the tag mappings of an expanded item, only those under the children that were
    /// carried are pushed to the Undo, with a span per child. The mappings to the folder that was
    /// descended into (the user's existing folder) and to the skipped child (`y.txt`, the user's
    /// existing file) are dropped — applying them would tag the user's own items.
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

    /// #2514: Even on a success split by [Skip], the tag mappings of the done side only are
    /// re-pointed to the landing and applied, and pushed to the Undo with their spans kept. The
    /// mappings of the skipped item stay on the Redo side (they are not applied to the user's
    /// file).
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

    /// #2514: When a Redo lands under another name (`a2 (2).txt`), the target of the next Undo
    /// becomes the path of the landing, and the name in the forward placements is aligned to the
    /// landing as well (the next `Y` does not aim at `a2.txt` again and collide with the user's
    /// file). The placements of the other items are left as they are.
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
            .expect("a Copy has targets");
        assert_eq!(
            undo_paths,
            vec![dest_of(0), PathBuf::from("C:\\dst\\a2 (2).txt"), dest_of(2)]
        );
        let OperationRecord::Copy { placements, .. } = &s.undo_stack[0].record else {
            panic!("a Copy should be returned");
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

    /// #2514: When a Redo lands under another name, the copied tags are applied to the key of the
    /// landing, and the change pushed to the Undo is made the same. Applying them to `a2.txt` as
    /// recorded would attach the copied tags to the user's same-name file.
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
            s.undo_stack.last().expect("pushed to the Undo").tag_changes,
            expected
        );
    }

    // ─── #2781 Redo of a folder copied to MEGA and the tags under it ─────────

    fn dl(src: &str, dest: &str) -> crate::application::job_manager::DescendantLanding {
        crate::application::job_manager::DescendantLanding {
            whole: false,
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
            _ => panic!("a Copy should be returned"),
        }
    }

    /// Gives the record of `copy3` the landings of what is under it.
    fn with_descendant_landings(
        mut entry: HistoryEntry,
        landings: HashMap<PathBuf, Vec<crate::application::job_manager::DescendantLanding>>,
    ) -> HistoryEntry {
        match &mut entry.record {
            OperationRecord::Copy {
                descendant_landings,
                ..
            } => *descendant_landings = landings,
            _ => panic!("a Copy should be returned"),
        }
        entry
    }

    /// The forward record of `Sub` copied to MEGA (top `OLDTOP01`, child `OLDFIL01`).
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
                dest_fs: Arc::new(
                    MockFileSystem::new(Vec::new()).with_flat_id_children("/DIRA0001", vec![]),
                ),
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

    /// #2781: The Redo of a folder copied to MEGA recreates it, so the handle changes. The top is
    /// re-keyed to the key of the new handle from the landing in the results, and what is under it
    /// from the pair of the previous landing noted by the record and the current landing.
    /// Fails when: the `descendant_landings` of the record is not read (what is under it remains
    /// as debris under the old key, or the top's prefix replacement yields the non-existent
    /// `…/NEWTOP01/OLDFIL01`).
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

    /// #2781: On the completion of a Redo, the landings under the record are rebuilt to the
    /// current landings.
    /// Fails when: the rebuild is forgotten (the second Redo tries to re-key from the old
    /// landing).
    #[test]
    fn copy_redo_rebuilds_descendant_landings() {
        let entry = mega_copy_entry();
        let info = mega_copy_redo_info();
        let rebuilt = rebuild_copy_landings(entry.record.clone(), &info);
        let rebuilt = HistoryEntry::from(rebuilt);
        assert_eq!(
            descendant_landings_of(&rebuilt),
            info.descendant_items,
            "the landings under the record become the current landings"
        );
        // #3451: so do the renamed children of a path-based end.
        let mut renamed = mega_copy_redo_info();
        renamed.renamed_below = std::mem::take(&mut renamed.descendant_items);
        let rebuilt = rebuild_copy_landings(entry.record.clone(), &renamed);
        assert_eq!(
            descendant_landings_of(&HistoryEntry::from(rebuilt)),
            renamed.renamed_below
        );
        // The entries of items that do not appear in the results remain as they are.
        let untouched = rebuild_copy_landings(entry.record.clone(), &renamed_info(0, true));
        assert_eq!(
            descendant_landings_of(&HistoryEntry::from(untouched)),
            descendant_landings_of(&entry)
        );
    }

    /// Runs the Redo of `entry` with the results `info`: what is applied to the tag store, and the
    /// entry put on the Undo, which the next Redo starts from.
    fn redone(entry: HistoryEntry, info: TransferUndoInfo) -> (Vec<String>, HistoryEntry) {
        let applied = history_applied_tag_changes(&entry, false, true, Some(&info))
            .into_iter()
            .map(|c| match c {
                TagKeyChange::Copied { to, .. } => to,
                other => panic!("a copy: {other:?}"),
            })
            .collect();
        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
        (applied, s.undo_stack.pop().expect("put on the Undo"))
    }

    /// `mega_copy_entry` with a tagged file in an untagged subfolder too.
    fn mega_copy_entry_with_a_subfolder() -> HistoryEntry {
        let mut entry = mega_copy_entry();
        let OperationRecord::Copy {
            descendant_landings,
            ..
        } = &mut entry.record
        else {
            panic!("a copy");
        };
        descendant_landings
            .get_mut(Path::new("C:\\src\\Sub"))
            .expect("the pairs")
            .extend([
                dl("C:\\src\\Sub\\In", "/DIRA0001/OLDTOP01/OLDDIR01"),
                dl(
                    "C:\\src\\Sub\\In\\b.txt",
                    "/DIRA0001/OLDTOP01/OLDDIR01/OLDFIL02",
                ),
            ]);
        entry.tag_changes.push(TagKeyChange::Copied {
            to: mega_url("/DIRA0001/OLDTOP01/OLDDIR01/OLDFIL02"),
            tags: Vec::new(),
        });
        entry.tag_spans = Some(vec![3]);
        entry
    }

    fn mega_url(path: &str) -> String {
        crate::domain::virtual_path::VirtualPath::from_string(&format!(
            "mega://me@example.com{path}"
        ))
        .to_canonical_url()
    }

    /// The results of a Redo of `mega_copy_entry_with_a_subfolder`, with the arrivals below the item.
    fn mega_redo_info(top: &str, arrived: &[(&str, &str)]) -> TransferUndoInfo {
        let sub = PathBuf::from("C:\\src\\Sub");
        let mut info = renamed_info(0, true);
        info.items = vec![(sub.clone(), PathBuf::from(top))];
        info.item_src_fs = vec![crate::application::job_manager::SourceFs(local_fs())];
        if !arrived.is_empty() {
            let pairs = arrived
                .iter()
                .map(|(src, dest)| dl(&sub.join(src).to_string_lossy(), dest));
            info.descendant_items = HashMap::from([(sub.clone(), pairs.collect())]);
        }
        info
    }

    /// #3468: a file that did not arrive in the Redo of a copy to MEGA gets no tag, although nothing says
    /// that it is gone (the job asks nothing there, or got no answer); also when the spans are lost. What
    /// arrived does. Fails when: a change is kept that no noted arrival stands for.
    #[test]
    fn a_copy_redo_into_mega_tags_only_what_is_noted_as_arrived() {
        let entry = mega_copy_entry_with_a_subfolder();
        assert_eq!(redo_probe_sources(&entry), vec![]);
        let mut no_spans = entry.clone();
        no_spans.tag_spans = None;
        for entry in [entry, no_spans] {
            let top = "/DIRA0001/NEWTOP01";
            let info = mega_redo_info(top, &[]);
            assert_eq!(redone(entry.clone(), info).0, [mega_url(top)]);
            let sub = "/DIRA0001/NEWTOP01/NEWDIR01";
            let file = "/DIRA0001/NEWTOP01/NEWDIR01/NEWFIL02";
            let info = mega_redo_info(top, &[("In", sub), ("In\\b.txt", file)]);
            assert_eq!(redone(entry, info).0, [mega_url(top), mega_url(file)]);
        }
    }

    /// #3468: the files stay away for several Redos of a copy to MEGA, each of which gives new handles, and
    /// then come back: their tags follow then, and not before. Fails when: the kept pair stays at the old
    /// handles, or goes another way than the key in the record.
    #[test]
    fn a_copy_redo_into_mega_tags_a_file_that_came_back_after_several_redos() {
        let back = [
            ("a.txt", "/DIRA0001/NEWTOP09/NEWFIL01"),
            ("In", "/DIRA0001/NEWTOP09/NEWDIR09"),
            ("In\\b.txt", "/DIRA0001/NEWTOP09/NEWDIR09/NEWFIL02"),
        ];
        for away in 1..=3 {
            let mut entry = mega_copy_entry_with_a_subfolder();
            for n in 1..=away {
                let top = format!("/DIRA0001/NEWTOP0{n}");
                // The subfolder arrives in one run and is gone in the next.
                let sub = format!("{top}/NEWDIR0{n}");
                let arrived: &[_] = if n % 2 == 1 {
                    &[("In", sub.as_str())]
                } else {
                    &[]
                };
                let (applied, next) = redone(entry, mega_redo_info(&top, arrived));
                assert_eq!(applied, [mega_url(&top)], "{n} of {away}");
                entry = next;
            }
            let (applied, _) = redone(entry, mega_redo_info("/DIRA0001/NEWTOP09", &back));
            let want = [
                mega_url("/DIRA0001/NEWTOP09"),
                mega_url(back[0].1),
                mega_url(back[2].1),
            ];
            assert_eq!(applied, want, "back after {away}");
        }
    }

    /// #3468: out of a source whose keys go by ID (Google Drive, MEGA), every arrival is noted too. A file
    /// that did not arrive, with no answer whether it is gone, keeps its pair, so that the next Redo asks
    /// about it again, and gets its tag when it is back, also in another folder; the item lands at another
    /// name each time. Fails when: only the destination decides whether the pair is kept, the pair stays
    /// below the old folder, or a landing in another folder is not followed.
    #[test]
    fn a_copy_redo_from_ids_keeps_asking_about_a_file_that_did_not_arrive() {
        let folder = PathBuf::from("/IDFOLDER");
        let key = |p: &str| path_key(Path::new(p));
        let mut entry = mega_copy_entry();
        let OperationRecord::Copy {
            src_fs,
            dest_fs,
            dest_dir,
            items,
            descendant_landings,
            ..
        } = &mut entry.record
        else {
            panic!("a copy");
        };
        std::mem::swap(src_fs, dest_fs);
        *dest_dir = PathBuf::from("D:\\dst");
        items[0] = (folder.clone(), PathBuf::from("D:\\dst\\Sub"));
        *descendant_landings =
            HashMap::from([(folder.clone(), vec![dl("/IDFILEA", "D:\\dst\\Sub\\a.txt")])]);
        entry.tag_changes = ["D:\\dst\\Sub", "D:\\dst\\Sub\\a.txt"]
            .map(|p| copied_at(Path::new(p)))
            .to_vec();
        let result = |top: &str| {
            let mut info = renamed_info(0, true);
            info.items = vec![(folder.clone(), PathBuf::from(top))];
            info.item_src_fs = vec![crate::application::job_manager::SourceFs(local_fs())];
            info
        };
        let probe = SourceProbe {
            item: folder.clone(),
            path: PathBuf::from("/IDFILEA"),
        };
        // No answer, then certainly gone, then back.
        let (_, entry) = redone(entry, result("D:\\dst\\Sub (2)"));
        assert_eq!(redo_probe_sources(&entry), std::slice::from_ref(&probe));
        let top = "D:\\dst\\Sub (3)";
        let info = with_gone(result(top), &[(probe.path.clone(), false)]);
        let (applied, entry) = redone(entry, info);
        assert_eq!(applied, [key(top)]);
        assert_eq!(redo_probe_sources(&entry), [probe]);
        let top = "D:\\dst\\Sub (4)";
        let file = "D:\\dst\\Sub (4)\\a.txt";
        let back = |top: &str, file: &str| {
            let mut info = result(top);
            info.descendant_items = HashMap::from([(folder.clone(), vec![dl("/IDFILEA", file)])]);
            info
        };
        let (applied, _) = redone(entry.clone(), back(top, file));
        assert_eq!(applied, [key(top), key(file)]);
        // It came back in another folder, and a later Redo finds it there again (PR #3478 review).
        for top in ["D:\\dst\\Sub (3)", "D:\\dst\\Sub (4)"] {
            let file = format!("{top}\\B\\a.txt");
            let (applied, next) = redone(entry.clone(), back(top, &file));
            assert_eq!(applied, [key(top), key(&file)]);
            assert_eq!(next.tag_changes.len(), 2);
            let top = "D:\\dst\\Sub (5)";
            let file = format!("{top}\\C\\a.txt");
            assert_eq!(redone(next, back(top, &file)).0, [key(top), key(&file)]);
        }
        // The folder changes in case only, and then the file is in another one.
        let mut entry = entry;
        for folder in ["A", "a", "B", "b"] {
            let file = format!("{top}\\{folder}\\a.txt");
            let (applied, next) = redone(entry, back(top, &file));
            assert_eq!(applied, [key(top), key(&file)]);
            entry = next;
        }
    }

    /// #3468: between path-based ends, `a.txt` was kept as `a~1.txt` beside `A.txt`. It is gone for one or
    /// more Redos and then comes back, with the folder at the same name or at another one, also in a folder
    /// that was renamed itself. Its tag is on it then, and nowhere before. Fails when: the pair stays below
    /// the old folder, or the gone file is taken to have landed under its own name.
    #[test]
    fn a_copy_redo_tags_a_renamed_file_that_came_back() {
        let key = |p: &str| path_key(Path::new(p));
        for (tops, away) in [
            (["D:\\dst\\Sub"; 3], 1),
            (["D:\\dst\\Sub"; 3], 2),
            (["D:\\dst\\Sub (2)"; 3], 1),
            (["D:\\dst\\Sub (2)", "D:\\dst\\Sub", "D:\\dst\\Sub (3)"], 2),
        ] {
            let pairs = |top: &str| {
                vec![
                    dl("C:\\src\\Sub\\a.txt", &format!("{top}\\a~1.txt")),
                    dl("C:\\src\\Sub\\box", &format!("{top}\\box~1")),
                    dl("C:\\src\\Sub\\box\\x.txt", &format!("{top}\\box~1\\x.txt")),
                ]
            };
            let sub = PathBuf::from("C:\\src\\Sub");
            let mut entry = mega_copy_entry();
            let OperationRecord::Copy {
                dest_fs,
                dest_dir,
                items,
                descendant_landings,
                ..
            } = &mut entry.record
            else {
                panic!("a copy");
            };
            *dest_fs = local_fs();
            *dest_dir = PathBuf::from("D:\\dst");
            items[0].1 = PathBuf::from("D:\\dst\\Sub");
            *descendant_landings = HashMap::from([(sub.clone(), pairs("D:\\dst\\Sub"))]);
            entry.tag_changes = ["", "\\A.txt", "\\a~1.txt", "\\box~1\\x.txt"]
                .map(|below| copied_at(Path::new(&format!("D:\\dst\\Sub{below}"))))
                .to_vec();
            entry.tag_spans = Some(vec![4]);
            let probed = |entry: &HistoryEntry| -> Vec<PathBuf> {
                let probes = redo_probe_sources(entry);
                probes.into_iter().map(|p| p.path).collect()
            };
            let asked = ["A.txt", "a.txt", "box\\x.txt"].map(|name| sub.join(name));
            let result = |top: &str| {
                let mut info = renamed_info(0, true);
                info.items = vec![(sub.clone(), PathBuf::from(top))];
                info.item_src_fs = vec![crate::application::job_manager::SourceFs(local_fs())];
                info
            };
            for top in &tops[..away] {
                assert_eq!(probed(&entry), asked, "{tops:?}");
                let gone = [(asked[1].clone(), true), (asked[2].clone(), true)];
                let (applied, next) = redone(entry, with_gone(result(top), &gone));
                assert_eq!(
                    applied,
                    [key(top), key(&format!("{top}\\A.txt"))],
                    "{tops:?}"
                );
                entry = next;
            }
            assert_eq!(probed(&entry), asked, "{tops:?}");
            let top = tops[away];
            let mut info = result(top);
            info.renamed_below = HashMap::from([(sub.clone(), pairs(top))]);
            let want = ["", "\\A.txt", "\\a~1.txt", "\\box~1\\x.txt"]
                .map(|below| key(&format!("{top}{below}")));
            assert_eq!(redone(entry, info).0, want, "{tops:?} {away}");
        }
    }

    /// #3451: a copy kept `A.txt` as `A~1.txt` beside `a.txt`. After the Undo, `a.txt` is gone from
    /// the source, so the Redo writes `A.txt` under its own name; or the other way round, a first copy
    /// with no rename and a Redo that renames `a.txt` to `a~1.txt`. Only one run has a pair, and the tag
    /// goes to where the file is, both in what is applied and in the record pushed to the Undo, whose
    /// pairs are those of this run. A file new at the source whose name differs only in case from the
    /// tagged one does not take its tag when it is the one renamed. Fails when: a child is matched only
    /// when both runs have a pair, or a guessed earlier landing is matched with case folded.
    #[test]
    fn copy_redo_follows_a_child_that_only_one_run_renamed() {
        let p = |s: &str| PathBuf::from(s);
        let copied = |at: &str| TagKeyChange::Copied {
            to: path_key(Path::new(at)),
            tags: Vec::new(),
        };
        let pair = |from: &str, to: &str| crate::application::job_manager::DescendantLanding {
            whole: false,
            src: p(from),
            dest: p(to),
            rel_dir: vec!["F".to_string()],
        };
        let entry = |pairs: Vec<_>, at: &str| HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Copy {
                src_fs: local_fs(),
                dest_fs: local_fs(),
                dest_dir: p("C:\\dst"),
                items: vec![(p("C:\\src\\F"), p("C:\\dst\\F"))],
                placements: ItemPlacements::default(),
                descendant_landings: if pairs.is_empty() {
                    HashMap::new()
                } else {
                    HashMap::from([(p("C:\\src\\F"), pairs)])
                },
                src_names: Default::default(),
            },
            tag_changes: vec![copied(at)],
            tag_spans: Some(vec![1]),
        };
        let redone = |pairs: Vec<_>| {
            let mut info = renamed_info(0, true);
            info.items = vec![(p("C:\\src\\F"), p("C:\\dst\\F"))];
            info.item_src_fs = vec![crate::application::job_manager::SourceFs(local_fs())];
            if !pairs.is_empty() {
                info.renamed_below = HashMap::from([(p("C:\\src\\F"), pairs)]);
            }
            info
        };
        let cases = [
            (
                entry(
                    vec![pair("C:\\src\\F\\A.txt", "C:\\dst\\F\\A~1.txt")],
                    "C:\\dst\\F\\A~1.txt",
                ),
                redone(Vec::new()),
                "C:\\dst\\F\\A.txt",
            ),
            (
                entry(Vec::new(), "C:\\dst\\F\\a.txt"),
                redone(vec![pair("C:\\src\\F\\a.txt", "C:\\dst\\F\\a~1.txt")]),
                "C:\\dst\\F\\a~1.txt",
            ),
            // An untagged `A.txt` new at the source is the one renamed; the tagged `a.txt` keeps
            // its name, and its tag stays there (PR#3456 review).
            (
                entry(Vec::new(), "C:\\dst\\F\\a.txt"),
                redone(vec![pair("C:\\src\\F\\A.txt", "C:\\dst\\F\\A~1.txt")]),
                "C:\\dst\\F\\a.txt",
            ),
        ];
        for (entry, info, want) in cases {
            assert_eq!(
                history_tag_changes(&entry, false, Some(&info)),
                vec![copied(want)],
                "{want}"
            );
            let mut s = UndoState::default();
            complete_history(
                &mut s,
                JobHistoryContext::Redo(entry),
                true,
                Some(info.clone()),
            );
            let undo = s.undo_stack.last().expect("pushed to the Undo");
            assert_eq!(undo.tag_changes, vec![copied(want)], "{want}");
            assert_eq!(descendant_landings_of(undo), info.renamed_below, "{want}");
        }
    }

    /// #2781: In a partial split, the landings under an item follow their own item's side (in both
    /// the split of an Undo and the split of a Redo).
    /// Fails when: the split drops `descendant_landings`, or gives both sides the same ones.
    #[test]
    fn split_copy_partitions_descendant_landings() {
        let landings = HashMap::from([
            (src_of(0), vec![dl("C:\\src\\a1\\x", "/P/X0")]),
            (src_of(1), vec![dl("C:\\src\\a2\\x", "/P/X1")]),
        ]);
        let only = |i: usize| HashMap::from([(src_of(i), landings[&src_of(i)].clone())]);
        let entry = with_descendant_landings(copy3(Vec::new(), None), landings.clone());

        // Undo: only item 0 could be sent to the Recycle Bin.
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, false, Some(&copy_undo_progress(&[0])))
        else {
            panic!("a Partial should be returned");
        };
        assert_eq!(descendant_landings_of(&done), only(0));
        assert_eq!(
            descendant_landings_of(&rest),
            HashMap::from([(src_of(1), landings[&src_of(1)].clone())])
        );

        // Redo: only item 1 could be recreated.
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, false, false, Some(&copy_redo_progress(&[1])))
        else {
            panic!("a Partial should be returned");
        };
        assert_eq!(descendant_landings_of(&done), only(1));
        assert_eq!(descendant_landings_of(&rest), only(0));
    }

    // ─── #2784 Tags of a source folder removed by the cleanup of a move ──────

    /// The change that drops the assignment of the folder `C:\src\Sub` removed by the forward
    /// cleanup (#2029).
    fn forgotten_folder(tags: Vec<crate::domain::tag::TagId>) -> TagKeyChange {
        TagKeyChange::Forgotten {
            key: path_key(Path::new("C:\\src\\Sub")),
            tags,
        }
    }

    /// #2784: The Redo of a move does not drop the assignment of the source folder that was
    /// removed (the folder recreated by the revert remains after the Redo). The count and order
    /// are kept, and the change is replaced with one whose assignment is empty. This applies to
    /// both the change to apply and the change to re-push to the Undo.
    ///
    /// Fails when: the Redo applies `Forgotten` as it is (the tags of a folder that exists are
    /// lost), or removes it so that the count no longer matches the spans `tag_spans`.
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
        let pushed = s.undo_stack.last().expect("pushed to the Undo");
        assert_eq!(pushed.tag_changes, expected);
        assert_eq!(pushed.tag_spans, Some(vec![2, 1, 1]));
    }

    /// #2784: The revert of a move cancels out the assignment of the removed folder as recorded
    /// (it becomes `Copied` on `revert`, and the tags return to the recreated folder).
    ///
    /// Fails when: the revert also empties the assignment (the tags of the folder do not come
    /// back).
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

    /// #2784 (PR#2793 review P2): A folder removed from a source on an ID-based file system such
    /// as Box gets a new ID when the return transfer of the Undo recreates it. The restore
    /// destination of the dropped tags (`Forgotten::key`) is re-pointed to where the return
    /// transfer recreated it under `src_parent` with the same hierarchy (`ensured_dirs`). A
    /// removed folder on a path-based file system, and a folder whose recreated location is not
    /// known, are as recorded.
    ///
    /// Fails when: the tags go back to the key of the old ID (the recreated folder stays untagged
    /// and the old key comes back to life as debris), or the Redo re-points them too.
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
            // The shape where the recreated ID comes back bare (the same as the second and later
            // reverts of #2508).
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
        // If the recreated location is not in the results, it is as recorded.
        info.ensured_dirs.clear();
        assert_eq!(
            history_tag_changes(&entry, true, Some(&info)),
            entry.tag_changes
        );
    }

    // ─── #2499 Tags when the Undo / Redo of a move lands under another name ──

    fn path_key(p: &Path) -> String {
        crate::domain::virtual_path::VirtualPath::Physical(p.to_path_buf()).to_canonical_url()
    }

    /// The re-keying of item `i` (`src -> dest`).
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

    /// #2499: When a revert lands on `a1 (2).txt`, both the re-keying to apply and the re-keying
    /// to re-push are pointed at the landing. Applying it to `a1.txt` as recorded would tag the
    /// same-name `a1.txt` that the user made at the restore destination, and the tags would come
    /// off the real entity that came back. Items whose landing is as planned (items 1 and 2) are
    /// left as they are.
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
            s.redo_stack.last().expect("pushed to the Redo").tag_changes,
            expected,
            "the re-keying to re-push also points at the landing (the next Redo carries from it)"
        );
    }

    /// #2508: The Undo of an item moved from Google Drive to local recreates it in the cloud in
    /// the return transfer, so the ID changes (the landing in the results is the new bare ID).
    /// Both the re-keying to apply and the re-keying to re-push are pointed at the key of the new
    /// ID — putting them back on the key of the old ID as recorded would leave the real entity
    /// that came back untagged and the old key as debris.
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
        let redo = s.redo_stack.last().expect("pushed to the Redo");
        assert_eq!(
            redo.tag_changes, expected,
            "the re-keying to re-push also uses the new ID (the next Redo removes it from the key of the new ID)"
        );
        assert_eq!(
            move_items(redo),
            vec![(PathBuf::from("new_a"), landed)],
            "premise: the record is also rebuilt to the new ID (the planned landing of the next revert is the bare ID)"
        );
    }

    /// #2531: The Undo of a folder moved from Google Drive to local also recreates what is under
    /// it, so the IDs of the children change too. The re-keying of a child is not under the top,
    /// so it is pointed at the key of the new ID from the landings under it that the job noted
    /// (`descendant_items`). Fails when: the landings under it are not passed (the tags of the
    /// children go back to the key of the old ID and become debris).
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
                whole: false,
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

    /// #3451: a move into a new folder that ignores case gave `a.txt` and the folder `sub` other
    /// names, because `A.txt` and `Sub` were there too. The Undo brings them back under those names,
    /// so the tags go to `a~1.txt` and below `sub~1` at the source, also when the folder itself lands
    /// as `F (2)`, or when the Undo gives a child yet another name. The Redo after it carries them
    /// back as they are. Fails when: the tags go to the names of the record, where no file is (or the
    /// other file of the pair is), or the record pushed to the Redo does not follow.
    #[test]
    fn the_undo_and_redo_of_a_move_follow_a_file_renamed_in_a_new_folder() {
        let p = |s: &str| PathBuf::from(s);
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Move {
                src_fs: local_fs(),
                dest_fs: local_fs(),
                dest_dir: p("C:\\dst"),
                items: vec![(p("C:\\src\\F"), p("C:\\dst\\F"))],
                src_parent: p("C:\\src"),
                placements: ItemPlacements::default(),
                undo_placements: ItemPlacements::default(),
                acl_snapshots: Vec::new(),
                verify: false,
                src_names: Default::default(),
                removed_dirs: Vec::new(),
            },
            tag_changes: vec![
                moved_keys("C:\\src\\F\\a.txt", "C:\\dst\\F\\a~1.txt"),
                moved_keys("C:\\src\\F\\A.txt", "C:\\dst\\F\\A.txt"),
                moved_keys("C:\\src\\F\\sub\\y.txt", "C:\\dst\\F\\sub~1\\y.txt"),
                moved_keys("C:\\src\\F\\Sub\\x.txt", "C:\\dst\\F\\Sub\\x.txt"),
            ],
            tag_spans: Some(vec![4]),
        };
        let undone =
            |at: &str, renamed: Vec<crate::application::job_manager::DescendantLanding>| {
                let mut info = renamed_info(0, true);
                info.items = vec![(p("C:\\dst\\F"), p(at))];
                if !renamed.is_empty() {
                    info.renamed_below = HashMap::from([(p("C:\\dst\\F"), renamed)]);
                }
                info
            };
        let expected = |top: &str, renamed_file: &str| {
            vec![
                moved_keys(&format!("{top}\\{renamed_file}"), "C:\\dst\\F\\a~1.txt"),
                moved_keys(&format!("{top}\\A.txt"), "C:\\dst\\F\\A.txt"),
                moved_keys(&format!("{top}\\sub~1\\y.txt"), "C:\\dst\\F\\sub~1\\y.txt"),
                moved_keys(&format!("{top}\\Sub\\x.txt"), "C:\\dst\\F\\Sub\\x.txt"),
            ]
        };

        let info = undone("C:\\src\\F", Vec::new());
        let back = expected("C:\\src\\F", "a~1.txt");
        assert_eq!(history_tag_changes(&entry, true, Some(&info)), back);
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(entry.clone()),
            true,
            Some(info),
        );
        let redo = s.redo_stack.last().expect("pushed to the Redo").clone();
        assert_eq!(redo.tag_changes, back, "the record pushed to the Redo");
        let mut info = renamed_info(0, true);
        info.items = vec![(p("C:\\src\\F"), p("C:\\dst\\F"))];
        assert_eq!(history_tag_changes(&redo, false, Some(&info)), back, "Redo");

        // The folder lands as `F (2)`.
        let info = undone("C:\\src\\F (2)", Vec::new());
        assert_eq!(
            history_tag_changes(&entry, true, Some(&info)),
            expected("C:\\src\\F (2)", "a~1.txt")
        );

        // The Undo itself gives `a~1.txt` another name.
        let info = undone(
            "C:\\src\\F",
            vec![crate::application::job_manager::DescendantLanding {
                whole: false,
                src: p("C:\\dst\\F\\a~1.txt"),
                dest: p("C:\\src\\F\\a~2.txt"),
                rel_dir: vec!["F".to_string()],
            }],
        );
        assert_eq!(
            history_tag_changes(&entry, true, Some(&info)),
            expected("C:\\src\\F", "a~2.txt")
        );
    }

    /// #3401: the same Undo, but the tagged `A.txt` failed and stayed in the local folder, and only
    /// the untagged `a.txt` went back. The change of `A.txt` keeps its ID — pointed at the new ID of
    /// `a.txt`, the next Redo would take the tag of `A.txt` for that of `a.txt`. Fails when: the
    /// changes of the files that did not go back are still offered to the children that did.
    #[test]
    fn move_undo_does_not_give_the_change_of_a_failed_child_to_its_case_twin() {
        let gd_key = |id: &str| {
            crate::domain::virtual_path::VirtualPath::from_string(&format!("gdrive://{id}"))
                .to_canonical_url()
        };
        let landed = PathBuf::from("C:\\dst\\Top");
        let mut entry = move3(
            vec![TagKeyChange::Moved {
                from: gd_key("old_upper"),
                to: path_key(&landed.join("A.txt")),
                tags: Vec::new(),
            }],
            Some(vec![1]),
        );
        let OperationRecord::Move { items, .. } = &mut entry.record else {
            panic!("a Move should be returned");
        };
        *items = vec![(PathBuf::from("gdrive://old_top"), landed.clone())];
        let mut info = renamed_info(0, false);
        info.items = vec![(landed.clone(), PathBuf::from("new_top"))];
        info.descendant_items = HashMap::from([(
            landed.clone(),
            vec![crate::application::job_manager::DescendantLanding {
                whole: false,
                src: landed.join("a.txt"),
                dest: PathBuf::from("new_lower"),
                rel_dir: vec!["Top".to_string()],
            }],
        )]);
        info.unarrived = vec![crate::application::job_manager::UnarrivedItem {
            fs: crate::application::job_manager::SourceFs(local_fs()),
            path: landed.join("A.txt"),
            exact_components: vec![true; 4],
        }];
        assert_eq!(
            history_tag_changes(&entry, true, Some(&info)),
            entry.tag_changes
        );
    }

    /// #2764: The Undo of a folder moved from MEGA to local recreates it on MEGA in the return
    /// transfer, so the handles of both the top and what is under it change. The top is pointed at
    /// the key of the new handle from the landing in the results, and what is under it from the
    /// landings that were noted. Fails when: the top keeps the old handle, or what is under it is
    /// handled by replacing the top's prefix (`…/NEWTOP01/FILE0002`), which yields a key that does
    /// not exist.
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
                whole: false,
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

    /// #2499: When a Redo lands on `C:\dst\a2 (2).txt`, the `to` side is re-pointed to the landing
    /// and pushed to the Undo.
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
            s.undo_stack.last().expect("pushed to the Undo").tag_changes,
            expected
        );
    }

    /// #2499: The revert of item `a1.txt` landed on the name of the planned landing `a2.txt` of
    /// the other item of the same record, and the revert of `a2.txt` landed on `a2 (2).txt`. The
    /// re-keying does not chain — the tags of `a1` go to `a2.txt` and the tags of `a2` go to
    /// `a2 (2).txt` (they are not swapped, and both do not end up on `a2 (2).txt`).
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

    /// #2499 (PR#2505 review P2): Undo the move of `c:\work\a.txt` that was opened in lower case,
    /// and the shell reverts it to the real spelling `C:\Work\a (2).txt` → Redo (no collision) →
    /// create `a (2).txt` at the restore destination and Undo once more (`C:\Work\a (3).txt`).
    /// The record takes the real spelling through the rebuild, while the tag keys stay in the
    /// user's spelling — the re-keying reaches the landing on the second Undo too.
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
        let redo = s.redo_stack.pop().expect("pushed to the Redo");
        assert_eq!(
            move_items(&redo),
            vec![(PathBuf::from("C:\\Work\\a (2).txt"), dest.clone())],
            "premise: the record is rebuilt to the real spelling"
        );
        complete_history(
            &mut s,
            JobHistoryContext::Redo(redo),
            true,
            Some(info(Path::new("C:\\Work\\a (2).txt"), "C:\\dst\\a.txt")),
        );
        let undo = s.undo_stack.pop().expect("pushed to the Undo");
        complete_history(
            &mut s,
            JobHistoryContext::Undo(undo),
            true,
            Some(info(&dest, "C:\\Work\\a (3).txt")),
        );
        assert_eq!(
            s.redo_stack.last().expect("pushed to the Redo").tag_changes,
            vec![moved_keys("c:\\work\\a (3).txt", "C:\\dst\\a.txt")]
        );
    }

    /// Extracts the accompanying information of a move record (the items, the placements, and the
    /// paths of the notes of the access rights) in a form that can be compared.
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
            panic!("a Move should be returned");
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

    /// #2507: If the landing of a revert or Redo differs from the record only in letter case (the
    /// shell returns the real spelling), it is regarded as the same landing and the record is not
    /// rebuilt. Treating it as another name would rewrite only the record to the real spelling,
    /// which would drift from the tag keys and trigger an unnecessary re-keying of the placements
    /// (the same view as `rebuild_copy_landings`).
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
            .expect("pushed to the other side");
            assert_eq!(move_parts(moved), original, "undo={undo}");
        }
    }

    /// #2507: For a landing that differs only in letter case, the re-keying of the tags to apply
    /// is also as recorded (the spelling of the name is not picked up from the landing to rewrite
    /// the key).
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

    /// #2499: Even on a partial failure, the re-keying of the side that was carried (`done`) is
    /// pointed at the landing and applied. The re-keying of the items that could not be carried
    /// stays in the original stack as recorded.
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

    // ─── #2527 Merge and descent in the Undo / Redo of a move ────────────────

    fn move_dir_src() -> PathBuf {
        PathBuf::from("C:\\S\\a")
    }

    fn move_dir_dest() -> PathBuf {
        PathBuf::from("C:\\D\\a")
    }

    /// A move record of one folder (`C:\S\a -> C:\D\a`). The accompanying information is empty.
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

    /// A completion notification carrying the results `items` (the left side is the path that was
    /// sent) and `overwritten`, the items that landed on existing entities.
    fn move_info(items: Vec<(PathBuf, PathBuf)>, overwritten: Vec<PathBuf>) -> TransferUndoInfo {
        let mut info = renamed_info(0, false);
        info.items = items;
        info.overwrote = !overwritten.is_empty();
        // Everything below them arrived under its own name, unless the test says otherwise.
        info.merged_arrivals = overwritten
            .iter()
            .map(|src| merged_below(src, true, &[]))
            .collect();
        info.overwritten = overwritten;
        info
    }

    /// What arrived below `src`, which landed on an existing item, as `(source, landing, whether it was
    /// carried in one piece)`.
    fn merged_below(
        src: &Path,
        whole: bool,
        pairs: &[(PathBuf, PathBuf, bool)],
    ) -> crate::application::job_manager::MergedArrival {
        let below = |(from, to, whole): &(PathBuf, PathBuf, bool)| {
            let depth = from.components().count() - src.components().count();
            crate::application::job_manager::DescendantLanding {
                src: from.clone(),
                dest: to.clone(),
                rel_dir: vec![String::new(); depth],
                whole: *whole,
            }
        };
        crate::application::job_manager::MergedArrival {
            fs: crate::application::job_manager::SourceFs(local_fs()),
            src: src.to_path_buf(),
            whole,
            descendants: pairs.iter().map(below).collect(),
        }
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

    /// Extracts the forward placements and the restore-destination placements (`rel_dirs`) of a
    /// move record, with the keys sorted.
    fn move_rel_dirs(entry: &HistoryEntry) -> (RelDirs, RelDirs) {
        let (_, fwd, fwd_names, back, back_names, _) = move_parts(entry);
        assert!(
            fwd_names.is_empty() && back_names.is_empty(),
            "do not put dest_names on a child"
        );
        let sorted = |m: HashMap<PathBuf, Vec<String>>| {
            let mut v: Vec<_> = m.into_iter().collect();
            v.sort();
            v
        };
        (sorted(fwd), sorted(back))
    }

    /// #2527: A Redo of a move that the shell silently merged into an existing folder (the results
    /// are `(S\a, D\a)` with `S\a` in `overwritten`) is a change that cannot be undone. The
    /// destination of the record `D\a` is the user's existing folder, and moving it to the Undo
    /// would let the next `Z` carry even the user's `D\a\u.txt` to `S\a`. An `Opaque` is pushed
    /// and nothing is left in the Redo either (the next `Y` would redo the same merge). If nothing
    /// were pushed, the `Z` right after would undo an unrelated operation.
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

    /// A move record across file systems (#2532). The source is local and the destination is a
    /// non-local file system (`as_shell_actionable()` is `None`, a server path such as WebDAV).
    /// The items are `(S\a, /D/a)` and `(S\b, /D/b)`.
    fn cross_fs_move_entry() -> HistoryEntry {
        let dest_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        assert!(
            dest_fs.as_shell_actionable().is_none(),
            "premise: the destination is not local"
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

    /// #2532: In the Redo of a move across file systems, of the two items only `S\a` merged into
    /// the existing folder `/D/a` (the streaming route puts the source in `overwritten`). Only the
    /// merged item leaves the record, and the newly carried `S\b` moves to the Undo. Fails when:
    /// the matching of landings is dropped for the results across file systems (`/D/a` lands in
    /// the Undo and the next `Z` carries it to `S\a` with the user's contents), or the whole
    /// record falls to `Opaque` (even `S\b`, which can be undone, can no longer be undone).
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

    /// #2532: The Undo direction. The source of the return transfer (destination file system →
    /// local) is the destination of the record, so what the streaming route puts in `overwritten`
    /// is `/D/a` (the sending side), merged into what the user placed at the restore destination
    /// `S\a`. If both items merged, an `Opaque` is pushed to the Redo and nothing is left in the
    /// Undo. Fails when: the matching with the sending side (the destination path) is dropped in
    /// the Undo direction (the next `Y` carries even the contents of the user's `S\a` to `/D`).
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

    /// #2527: Of the two items, only the one that merged (`S\a`) leaves the record, and the item
    /// that was carried normally moves to the Undo.
    #[test]
    fn move_redo_drops_only_the_merged_item() {
        let mut entry = move_dir_entry();
        let OperationRecord::Move { items, .. } = &mut entry.record else {
            panic!("a Move should be returned");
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

    /// The results of a Redo that descended (`S\a` itself does not appear, only the children under
    /// it).
    fn move_redo_descended_info(children: &[&str]) -> TransferUndoInfo {
        move_info(
            children
                .iter()
                .map(|c| (move_dir_src().join(c), move_dir_dest().join(c)))
                .collect(),
            Vec::new(),
        )
    }

    /// #2527: A Redo in unattended mode descended into the colliding folder and carried its
    /// children. The record is expanded into the children that were carried and pushed to the
    /// Undo — left as `(S\a, D\a)`, the next `Z` would carry the user's existing folder `D\a` to
    /// `S\a` with its contents. The placements of the children hold the segments of `a` (`sub`) so
    /// that the next `Y` / `Z` carries them to the same place (forward: the source key; restore
    /// destination: the destination key). Nothing is left in the Redo.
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

    /// #2527: If the folder itself is placed under another name (`dest_names`), the segment of a
    /// child is that name (forward: `placements.dest_names`; revert: `undo_placements.dest_names`).
    /// The last segment of the destination path is not used — even when the destination of the
    /// record and the name in the placements disagree, the next `Y` / `Z` carries by the
    /// placements.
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
            panic!("a Move should be returned");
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

    /// #2527: If a child descended into lands under another name (`x - コピー.txt`) with [Keep
    /// both], the target of the next `Z` is that landing, and the next restore-destination name is
    /// the original name (`x.txt`). This pins that the expanded children go through the later
    /// rebuild (`rebuild_move_landings`) (the keys of the placements are also re-pointed to the
    /// landing).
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

    /// #2527: It descended and carried only one item and skipped the other children. The skipped
    /// children do not appear in the results and are not expanded — the record holds only the one
    /// that was carried, and nothing is left in the Redo (if `S\a` were left, the next `Y` would
    /// be discarded by the pre-submission check, including the children already carried).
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

    /// #2527: The Undo has the same shape. The user had placed something at the restore
    /// destination `S\a`, and the shell silently merged into it (results `(D\a, S\a)`, with `D\a`
    /// in `overwritten`). Moving it to the Redo would let the next `Y` carry even the user's
    /// `S\a\v.txt` to `D`. An `Opaque` is pushed to the Redo and nothing is left in the Undo.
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

    /// #2527: The expansion also applies when the Undo descended (carried its children into the
    /// same-name folder at the restore destination). The child is `(S\a\x.txt, D\a\x.txt)` and is
    /// pushed to the Redo.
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

    /// #2527: Of the re-keying of tags in a Redo that descended, only what is under the children
    /// that were carried is pushed to the Undo. The re-keying of the folder that was descended
    /// into (`S\a -> D\a`) and of the skipped child (`skip.txt`) is dropped — applying it would
    /// tag the user's existing folder and file. The spans are per child (one). The same holds for
    /// the tags to apply (the `history_tag_changes` that `follow_tags` uses).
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

    /// The folders of the carried children in `info`, as ones that tell names apart by case.
    fn case_sensitive_children(info: &TransferUndoInfo) -> std::collections::HashSet<PathBuf> {
        info.items
            .iter()
            .filter_map(|(src, _)| src.parent().map(Path::to_path_buf))
            .collect()
    }

    /// #3401: the Redo of a move descended into `D\a` and carried `x.txt`, and skipped `X.txt`
    /// because an unrelated one is there. The change of `X.txt` is neither applied nor pushed to
    /// the Undo — the next `Z` would take its tag off the unrelated file. The same holds when the
    /// carried `x.txt` has no tag. `X.txt` is in no row (`unarrived`), as after a cancellation.
    /// Fails when: the change of `X.txt` goes to `x.txt` with case
    /// folded.
    #[test]
    fn move_redo_descended_drops_the_skipped_case_twin() {
        let moved = |name: &str| TagKeyChange::Moved {
            from: path_key(&move_dir_src().join(name)),
            to: path_key(&move_dir_dest().join(name)),
            tags: Vec::new(),
        };
        for carried in [vec![moved("x.txt")], Vec::new()] {
            let mut tag_changes = vec![moved("X.txt")];
            tag_changes.extend(carried.clone());
            let entry = HistoryEntry {
                meta: EntryMeta::default(),
                tag_spans: Some(vec![tag_changes.len()]),
                tag_changes,
                ..move_dir_entry()
            };
            let mut info = move_redo_descended_info(&["x.txt"]);
            info.exact_sent_dirs = case_sensitive_children(&info);
            assert_eq!(
                history_applied_tag_changes(&entry, false, true, Some(&info)),
                carried
            );
            let mut s = UndoState::default();
            complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
            assert_eq!(s.undo_stack[0].tag_changes, carried);
            assert_eq!(s.undo_stack[0].tag_spans, Some(vec![carried.len()]));
        }
    }

    /// #3401: the same for the Redo of a copy, whose changes hold only the arriving side. Fails
    /// when: the flags are not read for a copy, or the tag of the skipped `X.txt` goes to
    /// the unrelated `X.txt` at the destination.
    #[test]
    fn copy_redo_descended_drops_the_skipped_case_twin() {
        let copied = |p: PathBuf| TagKeyChange::Copied {
            to: path_key(&p),
            tags: Vec::new(),
        };
        for carried in [vec![copied(dest_of(0).join("x.txt"))], Vec::new()] {
            let mut tag_changes = vec![copied(dest_of(0).join("X.txt"))];
            tag_changes.extend(carried.clone());
            let entry = HistoryEntry {
                meta: EntryMeta::default(),
                tag_spans: Some(vec![tag_changes.len(), 0, 0]),
                tag_changes,
                ..copy3(Vec::new(), None)
            };
            let mut info = copy_redo_descended_progress(&["x.txt"]);
            info.exact_sent_dirs = case_sensitive_children(&info);
            assert_eq!(
                history_applied_tag_changes(&entry, false, true, Some(&info)),
                carried
            );
            let mut s = UndoState::default();
            complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
            assert_eq!(s.undo_stack[0].tag_changes, carried);
        }
    }

    /// #3401 (PR#3441 review): the sent folder ignores case and its tagged `x.txt` was renamed to
    /// `X.txt` outside the app. The Redo of a copy and of a move descended and carried `X.txt`, so
    /// the recorded change is its change, and the tag goes to the name that arrived — the arriving
    /// folder may tell the two apart. Fails when: the change is dropped, or keeps the old spelling.
    #[test]
    fn redo_descended_follows_a_child_respelled_where_case_is_ignored() {
        let copied = |name: &str| TagKeyChange::Copied {
            to: path_key(&dest_of(0).join(name)),
            tags: Vec::new(),
        };
        let moved = |name: &str| TagKeyChange::Moved {
            from: path_key(&move_dir_src().join("x.txt")),
            to: path_key(&move_dir_dest().join(name)),
            tags: Vec::new(),
        };
        let copy = HistoryEntry {
            meta: EntryMeta::default(),
            tag_changes: vec![copied("x.txt")],
            tag_spans: Some(vec![1, 0, 0]),
            ..copy3(Vec::new(), None)
        };
        let mv = HistoryEntry {
            meta: EntryMeta::default(),
            tag_changes: vec![moved("x.txt")],
            tag_spans: Some(vec![1]),
            ..move_dir_entry()
        };
        for (entry, info, expected) in [
            (
                copy,
                copy_redo_descended_progress(&["X.txt"]),
                copied("X.txt"),
            ),
            (mv, move_redo_descended_info(&["X.txt"]), moved("X.txt")),
        ] {
            assert_eq!(
                history_applied_tag_changes(&entry, false, true, Some(&info)),
                vec![expected.clone()]
            );
            let mut s = UndoState::default();
            complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
            assert_eq!(s.undo_stack[0].tag_changes, vec![expected]);
        }
    }

    /// #3401 (PR#3441 review): the same when the folder on the way is spelled in another case in the
    /// source or at the destination than in the record. The tag goes to the name that the arriving
    /// folder really has. Fails when: the spelling of the record or of the source is kept, also when
    /// the two agree with each other.
    #[test]
    fn redo_descended_follows_the_real_name_of_a_folder_on_the_way() {
        let copied = |at: PathBuf| TagKeyChange::Copied {
            to: path_key(&at),
            tags: Vec::new(),
        };
        let moved = |at: PathBuf| TagKeyChange::Moved {
            from: path_key(&move_dir_src().join("Sub\\x.txt")),
            to: path_key(&at),
            tags: Vec::new(),
        };
        for (sent, real) in [
            ("SUB", "SUB"),
            ("SUB", "Sub"),
            ("Sub", "SUB"),
            ("SUB", "sub"),
        ] {
            let child = format!("{sent}\\x.txt");
            let at = |top: PathBuf| top.with_file_name("TOP").join(real).join("x.txt");
            let copy = HistoryEntry {
                meta: EntryMeta::default(),
                tag_changes: vec![copied(dest_of(0).join("Sub\\x.txt"))],
                tag_spans: Some(vec![1, 0, 0]),
                ..copy3(Vec::new(), None)
            };
            let mv = HistoryEntry {
                meta: EntryMeta::default(),
                tag_changes: vec![moved(move_dir_dest().join("Sub\\x.txt"))],
                tag_spans: Some(vec![1]),
                ..move_dir_entry()
            };
            for (entry, mut info, expected) in [
                (
                    copy,
                    copy_redo_descended_progress(&[&child]),
                    copied(at(dest_of(0))),
                ),
                (
                    mv,
                    move_redo_descended_info(&[&child]),
                    moved(at(move_dir_dest())),
                ),
            ] {
                let from = info.items.last().unwrap().0.parent().unwrap().to_path_buf();
                assert!(from.ends_with(sent));
                info.arrived_names =
                    HashMap::from([(from, vec!["TOP".to_string(), real.to_string()])]);
                assert_eq!(
                    history_applied_tag_changes(&entry, false, true, Some(&info)),
                    vec![expected.clone()],
                    "{sent} {real}"
                );
                let mut s = UndoState::default();
                complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
                assert_eq!(s.undo_stack[0].tag_changes, vec![expected]);
            }
        }
    }

    /// #3401 (PR#3441 review): the Undo of a folder moved from Google Drive to a local folder that
    /// tells names apart by case. The tagged `A.txt` was removed outside the app, so no row names it,
    /// and only the untagged `a.txt` went back. Fails when: the folders noted by the job are not read,
    /// and the change of `A.txt` is pointed at the new ID of `a.txt`.
    #[test]
    fn move_undo_does_not_give_the_change_of_an_absent_child_to_its_case_twin() {
        let landed = PathBuf::from("C:\\dst\\Top");
        let mut entry = move3(
            vec![TagKeyChange::Moved {
                from: crate::domain::virtual_path::VirtualPath::from_string("gdrive://old_upper")
                    .to_canonical_url(),
                to: path_key(&landed.join("A.txt")),
                tags: Vec::new(),
            }],
            Some(vec![1]),
        );
        let OperationRecord::Move { items, .. } = &mut entry.record else {
            panic!("a Move should be returned");
        };
        *items = vec![(PathBuf::from("gdrive://old_top"), landed.clone())];
        let mut info = renamed_info(0, false);
        info.items = vec![(landed.clone(), PathBuf::from("new_top"))];
        info.descendant_items = HashMap::from([(
            landed.clone(),
            vec![crate::application::job_manager::DescendantLanding {
                whole: false,
                src: landed.join("a.txt"),
                dest: PathBuf::from("new_lower"),
                rel_dir: vec!["Top".to_string()],
            }],
        )]);
        info.exact_sent_dirs = std::collections::HashSet::from([landed]);
        assert_eq!(
            history_tag_changes(&entry, true, Some(&info)),
            entry.tag_changes
        );
    }

    /// #3401: `x.txt` (untagged) lands under another name and `X.txt` (tagged) as planned, for the
    /// Undo and the Redo of a move and the Redo of a copy. The tag of `X.txt` stays with it. Fails
    /// when: the renamed item is looked up among the changes of the other items.
    #[test]
    fn a_renamed_untagged_item_leaves_its_case_twin_alone() {
        let src = |name: &str| PathBuf::from("C:\\src").join(name);
        let dst = |name: &str| PathBuf::from("C:\\dst").join(name);
        let items = vec![(src("x.txt"), dst("x.txt")), (src("X.txt"), dst("X.txt"))];
        for undo in [true, false] {
            let change = moved_keys("C:\\src\\X.txt", "C:\\dst\\X.txt");
            let mut entry = move3(vec![change.clone()], Some(vec![0, 1]));
            let OperationRecord::Move {
                items: recorded, ..
            } = &mut entry.record
            else {
                panic!("a Move should be returned");
            };
            *recorded = items.clone();
            let mut info = renamed_info(0, false);
            info.items = if undo {
                vec![
                    (dst("x.txt"), src("x (2).txt")),
                    (dst("X.txt"), src("X.txt")),
                ]
            } else {
                vec![
                    (src("x.txt"), dst("x (2).txt")),
                    (src("X.txt"), dst("X.txt")),
                ]
            };
            assert_eq!(
                history_tag_changes(&entry, undo, Some(&info)),
                vec![change],
                "undo={undo}"
            );
        }
        let change = TagKeyChange::Copied {
            to: path_key(&dst("X.txt")),
            tags: Vec::new(),
        };
        let mut entry = copy3(vec![change.clone()], Some(vec![0, 1]));
        let OperationRecord::Copy {
            items: recorded, ..
        } = &mut entry.record
        else {
            panic!("a Copy should be returned");
        };
        *recorded = items;
        let mut info = renamed_info(0, false);
        info.items = vec![
            (src("x.txt"), dst("x (2).txt")),
            (src("X.txt"), dst("X.txt")),
        ];
        assert_eq!(
            history_tag_changes(&entry, false, Some(&info)),
            vec![change]
        );
    }

    /// A move record of `S\a -> D\a` carrying, for one item, the re-keying of the folder itself and
    /// of the `x.txt` under it.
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

    /// #2527 (self-review medium): The item that merged is not put in the record, but its
    /// contents were actually carried. The re-keying is applied on this completion — otherwise the
    /// tags of the carried `x.txt` would stay on the key of `S\a\x.txt`, which no longer exists.
    /// It is not kept in the record (the `Opaque` pushed to the Undo). The same holds for a merge
    /// in the Undo direction.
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

    /// #2527: Even when a merged item and a normally carried item are mixed, what is applied
    /// covers both (the carried item via the record, the merged item from outside the record). If
    /// the spans are not consistent, the part for the merged item is not applied.
    #[test]
    fn move_merged_item_tags_are_applied_alongside_done_items() {
        let (mut entry, changes) = move_dir_entry_with_tags();
        let b = moved_keys("C:\\S\\b", "C:\\D\\b");
        let OperationRecord::Move { items, .. } = &mut entry.record else {
            panic!("a Move should be returned");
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

    /// A move record of `S\a -> D\a` carrying the re-keying of the folder, of `A.txt` and `b.txt`
    /// directly under it, and of `sub\c.txt`, as one item (#3403).
    fn move_dir_entry_with_children() -> (HistoryEntry, [TagKeyChange; 4]) {
        let moved = |rel: &str| {
            let (from, to) = if rel.is_empty() {
                (move_dir_src(), move_dir_dest())
            } else {
                (move_dir_src().join(rel), move_dir_dest().join(rel))
            };
            moved_keys(from.to_str().unwrap(), to.to_str().unwrap())
        };
        let changes = [
            moved(""),
            moved("A.txt"),
            moved("b.txt"),
            moved("sub\\c.txt"),
        ];
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            tag_changes: changes.to_vec(),
            tag_spans: Some(vec![4]),
            ..move_dir_entry()
        };
        (entry, changes)
    }

    /// `info` with the rows that did not arrive (`unarrived`) on the local file system.
    fn with_unarrived(mut info: TransferUndoInfo, paths: &[PathBuf]) -> TransferUndoInfo {
        info.unarrived = paths
            .iter()
            .map(|p| crate::application::job_manager::UnarrivedItem {
                fs: crate::application::job_manager::SourceFs(local_fs()),
                path: p.clone(),
                exact_components: Vec::new(),
            })
            .collect();
        info
    }

    /// #3403 (the reproduction of the Issue): the Undo merges `D\a` into the `S\a` the user made
    /// again, and the user skips `A.txt`. That file stays at `D\a`, so its tags must not be sent
    /// back to `S\a\A.txt` (an unrelated file); `b.txt` and `sub\c.txt` were carried and their
    /// tags come back (#2527).
    #[test]
    fn landed_move_undo_keeps_tags_of_a_skipped_child() {
        let (entry, [dir, a, b, c]) = move_dir_entry_with_children();
        // The shell reports the row in the entity's spelling; the key keeps the tagged one.
        let info = with_unarrived(
            move_info(
                vec![(move_dir_dest(), move_dir_src())],
                vec![move_dir_dest()],
            ),
            &[PathBuf::from("c:\\d\\A\\a.TXT")],
        );
        let applied = history_applied_tag_changes(&entry, true, true, Some(&info));
        assert!(!applied.contains(&a), "the skipped file's tags stay");
        assert_eq!(applied, vec![dir, b, c]);
    }

    /// #3403: a skipped subfolder keeps the tags of everything under it.
    #[test]
    fn landed_move_undo_keeps_tags_under_a_skipped_subfolder() {
        let (entry, [dir, a, b, _c]) = move_dir_entry_with_children();
        let info = with_unarrived(
            move_info(
                vec![(move_dir_dest(), move_dir_src())],
                vec![move_dir_dest()],
            ),
            &[move_dir_dest().join("sub")],
        );
        assert_eq!(
            history_applied_tag_changes(&entry, true, true, Some(&info)),
            vec![dir, a, b]
        );
    }

    /// #3403: an Undo that did not merge (the folder was carried back whole) can still leave a
    /// child behind (in use). That file stays at `D\a`, and so does its tag. Fails when: only the
    /// merged items are filtered.
    #[test]
    fn move_undo_keeps_tags_of_a_child_that_failed_under_a_carried_folder() {
        let (entry, [dir, _a, b, c]) = move_dir_entry_with_children();
        let info = with_unarrived(
            move_info(vec![(move_dir_dest(), move_dir_src())], Vec::new()),
            &[move_dir_dest().join("A.txt")],
        );
        assert_eq!(
            history_applied_tag_changes(&entry, true, true, Some(&info)),
            vec![dir, b, c]
        );
    }

    /// #3403: a Redo that merges reads the rows on the source side (the record's `from`). A row
    /// on the destination side names a different file and leaves the change alone.
    #[test]
    fn landed_move_redo_keeps_tags_of_a_skipped_child() {
        let (entry, [dir, a, b, c]) = move_dir_entry_with_children();
        let redo = move_info(
            vec![(move_dir_src(), move_dir_dest())],
            vec![move_dir_src()],
        );
        let skipped = with_unarrived(redo.clone(), &[move_dir_src().join("A.txt")]);
        assert_eq!(
            history_applied_tag_changes(&entry, false, true, Some(&skipped)),
            vec![dir.clone(), b.clone(), c.clone()]
        );
        let other_side = with_unarrived(redo, &[move_dir_dest().join("A.txt")]);
        assert_eq!(
            history_applied_tag_changes(&entry, false, true, Some(&other_side)),
            vec![dir, a, b, c]
        );
    }

    /// #3446: a move that merges, in both directions and also when it was canceled: only what is in the
    /// results takes its tag along, to the name it arrived with. `A.txt` was gone from the sending side,
    /// `b.txt` was kept beside the existing one, and `sub` was carried in one piece. An unrelated file can
    /// have the names in the record. Fails when: the changes of the whole item are applied, the recorded
    /// name is kept, or what is below `sub` is taken for not arrived.
    #[test]
    fn landed_move_follows_only_what_arrived() {
        let (entry, [dir, ..]) = move_dir_entry_with_children();
        for undo in [false, true] {
            let (sent, landed) = match undo {
                false => (move_dir_src(), move_dir_dest()),
                true => (move_dir_dest(), move_dir_src()),
            };
            let results = |pairs: &[(&str, &str, bool)]| {
                let mut info = move_info(vec![(sent.clone(), landed.clone())], vec![sent.clone()]);
                let pairs: Vec<_> = pairs
                    .iter()
                    .map(|(from, to, whole)| (sent.join(from), landed.join(to), *whole))
                    .collect();
                info.merged_arrivals = vec![merged_below(&sent, false, &pairs)];
                info
            };
            let moved = |from: &str, to: &str| {
                let (from, to) = (sent.join(from), landed.join(to));
                let (from, to) = if undo { (to, from) } else { (from, to) };
                moved_keys(from.to_str().unwrap(), to.to_str().unwrap())
            };
            let applied = |info: &TransferUndoInfo, end: JobEnd| {
                history_applied_tag_changes(&entry, undo, end, Some(info))
            };
            let info = results(&[("b.txt", "b (2).txt", true), ("sub", "SUB", true)]);
            for end in [JobEnd::Success, JobEnd::Failed, JobEnd::Cancelled] {
                assert_eq!(
                    applied(&info, end),
                    [
                        dir.clone(),
                        moved("b.txt", "b (2).txt"),
                        moved("sub\\c.txt", "SUB\\c.txt")
                    ],
                    "undo={undo} {end:?}"
                );
            }
            // `sub` merged too, and nothing below it arrived.
            let info = results(&[("sub", "sub", false)]);
            assert_eq!(
                applied(&info, JobEnd::Success),
                std::slice::from_ref(&dir),
                "{undo}"
            );
            assert_eq!(
                applied(&results(&[]), JobEnd::Success),
                std::slice::from_ref(&dir),
                "{undo}"
            );
        }
    }

    /// #3446: in a folder that tells names apart by case, `a.txt` that arrived does not stand for `A.txt`,
    /// which did not, nor `SUB` carried in one piece for `sub`. Elsewhere they are the same items, renamed
    /// since. Fails when: case is always folded, or never.
    #[test]
    fn landed_move_keeps_case_twins_apart() {
        let (entry, [dir, ..]) = move_dir_entry_with_children();
        let (src, dest) = (move_dir_src(), move_dir_dest());
        let mut info = move_info(vec![(src.clone(), dest.clone())], vec![src.clone()]);
        let pair = |name: &str| (src.join(name), dest.join(name), true);
        info.merged_arrivals = vec![merged_below(&src, false, &[pair("a.txt"), pair("SUB")])];
        let moved = |from: &str, to: &str| {
            moved_keys(
                src.join(from).to_str().unwrap(),
                dest.join(to).to_str().unwrap(),
            )
        };
        assert_eq!(
            history_applied_tag_changes(&entry, false, true, Some(&info)),
            [
                dir.clone(),
                moved("A.txt", "a.txt"),
                moved("sub\\c.txt", "SUB\\c.txt")
            ]
        );
        info.exact_sent_dirs = std::collections::HashSet::from([src.clone()]);
        assert_eq!(
            history_applied_tag_changes(&entry, false, true, Some(&info)),
            [dir]
        );
    }

    /// #3446: the Undo of a move out of a server, whose folder was made again there. The local sending
    /// folder ignores case, so `a.txt` is the recorded `A.txt` under a new name, also in a folder that has
    /// no tag of its own. In a folder that tells names apart by case it is another file, and so is an
    /// untagged `A.txt` beside a change of `a.txt` that landed as `a~1.txt` and is gone. Fails when: the
    /// case rule of the arriving side decides, or a change takes the pair of another file.
    #[test]
    fn landed_move_undo_into_a_server_follows_the_case_rule_of_the_sending_folder() {
        let url = |rel: &str| {
            crate::domain::virtual_path::VirtualPath::from_string(&format!(
                "sftp://host/home/F{rel}"
            ))
            .to_canonical_url()
        };
        let sent = PathBuf::from("C:\\D\\F");
        let moved = |server: &str, local: &str| TagKeyChange::Moved {
            from: url(server),
            to: path_key(&sent.join(local)),
            tags: Vec::new(),
        };
        let applied = |changes: &[TagKeyChange], pairs: &[(&str, &str)], exact: bool| {
            let pairs: Vec<_> = pairs
                .iter()
                .map(|(from, to)| (sent.join(from), Path::new("/home/F").join(to), false))
                .collect();
            let exact_dirs = exact.then(|| sent.clone()).into_iter().collect();
            tag_follow::landed_moves(
                changes,
                &sent,
                (Path::new("/home/F"), Path::new("/home/F")),
                Some(&merged_below(&sent, false, &pairs)),
                false,
                &exact_dirs,
            )
        };
        let changes = [moved("/A.txt", "A.txt"), moved("/Sub/c.txt", "Sub\\c.txt")];
        let pairs = [("a.txt", "a.txt"), ("SUB\\c.txt", "SUB/c.txt")];
        assert_eq!(
            applied(&changes, &pairs, false),
            [moved("/a.txt", "A.txt"), moved("/SUB/c.txt", "Sub\\c.txt")]
        );
        assert!(applied(&changes, &pairs, true).is_empty());
        let twin = [moved("/a.txt", "a~1.txt")];
        assert!(applied(&twin, &[("A.txt", "A.txt")], false).is_empty());
    }

    /// #3446: the Undo of a move out of MEGA merges into a folder made again there. What arrived has new
    /// handles, and what did not keeps its key. Fails when: the recorded handles are used, or the change of
    /// a file that did not arrive is applied.
    #[test]
    fn landed_move_undo_into_mega_uses_the_new_handles() {
        let key = |tail: &str| {
            crate::domain::virtual_path::VirtualPath::from_string(&format!(
                "mega://me@example.com/DIRA0001/{tail}"
            ))
            .to_canonical_url()
        };
        let sent = PathBuf::from("C:\\D\\Sub");
        let moved = |handle: &str, rel: &str| TagKeyChange::Moved {
            from: key(handle),
            to: path_key(&if rel.is_empty() {
                sent.clone()
            } else {
                sent.join(rel)
            }),
            tags: Vec::new(),
        };
        let changes = [
            moved("OLDTOP01", ""),
            moved("OLDTOP01/OLDFIL01", "a.txt"),
            moved("OLDTOP01/OLDFIL02", "gone.txt"),
        ];
        let pair = (
            sent.join("a.txt"),
            PathBuf::from("/DIRA0001/NEWTOP01/NEWFIL01"),
            false,
        );
        let merged = merged_below(&sent, false, &[pair]);
        assert_eq!(
            tag_follow::landed_moves(
                &changes,
                &sent,
                (
                    Path::new("/DIRA0001/OLDTOP01"),
                    Path::new("/DIRA0001/NEWTOP01")
                ),
                Some(&merged),
                false,
                &Default::default(),
            ),
            [moved("NEWTOP01", ""), moved("NEWTOP01/NEWFIL01", "a.txt")]
        );
    }

    fn copied_at(p: &Path) -> TagKeyChange {
        TagKeyChange::Copied {
            to: path_key(p),
            tags: Vec::new(),
        }
    }

    /// `copy3` whose item 0 is a folder with tags on itself, `A.txt`, `b.txt` and `sub\\c.txt`, and
    /// whose item 1 has one tag (#3429).
    fn copy_dir_entry_with_children() -> (HistoryEntry, [TagKeyChange; 5]) {
        let dir = dest_of(0);
        let changes = [
            copied_at(&dir),
            copied_at(&dir.join("A.txt")),
            copied_at(&dir.join("b.txt")),
            copied_at(&dir.join("sub\\c.txt")),
            copied_at(&dest_of(1)),
        ];
        (copy3(changes.to_vec(), Some(vec![4, 1, 0])), changes)
    }

    /// What arrived below item 0 of `copy3`, as `(below the source, below the destination)`.
    fn arrived_below_item_0(
        pairs: &[(&str, &str)],
    ) -> Vec<crate::application::job_manager::MergedArrival> {
        let pairs: Vec<_> = pairs
            .iter()
            .map(|(from, to)| (src_of(0).join(from), dest_of(0).join(to), false))
            .collect();
        vec![merged_below(&src_of(0), false, &pairs)]
    }

    /// The results of a Redo of `copy3` whose item 0 merged into an existing folder.
    fn copy_redo_merged_info() -> TransferUndoInfo {
        let mut info = copy_redo_progress(&[0, 1, 2]);
        info.overwrote = true;
        info.overwritten = vec![src_of(0)];
        info.merged_arrivals = arrived_below_item_0(&[
            ("A.txt", "A.txt"),
            ("b.txt", "b.txt"),
            ("sub", "sub"),
            ("sub\\c.txt", "sub\\c.txt"),
        ]);
        info
    }

    /// #3429: a folder that merged is in no record, but its contents were copied, so their tags are
    /// applied at this completion — on success, and when another file failed. Fails when: nothing is
    /// applied for it, or its changes get into the record on the Undo.
    #[test]
    fn copy_merged_item_tags_follow_the_copied_content() {
        let (entry, [dir, a, b, c, other]) = copy_dir_entry_with_children();
        for end in [JobEnd::Success, JobEnd::Failed] {
            assert_eq!(
                history_applied_tag_changes(&entry, false, end, Some(&copy_redo_merged_info())),
                vec![other.clone(), dir.clone(), a.clone(), b.clone(), c.clone()],
                "{end:?}"
            );
        }
        let mut no_spans = entry.clone();
        no_spans.tag_spans = None;
        assert!(
            history_applied_tag_changes(&no_spans, false, true, Some(&copy_redo_merged_info()))
                .is_empty()
        );
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(entry),
            true,
            Some(copy_redo_merged_info()),
        );
        assert_eq!(s.undo_stack[0].tag_changes, vec![other]);
    }

    /// #3429: a file that did not arrive gets no tag, because an unrelated file of the same name can
    /// be there. One that was gone from the source leaves no row, so the rows are not asked. Fails
    /// when: what is not in the results is taken for carried.
    #[test]
    fn landed_copy_redo_leaves_out_what_did_not_arrive() {
        let (entry, [dir, _, b, c, other]) = copy_dir_entry_with_children();
        let applied = |pairs: &[(&str, &str)]| {
            let mut info = copy_redo_merged_info();
            info.merged_arrivals = arrived_below_item_0(pairs);
            history_applied_tag_changes(&entry, false, true, Some(&info))
        };
        assert_eq!(
            applied(&[("b.txt", "b.txt"), ("sub\\c.txt", "sub\\c.txt")]),
            vec![other.clone(), dir.clone(), b, c]
        );
        assert_eq!(applied(&[]), vec![other, dir]);
    }

    /// #3429: a file kept beside the existing one gets the tag under its new name, and the existing one
    /// gets none. So does a file that arrived in an existing folder of another case. Fails when: the
    /// name in the record is kept.
    #[test]
    fn landed_copy_redo_follows_the_names_that_arrived() {
        let (entry, [dir, .., other]) = copy_dir_entry_with_children();
        let mut info = copy_redo_merged_info();
        info.merged_arrivals =
            arrived_below_item_0(&[("a.txt", "a (2).txt"), ("sub\\c.txt", "SUB\\c.txt")]);
        assert_eq!(
            history_applied_tag_changes(&entry, false, true, Some(&info)),
            vec![
                other,
                dir,
                copied_at(&dest_of(0).join("a (2).txt")),
                copied_at(&dest_of(0).join("SUB\\c.txt"))
            ]
        );
    }

    /// #3429: in a folder that tells names apart by case, `a.txt` that arrived does not stand for
    /// `A.txt`, which did not. Elsewhere `A.txt` is the same file, renamed since. Fails when: case is
    /// always folded, or never.
    #[test]
    fn landed_copy_redo_keeps_case_twins_apart() {
        let upper = copied_at(&dest_of(0).join("A.txt"));
        let lower = copied_at(&dest_of(0).join("a.txt"));
        let mut info = copy_redo_merged_info();
        info.merged_arrivals = arrived_below_item_0(&[("a.txt", "a.txt")]);
        let applied = |changes: Vec<TagKeyChange>, info: &TransferUndoInfo| {
            let spans = vec![changes.len(), 0, 0];
            history_applied_tag_changes(&copy3(changes, Some(spans)), false, true, Some(info))
        };
        assert_eq!(applied(vec![upper.clone()], &info), vec![lower.clone()]);
        info.exact_sent_dirs = std::collections::HashSet::from([src_of(0)]);
        assert_eq!(applied(vec![upper, lower.clone()], &info), vec![lower]);
    }

    /// `info` with the sources that the job found gone before the transfer (`gone_sources`), each
    /// with `exact` for its last component (#3461).
    fn with_gone(mut info: TransferUndoInfo, gone: &[(PathBuf, bool)]) -> TransferUndoInfo {
        info.gone_sources = gone
            .iter()
            .map(|(p, exact)| {
                let mut exact_components = vec![false; p.components().count()];
                if let Some(last) = exact_components.last_mut() {
                    *last = *exact;
                }
                crate::application::job_manager::GoneSource {
                    item: crate::application::job_manager::UnarrivedItem {
                        fs: crate::application::job_manager::SourceFs(local_fs()),
                        path: p.clone(),
                        exact_components,
                    },
                    arrived_in: Vec::new(),
                }
            })
            .collect();
        info
    }

    /// #3461 (the reproduction of the Issue): the Redo creates the folder anew, and `A.txt` was
    /// deleted from the source after the Undo. It leaves no row, so only the job's probe tells; its
    /// tag must not go to a name with no file, also when the Redo failed or was canceled midway.
    /// The others follow. Fails when: `gone_sources` is not read.
    #[test]
    fn a_copy_redo_into_a_new_folder_skips_files_gone_from_the_source() {
        let (entry, [dir, _a, b, c, other]) = copy_dir_entry_with_children();
        let info = with_gone(
            copy_redo_progress(&[0, 1, 2]),
            &[(src_of(0).join("A.txt"), false)],
        );
        assert_eq!(
            history_applied_tag_changes(&entry, false, true, Some(&info)),
            vec![dir.clone(), b.clone(), c.clone(), other.clone()]
        );
        let partial = with_gone(
            copy_redo_progress(&[0]),
            &[(src_of(0).join("A.txt"), false)],
        );
        for end in [JobEnd::Failed, JobEnd::Cancelled] {
            assert_eq!(
                history_applied_tag_changes(&entry, false, end, Some(&partial)),
                vec![dir.clone(), b.clone(), c.clone()],
                "{end:?}"
            );
        }
        // A folder gone below takes the tags of what was in it along.
        let info = with_gone(
            copy_redo_progress(&[0, 1, 2]),
            &[(src_of(0).join("sub"), false)],
        );
        assert_eq!(
            history_applied_tag_changes(&entry, false, true, Some(&info)),
            vec![dir, copied_at(&dest_of(0).join("A.txt")), b, other]
        );
    }

    /// PR #3472 review: a file that was gone when the Redo began and was restored before its folder was
    /// carried is at the destination, so its tag follows. Its old landing under another name is not
    /// kept then. Fails when: `arrived_in` is not read by either.
    #[test]
    fn a_copy_redo_tags_a_restored_file_that_arrived() {
        let (entry, _) = copy_dir_entry_with_children();
        let mut info = with_gone(
            copy_redo_progress(&[0, 1, 2]),
            &[(src_of(0).join("A.txt"), false)],
        );
        let all = |info: &TransferUndoInfo| {
            history_applied_tag_changes(&entry, false, true, Some(info)).len()
        };
        assert_eq!(all(&info), entry.tag_changes.len() - 1);
        let landings = |info: &TransferUndoInfo| {
            let mut record = entry.record.clone();
            let OperationRecord::Copy {
                descendant_landings,
                ..
            } = &mut record
            else {
                panic!("a copy");
            };
            descendant_landings.insert(
                src_of(0),
                vec![crate::application::job_manager::DescendantLanding {
                    src: src_of(0).join("A.txt"),
                    dest: dest_of(0).join("A~1.txt"),
                    rel_dir: Vec::new(),
                    whole: false,
                }],
            );
            match rebuild_copy_landings(record, info) {
                OperationRecord::Copy {
                    descendant_landings,
                    ..
                } => descendant_landings.len(),
                _ => panic!("a copy"),
            }
        };
        assert_eq!(landings(&info), 1);
        info.gone_sources[0].arrived_in = vec![dest_of(0)];
        assert_eq!(all(&info), entry.tag_changes.len());
        assert_eq!(landings(&info), 0);
    }

    /// #3461: where the source folder tells names apart by case, `a.txt` being gone says nothing
    /// about `A.txt`. Elsewhere it is the same file. Fails when: case is always folded, or never.
    #[test]
    fn a_copy_redo_reads_a_gone_source_by_the_case_rule_of_its_folder() {
        let (entry, [dir, a, b, c, other]) = copy_dir_entry_with_children();
        let gone = |exact| {
            let info = with_gone(
                copy_redo_progress(&[0, 1, 2]),
                &[(src_of(0).join("a.txt"), exact)],
            );
            history_applied_tag_changes(&entry, false, true, Some(&info))
        };
        assert_eq!(
            gone(false),
            vec![dir.clone(), b.clone(), c.clone(), other.clone()]
        );
        assert_eq!(gone(true), vec![dir, a, b, c, other]);
    }

    /// #3461: only what is applied now is narrowed. The record put on the Undo keeps the change, so
    /// that a later Redo, after the file is back, tags it. Fails when: the record is narrowed too.
    #[test]
    fn a_copy_redo_without_a_gone_file_keeps_its_change_in_the_record() {
        let (entry, _) = copy_dir_entry_with_children();
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(entry.clone()),
            true,
            Some(with_gone(
                copy_redo_progress(&[0, 1, 2]),
                &[(src_of(0).join("A.txt"), false)],
            )),
        );
        assert_eq!(s.undo_stack[0].tag_changes, entry.tag_changes);
    }

    /// #3461: the Redo asks about the sources of the tagged files below its items: by the path below
    /// the item's destination, or through a landing noted under another name (#3451). Not the items
    /// themselves, not a key outside every item, and each source once. Fails when: one of those is
    /// asked, or a renamed landing is turned back by its name.
    #[test]
    fn the_redo_of_a_copy_probes_the_sources_of_the_tagged_files_below_its_items() {
        let below_0 = |path: PathBuf| SourceProbe {
            item: src_of(0),
            path,
        };
        let (entry, _) = copy_dir_entry_with_children();
        assert_eq!(
            redo_probe_sources(&entry),
            vec![
                below_0(src_of(0).join("A.txt")),
                below_0(src_of(0).join("b.txt")),
                below_0(src_of(0).join("sub\\c.txt")),
            ]
        );
        let mut changes = entry.tag_changes.clone();
        changes.push(copied_at(&dest_of(0).join("a~1.txt")));
        changes.push(copied_at(&dest_of(0).join("b.txt")));
        changes.push(copied_at(Path::new("C:\\elsewhere\\x.txt")));
        let mut renamed = copy3(changes, None);
        if let OperationRecord::Copy {
            descendant_landings,
            ..
        } = &mut renamed.record
        {
            descendant_landings.insert(
                src_of(0),
                vec![crate::application::job_manager::DescendantLanding {
                    src: src_of(0).join("a.txt"),
                    dest: dest_of(0).join("a~1.txt"),
                    rel_dir: Vec::new(),
                    whole: false,
                }],
            );
        }
        let probes = redo_probe_sources(&renamed);
        assert_eq!(
            probes,
            vec![
                below_0(src_of(0).join("A.txt")),
                below_0(src_of(0).join("b.txt")),
                below_0(src_of(0).join("sub\\c.txt")),
                below_0(src_of(0).join("a.txt")),
            ]
        );
        // `PathBuf` equality ignores a trailing separator, which the file system does not.
        assert_eq!(
            probes[3].path.as_os_str(),
            src_of(0).join("a.txt").as_os_str()
        );
    }

    /// #3461 (PR #3464 review): out of a flat-ID source (Google Drive), a child is an ID of its own
    /// and does not start with its folder's. It is asked about with the item it belongs to, and only
    /// through a landing the record notes: a key that is only below the item's destination, or below
    /// a noted folder, has no source path to build. Fails when: the item is not carried, or a path is
    /// built from names below an ID.
    #[test]
    fn the_redo_of_a_copy_from_flat_ids_probes_only_the_noted_landings() {
        let folder = PathBuf::from("/IDFOLDER");
        let landing = dest_of(0);
        let mut entry = copy3(
            vec![
                copied_at(&landing),
                copied_at(&landing.join("a.txt")),
                copied_at(&landing.join("sub\\c.txt")),
                copied_at(&landing.join("other.txt")),
            ],
            Some(vec![4, 0, 0]),
        );
        if let OperationRecord::Copy {
            src_fs,
            items,
            descendant_landings,
            ..
        } = &mut entry.record
        {
            *src_fs = Arc::new(
                MockFileSystem::new(Vec::new()).with_flat_id_children("/IDFOLDER", vec![]),
            );
            items[0].0 = folder.clone();
            descendant_landings.insert(
                folder.clone(),
                vec![
                    dl("/IDFILEA", &landing.join("a.txt").to_string_lossy()),
                    dl("/IDSUB", &landing.join("sub").to_string_lossy()),
                ],
            );
        }
        assert_eq!(
            redo_probe_sources(&entry),
            vec![SourceProbe {
                item: folder.clone(),
                path: PathBuf::from("/IDFILEA"),
            }]
        );
        // When the job finds that ID gone, its tag goes nowhere; the rest follow.
        let mut info = copy_redo_progress(&[1, 2]);
        info.items.insert(0, (folder, landing.clone()));
        let applied = |gone: &[(PathBuf, bool)]| {
            history_applied_tag_changes(&entry, false, true, Some(&with_gone(info.clone(), gone)))
        };
        let all = applied(&[]);
        let without_a = applied(&[(PathBuf::from("/IDFILEA"), false)]);
        // The second change is the recorded `a.txt` (the landing is re-pointed by the results).
        let mut expected = all.clone();
        expected.remove(1);
        assert_eq!(all.len(), 4, "{all:?}");
        assert_eq!(without_a, expected);
    }

    /// `copy3` whose item 0 is a folder in which `A.txt` and `a.txt` met on the first copy (#3451):
    /// `a.txt` landed as `a~1.txt`, and the record notes that landing.
    fn copy_entry_with_a_renamed_child() -> (HistoryEntry, [TagKeyChange; 3]) {
        let dir = dest_of(0);
        let changes = [
            copied_at(&dir),
            copied_at(&dir.join("A.txt")),
            copied_at(&dir.join("a~1.txt")),
        ];
        let mut entry = copy3(changes.to_vec(), Some(vec![3, 0, 0]));
        if let OperationRecord::Copy {
            descendant_landings,
            ..
        } = &mut entry.record
        {
            descendant_landings.insert(
                src_of(0),
                vec![crate::application::job_manager::DescendantLanding {
                    src: src_of(0).join("a.txt"),
                    dest: dir.join("a~1.txt"),
                    rel_dir: vec!["a1.txt".to_string()],
                    whole: false,
                }],
            );
        }
        (entry, changes)
    }

    /// #3461 (PR #3464 review): a Redo that found a renamed child gone keeps its noted pair in the
    /// record it puts on the Undo, so that the next Redo, with the file still gone, asks about it
    /// again; a pair of a child that arrived is replaced by this time's results as before. Fails
    /// when: the pairs are replaced by the arrivals only.
    #[test]
    fn a_copy_redo_keeps_the_noted_pair_of_a_gone_child_for_the_next_redo() {
        let (entry, _) = copy_entry_with_a_renamed_child();
        let info = with_gone(
            copy_redo_progress(&[0, 1, 2]),
            &[(src_of(0).join("a.txt"), false)],
        );
        let rebuilt = HistoryEntry {
            tag_changes: entry.tag_changes.clone(),
            tag_spans: entry.tag_spans.clone(),
            ..HistoryEntry::from(rebuild_copy_landings(entry.record.clone(), &info))
        };
        assert_eq!(
            descendant_landings_of(&rebuilt)
                .get(&src_of(0))
                .map(Vec::len),
            Some(1)
        );
        assert!(redo_probe_sources(&rebuilt).contains(&SourceProbe {
            item: src_of(0),
            path: src_of(0).join("a.txt"),
        }));
        // Nothing gone: the pairs are this time's results (none here).
        let rebuilt = rebuild_copy_landings(entry.record, &copy_redo_progress(&[0, 1, 2]));
        assert!(!descendant_landings_of(&HistoryEntry::from(rebuilt)).contains_key(&src_of(0)));
    }

    /// #3461: a child that the first copy kept under another name and that is gone from the source
    /// gets no tag at that name, and the other one of the pair keeps its tag; also when the spans
    /// are lost. Fails when: the gone source is matched by its own name below the item (which names
    /// `A.txt` where case is folded, and nothing that the record holds otherwise).
    #[test]
    fn a_copy_redo_skips_a_gone_child_that_landed_under_another_name() {
        let (entry, [dir, upper, renamed]) = copy_entry_with_a_renamed_child();
        let info = with_gone(
            copy_redo_progress(&[0, 1, 2]),
            &[(src_of(0).join("a.txt"), false)],
        );
        assert_eq!(
            history_applied_tag_changes(&entry, false, true, Some(&info)),
            vec![dir.clone(), upper.clone()]
        );
        let mut no_spans = entry.clone();
        no_spans.tag_spans = None;
        assert_eq!(
            without_unarrived_copies(&no_spans, &info).tag_changes,
            vec![dir.clone(), upper.clone()]
        );
        // `A.txt` gone in a folder that tells case apart leaves `a~1.txt` alone.
        let mut info = with_gone(
            copy_redo_progress(&[0, 1, 2]),
            &[(src_of(0).join("A.txt"), true)],
        );
        info.renamed_below = descendant_landings_of(&entry);
        assert_eq!(
            history_applied_tag_changes(&entry, false, true, Some(&info)),
            vec![dir, renamed]
        );
    }

    /// #3429: a copy to MEGA merged into a folder made again there. The keys are handles, so what
    /// arrived is known from the handles that the record noted. Fails when: they are not read, or the
    /// handle of the folder stays the old one.
    #[test]
    fn landed_copy_redo_into_mega_uses_the_new_handles() {
        let key = |tail: &str| {
            crate::domain::virtual_path::VirtualPath::from_string(&format!(
                "mega://me@example.com/DIRA0001/{tail}"
            ))
            .to_canonical_url()
        };
        let copied = |tail: &str| TagKeyChange::Copied {
            to: key(tail),
            tags: Vec::new(),
        };
        let mut info = mega_copy_redo_info();
        info.overwrote = true;
        let sub = PathBuf::from("C:\\src\\Sub");
        let mut merged = merged_below(&sub, false, &[]);
        merged.descendants = info.descendant_items.remove(&sub).unwrap();
        info.merged_arrivals = vec![merged];
        info.overwritten = vec![sub];
        assert_eq!(
            history_applied_tag_changes(&mega_copy_entry(), false, true, Some(&info)),
            vec![copied("NEWTOP01"), copied("NEWTOP01/NEWFIL01")]
        );
        info.merged_arrivals.clear();
        assert_eq!(
            history_applied_tag_changes(&mega_copy_entry(), false, true, Some(&info)),
            vec![copied("NEWTOP01")]
        );
    }

    /// #3429: a folder that did not merge can still miss a file (in use). Its tag is not applied now,
    /// and stays in the record for the next Redo. Fails when: only the merged items are narrowed, or
    /// the record is narrowed too.
    #[test]
    fn copy_redo_leaves_out_a_child_that_failed_under_a_carried_folder() {
        let (entry, [dir, _, b, c, other]) = copy_dir_entry_with_children();
        let info = with_unarrived(copy_redo_progress(&[0, 1, 2]), &[src_of(0).join("A.txt")]);
        let want = vec![dir, b, c, other];
        assert_eq!(
            history_applied_tag_changes(&entry, false, false, Some(&info)),
            want
        );
        let mut no_spans = entry.clone();
        no_spans.tag_spans = None;
        assert_eq!(
            history_applied_tag_changes(&no_spans, false, false, Some(&info)),
            want
        );
        let all = entry.tag_changes.clone();
        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(entry), false, Some(info));
        assert_eq!(s.undo_stack[0].tag_changes, all);
    }

    /// #3429: the folder made again at the destination has another case than the record. A tag is
    /// looked up by the exact key, so it goes to the real name. Fails when: a difference of case only
    /// is taken for the same landing.
    #[test]
    fn landed_copy_redo_uses_the_real_name_of_the_existing_folder() {
        let entry = copy3(
            vec![copied_at(&dest_of(0).join("b.txt"))],
            Some(vec![1, 0, 0]),
        );
        let real = PathBuf::from("C:\\dst\\A1.TXT");
        let mut info = copy_redo_merged_info();
        info.items[0].1 = real.clone();
        info.merged_arrivals[0].descendants[1].dest = real.join("b.txt");
        assert_eq!(
            history_applied_tag_changes(&entry, false, true, Some(&info)),
            vec![copied_at(&real.join("b.txt"))]
        );
    }

    /// #3429: the merge was taken apart (a file against a folder inside it, #3409). `new.txt` is a
    /// new file, `x.txt` overwrote one, and `sub` merged into `SUB`, where `skip.txt` was left. The
    /// tags of what arrived follow for a copy and for both directions of a move; only `new.txt` is in
    /// the record. Fails when: the children in `overwritten` are passed over.
    #[test]
    fn redo_descended_tags_a_child_merged_into_an_existing_one() {
        let names = ["", "new.txt", "x.txt", "sub\\c.txt", "sub\\skip.txt"];
        let at = |top: &Path, rel: &str| {
            if rel.is_empty() {
                top.to_path_buf()
            } else {
                top.join(rel)
            }
        };
        let results = |sent: &Path, arrival: &Path| {
            let mut info = move_info(
                vec![
                    (sent.join("new.txt"), arrival.join("new.txt")),
                    (sent.join("x.txt"), arrival.join("x.txt")),
                    (sent.join("sub"), arrival.join("SUB")),
                ],
                vec![sent.join("x.txt"), sent.join("sub")],
            );
            info = with_unarrived(info, &[sent.join("sub\\skip.txt")]);
            info
        };

        let copy = copy3(
            names
                .iter()
                .map(|n| copied_at(&at(&dest_of(0), n)))
                .collect(),
            Some(vec![names.len(), 0, 0]),
        );
        let mut info = results(&src_of(0), &dest_of(0));
        let c = (
            src_of(0).join("sub\\c.txt"),
            dest_of(0).join("SUB\\c.txt"),
            false,
        );
        info.merged_arrivals = vec![merged_below(&src_of(0).join("sub"), false, &[c])];
        assert_eq!(
            history_applied_tag_changes(&copy, false, true, Some(&info)),
            ["new.txt", "x.txt", "SUB\\c.txt"].map(|n| copied_at(&dest_of(0).join(n)))
        );
        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(copy), true, Some(info));
        assert_eq!(
            s.undo_stack[0].tag_changes,
            vec![copied_at(&dest_of(0).join("new.txt"))]
        );

        let (src, dest) = (move_dir_src(), move_dir_dest());
        let moved = |from: PathBuf, to: PathBuf| TagKeyChange::Moved {
            from: path_key(&from),
            to: path_key(&to),
            tags: Vec::new(),
        };
        let mv = HistoryEntry {
            tag_changes: names
                .iter()
                .map(|n| moved(at(&src, n), at(&dest, n)))
                .collect(),
            tag_spans: Some(vec![names.len()]),
            ..move_dir_entry()
        };
        // Also after a cancellation: the results name what arrived (#3446).
        for end in [JobEnd::Success, JobEnd::Cancelled] {
            assert_eq!(
                history_applied_tag_changes(&mv, false, end, Some(&results(&src, &dest))),
                [
                    ("new.txt", "new.txt"),
                    ("x.txt", "x.txt"),
                    ("sub\\c.txt", "SUB\\c.txt")
                ]
                .map(|(from, to)| moved(src.join(from), dest.join(to))),
                "{end:?}"
            );
            assert_eq!(
                history_applied_tag_changes(&mv, true, end, Some(&results(&dest, &src))),
                [
                    ("new.txt", "new.txt"),
                    ("x.txt", "x.txt"),
                    ("SUB\\c.txt", "sub\\c.txt")
                ]
                .map(|(from, to)| moved(src.join(from), dest.join(to))),
                "{end:?}"
            );
        }
    }

    /// The results of carrying only a part of the folder `sent` to `at` (#3444): the pairs `arrived`
    /// below them, and the row `skipped`.
    fn partly_arrived_info(
        sent: &Path,
        at: &Path,
        merged: bool,
        arrived: &[(&str, &str)],
        skipped: &str,
    ) -> TransferUndoInfo {
        use crate::application::job_manager::{DescendantLanding, PartialArrival, SourceFs};
        let mut info = with_unarrived(move_info(Vec::new(), Vec::new()), &[sent.join(skipped)]);
        info.clean = false;
        info.partly_arrived = vec![PartialArrival {
            fs: SourceFs(local_fs()),
            src: sent.to_path_buf(),
            dest: at.to_path_buf(),
            merged,
            paired: merged,
            descendants: arrived
                .iter()
                .map(|(from, to)| DescendantLanding {
                    whole: false,
                    src: sent.join(from),
                    dest: at.join(to),
                    rel_dir: vec![String::new(); Path::new(to).components().count()],
                })
                .collect(),
        }];
        info
    }

    /// #3444: the Redo of a copy brought only a part of item 0. What arrived gets its tags, under the
    /// name it arrived with, also when the job failed elsewhere; the skipped `A.txt` gets none, and
    /// nothing is applied after a cancellation. The item and its tags stay in the Redo. Fails when: the
    /// landing is not read, or the part is taken for done.
    #[test]
    fn copy_redo_tags_what_arrived_of_a_partly_copied_folder() {
        let (entry, [dir, _, b, c, _]) = copy_dir_entry_with_children();
        let cancelled = JobEnd::Cancelled;
        let renamed = copied_at(&dest_of(0).join("b (2).txt"));
        for (merged, pairs, want) in [
            (
                true,
                &[("b.txt", "b (2).txt"), ("sub\\c.txt", "sub\\c.txt")][..],
                vec![dir.clone(), renamed, c.clone()],
            ),
            (false, &[][..], vec![dir, b, c]),
        ] {
            let info = partly_arrived_info(&src_of(0), &dest_of(0), merged, pairs, "A.txt");
            for end in [JobEnd::Success, JobEnd::Failed] {
                let applied = history_applied_tag_changes(&entry, false, end, Some(&info));
                assert_eq!(applied, want, "merged={merged} {end:?}");
            }
            assert!(history_applied_tag_changes(&entry, false, cancelled, Some(&info)).is_empty());
            let mut s = UndoState::default();
            let redo = JobHistoryContext::Redo(entry.clone());
            complete_history(&mut s, redo, true, Some(info));
            assert!(s.undo_stack.is_empty());
            assert_eq!(s.redo_stack[0].tag_changes, entry.tag_changes);
        }
    }

    /// The results of a Redo of `copy3` that brought item 0 to `at` only in part, into a folder created
    /// anew: `renamed` landed under another name, and there are rows for `skipped`.
    fn partly_created_info(
        at: &Path,
        renamed: &[(&str, &str)],
        skipped: &[(&str, bool)],
    ) -> TransferUndoInfo {
        let mut info = partly_arrived_info(&src_of(0), at, false, renamed, "unrelated.txt");
        let rows: Vec<_> = skipped
            .iter()
            .map(|(name, exact)| (src_of(0).join(name), *exact))
            .collect();
        let rows = with_gone(info.clone(), &rows).gone_sources;
        info.unarrived.extend(rows.into_iter().map(|g| g.item));
        info
    }

    /// #3475 (the reproduction of the Issue): the Redo skipped `A.txt`, and `b.txt`, or the folder `sub`,
    /// is gone from the source. The gone file leaves no row, so only the job's probe tells. What arrived
    /// keeps its tags, also after a failure, and the record keeps every change for the next Redo. Fails
    /// when: `gone_sources` is not read for a folder that arrived in part, or the record is narrowed.
    #[test]
    fn a_partly_done_copy_redo_skips_files_gone_from_the_source() {
        let (entry, [dir, a, b, c, _]) = copy_dir_entry_with_children();
        let skipped = partly_created_info(&dest_of(0), &[], &[("A.txt", false)]);
        for (gone, want) in [
            ("b.txt", [dir.clone(), c.clone()]),
            ("sub", [dir.clone(), b.clone()]),
        ] {
            let info = with_gone(skipped.clone(), &[(src_of(0).join(gone), false)]);
            for end in [JobEnd::Success, JobEnd::Failed] {
                assert_eq!(
                    history_applied_tag_changes(&entry, false, end, Some(&info)),
                    want,
                    "{gone} {end:?}"
                );
            }
            let mut s = UndoState::default();
            let redo = JobHistoryContext::Redo(entry.clone());
            complete_history(&mut s, redo, true, Some(info));
            assert_eq!(s.redo_stack[0].tag_changes, entry.tag_changes);
        }

        // Where the source tells names apart by case, `a.txt` being gone says nothing about `A.txt`.
        let other = partly_created_info(&dest_of(0), &[], &[]);
        for (exact, want) in [
            (true, vec![dir.clone(), a, b.clone(), c.clone()]),
            (false, vec![dir, b, c]),
        ] {
            let info = with_gone(other.clone(), &[(src_of(0).join("a.txt"), exact)]);
            assert_eq!(
                history_applied_tag_changes(&entry, false, true, Some(&info)),
                want,
                "exact={exact}"
            );
        }
    }

    /// #3475: a file restored in time to be carried with the folder that arrived in part has its tag, also
    /// where the folder got another name. Fails when: `arrived_in` is not read, or is compared with the
    /// place in the record.
    #[test]
    fn a_partly_done_copy_redo_tags_a_restored_file_that_arrived() {
        let (entry, _) = copy_dir_entry_with_children();
        for top in [dest_of(0), dest_of(0).with_file_name("other")] {
            let info = partly_created_info(&top, &[], &[("A.txt", false)]);
            let mut info = with_gone(info, &[(src_of(0).join("b.txt"), false)]);
            let at = |rel: &[&str]| -> Vec<TagKeyChange> {
                let below = rel.iter().map(|rel| copied_at(&top.join(rel)));
                [copied_at(&top)].into_iter().chain(below).collect()
            };
            let applied = |info: &TransferUndoInfo| {
                history_applied_tag_changes(&entry, false, true, Some(info))
            };
            assert_eq!(applied(&info), at(&["sub\\c.txt"]));
            info.gone_sources[0].arrived_in = vec![top.clone()];
            assert_eq!(applied(&info), at(&["b.txt", "sub\\c.txt"]));
        }
    }

    /// #3475: the first copy kept `a.txt` as `a~1.txt` beside `A.txt`, and the Redo brings the folder only
    /// in part. The tag of `a.txt` goes to where it landed this time, and nowhere if it did not arrive.
    /// Fails when: a row or a gone source is matched by its own name only, or a child without a pair is
    /// taken to be at its previous landing.
    #[test]
    fn a_partly_done_copy_redo_follows_a_child_renamed_by_the_first_copy() {
        let (entry, _) = copy_entry_with_a_renamed_child();
        type Case<'a> = (
            &'a str,
            &'a [(&'a str, &'a str)],
            &'a [&'a str],
            &'a [&'a str],
            &'a [&'a str],
        );
        let cases: [Case; 7] = [
            // (what happened, renamed this time, skipped, gone, where the tags go)
            ("a gone", &[], &[], &["a.txt"], &["A.txt"]),
            ("a skipped", &[], &["a.txt"], &[], &["A.txt"]),
            ("A gone", &[], &[], &["A.txt"], &["a.txt"]),
            ("A skipped", &[], &["A.txt"], &[], &["a.txt"]),
            (
                "renamed again",
                &[("a.txt", "a~1.txt")],
                &[],
                &[],
                &["A.txt", "a~1.txt"],
            ),
            (
                "another number",
                &[("a.txt", "a~2.txt")],
                &[],
                &[],
                &["A.txt", "a~2.txt"],
            ),
            (
                "the other one renamed",
                &[("A.txt", "A~1.txt")],
                &[],
                &[],
                &["A~1.txt", "a.txt"],
            ),
        ];
        for top in [dest_of(0), dest_of(0).with_file_name("other")] {
            for (label, renamed, skipped, gone, want) in cases {
                let exact = |names: &[&str]| -> Vec<(PathBuf, bool)> {
                    names.iter().map(|n| (src_of(0).join(n), true)).collect()
                };
                let skipped: Vec<_> = skipped.iter().map(|n| (*n, true)).collect();
                let info = partly_created_info(&top, renamed, &skipped);
                let mut info = with_gone(info, &exact(gone));
                info.exact_sent_dirs = std::collections::HashSet::from([src_of(0)]);
                let want: Vec<_> = std::iter::once(copied_at(&top))
                    .chain(want.iter().map(|n| copied_at(&top.join(n))))
                    .collect();
                assert_eq!(
                    history_applied_tag_changes(&entry, false, true, Some(&info)),
                    want,
                    "{label} at {top:?}"
                );
            }
        }
    }

    /// #3475: the same for a folder: `sub` landed as `sub~1` beside `Sub`, and what is below it is noted
    /// too. Fails when: only the last name of a child is given back.
    #[test]
    fn a_partly_done_copy_redo_follows_a_child_of_a_folder_renamed_by_the_first_copy() {
        let dir = dest_of(0);
        let changes = vec![
            copied_at(&dir.join("sub~1")),
            copied_at(&dir.join("sub~1\\c.txt")),
        ];
        let mut entry = copy3(changes, Some(vec![2, 0, 0]));
        let OperationRecord::Copy {
            descendant_landings,
            ..
        } = &mut entry.record
        else {
            panic!("a copy");
        };
        let noted = |from: &str, to: &str| crate::application::job_manager::DescendantLanding {
            src: src_of(0).join(from),
            dest: dir.join(to),
            rel_dir: vec![String::new(); Path::new(to).components().count()],
            whole: false,
        };
        descendant_landings.insert(
            src_of(0),
            vec![noted("sub", "sub~1"), noted("sub\\c.txt", "sub~1\\c.txt")],
        );
        for (skipped, want) in [
            ("other.txt", &["sub", "sub\\c.txt"][..]),
            ("sub\\c.txt", &["sub"]),
            ("sub", &[]),
        ] {
            let info = partly_created_info(&dir, &[], &[(skipped, true)]);
            let want: Vec<_> = want.iter().map(|n| copied_at(&dir.join(n))).collect();
            assert_eq!(
                history_applied_tag_changes(&entry, false, true, Some(&info)),
                want,
                "{skipped}"
            );
        }
    }

    /// #3475 (self-review): the first copy put `sub` into `Sub`, because the destination ignores case.
    /// `Sub` has `up.txt` and `sub` has `c.txt`; the record notes the pairs of `sub` only. What is below
    /// the one folder is told apart by its own pair. Fails when: the pair of the folder is taken for all
    /// that is below it (the tag of `up.txt` moves to `sub`, or is dropped with `sub`), also when the job
    /// is told what to ask about.
    #[test]
    fn a_partly_done_copy_redo_tells_two_joined_folders_apart() {
        let dir = dest_of(0);
        let changes = ["Sub", "Sub\\up.txt", "Sub\\c.txt"].map(|n| copied_at(&dir.join(n)));
        let mut entry = copy3(changes.to_vec(), Some(vec![3, 0, 0]));
        let OperationRecord::Copy {
            descendant_landings,
            ..
        } = &mut entry.record
        else {
            panic!("a copy");
        };
        let joined = [("sub", "Sub"), ("sub\\c.txt", "Sub\\c.txt")];
        let pairs = partly_created_info(&dir, &joined, &[]).partly_arrived[0]
            .descendants
            .clone();
        descendant_landings.insert(src_of(0), pairs);
        assert_eq!(
            redo_probe_sources(&entry)
                .into_iter()
                .map(|probe| probe.path)
                .collect::<Vec<_>>(),
            ["sub", "Sub\\up.txt", "sub\\c.txt"].map(|n| src_of(0).join(n))
        );

        type Case<'a> = (
            &'a str,
            &'a [(&'a str, &'a str)],
            &'a [&'a str],
            &'a [&'a str],
            &'a [&'a str],
        );
        let cases: [Case; 6] = [
            // (what happened, renamed this time, skipped, gone, where the tags go)
            (
                "both came",
                &joined,
                &["x.txt"],
                &[],
                &["Sub", "Sub\\up.txt", "Sub\\c.txt"],
            ),
            (
                "the other one came first",
                &[("Sub", "sub"), ("Sub\\up.txt", "sub\\up.txt")],
                &["x.txt"],
                &[],
                &["sub", "sub\\up.txt", "sub\\c.txt"],
            ),
            ("sub failed", &[], &["sub"], &[], &["Sub\\up.txt", "Sub"]),
            (
                "sub gone",
                &[],
                &["x.txt"],
                &["sub", "sub\\c.txt"],
                &["Sub\\up.txt", "Sub"],
            ),
            (
                "c.txt gone",
                &joined[..1],
                &["x.txt"],
                &["sub\\c.txt"],
                &["Sub", "Sub\\up.txt"],
            ),
            ("Sub failed", &[], &["Sub"], &[], &["sub", "sub\\c.txt"]),
        ];
        for (label, renamed, skipped, gone, want) in cases {
            let skipped: Vec<_> = skipped.iter().map(|n| (*n, true)).collect();
            let gone: Vec<_> = gone.iter().map(|n| (src_of(0).join(n), true)).collect();
            let mut info = with_gone(partly_created_info(&dir, renamed, &skipped), &gone);
            info.exact_sent_dirs = std::collections::HashSet::from([src_of(0)]);
            let want: Vec<_> = want.iter().map(|n| copied_at(&dir.join(n))).collect();
            assert_eq!(
                history_applied_tag_changes(&entry, false, true, Some(&info)),
                want,
                "{label}"
            );
        }
    }

    /// PR #3479 review: `sub`, which went into `Sub`, was empty, so the record notes nothing below it. Fails
    /// when: a joined folder is told by what is in it, and the tag of `Sub` is dropped with `sub`.
    #[test]
    fn a_partly_done_copy_redo_keeps_the_tag_of_a_folder_that_an_empty_one_joined() {
        let at = copied_at(&dest_of(0).join("Sub"));
        let mut entry = copy3(vec![at.clone()], Some(vec![1, 0, 0]));
        let pairs = partly_created_info(&dest_of(0), &[("sub", "Sub")], &[]);
        if let OperationRecord::Copy {
            descendant_landings,
            ..
        } = &mut entry.record
        {
            descendant_landings.insert(src_of(0), pairs.partly_arrived[0].descendants.clone());
        }
        let info = with_gone(
            partly_created_info(&dest_of(0), &[], &[("x.txt", true)]),
            &[(src_of(0).join("sub"), true)],
        );
        assert_eq!(
            history_applied_tag_changes(&entry, false, true, Some(&info)),
            [at]
        );
    }

    /// PR #3479 review: a new file at the source has the name that `a.txt` landed under before
    /// (`a~1.txt`), and it is among the noted pairs of this Redo. The tag is of `a.txt`, so it goes to
    /// where that one landed, or nowhere, also where the folder was there before. Fails when: the pair of
    /// the new file is found by that name.
    #[test]
    fn a_partly_done_copy_redo_does_not_take_a_new_file_for_a_renamed_child() {
        let (entry, [dir, ..]) = copy_entry_with_a_renamed_child();
        let new = ("a~1.txt", "a~1~1.txt");
        let applied = |merged: bool, pairs: &[(&str, &str)], gone: &[(PathBuf, bool)]| {
            let mut info = partly_created_info(&dest_of(0), pairs, &[("x.txt", true)]);
            info.partly_arrived[0].merged = merged;
            info.partly_arrived[0].paired = merged;
            info.exact_sent_dirs = std::collections::HashSet::from([src_of(0)]);
            history_applied_tag_changes(&entry, false, true, Some(&with_gone(info, gone)))
        };
        let upper_gone = (src_of(0).join("A.txt"), true);
        let own = [dir, copied_at(&dest_of(0).join("a.txt"))];
        assert_eq!(
            applied(false, &[new], std::slice::from_ref(&upper_gone)),
            own
        );
        for pairs in [[new, ("a.txt", "a.txt")], [("a.txt", "a.txt"), new]] {
            assert_eq!(
                applied(true, &pairs, std::slice::from_ref(&upper_gone)),
                own,
                "{pairs:?}"
            );
        }
        let both = [upper_gone, (src_of(0).join("a.txt"), true)];
        for merged in [false, true] {
            assert_eq!(applied(merged, &[new], &both), own[..1], "{merged}");
        }
    }

    /// #3444: the folder was created anew and only a part of it arrived, and `b.txt` met another item of
    /// the transfer there, so it has a new name. Only such a child is noted as a pair; the others are
    /// where their names say, also if the folder itself got another name. Fails when: the pair is not
    /// read, or the children that have none are dropped.
    #[test]
    fn a_child_renamed_in_a_partly_created_folder_keeps_its_tag() {
        let (entry, _) = copy_dir_entry_with_children();
        for top in [dest_of(0), dest_of(0).with_file_name("other")] {
            let mut info =
                partly_arrived_info(&src_of(0), &top, true, &[("b.txt", "b~1.txt")], "A.txt");
            info.partly_arrived[0].merged = false;
            info.partly_arrived[0].paired = false;
            assert_eq!(
                history_applied_tag_changes(&entry, false, true, Some(&info)),
                [
                    top.clone(),
                    top.join("b~1.txt"),
                    top.join("sub").join("c.txt")
                ]
                .map(|at| copied_at(&at))
            );
        }

        let (src, dest) = (move_dir_src(), move_dir_dest());
        let entry = HistoryEntry {
            tag_changes: ["A.txt", "b.txt", "c.txt"]
                .map(|n| TagKeyChange::Moved {
                    from: path_key(&src.join(n)),
                    to: path_key(&dest.join(n)),
                    tags: Vec::new(),
                })
                .into(),
            tag_spans: Some(vec![3]),
            ..move_dir_entry()
        };
        for undo in [false, true] {
            let (sent, at) = if undo { (&dest, &src) } else { (&src, &dest) };
            let mut info = partly_arrived_info(sent, at, true, &[("b.txt", "b~1.txt")], "A.txt");
            info.partly_arrived[0].merged = false;
            info.partly_arrived[0].paired = false;
            let mut want = ["b~1.txt", "c.txt"].map(|n| copied_at(&at.join(n)));
            if undo {
                want = want.map(|c| c.revert());
            }
            for end in [JobEnd::Success, JobEnd::Cancelled] {
                assert_eq!(
                    history_applied_tag_changes(&entry, undo, end, Some(&info)),
                    want,
                    "undo={undo} {end:?}"
                );
            }
        }
    }

    /// #3444: the same for a move, in both directions. It keeps the whole sending side, so the tags are
    /// copied and stay there too. Fails when: the tags are moved, or the direction is mixed up.
    #[test]
    fn move_undo_and_redo_copy_the_tags_of_a_partly_moved_folder() {
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::TagColor;
        let names = ["", "A.txt", "b.txt", "sub\\c.txt"];
        let at = |top: &Path, rel: &str| {
            if rel.is_empty() {
                top.into()
            } else {
                top.join(rel)
            }
        };
        for undo in [false, true] {
            for merged in [false, true] {
                let store = TagManager::new();
                let red = vec![store.create("red", TagColor::Red).id];
                let (src, dest) = (move_dir_src(), move_dir_dest());
                let entry = HistoryEntry {
                    tag_changes: names
                        .iter()
                        .map(|n| TagKeyChange::Moved {
                            from: path_key(&at(&src, n)),
                            to: path_key(&at(&dest, n)),
                            tags: red.clone(),
                        })
                        .collect(),
                    tag_spans: Some(vec![names.len()]),
                    ..move_dir_entry()
                };
                let (sent, arrival) = if undo { (dest, src) } else { (src, dest) };
                for n in names {
                    store.assign_all(&path_key(&at(&sent, n)), &red);
                }
                let pairs: &[(&str, &str)] = if merged {
                    &[("b.txt", "b.txt"), ("sub\\c.txt", "sub\\c.txt")]
                } else {
                    &[]
                };
                let info = partly_arrived_info(&sent, &arrival, merged, pairs, "A.txt");
                let changes = history_applied_tag_changes(&entry, undo, true, Some(&info));
                if undo {
                    tag_follow::revert_all(&store, &changes);
                } else {
                    tag_follow::apply_all(&store, &changes);
                }
                for n in names {
                    let label = format!("undo={undo} merged={merged} {n}");
                    assert_eq!(store.assigned_ids(&path_key(&at(&sent, n))), red, "{label}");
                    let there = store.assigned_ids(&path_key(&at(&arrival, n)));
                    assert_eq!(there.is_empty(), n == "A.txt", "{label}");
                }
            }
        }
    }

    /// #3451: the forward move kept `b.txt` as `b~1.txt` in a new folder, and its Undo puts back only a
    /// part (`A.txt` is skipped). `b~1.txt` comes back under that name, so the copy of its tag goes
    /// there, not to a `b.txt` that is not at the source. Fails when: a folder that arrived in part does
    /// not take the names that the transfer carried.
    #[test]
    fn a_partly_undone_move_tags_a_child_renamed_by_the_forward_move() {
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::TagColor;
        let store = TagManager::new();
        let red = vec![store.create("red", TagColor::Red).id];
        let (src, dest) = (move_dir_src(), move_dir_dest());
        let entry = HistoryEntry {
            tag_changes: vec![
                TagKeyChange::Moved {
                    from: path_key(&src.join("b.txt")),
                    to: path_key(&dest.join("b~1.txt")),
                    tags: red.clone(),
                },
                TagKeyChange::Moved {
                    from: path_key(&src.join("A.txt")),
                    to: path_key(&dest.join("A.txt")),
                    tags: red.clone(),
                },
            ],
            tag_spans: Some(vec![2]),
            ..move_dir_entry()
        };
        for at in ["b~1.txt", "A.txt"] {
            store.assign_all(&path_key(&dest.join(at)), &red);
        }
        let info = partly_arrived_info(&dest, &src, false, &[], "A.txt");
        let changes = history_applied_tag_changes(&entry, true, true, Some(&info));
        tag_follow::revert_all(&store, &changes);
        assert_eq!(store.assigned_ids(&path_key(&src.join("b~1.txt"))), red);
        assert!(store.assigned_ids(&path_key(&src.join("b.txt"))).is_empty());
        assert!(store.assigned_ids(&path_key(&src.join("A.txt"))).is_empty());
        assert_eq!(store.assigned_ids(&path_key(&dest.join("b~1.txt"))), red);
    }

    /// #3444: the Undo of a move out of Google Drive puts back only a part. What arrived has a new ID,
    /// and the old ID of the skipped file belongs to nothing. The Redo from there merges into an existing
    /// local folder, and the paths of the children have no names. Fails when: the old IDs are kept, or
    /// the sending side of a change is not used to find the place of a child.
    #[test]
    fn a_partly_moved_folder_of_google_drive_follows_its_ids() {
        let id = |id: &str| {
            crate::domain::virtual_path::VirtualPath::from_string(&format!("gdrive://{id}"))
                .to_canonical_url()
        };
        let dest = move_dir_dest();
        let moved = |from: &str, to: PathBuf| TagKeyChange::Moved {
            from: id(from),
            to: path_key(&to),
            tags: Vec::new(),
        };
        let mut entry = HistoryEntry {
            tag_changes: vec![
                moved("top", dest.clone()),
                moved("skip", dest.join("A.txt")),
                moved("b", dest.join("b.txt")),
            ],
            tag_spans: Some(vec![3]),
            ..move_dir_entry()
        };
        let OperationRecord::Move { items, .. } = &mut entry.record else {
            panic!("a Move");
        };
        items[0].0 = PathBuf::from("gdrive://top");

        let mut info = partly_arrived_info(&dest, Path::new("newtop"), false, &[], "A.txt");
        info.partly_arrived[0].paired = true;
        info.partly_arrived[0].descendants = vec![dl(dest.join("b.txt").to_str().unwrap(), "newb")];
        let want: Vec<TagKeyChange> = ["newtop", "newb"]
            .map(|key| TagKeyChange::Forgotten {
                key: id(key),
                tags: Vec::new(),
            })
            .into();
        assert_eq!(
            history_applied_tag_changes(&entry, true, true, Some(&info)),
            want
        );

        let top = Path::new("gdrive://top");
        let mut info = partly_arrived_info(top, &dest, true, &[], "skip");
        info.partly_arrived[0].descendants =
            vec![dl("gdrive://b", dest.join("b.txt").to_str().unwrap())];
        assert_eq!(
            history_applied_tag_changes(&entry, false, true, Some(&info)),
            vec![copied_at(&dest), copied_at(&dest.join("b.txt"))]
        );
    }

    /// #3467 (the reproduction of the Issue): `A.txt` was sent to the Recycle Bin after the move or its
    /// Undo, and the folder is carried without it. Its tag stays at the key it would be restored to, and
    /// none goes to the other side, whatever way the folder arrived: created anew, merged, or in part. A
    /// folder gone below keeps the tags of what was in it. Fails when: `gone_sources` is not read, is read
    /// on the arriving side, or is not read for one of the ways.
    #[test]
    fn move_undo_and_redo_leave_the_tag_of_a_gone_file_where_it_is() {
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::TagColor;
        let names = ["", "A.txt", "b.txt", "sub\\c.txt"];
        let at = |top: &Path, rel: &str| match rel {
            "" => top.to_path_buf(),
            rel => top.join(rel),
        };
        for undo in [false, true] {
            let (src, dest) = (move_dir_src(), move_dir_dest());
            let (sent, arrival) = if undo { (&dest, &src) } else { (&src, &dest) };
            let carried = vec![(sent.clone(), arrival.clone())];
            let whole = move_info(carried.clone(), Vec::new());
            let merged = move_info(carried, vec![sent.clone()]);
            // Another file was skipped, so the folder arrived only in part.
            let partly = partly_arrived_info(sent, arrival, false, &[], "other.txt");
            for (way, info, stays) in [
                ("whole", whole, false),
                ("merged", merged, false),
                ("partly", partly, true),
            ] {
                for (gone, left) in [("A.txt", "A.txt"), ("sub", "sub\\c.txt")] {
                    let store = TagManager::new();
                    let red = vec![store.create("red", TagColor::Red).id];
                    let entry = HistoryEntry {
                        tag_changes: names
                            .iter()
                            .map(|n| TagKeyChange::Moved {
                                from: path_key(&at(&src, n)),
                                to: path_key(&at(&dest, n)),
                                tags: red.clone(),
                            })
                            .collect(),
                        tag_spans: Some(vec![names.len()]),
                        ..move_dir_entry()
                    };
                    for n in names {
                        store.assign_all(&path_key(&at(sent, n)), &red);
                    }
                    let info = with_gone(info.clone(), &[(sent.join(gone), false)]);
                    let changes = history_applied_tag_changes(&entry, undo, true, Some(&info));
                    if undo {
                        tag_follow::revert_all(&store, &changes);
                    } else {
                        tag_follow::apply_all(&store, &changes);
                    }
                    for n in names {
                        let label = format!("undo={undo} {way} gone={gone} {n}");
                        let tagged =
                            |top: &Path| !store.assigned_ids(&path_key(&at(top, n))).is_empty();
                        assert_eq!(tagged(sent), n == left || stays, "sent, {label}");
                        assert_eq!(tagged(arrival), n != left, "arrival, {label}");
                    }
                }
            }
        }
    }

    /// #3467: with several items, the changes of the others follow in the right items, also when only some
    /// of them were carried. If the spans are lost, the gone file is still left out. Fails when: the spans
    /// are not counted again after the narrowing.
    #[test]
    fn a_partial_move_redo_with_a_gone_file_keeps_the_items_apart() {
        let below = |i: usize, name: &str| {
            let (from, to) = (src_of(i).join(name), dest_of(i).join(name));
            moved_keys(from.to_str().unwrap(), to.to_str().unwrap())
        };
        let changes = vec![
            below(0, "a"),
            below(0, "gone"),
            below(1, "b"),
            below(2, "c"),
        ];
        let gone = [(src_of(0).join("gone"), false)];
        let applied = |spans: Option<Vec<usize>>, done: &[usize]| {
            let entry = move3(changes.clone(), spans);
            let info = with_gone(move_progress(false, done, &[]), &gone);
            history_applied_tag_changes(&entry, false, done.len() == 3, Some(&info))
        };
        let spans = Some(vec![2, 1, 1]);
        assert_eq!(
            applied(spans.clone(), &[0, 1]),
            [below(0, "a"), below(1, "b")]
        );
        let all = [below(0, "a"), below(1, "b"), below(2, "c")];
        assert_eq!(applied(spans, &[0, 1, 2]), all);
        assert_eq!(applied(None, &[0, 1, 2]), all);
    }

    /// #3467: a file restored in time to be carried takes its tag along. Where the sending folder tells
    /// names apart by case, `a.txt` being gone says nothing about `A.txt`. Fails when: `arrived_in` is not
    /// read, or case is always folded.
    #[test]
    fn a_move_redo_carries_the_tag_of_a_restored_file_and_of_a_case_twin() {
        let (entry, [dir, a, b, c]) = move_dir_entry_with_children();
        let carried = move_info(vec![(move_dir_src(), move_dir_dest())], Vec::new());
        let applied =
            |info: &TransferUndoInfo| history_applied_tag_changes(&entry, false, true, Some(info));
        let all = [dir.clone(), a, b.clone(), c.clone()];

        let mut info = with_gone(carried.clone(), &[(move_dir_src().join("a.txt"), false)]);
        assert_eq!(applied(&info), [dir, b, c]);
        info.gone_sources[0].arrived_in = vec![move_dir_dest()];
        assert_eq!(applied(&info), all);
        assert_eq!(
            applied(&with_gone(carried, &[(move_dir_src().join("a.txt"), true)])),
            all
        );
    }

    /// #3467: the same where the Redo opened the folder and carried its children one by one, and where the
    /// keys of the sending side are IDs, which say nothing of the folder. Fails when: the change of the
    /// gone file is applied on one of those ways.
    #[test]
    fn a_move_redo_leaves_a_gone_file_of_an_opened_folder_and_one_known_by_its_id() {
        let (entry, [_, _, b, c]) = move_dir_entry_with_children();
        let opened = move_redo_descended_info(&["b.txt", "sub"]);
        let applied = |entry: &HistoryEntry, info: &TransferUndoInfo| {
            history_applied_tag_changes(entry, false, true, Some(info))
        };
        assert_eq!(applied(&entry, &opened), [b.clone(), c]);
        let gone = [(move_dir_src().join("sub\\c.txt"), false)];
        assert_eq!(applied(&entry, &with_gone(opened, &gone)), [b]);

        let id = |id: &str| crate::domain::virtual_path::VirtualPath::from_string(id);
        let changes = ["gdrive://kept", "gdrive://gone"].map(|key| TagKeyChange::Moved {
            from: id(key).to_canonical_url(),
            to: path_key(&move_dir_dest().join(&key[9..])),
            tags: Vec::new(),
        });
        let mut entry = HistoryEntry {
            tag_changes: changes.to_vec(),
            tag_spans: Some(vec![2]),
            ..move_dir_entry()
        };
        let OperationRecord::Move { items, .. } = &mut entry.record else {
            panic!("a Move");
        };
        items[0].0 = id("gdrive://top").fs_boundary_path();
        let info = move_info(items.clone(), Vec::new());
        assert_eq!(applied(&entry, &info), changes);
        let gone = [(id("gdrive://gone").fs_boundary_path(), false)];
        assert_eq!(applied(&entry, &with_gone(info, &gone)), changes[..1]);
    }

    /// #3467: only what is applied now is narrowed. The record put on the other stack keeps the change, so
    /// that the next step, after the file is back, takes its tag along. Fails when: the record is narrowed.
    #[test]
    fn a_move_without_a_gone_file_keeps_its_change_in_the_record() {
        let (entry, _) = move_dir_entry_with_children();
        for undo in [false, true] {
            let (sent, arrival) = match undo {
                false => (move_dir_src(), move_dir_dest()),
                true => (move_dir_dest(), move_dir_src()),
            };
            let info = with_gone(
                move_info(vec![(sent.clone(), arrival)], Vec::new()),
                &[(sent.join("A.txt"), false)],
            );
            let context = match undo {
                false => JobHistoryContext::Redo(entry.clone()),
                true => JobHistoryContext::Undo(entry.clone()),
            };
            let mut s = UndoState::default();
            complete_history(&mut s, context, true, Some(info));
            let stack = if undo { &s.redo_stack } else { &s.undo_stack };
            assert_eq!(stack[0].tag_changes, entry.tag_changes, "undo={undo}");
        }
    }

    /// #3467: the Undo and the Redo of a move ask about the tagged files below their items on the side that
    /// is sent, each with the item it belongs to, and not about the items themselves. An ID says nothing of
    /// its item, so the spans tell it; without them the item above the key is taken, or else any. Fails
    /// when: the other side is asked, an item is, or an ID is left out.
    #[test]
    fn the_undo_and_redo_of_a_move_probe_the_tagged_files_below_their_items() {
        let probe = |item: &Path, path: PathBuf| SourceProbe {
            item: item.to_path_buf(),
            path,
        };
        let (entry, _) = move_dir_entry_with_children();
        for (undo, top) in [(false, move_dir_src()), (true, move_dir_dest())] {
            let below = ["A.txt", "b.txt", "sub\\c.txt"].map(|n| probe(&top, top.join(n)));
            assert_eq!(move_probe_sources(&entry, undo), below, "undo={undo}");
        }

        let mut changes: Vec<_> = (0..3).map(moved_item).collect();
        changes.insert(
            2,
            TagKeyChange::Moved {
                from: crate::domain::virtual_path::VirtualPath::from_string("gdrive://child")
                    .to_canonical_url(),
                to: path_key(&dest_of(1).join("x")),
                tags: Vec::new(),
            },
        );
        let mut entry = move3(changes, Some(vec![1, 2, 1]));
        let id = |entry: &HistoryEntry| match move_probe_sources(entry, false).as_slice() {
            [only] => only.clone(),
            other => panic!("one probe: {other:?}"),
        };
        assert_eq!(id(&entry).item, src_of(1));
        assert!(id(&entry).path.to_string_lossy().contains("child"));
        let undo = [probe(&dest_of(1), dest_of(1).join("x"))];
        assert_eq!(move_probe_sources(&entry, true), undo);
        entry.tag_spans = None;
        assert_eq!(id(&entry).item, src_of(0));
        assert_eq!(move_probe_sources(&entry, true), undo);
    }

    /// The renames of `n` folders `C:\\d\\F{i}` -> `C:\\d\\G{i}`, each with the tagged `a.txt` and `b.txt`,
    /// as a batch, or as a single rename for `None` (#3476).
    fn renamed_folders(n: Option<usize>) -> HistoryEntry {
        use crate::application::batch_rename::RenamedEntry;
        let entries: Vec<_> = (0..n.unwrap_or(1))
            .map(|i| RenamedEntry {
                old_path: PathBuf::from(format!("C:\\d\\F{i}")),
                old_name: format!("F{i}"),
                new_path: PathBuf::from(format!("C:\\d\\G{i}")),
                new_name: format!("G{i}"),
            })
            .collect();
        let tag_changes = entries
            .iter()
            .flat_map(|e| {
                ["a.txt", "b.txt"].map(|name| TagKeyChange::Moved {
                    from: path_key(&e.old_path.join(name)),
                    to: path_key(&e.new_path.join(name)),
                    tags: Vec::new(),
                })
            })
            .collect();
        let (record, tag_spans) = match n {
            Some(n) => (
                OperationRecord::BatchRename {
                    fs: local_fs(),
                    undo: BatchRenameUndo { entries },
                },
                Some(vec![2; n]),
            ),
            None => {
                let e = entries[0].clone();
                let record = OperationRecord::Rename {
                    fs: local_fs(),
                    old_path: e.old_path,
                    old_name: e.old_name,
                    new_path: e.new_path,
                    new_name: e.new_name,
                };
                (record, None)
            }
        };
        HistoryEntry {
            meta: EntryMeta::default(),
            record,
            tag_changes,
            tag_spans,
        }
    }

    /// The `(sent, arrival)` of the item `i` of [`renamed_folders`].
    fn renamed_pair(i: usize, undo: bool) -> (PathBuf, PathBuf) {
        let [old, new] = ["F", "G"].map(|name| PathBuf::from(format!("C:\\d\\{name}{i}")));
        if undo { (new, old) } else { (old, new) }
    }

    /// #3476: the Undo and the Redo of a rename ask about the tagged files below their items on the side
    /// that is sent, each with its item, and leave the change of a gone one out of what is applied, but not
    /// out of the record, so that a later step takes the tag along if the file is back. One restored in
    /// time follows. Fails when: one of the two records is not asked about or not narrowed, the other side
    /// is taken, `arrived_in` is not read, or the record is narrowed.
    #[test]
    fn rename_undo_and_redo_leave_the_tag_of_a_gone_file_where_it_is() {
        for n in [None, Some(2)] {
            for undo in [false, true] {
                let label = format!("n={n:?} undo={undo}");
                let entry = renamed_folders(n);
                let pairs: Vec<_> = (0..n.unwrap_or(1)).map(|i| renamed_pair(i, undo)).collect();
                let probes: Vec<_> = pairs
                    .iter()
                    .flat_map(|(sent, _)| {
                        ["a.txt", "b.txt"].map(|name| SourceProbe {
                            item: sent.clone(),
                            path: sent.join(name),
                        })
                    })
                    .collect();
                assert_eq!(move_probe_sources(&entry, undo), probes, "{label}");

                let mut info = renamed_info(0, true);
                info.items = pairs.clone();
                let mut info = with_gone(info, &[(pairs[0].0.join("a.txt"), false)]);
                let applied = |info: &TransferUndoInfo| {
                    history_applied_tag_changes(&entry, undo, true, Some(info))
                };
                assert_eq!(applied(&info), entry.tag_changes[1..], "{label}");

                let context = match undo {
                    false => JobHistoryContext::Redo(entry.clone()),
                    true => JobHistoryContext::Undo(entry.clone()),
                };
                let mut s = UndoState::default();
                complete_history(&mut s, context, true, Some(info.clone()));
                let stack = if undo { &s.redo_stack } else { &s.undo_stack };
                assert_eq!(stack[0].tag_changes, entry.tag_changes, "{label}");

                info.gone_sources[0].arrived_in = vec![pairs[0].1.clone()];
                assert_eq!(applied(&info), entry.tag_changes, "{label}");
            }
        }
    }

    /// #3476: when only the second of two folders could be renamed, only its changes are applied, without
    /// that of its gone file. Fails when: the spans are not counted again after the narrowing.
    #[test]
    fn a_partial_batch_rename_step_with_a_gone_file_keeps_the_items_apart() {
        let entry = renamed_folders(Some(2));
        for undo in [false, true] {
            let (sent, arrival) = renamed_pair(1, undo);
            let mut info = renamed_info(0, false);
            info.items = vec![(sent.clone(), arrival)];
            for (gone, want) in [
                (sent.join("a.txt"), &entry.tag_changes[3..]),
                (
                    renamed_pair(0, undo).0.join("a.txt"),
                    &entry.tag_changes[2..],
                ),
            ] {
                let info = with_gone(info.clone(), &[(gone, false)]);
                let applied = history_applied_tag_changes(&entry, undo, false, Some(&info));
                assert_eq!(applied, want, "undo={undo}");
            }
        }
    }

    /// #3444: a folder that arrives in MEGA only in part, by the Redo of a copy and by the Undo of a
    /// move out of it. Each node has a new handle, so the skipped file has no key there, not even when
    /// nothing below the folder arrived. Fails when: the old handles are kept, or an empty list of pairs
    /// is taken for a transfer that notes none.
    #[test]
    fn a_folder_partly_arrived_in_mega_gets_the_new_handles() {
        let key = |tail: &str| {
            crate::domain::virtual_path::VirtualPath::from_string(&format!(
                "mega://me@example.com/DIRA0001/{tail}"
            ))
            .to_canonical_url()
        };
        let arrived_in_mega = |sent: &Path, pairs: &[(&str, &str)]| {
            let at = Path::new("/DIRA0001/NEWTOP01");
            let mut info = partly_arrived_info(sent, at, false, &[], "skip.txt");
            info.partly_arrived[0].paired = true;
            info.partly_arrived[0].descendants = pairs
                .iter()
                .map(|(from, to)| dl(sent.join(from).to_str().unwrap(), to))
                .collect();
            info
        };
        let pairs = [("a.txt", "/DIRA0001/NEWTOP01/NEWFIL01")];
        let want = ["NEWTOP01", "NEWTOP01/NEWFIL01"];

        let mut copy = mega_copy_entry();
        let sub = Path::new("C:\\src\\Sub");
        copy.tag_changes.push(TagKeyChange::Copied {
            to: key("OLDTOP01/OLDSKIP1"),
            tags: Vec::new(),
        });
        copy.tag_spans = Some(vec![3]);
        let OperationRecord::Copy {
            descendant_landings,
            ..
        } = &mut copy.record
        else {
            panic!("a Copy");
        };
        descendant_landings
            .get_mut(sub)
            .unwrap()
            .push(dl("C:\\src\\Sub\\skip.txt", "/DIRA0001/OLDTOP01/OLDSKIP1"));

        let dest = move_dir_dest();
        let moved = |from: &str, to: PathBuf| TagKeyChange::Moved {
            from: key(from),
            to: path_key(&to),
            tags: Vec::new(),
        };
        let mut mv = HistoryEntry {
            tag_changes: vec![
                moved("OLDTOP01", dest.clone()),
                moved("OLDTOP01/OLDFIL01", dest.join("a.txt")),
                moved("OLDTOP01/OLDSKIP1", dest.join("skip.txt")),
            ],
            tag_spans: Some(vec![3]),
            ..move_dir_entry()
        };
        let OperationRecord::Move { items, .. } = &mut mv.record else {
            panic!("a Move");
        };
        items[0].0 = PathBuf::from("/DIRA0001/OLDTOP01");

        for count in [0, 1] {
            let info = arrived_in_mega(sub, &pairs[..count]);
            let copies: Vec<TagKeyChange> = want[..=count]
                .iter()
                .map(|tail| TagKeyChange::Copied {
                    to: key(tail),
                    tags: Vec::new(),
                })
                .collect();
            let applied = history_applied_tag_changes(&copy, false, true, Some(&info));
            assert_eq!(applied, copies, "copy, {count} children");

            let info = arrived_in_mega(&dest, &pairs[..count]);
            let copies: Vec<TagKeyChange> = copies.iter().map(TagKeyChange::revert).collect();
            let applied = history_applied_tag_changes(&mv, true, true, Some(&info));
            assert_eq!(applied, copies, "move, {count} children");
        }
    }

    /// #3429: after a cancellation no row names the files whose turn did not come, so nothing is
    /// applied under a merged folder; what is in the record is. Fails when: a cancellation is handled
    /// like a failure, or the result of the job is not told apart.
    #[test]
    fn canceled_copy_redo_does_not_tag_a_merged_item() {
        use crate::domain::error::AppError;
        let (entry, [.., other]) = copy_dir_entry_with_children();
        let end = JobEnd::of::<()>(&Err(AppError::OperationCancelled));
        assert_eq!(
            history_applied_tag_changes(&entry, false, end, Some(&copy_redo_merged_info())),
            vec![other]
        );
        assert_eq!(
            JobEnd::of::<()>(&Err(AppError::ItemsNotTransferred(Default::default()))),
            JobEnd::Failed
        );
        assert_eq!(JobEnd::of(&Ok(())), JobEnd::Success);
    }

    /// #2527 (self-review medium): A Redo that descended adjusts the permissions per child and
    /// puts the notes from before the adjustment in the results under the source key of the child.
    /// If they are not carried over to the expanded record, the permissions of the children are
    /// not restored by the next `Z`. The note of the folder that was descended into (on the record
    /// side) and the notes of the children that were not expanded are not carried over.
    #[test]
    fn move_redo_descended_carries_the_children_acl_snapshots() {
        let snapshot = |p: PathBuf| crate::domain::acl::AclSnapshot {
            path: p,
            acl: Vec::new(),
            protected: true,
        };
        let mut entry = move_dir_entry();
        let OperationRecord::Move { acl_snapshots, .. } = &mut entry.record else {
            panic!("a Move should be returned");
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
            panic!("a Move should be returned");
        };
        let paths: Vec<&PathBuf> = acl_snapshots.iter().map(|s| &s.path).collect();
        assert_eq!(paths, vec![&move_dir_src().join("x.txt")]);
    }

    // ─── #2366 The intent that the Undo / Redo of a rename passes to the FS ──

    /// Runs `record` through `perform_undo` / `perform_redo` and returns the intent that the file
    /// system's `rename_batch` received. A single rename is also run by `RenameJob` as one
    /// `rename_batch` item, so it is visible at the same observation point.
    fn intents_after(
        record: impl FnOnce(Arc<MockFileSystem>) -> OperationRecord,
        redo: bool,
    ) -> Vec<crate::domain::file_system::RenameIntent> {
        let (mut state, _cfg) = make_window_state();
        let window = HWND(std::ptr::null_mut());
        state.services.job_manager = Some(JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        // The pre-submission check (`targets_present`) looks at whether the target exists, so the
        // paths that appear in the record are put in place.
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
            "the rename job from the Undo / Redo",
        );
        fs.rename_batch_intents()
    }

    /// #2366: The revert of an Undo uses `RestoreName` (a name that really existed before the
    /// rename; it is not rejected even if it is an abnormal name), and a Redo uses `NewName`.
    /// Passing `NewName` to `submit_reverse` fails the validation of the restore destination every
    /// time.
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

    /// #2366: Batch rename is the same (Undo uses `RestoreName`, Redo uses `NewName`).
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

    // ─── #703 Integration tests of the in-flight guard of perform_undo/perform_redo ──

    /// Builds the minimal `WindowState` for calling `perform_undo`/`perform_redo`.
    /// A heavyweight constructor that follows the `TestSetup` of the `command_handler` tests. The
    /// temporary files are held by the caller because the real config store must stay alive for
    /// the duration of the test.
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
        // While an in-flight Undo job exists, even if an executable (Ready) record is at the top,
        // `perform_undo` returns immediately at the guard and changes neither the stacks nor
        // pending (#561/#703). If the early return of the guard is removed, classify returns Ready
        // and undo_stack.pop() runs, so the assert on the `undo_stack` length below fails
        // (regression detection).
        let (mut state, _cfg) = make_window_state();
        let window = HWND(std::ptr::null_mut());

        // Put a record that is judged Ready (a Rename on a local file system with new_path
        // present) at the top.
        state
            .ui
            .undo
            .undo_stack
            .push(rename_rec(local_with(vec!["C:\\new.txt"])).into());
        // Register an in-flight Undo job in pending (the trigger of the guard).
        state.ui.undo.pending.insert(
            JobId::from_raw(700),
            JobHistoryContext::Undo(opaque().into()),
        );

        UndoController::perform_undo(&mut state, window);

        assert_eq!(
            state.ui.undo.undo_stack.len(),
            1,
            "the guard makes it a no-op, so undo_stack is not popped"
        );
        assert_eq!(
            state.ui.undo.pending.len(),
            1,
            "no new job is submitted and pending stays at the one in-flight job"
        );
    }

    #[test]
    fn perform_redo_is_noop_while_history_job_in_flight() {
        // Symmetric with perform_undo. While an in-flight history job exists, `perform_redo` also
        // returns immediately at the guard and changes neither redo_stack nor pending
        // (#561/#703). Removing the guard makes redo_stack.pop() run and the test fail.
        let (mut state, _cfg) = make_window_state();
        let window = HWND(std::ptr::null_mut());

        // A record that is judged Ready (Redo refers to old_path, so a Rename with old_path
        // present).
        state
            .ui
            .undo
            .redo_stack
            .push(rename_rec(local_with(vec!["C:\\old.txt"])).into());
        // Register an in-flight Redo job in pending (the trigger of the guard).
        state.ui.undo.pending.insert(
            JobId::from_raw(701),
            JobHistoryContext::Redo(opaque().into()),
        );

        UndoController::perform_redo(&mut state, window);

        assert_eq!(
            state.ui.undo.redo_stack.len(),
            1,
            "the guard makes it a no-op, so redo_stack is not popped"
        );
        assert_eq!(
            state.ui.undo.pending.len(),
            1,
            "no new job is submitted and pending stays at the one in-flight job"
        );
    }

    /// #1427: The Undo of a duplicate sends **every** created item to the Recycle Bin.
    ///
    /// Changing it to delete only the first item, or only the last one, turns this red. In the
    /// days of a single duplicate, the Undo of `Create` deleted one item, so an implementation
    /// that does not count the items would still be green.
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
            "the delete job from the Undo of a duplicate",
        );
        let deleted = fs
            .get_calls()
            .into_iter()
            .find_map(|c| match c {
                crate::tests::mocks::file_system_mock::CallLog::DeleteItems(paths) => Some(paths),
                _ => None,
            })
            .expect("a delete job should be submitted");
        assert_eq!(
            deleted,
            created.iter().map(PathBuf::from).collect::<Vec<_>>(),
            "send every created item to the Recycle Bin"
        );
    }

    // ─── Batch change of attributes / timestamps (#939) ──────────────────────

    fn attr_item(path: &str, old: u32, new: u32) -> AttrChangeItem {
        AttrChangeItem {
            path: PathBuf::from(path),
            old_attributes: old,
            new_attributes: new,
        }
    }

    /// Undo/Redo builds the job with `old ^ new` (the bits that were changed) as the mask (#1464).
    /// This is so that bits outside the mask (for example the encryption bit E that was set
    /// externally later) are not overwritten with the value of the old record.
    #[test]
    fn attr_undo_redo_entries_carry_changed_bits_as_mask() {
        const H: u32 = 0x2;
        const E: u32 = 0x4000;
        // An operation that set hidden (old: 0 → new: H).
        let it = attr_item("C:\\a.txt", 0, H);
        assert_eq!(it.undo_entry(), (PathBuf::from("C:\\a.txt"), 0, H));
        assert_eq!(it.redo_entry(), (PathBuf::from("C:\\a.txt"), H, H));
        // E was not touched, so it is not in the mask.
        assert_eq!(it.undo_entry().2 & E, 0);
        assert_eq!(it.redo_entry().2 & E, 0);
    }

    /// Attributes are reversible as long as the target is not empty. Not **aligning** this with
    /// the timestamp side (#1621) is intentional.
    ///
    /// The old attributes are always a measured value (the `dwFileAttributes` of the enumeration),
    /// and `FILE_ATTRIBUTE_NORMAL` (0x80) is set, so they are never 0
    /// (`local_filesystem::tests::enumerated_attributes_are_never_zero`). Moreover, an Undo that
    /// writes back 0 is also a real change, "clear all attributes", and is not a silent no-op like
    /// on the timestamp side. So there is no room to add a check for "is the old value empty".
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
            "old attributes of 0 are also a real change that clears all attributes, so it stays reversible (not aligned with the timestamp side)"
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

    /// #1621: The reversibility condition is not just "the target is not empty"; it also requires
    /// that **the old value of the kind that was changed exists**.
    ///
    /// If an item without an old value were regarded as reversible, the Undo would be
    /// `update_timestamps(None, None, None)`, i.e. a no-op that counts as a success, and only the
    /// history would advance one step without any failure or error (to the user it looks like
    /// "undone"). The old value of a kind that was not changed is not needed (the job just leaves
    /// it as is and there is nothing to restore).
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
            "reversible if the old value of the changed kind exists (created/accessed may be None if unchanged)"
        );

        assert!(
            !ts_record(vec![ts_item(
                "C:\\a.txt",
                FileTimestamps::default(),
                changed_modified,
            )])
            .is_undoable(),
            "not reversible without an old value (the shape of an item for which GD does not return modifiedTime)"
        );

        assert!(
            !ts_record(vec![]).is_undoable(),
            "not reversible when the target is empty (#939)"
        );
    }

    /// #1621: The check applies to each of the 3 kinds. If the old value is missing for even one
    /// kind, it is not regarded as reversible.
    ///
    /// Even on a local file system, `read_timestamps` has the contract of returning `None` only
    /// for "the kinds that cannot be obtained", so a shape where only the creation/access time is
    /// missing can occur.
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

        assert!(
            rec(full_old).is_undoable(),
            "reversible if all 3 kinds have old values"
        );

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
                "must not be regarded as reversible when the old value of {kind} is missing"
            );
        }
    }

    /// #1621: If the old value is missing for even one item, **the whole operation** is not
    /// reversible.
    ///
    /// Dropping only the item with the missing value and reverting the rest would be as
    /// dishonest as a no-op, in that it silently leaves part of it behind. The record itself
    /// remains, so the strict reverse order is kept, and `Z` answers "Cannot undo".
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
            "reversible if every item has an old value"
        );

        assert!(
            !ts_record(vec![
                ts_item("C:\\a.txt", with_old, new),
                ts_item("C:\\b.txt", FileTimestamps::default(), new),
            ])
            .is_undoable(),
            "not reversible as a whole if even 1 of the 2 items lacks an old value"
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
            let (_, paths) = target_paths(&rec, dir).expect("a bulk change returns target paths");
            assert_eq!(paths, expected);
        }
    }

    /// The results of a bulk change that ended in failure or cancellation. The job carries the
    /// paths that could be applied and returns `clean` as false (`write_applied_subset`).
    fn failed_info(paths: &[&str]) -> TransferUndoInfo {
        TransferUndoInfo {
            clean: false,
            ..applied_info(paths)
        }
    }

    /// The results when every item could be applied (`TransferUndoInfo`). A bulk change carries
    /// them as `(path, path)` pairs.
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
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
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

        // A successful Forward → promoted to undo_stack (a real record, not an Opaque).
        let fwd = JobId::from_raw(940);
        s.pending
            .insert(fwd, JobHistoryContext::ForwardBulkChange(rec));
        s.apply_completion(fwd, true, Some(applied_info(&["C:\\a.txt"])), Vec::new());
        assert_eq!(s.undo_stack.len(), 1);
        assert!(matches!(
            s.undo_stack.last().map(|e| &e.record),
            Some(OperationRecord::SetAttributes { .. })
        ));

        // A successful Undo → moves to redo_stack.
        let undo_id = JobId::from_raw(941);
        let popped = s.undo_stack.pop().unwrap();
        s.pending.insert(undo_id, JobHistoryContext::Undo(popped));
        s.apply_completion(undo_id, true, None, Vec::new());
        assert!(s.undo_stack.is_empty());
        assert_eq!(s.redo_stack.len(), 1);

        // A successful Redo → goes back to undo_stack.
        let redo_id = JobId::from_raw(942);
        let popped = s.redo_stack.pop().unwrap();
        s.pending.insert(redo_id, JobHistoryContext::Redo(popped));
        s.apply_completion(redo_id, true, None, Vec::new());
        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn bulk_change_records_only_applied_subset_on_partial_failure() {
        // The case where 3 items were submitted and only 2 could be applied before it failed.
        // **Even on failure**, only the 2 applied items are recorded. If nothing were recorded,
        // the partial change would not remain in the history and the next Undo would undo the
        // operation before it, and if all 3 were recorded, a Redo would also change the item that
        // was never applied (#939).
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

        assert_eq!(
            s.undo_stack.len(),
            1,
            "record the applied items even on failure"
        );
        match s.undo_stack.last().map(|e| &e.record) {
            Some(OperationRecord::SetAttributes { items, .. }) => {
                let paths: Vec<&PathBuf> = items.iter().map(|i| &i.path).collect();
                assert_eq!(
                    paths,
                    vec![&PathBuf::from("C:\\a.txt"), &PathBuf::from("C:\\b.txt")],
                    "narrowed to the 2 items that could be applied"
                );
            }
            other => panic!("unexpected record: {}", other.is_some()),
        }
    }

    #[test]
    fn bulk_change_records_nothing_when_no_item_applied() {
        // If no item could be applied there is no real change, so nothing is recorded (an older
        // Undo is not blocked).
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
        // Even when canceled partway (a completion that does not count as a success), the applied
        // items can be undone (#939).
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let rec = OperationRecord::SetAttributes {
            fs,
            items: vec![attr_item("C:\\a.txt", 0, 1), attr_item("C:\\b.txt", 0, 1)],
        };
        let mut s = UndoState::default();
        // The existing Redo series is invalidated by the new forward change.
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(952);
        s.pending
            .insert(id, JobHistoryContext::ForwardBulkChange(rec));

        s.apply_completion(id, false, Some(applied_info(&["C:\\a.txt"])), Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.undo_stack[0].is_undoable());
        assert!(
            s.redo_stack.is_empty(),
            "there was a real change, so the Redo stack is invalidated"
        );
    }

    /// The paths of the items held by a bulk change record (`SetAttributes` /
    /// `UpdateTimestamps`).
    fn bulk_change_paths(record: &OperationRecord) -> Vec<PathBuf> {
        match record {
            OperationRecord::SetAttributes { items, .. } => {
                items.iter().map(|i| i.path.clone()).collect()
            }
            OperationRecord::UpdateTimestamps { items, .. } => {
                items.iter().map(|i| i.path.clone()).collect()
            }
            OperationRecord::RotateImages { items, .. } => items.clone(),
            _ => panic!("not a bulk change record"),
        }
    }

    /// Bulk change records of attributes, timestamps and rotation with the three items a / b / c.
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
            // The rotation of images (#2016) is split by the same "(p, p) of the paths that could
            // be applied".
            OperationRecord::RotateImages {
                fs: Arc::new(MockFileSystem::new(vec![])),
                items: paths.iter().map(PathBuf::from).collect(),
                turn: crate::application::image_rotate::QuarterTurn::Clockwise,
            },
        ]
    }

    /// The forward record of the rotation of images (#2016): narrowed to the items that could be
    /// rotated, and the direction is kept as it is. Nothing is pushed if no item could be rotated.
    /// Fails when: the Undo rotates back even items that could not be rotated losslessly and were
    /// left untouched, or the direction is dropped.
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
            _ => panic!("no rotation record was pushed"),
        }
        assert!(s.undo_stack[0].is_undoable());

        let mut s = UndoState::default();
        let id = JobId::from_raw(2017);
        s.pending
            .insert(id, JobHistoryContext::ForwardBulkChange(rec));
        s.apply_completion(id, true, Some(applied_info(&[])), Vec::new());
        assert!(
            s.undo_stack.is_empty(),
            "do not push if no item could be rotated"
        );
    }

    /// The Undo / Redo of a rotation splits by the results **even when it returns success**
    /// (self-review M1). An item that did not rotate because its orientation tag or format was
    /// changed externally is not counted as a failure, and moving the whole record would put the
    /// item that was not rotated in the record on the other side. Fails when: it returns `Whole`
    /// on success.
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
                panic!("split by the results even on success (undo = {undo})");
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

    /// The write-back is a `ReplaceFileW` onto the real file, so only a record on a local file
    /// system is reversible.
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
        // #2675: If the Undo / Redo of a bulk change fails only on b and a and c could be applied,
        // a and c go to the other side and b stays on the original side. Putting the whole record
        // back on the original side would leave the a and c that moved in no record.
        let info = failed_info(&["C:\\a.txt", "C:\\c.txt"]);
        for record in bulk_change_records_abc() {
            for undo in [true, false] {
                let entry = HistoryEntry::from(record.clone());
                let HistoryOutcome::Partial { done, rest } =
                    split_history_outcome(&entry, undo, false, Some(&info))
                else {
                    panic!("a partial failure is split (undo = {undo})");
                };
                assert_eq!(
                    bulk_change_paths(&done.record),
                    vec![PathBuf::from("C:\\a.txt"), PathBuf::from("C:\\c.txt")],
                    "a and c, which could be applied, go to the other side (undo = {undo})"
                );
                assert_eq!(
                    bulk_change_paths(&rest.record),
                    vec![PathBuf::from("C:\\b.txt")],
                    "b, which failed, stays on the original side (undo = {undo})"
                );
            }
        }
    }

    #[test]
    fn bulk_change_undo_redo_failure_with_none_or_all_done_is_unchanged_or_whole() {
        // With 0 items the whole record stays on the original side (`Unchanged`), as before, and
        // with every item the whole record goes to the other side (`Whole`).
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
                    "0 items is Unchanged (undo = {undo})"
                );
                assert!(
                    matches!(
                        split_history_outcome(&entry, undo, false, Some(&all)),
                        HistoryOutcome::Whole
                    ),
                    "every item is Whole (undo = {undo})"
                );
            }
        }
    }

    #[test]
    fn bulk_change_partial_undo_redo_moves_done_across_stacks() {
        // #2675: If a Redo succeeds only in part, the items that were redone are pushed to the
        // Undo stack, and the next `Z` undoes them instead of the operation before. A partial
        // success of an Undo is symmetric: the items that were reverted go to the Redo.
        let info = failed_info(&["C:\\a.txt", "C:\\c.txt"]);
        for record in bulk_change_records_abc() {
            // A partial success of the Redo.
            let mut s = UndoState::default();
            s.undo_stack.push(opaque().into()); // An operation before the bulk change.
            let id = JobId::from_raw(2675);
            s.pending.insert(
                id,
                JobHistoryContext::Redo(HistoryEntry::from(record.clone())),
            );
            s.apply_completion(id, false, Some(info.clone()), Vec::new());
            assert_eq!(
                s.undo_stack.len(),
                2,
                "the items that were redone go to the top of the Undo stack"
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

            // A partial success of the Undo.
            let mut s = UndoState::default();
            let id = JobId::from_raw(2676);
            s.pending
                .insert(id, JobHistoryContext::Undo(HistoryEntry::from(record)));
            s.apply_completion(id, false, Some(info.clone()), Vec::new());
            assert_eq!(
                s.redo_stack.len(),
                1,
                "the items that were reverted go to the Redo stack"
            );
            assert_eq!(
                bulk_change_paths(&s.redo_stack[0].record),
                vec![PathBuf::from("C:\\a.txt"), PathBuf::from("C:\\c.txt")]
            );
            assert_eq!(
                s.undo_stack.len(),
                1,
                "the items that could not be reverted stay on the Undo stack"
            );
            assert_eq!(
                bulk_change_paths(&s.undo_stack[0].record),
                vec![PathBuf::from("C:\\b.txt")]
            );
        }
    }

    // ─── #1079 New file creation (the record is finalized on completion) ─────

    fn pending_create(fs: Arc<dyn FileSystem>) -> PendingCreateFile {
        PendingCreateFile {
            fs,
            parent: PathBuf::from("C:\\dir"),
            base_name: "New File".to_string(),
        }
    }

    /// The results `(parent directory, real path of the created item)` that the job carried.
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
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
        }
    }

    /// Even after the resolution of a unique name has moved to the worker thread, the Undo must be
    /// able to identify the created item (a requirement of #541). What identifies it is not a
    /// composed path but **the real path that the file system returned**.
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
                assert_eq!(
                    name, "New File (2)",
                    "the name for Redo comes from the real path"
                );
                assert!(
                    matches!(kind, CreateKind::File { parent } if parent == &PathBuf::from("C:\\dir"))
                );
            }
            _ => panic!("a Create should be returned"),
        }
        assert!(
            rec.is_undoable(),
            "a creation on a local file system should be undoable"
        );
    }

    /// On ID-based clouds (Box/GD) the real path is an ID. The old implementation, which composed
    /// the path with `dir.join(name)`, recorded the invalid path `box://0\New File` (#774 /
    /// #1079).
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
                unarrived: Vec::new(),
                exact_sent_dirs: Default::default(),
                arrived_names: Default::default(),
                partly_arrived: Vec::new(),
                merged_arrivals: Vec::new(),
                renamed_below: Default::default(),
                gone_sources: Vec::new(),
            }),
        );
        match &rec {
            OperationRecord::Create { created, .. } => {
                assert_eq!(created, &PathBuf::from("box://12345"));
            }
            _ => panic!("a Create should be returned"),
        }
    }

    /// If the results cannot be obtained, the created item cannot be identified, so it stays an
    /// `Opaque`. **The record is not dropped** — dropping it would leave a hole in the history and
    /// the next `Z` would undo the operation before it.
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
        assert!(
            s.redo_stack.is_empty(),
            "a forward operation invalidates the Redo series"
        );
    }

    /// When a Redo (recreation) ends up under another name, the `created` of the record must
    /// follow (#1079).
    ///
    /// If the user created a same-name file between the Undo and the Redo, the resolution of the
    /// unique name is on the job side, so what gets created is `New File (2)`. Without following
    /// it, the next `Z` would send **the user's file** to the Recycle Bin.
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

        // The recreation avoided the existing "New File" and produced "New File (2)".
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
            _ => panic!("a Create should be returned"),
        }
    }

    /// A completion that carries no results must not lose the Redo record. Dropping it to an
    /// `Opaque` would make an Undo target that is still alive disappear from the history.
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
            _ => panic!("the original Create should be kept"),
        }
    }

    /// If the creation fails there is no created item, so nothing is pushed (`Z` does not go to
    /// delete a path that does not exist).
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

    // ─── Virtual Trash (#1434) ────────────────────────────────────────

    /// A completion notification of a deletion carrying the results of set-aside.
    /// `virtual_trashed` is `(original path, set-aside destination)`.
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

    /// Even for a deletion on a file system without Recycle Bin capability, the items that could
    /// be set aside become a reversible record, and the record is narrowed to the items that
    /// could be set aside. Fails when: the material of the set-aside is discarded (not
    /// undoable), or every submitted item is carried.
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
            _ => panic!("expected a Delete that holds the set-aside material"),
        }
        assert!(
            rec.is_undoable(),
            "the set-aside items can be reverted even without Recycle Bin capability"
        );
    }

    /// An item that was [Skip]ped in the return transfer (which returns success) stays on the Undo
    /// side, and only the items that were reverted move to the Redo side. Fails when: the whole
    /// record is moved (the remaining items could no longer be undone).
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
            panic!("expected a split into the reverted part and the rest");
        };
        let paths_of = |e: &HistoryEntry| match &e.record {
            OperationRecord::Delete {
                paths,
                virtual_trash: Some(v),
                ..
            } => (paths.clone(), v.items.len()),
            _ => panic!("expected it to stay a Delete"),
        };
        assert_eq!(paths_of(&done), (vec![PathBuf::from("/r/a.txt")], 1));
        assert_eq!(paths_of(&rest), (vec![PathBuf::from("/r/b.txt")], 1));
    }

    /// The pre-submission existence check is done at the **set-aside destination** (the record of
    /// a set-aside unit that was cleaned up after expiring is discarded). Fails when: the check is
    /// made on the original file system (the remote one), or is not made.
    #[test]
    fn virtual_delete_undo_checks_the_trash_copy_on_the_local_fs() {
        let remote: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let local: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let rec = virtual_delete_record(
            remote,
            local.clone(),
            &[("/r/a.txt", "C:\\vt\\e\\0\\a.txt")],
        );
        let (fs, paths) = target_paths(&rec, HistoryDirection::Undo).expect("a target to check");
        assert!(
            Arc::ptr_eq(fs, &local),
            "check on the file system of the set-aside destination"
        );
        assert_eq!(paths, vec![PathBuf::from("C:\\vt\\e\\0\\a.txt")]);
        assert!(
            !targets_present(&rec, HistoryDirection::Undo),
            "missing if it is not at the set-aside destination"
        );
    }

    /// `Z` submits a job that reverts from the set-aside destination to the original location.
    /// Fails when: it is routed to the shell's `restore_items`, or nothing is submitted.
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
            "the revert from the set-aside destination",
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
            "it is not routed to the shell's restore"
        );
    }

    /// A revert that landed under another name ([Keep both]) re-points the target of the Redo to
    /// **the path where it landed** and moves it to the Redo side. Fails when: it is moved with
    /// the original path (the existing entity the user left).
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
            panic!("expected it to move to the Redo side with the re-pointed record");
        };
        match &done.record {
            OperationRecord::Delete { paths, names, .. } => {
                assert_eq!(paths, &vec![PathBuf::from("/r/a~1.txt")]);
                assert_eq!(names, &vec!["a~1.txt".to_string()]);
            }
            _ => panic!("expected it to stay a Delete"),
        }
    }

    /// #3492: the Undo of a move, and the Redo of a move, a copy and a duplicate, of 300 folders with
    /// one tagged file each, half of them gone. Fails when: the rows are gone through once for each
    /// item, or every change is compared with every row.
    #[test]
    fn history_steps_with_many_gone_files_compare_a_linear_number_of_times() {
        const COUNT: usize = 300;
        let items: Vec<(PathBuf, PathBuf)> = (0..COUNT)
            .map(|i| (format!("C:\\S\\d{i}").into(), format!("D:\\T\\d{i}").into()))
            .collect();
        let back = items.iter().map(|(s, d)| (d.clone(), s.clone())).collect();
        let step = |record: &OperationRecord, undo: bool| {
            let moves = matches!(record, OperationRecord::Move { .. });
            let mut info = renamed_info(0, true);
            info.items = if undo {
                Vec::clone(&back)
            } else {
                items.clone()
            };
            let gone: Vec<(PathBuf, bool)> = info.items[..COUNT / 2]
                .iter()
                .map(|(sent, _)| (sent.join("x.txt"), false))
                .collect();
            let entry = HistoryEntry {
                meta: EntryMeta::default(),
                record: record.clone(),
                tag_changes: items
                    .iter()
                    .map(|(src, dest)| {
                        let to = path_key(&dest.join("x.txt"));
                        let tags = Vec::new();
                        match moves {
                            true => TagKeyChange::Moved {
                                from: path_key(&src.join("x.txt")),
                                to,
                                tags,
                            },
                            false => TagKeyChange::Copied { to, tags },
                        }
                    })
                    .collect(),
                tag_spans: Some(vec![1; COUNT]),
            };
            let info = with_gone(info, &gone);
            let (compared, applied) = tag_follow::comparisons::during(|| {
                history_applied_tag_changes(&entry, undo, true, Some(&info))
            });
            assert_eq!(applied, entry.tag_changes[COUNT / 2..]);
            assert!(compared <= 4 * COUNT, "{compared}");
        };
        let mut moved = move3(Vec::new(), None).record;
        let mut copied = copy3(Vec::new(), None).record;
        for record in [&mut moved, &mut copied] {
            let (OperationRecord::Move { items: of, .. } | OperationRecord::Copy { items: of, .. }) =
                record
            else {
                unreachable!()
            };
            of.clone_from(&items);
        }
        let duplicated = OperationRecord::Duplicate {
            fs: local_fs(),
            items: items
                .iter()
                .map(|(src, dest)| {
                    dup_record_item(&src.to_string_lossy(), "d", &dest.to_string_lossy())
                })
                .collect(),
        };
        step(&moved, true);
        for record in [&moved, &copied, &duplicated] {
            step(record, false);
        }
    }

    /// #3492 (self-review): the path of a cloud item is a URL (`https://…`, `gdrive://…`), which is no
    /// longer one after it is put together from its components. The Redo of a copy from there leaves out
    /// a gone file all the same, also one that the record notes under another name. Fails when: the item
    /// that a row is under is looked up by its URL only.
    #[test]
    fn a_copy_redo_from_a_cloud_skips_files_gone_from_the_source() {
        let dest = PathBuf::from("D:\\T\\F");
        let copied = |name: &str| TagKeyChange::Copied {
            to: path_key(&dest.join(name)),
            tags: Vec::new(),
        };
        for (src, gone) in [
            (
                "https://contoso.sharepoint.com/sites/s/Docs/F",
                "https://contoso.sharepoint.com/sites/s/Docs/F/x.txt",
            ),
            (
                "https://www.dropbox.com/home/F",
                "https://www.dropbox.com/home/F/x.txt",
            ),
            ("gdrive://folder", "gdrive://file"),
        ] {
            let src = PathBuf::from(src);
            let mut entry = copy3(vec![copied("x.txt"), copied("y.txt")], Some(vec![2]));
            let OperationRecord::Copy {
                items,
                descendant_landings,
                ..
            } = &mut entry.record
            else {
                unreachable!()
            };
            *items = vec![(src.clone(), dest.clone())];
            if src.starts_with("gdrive://") {
                descendant_landings.insert(
                    src.clone(),
                    vec![crate::application::job_manager::DescendantLanding {
                        whole: false,
                        src: gone.into(),
                        dest: dest.join("x.txt"),
                        rel_dir: vec!["F".to_string()],
                    }],
                );
            }
            let mut info = renamed_info(0, true);
            info.items = vec![(src, dest.clone())];
            let info = with_gone(info, &[(gone.into(), true)]);
            assert_eq!(
                history_applied_tag_changes(&entry, false, true, Some(&info)),
                vec![copied("y.txt")],
                "{gone}"
            );
        }
    }

    /// PR #3496 review: a folder that arrived in part and whose arrivals are all noted is tagged by
    /// these, so the files gone from the source are not gone through for it. A second one, without the
    /// notes, still gets its own rows. Fails when: rows are made for a paired item, or the rows of one
    /// item go to another.
    #[test]
    fn a_partly_arrived_folder_with_noted_arrivals_does_not_go_through_the_gone_files() {
        const COUNT: usize = 50;
        let folder = |name: &str| {
            (
                PathBuf::from("C:\\S").join(name),
                PathBuf::from("D:\\T").join(name),
            )
        };
        let (noted, plain) = (folder("noted"), folder("plain"));
        let copied = |dest: &Path, name: &str| TagKeyChange::Copied {
            to: path_key(&dest.join(name)),
            tags: Vec::new(),
        };
        let partial = |(src, dest): &(PathBuf, PathBuf), paired| {
            crate::application::job_manager::PartialArrival {
                fs: crate::application::job_manager::SourceFs(local_fs()),
                src: src.clone(),
                dest: dest.clone(),
                merged: false,
                paired,
                descendants: if paired {
                    vec![crate::application::job_manager::DescendantLanding {
                        whole: false,
                        src: src.join("here.txt"),
                        dest: dest.join("here.txt"),
                        rel_dir: vec!["noted".to_string()],
                    }]
                } else {
                    Vec::new()
                },
            }
        };
        let gone: Vec<(PathBuf, bool)> = (0..COUNT)
            .map(|i| (noted.0.join(format!("{i}.txt")), false))
            .chain([(plain.0.join("0.txt"), false)])
            .collect();
        let mut entry = copy3(
            vec![
                copied(&noted.1, "0.txt"),
                copied(&noted.1, "here.txt"),
                copied(&plain.1, "0.txt"),
                copied(&plain.1, "here.txt"),
            ],
            Some(vec![2, 2]),
        );
        let OperationRecord::Copy { items, .. } = &mut entry.record else {
            unreachable!()
        };
        *items = vec![noted.clone(), plain.clone()];
        let mut info = renamed_info(0, false);
        info.partly_arrived = vec![partial(&noted, true), partial(&plain, false)];
        let info = with_gone(info, &gone);
        let (compared, applied) = tag_follow::comparisons::during(|| {
            history_applied_tag_changes(&entry, false, JobEnd::Failed, Some(&info))
        });
        assert_eq!(
            applied,
            vec![copied(&noted.1, "here.txt"), copied(&plain.1, "here.txt")]
        );
        assert!(compared < COUNT, "{compared}");
    }

    /// PR #3498 review: the Undo and the Redo of a move of 256 folders whose names differ only in case,
    /// from one folder that tells them apart into another one, or each into a folder of its own. Fails
    /// when: all items with the same location key are gone through for each change.
    #[test]
    fn history_steps_of_a_move_of_case_twins_compare_a_linear_number_of_times() {
        const COUNT: usize = 256;
        let twin = |i: usize| -> String {
            ('a'..='h')
                .enumerate()
                .map(|(bit, c)| {
                    if i >> bit & 1 == 1 {
                        c.to_ascii_uppercase()
                    } else {
                        c
                    }
                })
                .collect()
        };
        for apart in [false, true] {
            let items: Vec<(PathBuf, PathBuf)> = (0..COUNT)
                .map(|i| {
                    let dest = if apart { format!("d{i}") } else { twin(i) };
                    (
                        Path::new("C:\\S").join(twin(i)),
                        Path::new("D:\\T").join(dest),
                    )
                })
                .collect();
            let mut entry = HistoryEntry {
                meta: EntryMeta::default(),
                tag_changes: items
                    .iter()
                    .map(|(src, dest)| TagKeyChange::Moved {
                        from: path_key(&src.join("x.txt")),
                        to: path_key(&dest.join("x.txt")),
                        tags: Vec::new(),
                    })
                    .collect(),
                tag_spans: Some(vec![1; COUNT]),
                ..move3(Vec::new(), None)
            };
            let OperationRecord::Move { items: of, .. } = &mut entry.record else {
                unreachable!()
            };
            of.clone_from(&items);
            for undo in [false, true] {
                let mut info = renamed_info(0, true);
                info.items = items
                    .iter()
                    .cloned()
                    .map(|(src, dest)| if undo { (dest, src) } else { (src, dest) })
                    .collect();
                let (compared, applied) = tag_follow::comparisons::during(|| {
                    history_applied_tag_changes(&entry, undo, true, Some(&info))
                });
                assert_eq!(applied, entry.tag_changes);
                assert!(
                    compared <= 10 * COUNT,
                    "apart={apart} undo={undo} {compared}"
                );
            }
        }
    }

    /// #3495: the Undo and the Redo of a move of 300 folders with one tagged file each, which all
    /// arrive, or arrive in part with the file under another name. Fails when: every change is compared
    /// with every item, or the renamed files are gone through once for each item.
    #[test]
    fn history_steps_of_a_move_of_many_items_compare_a_linear_number_of_times() {
        use crate::application::job_manager::{DescendantLanding, PartialArrival, SourceFs};
        const COUNT: usize = 300;
        let items: Vec<(PathBuf, PathBuf)> = (0..COUNT)
            .map(|i| (format!("C:\\S\\d{i}").into(), format!("D:\\T\\d{i}").into()))
            .collect();
        let mut entry = HistoryEntry {
            meta: EntryMeta::default(),
            tag_changes: items
                .iter()
                .map(|(src, dest)| TagKeyChange::Moved {
                    from: path_key(&src.join("x.txt")),
                    to: path_key(&dest.join("x.txt")),
                    tags: Vec::new(),
                })
                .collect(),
            tag_spans: Some(vec![1; COUNT]),
            ..move3(Vec::new(), None)
        };
        let OperationRecord::Move { items: of, .. } = &mut entry.record else {
            unreachable!()
        };
        of.clone_from(&items);
        for undo in [false, true] {
            let carried: Vec<(PathBuf, PathBuf)> = items
                .iter()
                .cloned()
                .map(|(src, dest)| if undo { (dest, src) } else { (src, dest) })
                .collect();
            let step = |info: &TransferUndoInfo, end: JobEnd| {
                let (compared, applied) = tag_follow::comparisons::during(|| {
                    history_applied_tag_changes(&entry, undo, end, Some(info))
                });
                assert!(compared <= 10 * COUNT, "undo={undo} {end:?} {compared}");
                applied
            };

            let mut whole = renamed_info(0, true);
            whole.items = carried.clone();
            assert_eq!(step(&whole, JobEnd::Success), entry.tag_changes);

            let mut part = renamed_info(0, false);
            for (sent, arrival) in &carried {
                part.partly_arrived.push(PartialArrival {
                    fs: SourceFs(local_fs()),
                    src: sent.clone(),
                    dest: arrival.clone(),
                    merged: false,
                    paired: false,
                    descendants: Vec::new(),
                });
                let renamed = DescendantLanding {
                    whole: false,
                    src: sent.join("x.txt"),
                    dest: arrival.join("x~1.txt"),
                    rel_dir: vec!["d".to_string()],
                };
                part.renamed_below.insert(sent.clone(), vec![renamed]);
            }
            let want: Vec<TagKeyChange> = carried
                .iter()
                .map(|(_, arrival)| {
                    let copied = copied_at(&arrival.join("x~1.txt"));
                    if undo { copied.revert() } else { copied }
                })
                .collect();
            assert_eq!(step(&part, JobEnd::Failed), want, "undo={undo}");
        }
    }

    /// #3497: the Undo and the Redo of a move and a batch rename, and the Redo of a copy and a
    /// duplicate, of 256 items with one tag change each that all land elsewhere: under another name,
    /// also where the names differ only in case and where the spans of the changes are lost, or with
    /// another ID or handle in a cloud. Fails when: every change is compared with every landing.
    #[test]
    fn history_steps_that_land_elsewhere_compare_a_linear_number_of_times() {
        use crate::application::batch_rename::RenamedEntry;
        use crate::application::job_manager::DescendantLanding;
        const COUNT: usize = 256;
        let twin = |i: usize| -> String {
            ('a'..='h')
                .enumerate()
                .map(|(bit, c)| match i >> bit & 1 {
                    1 => c.to_ascii_uppercase(),
                    _ => c,
                })
                .collect()
        };
        let key = |text: &str| {
            crate::domain::virtual_path::VirtualPath::from_string(text).to_canonical_url()
        };
        let moved = |from: String, to: String| TagKeyChange::Moved {
            from,
            to,
            tags: Vec::new(),
        };
        let step =
            |label: &str, entry: &HistoryEntry, undo: bool, info: &TransferUndoInfo, want| {
                let (compared, applied) = tag_follow::comparisons::during(|| {
                    history_applied_tag_changes(entry, undo, true, Some(info))
                });
                assert_eq!(applied, want, "{label}");
                assert!(compared <= 16 * COUNT, "{label}: {compared}");
            };
        let move_of = |items: &[(PathBuf, PathBuf)], changes: &[TagKeyChange], spans| {
            let mut entry = move3(changes.to_vec(), spans);
            let OperationRecord::Move { items: of, .. } = &mut entry.record else {
                unreachable!()
            };
            *of = items.to_vec();
            entry
        };

        for twins in [false, true] {
            let name = |i: usize| if twins { twin(i) } else { format!("d{i}") };
            let at = |parent: &str, i: usize| Path::new(parent).join(name(i));
            let other = |parent: &str, i: usize| Path::new(parent).join(format!("{} (2)", name(i)));
            let file = |top: PathBuf| path_key(&top.join("x.txt"));
            let items: Vec<(PathBuf, PathBuf)> = (0..COUNT)
                .map(|i| (at("C:\\S", i), at("D:\\T", i)))
                .collect();
            let changes: Vec<TagKeyChange> = items
                .iter()
                .map(|(src, dest)| moved(file(src.clone()), file(dest.clone())))
                .collect();
            for spans in [Some(vec![1; COUNT]), None] {
                let label = format!("twins={twins} spans={}", spans.is_some());
                let entry = move_of(&items, &changes, spans.clone());
                let mut info = renamed_info(0, true);
                info.items = (0..COUNT)
                    .map(|i| (at("D:\\T", i), other("C:\\S", i)))
                    .collect();
                let want: Vec<_> = (0..COUNT)
                    .map(|i| moved(file(other("C:\\S", i)), file(at("D:\\T", i))))
                    .collect();
                step(&format!("undo {label}"), &entry, true, &info, want);
                info.items = (0..COUNT)
                    .map(|i| (at("C:\\S", i), other("D:\\T", i)))
                    .collect();
                let want: Vec<_> = (0..COUNT)
                    .map(|i| moved(file(at("C:\\S", i)), file(other("D:\\T", i))))
                    .collect();
                step(&format!("redo {label}"), &entry, false, &info, want);

                let copied = |top: PathBuf| copied_at(&top.join("x.txt"));
                let mut entry = copy3(
                    items.iter().map(|(_, dest)| copied(dest.clone())).collect(),
                    spans,
                );
                let OperationRecord::Copy { items: of, .. } = &mut entry.record else {
                    unreachable!()
                };
                of.clone_from(&items);
                let want: Vec<_> = (0..COUNT).map(|i| copied(other("D:\\T", i))).collect();
                step(&format!("copy {label}"), &entry, false, &info, want);
            }

            // The twins are a numbered series: all copies of one source.
            let source = |i: usize| at("C:\\S", if twins { 0 } else { i });
            let copied = |top: PathBuf| copied_at(&top.join("x.txt"));
            let entry = HistoryEntry {
                meta: EntryMeta::default(),
                record: OperationRecord::Duplicate {
                    fs: local_fs(),
                    items: items
                        .iter()
                        .enumerate()
                        .map(|(i, (_, dest))| {
                            let mut item = dup_record_item(
                                &source(i).to_string_lossy(),
                                "d",
                                &dest.to_string_lossy(),
                            );
                            item.item.dest_dir =
                                crate::domain::virtual_path::VirtualPath::Physical("D:\\T".into());
                            item
                        })
                        .collect(),
                },
                tag_changes: items.iter().map(|(_, dest)| copied(dest.clone())).collect(),
                tag_spans: Some(vec![1; COUNT]),
            };
            let mut info = renamed_info(0, true);
            info.items = (0..COUNT).map(|i| (source(i), other("D:\\T", i))).collect();
            let want: Vec<_> = (0..COUNT).map(|i| copied(other("D:\\T", i))).collect();
            step(
                &format!("duplicate twins={twins}"),
                &entry,
                false,
                &info,
                want,
            );

            let renamed = |i: usize| format!("new {}", name(i));
            let in_d = |name: &str| Path::new("C:\\d").join(name);
            let entry = HistoryEntry {
                meta: EntryMeta::default(),
                record: OperationRecord::BatchRename {
                    fs: local_fs(),
                    undo: BatchRenameUndo {
                        entries: (0..COUNT)
                            .map(|i| RenamedEntry {
                                old_path: in_d(&name(i)),
                                old_name: name(i),
                                new_path: in_d(&renamed(i)),
                                new_name: renamed(i),
                            })
                            .collect(),
                    },
                },
                tag_changes: (0..COUNT)
                    .map(|i| moved(file(in_d(&name(i))), file(in_d(&renamed(i)))))
                    .collect(),
                tag_spans: Some(vec![1; COUNT]),
            };
            let mut info = renamed_info(0, true);
            info.items = (0..COUNT)
                .map(|i| (in_d(&renamed(i)), other("C:\\d", i)))
                .collect();
            let want: Vec<_> = (0..COUNT)
                .map(|i| moved(file(other("C:\\d", i)), file(in_d(&renamed(i)))))
                .collect();
            step(
                &format!("rename undo twins={twins}"),
                &entry,
                true,
                &info,
                want,
            );
            let landed = |i: usize| in_d(&format!("{} (2)", renamed(i)));
            info.items = (0..COUNT).map(|i| (in_d(&name(i)), landed(i))).collect();
            let want: Vec<_> = (0..COUNT)
                .map(|i| moved(file(in_d(&name(i))), file(landed(i))))
                .collect();
            step(
                &format!("rename redo twins={twins}"),
                &entry,
                false,
                &info,
                want,
            );
        }

        // Back to a cloud that goes by IDs: the files are the items, and the folders that the move
        // removed are made again.
        let local = |i: usize| PathBuf::from(format!("D:\\T\\f{i}.txt"));
        for scheme in ["gdrive", "box", "pcloud"] {
            let id = |n: usize| format!("{scheme}://{n}");
            let items: Vec<(PathBuf, PathBuf)> = (0..COUNT)
                .map(|i| (id(1000 + i).into(), local(i)))
                .collect();
            let forgotten = |n: usize| TagKeyChange::Forgotten {
                key: key(&id(n)),
                tags: Vec::new(),
            };
            let steps = |file: usize, folder: usize| -> Vec<TagKeyChange> {
                (0..COUNT)
                    .map(|i| moved(key(&id(file + i)), path_key(&local(i))))
                    .chain((0..COUNT).map(|i| forgotten(folder + i)))
                    .collect()
            };
            let mut entry = move_of(&items, &steps(1000, 3000), None);
            let OperationRecord::Move { removed_dirs, .. } = &mut entry.record else {
                unreachable!()
            };
            let rel_dir = |i: usize| vec![format!("d{i}")];
            *removed_dirs = (0..COUNT)
                .map(|i| RemovedDir {
                    path: id(3000 + i).into(),
                    rel_dir: rel_dir(i),
                })
                .collect();
            let mut info = renamed_info(0, true);
            info.items = (0..COUNT)
                .map(|i| (local(i), format!("{}", 2000 + i).into()))
                .collect();
            info.ensured_dirs = (0..COUNT)
                .map(|i| (rel_dir(i), format!("{}", 4000 + i).into()))
                .collect();
            step(scheme, &entry, true, &info, steps(2000, 4000));
        }

        // Back to MEGA: one folder with the tagged files below it, all with new handles.
        let handle = |top: &str, i: usize| format!("/{top}/F{i:07}");
        let tagged = |top: &str| -> Vec<TagKeyChange> {
            (0..COUNT)
                .map(|i| {
                    let at = key(&format!("mega://u@example.com{}", handle(top, i)));
                    moved(
                        at,
                        path_key(&Path::new("D:\\T\\F").join(format!("f{i}.txt"))),
                    )
                })
                .collect()
        };
        let folder = PathBuf::from("D:\\T\\F");
        let entry = move_of(
            &[("/DIRA0001".into(), folder.clone())],
            &tagged("DIRA0001"),
            Some(vec![COUNT]),
        );
        let mut info = renamed_info(0, true);
        info.items = vec![(folder.clone(), "/DIRB0001".into())];
        let below = (0..COUNT)
            .map(|i| DescendantLanding {
                whole: false,
                src: folder.join(format!("f{i}.txt")),
                dest: handle("DIRB0001", i).into(),
                rel_dir: vec!["F".to_string()],
            })
            .collect();
        info.descendant_items.insert(folder, below);
        step("mega", &entry, true, &info, tagged("DIRB0001"));
    }
}
