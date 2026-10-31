//! The job that fetches a remote file to be passed to the diff tool into a temporary file (#1382).
//!
//! An external diff tool can only receive an OS path. A file on SFTP, in the cloud or inside an
//! archive is read with `open_read`, written to a temporary path decided by the caller (the UI),
//! and then passed on. A local entity is passed as is, so it does not come to this job.
//!
//! # Why it rides on the generic completion route
//!
//! A large file or the cloud takes time, and the user waits for it or stops it. The progress
//! dialog and cancellation are already provided by the same generic route as file verification
//! (`HASH_FILES`), so no result-specific notification is added and it uses `GenericNoRefresh`
//! (nothing changes, so the list is not re-enumerated). The UI side launches the tool after it
//! receives the completion notification (`op_type = FETCH_FOR_DIFF`).
//!
//! # Purpose ([`FetchPurpose`])
//!
//! The same fetch is also used by editing a remote file (#1458). There are only two differences.
//!
//! - The temporary file for a diff is made **read-only**, to stop edits made in the tool from
//!   being silently discarded. The one for editing is not made read-only, because its purpose is
//!   to edit and save.
//! - For editing, the SHA-256 of the fetched content is returned in [`DiffFetchTarget::digest`].
//!   It is the basis for comparing "whether the content has changed since the fetch" when a save
//!   is detected, and it is computed together in the write loop (re-reading after the fetch would
//!   mean reading a large file in full once more).
//!
//! - The one for opening (#2880) is a fetch for opening with the associated application. Like the
//!   one for a diff it is made **read-only** and the SHA-256 is not computed. Some routes have a
//!   list that carries no size, so the total for the progress is taken from `get_item` of the
//!   fetch source. The associated application starts a program or a script as it is, so before
//!   the copy is made read-only it is marked with the Mark of the Web of the zone the source
//!   answers (`fetched_copy_zone`, #2896; the copies for a diff and for editing are not marked).
//!   If the mark cannot be written the copy is removed and the fetch fails.
//!
//! The `op_type` of the completion notification is split by purpose (`FETCH_FOR_DIFF` /
//! `FETCH_FOR_EDIT` / `FETCH_FOR_OPEN`). The UI side that receives them differs, so the same value
//! would be mistaken for another.
//!
//! # Failure and cancellation
//!
//! If even one item cannot be fetched the comparison cannot be made, so the job fails at that
//! point. The half-written file is deleted here. The cleanup of the session's directory is done on
//! the UI side (on a completion notification that did not succeed).

use super::file_op;
use super::jobs::{FileJob, JobContext, JobLane};
use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::file_system::{ByteProgressScope, ProgressInfo};
use sha2::{Digest as _, Sha256};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};

/// One round of reading and writing. Cancellation and progress are checked in this unit.
const CHUNK: usize = 256 * 1024;

/// One item to fetch.
pub struct DiffFetchTarget {
    /// The FS to read from (the source of the row; already resolved by `open_target`).
    pub fs: Arc<dyn FileSystem>,
    /// The path in the form `fs` accepts.
    pub path: PathBuf,
    /// The display name shown in the progress.
    pub name: String,
    /// The size the list holds (the total for the progress; it can be stale).
    pub size: u64,
    /// The write destination (inside the temporary directory). The job creates the parent
    /// directory.
    pub dest: PathBuf,
    /// Where to return the SHA-256 of the fetched content (for editing only; `None` for a diff).
    /// It is written only on success. On failure or cancellation it stays empty — the caller must
    /// check success or failure from the result of the completion notification before reading it.
    pub digest: Option<Arc<OnceLock<[u8; 32]>>>,
}

/// The purpose of the fetch (#1458). The post-processing and the kind of the completion
/// notification change (see the module doc).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchPurpose {
    /// Pass to the diff tool (#1382). Made read-only after the fetch.
    Diff,
    /// Edit in an external editor (#1458). Not made read-only, and the SHA-256 of the content is
    /// returned.
    Edit,
    /// Open with the associated application (#2880). Marked with the Mark of the Web (#2896) and
    /// made read-only after the fetch (the same as for a diff).
    Open,
}

pub struct DiffFetchJob {
    pub targets: Vec<DiffFetchTarget>,
    pub purpose: FetchPurpose,
}

impl DiffFetchJob {
    /// Fetches one item. If it fails or is canceled midway, deletes the half-written file and
    /// returns `Err`.
    fn fetch_one(
        target: &DiffFetchTarget,
        ctx: &JobContext,
        report: &dyn Fn(u64, &str),
        done_bytes: u64,
        purpose: FetchPurpose,
    ) -> Result<u64, AppError> {
        if let Some(parent) = target.dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let result = Self::copy_into(target, ctx, report, done_bytes, purpose)
            .and_then(|(written, digest)| Self::finish(target, purpose, digest).map(|()| written));
        match result {
            Ok(written) => Ok(written),
            // A failure of the post-processing (the mark, read-only) is removed the same as a
            // half-written file. A copy left without its mark would start without a warning
            // outside the open route (the user opening it from the temporary folder directly).
            Err(e) => {
                let _ = std::fs::remove_file(&target.dest);
                Err(e)
            }
        }
    }

    /// The post-processing of a copy that has been written in full (per purpose).
    fn finish(
        target: &DiffFetchTarget,
        purpose: FetchPurpose,
        digest: Option<[u8; 32]>,
    ) -> Result<(), AppError> {
        match purpose {
            FetchPurpose::Diff | FetchPurpose::Open => {
                // A copy for opening is started by the associated application (by itself, for a
                // program or a script), so it is marked with the Mark of the Web of its source's
                // zone (#2896). The stream cannot be written on a read-only file, so it is written
                // first. A diff tool only reads the copy and does not run it.
                if purpose == FetchPurpose::Open
                    && let Some(zone) = target.fs.fetched_copy_zone(&target.path)
                {
                    crate::infrastructure::zone_identifier::write(&target.dest, zone)?;
                }
                // Make it read-only. Editing and saving the temporary file in the diff tool does
                // not carry back to the original, so make the tool stop it at the moment of
                // saving (WinMerge asks whether to overwrite; whether the attribute is shown on
                // screen depends on the tool, and WinMerge does not show it).
                let mut permissions = std::fs::metadata(&target.dest)?.permissions();
                permissions.set_readonly(true);
                std::fs::set_permissions(&target.dest, permissions)?;
            }
            FetchPurpose::Edit => {
                // For editing, hand it over still writable (and unmarked: Office Protected View
                // would stop the edit). The fingerprint of the content is settled at this point,
                // when the fetch is done.
                if let (Some(slot), Some(digest)) = (&target.digest, digest) {
                    let _ = slot.set(digest);
                }
            }
        }
        Ok(())
    }

    fn copy_into(
        target: &DiffFetchTarget,
        ctx: &JobContext,
        report: &dyn Fn(u64, &str),
        done_bytes: u64,
        purpose: FetchPurpose,
    ) -> Result<(u64, Option<[u8; 32]>), AppError> {
        // The user started this extraction explicitly, so it may ask for the key of an encrypted
        // archive (treated the same as a copy, #2187). `open_read` is an entry point that fails
        // silently when the store holds no key, and using it makes the comparison of an encrypted
        // entry end with an error without ever asking for the password.
        let password = ctx.archive_password.map(|store| {
            crate::application::archive_password::JobArchivePassword::new(store, ctx.ui)
        });
        let source = password
            .as_ref()
            .map(|p| p as &dyn crate::domain::file_system::ArchivePasswordSource);
        let mut reader = target.fs.open_read_with_password(&target.path, source)?;
        let mut writer = std::io::BufWriter::new(std::fs::File::create(&target.dest)?);
        let mut buffer = vec![0u8; CHUNK];
        let mut written = 0u64;
        // Only for editing, compute the SHA-256 of the written content together.
        let mut hasher = (purpose == FetchPurpose::Edit).then(Sha256::new);
        loop {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            let n = reader.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            writer.write_all(&buffer[..n])?;
            if let Some(hasher) = hasher.as_mut() {
                hasher.update(&buffer[..n]);
            }
            written += n as u64;
            report(done_bytes + written, &target.name);
        }
        writer.flush()?;
        Ok((written, hasher.map(|h| h.finalize().into())))
    }
}

impl FileJob for DiffFetchJob {
    fn op_type(&self) -> usize {
        match self.purpose {
            FetchPurpose::Diff => file_op::FETCH_FOR_DIFF,
            FetchPurpose::Edit => file_op::FETCH_FOR_EDIT,
            FetchPurpose::Open => file_op::FETCH_FOR_OPEN,
        }
    }

    /// It only reads and writes to a temporary file, so it should not block other file operations.
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // For opening, the caller may not hold the size, so ask the fetch source just once (if it
        // fails, the size from the list stays; the fetch itself is not stopped).
        let total_bytes: u64 = self
            .targets
            .iter()
            .map(|t| {
                if self.purpose == FetchPurpose::Open
                    && let Ok(item) = t.fs.get_item(&t.path)
                {
                    item.size
                } else {
                    t.size
                }
            })
            .sum();
        let total_items = self.targets.len();
        let mut done_bytes = 0u64;
        for (processed_items, target) in self.targets.iter().enumerate() {
            let report = |bytes: u64, name: &str| {
                (ctx.progress)(ProgressInfo {
                    total_items,
                    processed_items,
                    total_bytes,
                    // The size from the list can be stale, and if the amount read exceeds it the
                    // ratio goes over 100%.
                    processed_bytes: bytes.min(total_bytes),
                    current_item_name: name.to_string(),
                    byte_scope: ByteProgressScope::Job,
                })
            };
            report(done_bytes, &target.name);
            let written =
                Self::fetch_one(target, ctx, &report, done_bytes, self.purpose).map_err(|e| {
                    if !matches!(e, AppError::OperationCancelled) {
                        log::warn!(
                            "Failed to fetch for {}: {}: {e}",
                            match self.purpose {
                                FetchPurpose::Diff => "diff tool",
                                FetchPurpose::Edit => "editing",
                                FetchPurpose::Open => "opening",
                            },
                            target.path.display()
                        );
                    }
                    e
                })?;
            done_bytes += written.max(target.size);
        }
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}
