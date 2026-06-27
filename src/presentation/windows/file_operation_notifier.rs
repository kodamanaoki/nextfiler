use crate::application::job_manager::{
    FileOperationNotifier, JobId, ListDirCompletion, ListDirPartial, ListDirectoryNotifier,
    RoleResolvedNotifier, RoleResolvedPayload, SortDoneCompletion, SortDoneNotifier,
    TransferUndoInfo, TreeExpansionCompletion, TreeExpansionNotifier, WM_APP_LIST_DIR_COMPLETE,
    WM_APP_LIST_DIR_PARTIAL, WM_APP_ROLE_RESOLVED, WM_APP_SORT_DONE, WM_APP_TREE_EXPAND_COMPLETE,
};
use crate::domain::error::AppError;
use crate::domain::file_system::ProgressInfo;
use std::collections::HashMap;
use std::sync::atomic::{AtomicIsize, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

pub const WM_APP_FILE_OP_COMPLETE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP
    + crate::presentation::constants::msg::WM_APP_OFFSET_FILE_OP_COMPLETE;
pub const WM_APP_FILE_OP_PROGRESS: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP
    + crate::presentation::constants::msg::WM_APP_OFFSET_FILE_OP_PROGRESS;

/// `WM_APP_FILE_OP_PROGRESS` の `LPARAM` で転送される進捗ペイロード。
///
/// どのジョブの進捗かを区別できるよう `JobId` を同梱する。
pub struct ProgressPayload {
    pub job_id: JobId,
    pub info: ProgressInfo,
}

/// `WM_APP_FILE_OP_COMPLETE` の `LPARAM` で転送される完了ペイロード。
///
/// 成功・キャンセル時も含め常にこのペイロードを転送し、`JobId` で完了したジョブを特定する。
pub struct CompletePayload {
    pub job_id: JobId,
    pub op_type: usize,
    pub result: Result<(), AppError>,
    /// copy/move ジョブが捕捉した「実際に作られた宛先」（Undo 基盤 #560）。他操作は `None`。
    pub transfer_undo: Option<TransferUndoInfo>,
}

pub struct FileOperationWindowsNotifier {
    hwnd: AtomicIsize,
    /// 進捗通知のスロットリング用に、ジョブごとの最終送信時刻を保持する。
    last_update_time: std::sync::Mutex<HashMap<JobId, std::time::Instant>>,
}

unsafe impl Send for FileOperationWindowsNotifier {}
unsafe impl Sync for FileOperationWindowsNotifier {}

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

        // Box::into_raw で所有権を LPARAM に転送する。
        // 受信側（handle_file_op_progress）が Box::from_raw で回収する責任を持つ。
        // PostMessageW が失敗した場合はここで所有権を回収して解放する。
        let ptr = Box::into_raw(Box::new(ProgressPayload { job_id, info }));
        // SAFETY: hwnd_val は非ゼロであることが保証されており、ptr は直前の
        // Box::into_raw で生成した有効な非ヌルポインタである。
        unsafe {
            if PostMessageW(
                Some(HWND(hwnd_val as *mut _)),
                WM_APP_FILE_OP_PROGRESS,
                WPARAM(0),
                LPARAM(ptr as isize),
            )
            .is_err()
            {
                // SAFETY: ptr は直前の Box::into_raw から取得したもので、PostMessageW が
                // 失敗したためメッセージキューへの転送は行われていない。
                // ここで所有権を回収してリークを防ぐ。
                drop(Box::from_raw(ptr));
            }
        }
    }

    fn notify_complete(
        &self,
        job_id: JobId,
        op_type: usize,
        result: Result<(), AppError>,
        transfer_undo: Option<TransferUndoInfo>,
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
        // Box::into_raw で所有権を LPARAM に転送し、受信側が Box::from_raw で回収する。
        let ptr = Box::into_raw(Box::new(CompletePayload {
            job_id,
            op_type,
            result,
            transfer_undo,
        }));
        // SAFETY: hwnd_val は非ゼロであることが保証されており、ptr は直前の
        // Box::into_raw で生成した有効な非ヌルポインタである。
        unsafe {
            if PostMessageW(
                Some(HWND(hwnd_val as *mut _)),
                WM_APP_FILE_OP_COMPLETE,
                WPARAM(0),
                LPARAM(ptr as isize),
            )
            .is_err()
            {
                // SAFETY: ptr は直前の Box::into_raw から取得したもので、PostMessageW が
                // 失敗したためメッセージキューへの転送は行われていない。
                // ここで所有権を回収してリークを防ぐ。
                drop(Box::from_raw(ptr));
            }
        }
    }
}

impl ListDirectoryNotifier for FileOperationWindowsNotifier {
    fn notify_list_complete(&self, completion: ListDirCompletion) {
        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        if hwnd_val == 0 {
            return;
        }
        let job_id_raw = completion.job_id.to_raw();
        // Box::into_raw で所有権を LPARAM に転送する。受信側 (handle_list_dir_complete) が
        // Box::from_raw で回収する責任を持つ。PostMessageW が失敗した場合はここで回収。
        let ptr = Box::into_raw(Box::new(completion));
        // SAFETY: hwnd_val は非ゼロであることが保証されており、ptr は直前の
        // Box::into_raw で生成した有効な非ヌルポインタである。
        unsafe {
            if PostMessageW(
                Some(HWND(hwnd_val as *mut _)),
                WM_APP_LIST_DIR_COMPLETE,
                WPARAM(job_id_raw as usize),
                LPARAM(ptr as isize),
            )
            .is_err()
            {
                // SAFETY: ptr は直前の Box::into_raw から取得したもので、PostMessageW が
                // 失敗したためメッセージキューへの転送は行われていない。
                // ここで所有権を回収してリークを防ぐ。
                drop(Box::from_raw(ptr));
            }
        }
    }

    fn notify_list_partial(&self, partial: ListDirPartial) {
        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        if hwnd_val == 0 {
            return;
        }
        let job_id_raw = partial.job_id.to_raw();
        // Box::into_raw で所有権を LPARAM に転送する。受信側 (handle_list_dir_partial) が
        // Box::from_raw で回収する責任を持つ。PostMessageW が失敗した場合はここで回収。
        let ptr = Box::into_raw(Box::new(partial));
        // SAFETY: hwnd_val は非ゼロであることが保証されており、ptr は直前の
        // Box::into_raw で生成した有効な非ヌルポインタである。
        unsafe {
            if PostMessageW(
                Some(HWND(hwnd_val as *mut _)),
                WM_APP_LIST_DIR_PARTIAL,
                WPARAM(job_id_raw as usize),
                LPARAM(ptr as isize),
            )
            .is_err()
            {
                // SAFETY: ptr は直前の Box::into_raw から取得したもので、PostMessageW が
                // 失敗したためメッセージキューへの転送は行われていない。所有権を回収しリークを防ぐ。
                drop(Box::from_raw(ptr));
            }
        }
    }
}

impl RoleResolvedNotifier for FileOperationWindowsNotifier {
    fn notify_role_resolved(&self, payload: RoleResolvedPayload) {
        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        if hwnd_val == 0 {
            return;
        }
        // Box::into_raw で所有権を LPARAM に転送する。受信側 (handle_role_resolved) が
        // Box::from_raw で回収する責任を持つ。PostMessageW が失敗した場合はここで回収。
        let ptr = Box::into_raw(Box::new(payload));
        // SAFETY: hwnd_val は非ゼロであることが保証されており、ptr は直前の
        // Box::into_raw で生成した有効な非ヌルポインタである。
        unsafe {
            if PostMessageW(
                Some(HWND(hwnd_val as *mut _)),
                WM_APP_ROLE_RESOLVED,
                WPARAM(0),
                LPARAM(ptr as isize),
            )
            .is_err()
            {
                drop(Box::from_raw(ptr));
            }
        }
    }
}

impl SortDoneNotifier for FileOperationWindowsNotifier {
    fn notify_sort_done(&self, completion: SortDoneCompletion) {
        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        if hwnd_val == 0 {
            return;
        }
        let job_id_raw = completion.job_id.to_raw();
        // Box::into_raw で所有権を LPARAM に転送する。受信側 (handle_sort_done) が
        // Box::from_raw で回収する責任を持つ。PostMessageW が失敗した場合はここで回収。
        let ptr = Box::into_raw(Box::new(completion));
        // SAFETY: hwnd_val は非ゼロであることが保証されており、ptr は直前の
        // Box::into_raw で生成した有効な非ヌルポインタである。
        unsafe {
            if PostMessageW(
                Some(HWND(hwnd_val as *mut _)),
                WM_APP_SORT_DONE,
                WPARAM(job_id_raw as usize),
                LPARAM(ptr as isize),
            )
            .is_err()
            {
                // SAFETY: ptr は直前の Box::into_raw から取得したもので、PostMessageW が
                // 失敗したためメッセージキューへの転送は行われていない。所有権を回収しリークを防ぐ。
                drop(Box::from_raw(ptr));
            }
        }
    }
}

impl TreeExpansionNotifier for FileOperationWindowsNotifier {
    fn notify_tree_expansion_complete(&self, completion: TreeExpansionCompletion) {
        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        if hwnd_val == 0 {
            return;
        }
        let job_id_raw = completion.job_id.to_raw();
        // Box::into_raw で所有権を LPARAM に転送する。受信側 (handle_tree_expansion_complete) が
        // Box::from_raw で回収する責任を持つ。PostMessageW が失敗した場合はここで回収。
        let ptr = Box::into_raw(Box::new(completion));
        // SAFETY: hwnd_val は非ゼロであることが保証されており、ptr は直前の
        // Box::into_raw で生成した有効な非ヌルポインタである。
        unsafe {
            if PostMessageW(
                Some(HWND(hwnd_val as *mut _)),
                WM_APP_TREE_EXPAND_COMPLETE,
                WPARAM(job_id_raw as usize),
                LPARAM(ptr as isize),
            )
            .is_err()
            {
                // SAFETY: ptr は直前の Box::into_raw から取得したもので、PostMessageW が
                // 失敗したためメッセージキューへの転送は行われていない。
                // ここで所有権を回収してリークを防ぐ。
                drop(Box::from_raw(ptr));
            }
        }
    }
}
