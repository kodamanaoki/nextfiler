use crate::application::job_manager::{
    DuplicateNameResolvedNotifier, DuplicateNameResolvedPayload, FileOperationNotifier,
    FolderSizeNotifier, FolderSizeUpdate, InfoMetadataNotifier, InfoMetadataPayload, JobId,
    ListDirCompletion, ListDirPartial, ListDirectoryNotifier, MetadataScanCompletion,
    MetadataScanNotifier, PreviewReadyNotifier, PreviewReadyPayload, RoleResolvedNotifier,
    RoleResolvedPayload, ShortcutResolvedNotifier, ShortcutResolvedPayload, SortDoneCompletion,
    SortDoneNotifier, TransferReport, TransferUndoInfo, TreeExpansionCompletion,
    TreeExpansionNotifier,
};
use crate::domain::error::AppError;
use crate::domain::file_system::ProgressInfo;
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use std::collections::HashMap;
use std::sync::atomic::{AtomicIsize, Ordering};
use windows::Win32::Foundation::HWND;

/// `AppMessage::FileOpProgress` で転送される進捗ペイロード。
///
/// どのジョブの進捗かを区別できるよう `JobId` を同梱する。
pub struct ProgressPayload {
    pub job_id: JobId,
    pub info: ProgressInfo,
}

/// `AppMessage::FileOpComplete` で転送される完了ペイロード。
///
/// 成功・キャンセル時も含め常にこのペイロードを転送し、`JobId` で完了したジョブを特定する。
pub struct CompletePayload {
    pub job_id: JobId,
    pub op_type: usize,
    pub result: Result<(), AppError>,
    /// copy/move ジョブが捕捉した「実際に作られた宛先」（Undo 基盤 #560）。他操作は `None`。
    pub transfer_undo: Option<TransferUndoInfo>,
    /// copy/move ジョブで**運ばれなかった項目**の一覧（#1904）。報せることが無ければ `None`
    /// ——受け取り側はこれを「完了時に一覧を出すか」の合図に使う。他操作は常に `None`。
    pub transfer_report: Option<TransferReport>,
    /// ジョブが宣言した操作の対象（`FileJob::log_subjects`。永続操作ログ #1449 の材料）。
    /// 記録しないジョブ（読むだけ・内部用）は `None`。
    pub subjects: Option<crate::application::operation_log::OperationSubjects>,
}

/// ジョブスレッドからの通知を `post_app_message` で UI スレッドへ転送する通知先。
///
/// `Send` / `Sync` は**自動導出**に任せる（#2044）。`HWND` を `AtomicIsize` で持つのはそのため。
/// `FileOperationNotifier: Send + Sync` の impl 地点が検査するので、`Send` でないフィールドを
/// 足せばそこで診断が出る。
pub struct FileOperationWindowsNotifier {
    hwnd: AtomicIsize,
    /// 進捗通知のスロットリング用に、ジョブごとの最終送信時刻を保持する。
    last_update_time: std::sync::Mutex<HashMap<JobId, std::time::Instant>>,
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

        // ジョブ単位でスロットリングする。完了通知（is_complete）はスロットルをバイパスし、
        // 同時に当該ジョブのエントリを除去してマップの肥大化を防ぐ。
        if let Ok(mut last_map) = self.last_update_time.lock() {
            if is_complete {
                last_map.remove(&job_id);
            } else {
                let now = std::time::Instant::now();
                if let Some(time) = last_map.get(&job_id)
                    && now.duration_since(*time) < std::time::Duration::from_millis(100)
                {
                    return;
                }
                last_map.insert(job_id, now);
            }
        }

        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        if hwnd_val == 0 {
            return;
        }

        // 型付き enum へ内包して単一 WM_APP_DISPATCH で搬送する。所有権移転・投函失敗時の
        // 自己回収は post_app_message が一元的に担う（受信側 app_messages::handle が回収）。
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
        // エラー・キャンセルで最終進捗（is_complete）が届かないままここへ来ても
        // スロットリング状態が残らないよう、当該ジョブのエントリを必ず解放する。
        if let Ok(mut last_map) = self.last_update_time.lock() {
            last_map.remove(&job_id);
        }

        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        if hwnd_val == 0 {
            return;
        }

        // 成功・キャンセル・失敗いずれの場合も JobId を載せるため、常にペイロードを転送する。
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
