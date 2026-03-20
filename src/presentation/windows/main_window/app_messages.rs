use crate::application::file_service::WM_APP_FILE_OP_CANCEL;
use crate::application::file_service::WM_APP_FILE_OP_COMPLETE;
use crate::presentation::keyboard::KeyboardHandler;
use crate::presentation::windows::main_window::WM_APP_KEY_EVENT;
use crate::presentation::windows::window_state::{
    WindowState, file_operation_controller::FileOperationController,
    pane_controller::PaneController, tree_controller::TreeController,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};

/// # Safety
///
/// This function is unsafe because it handles Win32 application messages and raw pointer operations.
pub unsafe fn handle(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    state_ptr: *mut WindowState,
) -> Option<LRESULT> {
    use crate::presentation::constants::msg::{
        WM_APP_OFFSET_ODB_TOKEN_REFRESH_FAILED, WM_APP_OFFSET_ODB_TOKEN_REFRESHED,
        WM_APP_OFFSET_ODP_LOGIN_ERROR, WM_APP_OFFSET_ODP_LOGIN_SUCCESS,
        WM_APP_OFFSET_ODP_TOKEN_REFRESH_FAILED, WM_APP_OFFSET_ODP_TOKEN_REFRESHED,
        WM_APP_OFFSET_SP_LOGIN_ERROR, WM_APP_OFFSET_SP_LOGIN_SUCCESS,
        WM_APP_OFFSET_TOKEN_REFRESH_FAILED, WM_APP_OFFSET_TOKEN_REFRESHED,
    };
    use crate::presentation::windows::main_window::{
        WM_APP_CLOSE_TAB, WM_APP_SYNC_TREE, WM_APP_TAB_SELECTED,
    };
    use windows::Win32::UI::WindowsAndMessaging::WM_APP;

    let wm_app_sp_login_success = WM_APP + WM_APP_OFFSET_SP_LOGIN_SUCCESS;
    let wm_app_sp_login_error = WM_APP + WM_APP_OFFSET_SP_LOGIN_ERROR;
    let wm_app_odp_login_success = WM_APP + WM_APP_OFFSET_ODP_LOGIN_SUCCESS;
    let wm_app_odp_login_error = WM_APP + WM_APP_OFFSET_ODP_LOGIN_ERROR;
    let wm_app_token_refreshed = crate::presentation::windows::main_window::WM_APP_KEY_EVENT
        - crate::presentation::constants::msg::WM_APP_OFFSET_KEY_EVENT
        + WM_APP_OFFSET_TOKEN_REFRESHED;
    let wm_app_token_refresh_failed = crate::presentation::windows::main_window::WM_APP_KEY_EVENT
        - crate::presentation::constants::msg::WM_APP_OFFSET_KEY_EVENT
        + WM_APP_OFFSET_TOKEN_REFRESH_FAILED;
    let wm_app_odb_token_refreshed = crate::presentation::windows::main_window::WM_APP_KEY_EVENT
        - crate::presentation::constants::msg::WM_APP_OFFSET_KEY_EVENT
        + WM_APP_OFFSET_ODB_TOKEN_REFRESHED;
    let wm_app_odb_token_refresh_failed =
        crate::presentation::windows::main_window::WM_APP_KEY_EVENT
            - crate::presentation::constants::msg::WM_APP_OFFSET_KEY_EVENT
            + WM_APP_OFFSET_ODB_TOKEN_REFRESH_FAILED;
    let wm_app_odp_token_refreshed = crate::presentation::windows::main_window::WM_APP_KEY_EVENT
        - crate::presentation::constants::msg::WM_APP_OFFSET_KEY_EVENT
        + WM_APP_OFFSET_ODP_TOKEN_REFRESHED;
    let wm_app_odp_token_refresh_failed =
        crate::presentation::windows::main_window::WM_APP_KEY_EVENT
            - crate::presentation::constants::msg::WM_APP_OFFSET_KEY_EVENT
            + WM_APP_OFFSET_ODP_TOKEN_REFRESH_FAILED;

    if msg == wm_app_token_refreshed {
        log::info!("Token refreshed successfully in background");
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            PaneController::update_status_bar(state);
        }
        return Some(LRESULT(0));
    }

    if msg == wm_app_token_refresh_failed {
        // LPARAMに入っているエラーメッセージを取り出す
        let err_box = unsafe { Box::from_raw(lparam.0 as *mut String) };
        log::error!("Background token refresh failed: {}", *err_box);

        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            // SharePoint と OneDrive for Business は認証を共有するため、両方クリア
            state.services.sharepoint_fs = None;
            state.services.onedrive_business_fs = None;
            // タイマーも停止（auth_service の current_token はすでに None になっている）
            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::KillTimer(
                    Some(hwnd),
                    crate::presentation::constants::timer::TOKEN_REFRESH_TIMER_ID,
                )
            };
            // ステータスバーへの「再認証が必要です」表示（Microsoft 365 統合）
            if let Some(sb) = &state.ui.ui_components.status_bar {
                let msg = crate::fl!("status-reauth-required");
                sb.set_part_text(1, &msg);
            }
        }

        return Some(LRESULT(0));
    }

    if msg == wm_app_sp_login_success {
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            let auth_opt = state.services.auth_service.clone();
            if let Some(auth) = auth_opt {
                use crate::infrastructure::onedrive_filesystem::{
                    OneDriveFileSystem, OneDriveType,
                };
                use crate::infrastructure::sharepoint_filesystem::SharePointFileSystem;
                use std::sync::Arc;
                // SharePoint と OneDrive for Business は同一の認証を共有するため、両方を有効化
                state.services.sharepoint_fs =
                    Some(Arc::new(SharePointFileSystem::new(auth.clone())));
                state.services.onedrive_business_fs = Some(Arc::new(OneDriveFileSystem::new(
                    auth.clone(),
                    OneDriveType::Business,
                )));
                PaneController::update_ui_state(state);

                // Start background token refresh timer (共有認証のため SP タイマー1本のみ)
                let interval =
                    crate::presentation::constants::time::TOKEN_REFRESH_INTERVAL.as_millis() as u32;
                let _ = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::SetTimer(
                        Some(hwnd),
                        crate::presentation::constants::timer::TOKEN_REFRESH_TIMER_ID,
                        interval,
                        None,
                    )
                };
                log::info!(
                    "Token refresh timer started after Microsoft Business login (via SharePoint)"
                );
            }
        }
        return Some(LRESULT(0));
    }

    if msg == wm_app_sp_login_error {
        use crate::presentation::dialogs::dialog_helper::DialogHelper;
        DialogHelper::show_error_message(
            hwnd,
            "SharePoint Login Error",
            "Failed to login to SharePoint. Please try again.",
        );
        return Some(LRESULT(0));
    }

    if msg == wm_app_odp_login_success {
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            let auth_opt = state.services.onedrive_personal_auth_service.clone();
            if let Some(auth) = auth_opt {
                use crate::infrastructure::onedrive_filesystem::{
                    OneDriveFileSystem, OneDriveType,
                };
                use std::sync::Arc;
                state.services.onedrive_personal_fs = Some(Arc::new(OneDriveFileSystem::new(
                    auth.clone(),
                    OneDriveType::Personal,
                )));
                PaneController::update_ui_state(state);

                let interval =
                    crate::presentation::constants::time::TOKEN_REFRESH_INTERVAL.as_millis() as u32;
                let _ = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::SetTimer(
                        Some(hwnd),
                        crate::presentation::constants::timer::ONEDRIVE_PERSONAL_TOKEN_REFRESH_TIMER_ID,
                        interval,
                        None,
                    )
                };
                log::info!("OneDrive Personal token refresh timer started after login");
            }
        }
        return Some(LRESULT(0));
    }

    if msg == wm_app_odp_login_error {
        use crate::presentation::dialogs::dialog_helper::DialogHelper;
        DialogHelper::show_error_message(
            hwnd,
            &crate::fl!("error-odp-login-title"),
            &crate::fl!("error-odp-login-message"),
        );
        return Some(LRESULT(0));
    }

    if msg == wm_app_odb_token_refreshed {
        log::info!("OneDrive for Business token refreshed successfully in background");
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            PaneController::update_status_bar(state);
        }
        return Some(LRESULT(0));
    }

    if msg == wm_app_odb_token_refresh_failed {
        let err_box = unsafe { Box::from_raw(lparam.0 as *mut String) };
        log::error!(
            "OneDrive for Business background token refresh failed: {}",
            *err_box
        );
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            state.services.onedrive_business_fs = None;
            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::KillTimer(
                    Some(hwnd),
                    crate::presentation::constants::timer::ONEDRIVE_BUSINESS_TOKEN_REFRESH_TIMER_ID,
                )
            };
            if let Some(sb) = &state.ui.ui_components.status_bar {
                let msg = crate::fl!("status-reauth-required");
                sb.set_part_text(1, &msg);
            }
        }
        return Some(LRESULT(0));
    }

    if msg == wm_app_odp_token_refreshed {
        log::info!("OneDrive Personal token refreshed successfully in background");
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            PaneController::update_status_bar(state);
        }
        return Some(LRESULT(0));
    }

    if msg == wm_app_odp_token_refresh_failed {
        let err_box = unsafe { Box::from_raw(lparam.0 as *mut String) };
        log::error!(
            "OneDrive Personal background token refresh failed: {}",
            *err_box
        );
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            state.services.onedrive_personal_fs = None;
            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::KillTimer(
                    Some(hwnd),
                    crate::presentation::constants::timer::ONEDRIVE_PERSONAL_TOKEN_REFRESH_TIMER_ID,
                )
            };
            if let Some(sb) = &state.ui.ui_components.status_bar {
                let msg = crate::fl!("status-reauth-required");
                sb.set_part_text(2, &msg);
            }
        }
        return Some(LRESULT(0));
    }

    match msg {
        WM_APP_KEY_EVENT => {
            if state_ptr.is_null() {
                return None;
            }
            let state = unsafe { &mut *state_ptr };
            unsafe {
                KeyboardHandler::handle_app_key_event(state, hwnd, wparam, lparam);
            }
            return Some(LRESULT(0));
        }
        WM_APP_FILE_OP_COMPLETE => {
            if !state_ptr.is_null() {
                unsafe {
                    FileOperationController::handle_file_op_complete(
                        &mut *state_ptr,
                        hwnd,
                        wparam.0,
                        lparam.0,
                    );
                }
            }
            return Some(LRESULT(0));
        }
        crate::application::file_service::WM_APP_FILE_OP_PROGRESS => {
            if !state_ptr.is_null() {
                unsafe {
                    FileOperationController::handle_file_op_progress(
                        &mut *state_ptr,
                        hwnd,
                        lparam.0,
                    );
                }
            }
            return Some(LRESULT(0));
        }
        WM_APP_FILE_OP_CANCEL => {
            if !state_ptr.is_null() {
                unsafe {
                    if let Some(fs) = &(*state_ptr).services.file_service {
                        fs.request_cancel();
                    }
                }
            }
            return Some(LRESULT(0));
        }
        _ => {}
    }

    if msg == WM_APP_SYNC_TREE {
        if !state_ptr.is_null() {
            unsafe {
                TreeController::sync_tree_with_current_path(&mut *state_ptr);
            }
        }
        return Some(LRESULT(0));
    }

    if msg == WM_APP_CLOSE_TAB {
        if !state_ptr.is_null() {
            let pane_idx = wparam.0;
            let tab_identifier = lparam;
            unsafe {
                PaneController::close_tab(&mut *state_ptr, hwnd, pane_idx, tab_identifier);
            }
        }
        return Some(LRESULT(0));
    }

    if msg == WM_APP_TAB_SELECTED {
        if !state_ptr.is_null() {
            let pane_idx = wparam.0;
            let new_tab_index = lparam.0 as usize;
            let state = unsafe { &mut *state_ptr };

            if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_idx) {
                let active_tab_index = pane.active_tab_index;
                if new_tab_index < pane.tabs.len() && new_tab_index != active_tab_index {
                    if let Some(lv) = &pane.active_tab().list_view {
                        lv.set_visible(false);
                    }
                    pane.active_tab_index = new_tab_index;
                    if let Some(lv) = &pane.active_tab().list_view {
                        lv.set_visible(true);
                    }

                    state.ui.pane_manager.active_pane_index = pane_idx;

                    if let Err(e) = PaneController::refresh_pane(state, pane_idx, None) {
                        log::error!("Failed to refresh pane {}: {}", pane_idx, e);
                    }

                    unsafe {
                        use crate::presentation::windows::window_state::LayoutController;
                        LayoutController::restore_active_pane_focus(state);

                        let mut rect = windows::Win32::Foundation::RECT::default();
                        let _ =
                            windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rect);
                        crate::presentation::windows::main_window_layout::MainWindowLayout::layout(
                            hwnd,
                            state,
                            rect.right - rect.left,
                            rect.bottom - rect.top,
                        );
                    }
                } else if pane_idx != state.ui.pane_manager.active_pane_index {
                    // 別ペインのタブをクリックしたときはアクティブペインだけ切り替える
                    state.ui.pane_manager.active_pane_index = pane_idx;
                    PaneController::update_ui_state(state);
                    use crate::presentation::windows::window_state::LayoutController;
                    LayoutController::restore_active_pane_focus(state);
                }
            }
        }
        return Some(LRESULT(0));
    }

    None
}
