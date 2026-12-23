use crate::application::job_manager::{
    DuplicateNameResolvedNotifier, DuplicateNameResolvedPayload, FileOperationNotifier,
    FolderSizeNotifier, FolderSizeUpdate, InfoLinksNotifier, InfoLinksPayload,
    InfoMetadataNotifier, InfoMetadataPayload, JobId, ListDirCompletion, ListDirPartial,
    ListDirectoryNotifier, MetadataScanCompletion, MetadataScanNotifier, PreviewReadyNotifier,
    PreviewReadyPayload, RoleResolvedNotifier, RoleResolvedPayload, ShortcutResolvedNotifier,
    ShortcutResolvedPayload, SortDoneCompletion, SortDoneNotifier, TransferReport,
    TransferUndoInfo, TreeExpansionCompletion, TreeExpansionNotifier,
};
use crate::domain::error::AppError;
use crate::domain::file_system::{ByteProgressScope, ProgressInfo};
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use std::collections::HashMap;
use std::sync::atomic::{AtomicIsize, Ordering};
use windows::Win32::Foundation::HWND;

/// The progress payload forwarded by `AppMessage::FileOpProgress`.
///
/// A `JobId` is bundled so that it can be told which job's progress it is.
pub struct ProgressPayload {
    pub job_id: JobId,
    pub info: ProgressInfo,
}

/// The completion payload forwarded by `AppMessage::FileOpComplete`.
///
/// This payload is always forwarded, including on success and cancellation, and the completed job
/// is identified by its `JobId`.
pub struct CompletePayload {
    pub job_id: JobId,
    pub op_type: usize,
    pub result: Result<(), AppError>,
    /// The "actually created destination" captured by a copy/move job (the Undo foundation, #560).
    /// `None` for other operations.
    pub transfer_undo: Option<TransferUndoInfo>,
    /// The list of **items that were not carried** by a copy/move job (#1904). `None` when there
    /// is nothing to report — the receiving side uses this as the signal for "whether to show the
    /// list on completion". Always `None` for other operations.
    pub transfer_report: Option<TransferReport>,
    /// The targets of the operation a job declared (`FileJob::log_subjects`; the material for the
    /// persistent operation log, #1449). `None` for jobs that do not record (read-only or internal
    /// ones).
    pub subjects: Option<crate::application::operation_log::OperationSubjects>,
}

/// The notification target that forwards notifications from job threads to the UI thread with
/// `post_app_message`.
///
/// `Send` / `Sync` are left to **automatic derivation** (#2044). That is why the `HWND` is held in
/// an `AtomicIsize`. The impl site of `FileOperationNotifier: Send + Sync` checks it, so adding a
/// non-`Send` field produces a diagnostic there.
pub struct FileOperationWindowsNotifier {
    hwnd: AtomicIsize,
    /// Holds each job's last send time and kind, for throttling progress notifications.
    last_update_time: std::sync::Mutex<HashMap<JobId, (std::time::Instant, ByteProgressScope)>>,
}

/// Whether a progress report is sent `elapsed` after the last one of its job. The one that ends the
/// question about tagged files (#3484) always is: nothing may follow it for a long time, for example
/// behind an overwrite confirmation, and the text of the question would stay.
fn is_due(elapsed: std::time::Duration, last: ByteProgressScope, now: ByteProgressScope) -> bool {
    elapsed >= std::time::Duration::from_millis(100)
        || (last == ByteProgressScope::CheckingTags && now != last)
}

impl FileOperationWindowsNotifier {
    pub fn new(hwnd: HWND) -> Self {
        Self {
            hwnd: AtomicIsize::new(hwnd.0 as isize),
            last_update_time: std::sync::Mutex::new(HashMap::new()),
        }
    }

    pub fn set_hwnd(&self, hwnd: HWND) {
        self.hwnd.store(hwnd.0 as isize, Ordering::Relaxed);
    }
}

impl FileOperationNotifier for FileOperationWindowsNotifier {
    fn notify_progress(&self, job_id: JobId, info: ProgressInfo) {
        let is_complete = info.total_items > 0 && info.processed_items >= info.total_items;

        // Throttle per job. The completion notification (is_complete) bypasses the throttle, and at
        // the same time removes that job's entry to keep the map from growing.
        if let Ok(mut last_map) = self.last_update_time.lock() {
            if is_complete {
                last_map.remove(&job_id);
            } else {
                let now = std::time::Instant::now();
                if let Some((time, scope)) = last_map.get(&job_id)
                    && !is_due(now.duration_since(*time), *scope, info.byte_scope)
                {
                    return;
                }
                last_map.insert(job_id, (now, info.byte_scope));
            }
        }

        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        if hwnd_val == 0 {
            return;
        }

        // Wrap it in the typed enum and carry it with the single WM_APP_DISPATCH. The ownership
        // transfer and the self-reclaim on a post failure are handled centrally by post_app_message
        // (the receiving side, app_messages::handle, reclaims it).
        post_app_message(
            HWND(hwnd_val as *mut _),
            AppMessage::FileOpProgress(ProgressPayload { job_id, info }),
        );
    }

    fn notify_complete(
        &self,
        job_id: JobId,
        op_type: usize,
        result: Result<(), AppError>,
        transfer_undo: Option<TransferUndoInfo>,
        transfer_report: Option<TransferReport>,
        subjects: Option<crate::application::operation_log::OperationSubjects>,
    ) {
        // Always release that job's entry, so that no throttling state remains even if we get here
        // on an error or cancellation without the final progress (is_complete) having arrived.
        if let Ok(mut last_map) = self.last_update_time.lock() {
            last_map.remove(&job_id);
        }

        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        if hwnd_val == 0 {
            return;
        }

        // The payload is always forwarded, to carry the JobId in all of success, cancellation and
        // failure.
        post_app_message(
            HWND(hwnd_val as *mut _),
            AppMessage::FileOpComplete(Box::new(CompletePayload {
                job_id,
                op_type,
                result,
                transfer_undo,
                transfer_report,
                subjects,
            })),
        );
    }
}

impl ListDirectoryNotifier for FileOperationWindowsNotifier {
    fn notify_list_complete(&self, completion: ListDirCompletion) {
        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        if hwnd_val == 0 {
            return;
        }
        post_app_message(
            HWND(hwnd_val as *mut _),
            AppMessage::ListDirComplete(completion),
        );
    }

    fn notify_list_partial(&self, partial: ListDirPartial) {
        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        if hwnd_val == 0 {
            return;
        }
        post_app_message(
            HWND(hwnd_val as *mut _),
            AppMessage::ListDirPartial(partial),
        );
    }
}

impl RoleResolvedNotifier for FileOperationWindowsNotifier {
    fn notify_role_resolved(&self, payload: RoleResolvedPayload) {
        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        if hwnd_val == 0 {
            return;
        }
        post_app_message(HWND(hwnd_val as *mut _), AppMessage::RoleResolved(payload));
    }
}

impl SortDoneNotifier for FileOperationWindowsNotifier {
    fn notify_sort_done(&self, completion: SortDoneCompletion) {
        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        if hwnd_val == 0 {
            return;
        }
        post_app_message(HWND(hwnd_val as *mut _), AppMessage::SortDone(completion));
    }
}

impl MetadataScanNotifier for FileOperationWindowsNotifier {
    fn notify_metadata_scanned(&self, completion: MetadataScanCompletion) {
        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        if hwnd_val == 0 {
            return;
        }
        post_app_message(
            HWND(hwnd_val as *mut _),
            AppMessage::MetadataScanned(completion),
        );
    }
}

impl InfoMetadataNotifier for FileOperationWindowsNotifier {
    fn notify_info_metadata(&self, payload: InfoMetadataPayload) {
        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        if hwnd_val == 0 {
            return;
        }
        post_app_message(
            HWND(hwnd_val as *mut _),
            AppMessage::InfoMetadataReady(payload),
        );
    }
}

impl InfoLinksNotifier for FileOperationWindowsNotifier {
    fn notify_info_links(&self, payload: InfoLinksPayload) {
        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        if hwnd_val == 0 {
            return;
        }
        post_app_message(
            HWND(hwnd_val as *mut _),
            AppMessage::InfoLinksReady(payload),
        );
    }
}

impl PreviewReadyNotifier for FileOperationWindowsNotifier {
    fn notify_preview_ready(&self, payload: PreviewReadyPayload) {
        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        if hwnd_val == 0 {
            return;
        }
        post_app_message(HWND(hwnd_val as *mut _), AppMessage::PreviewReady(payload));
    }
}

impl ShortcutResolvedNotifier for FileOperationWindowsNotifier {
    fn notify_shortcut_resolved(&self, payload: ShortcutResolvedPayload) {
        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        if hwnd_val == 0 {
            return;
        }
        post_app_message(
            HWND(hwnd_val as *mut _),
            AppMessage::ShortcutResolved(payload),
        );
    }
}

impl DuplicateNameResolvedNotifier for FileOperationWindowsNotifier {
    fn notify_duplicate_name_resolved(&self, payload: DuplicateNameResolvedPayload) {
        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        if hwnd_val == 0 {
            return;
        }
        post_app_message(
            HWND(hwnd_val as *mut _),
            AppMessage::DuplicateNameResolved(payload),
        );
    }
}

impl FolderSizeNotifier for FileOperationWindowsNotifier {
    fn notify_folder_size(&self, payload: FolderSizeUpdate) {
        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        if hwnd_val == 0 {
            return;
        }
        post_app_message(
            HWND(hwnd_val as *mut _),
            AppMessage::FolderSizeUpdate(payload),
        );
    }
}

impl TreeExpansionNotifier for FileOperationWindowsNotifier {
    fn notify_tree_expansion_complete(&self, completion: TreeExpansionCompletion) {
        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        if hwnd_val == 0 {
            return;
        }
        post_app_message(
            HWND(hwnd_val as *mut _),
            AppMessage::TreeExpandComplete(completion),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Fails when: the report that ends the question about tagged files is throttled (its text would
    /// stay behind an overwrite confirmation), or the other reports no longer are.
    #[test]
    fn the_end_of_the_tag_question_is_not_throttled() {
        use ByteProgressScope::{CheckingTags, Item, Job};
        let soon = Duration::from_millis(10);
        assert!(is_due(soon, CheckingTags, Item));
        assert!(!is_due(soon, CheckingTags, CheckingTags));
        assert!(!is_due(soon, Item, CheckingTags));
        assert!(!is_due(soon, Job, Job));
        assert!(is_due(Duration::from_millis(100), Job, Job));
    }
}
