//! The job that rotates image files and writes them back (#2016).
//!
//! The rotation itself (WIC, the lossless check for JPEG, the atomic replacement) is done by the
//! implementation of [`ImageRotator`]. This file sticks to the job's container — progress and
//! cancellation, sorting into results, and aggregating partial failures.
//!
//! A JPEG that cannot be rotated losslessly (`NeedsReencode`) and an unsupported format
//! (`Unsupported`) are **not failures**. They are sorted into the results untouched, and the UI
//! shows the counts separately.

use super::file_op;
use super::jobs::{FileJob, JobContext, bulk_change_result, report_named_item_progress};
use crate::application::image_rotate::{ImageRotator, QuarterTurn, RotateMode, RotateResult};
use crate::domain::error::AppError;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

/// One file to rotate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RotateTarget {
    pub path: PathBuf,
    /// Display name.
    pub name: String,
}

/// The progress and result of a rotate job. Even when it ends with an error, the part done so far
/// has been written.
#[derive(Default, Debug, Clone)]
pub struct RotateImagesOutcome {
    /// Paths of the files that were actually rotated (in the spelling of the input; the material
    /// for the Undo record).
    pub rotated: Vec<PathBuf>,
    /// Items that could not be rotated losslessly and were left untouched (held as whole targets
    /// so that the re-encode can be requested again).
    pub needs_reencode: Vec<RotateTarget>,
    /// Display names of the items whose format was unsupported.
    pub unsupported: Vec<String>,
    /// Display names of the items that were rotated by re-encoding the JPEG.
    pub reencoded: Vec<String>,
}

/// The job that rotates image files and writes them back. An item that fails is skipped and the
/// job continues, and the failures are aggregated and returned ([`bulk_change_result`]). If the
/// connection itself is lost, the rest are not tried.
pub struct RotateImagesJob {
    pub items: Vec<RotateTarget>,
    pub turn: QuarterTurn,
    pub mode: RotateMode,
    pub rotator: Arc<dyn ImageRotator>,
    pub outcome: Arc<Mutex<RotateImagesOutcome>>,
}

impl FileJob for RotateImagesJob {
    fn op_type(&self) -> usize {
        file_op::ROTATE_IMAGES
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let total = self.items.len();
        let mut outcome = RotateImagesOutcome::default();
        let mut failures: Vec<(String, AppError)> = Vec::new();
        let mut untried: Vec<String> = Vec::new();
        let mut cancelled = false;
        for (i, item) in self.items.iter().enumerate() {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                cancelled = true;
                break;
            }
            report_named_item_progress(ctx, total, i, item.name.clone());
            match self.rotator.rotate(&item.path, self.turn, self.mode) {
                Ok(RotateResult::Rotated { reencoded }) => {
                    outcome.rotated.push(item.path.clone());
                    if reencoded {
                        outcome.reencoded.push(item.name.clone());
                    }
                }
                Ok(RotateResult::NeedsReencode) => outcome.needs_reencode.push(item.clone()),
                Ok(RotateResult::Unsupported) => outcome.unsupported.push(item.name.clone()),
                Err(AppError::OperationCancelled) => {
                    cancelled = true;
                    break;
                }
                Err(e) => {
                    let lost = crate::domain::connection_provider::is_connection_lost(&e);
                    log::warn!("Failed to rotate image: {}: {e}", item.path.display());
                    failures.push((item.name.clone(), e));
                    if lost {
                        untried = self.items[i + 1..]
                            .iter()
                            .map(|it| it.name.clone())
                            .collect();
                        break;
                    }
                }
            }
        }
        // Put the fact that rotated entities exist into the completion notification, independent of
        // success or failure. This is so that even when the job ends with `Err` through a partial
        // failure or cancellation, the record is pushed onto the history and the old Redo is
        // discarded (without pushing it, the next `Z` would undo the unrelated previous
        // operation). `items` is the pairs of paths that could be rotated (the same shape as the
        // bulk attribute change).
        *ctx.transfer_undo.borrow_mut() = Some(crate::application::job_manager::TransferUndoInfo {
            items: outcome
                .rotated
                .iter()
                .map(|p| (p.clone(), p.clone()))
                .collect(),
            changed_any: !outcome.rotated.is_empty(),
            clean: failures.is_empty() && untried.is_empty() && !cancelled,
            ..Default::default()
        });
        *self.outcome.lock().unwrap_or_else(|e| e.into_inner()) = outcome;
        bulk_change_result(
            total == 1,
            failures,
            untried,
            cancelled,
            |names, cause, mixed| AppError::ImageNotRotated {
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
            .map(|i| SubjectItem::of(i.name.clone(), &i.path));
        Some(OperationSubjects::new(items, None))
    }
}
