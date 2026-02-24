use super::WindowState;
use crate::presentation::windows::window_state::file_operation_controller::FileOperationController;
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;

impl WindowState {
    pub fn handle_create_dir(&mut self, window: HWND) {
        FileOperationController::handle_create_dir(self, window);
    }

    pub fn handle_create_file(&mut self, active_idx: usize) {
        FileOperationController::handle_create_file(self, active_idx);
    }

    pub fn handle_batch_delete(&mut self, window: HWND) {
        FileOperationController::handle_delete_paths(self, window);
    }

    pub fn handle_delete_path(&mut self, path: PathBuf, window: HWND) {
        FileOperationController::handle_delete_path(self, path, window);
    }

    pub fn handle_delete_paths(&mut self, paths: Vec<PathBuf>, window: HWND) {
        FileOperationController::handle_delete_paths_direct(self, paths, window);
    }

    pub fn handle_duplicate_file(&mut self, active_idx: usize, window: HWND) {
        FileOperationController::handle_duplicate_file(self, active_idx, window);
    }

    pub fn handle_duplicate_path(&mut self, path: PathBuf, window: HWND) {
        FileOperationController::handle_duplicate_path(self, path, window);
    }

    pub fn handle_rename_path(&mut self, window: HWND) {
        FileOperationController::handle_rename_path(self, window);
    }
}
