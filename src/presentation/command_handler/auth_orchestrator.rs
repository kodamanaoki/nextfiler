use crate::application::auth_service::AuthService;
use crate::domain::auth::{AuthToken, ServiceType};
use crate::domain::error::AppError;
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use std::sync::Arc;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;

pub struct AuthenticationOrchestrator;

impl AuthenticationOrchestrator {
    /// ログイン確認を出し、承諾なら印を立てて認証を起こす（#1957）。
    ///
    /// [`ModalDialogKind::CloudLoginConfirm`] の配送先。ツリー展開・アドレスバー・履歴・
    /// コマンドの 4 経路に散っていた同じ写し（未認証か確かめる → 訊く → 印を立てる →
    /// [`run_login`](Self::run_login)）のうち、**訊く以降**をここへ寄せてある。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）:
    ///
    /// 1. **開く前**——何も取らない。文言も印も投函の時点で確定している。
    /// 2. **モーダル中**——借用ゼロ。`MessageBoxW` も OS の中で投函済みの `AppMessage` を
    ///    同じスレッドの `wnd_proc` へ配送するので、ここで借用を持っていると重なる。
    /// 3. **閉じた後**——[`popup_host::state_of`] で取り直して印と認証を進める。
    ///
    /// **`AuthService` は投函の前に引かない。** モーダル中も `AppMessage` は配送されるので、
    /// 閉じるまでに差し替わりうる（`ModalDialogKind::SharepointSite` が `NodeHandle` を
    /// 載せないのと同じ理由）。
    ///
    /// [`ModalDialogKind::CloudLoginConfirm`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::CloudLoginConfirm
    /// [`popup_host::state_of`]: crate::presentation::windows::window_state::popup_host::state_of
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn confirm_and_login(
        window: HWND,
        request: crate::presentation::windows::main_window::app_message::CloudLoginRequest,
    ) {
        use crate::presentation::dialogs::dialog_helper::DialogHelper;
        use crate::presentation::windows::main_window::app_message::PendingAfterLogin;
        use crate::presentation::windows::window_state::popup_host;

        let crate::presentation::windows::main_window::app_message::CloudLoginRequest {
            auth_service,
            login_service,
            label,
            log_name,
            pending,
        } = request;
        // 区間 2。
        if !DialogHelper::show_login_confirm(window, &label) {
            return;
        }
        // 区間 3。
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        // 印は認証を起こせると決まってから立てる（起こせないのに予約だけ残すと、次に別の
        // 経路でログインしたときに身に覚えのない移動が起きる）。
        let Some(auth) = state.services.auth_services.get(auth_service) else {
            return;
        };
        let font = state.ui.theme_state.h_font.unwrap_or_default().0 as isize;
        match pending {
            PendingAfterLogin::None => {}
            PendingAfterLogin::SharepointRootExpand => {
                state.ui.tree_view_state.pending_sharepoint_root_expand = true;
            }
            PendingAfterLogin::OneDrive(which) => {
                state.ui.tree_view_state.pending_onedrive_nav = Some(which);
            }
            PendingAfterLogin::CloudNav(path) => {
                state.ui.tree_view_state.pending_cloud_nav = Some(path);
            }
        }
        Self::run_login(window.0 as isize, font, auth, log_name, login_service);
    }

    /// ログイン確認を**投函**する（#1957）。
    ///
    /// 門番——未認証かどうか、そもそも訊く場面か——は**呼び出し側に残す**。判断まで配送先へ
    /// 動かすと「何を確かめてから訊いたのか」が経路ごとに散る（#1942 の `confirm_duplicate`
    /// と同じ作法）。ここは「訊くと決まったもの」を運ぶだけ。
    pub fn post_login_confirm(
        window: HWND,
        request: crate::presentation::windows::main_window::app_message::CloudLoginRequest,
    ) {
        use crate::presentation::windows::main_window::app_message::ModalDialogKind;
        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::CloudLoginConfirm(request)),
        );
    }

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
