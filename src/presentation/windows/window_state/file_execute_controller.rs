use super::{WindowState, layout_controller::LayoutController, pane_controller::PaneController};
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
        let item_data = PaneController::get_focused_item(state, active_idx)
            .map(|item| (item.path.clone(), item.file_type.is_dir()));

        if let Some((path, is_dir)) = item_data {
            if is_dir {
                if let Some(pane) = state.ui.pane_manager.panes.get_mut(active_idx) {
                    let virtual_path =
                        crate::domain::virtual_path::VirtualPath::from_physical(path.clone());
                    let _ = pane.active_tab_mut().navigator.set_path(virtual_path);
                    let _ = PaneController::refresh_pane(state, active_idx, None);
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
