use crate::presentation::components::specs::{AddressBarOperation, DriveBarOperation};
use crate::presentation::windows::window_state::{
    WindowState, pane_controller::PaneController, search_controller::SearchController,
    tree_controller::TreeController,
};
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::WindowsAndMessaging::{CBN_SELCHANGE, CBN_SETFOCUS};

pub struct ControlEventHandler;

impl ControlEventHandler {
    pub fn handle(window: HWND, state: &mut WindowState, id: u32, code: u32) -> Option<LRESULT> {
        // AddressBar ID (1), DriveBar ID (2) - constants::id に合わせる
        const ID_ADDRESSBAR: u32 = 1;
        const ID_DRIVEBAR: u32 = 2;

        if id == ID_DRIVEBAR {
            if code == CBN_SELCHANGE
                && let Some(tb) = &state.ui.ui_components.toolbar
                && let Some(db) = tb.get_drive_bar()
                && let Some(drive_str) = db.get_selected_drive()
            {
                let active_idx = state.ui.pane_manager.active_pane_index;
                let vpath = crate::domain::virtual_path::VirtualPath::from_string(&drive_str);
                if let Ok(items) = PaneController::set_path(state, active_idx, vpath) {
                    if state.ui.search_state.is_searching {
                        SearchController::end_search(state, window);
                    }
                    let normalized_path = state.ui.pane_manager.panes[active_idx]
                        .active_tab()
                        .navigator
                        .get_current_path()
                        .address_bar_path();

                    state
                        .services
                        .history_manager
                        .add_history(normalized_path.clone())
                        .ok();
                    if let Some(ab) = &state.ui.ui_components.address_bar {
                        ab.add_history(&normalized_path);
                    }
                    let _ = PaneController::apply_items_to_active_pane(state, items, Some(""));
                    if let Some(lv) = &state.ui.pane_manager.panes[active_idx]
                        .active_tab()
                        .list_view
                    {
                        lv.set_focus();
                    }
                }
            }
            return Some(LRESULT(0));
        }

        if id == ID_ADDRESSBAR {
            if code == CBN_SETFOCUS {
                return Some(LRESULT(0));
            }

            if code == CBN_SELCHANGE {
                if let Some(ab) = &state.ui.ui_components.address_bar
                    && let Some(history) = ab.get_selected_history()
                {
                    let active_idx = state.ui.pane_manager.active_pane_index;
                    let vpath = crate::domain::virtual_path::VirtualPath::from_string(&history);

                    // Google Drive: 未ログイン時はログイン確認ダイアログを表示する
                    if matches!(vpath, crate::domain::virtual_path::VirtualPath::GoogleDrive { .. })
                        && state.services.google_drive_fs.is_none()
                        && state.services.google_drive_auth_service.is_some()
                    {
                        use crate::presentation::dialogs::dialog_helper::DialogHelper;
                        if DialogHelper::show_login_confirm(window, "Google Drive") {
                            if let Some(auth) = state.services.google_drive_auth_service.clone() {
                                state.ui.tree_view_state.pending_cloud_nav = Some(vpath);
                                use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
                                use crate::presentation::constants::msg::*;
                                use windows::Win32::UI::WindowsAndMessaging::WM_APP;
                                AuthenticationOrchestrator::run_login(
                                    window.0 as isize,
                                    state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                                    auth,
                                    "Google Drive",
                                    WM_APP + WM_APP_OFFSET_GD_LOGIN_SUCCESS,
                                    WM_APP + WM_APP_OFFSET_GD_LOGIN_ERROR,
                                );
                            }
                        }
                        return Some(LRESULT(0));
                    }

                    if let Ok(items) = PaneController::set_path(state, active_idx, vpath) {
                        if state.ui.search_state.is_searching {
                            SearchController::end_search(state, window);
                        }
                        let _ = PaneController::apply_items_to_active_pane(state, items, None);
                        TreeController::sync_tree_with_current_path(state, window);
                        if let Some(lv) = &state.ui.pane_manager.panes[active_idx]
                            .active_tab()
                            .list_view
                        {
                            lv.set_focus();
                        }
                    }
                }
                return Some(LRESULT(0));
            }
        }

        None
    }
}
