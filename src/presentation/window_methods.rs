use super::window::WindowState;
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;

impl WindowState {
    pub(super) fn handle_create_dir(&self, active_idx: usize) {
        if let Some(fs) = &self.file_service {
            let current_path = self.panes[active_idx].get_current_path();
            fs.request_create_dir(current_path.to_path_buf());
        }
    }

    pub(super) fn handle_batch_delete(&mut self, active_idx: usize) {
        let focused_index_to_save = self.panes[active_idx].get_focused_index();
        let paths_to_delete = self.panes[active_idx].get_selected_paths();

        if let Some(index) = focused_index_to_save {
            self.panes[active_idx].set_temp_focused_index(Some(index));
        }

        if let Some(fs) = &self.file_service {
            fs.request_delete_items(paths_to_delete);
        }
    }

    pub(super) fn handle_batch_copy_move(
        &mut self,
        active_idx: usize,
        is_move: bool,
        window: HWND,
    ) {
        let paths = self.panes[active_idx].get_selected_paths();

        if !paths.is_empty() {
            let pane_count = self.panes.len();
            if pane_count > 1 {
                // Dual Pane: Direct Copy/Move
                let dest_idx = (active_idx + 1) % pane_count;
                let dest_path_buf = self.panes[dest_idx].get_current_path().to_path_buf();
                if let Some(fs) = &self.file_service {
                    if !is_move {
                        fs.request_copy_items(paths, dest_path_buf);
                    } else {
                        fs.request_move_items(paths, dest_path_buf);
                    }
                }
            } else {
                // Single Pane: Dialog
                let title = if !is_move { "Copy to..." } else { "Move to..." };
                let current_path_str = self.panes[active_idx]
                    .get_current_path()
                    .to_string_lossy()
                    .to_string();

                let dialog = crate::presentation::file_operation_dialog::FileOperationDialog::new(
                    window,
                    self.history_manager.clone(),
                );
                if let Some(dest_str) = dialog.show(title, &current_path_str) {
                    // Add to history
                    self.history_manager.add_history(dest_str.clone());
                    if let Some(ab) = &self.address_bar {
                        ab.add_history(&dest_str);
                    }

                    let dest_path = PathBuf::from(dest_str);
                    if let Some(fs) = &self.file_service {
                        if !is_move {
                            fs.request_copy_items(paths, dest_path);
                        } else {
                            fs.request_move_items(paths, dest_path);
                        }
                    }
                }
            }
        }
    }
}
