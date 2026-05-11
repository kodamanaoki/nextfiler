use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::menu;
use crate::presentation::windows::window_state::{
    WindowState, file_execute_controller::FileExecuteController, pane_controller::PaneController,
    search_controller::SearchController,
};
use windows::Win32::Foundation::{HWND, LRESULT};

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
                        target_virtual_path = Some(if matches!(
                            current,
                            VirtualPath::GoogleDrive { .. }
                        ) {
                            let file_id_cow = item.path.to_string_lossy();
                            let file_id = file_id_cow
                                .strip_prefix("gdrive://")
                                .unwrap_or(&file_id_cow)
                                .to_string();
                            current
                                .google_drive_child(&file_id, &item.name)
                                .unwrap_or_else(|| {
                                    VirtualPath::from_string(&item.path.to_string_lossy())
                                })
                        } else {
                            current.join(&item.name)
                        });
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
                        FileExecuteController::handle_execute_file(state, active_idx, window);
                    }
                }
            }

            if let Some(path) = target_virtual_path {
                match PaneController::set_path(state, active_idx, path) {
                    Ok(items) => {
                        if state.ui.search_state.is_searching {
                            SearchController::end_search(state, window);
                        }
                        let _ = PaneController::apply_items_to_active_pane(state, items, Some(""));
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
