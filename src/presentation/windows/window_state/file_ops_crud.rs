use super::WindowState;
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;

impl WindowState {
    pub fn handle_create_dir(&mut self, active_idx: usize, window: HWND) {
        let current_path = self.pane_manager.panes[active_idx]
            .get_current_path()
            .to_path_buf();
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            window,
            self.history_manager.clone(),
        );
        let title = crate::fl!("toolbar-mkdir");
        if let Some(new_name) = dialog
            .show(
                &title,
                "",
                self.history_manager.get_history(),
                self.theme_state.ui_font.unwrap_or_default(),
            )
            .unwrap_or_else(|e| {
                log::error!("FileOperationDialog::show failed: {}", e);
                None
            })
        {
            if new_name.is_empty() {
                self.restore_focus();
                return;
            }

            if self.file_service.is_some() {
                self.processing_tasks_count += 1;
                self.update_status_bar();

                if let Some(fs) = &self.file_service {
                    let new_path = current_path.join(&new_name);
                    fs.request_create_dir(new_path, Some(window));
                }
            }
        }
        self.restore_focus();
    }

    pub fn handle_create_file(&mut self, active_idx: usize) {
        if self.file_service.is_some() {
            self.processing_tasks_count += 1;
            self.update_status_bar();

            if let Some(fs) = &self.file_service {
                let current_path = self.pane_manager.panes[active_idx].get_current_path();
                fs.request_create_file(current_path.to_path_buf());
            }
        }
    }

    pub fn handle_batch_delete(&mut self, active_idx: usize, window: HWND) {
        let focused_index_to_save = self.pane_manager.panes[active_idx].get_focused_index();
        let paths_to_delete = self.pane_manager.panes[active_idx].get_selected_paths();

        if let Some(index) = focused_index_to_save {
            self.pane_manager.panes[active_idx].set_temp_focused_index(Some(index));
        }

        self.handle_delete_paths(paths_to_delete, window);
    }

    pub fn handle_delete_path(&mut self, path: PathBuf, window: HWND) {
        self.handle_delete_paths(vec![path], window);
    }

    pub fn handle_delete_paths(&mut self, paths: Vec<PathBuf>, window: HWND) {
        if paths.is_empty() {
            return;
        }

        if self.file_service.is_some() {
            self.processing_tasks_count += 1;
            self.update_status_bar();

            if let Some(fs) = &self.file_service {
                fs.request_delete_items(paths, Some(window));
            }
        }
    }

    pub fn handle_duplicate_file(&mut self, active_idx: usize, window: HWND) {
        let item_data =
            if let Some(lv) = &self.pane_manager.panes[active_idx].active_tab().list_view {
                if let Some(index) = lv.get_focused_item_index() {
                    self.pane_manager.panes[active_idx]
                        .active_tab()
                        .current_items
                        .get(index as usize)
                        .map(|item| item.path.clone())
                } else {
                    None
                }
            } else {
                None
            };

        if let Some(path) = item_data {
            self.handle_duplicate_path(path, window);
        }
    }

    pub fn handle_duplicate_path(&mut self, path: PathBuf, window: HWND) {
        let file_name = path.file_name().unwrap_or_default().to_string_lossy();
        let mut base_name = file_name.to_string();
        let mut extension = String::new();

        // Split extension
        if let Some(stem) = path.file_stem() {
            base_name = stem.to_string_lossy().to_string();
            if let Some(ext) = path.extension() {
                extension = format!(".{}", ext.to_string_lossy());
            }
        }

        // Check if base_name already ends with ~N
        let mut counter = 1;
        if let Some(tilde_pos) = base_name.rfind('~')
            && tilde_pos + 1 < base_name.len()
        {
            let suffix = &base_name[tilde_pos + 1..];
            if let Ok(existing_num) = suffix.parse::<u32>() {
                // Found existing number, start incrementing from there
                base_name = base_name[..tilde_pos].to_string();
                counter = existing_num + 1;
            }
        }

        // Find unique name: name~1.ext, name~2.ext ...
        let parent = path.parent().unwrap_or(path.as_path());
        let mut unique_name = format!("{}~{}{}", base_name, counter, extension);

        if self.file_service.is_some() {
            while self.file_system.exists(&parent.join(&unique_name)) {
                counter += 1;
                unique_name = format!("{}~{}{}", base_name, counter, extension);
            }
        }

        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            window,
            self.history_manager.clone(),
        );
        let title = crate::fl!("op-duplicate-title");
        if let Some(new_name) = dialog
            .show(
                &title,
                &unique_name,
                self.history_manager.get_history(),
                self.theme_state.ui_font.unwrap_or_default(),
            )
            .unwrap_or_else(|e| {
                log::error!("FileOperationDialog::show failed: {}", e);
                None
            })
        {
            // If user didn't change the name from the original file name, ignore it.
            if new_name == file_name {
                self.restore_focus();
                return;
            }

            if self.file_service.is_some() {
                self.processing_tasks_count += 1;
                self.update_status_bar();
                if let Some(fs) = &self.file_service {
                    fs.request_duplicate_item(path, new_name, Some(window));
                }
            }
        }
        self.restore_focus();
    }

    pub fn handle_rename_path(&mut self, path: PathBuf, window: HWND) {
        let current_name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            window,
            self.history_manager.clone(),
        );
        if let Some(new_name) = dialog
            .show(
                &crate::fl!("toolbar-rename"),
                &current_name,
                self.history_manager.get_history(),
                self.theme_state.ui_font.unwrap_or_default(),
            )
            .unwrap_or_else(|e| {
                log::error!("FileOperationDialog::show failed: {}", e);
                None
            })
            && new_name != current_name
            && self.file_service.is_some()
        {
            let new_path = crate::domain::virtual_path::normalize_path_buf(
                &path.parent().unwrap_or(path.as_path()).join(&new_name),
            );
            self.tree_view_state.pending_selection_path = Some(new_path);

            self.processing_tasks_count += 1;
            self.update_status_bar();
            if let Some(fs) = &self.file_service {
                fs.request_rename(path, new_name, Some(window));
            }
        }
        self.restore_focus();
    }
}
