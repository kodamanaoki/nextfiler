use crate::presentation::components::specs::{AddressBarOperation, DriveBarOperation};
use crate::presentation::windows::window_state::{
    FilterController, WindowState, pane_controller::PaneController,
    search_controller::SearchController,
};
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::WindowsAndMessaging::{CBN_SELCHANGE, CBN_SETFOCUS, EN_CHANGE};

pub struct ControlEventHandler;

impl ControlEventHandler {
    pub fn handle(window: HWND, state: &mut WindowState, id: u32, code: u32) -> Option<LRESULT> {
        // AddressBar ID (1), DriveBar ID (2) - constants::id に合わせる
        const ID_ADDRESSBAR: u32 = 1;
        const ID_DRIVEBAR: u32 = 2;
        let id_filter_input = crate::presentation::constants::id::FILTER_INPUT as u32;

        // 即時フィルタ入力欄（#642）の入力変更で表示中リストを絞り込む。
        if id == id_filter_input {
            if code == EN_CHANGE {
                FilterController::on_query_changed(state);
            }
            return Some(LRESULT(0));
        }

        if id == ID_DRIVEBAR {
            if code == CBN_SELCHANGE
                && let Some(tb) = &state.ui.ui_components.toolbar
                && let Some(db) = tb.get_drive_bar()
                && let Some(drive_str) = db.get_selected_drive()
            {
                let active_idx = state.ui.pane_manager.active_pane_index;
                let vpath = crate::domain::virtual_path::VirtualPath::from_string(&drive_str);
                if state.ui.search_state.is_searching {
                    SearchController::end_search(state, window);
                }
                PaneController::navigate_to_path(
                    state,
                    window,
                    active_idx,
                    vpath,
                    Some(String::new()),
                );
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
                    if matches!(
                        vpath,
                        crate::domain::virtual_path::VirtualPath::GoogleDrive { .. }
                    ) && state.services.cloud_fs.google_drive().is_none()
                        && state.services.google_drive_auth_service.is_some()
                    {
                        use crate::presentation::dialogs::dialog_helper::DialogHelper;
                        if DialogHelper::show_login_confirm(window, "Google Drive")
                            && let Some(auth) = state.services.google_drive_auth_service.clone()
                        {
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
                        return Some(LRESULT(0));
                    }

                    // Box: 未ログイン時はログイン確認ダイアログを表示する
                    if matches!(vpath, crate::domain::virtual_path::VirtualPath::Box { .. })
                        && state.services.cloud_fs.box_storage().is_none()
                        && state.services.box_auth_service.is_some()
                    {
                        use crate::presentation::dialogs::dialog_helper::DialogHelper;
                        if DialogHelper::show_login_confirm(window, "Box")
                            && let Some(auth) = state.services.box_auth_service.clone()
                        {
                            state.ui.tree_view_state.pending_cloud_nav = Some(vpath);
                            use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
                            use crate::presentation::constants::msg::*;
                            use windows::Win32::UI::WindowsAndMessaging::WM_APP;
                            AuthenticationOrchestrator::run_login(
                                window.0 as isize,
                                state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                                auth,
                                "Box",
                                WM_APP + WM_APP_OFFSET_BOX_LOGIN_SUCCESS,
                                WM_APP + WM_APP_OFFSET_BOX_LOGIN_ERROR,
                            );
                        }
                        return Some(LRESULT(0));
                    }

                    if state.ui.search_state.is_searching {
                        SearchController::end_search(state, window);
                    }
                    PaneController::navigate_to_path(state, window, active_idx, vpath, None);
                }
                return Some(LRESULT(0));
            }
        }

        None
    }
}
