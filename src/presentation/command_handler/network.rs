use crate::application::smb_connection_service::SmbConnectionService;
use crate::domain::auth::AuthToken;
use crate::domain::error::AppError;
use crate::infrastructure::smb_filesystem::SmbConnectionManager;
use crate::presentation::components::menu;
use crate::presentation::components::specs::AddressBarOperation;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::smb_connect_dialog::SmbConnectDialog;
use crate::presentation::dialogs::smb_connections_dialog::SmbConnectionsDialog;
use crate::presentation::windows::window_state::{PaneController, WindowState};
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

        None
    }

    fn handle_m365_login(window: HWND, state: &mut WindowState) {
        if let Some(auth) = state.services.auth_service.clone() {
            // Already authenticated check
            if auth.is_authenticated().unwrap_or_else(|e| {
                log::error!("is_authenticated failed: {e}");
                false
            }) {
                // 認証済みの場合でも FS が未作成であれば作成する（ODB ログイン後に SP を開く場合など）
                if state.services.sharepoint_fs.is_none() {
                    use crate::infrastructure::sharepoint_filesystem::SharePointFileSystem;
                    use std::sync::Arc;
                    state.services.sharepoint_fs =
                        Some(Arc::new(SharePointFileSystem::new(auth.clone())));
                }
                if state.services.onedrive_business_fs.is_none() {
                    use crate::infrastructure::onedrive_filesystem::{
                        OneDriveFileSystem, OneDriveType,
                    };
                    use std::sync::Arc;
                    state.services.onedrive_business_fs = Some(Arc::new(OneDriveFileSystem::new(
                        auth.clone(),
                        OneDriveType::Business,
                    )));
                }
                log::info!("Microsoft 365 is already logged in, skipping login flow.");
                return;
            }

            // バックグラウンドスレッドでログインを実行
            let hwnd_raw = window.0 as isize;
            // フォントを取得 (ダイアログ用)
            let h_font = state.ui.theme_state.h_font.unwrap_or_default();

            let h_font_raw = h_font.0 as isize;
            let rt_handle = tokio::runtime::Handle::current();

            std::thread::spawn(move || {
                let _rt_guard = rt_handle.enter();
                use crate::presentation::dialogs::auth_dialog::AuthWaitDialog;
                use windows::Win32::Graphics::Gdi::HFONT;

                // 認証スレッドの JoinHandle を保持
                let auth_thread_handle = std::sync::Arc::new(std::sync::Mutex::new(None));
                let auth_thread_handle_clone = auth_thread_handle.clone();
                let auth_clone = auth.clone();
                let rt_handle_inner = rt_handle.clone();

                // ダイアログを表示
                let success = AuthWaitDialog::show(
                    HWND(hwnd_raw as _),
                    HFONT(h_font_raw as _),
                    move |dialog_hwnd| {
                        let d_hwnd = dialog_hwnd.0 as isize;
                        let t = std::thread::spawn(move || -> Result<AuthToken, AppError> {
                            let _rt_guard = rt_handle_inner.enter();
                            // 非同期でログインを開始
                            let res = auth_clone.start_login(Some(hwnd_raw));

                            // 完了したらダイアログに通知して閉じる
                            use crate::presentation::dialogs::auth_dialog::WM_APP_AUTHORIZATION_COMPLETE;
                            use windows::Win32::Foundation::{LPARAM, WPARAM};
                            use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
                            unsafe {
                                let _ = PostMessageW(
                                    Some(HWND(d_hwnd as _)),
                                    WM_APP_AUTHORIZATION_COMPLETE,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                            }
                            res
                        });
                        *auth_thread_handle_clone
                            .lock()
                            .unwrap_or_else(|e| e.into_inner()) = Some(t);
                    },
                );

                if success {
                    let mut locked = auth_thread_handle.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(t) = locked.take() {
                        // ダイアログが正常に閉じられた（または自動で閉じられた）場合
                        match t.join().unwrap_or_else(|_| {
                            Err(AppError::InternalError("auth thread panicked".into()))
                        }) {
                            Ok(token) => {
                                log::info!("Microsoft 365 login success: {:?}", token.user_email);
                                use crate::presentation::constants::msg::WM_APP_OFFSET_SP_LOGIN_SUCCESS;
                                use windows::Win32::Foundation::{LPARAM, WPARAM};
                                use windows::Win32::UI::WindowsAndMessaging::{
                                    PostMessageW, WM_APP,
                                };
                                unsafe {
                                    let _ = PostMessageW(
                                        Some(HWND(hwnd_raw as _)),
                                        WM_APP + WM_APP_OFFSET_SP_LOGIN_SUCCESS,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
                                }
                            }
                            Err(e) => {
                                log::error!("Microsoft 365 login failed: {}", e);
                                use crate::presentation::constants::msg::WM_APP_OFFSET_SP_LOGIN_ERROR;
                                use windows::Win32::Foundation::{LPARAM, WPARAM};
                                use windows::Win32::UI::WindowsAndMessaging::{
                                    PostMessageW, WM_APP,
                                };
                                unsafe {
                                    let _ = PostMessageW(
                                        Some(HWND(hwnd_raw as _)),
                                        WM_APP + WM_APP_OFFSET_SP_LOGIN_ERROR,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
                                }
                            }
                        }
                    }
                } else {
                    log::info!("Microsoft 365 login cancelled or timed out");
                    use crate::presentation::constants::msg::WM_APP_OFFSET_AUTH_DIALOG_CLOSED;
                    use windows::Win32::Foundation::{LPARAM, WPARAM};
                    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(hwnd_raw as _)),
                            WM_APP + WM_APP_OFFSET_AUTH_DIALOG_CLOSED,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            });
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

            state.services.sharepoint_fs = None;
            state.services.onedrive_business_fs = None;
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

            let hwnd_raw = window.0 as isize;
            let h_font = state.ui.theme_state.h_font.unwrap_or_default();
            let h_font_raw = h_font.0 as isize;
            let rt_handle = tokio::runtime::Handle::current();

            std::thread::spawn(move || {
                let _rt_guard = rt_handle.enter();
                use crate::presentation::dialogs::auth_dialog::AuthWaitDialog;
                use windows::Win32::Graphics::Gdi::HFONT;

                let auth_thread_handle = std::sync::Arc::new(std::sync::Mutex::new(None));
                let auth_thread_handle_clone = auth_thread_handle.clone();
                let auth_clone = auth.clone();
                let rt_handle_inner = rt_handle.clone();

                let success = AuthWaitDialog::show(
                    HWND(hwnd_raw as _),
                    HFONT(h_font_raw as _),
                    move |dialog_hwnd| {
                        let d_hwnd = dialog_hwnd.0 as isize;
                        let t = std::thread::spawn(move || -> Result<AuthToken, AppError> {
                            let _rt_guard = rt_handle_inner.enter();
                            let res = auth_clone.start_login(Some(hwnd_raw));

                            use crate::presentation::dialogs::auth_dialog::WM_APP_AUTHORIZATION_COMPLETE;
                            use windows::Win32::Foundation::{LPARAM, WPARAM};
                            use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
                            unsafe {
                                let _ = PostMessageW(
                                    Some(HWND(d_hwnd as _)),
                                    WM_APP_AUTHORIZATION_COMPLETE,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                            }
                            res
                        });
                        *auth_thread_handle_clone
                            .lock()
                            .unwrap_or_else(|e| e.into_inner()) = Some(t);
                    },
                );

                if success {
                    let mut locked = auth_thread_handle.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(t) = locked.take() {
                        match t.join().unwrap_or_else(|_| {
                            Err(AppError::InternalError("auth thread panicked".into()))
                        }) {
                            Ok(token) => {
                                log::info!(
                                    "OneDrive Personal login success: {:?}",
                                    token.user_email
                                );
                                use crate::presentation::constants::msg::WM_APP_OFFSET_ODP_LOGIN_SUCCESS;
                                use windows::Win32::Foundation::{LPARAM, WPARAM};
                                use windows::Win32::UI::WindowsAndMessaging::{
                                    PostMessageW, WM_APP,
                                };
                                unsafe {
                                    let _ = PostMessageW(
                                        Some(HWND(hwnd_raw as _)),
                                        WM_APP + WM_APP_OFFSET_ODP_LOGIN_SUCCESS,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
                                }
                            }
                            Err(e) => {
                                log::error!("OneDrive Personal login failed: {}", e);
                                use crate::presentation::constants::msg::WM_APP_OFFSET_ODP_LOGIN_ERROR;
                                use windows::Win32::Foundation::{LPARAM, WPARAM};
                                use windows::Win32::UI::WindowsAndMessaging::{
                                    PostMessageW, WM_APP,
                                };
                                unsafe {
                                    let _ = PostMessageW(
                                        Some(HWND(hwnd_raw as _)),
                                        WM_APP + WM_APP_OFFSET_ODP_LOGIN_ERROR,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
                                }
                            }
                        }
                    }
                } else {
                    log::info!("OneDrive Personal login cancelled or timed out");
                    use crate::presentation::constants::msg::WM_APP_OFFSET_AUTH_DIALOG_CLOSED;
                    use windows::Win32::Foundation::{LPARAM, WPARAM};
                    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(hwnd_raw as _)),
                            WM_APP + WM_APP_OFFSET_AUTH_DIALOG_CLOSED,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            });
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
                if state.ui.pane_manager.panes[active_idx]
                    .active_tab_mut()
                    .navigator
                    .set_path(vpath)
                    .is_ok()
                {
                    let normalized = state.ui.pane_manager.panes[active_idx]
                        .active_tab()
                        .navigator
                        .get_current_path()
                        .address_bar_path();
                    if let Some(ab) = &state.ui.ui_components.address_bar {
                        ab.set_path(&normalized);
                        ab.add_history(&normalized);
                    }
                    state.services.history_manager.add_history(normalized).ok();
                    let _ = PaneController::refresh_active_pane(state, None);
                }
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

            state.services.onedrive_personal_fs = None;
        }
    }
}
