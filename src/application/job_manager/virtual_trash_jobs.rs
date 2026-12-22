//! Setting aside and restoring for the Virtual Trash (#1434).
//!
//! An ordinary delete of a storage location that has no Recycle Bin (an item for which
//! [`WritableFileSystem::supports_virtual_trash`] is true) is replaced by a **move** into a local
//! set-aside folder. The move itself is left to [`MoveJob`] — across file systems it is "copy →
//! delete the source for only what could be carried", and between locals it is the shell's move,
//! so partial failure, verification (#2621) and the handling of items whose source remained follow
//! the same conventions as a move. What this file holds is only **the container of a set-aside
//! unit** (the name, the manifest, the cleanup of expired ones) and reading the results of the
//! move as the results of a delete.
//!
//! # The shape of a set-aside unit
//!
//! ```text
//! <root>\<YYYYMMDD-HHMMSS-xxxxxxxx>\manifest.toml
//!                                  \0\<name>     ← one number per original parent folder
//!                                  \1\<name>
//! ```
//!
//! A number is allotted per parent because **the same name under different parents**, as in
//! search results, can then be deleted in one go. The number is passed as the move's `rel_dir` (the
//! subfolder made under the destination), so the move side does not change by even one line.
//!
//! # Rules that lean toward doing nothing
//!
//! - **If the limit is exceeded, not a single item is moved** ([`AppError::VirtualTrashTooLarge`]).
//!   The same when it could not be measured — a tree that cannot be measured would also stop at
//!   the same place midway while being carried.
//! - **Cleanup deletes only things whose name has the shape of a set-aside unit**
//!   ([`is_expired`]). Things the user put in the set-aside folder have names that do not parse as
//!   a set-aside unit, so they remain.
//! - A failure of the cleanup does not stop the delete (log only). The cleanup is not an operation
//!   the user asked for.
//!
//! # The copy variant (#3088)
//!
//! [`copy_into_virtual`] fills a set-aside unit of the same shape by **copying** instead of moving.
//! A folder sync uses it to keep the right-side versions its mirror is about to overwrite in
//! place: the right files stay where they are, and the unit can be restored from the restore
//! screen like any other (a restore onto the newer file goes through the normal conflict
//! question). It is all or nothing — a failure or cancellation discards the whole unit.
//!
//! [`WritableFileSystem::supports_virtual_trash`]: crate::domain::file_system::WritableFileSystem::supports_virtual_trash
//! [`is_expired`]: crate::domain::virtual_trash::is_expired

use super::file_op;
use super::jobs::{CopyJob, FileJob, JobContext, MoveJob};
use crate::domain::error::{AppError, summarize_names};
use crate::domain::file_system::{FileSystem, FileType, TransferSource, VecSink};
use crate::domain::fs_boundary_path::split_child;
use crate::domain::virtual_trash::{
    MANIFEST_FILE, Manifest, ManifestItem, VirtualTrashPolicy, entry_name, is_expired,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// `FILE_ATTRIBUTE_REPARSE_POINT`. What a link points to is not carried (a move moves the link
/// itself), so it is not counted in the size either.
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// The results of setting aside (returned by [`trash_into_virtual`]).
#[derive(Debug, Default)]
pub(super) struct VirtualTrashOutcome {
    /// `(original path, local path of the set-aside destination)` of the items that could be set
    /// aside. Only those whose source disappeared.
    pub trashed: Vec<(PathBuf, PathBuf)>,
    /// Whether there was a **folder** whose source deletion stopped midway. Part of what is under
    /// it is gone (the duplicate at the set-aside destination is the only copy), so the duplicate
    /// is not deleted but kept, and it is treated as an actual change.
    pub partial: bool,
}

/// Moves `paths` (all items of `fs`, targets of the Virtual Trash) into a set-aside unit.
///
/// The results are returned regardless of success or failure (the convention of delete jobs. Even
/// if it fails midway, what could be carried is already gone from the source).
pub(super) fn trash_into_virtual(
    ctx: &JobContext,
    policy: &VirtualTrashPolicy,
    fs: &Arc<dyn FileSystem>,
    paths: &[PathBuf],
    names: &[String],
    hwnd: Option<isize>,
) -> (VirtualTrashOutcome, Result<(), AppError>) {
    let none = VirtualTrashOutcome::default();
    // 1-3. The limit, the cleanup of expired units, and the container with its manifest.
    let (entry, mut manifest) = match begin_unit(ctx, policy, fs, paths, names) {
        Ok(v) => v,
        Err(e) => return (none, Err(e)),
    };
    let items = manifest.items.clone();

    // 4. The move. Items of the source FS go into the per-parent numbered folders.
    let sources: Vec<TransferSource> = paths
        .iter()
        .zip(names)
        .zip(&items)
        .flat_map(|((path, name), item)| {
            TransferSource::all_from(vec![path.clone()], vec![name.clone()], fs)
                .into_iter()
                .map(|s| s.with_rel_segments(vec![item.group.to_string()]))
        })
        .collect();
    let job = MoveJob {
        probe_sources: Vec::new(),
        items: sources,
        dest: entry.clone(),
        dest_fs: policy.local_fs.clone(),
        hwnd,
        // The set-aside destination is a private local folder, so the permissions stay at the OS
        // default.
        acl: Default::default(),
        // So that items come back with their original times when restored, the times of the
        // recreated folders are matched too.
        preserve_dir_timestamps: true,
        // It carries into a new container, so no collision occurs. If one does, lean toward
        // asking.
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: policy.verify,
    };
    let result = job.execute(ctx);
    let info = ctx.transfer_undo.borrow_mut().take();
    // The list of items that were not carried is the vocabulary of the move screen, so it is not
    // put into the completion notification of the delete. A failure is carried by `result`.
    ctx.transfer_report.borrow_mut().take();

    let mut outcome = VirtualTrashOutcome::default();
    let mut partial_marked = false;
    if let Some(info) = info {
        for (src, dest) in &info.items {
            if info.is_source_retained(fs.as_ref(), src) {
                // The deletion of the source failed. For a **file**, a single deletion either
                // succeeds or fails, so the source is intact and the duplicate at the set-aside
                // destination is not needed. A **folder** is different — the recursive delete of a
                // connection file system (`delete_recursive`) removes the children one by one, and
                // if it stops midway the top level remains. The remaining folder does not guarantee
                // that what is under it is unchanged, so the set-aside destination, which is the
                // only copy of the children that disappeared, is kept (it is not put into the undo
                // record: the folder remains at the original location, and restoring would become
                // a merge). If the kind is unknown, lean toward keeping.
                let is_dir = policy
                    .local_fs
                    .get_item(dest)
                    .map(|i| i.is_dir())
                    .unwrap_or(true);
                if is_dir {
                    log::warn!(
                        "Virtual Trash: keeping the set-aside destination of a folder whose source deletion stopped midway: {} -> {}",
                        src.display(),
                        dest.display()
                    );
                    outcome.partial = true;
                    if let Some(i) = paths.iter().position(|p| same_path(p, src)) {
                        manifest.items[i].partial = true;
                        partial_marked = true;
                    }
                } else {
                    discard_local(policy, std::slice::from_ref(dest));
                }
                continue;
            }
            // Put the source of the results back to the **spelling that was submitted**. A local
            // shell transfer returns a normalized spelling, so left as is the record
            // (`build_delete_record`) would not match the submitted items.
            match submitted_spelling(paths, src) {
                Some(path) => outcome.trashed.push((path.clone(), dest.clone())),
                None => log::warn!(
                    "Virtual Trash: ignoring results for a source that was not submitted: {}",
                    src.display()
                ),
            }
        }
    }
    if partial_marked {
        // Record in the manifest the folder whose source deletion stopped midway (#2714), so that
        // the restore screen can show "part of what is under it is gone". A failure does not stop
        // the delete.
        if let Err(e) = write_manifest(policy, &entry, &manifest) {
            log::warn!("Virtual Trash: failed to rewrite the manifest: {e}");
        }
    }
    if outcome.trashed.is_empty() && !outcome.partial {
        // A container for which not a single item could be set aside (together with the leftovers
        // written partway) is not kept. When the duplicate of a partially deleted folder is kept,
        // the container is kept with it (the manifest is the clue to the original location).
        discard_local(policy, std::slice::from_ref(&entry));
    }
    (outcome, result)
}

/// The first three steps shared by [`trash_into_virtual`] and [`copy_into_virtual`]: measure
/// against the limit, clean up expired units, and create the container with its manifest. Nothing
/// is carried before this returns.
fn begin_unit(
    ctx: &JobContext,
    policy: &VirtualTrashPolicy,
    fs: &Arc<dyn FileSystem>,
    paths: &[PathBuf],
    names: &[String],
) -> Result<(PathBuf, Manifest), AppError> {
    // 1. The limit. Measure it **before moving anything**.
    if !measure_within(fs.as_ref(), paths, policy.max_bytes, ctx)? {
        let limit = format!("{} MiB", policy.max_bytes / (1024 * 1024));
        return Err(AppError::VirtualTrashTooLarge {
            names: summarize_names(names.iter()),
            limit,
        });
    }

    // 2. Cleanup of expired ones. Finish it before creating the container (so as not to involve
    // this time's set-aside unit).
    purge_expired(policy, std::time::SystemTime::now());

    // 3. The container of the set-aside unit and the manifest.
    prepare_entry(policy, fs.as_ref(), paths, names)
}

/// **Copies** `paths` (all items of `fs`) into a new set-aside unit and returns the unit's path
/// (`None` when `paths` is empty). The sources are left untouched (#3088: the right-side versions
/// a mirror is about to overwrite are kept here before the in-place overwrite).
///
/// It is all or nothing. If the limit is exceeded nothing is created
/// ([`AppError::VirtualTrashTooLarge`]); if the copy fails, is cancelled, or not every path
/// landed, the whole unit is permanently deleted from the Virtual Trash folder and an error is
/// returned — the caller has changed nothing yet, so a half-filled unit would only mislead the
/// restore screen. `ctx` should be an inner context: its `transfer_undo` / `transfer_report` are
/// taken and cleared here.
pub(super) fn copy_into_virtual(
    ctx: &JobContext,
    policy: &VirtualTrashPolicy,
    fs: &Arc<dyn FileSystem>,
    paths: &[PathBuf],
    names: &[String],
    hwnd: Option<isize>,
) -> Result<Option<PathBuf>, AppError> {
    if paths.is_empty() {
        return Ok(None);
    }
    let (entry, manifest) = begin_unit(ctx, policy, fs, paths, names)?;
    let sources: Vec<TransferSource> = paths
        .iter()
        .zip(names)
        .zip(&manifest.items)
        .flat_map(|((path, name), item)| {
            TransferSource::all_from(vec![path.clone()], vec![name.clone()], fs)
                .into_iter()
                .map(|s| s.with_rel_segments(vec![item.group.to_string()]))
        })
        .collect();
    let job = CopyJob {
        probe_sources: Vec::new(),
        items: sources,
        dest: entry.clone(),
        dest_fs: policy.local_fs.clone(),
        hwnd,
        // The set-aside destination is a private local folder, so the permissions stay at the OS
        // default.
        acl: Default::default(),
        // So that items come back with their original times when restored.
        preserve_dir_timestamps: true,
        // It copies into a new container, so no collision occurs. If one does, lean toward
        // asking.
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: policy.verify,
    };
    let result = job.execute(ctx);
    let info = ctx.transfer_undo.borrow_mut().take();
    // With verification on, a content mismatch or an unreadable copy comes back as an unfinished
    // row while the source stays in `info`, so the report must be read, not discarded.
    let report = ctx.transfer_report.borrow_mut().take();
    let unverified = report.as_ref().map(unfinished_names).unwrap_or_default();

    let missing: Vec<&String> = paths
        .iter()
        .zip(names)
        .filter(|(path, _)| {
            !info
                .as_ref()
                .is_some_and(|i| i.items.iter().any(|(src, _)| same_path(src, path)))
        })
        .map(|(_, name)| name)
        .collect();
    let error = match result {
        Err(e) => Some(e),
        // The job said Ok but some path did not land: the unit would not hold every replaced
        // version, so it is not trusted. `ItemsNotTransferred` is the existing "these items were
        // not carried" error of the transfer jobs.
        Ok(()) if !missing.is_empty() => {
            Some(AppError::ItemsNotTransferred(summarize_names(missing)))
        }
        // The copy landed but did not pass verification (or part of it did not arrive): the
        // replaced version is not safely kept, so the unit is not trusted either.
        Ok(()) if !unverified.is_empty() => {
            Some(AppError::ItemsNotTransferred(summarize_names(&unverified)))
        }
        Ok(()) => None,
    };
    match error {
        Some(e) => {
            discard_local(policy, std::slice::from_ref(&entry));
            Err(e)
        }
        None => Ok(Some(entry)),
    }
}

/// The names of the rows a transfer left unfinished (a failed verification included). Empty means
/// nothing is known to be wrong with the copy.
pub(super) fn unfinished_names(
    report: &crate::application::job_manager::TransferReport,
) -> Vec<String> {
    report.unfinished.iter().map(|u| u.name.clone()).collect()
}

/// Permanently deletes a set-aside unit made by [`copy_into_virtual`] whose purpose is gone (the
/// sync stopped before overwriting anything). A failure is only logged.
pub(super) fn discard_set_aside_unit(policy: &VirtualTrashPolicy, entry: &Path) {
    discard_local(policy, &[entry.to_path_buf()]);
}

/// The spelling at submission time that corresponds to the source `src` of the results.
fn submitted_spelling<'a>(paths: &'a [PathBuf], src: &Path) -> Option<&'a PathBuf> {
    paths.iter().find(|p| same_path(p, src))
}

/// Whether two paths are the same after normalizing the spelling (the same rule as comparing
/// transfer results with each other).
fn same_path(a: &Path, b: &Path) -> bool {
    let normalize = crate::domain::virtual_path::normalize_path_buf;
    normalize(a) == normalize(b)
}

/// Whether the total size of `paths` is at most `limit`. Stops the scan as soon as it is exceeded
/// and returns `false`.
fn measure_within(
    fs: &dyn FileSystem,
    paths: &[PathBuf],
    limit: u64,
    ctx: &JobContext,
) -> Result<bool, AppError> {
    let mut total: u64 = 0;
    let mut pending: Vec<PathBuf> = Vec::new();
    for path in paths {
        let item = fs.get_item(path)?;
        if is_descendable(item.file_type, item.attributes) {
            pending.push(path.clone());
        } else {
            total = total.saturating_add(item.size);
        }
        if total > limit {
            return Ok(false);
        }
    }
    while let Some(dir) = pending.pop() {
        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        let mut sink = VecSink::default();
        fs.list_directory(&dir, &mut sink, Some(ctx.cancellation_token))?;
        for child in sink.items {
            match child.file_type {
                FileType::ParentDir => {}
                t if is_descendable(t, child.attributes) => pending.push(child.path),
                _ => total = total.saturating_add(child.size),
            }
            if total > limit {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Whether it is a folder to descend into and count the contents of (a link is not descended
/// into).
fn is_descendable(file_type: FileType, attributes: u32) -> bool {
    file_type == FileType::Directory && attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0
}

/// Creates the container of the set-aside unit and writes the manifest. The return value is the
/// path of the container and the manifest that was written (`items` is in the same order as
/// `paths`).
fn prepare_entry(
    policy: &VirtualTrashPolicy,
    fs: &dyn FileSystem,
    paths: &[PathBuf],
    names: &[String],
) -> Result<(PathBuf, Manifest), AppError> {
    let local = policy.local_fs.as_writable().ok_or(AppError::Unsupported)?;
    if !policy.local_fs.exists(&policy.root) {
        let (parent, name) = split_child(&policy.root);
        local.create_dir(&parent, &name, None)?;
    }
    let nonce: u32 = rand::random();
    let entry = local.create_dir(
        &policy.root,
        &entry_name(std::time::SystemTime::now(), nonce),
        None,
    )?;

    // The number per parent, with a further split when names would collide in the local folder.
    // Items with the same parent share a group, but a group is one local folder
    // `<unit>\<group>\`: two names that the local file system treats as the same (`a.txt` /
    // `A.txt` from a case-sensitive FS) would overwrite each other there, so such an item takes
    // the first group of its parent without a colliding name, or opens a new one.
    let equivalence = policy.local_fs.name_equivalence();
    // Per group: its parent and the name keys already assigned to it.
    let mut groups: Vec<(PathBuf, std::collections::HashSet<String>)> = Vec::new();
    let items: Vec<ManifestItem> = paths
        .iter()
        .zip(names)
        .map(|(path, name)| {
            let (parent, _) = split_child(path);
            let key = equivalence.name_key(name);
            let found = groups
                .iter()
                .position(|(p, keys)| *p == parent && !keys.contains(&key));
            let group = match found {
                Some(i) => {
                    groups[i].1.insert(key);
                    i
                }
                None => {
                    groups.push((parent, std::collections::HashSet::from([key])));
                    groups.len() - 1
                }
            };
            ManifestItem {
                group: group as u32,
                original: path.to_string_lossy().into_owned(),
                name: name.clone(),
                // The canonical location used to find the original FS again after a restart
                // (#2714).
                location: fs.item_location(path).map(|v| v.to_canonical_url()),
                partial: false,
            }
        })
        .collect();
    let manifest = Manifest {
        deleted_at: chrono::Utc::now().to_rfc3339(),
        // For displaying the original location (the URL of the connection target, etc.). Empty
        // for an FS that has none — the original path of each item is held by `items`.
        source: paths
            .first()
            .and_then(|p| fs.filesystem_location(p))
            .map(|l| l.to_string_lossy().into_owned())
            .unwrap_or_default(),
        items,
    };
    write_manifest(policy, &entry, &manifest)?;
    Ok((entry, manifest))
}

/// Writes the `manifest.toml` of `entry` (overwriting).
fn write_manifest(
    policy: &VirtualTrashPolicy,
    entry: &Path,
    manifest: &Manifest,
) -> Result<(), AppError> {
    let local = policy.local_fs.as_writable().ok_or(AppError::Unsupported)?;
    let text = manifest.to_toml()?;
    let mut w = local.open_write(&entry.join(MANIFEST_FILE), None, None, None)?;
    std::io::Write::write_all(&mut w, text.as_bytes())?;
    Ok(())
}

/// Permanently deletes the set-aside units whose retention period has passed. A failure is only
/// logged.
pub(super) fn purge_expired(policy: &VirtualTrashPolicy, now: std::time::SystemTime) {
    if policy.retention_days == 0 || !policy.local_fs.exists(&policy.root) {
        return;
    }
    let mut sink = VecSink::default();
    if let Err(e) = policy
        .local_fs
        .list_directory(&policy.root, &mut sink, None)
    {
        log::warn!("Virtual Trash: skipping the cleanup because the listing failed: {e}");
        return;
    }
    let expired: Vec<PathBuf> = sink
        .items
        .into_iter()
        .filter(|i| i.file_type == FileType::Directory)
        .filter(|i| is_expired(&i.name, now, policy.retention_days))
        .map(|i| i.path)
        .collect();
    discard_local(policy, &expired);
}

/// Permanently deletes things inside the set-aside folder. A failure is only logged.
fn discard_local(policy: &VirtualTrashPolicy, paths: &[PathBuf]) {
    discard(&policy.local_fs, paths);
}

/// The body of [`discard_local`] (also called from the restore job, which holds no policy).
fn discard(local_fs: &Arc<dyn FileSystem>, paths: &[PathBuf]) {
    if paths.is_empty() {
        return;
    }
    let Some(local) = local_fs.as_writable() else {
        return;
    };
    if let Err(e) = local.delete_items_permanently(paths, None, None, None, None) {
        log::warn!("Virtual Trash: cleanup failed: {e}");
    }
}

/// The job that restores items set aside in the Virtual Trash to their original location (the Undo
/// of a delete; #1434).
///
/// If the same delete also included items sent to the shell's Recycle Bin (when a fixed disk and a
/// shared folder were deleted together within one local FS), those are received as `shell_paths`
/// and handed to `restore_items` — the undo is one job for one operation (a single `Z` restores
/// both).
///
/// The restore copies per original parent with [`CopyJob`], and **permanently deletes by itself**
/// the set-aside destinations of what arrived. It is not a move because a move across file systems
/// deletes the source (the set-aside folder) with `delete_items_partial` = sending to the shell's
/// Recycle Bin — duplicates of the restored items would pile up in the OS Recycle Bin and look
/// like "things I do not remember deleting". **Unattended mode is not applied** (so that an undo
/// does not become a second destruction; the same as the Undo of a move). An item skipped because
/// of a collision remains at the set-aside destination. What could be restored is put into
/// `TransferUndoInfo::items` as `(landed path, set-aside destination)` (when it landed under a
/// different name it differs from the original path. The splitting of the record is looked up by
/// the set-aside destination, and the target of redo is re-pointed to the landed path).
pub struct RestoreVirtualTrashJob {
    /// `(original path, local path of the set-aside destination)`.
    pub items: Vec<(PathBuf, PathBuf)>,
    /// The FS of the original location.
    pub fs: Arc<dyn FileSystem>,
    /// The FS of the set-aside destination (local).
    pub local_fs: Arc<dyn FileSystem>,
    /// The paths inside the Recycle Bin of the items sent to the shell's Recycle Bin by the same
    /// delete.
    pub shell_paths: Vec<PathBuf>,
    pub hwnd: Option<isize>,
}

impl FileJob for RestoreVirtualTrashJob {
    fn op_type(&self) -> usize {
        file_op::RESTORE_ITEMS
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let mut changed_any = false;
        let mut first_err: Option<AppError> = None;
        // Whether the restore from the shell's Recycle Bin worked. `undelete` does not return a
        // per-item outcome, so it is decided all together by the success or failure of this call
        // (do not mix it with the failure of the restoring transfer — if mixed, the shell-side
        // items that did come back would linger on the undo side as "remaining").
        let mut shell_restored = false;
        if !self.shell_paths.is_empty() {
            match self.fs.as_shell_actionable() {
                Some(s) => {
                    let (outcome, res) = s.restore_items(&self.shell_paths, self.hwnd);
                    changed_any |= outcome.restored_any;
                    match res {
                        Ok(()) => shell_restored = true,
                        Err(e) => {
                            first_err.get_or_insert(e);
                        }
                    }
                }
                None => {
                    first_err.get_or_insert(AppError::Unsupported);
                }
            }
        }

        // Bundle per original parent (in order of appearance).
        let mut groups: Vec<(PathBuf, Vec<&(PathBuf, PathBuf)>)> = Vec::new();
        for pair in &self.items {
            let (parent, _) = split_child(&pair.0);
            match groups.iter_mut().find(|(p, _)| *p == parent) {
                Some((_, v)) => v.push(pair),
                None => groups.push((parent, vec![pair])),
            }
        }

        let mut restored: Vec<(PathBuf, PathBuf)> = Vec::new();
        for (parent, pairs) in groups {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                first_err.get_or_insert(AppError::OperationCancelled);
                break;
            }
            let sources: Vec<TransferSource> = pairs
                .iter()
                .flat_map(|(orig, trash)| {
                    // Setting aside does not rename (the name at the set-aside destination stays the
                    // original name), so no destination name is given. Only the display name is
                    // taken from the original path.
                    let (_, name) = split_child(orig);
                    TransferSource::all_from(vec![trash.clone()], vec![name], &self.local_fs)
                })
                .collect();
            let job = CopyJob {
                probe_sources: Vec::new(),
                items: sources,
                dest: parent,
                dest_fs: self.fs.clone(),
                hwnd: self.hwnd,
                acl: Default::default(),
                preserve_dir_timestamps: true,
                unattended: None,
                timestamp_tolerance: Default::default(),
                verify: false,
            };
            let res = job.execute(ctx);
            ctx.transfer_report.borrow_mut().take();
            let mut landed: Vec<PathBuf> = Vec::new();
            if let Some(info) = ctx.transfer_undo.borrow_mut().take() {
                // Take the evidence that the destination changed from the results of the copy. In
                // the transfer results, the landing is in `items` (the landing of an overwrite or
                // merge is also listed in `overwritten`), and what was written before a midway
                // failure is split off into `changed_any` (#2633), so look at the union of the
                // three. The `restored` below is the decision of "whether the set-aside side may be
                // deleted", which is separate from whether there was an actual change — if a round
                // that only overwrote or merged were treated as no actual change, then in a restore
                // without history context (the restore screen, #2714) no `Opaque` would be pushed,
                // and the next `Z` would proceed to the previous operation.
                changed_any |= !info.items.is_empty() || info.changed_any;
                // An item that landed on an existing thing (overwrite or merge) cannot be called
                // "restored" — it is mixed with the user's things. The set-aside destination is
                // not deleted either but kept.
                //
                // Put the results by the **path where it actually landed**. If [Keep both] is
                // chosen on a collision, it lands under a different name such as `a~1.txt` — if
                // the original path (`a.txt`, the existing thing the user kept) were listed as
                // "restored", redo (`Y`) would go and delete that existing thing.
                for (trash, dest) in &info.items {
                    if info.overwritten.iter().any(|o| o == trash) {
                        continue;
                    }
                    if pairs.iter().any(|(_, t)| same_path(t, trash)) {
                        restored.push((dest.clone(), trash.clone()));
                        landed.push(trash.clone());
                    }
                }
            }
            discard(&self.local_fs, &landed);
            if let Err(e) = res {
                first_err.get_or_insert(e);
                if matches!(first_err, Some(AppError::OperationCancelled)) {
                    break;
                }
            }
        }
        changed_any |= !restored.is_empty();

        remove_emptied_entries(&self.local_fs, &restored);

        // Results: after the `(original path, set-aside destination)` restored from the set-aside
        // destination, if the restore from the shell's Recycle Bin worked, list its path inside the
        // Recycle Bin as `(path inside the Recycle Bin, path inside the Recycle Bin)` (the material
        // from which the splitting of the record looks up which items are done. The shell-side
        // items do not know the original path, so they are looked up by the path inside the
        // Recycle Bin).
        if shell_restored {
            restored.extend(self.shell_paths.iter().map(|p| (p.clone(), p.clone())));
        }
        *ctx.transfer_undo.borrow_mut() = Some(super::TransferUndoInfo {
            items: restored,
            clean: true,
            changed_any,
            ..Default::default()
        });
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self
            .items
            .iter()
            .map(|(original, _trash)| SubjectItem::named_by_path(original));
        Some(OperationSubjects::new(items, None))
    }
}

/// Cleans up set-aside units that became empty after the restore. If all the numbered folders are
/// empty, it deletes the container together with them (only the manifest remains). If even one item
/// remains, it does not touch it.
fn remove_emptied_entries(local_fs: &Arc<dyn FileSystem>, restored: &[(PathBuf, PathBuf)]) {
    let mut entries: Vec<PathBuf> = Vec::new();
    for (_, trash) in restored {
        if let Some(entry) = trash.parent().and_then(Path::parent)
            && !entries.iter().any(|e| e == entry)
        {
            entries.push(entry.to_path_buf());
        }
    }
    remove_empty_entry_dirs(local_fs, &entries);
}

/// Deletes those of `entries` (folders of set-aside units) that have no entity left.
fn remove_empty_entry_dirs(local_fs: &Arc<dyn FileSystem>, entries: &[PathBuf]) {
    let Some(local) = local_fs.as_writable() else {
        return;
    };
    for entry in entries {
        if entry_is_empty(local_fs.as_ref(), entry)
            && let Err(e) =
                local.delete_items_permanently(std::slice::from_ref(entry), None, None, None, None)
        {
            log::warn!(
                "Virtual Trash: cannot delete the empty set-aside unit: {}: {e}",
                entry.display()
            );
        }
    }
}

/// The job that permanently deletes what was set aside in the Virtual Trash (the restore screen of
/// #2714; "Delete" and "Empty all").
///
/// `targets` are items inside a set-aside unit (`<entry>\<group>\<name>`) or the folder of a
/// set-aside unit. **Before deleting anything it inspects all of them** ([`is_discardable`]), and
/// if even one fails the inspection it fails without deleting anything — so that, even if the
/// screen's selection or the manifest is broken, it does not delete anything outside the set-aside
/// folder, nor things the user put in the set-aside folder. It also cleans up the set-aside units
/// that became empty after the delete (containers where only the manifest remains).
pub struct DiscardVirtualTrashJob {
    pub root: PathBuf,
    pub local_fs: Arc<dyn FileSystem>,
    pub targets: Vec<PathBuf>,
    pub hwnd: Option<isize>,
}

impl FileJob for DiscardVirtualTrashJob {
    fn op_type(&self) -> usize {
        file_op::DISCARD_VIRTUAL_TRASH
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        use crate::domain::virtual_trash::parse_entry_time;
        // 1. Inspect all of them.
        if let Some(bad) = self.targets.iter().find(|t| !is_discardable(&self.root, t)) {
            return Err(AppError::InvalidPath(
                bad.to_string_lossy().into_owned().into(),
            ));
        }
        let local = self.local_fs.as_writable().ok_or(AppError::Unsupported)?;

        // 2. Permanent deletion.
        let result = local.delete_items_permanently(
            &self.targets,
            None,
            self.hwnd,
            None,
            Some(ctx.cancellation_token),
        );
        let changed_any = self.targets.iter().any(|t| !self.local_fs.exists(t));

        // 3. Set-aside units that became empty. Look only at the set-aside unit of a target that is
        // deeper than directly under a set-aside unit.
        let mut entries: Vec<PathBuf> = Vec::new();
        for t in &self.targets {
            if let Some(entry) = entry_of(&self.root, t)
                && entry != *t
                && entry
                    .file_name()
                    .is_some_and(|n| parse_entry_time(&n.to_string_lossy()).is_some())
                && !entries.contains(&entry)
            {
                entries.push(entry);
            }
        }
        remove_empty_entry_dirs(&self.local_fs, &entries);

        *ctx.transfer_undo.borrow_mut() = Some(super::TransferUndoInfo {
            changed_any,
            ..Default::default()
        });
        result
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self.targets.iter().map(|p| SubjectItem::named_by_path(p));
        Some(OperationSubjects::new(items, None))
    }
}

/// Whether [`DiscardVirtualTrashJob`] may delete `target`. True only when it is a proper
/// descendant of `root`, every element after `root` is a real name (containing no `.`, `..` or `:`
/// separators; [`is_plain_child_name`]), and the element directly under `root` is a name in the
/// shape of a set-aside unit.
///
/// `is_under_root` is a string prefix match, so it lets `<root>\<entry>\0\..\..\X` through — the
/// permanent deletion resolves `..` and deletes outside `root`. A thing directly under `root` that
/// is not in the shape of a set-aside unit is something the user put there, and the promise is that
/// it appears neither in the list nor in the cleanup (`virtual_trash_catalog`).
///
/// [`is_plain_child_name`]: crate::domain::fs_boundary_path::is_plain_child_name
fn is_discardable(root: &Path, target: &Path) -> bool {
    use crate::domain::fs_boundary_path::is_plain_child_name;
    use crate::domain::virtual_trash::{is_under_root, parse_entry_time};
    if !is_under_root(target, root) {
        return false;
    }
    let root_len = root
        .to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .chars()
        .count();
    let rest: String = target
        .to_string_lossy()
        .replace('/', "\\")
        .chars()
        .skip(root_len)
        .collect();
    let segments: Vec<&str> = rest.split('\\').filter(|s| !s.is_empty()).collect();
    segments
        .first()
        .is_some_and(|entry| parse_entry_time(entry).is_some())
        && segments.iter().all(|s| is_plain_child_name(s))
}

/// The folder of the set-aside unit that `target` (under `root`) belongs to. The first element
/// directly under `root`.
fn entry_of(root: &Path, target: &Path) -> Option<PathBuf> {
    const BACKSLASH: char = '\\';
    let norm = |p: &Path| p.to_string_lossy().replace('/', "\\");
    let root_s = norm(root);
    let target_s = norm(target);
    let root_len = root_s.trim_end_matches(BACKSLASH).chars().count();
    let rest: String = target_s.chars().skip(root_len).collect();
    let first = rest.split(BACKSLASH).find(|c| !c.is_empty())?;
    Some(root.join(first))
}

/// Whether the set-aside unit has no entity left other than the manifest (all the numbered folders
/// are empty).
fn entry_is_empty(fs: &dyn FileSystem, entry: &Path) -> bool {
    let mut sink = VecSink::default();
    if fs.list_directory(entry, &mut sink, None).is_err() {
        return false;
    }
    sink.items.iter().all(|i| match i.file_type {
        FileType::ParentDir => true,
        FileType::Directory => {
            let mut inner = VecSink::default();
            fs.list_directory(&i.path, &mut inner, None).is_ok()
                && inner
                    .items
                    .iter()
                    .all(|c| c.file_type == FileType::ParentDir)
        }
        _ => i.name.eq_ignore_ascii_case(MANIFEST_FILE),
    })
}
