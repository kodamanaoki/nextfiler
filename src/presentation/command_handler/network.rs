use crate::domain::auth::AuthToken;
use crate::domain::error::AppError;
use crate::presentation::components::menu;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, LRESULT};

pub struct NetworkHandler;

impl NetworkHandler {
    pub fn handle(window: HWND, state: &mut WindowState, id: u32) -> Option<LRESULT> {
        let id_val = id as usize;

        if id_val == menu::IDM_NET_SP_LOGIN {
            Self::handle_sp_login(window, state);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_NET_SP_LOGOUT {
            Self::handle_sp_logout(window, state);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_NET_ODB_LOGIN {
            Self::handle_odb_login(window, state);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_NET_ODB_LOGOUT {
            Self::handle_odb_logout(window, state);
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

    fn handle_sp_login(window: HWND, state: &mut WindowState) {
        if let Some(auth) = state.services.auth_service.clone() {
            // Already authenticated check
            if auth.is_authenticated() {
                log::info!("SharePoint is already logged in, skipping login flow.");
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
                        *auth_thread_handle_clone.lock().unwrap() = Some(t);
                    },
                );

                if success {
                    let mut locked = auth_thread_handle.lock().unwrap();
                    if let Some(t) = locked.take() {
                        // ダイアログが正常に閉じられた（または自動で閉じられた）場合
                        match t.join().unwrap() {
                            Ok(token) => {
                                log::info!("SharePoint login success: {:?}", token.user_email);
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
                                log::error!("SharePoint login failed: {}", e);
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
                    log::info!("SharePoint login cancelled or timed out");
                }
            });
        }
    }

    fn handle_sp_logout(_window: HWND, state: &mut WindowState) {
        if let Some(ref auth) = state.services.auth_service {
            if let Err(e) = auth.logout() {
                log::error!("SharePoint logout failed: {}", e);
            }

            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::KillTimer(
                    Some(_window),
                    crate::presentation::constants::timer::TOKEN_REFRESH_TIMER_ID,
                )
            };
            log::info!("Token refresh timer stopped on logout");

            if let Some(sb) = &state.ui.ui_components.status_bar {
                sb.set_part_text(1, "");
            }

            state.services.sharepoint_fs = None;
        }
    }

    fn handle_odb_login(window: HWND, state: &mut WindowState) {
        if let Some(auth) = state.services.onedrive_business_auth_service.clone() {
            if auth.is_authenticated() {
                log::info!("OneDrive for Business is already logged in, skipping login flow.");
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
                        *auth_thread_handle_clone.lock().unwrap() = Some(t);
                    },
                );

                if success {
                    let mut locked = auth_thread_handle.lock().unwrap();
                    if let Some(t) = locked.take() {
                        match t.join().unwrap() {
                            Ok(token) => {
                                log::info!(
                                    "OneDrive for Business login success: {:?}",
                                    token.user_email
                                );
                                use crate::presentation::constants::msg::WM_APP_OFFSET_ODB_LOGIN_SUCCESS;
                                use windows::Win32::Foundation::{LPARAM, WPARAM};
                                use windows::Win32::UI::WindowsAndMessaging::{
                                    PostMessageW, WM_APP,
                                };
                                unsafe {
                                    let _ = PostMessageW(
                                        Some(HWND(hwnd_raw as _)),
                                        WM_APP + WM_APP_OFFSET_ODB_LOGIN_SUCCESS,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
                                }
                            }
                            Err(e) => {
                                log::error!("OneDrive for Business login failed: {}", e);
                                use crate::presentation::constants::msg::WM_APP_OFFSET_ODB_LOGIN_ERROR;
                                use windows::Win32::Foundation::{LPARAM, WPARAM};
                                use windows::Win32::UI::WindowsAndMessaging::{
                                    PostMessageW, WM_APP,
                                };
                                unsafe {
                                    let _ = PostMessageW(
                                        Some(HWND(hwnd_raw as _)),
                                        WM_APP + WM_APP_OFFSET_ODB_LOGIN_ERROR,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
                                }
                            }
                        }
                    }
                } else {
                    log::info!("OneDrive for Business login cancelled or timed out");
                }
            });
        }
    }

    fn handle_odb_logout(window: HWND, state: &mut WindowState) {
        if let Some(ref auth) = state.services.onedrive_business_auth_service {
            if let Err(e) = auth.logout() {
                log::error!("OneDrive for Business logout failed: {}", e);
            }

            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::KillTimer(
                    Some(window),
                    crate::presentation::constants::timer::ONEDRIVE_BUSINESS_TOKEN_REFRESH_TIMER_ID,
                )
            };
            log::info!("OneDrive for Business token refresh timer stopped on logout");

            if let Some(sb) = &state.ui.ui_components.status_bar {
                sb.set_part_text(1, "");
            }

            state.services.onedrive_business_fs = None;
        }
    }

    fn handle_odp_login(window: HWND, state: &mut WindowState) {
        if let Some(auth) = state.services.onedrive_personal_auth_service.clone() {
            if auth.is_authenticated() {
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
                        *auth_thread_handle_clone.lock().unwrap() = Some(t);
                    },
                );

                if success {
                    let mut locked = auth_thread_handle.lock().unwrap();
                    if let Some(t) = locked.take() {
                        match t.join().unwrap() {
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
                }
            });
        }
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
                sb.set_part_text(1, "");
            }

            state.services.onedrive_personal_fs = None;
        }
    }
}
