use super::{WindowState, layout_controller::LayoutController, pane_controller::PaneController};
use windows::Win32::Foundation::HWND;
use windows::core::PCWSTR;

pub struct FileExecuteController;

impl FileExecuteController {
    pub fn handle_edit_file(state: &WindowState, active_idx: usize, window: HWND) {
        if let Some(item) = PaneController::get_focused_item(state, active_idx)
            && !item.file_type.is_dir()
        {
            use windows::Win32::UI::Shell::ShellExecuteW;
            use windows::Win32::UI::WindowsAndMessaging::SW_SHOW;

            let path_wide: Vec<u16> = item
                .path
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();

            unsafe {
                ShellExecuteW(
                    Some(window),
                    windows::core::w!("edit"),
                    PCWSTR::from_raw(path_wide.as_ptr()),
                    None,
                    None,
                    SW_SHOW,
                );
            }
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
                use windows::Win32::UI::Shell::ShellExecuteW;
                use windows::Win32::UI::WindowsAndMessaging::SW_SHOW;

                let path_wide: Vec<u16> = path
                    .to_string_lossy()
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();

                unsafe {
                    ShellExecuteW(
                        None,
                        None,
                        PCWSTR::from_raw(path_wide.as_ptr()),
                        None,
                        None,
                        SW_SHOW,
                    );
                }
                LayoutController::restore_focus(state);
            }
        }
    }
}
