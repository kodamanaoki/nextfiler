use super::WindowState;
use crate::presentation::windows::window_state::file_operation_controller::FileOperationController;
use windows::Win32::Foundation::HWND;

impl WindowState {
    pub fn handle_file_op_cancel(&mut self, _window: HWND) {
        if let Some(fs) = &self.services.file_service {
            fs.cancel_current_operation();
        }
    }

    /// ファイル操作完了時のハンドラ
    pub fn handle_file_op_complete(&mut self, window: HWND, op_type: usize, error_ptr: isize) {
        FileOperationController::handle_file_op_complete(self, window, op_type, error_ptr);
    }

    /// ファイル操作進捗ハンドラ
    pub fn handle_file_op_progress(&mut self, window: HWND, info_ptr: isize) {
        FileOperationController::handle_file_op_progress(self, window, info_ptr);
    }
}
