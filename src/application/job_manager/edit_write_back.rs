//! The write-back of editing a remote file (#1458): the job that overwrites **the edited item
//! itself** with the copy of the temporary copy.
//!
//! # Why it does not go through a transfer (copy)
//!
//! A copy receives its destination as "folder + name", and on a collision it looks up the
//! existing item again by name and overwrites it (`resolve_existing` on an ID-based FS). Google
//! Drive can hold **several files with exactly the same name** in one folder, so looking up by
//! name can write to a different file of the same name — the edited B stays unchanged, the
//! different file A is destroyed, and the session still becomes "written back" (PR#2568 review
//! P1). If the path of the item used for the fetch (`gdrive://{id}` / `box://{id}` for an
//! ID-based FS) is passed as is to [`open_write`], it becomes an overwrite of the same path on a
//! path-based FS, and an overwrite of the entity with that ID on an ID-based FS — the same way of
//! writing as when a copy that overwrites calls `open_write` on the existing entity, with only the
//! re-lookup by name removed.
//!
//! The write-back is an operation for which the user answered a confirmation, and it needs
//! neither an Undo record nor a completion list (undoing it does not hold, because the original
//! content is not at hand). The completion route is `Generic`, and the displayed list is re-read
//! (the size and the modification time change).
//!
//! [`open_write`]: crate::domain::file_system::WritableFileSystem::open_write

use super::file_op;
use super::jobs::{FileJob, JobContext, JobLane};
use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::file_system::{ByteProgressScope, ProgressInfo};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// One round of reading and writing. Cancellation and progress are checked in this unit.
const CHUNK: usize = 256 * 1024;

/// One write-back.
pub struct EditWriteBackJob {
    /// The content to send (the copy of the temporary copy; a local entity path).
    pub source: PathBuf,
    /// The FS to write back to (the FS used for the fetch).
    pub dest_fs: Arc<dyn FileSystem>,
    /// The write-back destination (the path of the item used for the fetch, as is).
    pub dest_path: PathBuf,
    /// The display name shown in the progress.
    pub name: String,
}

impl FileJob for EditWriteBackJob {
    fn op_type(&self) -> usize {
        file_op::EDIT_WRITE_BACK
    }

    /// It overwrites a single file, so there is no reason to make other file operations wait (the
    /// same as the fetch).
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let writable = self.dest_fs.as_writable().ok_or(AppError::Unsupported)?;
        let mut reader = std::fs::File::open(&self.source)?;
        let total = reader.metadata()?.len();
        let report = |done: u64| {
            (ctx.progress)(ProgressInfo {
                total_items: 1,
                processed_items: 0,
                total_bytes: total,
                processed_bytes: done.min(total),
                current_item_name: self.name.clone(),
                byte_scope: ByteProgressScope::Job,
            })
        };
        report(0);
        let mut writer = writable.open_write(&self.dest_path, Some(total), None, None)?;
        let mut buffer = vec![0u8; CHUNK];
        let mut written = 0u64;
        loop {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            let n = reader.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            writer.write_all(&buffer[..n])?;
            written += n as u64;
            report(written);
        }
        writer.flush().map_err(AppError::from_io)?;
        // Drop the write handle first. It is not always `flush` that finalizes the entity (Dropbox
        // finalizes the upload session in `Drop`; the same as `copy_one_item` of the copy, #1827).
        drop(writer);
        (ctx.progress)(ProgressInfo {
            total_items: 1,
            processed_items: 1,
            total_bytes: total,
            processed_bytes: written,
            current_item_name: self.name.clone(),
            byte_scope: ByteProgressScope::Job,
        });
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        Some(OperationSubjects::new(
            [SubjectItem::of(self.name.clone(), &self.dest_path)],
            None,
        ))
    }
}
