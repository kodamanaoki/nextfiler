use super::WindowState;
use crate::presentation::components::specs::AddressBarOperation;
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;

impl WindowState {
    pub fn handle_copy_move_path(&mut self, path: PathBuf, is_move: bool, window: HWND) {
        self.handle_batch_copy_move_generic(vec![path], is_move, window);
    }

    pub fn handle_batch_copy_move(&mut self, active_idx: usize, is_move: bool, window: HWND) {
        let paths = self.pane_manager.panes[active_idx].get_selected_paths();
        self.handle_batch_copy_move_generic(paths, is_move, window);
    }

    pub fn handle_batch_copy_move_generic(
        &mut self,
        paths: Vec<PathBuf>,
        is_move: bool,
        window: HWND,
    ) {
        if !paths.is_empty() {
            let active_idx = self.pane_manager.active_pane_index;
            let pane_count = self.pane_manager.panes.len();
            if pane_count > 1 {
                // Dual Pane: Direct Copy/Move
                let dest_idx = (active_idx + 1) % pane_count;
                let dest_path_buf = self.pane_manager.panes[dest_idx]
                    .get_current_path()
                    .to_path_buf();

                self.handle_copy_move_paths(paths, dest_path_buf, is_move);
            } else {
                // Single Pane: Dialog
                let title = if !is_move {
                    crate::fl!("op-copy-title")
                } else {
                    crate::fl!("op-move-title")
                };
                let current_path_str = self.pane_manager.panes[active_idx]
                    .get_current_path()
                    .to_string_lossy()
                    .to_string();

                let dialog =
                    crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
                        window,
                        self.history_manager.clone(),
                    );
                if let Some(dest_str) = dialog
                    .show(
                        &title,
                        &current_path_str,
                        self.history_manager.get_history(),
                        self.theme_state.ui_font.unwrap_or_default(),
                    )
                    .unwrap_or_else(|e| {
                        log::error!("FileOperationDialog::show failed: {}", e);
                        crate::presentation::dialogs::dialog_helper::DialogHelper::show_error_message(
                            window,
                            &title,
                            &format!("ダイアログの表示に失敗しました: {}", e),
                        );
                        None
                    })
                {
                    let raw_path = PathBuf::from(dest_str);
                    let dest_path = if raw_path.is_relative() {
                        let current = self.pane_manager.panes[active_idx].get_current_path();
                        crate::domain::virtual_path::normalize_path_buf(
                            &current.to_path_buf().join(raw_path),
                        )
                    } else {
                        crate::domain::virtual_path::normalize_path_buf(&raw_path)
                    };

                    let dest_path_str = dest_path.to_string_lossy().to_string();

                    // Add normalized path to history
                    self.history_manager.add_history(dest_path_str.clone());
                    if let Some(ab) = &self.ui_components.address_bar {
                        ab.add_history(&dest_path_str);
                    }

                    self.handle_copy_move_paths(paths, dest_path, is_move);
                }
            }
            self.restore_focus();
        }
    }

    pub fn handle_copy_move_paths(
        &mut self,
        paths: Vec<PathBuf>,
        dest_path: PathBuf,
        is_move: bool,
    ) {
        if paths.is_empty() {
            return;
        }

        // Check if destination is same as source's parent
        if let Some(first_source) = paths.first()
            && let Some(parent) = first_source.parent()
            && parent == dest_path
        {
            // Silent exit as per user requirement
            return;
        }

        if self.file_service.is_some() {
            self.processing_tasks_count += 1;
            // Copy/MoveのShellAPIは詳細進捗が取れない場合がある
            self.update_status_bar();
            if let Some(fs) = &self.file_service {
                if !is_move {
                    fs.request_copy_items(paths, dest_path, None);
                } else {
                    fs.request_move_items(paths, dest_path, None);
                }
            }
        }
    }

    pub fn handle_compress(&mut self, active_idx: usize, window: HWND) {
        let paths = self.pane_manager.panes[active_idx].get_selected_paths();
        if paths.is_empty() {
            return;
        }

        // Determine default zip name
        let default_name = if paths.len() == 1 {
            let stem = paths[0].file_stem().unwrap_or_default().to_string_lossy();
            format!("{}.zip", stem)
        } else {
            // Use the name of the parent folder or just "Archive.zip"
            // For now, let's use the first item's name + .zip or "Archive.zip"
            if let Some(first) = paths.first() {
                let stem = first.file_stem().unwrap_or_default().to_string_lossy();
                format!("{}.zip", stem)
            } else {
                "Archive.zip".to_string()
            }
        };

        let current_path = self.pane_manager.panes[active_idx].get_current_path();
        let default_dest = current_path.join(&default_name);

        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            window,
            self.history_manager.clone(),
        );
        let title = crate::fl!("op-compress-title");

        if let Some(dest_str) = dialog
            .show(
                &title,
                &default_dest.to_string_lossy(),
                self.history_manager.get_history(),
                self.theme_state.ui_font.unwrap_or_default(),
            )
            .unwrap_or_else(|e| {
                log::error!("FileOperationDialog::show failed: {}", e);
                crate::presentation::dialogs::dialog_helper::DialogHelper::show_error_message(
                    window,
                    &title,
                    &format!("ダイアログの表示に失敗しました: {}", e),
                );
                None
            })
        {
            let raw_path = PathBuf::from(dest_str);
            let dest_path = if raw_path.is_relative() {
                let current = self.pane_manager.panes[active_idx].get_current_path();
                crate::domain::virtual_path::normalize_path_buf(
                    &current.to_path_buf().join(raw_path),
                )
            } else {
                crate::domain::virtual_path::normalize_path_buf(&raw_path)
            };

            if self.file_service.is_some() {
                self.processing_tasks_count += 1;
                self.update_status_bar();
                if let Some(fs) = &self.file_service {
                    fs.request_compress_items(paths, dest_path);
                }
            }
        }
        self.restore_active_pane_focus();
    }

    pub fn handle_extract(&mut self, active_idx: usize, window: HWND) {
        let paths = self.pane_manager.panes[active_idx].get_selected_paths();
        if let Some(src_path) = paths.first() {
            let current_path = self.pane_manager.panes[active_idx].get_current_path();

            // Suggest extracting to a folder with the same name as the zip
            let stem = src_path.file_stem().unwrap_or_default().to_string_lossy();
            let default_dest = current_path.join(&stem);

            let dialog =
                crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
                    window,
                    self.history_manager.clone(),
                );
            let title = crate::fl!("op-extract-title");

            if let Some(dest_str) = dialog
                .show(
                    &title,
                    &default_dest.to_string_lossy(),
                    self.history_manager.get_history(),
                    self.theme_state.ui_font.unwrap_or_default(),
                )
                .unwrap_or_else(|e| {
                    log::error!("FileOperationDialog::show failed: {}", e);
                    crate::presentation::dialogs::dialog_helper::DialogHelper::show_error_message(
                        window,
                        &title,
                        &format!("ダイアログの表示に失敗しました: {}", e),
                    );
                    None
                })
            {
                let raw_path = PathBuf::from(dest_str);
                let dest_path = if raw_path.is_relative() {
                    let current = self.pane_manager.panes[active_idx].get_current_path();
                    crate::domain::virtual_path::normalize_path_buf(
                        &current.to_path_buf().join(raw_path),
                    )
                } else {
                    crate::domain::virtual_path::normalize_path_buf(&raw_path)
                };

                if self.file_service.is_some() {
                    self.processing_tasks_count += 1;
                    self.update_status_bar();
                    if let Some(fs) = &self.file_service {
                        fs.request_extract_items(src_path.clone(), dest_path);
                    }
                }
            }
        }
        self.restore_active_pane_focus();
    }
}
