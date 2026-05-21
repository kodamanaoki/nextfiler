use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::specs::{AddressBarOperation, TreeViewOperation};
use crate::presentation::windows::window_state::tree_controller::{
    ONEDRIVE_BUSINESS_PATH, ONEDRIVE_PERSONAL_PATH,
};
use crate::presentation::windows::window_state::tree_view_state::OneDrivePending;
use crate::presentation::windows::window_state::{
    PaneController, SearchController, TreeController, WindowState,
};
use windows::Win32::Foundation::{LPARAM, LRESULT};
use windows::Win32::UI::Controls::{
    NM_SETFOCUS, NMHDR, NMTREEVIEWW, TVE_EXPAND, TVN_ITEMEXPANDEDW, TVN_ITEMEXPANDINGW,
    TVN_SELCHANGEDW,
};

/// # Safety
///
/// This function is unsafe because it handles Win32 notifications and raw pointer operations.
pub unsafe fn handle(
    state: &mut WindowState,
    window: windows::Win32::Foundation::HWND,
    lparam: LPARAM,
    _nmhdr: *const NMHDR,
    code: u32,
) -> Option<LRESULT> {
    if code == TVN_SELCHANGEDW {
        if state.ui.tree_view_state.ignore_selection_change {
            return Some(LRESULT(0));
        }
        let nm_tree = lparam.0 as *const NMTREEVIEWW;
        if !nm_tree.is_null() {
            let h_item = unsafe { (*nm_tree).itemNew.hItem };
            let vpath_opt = state.ui.tree_view_state.item_map.get(&h_item.0).cloned();
            if let Some(vpath) = vpath_opt {
                let active_idx = state.ui.pane_manager.active_pane_index;
                // コンテナノード（sharepoint-site:// 等）はナビゲートしない
                if let VirtualPath::Physical(p) = &vpath {
                    let s = p.to_string_lossy();
                    if s.starts_with("sharepoint-site://") || s == "onedrive-root://" {
                        return Some(LRESULT(0));
                    }
                    // SharePoint ルート: 未ログイン時はログイン確認を表示
                    if s == "sharepoint-root://" {
                        let is_authed = state
                            .services
                            .auth_service
                            .as_ref()
                            .and_then(|a| a.is_authenticated().ok())
                            .unwrap_or(false);
                        if !is_authed {
                            let confirmed = crate::presentation::dialogs::dialog_helper::DialogHelper::show_login_confirm(
                                window,
                                "SharePoint",
                            );
                            if confirmed && let Some(auth) = state.services.auth_service.clone() {
                                state.ui.tree_view_state.pending_sharepoint_root_expand = true;
                                use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
                                use crate::presentation::constants::msg::*;
                                use windows::Win32::UI::WindowsAndMessaging::WM_APP;
                                AuthenticationOrchestrator::run_login(
                                    window.0 as isize,
                                    state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                                    auth,
                                    "SharePoint/OneDrive Business",
                                    WM_APP + WM_APP_OFFSET_SP_LOGIN_SUCCESS,
                                    WM_APP + WM_APP_OFFSET_SP_LOGIN_ERROR,
                                );
                            }
                        }
                        return Some(LRESULT(0));
                    }
                    // OneDrive プレースホルダーノード: 未ログイン時はログイン確認を表示
                    if s == ONEDRIVE_PERSONAL_PATH {
                        let is_authed = state
                            .services
                            .onedrive_personal_auth_service
                            .as_ref()
                            .and_then(|a| a.is_authenticated().ok())
                            .unwrap_or(false);
                        if !is_authed {
                            let confirmed = crate::presentation::dialogs::dialog_helper::DialogHelper::show_login_confirm(window, "OneDrive Personal");
                            if confirmed
                                && let Some(auth) =
                                    state.services.onedrive_personal_auth_service.clone()
                            {
                                state.ui.tree_view_state.pending_onedrive_nav =
                                    Some(OneDrivePending::Personal);
                                use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
                                use crate::presentation::constants::msg::*;
                                use windows::Win32::UI::WindowsAndMessaging::WM_APP;
                                AuthenticationOrchestrator::run_login(
                                    window.0 as isize,
                                    state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                                    auth,
                                    "OneDrive Personal",
                                    WM_APP + WM_APP_OFFSET_ODP_LOGIN_SUCCESS,
                                    WM_APP + WM_APP_OFFSET_ODP_LOGIN_ERROR,
                                );
                            }
                        }
                        return Some(LRESULT(0));
                    }
                    if s == ONEDRIVE_BUSINESS_PATH {
                        let is_authed = state
                            .services
                            .onedrive_business_auth_service
                            .as_ref()
                            .and_then(|a| a.is_authenticated().ok())
                            .unwrap_or(false);
                        if !is_authed {
                            let confirmed = crate::presentation::dialogs::dialog_helper::DialogHelper::show_login_confirm(window, "OneDrive Business");
                            if confirmed && let Some(auth) = state.services.auth_service.clone() {
                                state.ui.tree_view_state.pending_onedrive_nav =
                                    Some(OneDrivePending::Business);
                                use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
                                use crate::presentation::constants::msg::*;
                                use windows::Win32::UI::WindowsAndMessaging::WM_APP;
                                AuthenticationOrchestrator::run_login(
                                    window.0 as isize,
                                    state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                                    auth,
                                    "SharePoint/OneDrive Business",
                                    WM_APP + WM_APP_OFFSET_SP_LOGIN_SUCCESS,
                                    WM_APP + WM_APP_OFFSET_SP_LOGIN_ERROR,
                                );
                            }
                        }
                        return Some(LRESULT(0));
                    }
                }
                // Dropbox ルートノード: 未ログイン時はログイン確認を表示
                if let VirtualPath::Dropbox { .. } = &vpath {
                    let is_authed = state
                        .services
                        .dropbox_auth_service
                        .as_ref()
                        .and_then(|a| a.is_authenticated().ok())
                        .unwrap_or(false);
                    if !is_authed {
                        let confirmed =
                            crate::presentation::dialogs::dialog_helper::DialogHelper::show_login_confirm(
                                window, "Dropbox",
                            );
                        if confirmed
                            && let Some(auth) = state.services.dropbox_auth_service.clone()
                        {
                            use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
                            use crate::presentation::constants::msg::*;
                            use windows::Win32::UI::WindowsAndMessaging::WM_APP;
                            AuthenticationOrchestrator::run_login(
                                window.0 as isize,
                                state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                                auth,
                                "Dropbox",
                                WM_APP + WM_APP_OFFSET_DROPBOX_LOGIN_SUCCESS,
                                WM_APP + WM_APP_OFFSET_DROPBOX_LOGIN_ERROR,
                            );
                        }
                        return Some(LRESULT(0));
                    }
                }

                // item_map から VirtualPath を直接使用することで表示名（name）が保持される
                if let Ok(items) = PaneController::set_path(state, active_idx, vpath) {
                    if state.ui.search_state.is_searching {
                        SearchController::end_search(state, window);
                    }
                    let _ = PaneController::apply_items_to_active_pane(state, items, None);
                    let history_path = state.ui.pane_manager.panes[active_idx]
                        .active_tab()
                        .navigator
                        .get_current_path()
                        .display_path();
                    state
                        .services
                        .history_manager
                        .add_history(history_path.clone())
                        .ok();
                    if let Some(ab) = &state.ui.ui_components.address_bar {
                        let display = state.ui.pane_manager.panes[active_idx]
                            .active_tab()
                            .navigator
                            .get_current_path()
                            .address_bar_path();
                        ab.add_history_display(&display, &history_path);
                    }
                }
            }
        }
        return Some(LRESULT(0));
    } else if code == NM_SETFOCUS {
        let nmhdr = lparam.0 as *const NMHDR;
        if !nmhdr.is_null() {
            let hwnd_from = unsafe { (*nmhdr).hwndFrom };
            state.ui.layout_state.last_focused_pane =
                crate::presentation::windows::window_state::FocusedPane::TreeView;
            state.ui.last_focused_hwnd = Some(hwnd_from);
        }
        return Some(LRESULT(0));
    } else if code == TVN_ITEMEXPANDINGW {
        let nm_tree = lparam.0 as *const NMTREEVIEWW;
        if !nm_tree.is_null() {
            let action = unsafe { (*nm_tree).action };
            if action.0 == TVE_EXPAND.0 {
                let h_item = unsafe { (*nm_tree).itemNew.hItem };
                let h_item_isize = h_item.0;

                // Check for dummy child and populate if needed
                // data.populate_tree_children handles the check for dummy item (empty text)
                // so we can just call it directly. It is idempotent for already populated items.
                if let Some(vpath) = state
                    .ui
                    .tree_view_state
                    .item_map
                    .get(&h_item_isize)
                    .cloned()
                {
                    let path_buf = vpath.to_path_buf();
                    TreeController::populate_tree_children(state, window, h_item_isize, &path_buf);
                }
            }
        }
        return Some(LRESULT(0));
    } else if code == TVN_ITEMEXPANDEDW {
        // 描画崩れを防ぐために強制再描画を行う
        if let Some(tv) = &state.ui.tree_view_state.view {
            tv.invalidate();
        }
        return Some(LRESULT(0));
    }
    None
}
