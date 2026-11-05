//! The job that analyzes the character encoding and line endings of text, and the job that
//! converts them in bulk (#1369).
//!
//! The detection, decoding and encoding themselves are done by the pure functions of
//! [`crate::application::text_convert`]. This file sticks to the job's container — reading and
//! writing the FS, reserving the `.bak`, progress and cancellation, and aggregating partial
//! failures.
//!
//! # The rewrite procedure (in an order that does not destroy the original)
//!
//! 1. Read the whole file and build the converted byte sequence **first** (characters that cannot
//!    be represented and byte sequences that cannot be read fail here. The original has not been
//!    touched).
//! 2. Write the original bytes to a `.bak`. The name of the `.bak` is decided by an exclusive
//!    reservation with `create_file` (an existing `.bak` is never overwritten; it advances
//!    through `(2)`, `(3)`, … until a free name comes out).
//! 3. Replace the original with
//!    [`open_overwrite_existing`](crate::domain::file_system::WritableFileSystem::open_overwrite_existing).
//!    A **failure of the open** leaves the original intact, so the `.bak` is cleaned up. A
//!    **failure of the write after the open** may have damaged the original, so the `.bak` is kept
//!    even if the user turned off `keep_backup`.
//!
//! An unchanged item is only read: no `.bak` is created and nothing is written (the mtime is not
//! moved).
//!
//! The creation is limited to FSs that can guarantee an exclusive create (the same reason as the
//! creation of a checksum file;
//! [`WritableFileSystem::supports_exclusive_create`](crate::domain::file_system::WritableFileSystem::supports_exclusive_create)).

use super::file_op;
use super::jobs::{FileJob, JobContext, JobLane, bulk_change_result, report_named_item_progress};
use crate::application::file_hash::HashTarget;
use crate::application::file_split::{cleanup, writable};
use crate::application::preview::TextEncoding;
use crate::application::text_convert::{
    ConvertPlan, Detection, EolTarget, Exclusion, SAMPLE_BYTES, TEXT_CONVERT_MAX_BYTES,
    TargetEncoding, detect, plan_conversion,
};
use crate::domain::FileSystem;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::WritableFileSystem;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

/// The upper limit on the number of `.bak` candidates tried while looking for a free name.
const BAK_NAME_ATTEMPTS: usize = 1000;

/// The analysis result of one file.
#[derive(Clone, Debug)]
pub struct AnalyzedText {
    pub target: HashTarget,
    pub detection: Detection,
    /// The raw bytes up to the first [`SAMPLE_BYTES`]. Used to decode the "head" column when the
    /// conversion source is chosen again.
    pub sample: Vec<u8>,
    /// The reason when it could not be read (`detection.exclusion == Some(Unreadable)`). It is
    /// resolved at display time, so it is carried as a key and arguments rather than as wording
    /// (the convention of `ErrorDetail`).
    pub error: Option<ErrorDetail>,
}

/// One file to convert, and the character encoding to read it with.
#[derive(Clone, Debug)]
pub struct ConvertItem {
    pub target: HashTarget,
    pub source: TextEncoding,
}

/// The progress and result of a convert job. Even when it ends with an error, the part done so far
/// has been written.
#[derive(Default, Debug, Clone)]
pub struct ConvertTextOutcome {
    /// Display names of the items that were rewritten.
    pub converted: Vec<String>,
    /// Display names of the items that were not written because the output was the same as the
    /// original.
    pub unchanged: Vec<String>,
    /// Names of the `.bak` files that were kept.
    pub backups: Vec<String>,
    /// Names of the `.bak` files that were kept even with `keep_backup = false`, because of a
    /// failure in the middle of writing.
    pub preserved_backups: Vec<String>,
}

/// Reads up to the limit + 1 byte, and returns `None` if it is exceeded.
fn read_limited(fs: &dyn FileSystem, path: &Path) -> Result<Option<Vec<u8>>, AppError> {
    let mut reader = fs.open_read(path)?;
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(TEXT_CONVERT_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(AppError::Io)?;
    Ok((bytes.len() as u64 <= TEXT_CONVERT_MAX_BYTES).then_some(bytes))
}

/// The job that only examines the character encoding and line endings (read-only).
///
/// It only reads, so it is in the `Concurrent` lane. **It never returns `Err` except for
/// cancellation** — a file that cannot be read is folded into a row of the results (`Unreadable`),
/// and the other results are not thrown away.
pub struct AnalyzeTextJob {
    pub items: Vec<HashTarget>,
    pub fs: Arc<dyn FileSystem>,
    /// The candidate for reading a body that has neither a BOM nor valid UTF-8. The submitting
    /// side decides it from the system's ANSI code page and passes it in (the application layer
    /// does not call `GetACP`).
    pub ansi: TextEncoding,
    /// Written in the same order as the input. When canceled, it holds up to the part already
    /// processed.
    pub outcome: Arc<Mutex<Vec<AnalyzedText>>>,
}

impl AnalyzeTextJob {
    fn analyze_one(&self, item: &HashTarget) -> Result<AnalyzedText, AppError> {
        let excluded = |reason: Exclusion, sample: Vec<u8>, error: Option<ErrorDetail>| {
            Ok(AnalyzedText {
                target: item.clone(),
                detection: Detection::excluded(reason),
                sample,
                error,
            })
        };
        // The size from the list can be stale, but an obviously large one is not even opened.
        if item.size > TEXT_CONVERT_MAX_BYTES {
            return excluded(Exclusion::TooLarge, Vec::new(), None);
        }
        match read_limited(self.fs.as_ref(), &item.path) {
            Ok(Some(bytes)) => {
                let sample = bytes[..bytes.len().min(SAMPLE_BYTES)].to_vec();
                Ok(AnalyzedText {
                    target: item.clone(),
                    detection: detect(&bytes, self.ansi),
                    sample,
                    error: None,
                })
            }
            Ok(None) => excluded(Exclusion::TooLarge, Vec::new(), None),
            Err(AppError::OperationCancelled) => Err(AppError::OperationCancelled),
            Err(e) => {
                log::warn!(
                    "Cannot read for text analysis: {}: {e}",
                    item.path.display()
                );
                excluded(Exclusion::Unreadable, Vec::new(), Some(e.as_detail()))
            }
        }
    }
}

impl FileJob for AnalyzeTextJob {
    fn op_type(&self) -> usize {
        file_op::ANALYZE_TEXT
    }

    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let total = self.items.len();
        let mut results = Vec::with_capacity(total);
        let mut cancelled = false;
        for (i, item) in self.items.iter().enumerate() {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                cancelled = true;
                break;
            }
            report_named_item_progress(ctx, total, i, item.name.clone());
            match self.analyze_one(item) {
                Ok(analyzed) => results.push(analyzed),
                Err(_) => {
                    cancelled = true;
                    break;
                }
            }
        }
        *self.outcome.lock().unwrap_or_else(|e| e.into_inner()) = results;
        if cancelled {
            Err(AppError::OperationCancelled)
        } else {
            Ok(())
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

/// The job that converts the character encoding and line endings and rewrites the original file.
///
/// The procedure and the reasons are in the module documentation. An item that fails is skipped
/// and the job continues, and the failures are aggregated and returned ([`bulk_change_result`]). If
/// the connection itself is lost, the rest are not tried and are included in the items that could
/// not be converted.
pub struct ConvertTextJob {
    pub items: Vec<ConvertItem>,
    pub fs: Arc<dyn FileSystem>,
    pub target: TargetEncoding,
    pub eol: EolTarget,
    /// Whether to keep the `.bak` of an item that succeeded. The `.bak` of an item that failed in
    /// the middle of writing is kept regardless of this.
    pub keep_backup: bool,
    pub outcome: Arc<Mutex<ConvertTextOutcome>>,
}

/// Reserves a `.bak`. While `create_file` returns `AlreadyExists` it advances to the next
/// candidate, and it never overwrites an existing one.
fn reserve_backup(
    w: &dyn WritableFileSystem,
    parent: &Path,
    name: &str,
) -> Result<(std::path::PathBuf, String), AppError> {
    for n in 1..=BAK_NAME_ATTEMPTS {
        let candidate = if n == 1 {
            format!("{name}.bak")
        } else {
            format!("{name} ({n}).bak")
        };
        match w.create_file(parent, &candidate, None) {
            Ok(path) => return Ok((path, candidate)),
            Err(AppError::AlreadyExists(_) | AppError::ServerRenamed { .. }) => continue,
            Err(e) => return Err(e),
        }
    }
    let backup_name = format!("{name}.bak");
    Err(AppError::AlreadyExists(backup_name))
}

impl ConvertTextJob {
    /// Converts one item. Returns `true` if it was rewritten, `false` if nothing changed.
    fn convert_one(
        &self,
        w: &dyn WritableFileSystem,
        item: &ConvertItem,
        outcome: &mut ConvertTextOutcome,
    ) -> Result<bool, AppError> {
        let path = &item.target.path;
        let name = &item.target.name;
        let raw = read_limited(self.fs.as_ref(), path)?.ok_or(AppError::TextFileTooLarge {
            limit_mib: TEXT_CONVERT_MAX_BYTES / (1024 * 1024),
        })?;
        let output = match plan_conversion(&raw, item.source, self.target, self.eol)? {
            ConvertPlan::Unchanged => return Ok(false),
            ConvertPlan::Rewrite(output) => output,
        };

        let parent = self.fs.parent(path).ok_or(AppError::Unsupported)?;
        let (bak, bak_name) = reserve_backup(w, &parent, name)?;
        let backed_up = (|| -> Result<(), AppError> {
            let mut writer = w.open_write(&bak, Some(raw.len() as u64), None, None)?;
            writer.write_all(&raw).map_err(AppError::Io)?;
            writer.flush().map_err(AppError::from_io)?;
            Ok(())
        })();
        if let Err(e) = backed_up {
            cleanup(w, &[bak]);
            return Err(e);
        }

        // A failure of the open leaves the original intact, so clean up the `.bak`.
        let mut writer = match w.open_overwrite_existing(path) {
            Ok(writer) => writer,
            Err(e) => {
                cleanup(w, &[bak]);
                return Err(e);
            }
        };
        // A failure from here on may have damaged the original. The `.bak` is the only means of
        // restoring it, so always keep it.
        let written = writer
            .write_all(&output)
            .and_then(|()| writer.flush())
            .map_err(AppError::from_io);
        drop(writer);
        if let Err(e) = written {
            outcome.preserved_backups.push(bak_name);
            return Err(e);
        }

        if self.keep_backup {
            outcome.backups.push(bak_name);
        } else {
            cleanup(w, &[bak]);
        }
        Ok(true)
    }
}

impl FileJob for ConvertTextJob {
    fn op_type(&self) -> usize {
        file_op::CONVERT_TEXT
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let w = writable(self.fs.as_ref())?;
        // Treat only a `.bak` reserved with `create_file` as our own. This holds only with a
        // `create_file` that rejects an existing item, so do not start on an FS that does not
        // declare it.
        if !w.supports_exclusive_create() {
            return Err(AppError::Unsupported);
        }
        let total = self.items.len();
        let mut outcome = ConvertTextOutcome::default();
        let mut failures: Vec<(String, AppError)> = Vec::new();
        let mut untried: Vec<String> = Vec::new();
        let mut cancelled = false;
        for (i, item) in self.items.iter().enumerate() {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                cancelled = true;
                break;
            }
            report_named_item_progress(ctx, total, i, item.target.name.clone());
            match self.convert_one(w, item, &mut outcome) {
                Ok(true) => outcome.converted.push(item.target.name.clone()),
                Ok(false) => outcome.unchanged.push(item.target.name.clone()),
                Err(e) => {
                    let lost = crate::domain::connection_provider::is_connection_lost(&e);
                    log::warn!(
                        "Failed to convert text: {}: {e}",
                        item.target.path.display()
                    );
                    failures.push((item.target.name.clone(), e));
                    if lost {
                        // The connection itself was lost. Do not make the rest reconnect and
                        // re-authenticate one by one.
                        untried = self.items[i + 1..]
                            .iter()
                            .map(|it| it.target.name.clone())
                            .collect();
                        break;
                    }
                }
            }
        }
        // Put the fact that entities were rewritten (including those that failed in the middle of
        // the rewrite) into the completion notification, independent of success or failure. This is
        // so that even when the job ends with `Err` through a partial failure or cancellation, the
        // record is pushed onto the history and the old Redo is discarded — without pushing it, the
        // next `Z` would undo the unrelated previous operation, and the old Redo would hit the
        // already rewritten entity (`UndoController::has_mutation_evidence`).
        let changed_any = !outcome.converted.is_empty() || !outcome.preserved_backups.is_empty();
        *ctx.transfer_undo.borrow_mut() = Some(crate::application::job_manager::TransferUndoInfo {
            changed_any,
            clean: failures.is_empty() && untried.is_empty() && !cancelled,
            ..Default::default()
        });
        *self.outcome.lock().unwrap_or_else(|e| e.into_inner()) = outcome;
        bulk_change_result(
            total == 1,
            failures,
            untried,
            cancelled,
            |names, cause, mixed| AppError::TextNotConverted {
                names,
                cause,
                mixed,
            },
        )
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self
            .items
            .iter()
            .map(|i| SubjectItem::of(i.target.name.clone(), &i.target.path));
        Some(OperationSubjects::new(items, None))
    }
}
