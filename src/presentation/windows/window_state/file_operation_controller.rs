use super::file_operation_logic::FileOperationLogic;
use super::tree_controller::TreeController;
use super::{WindowState, layout_controller::LayoutController, pane_controller::PaneController};
use crate::domain::file_system::is_same_filesystem;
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
        Self::refresh_ui_after_op(state, window);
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
        state.ui.progress_dialog_shown = false;
        state.ui.current_op_label = None;
    }

    fn refresh_ui_after_op(state: &mut WindowState, hwnd: HWND) {
        let _ = PaneController::refresh_all_panes(state);
        TreeController::sync_tree_with_current_path(state, hwnd);
        LayoutController::restore_focus(state);
    }

    pub fn handle_file_op_progress(state: &mut WindowState, window: HWND, info_ptr: isize) {
        if info_ptr == 0 {
            return;
        }

        let info =
            unsafe { Box::from_raw(info_ptr as *mut crate::domain::file_system::ProgressInfo) };

        // total_items == 0 は IFileOperation の初期化通知（スキャン前）なので無視する
        if state.ui.progress_dialog.is_none() && info.total_items > 0 {
            let mut dialog = state
                .services
                .dialog_service
                .create_progress_dialog(window, info.total_items);
            let title = crate::fl!("progress-dialog-title-default");
            let op = state.ui.current_op_label.as_deref().unwrap_or("");
            let _ = dialog.show(&title, op, state.ui.theme_state.h_font.unwrap_or_default());
            state.ui.progress_dialog = Some(dialog);
        }

        // 実際の処理が始まったとき（processed > 0）に初めてダイアログを表示する。
        // これにより、上書き確認ダイアログが先に出ている間は進捗ダイアログを非表示にできる。
        if info.processed_items > 0
            && !state.ui.progress_dialog_shown
            && state.ui.progress_dialog.is_some()
        {
            if let Some(dialog) = &state.ui.progress_dialog {
                dialog.reveal();
            }
            state.ui.progress_dialog_shown = true;
        }

        if let Some(dialog) = &state.ui.progress_dialog {
            dialog.set_progress(&info);
        }
    }

    pub fn handle_create_dir(state: &mut WindowState, window: HWND) {
        let (current_path, active_fs, history, font, history_manager, title) = {
            let active_idx = state.ui.pane_manager.active_pane_index;
            let pane = &state.ui.pane_manager.panes[active_idx];
            let current_path = pane.get_current_path().to_path_buf();
            let active_fs = pane.get_current_fs();

            let history = state
                .services
                .history_manager
                .get_history()
                .unwrap_or_default();
            let font = state.ui.theme_state.ui_font.unwrap_or_default();
            let history_manager = state.services.history_manager.clone();
            let title = crate::fl!("toolbar-mkdir");
            (
                current_path,
                active_fs,
                history,
                font,
                history_manager,
                title,
            )
        };

        let dialog_service = state.services.dialog_service.clone();
        let registered_folder_manager = state.services.registered_folder_manager.clone();
        if let Some(new_name) = dialog_service
            .show_input_dialog(
                window,
                &title,
                "",
                history,
                font,
                history_manager,
                registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_input_dialog failed: {}", e);
                None
            })
        {
            Self::with_file_service(state, |fs| {
                let new_path = current_path.join(&new_name);
                fs.request_create_dir(new_path, active_fs, Some(window));
            });
        }
        LayoutController::restore_focus(state);
    }

    pub fn handle_create_file(state: &mut WindowState, active_idx: usize) {
        let pane = &state.ui.pane_manager.panes[active_idx];
        let current_path = pane.get_current_path().to_path_buf();
        let active_fs = pane.get_current_fs();
        Self::with_file_service(state, |fs| {
            fs.request_create_file(current_path, active_fs);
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

        let active_fs =
            state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index].get_current_fs();

        let names: Vec<String> = paths
            .iter()
            .filter_map(|p| p.file_name().map(|s| s.to_string_lossy().to_string()))
            .collect();

        let h_font = state.ui.theme_state.h_font.unwrap_or_default();
        let dialog_service = state.services.dialog_service.clone();
        if !dialog_service.show_delete_confirm_dialog(window, &names, h_font) {
            LayoutController::restore_focus(state);
            return;
        }

        state.ui.current_op_label = Some(crate::fl!("progress-operation-delete"));
        Self::with_file_service(state, |fs| {
            fs.request_delete_items(paths, active_fs, Some(window));
        });
        LayoutController::restore_focus(state);
    }

    pub fn handle_rename_path(state: &mut WindowState, window: HWND) {
        let (path, active_fs, current_name, font, history_manager) = {
            let paths = Self::get_selected_paths(state);
            if paths.len() != 1 {
                LayoutController::restore_focus(state);
                return;
            }
            let path = paths[0].clone();
            let active_fs = state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index]
                .get_current_fs();
            let current_name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();

            let font = state.ui.theme_state.ui_font.unwrap_or_default();
            let history_manager = state.services.history_manager.clone();
            (path, active_fs, current_name, font, history_manager)
        };

        let dialog_service = state.services.dialog_service.clone();
        let registered_folder_manager = state.services.registered_folder_manager.clone();
        let history = history_manager.get_history().unwrap_or_default();

        if let Some(new_name) = dialog_service
            .show_rename_dialog(
                window,
                &current_name,
                history,
                font,
                history_manager.clone(),
                registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_rename_dialog failed: {}", e);
                None
            })
        {
            let new_name_trimmed = new_name.trim();
            if new_name_trimmed.is_empty() || new_name_trimmed == current_name {
                LayoutController::restore_focus(state);
                return;
            }
            Self::with_file_service(state, |fs| {
                fs.request_rename(path, new_name_trimmed.to_string(), active_fs, Some(window));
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

        let active_index = state.ui.pane_manager.active_pane_index;
        let active_fs = state.ui.pane_manager.panes[active_index].get_current_fs();

        let target_info = if state.ui.pane_manager.panes.len() > 1 {
            let target_index = if active_index == 0 { 1 } else { 0 };
            let vp = state.ui.pane_manager.panes[target_index].get_current_path();
            let target_dir = match vp {
                crate::domain::virtual_path::VirtualPath::SharePoint { url } => PathBuf::from(url),
                _ => vp.to_path_buf(),
            };
            Some((
                target_dir,
                state.ui.pane_manager.panes[target_index].get_current_fs(),
            ))
        } else {
            // 1ペインモード: ダイアログを表示
            let (history, font, history_manager, title, current_path) = {
                let history = state
                    .services
                    .history_manager
                    .get_history()
                    .unwrap_or_default();
                let font = state.ui.theme_state.ui_font.unwrap_or_default();
                let history_manager = state.services.history_manager.clone();
                let title = if is_move {
                    crate::fl!("toolbar-move")
                } else {
                    crate::fl!("toolbar-copy")
                };
                let current_path = state.ui.pane_manager.panes[active_index]
                    .get_current_path()
                    .to_string_lossy()
                    .to_string();
                (history, font, history_manager, title, current_path)
            };

            let dialog_service = state.services.dialog_service.clone();
            let registered_folder_manager = state.services.registered_folder_manager.clone();
            if let Some(dest_path_str) = dialog_service
                .show_input_dialog(
                    window,
                    &title,
                    &current_path,
                    history,
                    font,
                    history_manager,
                    registered_folder_manager,
                )
                .unwrap_or_else(|e| {
                    log::error!("show_input_dialog failed: {}", e);
                    None
                })
            {
                let vp = crate::domain::virtual_path::VirtualPath::from_string(&dest_path_str);
                let dest_fs_result = state.ui.pane_manager.panes[active_index]
                    .active_tab_mut()
                    .navigator
                    .resolve_fs(&vp);

                match dest_fs_result {
                    Ok(dest_fs) => {
                        let target_dir = match vp {
                            crate::domain::virtual_path::VirtualPath::Physical(p) => p,
                            crate::domain::virtual_path::VirtualPath::SharePoint { url } => {
                                PathBuf::from(url)
                            }
                            crate::domain::virtual_path::VirtualPath::Archive {
                                internal_path,
                                ..
                            } => internal_path,
                            _ => PathBuf::from(dest_path_str),
                        };
                        Some((target_dir, dest_fs))
                    }
                    Err(e) => {
                        log::error!("Failed to resolve destination filesystem: {}", e);
                        None
                    }
                }
            } else {
                None
            }
        };

        if let Some((target_dir, dest_fs)) = target_info {
            // 全ての選択ファイルの親ディレクトリが宛先ディレクトリと一致し、ファイルシステムも同じ場合、早期終了
            if is_same_filesystem(active_fs.as_ref(), dest_fs.as_ref())
                && paths.iter().all(|p| p.parent() == Some(&target_dir))
            {
                LayoutController::restore_focus(state);
                return;
            }

            state.ui.current_op_label = Some(if is_move {
                crate::fl!("progress-operation-move")
            } else {
                crate::fl!("progress-operation-copy")
            });
            Self::with_file_service(state, |fs| {
                if is_move {
                    fs.request_move_items(paths, active_fs, target_dir, dest_fs, Some(window));
                } else {
                    fs.request_copy_items(paths, active_fs, target_dir, dest_fs, Some(window));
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
        let (active_fs, file_name, unique_name, history, font, history_manager, title) = {
            let active_fs = state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index]
                .get_current_fs();
            let file_name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let active_fs_clone = active_fs.clone();
            let unique_name =
                FileOperationLogic::generate_unique_name(&path, |p| active_fs_clone.exists(p));

            let history = state
                .services
                .history_manager
                .get_history()
                .unwrap_or_default();
            let font = state.ui.theme_state.ui_font.unwrap_or_default();
            let history_manager = state.services.history_manager.clone();
            let title = crate::fl!("op-duplicate-title");

            (
                active_fs,
                file_name,
                unique_name,
                history,
                font,
                history_manager,
                title,
            )
        };

        let dialog_service = state.services.dialog_service.clone();
        let registered_folder_manager = state.services.registered_folder_manager.clone();
        if let Some(new_name) = dialog_service
            .show_input_dialog(
                window,
                title.as_str(),
                &unique_name,
                history,
                font,
                history_manager,
                registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_input_dialog failed: {}", e);
                None
            })
            .filter(|name| name != &file_name && !name.is_empty())
        {
            state.ui.current_op_label = Some(crate::fl!("progress-operation-copy"));
            Self::with_file_service(state, |fs| {
                fs.request_duplicate_item(path, new_name, active_fs, Some(window));
            });
        }
        LayoutController::restore_focus(state);
    }

    pub fn handle_compress_paths(state: &mut WindowState, window: HWND) {
        let (paths, current_path, active_fs, history, font, history_manager, title) = {
            let paths = Self::get_selected_paths(state);
            if paths.is_empty() {
                return;
            }

            let active_index = state.ui.pane_manager.active_pane_index;
            let pane = &state.ui.pane_manager.panes[active_index];
            let current_path = pane.get_current_path().to_path_buf();
            let active_fs = pane.get_current_fs();
            let history = state
                .services
                .history_manager
                .get_history()
                .unwrap_or_default();
            let font = state.ui.theme_state.ui_font.unwrap_or_default();
            let history_manager = state.services.history_manager.clone();
            let title = crate::fl!("op-compress-title");
            (
                paths,
                current_path,
                active_fs,
                history,
                font,
                history_manager,
                title,
            )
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

        let dialog_service = state.services.dialog_service.clone();
        let registered_folder_manager = state.services.registered_folder_manager.clone();
        if let Some(archive_name) = dialog_service
            .show_input_dialog(
                window,
                title.as_str(),
                &default_name,
                history,
                font,
                history_manager,
                registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_input_dialog failed: {}", e);
                None
            })
            .filter(|name| !name.is_empty())
        {
            Self::with_file_service(state, |fs| {
                let archive_path = current_path.join(archive_name);
                fs.request_compress_items(paths, active_fs.clone(), archive_path, active_fs);
            });
        }
        LayoutController::restore_focus(state);
    }

    pub fn handle_extract_paths(state: &mut WindowState, window: HWND) {
        let (path, current_path, active_fs, history, font, history_manager, title) = {
            let paths = Self::get_selected_paths(state);
            if paths.len() != 1 {
                LayoutController::restore_focus(state);
                return;
            }
            let path = paths[0].clone();
            let active_index = state.ui.pane_manager.active_pane_index;
            let pane = &state.ui.pane_manager.panes[active_index];
            let current_path = pane.get_current_path().to_string_lossy().to_string();
            let active_fs = pane.get_current_fs();

            let history = state
                .services
                .history_manager
                .get_history()
                .unwrap_or_default();
            let font = state.ui.theme_state.ui_font.unwrap_or_default();
            let history_manager = state.services.history_manager.clone();
            let title = crate::fl!("toolbar-unpack");
            (
                path,
                current_path,
                active_fs,
                history,
                font,
                history_manager,
                title,
            )
        };

        let active_idx = state.ui.pane_manager.active_pane_index;
        let dialog_service = state.services.dialog_service.clone();
        let registered_folder_manager = state.services.registered_folder_manager.clone();
        if let Some(dest_path_str) = dialog_service
            .show_input_dialog(
                window,
                title.as_str(),
                &current_path,
                history,
                font,
                history_manager,
                registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_input_dialog failed: {}", e);
                None::<String>
            })
            .filter(|p| !p.is_empty())
        {
            let vp = crate::domain::virtual_path::VirtualPath::from_string(&dest_path_str);
            let dest_fs_result = state.ui.pane_manager.panes[active_idx]
                .active_tab_mut()
                .navigator
                .resolve_fs(&vp);

            match dest_fs_result {
                Ok(dest_fs) => {
                    let dest_path = match vp {
                        crate::domain::virtual_path::VirtualPath::Physical(p) => p,
                        crate::domain::virtual_path::VirtualPath::SharePoint { url } => {
                            PathBuf::from(url)
                        }
                        crate::domain::virtual_path::VirtualPath::Archive {
                            internal_path, ..
                        } => internal_path,
                        _ => PathBuf::from(dest_path_str),
                    };
                    Self::with_file_service(state, |fs| {
                        fs.request_extract_items(path, active_fs, dest_path, dest_fs);
                    });
                }
                Err(e) => {
                    log::error!("Failed to resolve destination filesystem: {}", e);
                }
            }
        }
        LayoutController::restore_focus(state);
    }

    pub fn handle_file_op_cancel(state: &mut WindowState) {
        if let Some(fs) = state.services.file_service.as_ref() {
            fs.request_cancel();
        }
    }

    /// `Q` キー: アクティブペインのカレントフォルダーを登録フォルダーにトグル追加/削除する。
    /// Shell パスは登録不可のため何もしない。
    pub fn handle_toggle_registered_folder(state: &mut WindowState, _window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index;
        let current_path = state.ui.pane_manager.panes[active_idx].get_current_path();

        if current_path.is_shell() {
            LayoutController::restore_focus(state);
            return;
        }

        let path_str = current_path.display_path();
        let already_registered = state
            .services
            .registered_folder_manager
            .get()
            .iter()
            .any(|f| f.path == path_str);

        use crate::presentation::components::toast_notification::ToastOptions;
        if already_registered {
            state.services.registered_folder_manager.remove(&path_str);
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::success(crate::fl!(
                    "toast-folder-unregistered"
                )));
            }
        } else {
            state.services.registered_folder_manager.add(path_str);
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::success(crate::fl!("toast-folder-registered")));
            }
        }

        LayoutController::restore_focus(state);
    }

    /// 右クリック: リストビューで選択中のフォルダーアイテムを登録フォルダーにトグル追加/削除する。
    /// 選択アイテムがディレクトリでない場合、またはShellパスの場合は何もしない。
    pub fn handle_toggle_registered_folder_item(state: &mut WindowState, _window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index;

        let item_path = {
            let tab = state.ui.pane_manager.panes[active_idx].active_tab();
            let Some(lv) = &tab.list_view else {
                return;
            };
            let Some(index) = lv.get_focused_item_index() else {
                return;
            };
            let Some(item) = tab.current_items.get(index as usize) else {
                return;
            };
            if item.file_type != crate::domain::FileType::Directory {
                return;
            }
            let current = state.ui.pane_manager.panes[active_idx].get_current_path();
            if current.is_shell() {
                return;
            }
            current.join(&item.name).display_path()
        };

        let already_registered = state
            .services
            .registered_folder_manager
            .get()
            .iter()
            .any(|f| f.path == item_path);

        use crate::presentation::components::toast_notification::ToastOptions;
        if already_registered {
            state.services.registered_folder_manager.remove(&item_path);
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::success(crate::fl!(
                    "toast-folder-unregistered"
                )));
            }
        } else {
            state.services.registered_folder_manager.add(item_path);
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::success(crate::fl!("toast-folder-registered")));
            }
        }

        LayoutController::restore_focus(state);
    }

    pub fn handle_restore_items(state: &mut WindowState, window: HWND) {
        let paths = Self::get_selected_paths(state);
        if paths.is_empty() {
            return;
        }

        let active_idx = state.ui.pane_manager.active_pane_index;
        let active_fs = state.ui.pane_manager.panes[active_idx].get_current_fs();

        if let Some(shell_fs) = active_fs.as_shell_actionable()
            && let Err(e) = shell_fs.restore_items(&paths, Some(window.0 as isize))
        {
            let title = crate::fl!("error-title-with-op", opname = "restore");
            crate::presentation::error_notification::ErrorPresenter::show_error(
                state.services.dialog_service.as_ref(),
                Some(window),
                &title,
                &e,
            );
        }

        Self::refresh_ui_after_op(state, window);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::history_manager::HistoryManager;
    use crate::presentation::windows::window_state::FocusedPane;
    use crate::presentation::windows::window_state::layout_state::LayoutState;
    use crate::presentation::windows::window_state::pane_manager::PaneManager;
    use crate::presentation::windows::window_state::search_state::SearchState;
    use crate::presentation::windows::window_state::state::{UIState, WindowServices, WindowState};
    use crate::presentation::windows::window_state::theme_state::ThemeState;
    use crate::presentation::windows::window_state::tree_view_state::TreeViewState;
    use crate::presentation::windows::window_state::ui_components::UIComponents;
    use crate::tests::mocks::file_system_mock::MockFileSystem;
    use crate::tests::mocks::service_mock::MockDialogService;
    use crate::tests::mocks::ui_mock::MockViewFactory;
    use std::sync::Arc;

    fn setup_test_state() -> (WindowState, Arc<MockDialogService>, Arc<MockFileSystem>) {
        let dialog_service = Arc::new(MockDialogService::new());
        let file_system = Arc::new(MockFileSystem::new(vec![]));
        let history_manager = Arc::new(HistoryManager::new());
        let view_factory = Arc::new(MockViewFactory);

        let services = WindowServices {
            file_service: None,
            auth_service: None,
            onedrive_business_auth_service: None,
            onedrive_personal_auth_service: None,
            history_manager: history_manager.clone(),
            registered_folder_manager: Arc::new(
                crate::application::registered_folder_manager::RegisteredFolderManager::new(),
            ),
            config_repository: None,
            file_system: file_system.clone(),
            shell_fs: file_system.clone(),
            sharepoint_fs: None,
            onedrive_business_fs: None,
            onedrive_personal_fs: None,
            file_operation_notifier: Arc::new(
                crate::tests::mocks::service_mock::CapturingFileOperationNotifier::new(),
            ),
            archive_factory: Box::new(
                crate::infrastructure::archive_filesystem::ArchiveFileSystemFactoryImpl,
            ),
            archive_providers: vec![],
            dialog_service: dialog_service.clone(),
            view_factory,
        };

        let initial_pane = crate::presentation::components::pane::Pane::new(
            PathBuf::from("C:\\"),
            file_system.clone(),
            file_system.clone(),
            None,
            None,
            None,
            None,
            Box::new(crate::infrastructure::archive_filesystem::ArchiveFileSystemFactoryImpl),
            vec![],
        );

        let ui = UIState {
            pane_manager: PaneManager::new(initial_pane),
            tree_view_state: TreeViewState::default(),
            layout_state: LayoutState::default(),
            ui_components: UIComponents::default(),
            theme_state: ThemeState::new(crate::presentation::theme::Theme::new(&None)),
            search_state: SearchState::default(),
            processing_tasks_count: 0,
            progress_dialog: None,
            progress_dialog_shown: false,
            current_op_label: None,
            last_focused_hwnd: None,
            toast_manager: None,
        };

        (WindowState { ui, services }, dialog_service, file_system)
    }

    #[test]
    fn test_handle_delete_cancel() {
        let (mut state, dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        // Set up selection
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // Mock selection empty -> should return early
        FileOperationController::handle_delete_paths(&mut state, window);

        // No dialog should be shown if no paths selected
        assert!(
            dialog_service
                .delete_confirm_results
                .lock()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn test_handle_rename_no_selection() {
        let (mut state, _dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        FileOperationController::handle_rename_path(&mut state, window);

        // Should return early and not crash
    }

    #[test]
    fn test_handle_delete_cancel_with_selection() {
        let (mut state, dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        // Set up selection
        let pane = &mut state.ui.pane_manager.panes[0];
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        *mock_lv.item_count.lock().unwrap() = 1;
        mock_lv.checked_indices.lock().unwrap().push(0);
        pane.active_tab_mut().list_view = Some(mock_lv);
        pane.active_tab_mut().current_items = vec![crate::domain::file_system::FileItem::new(
            "test.txt".to_string(),
            PathBuf::from("C:\\test.txt"),
            crate::domain::file_system::FileType::File,
            0,
            None,
            0,
        )];

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // Inject dialog result: false (Cancel)
        dialog_service.push_delete_confirm_result(false);

        FileOperationController::handle_delete_paths(&mut state, window);

        // Verify no tasks started
        assert_eq!(state.ui.processing_tasks_count, 0);
        assert!(
            dialog_service
                .delete_confirm_results
                .lock()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn test_handle_rename_success() {
        let (mut state, dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        // Set up selection (Exactly 1)
        let pane = &mut state.ui.pane_manager.panes[0];
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        *mock_lv.item_count.lock().unwrap() = 1;
        mock_lv.checked_indices.lock().unwrap().push(0);
        pane.active_tab_mut().list_view = Some(mock_lv);
        pane.active_tab_mut().current_items = vec![crate::domain::file_system::FileItem::new(
            "test.txt".to_string(),
            PathBuf::from("C:\\test.txt"),
            crate::domain::file_system::FileType::File,
            0,
            None,
            0,
        )];

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // Mock FileService to check if request is sent
        state.services.file_service = Some(crate::application::file_service::FileService::new(
            state.services.file_operation_notifier.clone(),
        ));

        // Inject rename result: Some("new.txt")
        dialog_service.push_rename_result(Some("new.txt".to_string()));

        FileOperationController::handle_rename_path(&mut state, window);

        // Verify task started
        assert_eq!(state.ui.processing_tasks_count, 1);
        assert!(dialog_service.rename_results.lock().unwrap().is_empty());
    }

    #[test]
    fn test_handle_transfer_same_path_early_exit() {
        let (mut state, _dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        // Set up 2 panes with same path
        let pane2 = crate::presentation::components::pane::Pane::new(
            PathBuf::from("C:\\"),
            state.services.file_system.clone(),
            state.services.file_system.clone(),
            None,
            None,
            None,
            None,
            Box::new(crate::infrastructure::archive_filesystem::ArchiveFileSystemFactoryImpl),
            vec![],
        );
        state.ui.pane_manager.panes.push(pane2);

        // Set up selection in active pane (0)
        let pane = &mut state.ui.pane_manager.panes[0];
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        *mock_lv.item_count.lock().unwrap() = 1;
        mock_lv.checked_indices.lock().unwrap().push(0);
        pane.active_tab_mut().list_view = Some(mock_lv);
        pane.active_tab_mut().current_items = vec![crate::domain::file_system::FileItem::new(
            "test.txt".to_string(),
            PathBuf::from("C:\\test.txt"),
            crate::domain::file_system::FileType::File,
            0,
            None,
            0,
        )];

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        state.ui.pane_manager.active_pane_index = 0;

        // Mock FileService
        state.services.file_service = Some(crate::application::file_service::FileService::new(
            state.services.file_operation_notifier.clone(),
        ));

        // Attempt Move (transfer) to pane 1 (which also has "C:\")
        FileOperationController::handle_transfer_paths(&mut state, window, true);

        // Verify NO tasks started (early exit)
        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    #[test]
    fn test_handle_toggle_registered_folder_add() {
        let (mut state, _dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        // 初期状態: 登録なし
        assert!(state.services.registered_folder_manager.get().is_empty());

        // Q キーでカレントフォルダー（C:\）を登録
        FileOperationController::handle_toggle_registered_folder(&mut state, window);

        let folders = state.services.registered_folder_manager.get();
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].path, "C:\\");
    }

    #[test]
    fn test_handle_toggle_registered_folder_remove() {
        let (mut state, _dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        // 事前に C:\ を登録しておく
        state
            .services
            .registered_folder_manager
            .add("C:\\".to_string());
        assert_eq!(state.services.registered_folder_manager.get().len(), 1);

        // 再度 Q キーで登録解除
        FileOperationController::handle_toggle_registered_folder(&mut state, window);

        assert!(state.services.registered_folder_manager.get().is_empty());
    }
}
