use crate::presentation::components::menu;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOW;
use windows::core::{PCWSTR, w};

pub struct NavigationHandler;

impl NavigationHandler {
    pub fn handle(window: HWND, state: &mut WindowState, id: u32) -> Option<LRESULT> {
        let id_val = id as usize;
        if id_val == menu::IDM_FILE_EXIT {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(window);
            }
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_FILE_OPEN {
            let active_idx = state.ui.pane_manager.active_pane_index;
            let mut target_virtual_path = None;
            let active_pane = &state.ui.pane_manager.panes[active_idx];
            if let Some(lv) = &active_pane.active_tab().list_view
                && let Some(index) = lv.get_focused_item_index()
                && let Some(item) = active_pane.active_tab().current_items.get(index as usize)
            {
                match item.file_type {
                    crate::domain::FileType::Directory => {
                        let current = active_pane.active_tab().navigator.get_current_path();
                        target_virtual_path = Some(current.join(&item.name));
                    }
                    crate::domain::FileType::Archive => {
                        let path = item.path.clone();
                        target_virtual_path =
                            Some(crate::domain::virtual_path::VirtualPath::Archive {
                                archive_path: path,
                                internal_path: std::path::PathBuf::from(""),
                            });
                    }
                    _ => {
                        use windows::Win32::UI::Shell::ShellExecuteW;
                        let path_hstring =
                            windows::core::HSTRING::from(&item.path.to_string_lossy().to_string());
                        let operation = w!("open");
                        unsafe {
                            let _ = ShellExecuteW(
                                Some(window),
                                operation,
                                PCWSTR(path_hstring.as_ptr()),
                                PCWSTR::null(),
                                PCWSTR::null(),
                                SW_SHOW,
                            );
                        }
                    }
                }
            }

            if let Some(path) = target_virtual_path {
                match state.ui.pane_manager.panes[active_idx]
                    .active_tab_mut()
                    .navigator
                    .set_path(path)
                {
                    Ok(_) => {
                        let _ = state.refresh_active_pane(Some(""));
                    }
                    Err(e) => {
                        crate::presentation::error_notification::ErrorPresenter::show_error(
                            state.services.dialog_service.as_ref(),
                            Some(window),
                            &crate::fl!("error-path-not-found-title"),
                            &e,
                        );
                    }
                }
            }
            return Some(LRESULT(0));
        }

        None
    }
}
