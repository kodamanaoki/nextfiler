use super::file_operation_logic::FileOperationLogic;
use super::tree_controller::TreeController;
use super::{WindowState, layout_controller::LayoutController, pane_controller::PaneController};
use crate::presentation::dialogs::file_operation_dialog::FileOperationDialog;
use crate::presentation::windows::window_state::FocusedPane;
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;

pub struct FileOperationController;

impl FileOperationController {
    fn with_file_service<F>(state: &mut WindowState, f: F)
    where
        F: FnOnce(&crate::application::file_service::FileService),
    {
        if state.services.file_service.is_some() {
            state.ui.processing_tasks_count += 1;
            PaneController::update_status_bar(state);
            if let Some(fs) = state.services.file_service.as_ref() {
                f(fs);
            }
        }
    }

    fn get_selected_paths(state: &WindowState) -> Vec<PathBuf> {
        match state.ui.layout_state.last_focused_pane {
            FocusedPane::TreeView => {
                if let Some(path) = TreeController::get_tree_selected_path(state) {
                    vec![path]
                } else {
                    vec![]
                }
            }
            FocusedPane::ListView => state.ui.pane_manager.panes
                [state.ui.pane_manager.active_pane_index]
                .get_selected_paths(),
        }
    }

    pub fn handle_file_op_complete(
        state: &mut WindowState,
        window: HWND,
        op_type: usize,
        error_ptr: isize,
    ) {
        state.ui.processing_tasks_count = state.ui.processing_tasks_count.saturating_sub(1);
        PaneController::update_status_bar(state);

        if error_ptr != 0 {
            Self::handle_error(state, window, op_type, error_ptr);
        }

        Self::close_progress_dialog(state);
        Self::refresh_ui_after_op(state);
    }

    fn handle_error(state: &mut WindowState, window: HWND, op_type: usize, error_ptr: isize) {
        let error = unsafe { Box::from_raw(error_ptr as *mut crate::domain::error::AppError) };
        let op_name = FileOperationLogic::get_operation_name(op_type);
        let title = crate::fl!("error-title-with-op", opname = op_name);

        crate::presentation::error_notification::ErrorPresenter::show_error(
            state.services.dialog_service.as_ref(),
            Some(window),
            &title,
            &error,
        );
    }

    fn close_progress_dialog(state: &mut WindowState) {
        if let Some(mut dialog) = state.ui.progress_dialog.take() {
            dialog.close();
        }
    }

    fn refresh_ui_after_op(state: &mut WindowState) {
        let _ = PaneController::refresh_all_panes(state);
        TreeController::sync_tree_with_current_path(state);
        LayoutController::restore_focus(state);
    }

    pub fn handle_file_op_progress(state: &mut WindowState, window: HWND, info_ptr: isize) {
        if info_ptr == 0 {
            return;
        }

        let info =
            unsafe { Box::from_raw(info_ptr as *mut crate::domain::file_system::ProgressInfo) };

        if state.ui.progress_dialog.is_none() {
            let mut dialog =
                crate::presentation::dialogs::file_progress_dialog::FileProgressDialog::new(window);
            let title = crate::fl!("progress-dialog-title-default");
            let _ = dialog.show(&title, state.ui.theme_state.h_font.unwrap_or_default());
            state.ui.progress_dialog = Some(dialog);
        }

        if let Some(dialog) = &state.ui.progress_dialog {
            dialog.set_progress(
                info.total_items,
                info.processed_items,
                &info.current_item_name,
            );
        }
    }

    pub fn handle_create_dir(state: &mut WindowState, window: HWND) {
        let (current_path, history, font, history_manager, title) = {
            let active_idx = state.ui.pane_manager.active_pane_index;
            let current_path = state.ui.pane_manager.panes[active_idx]
                .get_current_path()
                .to_path_buf();

            let history = state.services.history_manager.get_history();
            let font = state.ui.theme_state.ui_font.unwrap_or_default();
            let history_manager = state.services.history_manager.clone();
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
            Self::with_file_service(state, |fs| {
                let new_path = current_path.join(&new_name);
                fs.request_create_dir(new_path, Some(window));
            });
        }
        LayoutController::restore_focus(state);
    }

    pub fn handle_create_file(state: &mut WindowState, active_idx: usize) {
        let current_path = state.ui.pane_manager.panes[active_idx]
            .get_current_path()
            .to_path_buf();
        Self::with_file_service(state, |fs| {
            fs.request_create_file(current_path);
        });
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
            LayoutController::restore_focus(state);
            return;
        }

        let message = FileOperationLogic::get_delete_confirmation_message(&paths);

        let title = crate::fl!("confirmation-title");
        if state
            .services
            .dialog_service
            .show_confirm_dialog(Some(window), &title, &message)
        {
            Self::with_file_service(state, |fs| {
                fs.request_delete_items(paths, Some(window));
            });
        }
        LayoutController::restore_focus(state);
    }

    pub fn handle_rename_path(state: &mut WindowState, window: HWND) {
        let (path, current_name, history, font, history_manager, title) = {
            let paths = Self::get_selected_paths(state);
            if paths.len() != 1 {
                LayoutController::restore_focus(state);
                return;
            }
            let path = paths[0].clone();
            let current_name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();

            let history = state.services.history_manager.get_history();
            let font = state.ui.theme_state.ui_font.unwrap_or_default();
            let history_manager = state.services.history_manager.clone();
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
            .filter(|name| name != &current_name && !name.is_empty())
        {
            Self::with_file_service(state, |fs| {
                fs.request_rename(path, new_name, Some(window));
            });
        }
        LayoutController::restore_focus(state);
    }

    pub fn handle_transfer_paths(state: &mut WindowState, window: HWND, is_move: bool) {
        let paths = Self::get_selected_paths(state);
        if paths.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }

        let target_dir = if state.ui.pane_manager.panes.len() > 1 {
            let active_index = state.ui.pane_manager.active_pane_index;
            let target_index = if active_index == 0 { 1 } else { 0 };
            Some(
                state.ui.pane_manager.panes[target_index]
                    .get_current_path()
                    .to_path_buf(),
            )
        } else {
            // 1ペインモード: ダイアログを表示
            let (history, font, history_manager, title, current_path) = {
                let history = state.services.history_manager.get_history();
                let font = state.ui.theme_state.ui_font.unwrap_or_default();
                let history_manager = state.services.history_manager.clone();
                let title = if is_move {
                    crate::fl!("toolbar-move")
                } else {
                    crate::fl!("toolbar-copy")
                };
                let active_idx = state.ui.pane_manager.active_pane_index;
                let current_path = state.ui.pane_manager.panes[active_idx]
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
            Self::with_file_service(state, |fs| {
                if is_move {
                    fs.request_move_items(paths, target_dir, Some(window));
                } else {
                    fs.request_copy_items(paths, target_dir, Some(window));
                }
            });
        }
        LayoutController::restore_focus(state);
    }

    pub fn handle_duplicate_file(state: &mut WindowState, active_idx: usize, window: HWND) {
        let path =
            PaneController::get_focused_item(state, active_idx).map(|item| item.path.clone());

        if let Some(path) = path {
            Self::handle_duplicate_path(state, path, window);
        } else {
            LayoutController::restore_focus(state);
        }
    }

    pub fn handle_duplicate_path(state: &mut WindowState, path: PathBuf, window: HWND) {
        let (file_name, unique_name, history, font, history_manager, title) = {
            let file_name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let unique_name = FileOperationLogic::generate_unique_name(&path, |p| {
                state.services.file_system.exists(p)
            });

            let history = state.services.history_manager.get_history();
            let font = state.ui.theme_state.ui_font.unwrap_or_default();
            let history_manager = state.services.history_manager.clone();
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
            .filter(|name| name != &file_name && !name.is_empty())
        {
            Self::with_file_service(state, |fs| {
                fs.request_duplicate_item(path, new_name, Some(window));
            });
        }
        LayoutController::restore_focus(state);
    }

    pub fn handle_compress_paths(state: &mut WindowState, window: HWND) {
        let (paths, current_path, history, font, history_manager, title) = {
            let paths = Self::get_selected_paths(state);
            if paths.is_empty() {
                return;
            }

            let active_index = state.ui.pane_manager.active_pane_index;
            let current_path = state.ui.pane_manager.panes[active_index]
                .get_current_path()
                .to_path_buf();
            let history = state.services.history_manager.get_history();
            let font = state.ui.theme_state.ui_font.unwrap_or_default();
            let history_manager = state.services.history_manager.clone();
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
            .filter(|name| !name.is_empty())
        {
            Self::with_file_service(state, |fs| {
                let archive_path = current_path.join(archive_name);
                fs.request_compress_items(paths, archive_path);
            });
        }
        LayoutController::restore_focus(state);
    }

    pub fn handle_extract_paths(state: &mut WindowState, window: HWND) {
        let (path, current_path, history, font, history_manager, title) = {
            let paths = Self::get_selected_paths(state);
            if paths.len() != 1 {
                LayoutController::restore_focus(state);
                return;
            }
            let path = paths[0].clone();
            let active_index = state.ui.pane_manager.active_pane_index;
            let current_path = state.ui.pane_manager.panes[active_index]
                .get_current_path()
                .to_string_lossy()
                .to_string();

            let history = state.services.history_manager.get_history();
            let font = state.ui.theme_state.ui_font.unwrap_or_default();
            let history_manager = state.services.history_manager.clone();
            let title = crate::fl!("toolbar-unpack");
            (path, current_path, history, font, history_manager, title)
        };

        let dialog = FileOperationDialog::new(window, history_manager);
        if let Some(dest_path_str) = dialog
            .show(title.as_str(), &current_path, history, font)
            .unwrap_or_else(|e| {
                log::error!("FileOperationDialog::show failed: {}", e);
                None::<String>
            })
            .filter(|p| !p.is_empty())
        {
            let dest_path = PathBuf::from(dest_path_str);
            Self::with_file_service(state, |fs| {
                fs.request_extract_items(path, dest_path);
            });
        }
        LayoutController::restore_focus(state);
    }

    pub fn handle_file_op_cancel(state: &mut WindowState) {
        if let Some(fs) = state.services.file_service.as_ref() {
            fs.request_cancel();
        }
    }
}
