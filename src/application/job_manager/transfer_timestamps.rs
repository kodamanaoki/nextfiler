//! Writes the source's **modification time** back to the destination items carried by a copy /
//! move.
//!
//! For a folder, only when the setting `file_operations.preserve_dir_timestamps` is chosen
//! (#1486); for a **file, always** (#1827). The file side is not switched by the setting because
//! the native transfer (`IFileOperation`) already preserves the modification time without the
//! setting, and this avoids "copying changes the time / does not change it" splitting by route.
//!
//! # Only the modification time is written back
//!
//! The creation time and the access time are not touched. This is because **the only time a file
//! actually keeps is the modification time**, and the point of this feature is to treat a folder
//! the same as a file (measurement: in a local → local copy the creation time of a file also
//! becomes the transfer time, and in a move across volumes the OS preserves the creation time.
//! Folders follow that).
//!
//! # Write back only after it is settled that "nothing will be written anymore"
//!
//! The modification time of a folder **advances when a child is written**, so setting it right
//! after creating the folder is meaningless. By measurement too, `PostCopyItem` of
//! `IFileOperationProgressSink` arrives in the order parent → child → grandchild (the parent's
//! Post fires before its children are written), so "set it on the spot" does not hold on the
//! route left to the shell either. **Always call [`apply_modified`] after the tree has been
//! written.**
//!
//! The same constraint applies to a file, because **the destination entity is not necessarily
//! settled at the moment `flush()` returns** (see [`apply_file_modified`] for details).
//!
//! # Why there are three routes for collecting folders: the place that knows the real address of the destination differs
//!
//! - The streaming route (cross-FS): `copy_one_item` holds the return value of `create_dir`. It
//!   is gathered with **zero additional enumeration**, and it is the only place where the real id
//!   is obtained even on an ID-based FS such as `gdrive://{id}`.
//! - The native route (left to the shell = effectively local) cannot peek at the intermediate
//!   progress, so it walks the source tree **before** the transfer and takes a list of relative
//!   segments ([`collect_source_dir_times`]). In a move the source disappears, so there is no
//!   means other than collecting in advance, and the copy is aligned to the same form.
//! - For an FS whose server-side transfer does not accept folders (Google Drive), the common layer
//!   **creates the container and copies what is under it** (#1844), so the one holding the return
//!   value of `create_dir` is the FS itself. It is made to return that `(real id, source time)`
//!   through `NativeCopyOutcome::reproduced_dir_times`, and the job layer looks at the setting and
//!   passes it to [`apply_modified`] (#1854). It cannot be pointed at with a list of relative
//!   segments ([`dest_addressable_by_path`] is false), so it is not used together with the second
//!   route.
//!
//! A file needs no collection. The `last_modified` returned by the `get_item` just before carrying
//! it can be used as is, and the round trips on the source side do not increase even once.

use crate::domain::error::AppError;
use crate::domain::file_system::{FileSystem, FileType, TimestampSupport, VecSink};
use crate::domain::fs_boundary_path::join_child;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// One source folder: the list of relative segments from the origin, and its modification time.
///
/// The origin itself has an empty `rel`. It is held as a list of segments because some FSs cannot
/// split a string joined for display back apart (Google Drive can put `/` in a folder name; the
/// same convention as #1645 / #1772).
pub(super) struct SourceDirTime {
    pub(super) rel: Vec<String>,
    pub(super) modified: SystemTime,
}

/// Whether the destination FS accepts rewriting the modification time (#1486).
///
/// The decision looks only at the single [`FileSystem::timestamp_change_support`]. If a check of
/// the FS kind such as "is it local" were added here, the capability decision would split into two
/// places, the FS side and here (the same policy as `adjust_transfer_acl` of #1583).
pub(super) fn dest_accepts_timestamps(dest_fs: &dyn FileSystem) -> bool {
    dest_fs
        .as_writable()
        .is_some_and(|w| w.timestamp_change_support() != TimestampSupport::None)
}

/// Whether the native route can point at a child with a list of relative segments (#1486).
///
/// On an ID-based FS (`gdrive://{id}` and the like) a composed path becomes an invalid id, so the
/// child folder of the destination cannot be pointed at from the list of relative segments taken
/// before the transfer — only `create_dir` returns the real id, and a transfer left to the shell
/// or done server-side does not hold that return value. For the decision, the predicate that
/// `copy_one_item` uses for the same purpose is used as is.
///
/// **`false` does not mean "cannot restore".** If the destination FS itself created the container
/// it holds the real id, so there is a route that makes it return the times from there
/// (`NativeCopyOutcome::reproduced_dir_times`; #1854). What is decided here is only "whether to
/// run the pre-scan", and if it is not run the cost of the scan is not paid either.
pub(super) fn dest_addressable_by_path(dest_fs: &dyn FileSystem) -> bool {
    dest_fs
        .as_writable()
        .is_some_and(|w| !w.requires_create_before_write())
}

/// Walks the folders of the source tree and collects the list of relative segments from the
/// origin and the modification times (#1486).
///
/// **Parents come before children** (the premise for [`apply_modified`] to apply them in reverse
/// order).
///
/// It does not descend into a reparse point (junction / symbolic link; the same rule as #1516),
/// because this walk would never end with a junction that points at its own ancestor. The shell
/// duplicates the entity of the link target, so the modification time of the destination folders
/// created under it stays at the transfer time — this is accepted as best-effort, as with the
/// cloud.
///
/// A folder whose enumeration fails is cut off there (the time of that folder itself has already
/// been taken). An item that has no time (`last_modified` is `None`) is silently dropped.
///
/// **Cancellation is passed down to `list_directory`.** This is preprocessing that runs before the
/// transfer moves even one byte, and in a deep tree the enumeration alone takes several seconds.
/// If it cannot stop here, the "Cancel" that was pressed becomes unresponsive inside the progress
/// dialog. Checking only at folder boundaries is not enough — for a **single folder** with many
/// items, control does not return until that one enumeration finishes, so the token is delivered
/// down to the batch boundary ([`collect_directory`] cannot be used because it passes `None`
/// internally). It does not matter if the part skipped by leaving midway is missing — the transfer
/// itself also stops with the same token.
///
/// [`collect_directory`]: crate::domain::file_system::collect_directory
pub(super) fn collect_source_dir_times(
    src_fs: &dyn FileSystem,
    top_src: &Path,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Vec<SourceDirTime> {
    let mut out = Vec::new();
    let Ok(top) = src_fs.get_item(top_src) else {
        return out;
    };
    if !top.is_dir() || top.is_reparse_point() {
        return out;
    }
    if let Some(modified) = top.last_modified {
        out.push(SourceDirTime {
            rel: Vec::new(),
            modified,
        });
    }
    // Its children are pushed onto `out` before descending, so **a parent always comes before its
    // children** (the premise for `apply`'s reverse-order application to be "deeper first"). The
    // walk order itself is LIFO, and that does not matter to this premise.
    let mut queue: Vec<(PathBuf, Vec<String>)> = vec![(top_src.to_path_buf(), Vec::new())];
    while let Some((dir, rel)) = queue.pop() {
        if cancellation_token.is_some_and(|t| t.load(std::sync::atomic::Ordering::Relaxed)) {
            return out;
        }
        let mut sink = VecSink::default();
        match src_fs.list_directory(&dir, &mut sink, cancellation_token) {
            Ok(()) => {}
            // Pressed in the middle of the enumeration. Leave with what has been collected.
            Err(AppError::OperationCancelled) => return out,
            // Skip a branch that cannot be read (the time of that folder itself has already been
            // taken).
            Err(_) => continue,
        }
        for child in sink.items {
            if child.file_type == FileType::ParentDir || !child.is_dir() {
                continue;
            }
            if child.is_reparse_point() {
                continue;
            }
            let mut child_rel = rel.clone();
            child_rel.push(child.name.clone());
            if let Some(modified) = child.last_modified {
                out.push(SourceDirTime {
                    rel: child_rel.clone(),
                    modified,
                });
            }
            queue.push((child.path, child_rel));
        }
    }
    out
}

/// Resolves the result of [`collect_source_dir_times`] into real paths, starting from the real
/// top-level destination (#1486).
///
/// The joining goes through [`join_child`] one segment at a time — an FS boundary path can carry
/// the query of an https:// URL at its end, and with a naive [`Path::join`] the child would be
/// attached after the query (#1804).
pub(super) fn resolve_dest_paths(
    top_dest: &Path,
    times: &[SourceDirTime],
) -> Vec<(PathBuf, SystemTime)> {
    times
        .iter()
        .map(|t| {
            let mut path = top_dest.to_path_buf();
            for seg in &t.rel {
                path = join_child(&path, seg);
            }
            (path, t.modified)
        })
        .collect()
}

/// Writes the modification time back to the destination items that have been carried (#1486 /
/// #1827).
///
/// `pairs` must have **parents before children** (the creation order as is). This applies them in
/// reverse order — that is, deepest first. Rewriting the time of a child does not move the
/// modification time of its parent, but this is insurance so as not to make the order depend on
/// the parent side, and it can be expressed by the order of the `Vec` alone (an ID-based path such
/// as `gdrive://{id}` does not let the depth of the hierarchy be read from its spelling, so a form
/// that sorts by looking at the path cannot be taken).
///
/// **Best-effort.** The failure of one item does not fail the transfer itself — the bytes have
/// already been carried, and showing "the copy failed" because the times do not match would be
/// contrary to the fact. A failure is left in the warn log.
///
/// The return value is **whether even one item was rewritten** (#2633). When a transfer that
/// failed midway had merged into an existing folder, the time of the existing folder changes here
/// even though nothing was created — the caller counts that as an actual change.
pub(super) fn apply_modified(dest_fs: &dyn FileSystem, pairs: &[(PathBuf, SystemTime)]) -> bool {
    // Pass the capability decision through the single [`dest_accepts_timestamps`]. If
    // `timestamp_change_support()` were written once more here, the same rule would split into two
    // places.
    if pairs.is_empty() || !dest_accepts_timestamps(dest_fs) {
        return false;
    }
    let Some(w) = dest_fs.as_writable() else {
        return false;
    };
    let mut changed = false;
    for (path, modified) in pairs.iter().rev() {
        match w.update_timestamps(path, None, Some(*modified), None, None) {
            Ok(()) => changed = true,
            Err(e) => log_failure(path, &e),
        }
    }
    changed
}

/// Writes the source's modification time back to **one file** that has been carried (#1827).
///
/// **Drop the write handle (the return value of `open_write`) before calling this.** The
/// destination entity is not necessarily settled at the moment `flush()` returns —
/// `DropboxWriter` finalizes the upload session in `Drop` (`finish(false)`; #1080). If the time is
/// written before dropping, it either targets an entity that does not exist yet or is overwritten
/// by the finalization that follows. The same rule as the folder's "after what is under it has
/// been written" ([`apply_modified`]) also applies inside a single file.
///
/// On the local FS the result does not change in the reverse order either (measurement: even when
/// `SetFileTime` was called through another handle while the `File` was still open, closing did
/// not reset it to the transfer time). **Do not lean on that** — the rule exists so that the
/// correctness of the order does not depend on "at what point the destination settles the
/// entity".
///
/// Whether to apply it and how a failure is handled are the same as for [`apply_modified`] (only
/// when the destination accepts it; best-effort).
pub(super) fn apply_file_modified(dest_fs: &dyn FileSystem, dest: &Path, modified: SystemTime) {
    apply_modified(dest_fs, &[(dest.to_path_buf(), modified)]);
}

fn log_failure(path: &Path, e: &AppError) {
    log::warn!(
        "transfer_timestamps: failed to set modified time on {}: {e:?}",
        path.display()
    );
}
