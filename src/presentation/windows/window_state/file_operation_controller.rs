use super::WindowState;
use super::pane_controller::PaneController;
use super::tree_controller::TreeController;
use crate::presentation::dialogs::file_operation_dialog::FileOperationDialog;
use crate::presentation::windows::window_state::FocusedPane;
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;

pub struct FileOperationController;

impl FileOperationController {
    fn get_selected_paths(state: &WindowState) -> Vec<PathBuf> {
        match state.layout_state.last_focused_pane {
            FocusedPane::TreeView => {
                if let Some(path) = TreeController::get_tree_selected_path(state) {
                    vec![path]
                } else {
                    vec![]
                }
            }
            FocusedPane::ListView => {
                state.pane_manager.panes[state.pane_manager.active_pane_index].get_selected_paths()
            }
        }
    }

    pub fn handle_file_op_complete(
        state: &mut WindowState,
        window: HWND,
        op_type: usize,
        error_ptr: isize,
    ) {
        state.processing_tasks_count = state.processing_tasks_count.saturating_sub(1);
        state.update_status_bar();

        if error_ptr != 0 {
            let error_msg = unsafe {
                let s = std::ffi::CStr::from_ptr(error_ptr as *const i8)
                    .to_string_lossy()
                    .into_owned();
                s
            };

            let op_name = {
                use crate::presentation::constants::file_op as op;
                match op_type {
                    op::COPY_ITEMS => crate::fl!("toolbar-copy"),
                    op::MOVE_ITEMS => crate::fl!("toolbar-move"),
                    op::DELETE_ITEMS => crate::fl!("toolbar-delete"),
                    op::CREATE_DIR => crate::fl!("toolbar-mkdir"),
                    op::RENAME => crate::fl!("toolbar-rename"),
                    op::COMPRESS_ITEMS => crate::fl!("op-compress-title"),
                    op::EXTRACT_ITEMS => crate::fl!("op-extract-title"),
                    _ => crate::fl!("op-unknown", op_type = (op_type as i32)),
                }
            };

            let title = crate::fl!("error-title-with-op", opname = op_name);
            let msg = crate::fl!("error-io", message = error_msg);

            state
                .dialog_service
                .show_error_message(Some(window), &title, &msg);
        }

        // 進捗ダイアログを閉じる
        if let Some(mut dialog) = state.progress_dialog.take() {
            dialog.close();
        }

        let _ = PaneController::refresh_all_panes(state);
        TreeController::sync_tree_with_current_path(state);
        state.restore_focus();
    }

    pub fn handle_file_op_progress(state: &mut WindowState, window: HWND, info_ptr: isize) {
        if info_ptr == 0 {
            return;
        }

        let info =
            unsafe { Box::from_raw(info_ptr as *mut crate::domain::file_system::ProgressInfo) };

        if state.progress_dialog.is_none() {
            let mut dialog =
                crate::presentation::dialogs::file_progress_dialog::FileProgressDialog::new(window);
            let title = crate::fl!("progress-dialog-title-default");
            let _ = dialog.show(&title, state.theme_state.h_font.unwrap_or_default());
            state.progress_dialog = Some(dialog);
        }

        if let Some(dialog) = &state.progress_dialog {
            dialog.set_progress(
                info.total_items,
                info.processed_items,
                &info.current_item_name,
            );
        }
    }

    pub fn handle_create_dir(state: &mut WindowState, window: HWND) {
        let (current_path, history, font, history_manager, title) = {
            let active_idx = state.pane_manager.active_pane_index;
            let current_path = state.pane_manager.panes[active_idx]
                .get_current_path()
                .to_path_buf();

            let history = state.history_manager.get_history();
            let font = state.theme_state.ui_font.unwrap_or_default();
            let history_manager = state.history_manager.clone();
            let title = crate::fl!("toolbar-mkdir");
            (current_path, history, font, history_manager, title)
        };

        let dialog = FileOperationDialog::new(window, history_manager);

        if let Some(new_name) = dialog
            .show(title.as_str(), "", history, font)
            .unwrap_or_else(|e| {
                log::error!("FileOperationDialog::show failed: {}", e);
                None
            })
        {
            if state.file_service.is_some() {
                state.processing_tasks_count += 1;
                state.update_status_bar();
            }
            if let Some(fs) = &state.file_service {
                let new_path = current_path.join(&new_name);
                fs.request_create_dir(new_path, Some(window));
            }
        }
        state.restore_focus();
    }

    pub fn handle_create_file(state: &mut WindowState, active_idx: usize) {
        if state.file_service.is_some() {
            state.processing_tasks_count += 1;
            state.update_status_bar();
        }
        if let Some(fs) = &state.file_service {
            let current_path = state.pane_manager.panes[active_idx]
                .get_current_path()
                .to_path_buf();
            fs.request_create_file(current_path);
        }
    }

    pub fn handle_delete_path(state: &mut WindowState, path: PathBuf, window: HWND) {
        Self::handle_delete_paths_direct(state, vec![path], window);
    }

    pub fn handle_delete_paths(state: &mut WindowState, window: HWND) {
        let paths = Self::get_selected_paths(state);
        Self::handle_delete_paths_direct(state, paths, window);
    }

    pub fn handle_delete_paths_direct(state: &mut WindowState, paths: Vec<PathBuf>, window: HWND) {
        if paths.is_empty() {
            state.restore_focus();
            return;
        }

        let count = paths.len();
        let message = if count == 1 {
            format!(
                "Delete {}?",
                paths[0].file_name().unwrap_or_default().to_string_lossy()
            )
        } else {
            format!("Delete {} items?", count)
        };

        let title = crate::fl!("confirmation-title");
        if state
            .dialog_service
            .show_confirm_dialog(Some(window), &title, &message)
        {
            if state.file_service.is_some() {
                state.processing_tasks_count += 1;
                state.update_status_bar();
            }
            if let Some(fs) = &state.file_service {
                fs.request_delete_items(paths, Some(window));
            }
        }
        state.restore_focus();
    }

    pub fn handle_rename_path(state: &mut WindowState, window: HWND) {
        let (path, current_name, history, font, history_manager, title) = {
            let paths = Self::get_selected_paths(state);
            if paths.len() != 1 {
                return;
            }
            let path = paths[0].clone();
            let current_name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();

            let history = state.history_manager.get_history();
            let font = state.theme_state.ui_font.unwrap_or_default();
            let history_manager = state.history_manager.clone();
            let title = crate::fl!("toolbar-rename");
            (path, current_name, history, font, history_manager, title)
        };

        let dialog = FileOperationDialog::new(window, history_manager);
        if let Some(new_name) = dialog
            .show(title.as_str(), &current_name, history, font)
            .unwrap_or_else(|e| {
                log::error!("FileOperationDialog::show failed: {}", e);
                None
            })
        {
            if new_name != current_name && !new_name.is_empty() {
                if state.file_service.is_some() {
                    state.processing_tasks_count += 1;
                    state.update_status_bar();
                }
                if let Some(fs) = &state.file_service {
                    fs.request_rename(path, new_name, Some(window));
                }
            }
        }
        state.restore_focus();
    }

    pub fn handle_transfer_paths(state: &mut WindowState, window: HWND, is_move: bool) {
        let paths = Self::get_selected_paths(state);
        if paths.is_empty() {
            state.restore_focus();
            return;
        }

        let target_dir = if state.pane_manager.panes.len() > 1 {
            let active_index = state.pane_manager.active_pane_index;
            let target_index = if active_index == 0 { 1 } else { 0 };
            Some(
                state.pane_manager.panes[target_index]
                    .get_current_path()
                    .to_path_buf(),
            )
        } else {
            // 1ペインモード: ダイアログを表示
            let (history, font, history_manager, title, current_path) = {
                let history = state.history_manager.get_history();
                let font = state.theme_state.ui_font.unwrap_or_default();
                let history_manager = state.history_manager.clone();
                let title = if is_move {
                    crate::fl!("toolbar-move")
                } else {
                    crate::fl!("toolbar-copy")
                };
                let active_idx = state.pane_manager.active_pane_index;
                let current_path = state.pane_manager.panes[active_idx]
                    .get_current_path()
                    .to_string_lossy()
                    .to_string();
                (history, font, history_manager, title, current_path)
            };

            let dialog = FileOperationDialog::new(window, history_manager);
            dialog
                .show(&title, &current_path, history, font)
                .unwrap_or_else(|e| {
                    log::error!("FileOperationDialog::show failed: {}", e);
                    None
                })
                .map(PathBuf::from)
        };

        if let Some(target_dir) = target_dir {
            if state.file_service.is_some() {
                state.processing_tasks_count += 1;
                state.update_status_bar();
            }
            if let Some(fs) = &state.file_service {
                if is_move {
                    fs.request_move_items(paths, target_dir, Some(window));
                } else {
                    fs.request_copy_items(paths, target_dir, Some(window));
                }
            }
        }
        state.restore_focus();
    }

    pub fn handle_duplicate_file(state: &mut WindowState, active_idx: usize, window: HWND) {
        let path = {
            let pane = &state.pane_manager.panes[active_idx];
            if let Some(lv) = &pane.active_tab().list_view {
                if let Some(index) = lv.get_focused_item_index() {
                    pane.active_tab()
                        .current_items
                        .get(index as usize)
                        .map(|item| item.path.clone())
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some(path) = path {
            Self::handle_duplicate_path(state, path, window);
        } else {
            state.restore_focus();
        }
    }

    pub fn handle_duplicate_path(state: &mut WindowState, path: PathBuf, window: HWND) {
        let (file_name, unique_name, history, font, history_manager, title) = {
            let file_name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let mut base_name = file_name.clone();
            let mut extension = String::new();

            if let Some(stem) = path.file_stem() {
                base_name = stem.to_string_lossy().to_string();
                if let Some(ext) = path.extension() {
                    extension = format!(".{}", ext.to_string_lossy());
                }
            }

            let mut counter = 1;
            if let Some(tilde_pos) = base_name.rfind('~') {
                let suffix = &base_name[tilde_pos + 1..];
                if let Ok(existing_num) = suffix.parse::<u32>() {
                    base_name = base_name[..tilde_pos].to_string();
                    counter = existing_num + 1;
                }
            }

            let parent = path.parent().unwrap_or(&path);
            let mut unique_name = format!("{}~{}{}", base_name, counter, extension);

            while state.file_system.exists(&parent.join(&unique_name)) {
                counter += 1;
                unique_name = format!("{}~{}{}", base_name, counter, extension);
            }

            let history = state.history_manager.get_history();
            let font = state.theme_state.ui_font.unwrap_or_default();
            let history_manager = state.history_manager.clone();
            let title = crate::fl!("op-duplicate-title");

            (
                file_name,
                unique_name,
                history,
                font,
                history_manager,
                title,
            )
        };

        let dialog = FileOperationDialog::new(window, history_manager);
        if let Some(new_name) = dialog
            .show(title.as_str(), &unique_name, history, font)
            .unwrap_or_else(|e| {
                log::error!("FileOperationDialog::show failed: {}", e);
                None
            })
        {
            if new_name != file_name && !new_name.is_empty() {
                if state.file_service.is_some() {
                    state.processing_tasks_count += 1;
                    state.update_status_bar();
                    if let Some(fs) = &state.file_service {
                        fs.request_duplicate_item(path, new_name, Some(window));
                    }
                }
            }
        }
        state.restore_focus();
    }

    pub fn handle_compress_paths(state: &mut WindowState, window: HWND) {
        let (paths, current_path, history, font, history_manager, title) = {
            let paths = Self::get_selected_paths(state);
            if paths.is_empty() {
                return;
            }

            let active_index = state.pane_manager.active_pane_index;
            let current_path = state.pane_manager.panes[active_index]
                .get_current_path()
                .to_path_buf();
            let history = state.history_manager.get_history();
            let font = state.theme_state.ui_font.unwrap_or_default();
            let history_manager = state.history_manager.clone();
            let title = crate::fl!("op-compress-title");
            (paths, current_path, history, font, history_manager, title)
        };

        let default_name = if paths.len() == 1 {
            paths[0]
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string()
        } else {
            "Archive".to_string()
        } + ".zip";

        let dialog = FileOperationDialog::new(window, history_manager);
        if let Some(archive_name) = dialog
            .show(title.as_str(), &default_name, history, font)
            .unwrap_or_else(|e| {
                log::error!("FileOperationDialog::show failed: {}", e);
                None
            })
        {
            if !archive_name.is_empty() {
                if state.file_service.is_some() {
                    state.processing_tasks_count += 1;
                    state.update_status_bar();
                }
                if let Some(fs) = &state.file_service {
                    let archive_path = current_path.join(archive_name);
                    fs.request_compress_items(paths, archive_path);
                }
            }
        }
        state.restore_focus();
    }

    pub fn handle_extract_paths(state: &mut WindowState, _window: HWND) {
        let (paths, current_path) = {
            let paths = Self::get_selected_paths(state);
            let active_index = state.pane_manager.active_pane_index;
            let current_path = state.pane_manager.panes[active_index]
                .get_current_path()
                .to_path_buf();
            (paths, current_path)
        };

        if paths.len() != 1 {
            state.restore_focus();
            return;
        }

        if state.file_service.is_some() {
            state.processing_tasks_count += 1;
            state.update_status_bar();
        }
        if let Some(fs) = &state.file_service {
            fs.request_extract_items(paths[0].clone(), current_path);
        }
        state.restore_focus();
    }
}
