use crate::application::smb_connection_service::SmbConnectionService;
use crate::domain::auth::ServiceType;
use crate::infrastructure::smb_filesystem::SmbConnectionManager;
use crate::presentation::components::menu;
use crate::presentation::dialogs::cloud_connections_dialog::CloudConnectionsDialog;
use crate::presentation::dialogs::connect_flow::{
    self, ConnectFlow, ConnectOutcome, ConnectionHolders,
};
use crate::presentation::dialogs::connections_dialog::ConnectionsDialog;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::smb_connect_dialog::SmbConnectDialog;
use crate::presentation::dialogs::smb_connections_dialog::SmbConnectionsDialog;
use crate::presentation::windows::window_state::tree_controller::TreeController;
use crate::presentation::windows::window_state::{LayoutController, WindowState};
use crate::presentation::windows::window_state::{NavigationController, StatusUiController};
use windows::Win32::Foundation::{HWND, LRESULT};

pub struct NetworkHandler;

dispatch_commands! {
    /// ネットワーク接続（SMB / SFTP / FTP / WebDAV）とクラウド認証。
    ///
    /// ログイン / ログアウトは同じメニュー位置を認証状態で差し替えるため（`lifecycle.rs` の
    /// `WM_INITMENUPOPUP`）、両方の id を持つ。
    NetworkHandler(window, state, id_val);

    menu::IDM_NET_SMB_CONNECT => { Self::handle_smb_connect(window, state); }
    menu::IDM_NET_SMB_CONNECTIONS => { Self::handle_smb_connections(window, state); }
    menu::IDM_NET_SFTP_CONNECT => {
        Self::handle_sftp_connect(window, state, None, None, None);
    }
    menu::IDM_NET_FTP_CONNECT => {
        Self::handle_ftp_connect(window, state, None, None, None, None);
    }
    menu::IDM_NET_WEBDAV_CONNECT => {
        Self::handle_webdav_connect(window, state, None, None, None, None, None);
    }
    menu::IDM_NET_S3_CONNECT => {
        Self::handle_s3_connect(window, state, None, None, None, None, None);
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

    menu::IDM_CLOUD_MANAGE => { Self::handle_cloud_manage(window, state); }
    menu::IDM_NET_CONNECTIONS => { Self::handle_connections_manage(window, state); }
}

impl NetworkHandler {
    fn handle_m365_login(window: HWND, state: &mut WindowState) {
        if let Some(auth) = state.services.auth_services.get(ServiceType::SharePoint) {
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

            AuthenticationOrchestrator::run_login(
                window.0 as isize,
                state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                auth,
                "Microsoft 365",
                ServiceType::SharePoint,
            );
        }
    }

    fn handle_m365_logout(_window: HWND, state: &mut WindowState) {
        if let Some(auth) = state.services.auth_services.get(ServiceType::SharePoint) {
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

            state.services.cloud_fs.set_sharepoint(None);
            state.services.cloud_fs.set_onedrive_business(None);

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
                let active_idx = state.ui.pane_manager.active_pane_index();
                // 描画・アドレスバー・履歴登録は handle_list_dir_complete に集約。
                NavigationController::navigate_to_path(state, window, active_idx, vpath, None);
            }
            // SMB 接続失敗は AppError を「接続に失敗しました: {…}」という操作固有メッセージで包み、
            // 認証失敗時は入力ダイアログを再表示して再入力を促す特殊フロー。汎用の ErrorPresenter::notify
            // では操作文脈と再入力導線を表現できないため、意図的に notify を経由しない例外とする（#696）。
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

    /// SFTP 接続フロー（[`ConnectFlow::connect_sftp`]）を実行し、成功したら接続先へ移動する。
    ///
    /// `initial_*` はアドレスバーで `sftp://user@host:port` を開こうとして未接続だった場合の
    /// フォールバック起動でダイアログの初期値に使う（メニュー起動時は `None`）。
    pub(crate) fn handle_sftp_connect(
        window: HWND,
        state: &mut WindowState,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_user: Option<&str>,
    ) {
        let h_font = state.ui.theme_state.h_font.unwrap_or_default();
        let connections = state.services.sftp_connections.clone();
        let outcome = ConnectFlow::connect_sftp(
            window,
            h_font,
            &connections,
            initial_host,
            initial_port,
            initial_user,
        );
        Self::navigate_after_connect(window, state, outcome);
    }

    /// 接続フローの結果を受けて、成功なら接続先へ移動し、取り消し・失敗ならフォーカスを戻す。
    fn navigate_after_connect(
        window: HWND,
        state: &mut WindowState,
        outcome: Option<ConnectOutcome>,
    ) {
        let Some(outcome) = outcome else {
            // 取り消し（またはフロー内でエラー提示済み）。エラー表示は ConnectFlow が担う。
            LayoutController::restore_active_pane_focus(state);
            return;
        };
        let active_idx = state.ui.pane_manager.active_pane_index();
        // 描画・アドレスバー・履歴登録は handle_list_dir_complete に集約。
        NavigationController::navigate_to_path(state, window, active_idx, outcome.vpath, None);
    }

    /// FTP / FTPS 接続フロー（[`ConnectFlow::connect_ftp`]）を実行し、成功したら接続先へ移動する。
    ///
    /// `initial_*` はアドレスバーで `ftp://` / `ftps://` を開こうとして未接続だった場合の
    /// フォールバック起動でダイアログの初期値に使う（メニュー起動時は `None`）。
    pub(crate) fn handle_ftp_connect(
        window: HWND,
        state: &mut WindowState,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_user: Option<&str>,
        initial_secure: Option<bool>,
    ) {
        let h_font = state.ui.theme_state.h_font.unwrap_or_default();
        let connections = state.services.ftp_connections.clone();
        let outcome = ConnectFlow::connect_ftp(
            window,
            h_font,
            &connections,
            initial_host,
            initial_port,
            initial_user,
            initial_secure,
        );
        Self::navigate_after_connect(window, state, outcome);
    }

    /// WebDAV 接続フロー（[`ConnectFlow::connect_webdav`]）を実行し、成功したら接続先へ移動する。
    ///
    /// `initial_*` はアドレスバーで `webdav://` / `davs://` を開こうとして未接続だった場合の
    /// フォールバック起動でダイアログの初期値に使う（メニュー起動時は `None`）。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn handle_webdav_connect(
        window: HWND,
        state: &mut WindowState,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_path: Option<&str>,
        initial_user: Option<&str>,
        initial_secure: Option<bool>,
    ) {
        let h_font = state.ui.theme_state.h_font.unwrap_or_default();
        let connections = state.services.webdav_connections.clone();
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
        Self::navigate_after_connect(window, state, outcome);
    }

    /// S3 / S3 互換ストレージ接続フロー（[`ConnectFlow::connect_s3`]）を実行し、成功したら
    /// 接続先へ移動する（#407）。
    ///
    /// `initial_*` はアドレスバーで `s3://` / `s3http://` を開こうとして未接続だった場合の
    /// フォールバック起動でダイアログの初期値に使う（メニュー起動時は `None`）。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn handle_s3_connect(
        window: HWND,
        state: &mut WindowState,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_path: Option<&str>,
        initial_access_key_id: Option<&str>,
        initial_secure: Option<bool>,
    ) {
        let h_font = state.ui.theme_state.h_font.unwrap_or_default();
        let connections = state.services.s3_connections.clone();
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
        Self::navigate_after_connect(window, state, outcome);
    }

    /// 接続管理ダイアログ（#1329）を開き、削除された接続を開いているペインを退避させたうえで、
    /// 新規接続した場合はその接続先へ移動する。
    fn handle_connections_manage(window: HWND, state: &mut WindowState) {
        let h_font = state.ui.theme_state.h_font.unwrap_or_default();
        let holders = ConnectionHolders {
            sftp: state.services.sftp_connections.clone(),
            ftp: state.services.ftp_connections.clone(),
            webdav: state.services.webdav_connections.clone(),
            s3: state.services.s3_connections.clone(),
        };
        let result = ConnectionsDialog::show(window, h_font, holders);
        Self::leave_invalidated_panes(window, state, &result.invalidated);
        Self::navigate_after_connect(window, state, result.outcome);
    }

    /// 切断・削除で手放した接続を開いているペインをホームへ退避させる（#1329）。
    ///
    /// ホルダーのキャッシュから外しても、**ペインが既に掴んでいる `Arc<dyn FileSystem>` までは
    /// 無効化できない**。SFTP / FTPS は削除で信頼記録が消えたぶん次の再接続で弾かれるが、
    /// 平文 FTP・WebDAV・S3 はメモリ上の資格情報でそのまま操作を続けられてしまう。「手放した
    /// 接続の上に居座らせない」ためにその場から離す。
    ///
    /// # 届く範囲（未解決の穴）
    ///
    /// 対象は各ペインの**アクティブなタブだけ**。背面タブは自分の [`Navigator`] が旧 FS を
    /// 保持したままで、切り替え時の `prepare_refresh` はそれをそのまま要求に載せる（＝再解決
    /// されない）。実行中のジョブも同様に旧 FS を握り続ける。全 consumer へ届かせるには
    /// FS 側に retired 状態を持たせるか `Navigator` を再解決させる必要があり、これは
    /// クラウドのログアウト（`cloud_fs` を `None` にしてもペインは旧 `Arc` を使い続ける）と
    /// 同じ構造の穴なので、別 Issue として切り出す。
    ///
    /// [`Navigator`]: crate::application::navigator::Navigator
    fn leave_invalidated_panes(
        window: HWND,
        state: &mut WindowState,
        invalidated: &[crate::domain::connection_profile::ConnectionProfile],
    ) {
        if invalidated.is_empty() {
            return;
        }
        let targets: Vec<usize> = (0..state.ui.pane_manager.panes.len())
            .filter(|&index| {
                let current = state.ui.pane_manager.panes[index]
                    .active_tab()
                    .navigator
                    .get_current_path();
                connect_flow::endpoint_profile_of(current)
                    .is_some_and(|open| invalidated.iter().any(|gone| gone.same_endpoint(&open)))
            })
            .collect();

        for index in targets {
            let home = crate::domain::virtual_path::VirtualPath::from_string(
                crate::infrastructure::home_root_filesystem::HOME_ROOT_PATH,
            );
            log::info!("connection released while pane {index} was open on it; going home");
            NavigationController::navigate_to_path(state, window, index, home, None);
        }
    }

    fn handle_smb_connections(window: HWND, state: &mut WindowState) {
        let h_font = state.ui.theme_state.h_font.unwrap_or_default();
        SmbConnectionsDialog::show(window, h_font);
        use crate::presentation::windows::window_state::LayoutController;
        LayoutController::restore_active_pane_focus(state);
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

            // Bring-your-own credentials: client_id / client_secret 未登録ならログインを始めず案内する。
            // 通知は AppError::CredentialsNotConfigured を唯一の写像源として ErrorPresenter::notify へ寄せる（#696）。
            if !auth.credentials_ready() {
                let err = crate::domain::error::AppError::CredentialsNotConfigured(
                    "Google Drive".to_string(),
                );
                crate::presentation::error_notification::ErrorPresenter::notify(
                    state.services.dialog_service.as_ref(),
                    state.ui.toast_manager.as_mut(),
                    Some(window),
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
        if let Some(auth) = state.services.auth_services.get(ServiceType::Dropbox) {
            if auth.is_authenticated().unwrap_or_else(|e| {
                log::error!("is_authenticated failed: {e}");
                false
            }) {
                log::info!("Dropbox is already logged in, skipping login flow.");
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

            // Bring-your-own credentials: client_id / client_secret 未登録ならログインを始めず案内する。
            // 通知は AppError::CredentialsNotConfigured を唯一の写像源として ErrorPresenter::notify へ寄せる（#696）。
            if !auth.credentials_ready() {
                let err =
                    crate::domain::error::AppError::CredentialsNotConfigured("Box".to_string());
                crate::presentation::error_notification::ErrorPresenter::notify(
                    state.services.dialog_service.as_ref(),
                    state.ui.toast_manager.as_mut(),
                    Some(window),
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

            StatusUiController::update_status_bar(state);
        }
    }
}
