use crate::application::smb_connection_service::{SmbConnectionService, is_smb_auth_failure};
use crate::domain::auth::ServiceType;
use crate::infrastructure::smb_filesystem::SmbConnectionManager;
use crate::presentation::components::menu;
use crate::presentation::dialogs::cloud_connections_dialog::CloudConnectionsDialog;
use crate::presentation::dialogs::connect_flow::{ConnectFlow, ConnectOutcome, ConnectionHolders};
use crate::presentation::dialogs::connections_dialog::ConnectionsDialog;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::smb_connect_dialog::{SmbConnectDialog, SmbConnectInitial};
use crate::presentation::dialogs::smb_connections_dialog::SmbConnectionsDialog;
use crate::presentation::error_notification::ErrorPresenter;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use crate::presentation::windows::window_state::{FsInvalidation, FsInvalidationController};
use crate::presentation::windows::window_state::{LayoutController, WindowState};
use crate::presentation::windows::window_state::{NavigationController, StatusUiController};
use windows::Win32::Foundation::{HWND, LRESULT};

pub struct NetworkHandler;

dispatch_commands! {
    /// Network connections (SMB / SFTP / FTP / WebDAV) and cloud authentication.
    ///
    /// Sign in / sign out swap the same menu position according to the authentication state
    /// (`WM_INITMENUPOPUP` in `lifecycle.rs`), so this handler has both ids.
    NetworkHandler(window, state, id_val);

    // Every connection dialog is opened after posting (#1940). This arm is holding
    // `&mut WindowState`, and `run_modal_loop` would overlap that borrow.
    menu::IDM_NET_SMB_CONNECT => {
        Self::post_modal(window, ModalDialogKind::SmbConnect {
            initial: SmbConnectInitial::default(),
            navigate_to: None,
        });
    }
    menu::IDM_NET_SMB_CONNECTIONS => { Self::post_modal(window, ModalDialogKind::SmbConnections); }
    menu::IDM_NET_SFTP_CONNECT => {
        Self::post_modal(window, ModalDialogKind::SftpConnect {
            host: None,
            port: None,
            user: None,
        });
    }
    menu::IDM_NET_FTP_CONNECT => {
        Self::post_modal(window, ModalDialogKind::FtpConnect {
            host: None,
            port: None,
            user: None,
            secure: None,
        });
    }
    menu::IDM_NET_WEBDAV_CONNECT => {
        Self::post_modal(window, ModalDialogKind::WebDavConnect {
            host: None,
            port: None,
            path: None,
            user: None,
            secure: None,
        });
    }
    menu::IDM_NET_S3_CONNECT => {
        Self::post_modal(window, ModalDialogKind::S3Connect {
            host: None,
            port: None,
            path: None,
            access_key_id: None,
            secure: None,
        });
    }

    menu::IDM_NET_SEAFILE_CONNECT => {
        Self::post_modal(window, ModalDialogKind::SeafileConnect {
            host: None,
            port: None,
            user: None,
            secure: None,
        });
    }

    menu::IDM_NET_MEGA_CONNECT => {
        Self::post_modal(window, ModalDialogKind::MegaConnect { user: None });
    }

    menu::IDM_NET_M365_LOGIN => { Self::handle_m365_login(window, state); }
    menu::IDM_NET_M365_LOGOUT => { Self::handle_m365_logout(window, state); }
    menu::IDM_NET_ODP_LOGIN => { Self::handle_odp_login(window, state); }
    menu::IDM_NET_ODP_LOGOUT => { Self::handle_odp_logout(window, state); }
    menu::IDM_NET_GD_LOGIN => { Self::handle_gd_login(window, state); }
    menu::IDM_NET_GD_LOGOUT => { Self::handle_gd_logout(window, state); }
    menu::IDM_NET_DROPBOX_LOGIN => { Self::handle_dropbox_login(window, state); }
    menu::IDM_NET_DROPBOX_LOGOUT => { Self::handle_dropbox_logout(window, state); }
    menu::IDM_NET_BOX_LOGIN => { Self::handle_box_login(window, state); }
    menu::IDM_NET_BOX_LOGOUT => { Self::handle_box_logout(window, state); }
    menu::IDM_NET_PCLOUD_LOGIN => { Self::handle_pcloud_login(window, state); }
    menu::IDM_NET_PCLOUD_LOGOUT => { Self::handle_pcloud_logout(window, state); }

    menu::IDM_CLOUD_MANAGE => { Self::post_modal(window, ModalDialogKind::CloudManage); }
    menu::IDM_NET_CONNECTIONS => { Self::post_modal(window, ModalDialogKind::ConnectionsManage); }
}

impl NetworkHandler {
    fn handle_m365_login(window: HWND, state: &mut WindowState) {
        if let Some(auth) = state.services.auth_services.get(ServiceType::SharePoint) {
            if auth.is_authenticated().unwrap_or_else(|e| {
                log::error!("is_authenticated failed: {e}");
                false
            }) {
                // Even when already authenticated, create the FS if it has not been created yet
                // (for example when opening SP after the ODB sign-in)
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

            AuthenticationOrchestrator::run_login(
                window.0 as isize,
                state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                auth,
                "Microsoft 365",
                ServiceType::SharePoint,
            );
        }
    }

    /// Sign-out of Microsoft 365. It drops **both kinds, SharePoint and OneDrive for Business**
    /// (because one authentication opens both).
    fn handle_m365_logout(window: HWND, state: &mut WindowState) {
        if let Some(auth) = state.services.auth_services.get(ServiceType::SharePoint) {
            if let Err(e) = auth.logout() {
                log::error!("Microsoft 365 logout failed: {}", e);
            }

            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::KillTimer(
                    Some(window),
                    crate::presentation::constants::timer::TOKEN_REFRESH_TIMER_ID,
                )
            };
            log::info!("Token refresh timer stopped on Microsoft 365 logout");

            state.services.cloud_fs.set_sharepoint(None);
            state.services.cloud_fs.set_onedrive_business(None);
            // Setting the slot to `None` leaves the tabs holding the old `Arc`, so they are set
            // aside through **the same sweep entry as disconnecting / deleting a connection**
            // (#1593). Passing SharePoint also sweeps the OneDrive for Business part.
            FsInvalidationController::invalidate_logged_out(state, window, ServiceType::SharePoint);

            StatusUiController::update_status_bar(state);
        }
    }

    fn handle_odp_login(window: HWND, state: &mut WindowState) {
        if let Some(auth) = state
            .services
            .auth_services
            .get(ServiceType::OneDrivePersonal)
        {
            if auth.is_authenticated().unwrap_or_else(|e| {
                log::error!("is_authenticated failed: {e}");
                false
            }) {
                log::info!("OneDrive Personal is already logged in, skipping login flow.");
                return;
            }

            use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;

            AuthenticationOrchestrator::run_login(
                window.0 as isize,
                state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                auth,
                "OneDrive Personal",
                ServiceType::OneDrivePersonal,
            );
        }
    }

    /// Posts a request for a modal dialog (#1940).
    ///
    /// The arms of `dispatch_commands!` and each `handle_*` hold `&mut WindowState`, so a dialog
    /// must not be opened there. If it is posted, it opens after the processing has finished =
    /// by then no borrow is alive.
    pub(crate) fn post_modal(window: HWND, kind: ModalDialogKind) {
        post_app_message(window, AppMessage::ShowModalDialog(kind));
    }

    /// Opens the SMB connection dialog (the delivery destination of
    /// [`ModalDialogKind::SmbConnect`], #1940).
    ///
    /// The borrow has 3 segments (the same form as `popup_host`):
    /// 1. **Before opening** — take only the font, **by value**.
    /// 2. **During the modal loop** — zero borrows. The connection itself
    ///    (`SmbConnectionManager::connect`) does not need `WindowState` either, so it is put here
    ///    to avoid creating a borrow.
    /// 3. **After closing** — re-acquire and navigate to the connection destination.
    ///
    /// If `navigate_to` is `Some`, navigate to that path (the route where opening a UNC path from
    /// the address bar / the go-to dialog failed to auto-connect; it returns to the depth as
    /// typed). If `None`, navigate to the connected share itself (started from the menu). Also
    /// when the connection destination was rewritten in the dialog, navigate to the connected
    /// share itself ([`smb_connect_target`]).
    ///
    /// When the connection fails, for a failure that [`SmbConnectInitial::retry_after`] decides to
    /// reopen on (authentication kinds, a wrong share name 67 / 1244, the remnant of the previous
    /// failure 31, #2503), the dialog is reopened with the rewritten input. Anything else shows
    /// the error and ends.
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread.
    pub unsafe fn open_smb_connect(
        window: HWND,
        initial: SmbConnectInitial,
        navigate_to: Option<&str>,
    ) {
        use crate::presentation::windows::window_state::popup_host;

        // Segment 1.
        let Some(h_font) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.ui.theme_state.h_font.unwrap_or_default())
        else {
            return;
        };
        // Segment 2.
        let Some(result) = SmbConnectDialog::show(window, h_font, &initial) else {
            use crate::presentation::windows::window_state::LayoutController;
            if let Some(state) = unsafe { popup_host::state_of(window) } {
                LayoutController::restore_active_pane_focus(state);
            }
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
                // Segment 3. Navigate to the connected UNC path (or the path that was entered).
                let Some(state) = (unsafe { popup_host::state_of(window) }) else {
                    return;
                };
                let target = smb_connect_target(navigate_to, &result.server, &result.share);
                let vpath = crate::domain::virtual_path::VirtualPath::from_string(&target);
                let active_idx = state.ui.pane_manager.active_pane_index();
                // The input route (`navigate_to`) may have had an archive-internal path typed in by
                // hand, so it goes through the same promotion as Enter (#1212 / #1217). The menu
                // route is a share root, so it passes through.
                let vpath =
                    crate::presentation::keyboard::KeyboardHandler::resolve_native_archive_path(
                        state, active_idx, vpath,
                    );
                // Drawing, the address bar and history registration are consolidated in
                // handle_list_dir_complete.
                NavigationController::navigate_to_path(state, window, active_idx, vpath, None);
            }
            // An SMB connection failure wraps the AppError in the operation-specific message
            // "Failed to connect: {…}", and for a failure that input can fix, it is a special flow
            // that redisplays the input dialog and prompts for re-entry. The generic
            // ErrorPresenter::post_notify cannot express the operation context and the re-entry
            // route, so this is an exception that deliberately does not go through notify (#696).
            Err(e) => {
                // Only a sign-in failure gets a fixed body text. Access denied (5) can also mean
                // "authentication passed but there is no permission", so the cause is shown as it
                // is (#2480). Everything else also goes through `ErrorPresenter::localize`
                // (#1652). `e.to_string()` is the `Display` of `thiserror`, and it cannot be shown
                // to the user for 2 reasons: (1) the prefix is fixed in English, and (2) if the
                // detail is `ErrorDetail::Localized`, the key comes out raw.
                let message = match &e {
                    crate::domain::error::AppError::SmbAuthError { .. } => crate::fl!(
                        "error-smb-auth",
                        server = format!(r"\\{}\{}", result.server, result.share)
                    ),
                    _ => ErrorPresenter::localize(&e),
                };
                let title = if is_smb_auth_failure(&e) {
                    crate::fl!("error-smb-auth-title")
                } else {
                    crate::fl!("smb-connect-dialog-title")
                };
                DialogHelper::show_error_message(
                    window,
                    &title,
                    &crate::fl!("smb-connect-dialog-error-connect-failed", message = message),
                );
                // For a failure that input can fix (authentication kinds, a wrong share name, the
                // remnant of the previous failure, #2503), reopen the dialog with the rewritten
                // input. **Post it instead of opening it directly** — this is during delivery, and
                // opening directly would run a second modal loop inside this loop.
                if let Some(initial) = SmbConnectInitial::retry_after(&e, &result) {
                    Self::post_modal(
                        window,
                        ModalDialogKind::SmbConnect {
                            initial,
                            navigate_to: navigate_to.map(str::to_string),
                        },
                    );
                }
            }
        }
    }

    /// Runs the SFTP connection flow ([`ConnectFlow::connect_sftp`]) and, on success, navigates to
    /// the connection destination.
    ///
    /// `initial_*` are used as the dialog's initial values in the fallback launch when opening
    /// `sftp://user@host:port` in the address bar found it not connected (`None` when started from
    /// the menu).
    pub(crate) unsafe fn open_sftp_connect(
        window: HWND,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_user: Option<&str>,
    ) {
        // Segment 1.
        let Some((h_font, connections)) =
            (unsafe { Self::font_and(window, |s| s.services.sftp_connections.clone()) })
        else {
            return;
        };
        // Segment 2.
        let outcome = ConnectFlow::connect_sftp(
            window,
            h_font,
            &connections,
            initial_host,
            initial_port,
            initial_user,
        );
        // Segment 3.
        unsafe { Self::navigate_after_connect(window, outcome) };
    }

    /// The boilerplate of segment 1 — takes out the font and the values the connection flow needs,
    /// **all at once by value**.
    ///
    /// The 4 connection flows (SFTP / FTP / WebDAV / S3) have the same shape, so it is put in one
    /// place. The borrow is already closed by the time it returns (what `f` can return is only a
    /// value that does not borrow `WindowState` — the caller decides the return type first, so a
    /// borrowed thing cannot be given a type).
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread.
    unsafe fn font_and<T>(
        window: HWND,
        f: impl FnOnce(&WindowState) -> T,
    ) -> Option<(windows::Win32::Graphics::Gdi::HFONT, T)> {
        use crate::presentation::windows::window_state::popup_host;

        let state = unsafe { popup_host::state_of(window) }?;
        Some((state.ui.theme_state.h_font.unwrap_or_default(), f(state)))
    }

    /// Takes the result of the connection flow; on success navigates to the connection
    /// destination, and on cancel / failure returns the focus.
    ///
    /// **The segment after the modal has closed.** It does not take `&mut WindowState` as an
    /// argument and re-acquires it here (taking it would leave the caller holding it during the
    /// modal loop too, #1940). If the window has been destroyed, it stops at `None`.
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread.
    unsafe fn navigate_after_connect(window: HWND, outcome: Option<ConnectOutcome>) {
        use crate::presentation::windows::window_state::popup_host;

        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(outcome) = outcome else {
            // Canceled (or the error was already presented inside the flow). ConnectFlow is
            // responsible for the error display.
            LayoutController::restore_active_pane_focus(state);
            return;
        };
        // When the same endpoint that was already open is reconnected with changed registration
        // contents, the holder has retired the old instance. The tabs that have it open are
        // re-pointed to the new instance (#2877). The active tab that is about to navigate is not
        // made to re-list (the navigation would cancel it right away).
        let active_idx = state.ui.pane_manager.active_pane_index();
        FsInvalidationController::rebind_reconnected_before_navigation(
            state,
            std::slice::from_ref(&outcome.profile),
            active_idx,
        );
        // Drawing, the address bar and history registration are consolidated in
        // handle_list_dir_complete.
        NavigationController::navigate_to_path(state, window, active_idx, outcome.vpath, None);
    }

    /// Runs the FTP / FTPS connection flow ([`ConnectFlow::connect_ftp`]) and, on success,
    /// navigates to the connection destination.
    ///
    /// `initial_*` are used as the dialog's initial values in the fallback launch when opening
    /// `ftp://` / `ftps://` in the address bar found it not connected (`None` when started from
    /// the menu).
    pub(crate) unsafe fn open_ftp_connect(
        window: HWND,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_user: Option<&str>,
        initial_secure: Option<bool>,
    ) {
        let Some((h_font, connections)) =
            (unsafe { Self::font_and(window, |s| s.services.ftp_connections.clone()) })
        else {
            return;
        };
        let outcome = ConnectFlow::connect_ftp(
            window,
            h_font,
            &connections,
            initial_host,
            initial_port,
            initial_user,
            initial_secure,
        );
        unsafe { Self::navigate_after_connect(window, outcome) };
    }

    /// Runs the WebDAV connection flow ([`ConnectFlow::connect_webdav`]) and, on success,
    /// navigates to the connection destination.
    ///
    /// `initial_*` are used as the dialog's initial values in the fallback launch when opening
    /// `webdav://` / `davs://` in the address bar found it not connected (`None` when started from
    /// the menu).
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn open_webdav_connect(
        window: HWND,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_path: Option<&str>,
        initial_user: Option<&str>,
        initial_secure: Option<bool>,
    ) {
        let Some((h_font, connections)) =
            (unsafe { Self::font_and(window, |s| s.services.webdav_connections.clone()) })
        else {
            return;
        };
        let outcome = ConnectFlow::connect_webdav(
            window,
            h_font,
            &connections,
            initial_host,
            initial_port,
            initial_path,
            initial_user,
            initial_secure,
        );
        unsafe { Self::navigate_after_connect(window, outcome) };
    }

    /// Runs the S3 / S3-compatible storage connection flow ([`ConnectFlow::connect_s3`]) and, on
    /// success, navigates to the connection destination (#407).
    ///
    /// `initial_*` are used as the dialog's initial values in the fallback launch when opening
    /// `s3://` / `s3http://` in the address bar found it not connected (`None` when started from
    /// the menu).
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn open_s3_connect(
        window: HWND,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_path: Option<&str>,
        initial_access_key_id: Option<&str>,
        initial_secure: Option<bool>,
    ) {
        let Some((h_font, connections)) =
            (unsafe { Self::font_and(window, |s| s.services.s3_connections.clone()) })
        else {
            return;
        };
        let outcome = ConnectFlow::connect_s3(
            window,
            h_font,
            &connections,
            initial_host,
            initial_port,
            initial_path,
            initial_access_key_id,
            initial_secure,
        );
        unsafe { Self::navigate_after_connect(window, outcome) };
    }

    /// Runs the Seafile connection flow ([`ConnectFlow::connect_seafile`]) and, on success,
    /// navigates to the connection destination (#2537).
    ///
    /// `initial_*` are used as the dialog's initial values in the fallback launch when opening
    /// `seafile://` / `seafilehttp://` in the address bar found it not connected (`None` when
    /// started from the menu).
    pub(crate) unsafe fn open_seafile_connect(
        window: HWND,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_user: Option<&str>,
        initial_secure: Option<bool>,
    ) {
        let Some((h_font, connections)) =
            (unsafe { Self::font_and(window, |s| s.services.seafile_connections.clone()) })
        else {
            return;
        };
        let outcome = ConnectFlow::connect_seafile(
            window,
            h_font,
            &connections,
            initial_host,
            initial_port,
            initial_user,
            initial_secure,
        );
        unsafe { Self::navigate_after_connect(window, outcome) };
    }

    /// Runs the MEGA connection flow ([`ConnectFlow::connect_mega`]) and, on success, navigates to
    /// the connection destination (#2536).
    ///
    /// `initial_user` is used as the dialog's initial value in the fallback launch when opening
    /// `mega://` in the address bar found it not connected (`None` when started from the menu).
    pub(crate) unsafe fn open_mega_connect(window: HWND, initial_user: Option<&str>) {
        let Some((h_font, connections)) =
            (unsafe { Self::font_and(window, |s| s.services.mega_connections.clone()) })
        else {
            return;
        };
        let outcome = ConnectFlow::connect_mega(window, h_font, &connections, initial_user);
        unsafe { Self::navigate_after_connect(window, outcome) };
    }

    /// Opens the connection management dialog (#1329), sets aside the tabs that have a released
    /// connection open, and, if a new connection was made, navigates to its destination.
    pub(crate) unsafe fn open_connections_manage(window: HWND) {
        // Segment 1.
        let Some((h_font, holders)) = (unsafe {
            Self::font_and(window, |s| ConnectionHolders {
                sftp: s.services.sftp_connections.clone(),
                ftp: s.services.ftp_connections.clone(),
                webdav: s.services.webdav_connections.clone(),
                s3: s.services.s3_connections.clone(),
                seafile: s.services.seafile_connections.clone(),
                mega: s.services.mega_connections.clone(),
            })
        }) else {
            return;
        };
        // Segment 2.
        let result = ConnectionsDialog::show(window, h_font, holders);
        // Segment 3. It borrows twice, for the sweep and for the navigation, but neither spans
        // `run_modal_loop`.
        if !result.invalidated.is_empty() || !result.reconnected.is_empty() {
            use crate::presentation::windows::window_state::popup_host;
            if let Some(state) = unsafe { popup_host::state_of(window) } {
                // The tabs of a reconnected connection are re-pointed while staying at the same
                // location (#2877). The dialog side is arranged so that these do not overlap the
                // released connections (for the same connection only the later operation remains).
                FsInvalidationController::rebind_reconnected(state, &result.reconnected);
                if !result.invalidated.is_empty() {
                    FsInvalidationController::invalidate(
                        state,
                        window,
                        &FsInvalidation::Endpoints(result.invalidated),
                    );
                }
            }
        }
        unsafe { Self::navigate_after_connect(window, result.outcome) };
    }

    /// Opens the list of SMB connections (the delivery destination of
    /// [`ModalDialogKind::SmbConnections`], #1940).
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread.
    pub(crate) unsafe fn open_smb_connections(window: HWND) {
        use crate::presentation::windows::window_state::{LayoutController, popup_host};

        // Segment 1.
        let Some((h_font, ())) = (unsafe { Self::font_and(window, |_| ()) }) else {
            return;
        };
        // Segment 2.
        SmbConnectionsDialog::show(window, h_font);
        // Segment 3.
        if let Some(state) = unsafe { popup_host::state_of(window) } {
            LayoutController::restore_active_pane_focus(state);
        }
    }

    fn handle_odp_logout(window: HWND, state: &mut WindowState) {
        if let Some(auth) = state
            .services
            .auth_services
            .get(ServiceType::OneDrivePersonal)
        {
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

            state.services.cloud_fs.set_onedrive_personal(None);
            FsInvalidationController::invalidate_logged_out(
                state,
                window,
                ServiceType::OneDrivePersonal,
            );

            StatusUiController::update_status_bar(state);
        }
    }

    fn handle_gd_login(window: HWND, state: &mut WindowState) {
        if let Some(auth) = state.services.auth_services.get(ServiceType::GoogleDrive) {
            if auth.is_authenticated().unwrap_or_else(|e| {
                log::error!("is_authenticated failed: {e}");
                false
            }) {
                log::info!("Google Drive is already logged in, skipping login flow.");
                return;
            }

            // Bring-your-own credentials: if client_id / client_secret are not registered, do not
            // start the sign-in and guide the user instead. The notification takes
            // AppError::CredentialsNotConfigured as the single source of the mapping and hands it
            // to ErrorPresenter::post_notify (#696).
            if !auth.credentials_ready() {
                let err = crate::domain::error::AppError::CredentialsNotConfigured(
                    ServiceType::GoogleDrive.brand_name().to_string(),
                );
                crate::presentation::error_notification::ErrorPresenter::post_notify(
                    window,
                    &crate::fl!("cloud-google-drive-credentials-title"),
                    &err,
                );
                return;
            }

            use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;

            AuthenticationOrchestrator::run_login(
                window.0 as isize,
                state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                auth,
                "Google Drive",
                ServiceType::GoogleDrive,
            );
        }
    }

    /// Opens the management of cloud registration destinations (the delivery destination of
    /// [`ModalDialogKind::CloudManage`], #1940).
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread.
    pub(crate) unsafe fn open_cloud_manage(window: HWND) {
        use crate::presentation::windows::window_state::popup_host;

        // Segment 1. The folder manager is a copy of an `Arc`, so it does not borrow
        // `WindowState`.
        let Some((h_font, folders)) =
            (unsafe { Self::font_and(window, |s| s.services.registered_folder_manager.clone()) })
        else {
            return;
        };
        // Segment 2.
        let changed = CloudConnectionsDialog::show(window, h_font, &folders);
        // Segment 3.
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if changed {
            LayoutController::save_config(state, None);
            // Every window's tree, not only this one's (#2947): each resets its cloud roots when
            // the post arrives.
            crate::presentation::windows::window_registry::broadcast(|| {
                crate::presentation::windows::main_window::app_message::AppMessage::CloudBookmarksChanged
            });
            // A cloud connection is held as a bookmark (it also lines up in the folder bar,
            // #1431).
            crate::presentation::windows::window_state::FolderBarController::notify_changed();
        }
        LayoutController::restore_active_pane_focus(state);
    }

    fn handle_dropbox_login(window: HWND, state: &mut WindowState) {
        if let Some(auth) = state.services.auth_services.get(ServiceType::Dropbox) {
            if auth.is_authenticated().unwrap_or_else(|e| {
                log::error!("is_authenticated failed: {e}");
                false
            }) {
                log::info!("Dropbox is already logged in, skipping login flow.");
                return;
            }

            // Bring-your-own app key (#2821): if client_id is not registered, do not start the
            // sign-in and guide the user instead. The notification takes
            // AppError::CredentialsNotConfigured as the single source of the mapping and hands it
            // to ErrorPresenter::post_notify (#696).
            if !auth.credentials_ready() {
                // The dispatch of the wording (`AppError::message_key`) compares against
                // brand_name, so it is built from the same value.
                let err = crate::domain::error::AppError::CredentialsNotConfigured(
                    ServiceType::Dropbox.brand_name().to_string(),
                );
                crate::presentation::error_notification::ErrorPresenter::post_notify(
                    window,
                    &crate::fl!("cloud-dropbox-credentials-title"),
                    &err,
                );
                return;
            }

            use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;

            AuthenticationOrchestrator::run_login(
                window.0 as isize,
                state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                auth,
                "Dropbox",
                ServiceType::Dropbox,
            );
        }
    }

    fn handle_dropbox_logout(window: HWND, state: &mut WindowState) {
        if let Some(auth) = state.services.auth_services.get(ServiceType::Dropbox) {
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
            FsInvalidationController::invalidate_logged_out(state, window, ServiceType::Dropbox);

            StatusUiController::update_status_bar(state);
        }
    }

    fn handle_gd_logout(window: HWND, state: &mut WindowState) {
        if let Some(auth) = state.services.auth_services.get(ServiceType::GoogleDrive) {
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

            state.services.cloud_fs.set_google_drive(None);
            FsInvalidationController::invalidate_logged_out(
                state,
                window,
                ServiceType::GoogleDrive,
            );

            StatusUiController::update_status_bar(state);
        }
    }

    fn handle_box_login(window: HWND, state: &mut WindowState) {
        if let Some(auth) = state.services.auth_services.get(ServiceType::Box) {
            if auth.is_authenticated().unwrap_or_else(|e| {
                log::error!("is_authenticated failed: {e}");
                false
            }) {
                log::info!("Box is already logged in, skipping login flow.");
                return;
            }

            // Bring-your-own credentials: if client_id / client_secret are not registered, do not
            // start the sign-in and guide the user instead. The notification takes
            // AppError::CredentialsNotConfigured as the single source of the mapping and hands it
            // to ErrorPresenter::post_notify (#696).
            if !auth.credentials_ready() {
                let err = crate::domain::error::AppError::CredentialsNotConfigured(
                    ServiceType::Box.brand_name().to_string(),
                );
                crate::presentation::error_notification::ErrorPresenter::post_notify(
                    window,
                    &crate::fl!("cloud-box-credentials-title"),
                    &err,
                );
                return;
            }

            use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;

            AuthenticationOrchestrator::run_login(
                window.0 as isize,
                state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                auth,
                "Box",
                ServiceType::Box,
            );
        }
    }

    fn handle_box_logout(window: HWND, state: &mut WindowState) {
        if let Some(auth) = state.services.auth_services.get(ServiceType::Box) {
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
            FsInvalidationController::invalidate_logged_out(state, window, ServiceType::Box);

            StatusUiController::update_status_bar(state);
        }
    }

    /// Sign-in to pCloud. No registration of credentials is needed (an embedded public client_id
    /// and the token flow), so there is no guidance for an unconfigured state like Box, and it
    /// starts in the same form as Dropbox.
    fn handle_pcloud_login(window: HWND, state: &mut WindowState) {
        if let Some(auth) = state.services.auth_services.get(ServiceType::PCloud) {
            if auth.is_authenticated().unwrap_or_else(|e| {
                log::error!("is_authenticated failed: {e}");
                false
            }) {
                log::info!("pCloud is already logged in, skipping login flow.");
                return;
            }

            use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;

            AuthenticationOrchestrator::run_login(
                window.0 as isize,
                state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                auth,
                "pCloud",
                ServiceType::PCloud,
            );
        }
    }

    fn handle_pcloud_logout(window: HWND, state: &mut WindowState) {
        if let Some(auth) = state.services.auth_services.get(ServiceType::PCloud) {
            if let Err(e) = auth.logout() {
                log::error!("pCloud logout failed: {}", e);
            }

            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::KillTimer(
                    Some(window),
                    crate::presentation::constants::timer::PCLOUD_TOKEN_REFRESH_TIMER_ID,
                )
            };
            log::info!("pCloud token refresh timer stopped on logout");

            state.services.cloud_fs.set_pcloud(None);
            FsInvalidationController::invalidate_logged_out(state, window, ServiceType::PCloud);

            StatusUiController::update_status_bar(state);
        }
    }
}

/// The navigation destination after a connection succeeded in the SMB connection dialog.
///
/// If the share of `navigate_to` (the input of the address bar / the go-to dialog) is the same as
/// the `server` / `share` just connected, it is that path (at the depth as typed). If the
/// connection destination was rewritten in the dialog, the original input points at a different
/// share, so it navigates to the connected share itself (`\\server\share`) (#2503). The
/// comparison is case-insensitive (the same as SMB server and share names).
fn smb_connect_target(navigate_to: Option<&str>, server: &str, share: &str) -> String {
    let unc = format!(r"\\{server}\{share}");
    let Some(path) = navigate_to else {
        return unc;
    };
    let same =
        SmbConnectionManager::parse_unc(std::path::Path::new(path)).is_some_and(|(sv, sh)| {
            sv.to_lowercase() == server.to_lowercase() && sh.to_lowercase() == share.to_lowercase()
        });
    if same { path.to_string() } else { unc }
}

#[cfg(test)]
mod tests {
    use super::smb_connect_target;

    /// smb_connect_target(): if the destination is the same as the input's share, keep the depth
    /// as typed (case-insensitive)
    #[test]
    fn smb_connect_target_keeps_input_when_share_unchanged() {
        assert_eq!(
            smb_connect_target(Some(r"\\srv\share\sub\dir"), "srv", "share"),
            r"\\srv\share\sub\dir"
        );
        assert_eq!(
            smb_connect_target(Some(r"\\SRV\Share\sub"), "srv", "SHARE"),
            r"\\SRV\Share\sub"
        );
        // `navigate_to` arrives as the input before the separators are normalized (`path_str` /
        // `target_path` in navigation.rs)
        assert_eq!(
            smb_connect_target(Some("//srv/share/sub"), "srv", "share"),
            "//srv/share/sub"
        );
    }

    /// smb_connect_target(): if the share or server name was rewritten in the dialog, go to the
    /// root of the connected share (#2503)
    #[test]
    fn smb_connect_target_goes_to_connected_share_when_edited() {
        assert_eq!(
            smb_connect_target(Some(r"\\srv\typo\sub"), "srv", "share"),
            r"\\srv\share"
        );
        assert_eq!(
            smb_connect_target(Some(r"\\old\share\sub"), "srv", "share"),
            r"\\srv\share"
        );
    }

    /// smb_connect_target(): when started from the menu (no input), go to the root of the
    /// connected share
    #[test]
    fn smb_connect_target_without_input_is_connected_share() {
        assert_eq!(smb_connect_target(None, "srv", "share"), r"\\srv\share");
    }
}
