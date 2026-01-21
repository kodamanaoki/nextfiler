use super::window::WindowState;
use crate::presentation::menu;
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, MF_SEPARATOR, MF_STRING,
    SetForegroundWindow, TPM_LEFTALIGN, TPM_RIGHTBUTTON, TPM_TOPALIGN, TrackPopupMenu,
};
use windows::core::PCWSTR;

impl WindowState {
    pub(super) fn handle_create_dir(&self, active_idx: usize) {
        if let Some(fs) = &self.file_service {
            let current_path = self.panes[active_idx].navigator.get_current_path();
            fs.request_create_dir(current_path.clone());
        }
    }

    pub(super) fn handle_batch_delete(&mut self, active_idx: usize) {
        let mut paths_to_delete = Vec::new();
        let mut focused_index_to_save = None;

        if let Some(lv) = &self.panes[active_idx].list_view {
            // Save focused index before delete
            if let Some(index) = lv.get_focused_item_index() {
                focused_index_to_save = Some(index);
            }

            let count = lv.get_item_count();
            for i in 0..count {
                if lv.is_selected(i) {
                    if let Some(item) = self.panes[active_idx].current_items.get(i as usize) {
                        paths_to_delete.push(item.path.clone());
                    }
                }
            }
            if paths_to_delete.is_empty() {
                if let Some(index) = focused_index_to_save {
                    if let Some(item) = self.panes[active_idx].current_items.get(index as usize) {
                        paths_to_delete.push(item.path.clone());
                    }
                }
            }
        }

        if let Some(index) = focused_index_to_save {
            self.panes[active_idx].temp_focused_index = Some(index);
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
        let mut paths = Vec::new();
        if let Some(lv) = &self.panes[active_idx].list_view {
            let count = lv.get_item_count();
            for i in 0..count {
                if lv.is_selected(i) {
                    if let Some(item) = self.panes[active_idx].current_items.get(i as usize) {
                        paths.push(item.path.clone());
                    }
                }
            }
            if paths.is_empty() {
                if let Some(index) = lv.get_focused_item_index() {
                    if let Some(item) = self.panes[active_idx].current_items.get(index as usize) {
                        paths.push(item.path.clone());
                    }
                }
            }
        }

        if !paths.is_empty() {
            let pane_count = self.panes.len();
            if pane_count > 1 {
                // Dual Pane: Direct Copy/Move
                let dest_idx = (active_idx + 1) % pane_count;
                let dest_path_buf = self.panes[dest_idx]
                    .navigator
                    .get_current_path()
                    .to_path_buf();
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
                    .navigator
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
