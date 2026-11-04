use crate::application::auth_service::AuthService;
use crate::domain::auth::{AuthToken, ServiceType};
use crate::domain::error::{AppError, ErrorDetail};
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use std::sync::Arc;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;

pub struct AuthenticationOrchestrator;

impl AuthenticationOrchestrator {
    /// Shows the sign-in confirmation and, if accepted, sets the mark and starts authentication
    /// (#1957).
    ///
    /// The delivery destination of [`ModalDialogKind::CloudLoginConfirm`]. The same copy that was
    /// scattered over the 4 routes of tree expansion, address bar, history and command (check
    /// that the user is not authenticated → ask → set the mark → [`run_login`](Self::run_login))
    /// has been gathered here from **the asking onward**.
    ///
    /// The borrow has 3 segments (the same form as `popup_host`):
    ///
    /// 1. **Before opening** — nothing is taken. The wording and the mark are already fixed at the
    ///    time of posting.
    /// 2. **During the modal loop** — zero borrows. `MessageBoxW` also delivers the `AppMessage`
    ///    already posted to the `wnd_proc` of the same thread from inside the OS, so holding a
    ///    borrow here would overlap.
    /// 3. **After closing** — re-acquire with [`popup_host::state_of`] and proceed with the mark
    ///    and authentication.
    ///
    /// **Do not look up the `AuthService` before posting.** `AppMessage`s are delivered during the
    /// modal loop as well, so it can be replaced by the time the dialog closes (the same reason
    /// `ModalDialogKind::SharepointSite` does not carry a `NodeHandle`).
    ///
    /// [`ModalDialogKind::CloudLoginConfirm`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::CloudLoginConfirm
    /// [`popup_host::state_of`]: crate::presentation::windows::window_state::popup_host::state_of
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread.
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
        // Segment 2.
        if !DialogHelper::show_login_confirm(window, &label) {
            return;
        }
        // Segment 3.
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        // Set the mark only after it is settled that authentication can be started (if only the
        // reservation were left although it cannot be started, the next sign-in by another route
        // would cause a navigation the user has no memory of).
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

    /// **Posts** the sign-in confirmation (#1957).
    ///
    /// The gatekeeper — whether the user is unauthenticated, and whether this is a case to ask at
    /// all — is **left to the caller**. If even the decision were moved to the delivery
    /// destination, "what was checked before asking" would be scattered per route (the same
    /// practice as `confirm_duplicate` of #1942). This only carries what has been decided to ask.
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

    /// Runs the authentication flow (dialog display, thread management, result notification).
    ///
    /// - `service`: the target service kind. On success it sends [`AppMessage::LoginSuccess`] to
    ///   the parent window, and on failure [`AppMessage::LoginError`] wrapping the actual
    ///   [`AppError`] (#687). It is also passed to the wording of the wait dialog (title,
    ///   description) (#1515).
    ///
    /// On cancel / timeout it always sends [`AppMessage::AuthDialogClosed`].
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
                        Err(AppError::InternalError(ErrorDetail::with_diagnostic(
                            "error-detail-unexpected-state",
                            "auth thread panicked",
                        )))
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
