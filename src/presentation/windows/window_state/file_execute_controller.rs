use super::{WindowState, layout_controller::LayoutController, pane_controller::PaneController};
use crate::domain::virtual_path::VirtualPath;
use windows::Win32::Foundation::HWND;

pub struct FileExecuteController;

impl FileExecuteController {
    pub fn handle_edit_file(state: &WindowState, active_idx: usize, window: HWND) {
        if let Some(item) = PaneController::get_focused_item(state, active_idx)
            && !item.file_type.is_dir()
            && let Some(shell_fs) = state.services.file_system.as_shell_actionable()
        {
            let _ = shell_fs.edit(&item.path, Some(window.0 as isize));
        }
    }

    pub fn handle_execute_file(state: &mut WindowState, active_idx: usize, _window: HWND) {
        let item_data = PaneController::get_focused_item(state, active_idx).map(|item| {
            (
                item.path.clone(),
                item.name.clone(),
                item.file_type.is_dir(),
            )
        });

        if let Some((path, name, is_dir)) = item_data {
            if is_dir {
                // Google Drive の場合: current_path を先に取得して segments 付き VirtualPath を生成する
                let current_path = state
                    .ui
                    .pane_manager
                    .panes
                    .get(active_idx)
                    .map(|pane| pane.active_tab().navigator.get_current_path().clone());

                if let Some(current_path) = current_path {
                    let virtual_path = match &current_path {
                        VirtualPath::GoogleDrive { .. } => {
                            let file_id_cow = path.to_string_lossy();
                            let file_id = file_id_cow
                                .strip_prefix("gdrive://")
                                .unwrap_or(&file_id_cow)
                                .to_string();
                            current_path
                                .google_drive_child(&file_id, &name)
                                .unwrap_or_else(|| {
                                    VirtualPath::from_string(&path.to_string_lossy())
                                })
                        }
                        _ => VirtualPath::from_physical(path.clone()),
                    };
                    if let Some(pane) = state.ui.pane_manager.panes.get_mut(active_idx) {
                        let _ = pane.active_tab_mut().navigator.set_path(virtual_path);
                        let _ = PaneController::refresh_pane(state, active_idx, None);
                    }
                }
            } else {
                if let Some(shell_fs) = state.services.file_system.as_shell_actionable() {
                    let _ = shell_fs.execute(&path, None);
                }
                LayoutController::restore_focus(state);
            }
        }
    }
}
