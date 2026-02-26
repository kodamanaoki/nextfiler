use crate::application::file_service::FileOperationNotifier;
use crate::domain::ProgressInfo;
use crate::domain::error::AppError;
use crate::presentation::dialogs::service::DialogService;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;

pub type CompletionLog = (usize, Result<(), String>);

pub struct CapturingFileOperationNotifier {
    pub progress: Arc<Mutex<Vec<ProgressInfo>>>,
    pub completions: Arc<Mutex<Vec<CompletionLog>>>,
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
        }
    }
}

unsafe impl Send for CapturingFileOperationNotifier {}
unsafe impl Sync for CapturingFileOperationNotifier {}

impl FileOperationNotifier for CapturingFileOperationNotifier {
    fn notify_progress(&self, info: ProgressInfo) {
        self.progress.lock().unwrap().push(info);
    }

    fn notify_complete(&self, op_type: usize, result: Result<(), AppError>) {
        let res: Result<(), String> = result.map_err(|e| e.to_string());
        self.completions.lock().unwrap().push((op_type, res));
    }
}

pub struct MockDialogService {
    pub error_calls: Arc<Mutex<Vec<(String, String)>>>,
    pub confirm_results: Arc<Mutex<VecDeque<bool>>>,
}

impl MockDialogService {
    pub fn new() -> Self {
        Self {
            error_calls: Arc::new(Mutex::new(Vec::new())),
            confirm_results: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    pub fn push_confirm_result(&self, result: bool) {
        self.confirm_results.lock().unwrap().push_back(result);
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
}
