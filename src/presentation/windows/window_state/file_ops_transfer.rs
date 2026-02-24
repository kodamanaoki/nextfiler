use super::WindowState;
use crate::presentation::windows::window_state::file_operation_controller::FileOperationController;
use windows::Win32::Foundation::HWND;

impl WindowState {
    pub fn handle_transfer_paths(&mut self, window: HWND, is_move: bool) {
        FileOperationController::handle_transfer_paths(self, window, is_move);
    }

    pub fn handle_compress_paths(&mut self, window: HWND) {
        FileOperationController::handle_compress_paths(self, window);
    }

    pub fn handle_extract_paths(&mut self, window: HWND) {
        FileOperationController::handle_extract_paths(self, window);
    }
}
