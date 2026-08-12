use crate::application::auth_service::AuthService;
use crate::domain::auth::{AuthToken, ServiceType};
use crate::domain::error::AppError;
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use std::sync::Arc;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;

pub struct AuthenticationOrchestrator;

impl AuthenticationOrchestrator {
    /// 認証フロー（ダイアログ表示・スレッド管理・結果通知）を実行する。
    ///
    /// - `service`: 対象サービス種別。成功時は [`AppMessage::LoginSuccess`]、失敗時は実際の
    ///   [`AppError`] を内包した [`AppMessage::LoginError`] を親ウィンドウへ送る (#687)。
    ///   待機ダイアログの文言（タイトル・説明）にも渡す (#1515)。
    ///
    /// キャンセル/タイムアウト時は常に [`AppMessage::AuthDialogClosed`] を送る。
    pub fn run_login(
        hwnd_raw: isize,
        h_font_raw: isize,
        auth: Arc<AuthService>,
        log_name: &'static str,
        service: ServiceType,
    ) {
        let rt_handle = tokio::runtime::Handle::current();

        std::thread::spawn(move || {
            let _rt_guard = rt_handle.enter();
            use crate::presentation::dialogs::auth_dialog::AuthWaitDialog;

            let auth_thread_handle = std::sync::Arc::new(std::sync::Mutex::new(
                None::<std::thread::JoinHandle<Result<AuthToken, AppError>>>,
            ));
            let auth_thread_handle_clone = auth_thread_handle.clone();
            let auth_clone = auth.clone();
            let rt_handle_inner = rt_handle.clone();

            let dialog_completed = AuthWaitDialog::show(
                HWND(hwnd_raw as _),
                HFONT(h_font_raw as _),
                service,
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

            if dialog_completed {
                let mut locked = auth_thread_handle.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(t) = locked.take() {
                    match t.join().unwrap_or_else(|_| {
                        Err(AppError::InternalError("auth thread panicked".into()))
                    }) {
                        Ok(token) => {
                            log::info!("{} login success: {:?}", log_name, token.user_email);
                            post_app_message(
                                HWND(hwnd_raw as _),
                                AppMessage::LoginSuccess(service),
                            );
                        }
                        Err(e) => {
                            log::error!("{} login failed: {}", log_name, e);
                            post_app_message(
                                HWND(hwnd_raw as _),
                                AppMessage::LoginError(service, e),
                            );
                        }
                    }
                }
            } else {
                log::info!("{} login cancelled or timed out", log_name);
                post_app_message(HWND(hwnd_raw as _), AppMessage::AuthDialogClosed);
            }
        });
    }
}
