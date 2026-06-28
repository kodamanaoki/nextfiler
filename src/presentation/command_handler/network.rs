use crate::application::smb_connection_service::SmbConnectionService;
use crate::infrastructure::smb_filesystem::SmbConnectionManager;
use crate::presentation::components::menu;
use crate::presentation::dialogs::cloud_connections_dialog::CloudConnectionsDialog;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::smb_connect_dialog::SmbConnectDialog;
use crate::presentation::dialogs::smb_connections_dialog::SmbConnectionsDialog;
use crate::presentation::windows::window_state::tree_controller::TreeController;
use crate::presentation::windows::window_state::{LayoutController, PaneController, WindowState};
use windows::Win32::Foundation::{HWND, LRESULT};

pub struct NetworkHandler;

impl NetworkHandler {
    pub fn handle(window: HWND, state: &mut WindowState, id: u32) -> Option<LRESULT> {
        let id_val = id as usize;

        if id_val == menu::IDM_NET_SMB_CONNECT {
            Self::handle_smb_connect(window, state);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_NET_SMB_CONNECTIONS {
            Self::handle_smb_connections(window, state);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_NET_M365_LOGIN {
            Self::handle_m365_login(window, state);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_NET_M365_LOGOUT {
            Self::handle_m365_logout(window, state);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_NET_ODP_LOGIN {
            Self::handle_odp_login(window, state);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_NET_ODP_LOGOUT {
            Self::handle_odp_logout(window, state);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_NET_GD_LOGIN {
            Self::handle_gd_login(window, state);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_NET_GD_LOGOUT {
            Self::handle_gd_logout(window, state);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_NET_DROPBOX_LOGIN {
            Self::handle_dropbox_login(window, state);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_NET_DROPBOX_LOGOUT {
            Self::handle_dropbox_logout(window, state);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_NET_BOX_LOGIN {
            Self::handle_box_login(window, state);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_NET_BOX_LOGOUT {
            Self::handle_box_logout(window, state);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_CLOUD_MANAGE {
            Self::handle_cloud_manage(window, state);
            return Some(LRESULT(0));
        }

        None
    }

    fn handle_m365_login(window: HWND, state: &mut WindowState) {
        if let Some(auth) = state.services.auth_service.clone() {
            if auth.is_authenticated().unwrap_or_else(|e| {
                log::error!("is_authenticated failed: {e}");
                false
            }) {
                // 認証済みの場合でも FS が未作成であれば作成する（ODB ログイン後に SP を開く場合など）
                if state.services.cloud_fs.sharepoint().is_none() {
                    use crate::infrastructure::sharepoint_filesystem::SharePointFileSystem;
                    use std::sync::Arc;
                    state
                        .services
                        .cloud_fs
                        .set_sharepoint(Some(Arc::new(SharePointFileSystem::new(auth.clone()))));
                }
                if state.services.cloud_fs.onedrive_business().is_none() {
                    use crate::infrastructure::onedrive_filesystem::{
                        OneDriveFileSystem, OneDriveType,
                    };
                    use std::sync::Arc;
                    state.services.cloud_fs.set_onedrive_business(Some(Arc::new(
                        OneDriveFileSystem::new(auth.clone(), OneDriveType::Business),
                    )));
                }
                log::info!("Microsoft 365 is already logged in, skipping login flow.");
                return;
            }

            use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
            use crate::presentation::constants::msg::{
                WM_APP_OFFSET_SP_LOGIN_ERROR, WM_APP_OFFSET_SP_LOGIN_SUCCESS,
            };
            use windows::Win32::UI::WindowsAndMessaging::WM_APP;

            AuthenticationOrchestrator::run_login(
                window.0 as isize,
                state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                auth,
                "Microsoft 365",
                WM_APP + WM_APP_OFFSET_SP_LOGIN_SUCCESS,
                WM_APP + WM_APP_OFFSET_SP_LOGIN_ERROR,
            );
        }
    }

    fn handle_m365_logout(_window: HWND, state: &mut WindowState) {
        if let Some(ref auth) = state.services.auth_service {
            if let Err(e) = auth.logout() {
                log::error!("Microsoft 365 logout failed: {}", e);
            }

            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::KillTimer(
                    Some(_window),
                    crate::presentation::constants::timer::TOKEN_REFRESH_TIMER_ID,
                )
            };
            log::info!("Token refresh timer stopped on Microsoft 365 logout");

            if let Some(sb) = &state.ui.ui_components.status_bar {
                sb.set_part_text(1, "");
                sb.set_part_text(2, "");
            }

            state.services.cloud_fs.set_sharepoint(None);
            state.services.cloud_fs.set_onedrive_business(None);

            PaneController::update_status_bar(state);
        }
    }

    fn handle_odp_login(window: HWND, state: &mut WindowState) {
        if let Some(auth) = state.services.onedrive_personal_auth_service.clone() {
            if auth.is_authenticated().unwrap_or_else(|e| {
                log::error!("is_authenticated failed: {e}");
                false
            }) {
                log::info!("OneDrive Personal is already logged in, skipping login flow.");
                return;
            }

            use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
            use crate::presentation::constants::msg::{
                WM_APP_OFFSET_ODP_LOGIN_ERROR, WM_APP_OFFSET_ODP_LOGIN_SUCCESS,
            };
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

    fn handle_smb_connect(window: HWND, state: &mut WindowState) {
        let h_font = state.ui.theme_state.h_font.unwrap_or_default();
        let Some(result) = SmbConnectDialog::show(window, h_font, None, None) else {
            use crate::presentation::windows::window_state::LayoutController;
            LayoutController::restore_active_pane_focus(state);
            return;
        };

        match SmbConnectionManager::connect(
            &result.server,
            &result.share,
            result.credential.as_ref(),
        ) {
            Ok(()) => {
                let unc = format!(r"\\{}\{}", result.server, result.share);
                log::info!("SMB connected: {}", unc);
                if let Err(e) = SmbConnectionService::add(&result) {
                    log::error!("Failed to persist SMB connection: {}", e);
                }
                // 接続した UNC パスへナビゲートする
                let vpath = crate::domain::virtual_path::VirtualPath::from_string(&unc);
                let active_idx = state.ui.pane_manager.active_pane_index;
                // 描画・アドレスバー・履歴登録は handle_list_dir_complete に集約。
                PaneController::navigate_to_path(state, window, active_idx, vpath, None);
            }
            Err(crate::domain::error::AppError::SmbAuthError { .. }) => {
                DialogHelper::show_error_message(
                    window,
                    &crate::fl!("error-smb-auth-title"),
                    &crate::fl!(
                        "smb-connect-dialog-error-connect-failed",
                        message = crate::fl!(
                            "error-smb-auth",
                            server = format!(r"\\{}\{}", result.server, result.share)
                        )
                    ),
                );
                // 認証エラー時はダイアログを再度表示して再入力を促す
                Self::handle_smb_connect(window, state);
            }
            Err(e) => {
                DialogHelper::show_error_message(
                    window,
                    &crate::fl!("smb-connect-dialog-title"),
                    &crate::fl!(
                        "smb-connect-dialog-error-connect-failed",
                        message = e.to_string()
                    ),
                );
            }
        }
    }

    fn handle_smb_connections(window: HWND, state: &mut WindowState) {
        let h_font = state.ui.theme_state.h_font.unwrap_or_default();
        SmbConnectionsDialog::show(window, h_font);
        use crate::presentation::windows::window_state::LayoutController;
        LayoutController::restore_active_pane_focus(state);
    }

    fn handle_odp_logout(window: HWND, state: &mut WindowState) {
        if let Some(ref auth) = state.services.onedrive_personal_auth_service {
            if let Err(e) = auth.logout() {
                log::error!("OneDrive Personal logout failed: {}", e);
            }

            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::KillTimer(
                    Some(window),
                    crate::presentation::constants::timer::ONEDRIVE_PERSONAL_TOKEN_REFRESH_TIMER_ID,
                )
            };
            log::info!("OneDrive Personal token refresh timer stopped on logout");

            if let Some(sb) = &state.ui.ui_components.status_bar {
                sb.set_part_text(3, "");
            }

            state.services.cloud_fs.set_onedrive_personal(None);

            PaneController::update_status_bar(state);
        }
    }

    fn handle_gd_login(window: HWND, state: &mut WindowState) {
        if let Some(auth) = state.services.google_drive_auth_service.clone() {
            if auth.is_authenticated().unwrap_or_else(|e| {
                log::error!("is_authenticated failed: {e}");
                false
            }) {
                log::info!("Google Drive is already logged in, skipping login flow.");
                return;
            }

            // Bring-your-own credentials: client_id / client_secret 未登録ならログインを始めず案内する
            if !auth.credentials_ready() {
                DialogHelper::show_error_message(
                    window,
                    &crate::fl!("cloud-google-drive-credentials-title"),
                    &crate::fl!("error-credentials-not-configured", service = "Google Drive"),
                );
                return;
            }

            use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
            use crate::presentation::constants::msg::{
                WM_APP_OFFSET_GD_LOGIN_ERROR, WM_APP_OFFSET_GD_LOGIN_SUCCESS,
            };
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

    fn handle_cloud_manage(window: HWND, state: &mut WindowState) {
        let h_font = state.ui.theme_state.h_font.unwrap_or_default();
        let changed =
            CloudConnectionsDialog::show(window, h_font, &state.services.registered_folder_manager);
        if changed {
            LayoutController::save_config(state, None);
            TreeController::refresh_cloud_roots(state);
        }
        LayoutController::restore_active_pane_focus(state);
    }

    fn handle_dropbox_login(window: HWND, state: &mut WindowState) {
        if let Some(auth) = state.services.dropbox_auth_service.clone() {
            if auth.is_authenticated().unwrap_or_else(|e| {
                log::error!("is_authenticated failed: {e}");
                false
            }) {
                log::info!("Dropbox is already logged in, skipping login flow.");
                return;
            }

            use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
            use crate::presentation::constants::msg::{
                WM_APP_OFFSET_DROPBOX_LOGIN_ERROR, WM_APP_OFFSET_DROPBOX_LOGIN_SUCCESS,
            };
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
    }

    fn handle_dropbox_logout(window: HWND, state: &mut WindowState) {
        if let Some(ref auth) = state.services.dropbox_auth_service {
            if let Err(e) = auth.logout() {
                log::error!("Dropbox logout failed: {}", e);
            }

            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::KillTimer(
                    Some(window),
                    crate::presentation::constants::timer::DROPBOX_TOKEN_REFRESH_TIMER_ID,
                )
            };
            log::info!("Dropbox token refresh timer stopped on logout");

            state.services.cloud_fs.set_dropbox(None);

            PaneController::update_status_bar(state);
        }
    }

    fn handle_gd_logout(window: HWND, state: &mut WindowState) {
        if let Some(ref auth) = state.services.google_drive_auth_service {
            if let Err(e) = auth.logout() {
                log::error!("Google Drive logout failed: {}", e);
            }

            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::KillTimer(
                    Some(window),
                    crate::presentation::constants::timer::GOOGLE_DRIVE_TOKEN_REFRESH_TIMER_ID,
                )
            };
            log::info!("Google Drive token refresh timer stopped on logout");

            if let Some(sb) = &state.ui.ui_components.status_bar {
                sb.set_part_text(3, "");
            }

            state.services.cloud_fs.set_google_drive(None);

            PaneController::update_status_bar(state);
        }
    }

    fn handle_box_login(window: HWND, state: &mut WindowState) {
        if let Some(auth) = state.services.box_auth_service.clone() {
            if auth.is_authenticated().unwrap_or_else(|e| {
                log::error!("is_authenticated failed: {e}");
                false
            }) {
                log::info!("Box is already logged in, skipping login flow.");
                return;
            }

            // Bring-your-own credentials: client_id / client_secret 未登録ならログインを始めず案内する
            if !auth.credentials_ready() {
                DialogHelper::show_error_message(
                    window,
                    &crate::fl!("cloud-box-credentials-title"),
                    &crate::fl!("error-credentials-not-configured", service = "Box"),
                );
                return;
            }

            use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
            use crate::presentation::constants::msg::{
                WM_APP_OFFSET_BOX_LOGIN_ERROR, WM_APP_OFFSET_BOX_LOGIN_SUCCESS,
            };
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
    }

    fn handle_box_logout(window: HWND, state: &mut WindowState) {
        if let Some(ref auth) = state.services.box_auth_service {
            if let Err(e) = auth.logout() {
                log::error!("Box logout failed: {}", e);
            }

            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::KillTimer(
                    Some(window),
                    crate::presentation::constants::timer::BOX_TOKEN_REFRESH_TIMER_ID,
                )
            };
            log::info!("Box token refresh timer stopped on logout");

            state.services.cloud_fs.set_box_storage(None);

            PaneController::update_status_bar(state);
        }
    }
}
