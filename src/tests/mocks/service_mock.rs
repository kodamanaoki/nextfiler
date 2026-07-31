use crate::application::job_manager::{FileOperationNotifier, JobId};
use crate::domain::ProgressInfo;
use crate::domain::error::AppError;
use crate::presentation::dialogs::service::{DialogService, ProgressDialog};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;

pub type CompletionLog = (usize, Result<(), String>);

pub struct CapturingFileOperationNotifier {
    pub progress: Arc<Mutex<Vec<ProgressInfo>>>,
    pub completions: Arc<Mutex<Vec<CompletionLog>>>,
    /// 完了通知に載った `TransferUndoInfo`（実績）。ジョブが「実際に適用/転送できた分」を
    /// 成否に関わらず正しく報告しているかを検証するために保持する（#939）。
    pub transfer_undos: Arc<Mutex<Vec<Option<crate::application::job_manager::TransferUndoInfo>>>>,
}

impl Default for CapturingFileOperationNotifier {
    fn default() -> Self {
        Self::new()
    }
}

impl CapturingFileOperationNotifier {
    pub fn new() -> Self {
        Self {
            progress: Arc::new(Mutex::new(Vec::new())),
            completions: Arc::new(Mutex::new(Vec::new())),
            transfer_undos: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

unsafe impl Send for CapturingFileOperationNotifier {}
unsafe impl Sync for CapturingFileOperationNotifier {}

impl FileOperationNotifier for CapturingFileOperationNotifier {
    fn notify_progress(&self, _job_id: JobId, info: ProgressInfo) {
        self.progress.lock().unwrap().push(info);
    }

    fn notify_complete(
        &self,
        _job_id: JobId,
        op_type: usize,
        result: Result<(), AppError>,
        transfer_undo: Option<crate::application::job_manager::TransferUndoInfo>,
    ) {
        let res: Result<(), String> = result.map_err(|e| e.to_string());
        self.completions.lock().unwrap().push((op_type, res));
        self.transfer_undos.lock().unwrap().push(transfer_undo);
    }
}

pub struct MockProgressDialog;
impl ProgressDialog for MockProgressDialog {
    fn show(
        &mut self,
        _title: &str,
        _operation: &str,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> anyhow::Result<()> {
        Ok(())
    }
    fn set_progress(&self, _info: &crate::domain::file_system::ProgressInfo) {}
    fn set_operation_label(&self, _text: &str) {}
    fn reveal(&self) {}
    fn close(&mut self) {}
}
unsafe impl Send for MockProgressDialog {}
unsafe impl Sync for MockProgressDialog {}

type RegisteredFolderDialogResult = (Option<String>, bool);

pub struct MockDialogService {
    pub error_calls: Arc<Mutex<Vec<(String, String)>>>,
    pub confirm_results: Arc<Mutex<VecDeque<bool>>>,
    pub rename_results: Arc<Mutex<VecDeque<Option<String>>>>,
    pub delete_confirm_results: Arc<Mutex<VecDeque<bool>>>,
    /// 直近の削除確認ダイアログに渡された表示名一覧（実名が渡ることの検証用）。
    pub delete_confirm_names: Arc<Mutex<Vec<String>>>,
    /// 直近の削除確認ダイアログが恒久削除として呼ばれたか（#862）。
    pub delete_confirm_permanent: Arc<Mutex<Option<bool>>>,
    pub overwrite_results: Arc<
        Mutex<VecDeque<crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice>>,
    >,
    /// 上書き確認ダイアログに渡された競合情報の記録（#801 の比較材料の検証用）。
    pub overwrite_conflicts: Arc<Mutex<Vec<crate::domain::job_ui::ConflictInfo>>>,
    pub registered_folder_results: Arc<Mutex<VecDeque<RegisteredFolderDialogResult>>>,
    /// 一括リネームダイアログ（#935）の戻り値。`None` を積むとキャンセル相当。
    pub batch_rename_results:
        Arc<Mutex<VecDeque<Option<crate::application::batch_rename::RenamePlan>>>>,
    /// 直近の一括リネームダイアログに渡された `(パス, 表示名)` 一覧（対象の検証用）。
    pub batch_rename_items: Arc<Mutex<Vec<(std::path::PathBuf, String)>>>,
    /// フォルダ比較ダイアログ（#861）の戻り値。`None` を積むとキャンセル相当。
    pub compare_results:
        Arc<Mutex<VecDeque<Option<crate::application::folder_compare::CompareCriteria>>>>,
    /// 直近のフォルダ比較ダイアログに渡された逆ペインのパス（比較相手の検証用）。
    pub compare_other_path: Arc<Mutex<Option<String>>>,
    /// 同期プレビュー（#940）の戻り値。`None` を積むとキャンセル相当。
    pub sync_preview_results:
        Arc<Mutex<VecDeque<Option<crate::application::folder_sync::SyncPlan>>>>,
    /// 直近の同期プレビューに渡された走査結果（差分の検証用）。
    pub sync_preview_scan: Arc<Mutex<Option<crate::application::folder_sync::SyncScan>>>,
    /// 直近の同期プレビューに渡された `(左, 右)` の表示パス（向きの検証用）。
    pub sync_preview_paths: Arc<Mutex<Option<(String, String)>>>,
    /// 入力ダイアログ（`show_input_dialog`）の戻り値。`None` を積むとキャンセル相当。
    pub input_results: Arc<Mutex<VecDeque<Option<String>>>>,
    /// 入力ダイアログに渡された `(タイトル, 初期値)` の記録（#1087 の複製名の検証用）。
    /// ダイアログを開いたかどうかの判定にも使う。
    pub input_calls: Arc<Mutex<Vec<(String, String)>>>,
}

impl MockDialogService {
    pub fn new() -> Self {
        Self {
            error_calls: Arc::new(Mutex::new(Vec::new())),
            confirm_results: Arc::new(Mutex::new(VecDeque::new())),
            rename_results: Arc::new(Mutex::new(VecDeque::new())),
            delete_confirm_results: Arc::new(Mutex::new(VecDeque::new())),
            delete_confirm_names: Arc::new(Mutex::new(Vec::new())),
            delete_confirm_permanent: Arc::new(Mutex::new(None)),
            overwrite_results: Arc::new(Mutex::new(VecDeque::new())),
            overwrite_conflicts: Arc::new(Mutex::new(Vec::new())),
            registered_folder_results: Arc::new(Mutex::new(VecDeque::new())),
            batch_rename_results: Arc::new(Mutex::new(VecDeque::new())),
            batch_rename_items: Arc::new(Mutex::new(Vec::new())),
            compare_results: Arc::new(Mutex::new(VecDeque::new())),
            compare_other_path: Arc::new(Mutex::new(None)),
            sync_preview_results: Arc::new(Mutex::new(VecDeque::new())),
            sync_preview_scan: Arc::new(Mutex::new(None)),
            sync_preview_paths: Arc::new(Mutex::new(None)),
            input_results: Arc::new(Mutex::new(VecDeque::new())),
            input_calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn push_input_result(&self, result: Option<String>) {
        self.input_results.lock().unwrap().push_back(result);
    }

    pub fn push_compare_result(
        &self,
        result: Option<crate::application::folder_compare::CompareCriteria>,
    ) {
        self.compare_results.lock().unwrap().push_back(result);
    }

    pub fn push_sync_preview_result(
        &self,
        result: Option<crate::application::folder_sync::SyncPlan>,
    ) {
        self.sync_preview_results.lock().unwrap().push_back(result);
    }

    pub fn push_batch_rename_result(
        &self,
        result: Option<crate::application::batch_rename::RenamePlan>,
    ) {
        self.batch_rename_results.lock().unwrap().push_back(result);
    }

    pub fn push_registered_folder_result(&self, result: RegisteredFolderDialogResult) {
        self.registered_folder_results
            .lock()
            .unwrap()
            .push_back(result);
    }

    pub fn push_overwrite_result(
        &self,
        result: crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice,
    ) {
        self.overwrite_results.lock().unwrap().push_back(result);
    }

    pub fn push_confirm_result(&self, result: bool) {
        self.confirm_results.lock().unwrap().push_back(result);
    }

    pub fn push_rename_result(&self, result: Option<String>) {
        self.rename_results.lock().unwrap().push_back(result);
    }

    pub fn push_delete_confirm_result(&self, result: bool) {
        self.delete_confirm_results
            .lock()
            .unwrap()
            .push_back(result);
    }
}

impl Default for MockDialogService {
    fn default() -> Self {
        Self::new()
    }
}

impl DialogService for MockDialogService {
    fn show_error_message(&self, _parent: Option<HWND>, _title: &str, _message: &str) {
        self.error_calls
            .lock()
            .unwrap()
            .push((_title.to_string(), _message.to_string()));
    }

    fn show_confirm_dialog(&self, _parent: Option<HWND>, _title: &str, _message: &str) -> bool {
        self.confirm_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(false)
    }
    fn show_input_dialog(
        &self,
        _parent: HWND,
        title: &str,
        initial_value: &str,
        _history: Vec<String>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        _registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<String>> {
        self.input_calls
            .lock()
            .unwrap()
            .push((title.to_string(), initial_value.to_string()));
        Ok(self.input_results.lock().unwrap().pop_front().flatten())
    }

    fn create_progress_dialog(
        &self,
        _parent: HWND,
        _total_items: usize,
        _job_id: JobId,
    ) -> Box<dyn ProgressDialog> {
        Box::new(MockProgressDialog)
    }

    fn show_rename_dialog(
        &self,
        _parent: HWND,
        _current_name: &str,
        _history: Vec<String>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        _registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<String>> {
        Ok(self.rename_results.lock().unwrap().pop_front().flatten())
    }

    fn show_batch_rename_dialog(
        &self,
        _parent: HWND,
        items: Vec<(std::path::PathBuf, String)>,
        _fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::application::batch_rename::RenamePlan> {
        *self.batch_rename_items.lock().unwrap() = items;
        self.batch_rename_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
    }

    fn show_folder_compare_dialog(
        &self,
        _parent: HWND,
        other_path: &str,
        _initial: crate::application::folder_compare::CompareCriteria,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::application::folder_compare::CompareCriteria> {
        *self.compare_other_path.lock().unwrap() = Some(other_path.to_string());
        self.compare_results.lock().unwrap().pop_front().flatten()
    }

    fn show_sync_preview_dialog(
        &self,
        _parent: HWND,
        scan: crate::application::folder_sync::SyncScan,
        source_path: &str,
        target_path: &str,
        _initial: crate::application::folder_sync::SyncMode,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::application::folder_sync::SyncPlan> {
        *self.sync_preview_scan.lock().unwrap() = Some(scan);
        *self.sync_preview_paths.lock().unwrap() =
            Some((source_path.to_string(), target_path.to_string()));
        self.sync_preview_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
    }

    fn show_delete_confirm_dialog(
        &self,
        _parent: HWND,
        items: &[String],
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        permanent: bool,
    ) -> bool {
        *self.delete_confirm_names.lock().unwrap() = items.to_vec();
        *self.delete_confirm_permanent.lock().unwrap() = Some(permanent);
        self.delete_confirm_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(false)
    }

    fn show_overwrite_confirm_dialog(
        &self,
        _parent: HWND,
        conflict: &crate::domain::job_ui::ConflictInfo,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _show_all_buttons: bool,
    ) -> crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice {
        self.overwrite_conflicts
            .lock()
            .unwrap()
            .push(conflict.clone());
        self.overwrite_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(
                crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice::Overwrite,
            )
    }

    fn show_registered_folder_dialog(
        &self,
        _parent: HWND,
        _manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _action_label: Option<String>,
    ) -> (Option<String>, bool) {
        self.registered_folder_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or((None, false))
    }
}
