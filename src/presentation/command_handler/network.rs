use crate::application::smb_connection_service::SmbConnectionService;
use crate::domain::auth::ServiceType;
use crate::infrastructure::smb_filesystem::SmbConnectionManager;
use crate::presentation::components::menu;
use crate::presentation::dialogs::cloud_connections_dialog::CloudConnectionsDialog;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::ftp_connect_dialog::FtpConnectDialog;
use crate::presentation::dialogs::s3_connect_dialog::S3ConnectDialog;
use crate::presentation::dialogs::sftp_connect_dialog::SftpConnectDialog;
use crate::presentation::dialogs::smb_connect_dialog::SmbConnectDialog;
use crate::presentation::dialogs::smb_connections_dialog::SmbConnectionsDialog;
use crate::presentation::dialogs::webdav_connect_dialog::WebDavConnectDialog;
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

    /// SFTP 接続フロー: 接続ダイアログ → ホスト鍵 TOFU → 資格情報永続化＋FS 生成 → ナビゲート。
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
        use crate::infrastructure::sftp_filesystem::HostKeyStatus;
        let h_font = state.ui.theme_state.h_font.unwrap_or_default();
        let Some(result) =
            SftpConnectDialog::show(window, h_font, initial_host, initial_port, initial_user)
        else {
            LayoutController::restore_active_pane_focus(state);
            return;
        };

        let connections = state.services.sftp_connections.clone();

        // ホスト鍵 TOFU: 認証前に鍵を取得し、未知／不一致なら受理を確認する。
        match connections.probe_host_key(&result.host, result.port) {
            Ok(captured) => {
                let accept = match &captured.status {
                    HostKeyStatus::Match => true,
                    HostKeyStatus::New => Self::confirm_yes_no(
                        window,
                        &crate::fl!("sftp-tofu-title"),
                        &crate::fl!(
                            "sftp-tofu-unknown-host",
                            host = result.host.clone(),
                            fingerprint = captured.fingerprint.clone()
                        ),
                    ),
                    HostKeyStatus::Mismatch { stored } => Self::confirm_yes_no(
                        window,
                        &crate::fl!("sftp-tofu-title"),
                        &crate::fl!(
                            "sftp-tofu-mismatch",
                            host = result.host.clone(),
                            stored = stored.clone(),
                            fingerprint = captured.fingerprint.clone()
                        ),
                    ),
                };
                if !accept {
                    LayoutController::restore_active_pane_focus(state);
                    return;
                }
                if !matches!(captured.status, HostKeyStatus::Match)
                    && let Err(e) =
                        connections.trust_host_key(&result.host, result.port, &captured.fingerprint)
                {
                    log::error!("Failed to record SFTP host key: {}", e);
                }
            }
            Err(e) => {
                DialogHelper::show_error_message(
                    window,
                    &crate::fl!("sftp-connect-error-title"),
                    &crate::fl!("sftp-connect-error-failed", message = e.to_string()),
                );
                LayoutController::restore_active_pane_focus(state);
                return;
            }
        }

        // 資格情報を事前検証する（実際に接続・認証まで通す）。誤った資格情報のまま register すると、
        // 遅延接続の FS が背景の初回列挙で初めて失敗し、そのとき既に DPAPI 保存・キャッシュ済みに
        // なりうる。ここで先に確かめ、失敗ならエラー提示して保存・キャッシュを回避する。
        if let Err(e) =
            connections.probe_auth(&result.host, result.port, &result.user, &result.credential)
        {
            DialogHelper::show_error_message(
                window,
                &crate::fl!("sftp-connect-error-title"),
                &crate::fl!("sftp-connect-error-failed", message = e.to_string()),
            );
            LayoutController::restore_active_pane_focus(state);
            return;
        }

        // 資格情報を永続化し FS を生成・キャッシュする（実接続は初回列挙時に遅延実行）。
        match connections.register(
            &result.host,
            result.port,
            &result.user,
            result.credential,
            result.save_credentials,
        ) {
            Ok(_fs) => {
                let vpath = crate::domain::virtual_path::VirtualPath::Sftp {
                    host: result.host,
                    port: result.port,
                    user: result.user,
                    path: "/".to_string(),
                };
                let active_idx = state.ui.pane_manager.active_pane_index();
                NavigationController::navigate_to_path(state, window, active_idx, vpath, None);
            }
            Err(e) => {
                DialogHelper::show_error_message(
                    window,
                    &crate::fl!("sftp-connect-error-title"),
                    &crate::fl!("sftp-connect-error-failed", message = e.to_string()),
                );
                LayoutController::restore_active_pane_focus(state);
            }
        }
    }

    /// FTP / FTPS 接続フロー: 接続ダイアログ → (FTPS なら証明書 TOFU) → 資格情報永続化＋FS 生成
    /// → ナビゲート。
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
        use crate::infrastructure::cert_tofu::CertStatus;
        let h_font = state.ui.theme_state.h_font.unwrap_or_default();
        let Some(result) = FtpConnectDialog::show(
            window,
            h_font,
            initial_host,
            initial_port,
            initial_user,
            initial_secure,
        ) else {
            LayoutController::restore_active_pane_focus(state);
            return;
        };

        let connections = state.services.ftp_connections.clone();

        // FTPS のみ証明書 TOFU: 認証前に証明書を取得し、未知／不一致なら受理を確認する。
        if result.secure {
            match connections.probe_cert(&result.host, result.port) {
                Ok(captured) => {
                    let accept = match &captured.status {
                        CertStatus::Match => true,
                        CertStatus::New => Self::confirm_yes_no(
                            window,
                            &crate::fl!("ftp-tofu-title"),
                            &crate::fl!(
                                "ftp-tofu-unknown-cert",
                                host = result.host.clone(),
                                fingerprint = captured.fingerprint.clone()
                            ),
                        ),
                        CertStatus::Mismatch { stored } => Self::confirm_yes_no(
                            window,
                            &crate::fl!("ftp-tofu-title"),
                            &crate::fl!(
                                "ftp-tofu-mismatch",
                                host = result.host.clone(),
                                stored = stored.clone(),
                                fingerprint = captured.fingerprint.clone()
                            ),
                        ),
                    };
                    if !accept {
                        LayoutController::restore_active_pane_focus(state);
                        return;
                    }
                    if !matches!(captured.status, CertStatus::Match)
                        && let Err(e) =
                            connections.trust_cert(&result.host, result.port, &captured.fingerprint)
                    {
                        log::error!("Failed to record FTPS certificate: {}", e);
                    }
                }
                Err(e) => {
                    DialogHelper::show_error_message(
                        window,
                        &crate::fl!("ftp-connect-error-title"),
                        &crate::fl!("ftp-connect-error-failed", message = e.to_string()),
                    );
                    LayoutController::restore_active_pane_focus(state);
                    return;
                }
            }
        }

        // 資格情報を事前検証する（実際に接続・認証まで通す）。誤資格情報のまま register すると、
        // 遅延接続の FS が背景の初回列挙で初めて失敗し、そのとき既に DPAPI 保存・キャッシュ済みに
        // なりうる。ここで先に確かめ、失敗ならエラー提示して保存・キャッシュを回避する。
        if let Err(e) = connections.probe_auth(
            &result.host,
            result.port,
            &result.user,
            result.secure,
            &result.credential,
        ) {
            DialogHelper::show_error_message(
                window,
                &crate::fl!("ftp-connect-error-title"),
                &crate::fl!("ftp-connect-error-failed", message = e.to_string()),
            );
            LayoutController::restore_active_pane_focus(state);
            return;
        }

        // 資格情報を永続化し FS を生成・キャッシュする（実接続は初回列挙時に遅延実行）。
        match connections.register(
            &result.host,
            result.port,
            &result.user,
            result.secure,
            result.credential,
            result.save_credentials,
        ) {
            Ok(_fs) => {
                let vpath = crate::domain::virtual_path::VirtualPath::Ftp {
                    host: result.host,
                    port: result.port,
                    user: result.user,
                    path: "/".to_string(),
                    secure: result.secure,
                };
                let active_idx = state.ui.pane_manager.active_pane_index();
                NavigationController::navigate_to_path(state, window, active_idx, vpath, None);
            }
            Err(e) => {
                DialogHelper::show_error_message(
                    window,
                    &crate::fl!("ftp-connect-error-title"),
                    &crate::fl!("ftp-connect-error-failed", message = e.to_string()),
                );
                LayoutController::restore_active_pane_focus(state);
            }
        }
    }

    /// WebDAV 接続フロー: 接続ダイアログ →（HTTPS なら証明書 TOFU）→ 資格情報の事前検証
    /// → 永続化＋FS 生成 → ナビゲート。FTP のフローと同型。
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
        use crate::infrastructure::cert_tofu::CertStatus;
        let h_font = state.ui.theme_state.h_font.unwrap_or_default();
        let Some(result) = WebDavConnectDialog::show(
            window,
            h_font,
            initial_host,
            initial_port,
            initial_path,
            initial_user,
            initial_secure,
        ) else {
            LayoutController::restore_active_pane_focus(state);
            return;
        };

        let connections = state.services.webdav_connections.clone();
        let show_error = |window: HWND, e: &crate::domain::error::AppError| {
            DialogHelper::show_error_message(
                window,
                &crate::fl!("webdav-connect-error-title"),
                &crate::fl!("webdav-connect-error-failed", message = e.to_string()),
            );
        };

        // HTTPS のみ証明書 TOFU: 認証前に証明書を取得し、未知／不一致なら受理を確認する。
        if result.secure {
            match connections.probe_cert(&result.host, result.port) {
                Ok(captured) => {
                    let accept = match &captured.status {
                        CertStatus::Match => true,
                        CertStatus::New => Self::confirm_yes_no(
                            window,
                            &crate::fl!("webdav-tofu-title"),
                            &crate::fl!(
                                "webdav-tofu-unknown-cert",
                                host = result.host.clone(),
                                fingerprint = captured.fingerprint.clone()
                            ),
                        ),
                        CertStatus::Mismatch { stored } => Self::confirm_yes_no(
                            window,
                            &crate::fl!("webdav-tofu-title"),
                            &crate::fl!(
                                "webdav-tofu-mismatch",
                                host = result.host.clone(),
                                stored = stored.clone(),
                                fingerprint = captured.fingerprint.clone()
                            ),
                        ),
                    };
                    if !accept {
                        LayoutController::restore_active_pane_focus(state);
                        return;
                    }
                    if !matches!(captured.status, CertStatus::Match)
                        && let Err(e) =
                            connections.trust_cert(&result.host, result.port, &captured.fingerprint)
                    {
                        log::error!("Failed to record WebDAV certificate: {}", e);
                    }
                }
                Err(e) => {
                    show_error(window, &e);
                    LayoutController::restore_active_pane_focus(state);
                    return;
                }
            }
        }

        // 資格情報と開始パスを事前検証する（実際に PROPFIND まで通す）。誤資格情報のまま
        // register すると、遅延接続の FS が背景の初回列挙で初めて失敗し、そのとき既に DPAPI
        // 保存・キャッシュ済みになりうる。ここで先に確かめ、失敗なら保存・キャッシュを回避する。
        if let Err(e) = connections.probe_auth(
            &result.host,
            result.port,
            result.secure,
            &result.path,
            result.credential.as_ref(),
        ) {
            show_error(window, &e);
            LayoutController::restore_active_pane_focus(state);
            return;
        }

        // 資格情報を永続化し FS を生成・キャッシュする（実接続は初回列挙時に遅延実行）。
        match connections.register(
            &result.host,
            result.port,
            &result.user,
            result.secure,
            result.credential,
            result.save_credentials,
        ) {
            Ok(_fs) => {
                let vpath = crate::domain::virtual_path::VirtualPath::WebDav {
                    host: result.host,
                    port: result.port,
                    user: result.user,
                    path: result.path,
                    secure: result.secure,
                };
                let active_idx = state.ui.pane_manager.active_pane_index();
                NavigationController::navigate_to_path(state, window, active_idx, vpath, None);
            }
            Err(e) => {
                show_error(window, &e);
                LayoutController::restore_active_pane_focus(state);
            }
        }
    }

    /// S3 / S3 互換ストレージへ接続する（#407）。
    ///
    /// `initial_*` はアドレスバーで `s3://` / `s3http://` を開こうとして未接続だった場合の
    /// フォールバック起動でダイアログの初期値に使う（メニュー起動時は `None`）。
    ///
    /// WebDAV との違いは 2 点:
    ///
    /// - **証明書 TOFU が無い。** 対象が公的 CA の証明書を持つサービス（AWS / Wasabi / R2）
    ///   なので通常の検証に委ね、自己署名の開発サーバーは平文 `s3http://` を使う。
    /// - **アクセスキー ID を `VirtualPath` に載せる。** 同じエンドポイントを複数アカウントで
    ///   使い分けられるようにするため（接続の identity の一部）。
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
        let Some(result) = S3ConnectDialog::show(
            window,
            h_font,
            initial_host,
            initial_port,
            initial_path,
            initial_access_key_id,
            initial_secure,
        ) else {
            LayoutController::restore_active_pane_focus(state);
            return;
        };

        let connections = state.services.s3_connections.clone();
        let show_error = |window: HWND, e: &crate::domain::error::AppError| {
            DialogHelper::show_error_message(
                window,
                &crate::fl!("s3-connect-error-title"),
                &crate::fl!("s3-connect-error-failed", message = e.to_string()),
            );
        };

        // 資格情報を事前検証する（実際に S3 を 1 回叩く）。誤資格情報のまま register すると、
        // 遅延接続の FS が背景の初回列挙で初めて失敗し、そのとき既に DPAPI 保存・キャッシュ
        // 済みになりうる（WebDAV と同じ判断）。
        //
        // 開始パスにバケットが含まれるならそれを渡す。**`ListBuckets` に固定すると
        // `s3:ListAllMyBuckets` を持たない最小権限キー（特定バケットだけに権限を与えた
        // 通常の構成）が登録すらできない** — あれは別のアクションだから。
        let probe_bucket = probe_bucket_from_path(&result.path);
        if let Err(e) = connections.probe_auth(
            &result.host,
            result.port,
            result.secure,
            probe_bucket.as_deref(),
            &result.credential,
        ) {
            show_error(window, &e);
            LayoutController::restore_active_pane_focus(state);
            return;
        }

        match connections.register(
            &result.host,
            result.port,
            result.secure,
            result.credential,
            result.save_credentials,
        ) {
            Ok(_fs) => {
                let vpath = crate::domain::virtual_path::VirtualPath::S3 {
                    host: result.host,
                    port: result.port,
                    user: result.access_key_id,
                    path: result.path,
                    secure: result.secure,
                };
                let active_idx = state.ui.pane_manager.active_pane_index();
                NavigationController::navigate_to_path(state, window, active_idx, vpath, None);
            }
            Err(e) => {
                show_error(window, &e);
                LayoutController::restore_active_pane_focus(state);
            }
        }
    }

    /// Yes/No 確認メッセージボックス。Yes が押されたら `true`。
    fn confirm_yes_no(window: HWND, title: &str, message: &str) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{
            IDYES, MB_ICONWARNING, MB_YESNO, MessageBoxW,
        };
        let title_w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let msg_w: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
        let ret = unsafe {
            MessageBoxW(
                Some(window),
                windows::core::PCWSTR(msg_w.as_ptr()),
                windows::core::PCWSTR(title_w.as_ptr()),
                MB_YESNO | MB_ICONWARNING,
            )
        };
        ret == IDYES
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

/// S3 接続ダイアログの開始パス（`/バケット/キー`）から、資格情報の検証に使うバケット名を
/// 取り出す（#407）。ルート（`/`）を指定した場合は `None`。
///
/// バケットが分かるなら `ListBuckets`（別アクション `s3:ListAllMyBuckets` が要る）ではなく
/// **そのバケットの列挙**で検証する。特定バケットにだけ権限を与えた最小権限キーを
/// 「資格情報が不正」として弾かないため。
fn probe_bucket_from_path(path: &str) -> Option<String> {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.split('/').next().unwrap_or(trimmed).to_string())
}

#[cfg(test)]
mod s3_probe_bucket_tests {
    use super::probe_bucket_from_path;

    #[test]
    fn root_has_no_bucket_to_probe() {
        // ルートから始める接続はバケット一覧の権限が要るので `ListBuckets` で検証する。
        assert_eq!(probe_bucket_from_path("/"), None);
        assert_eq!(probe_bucket_from_path(""), None);
    }

    #[test]
    fn first_segment_is_the_bucket() {
        assert_eq!(
            probe_bucket_from_path("/my-bucket"),
            Some("my-bucket".to_string())
        );
        assert_eq!(
            probe_bucket_from_path("/my-bucket/photos/2026"),
            Some("my-bucket".to_string()),
            "キーがあってもバケットは先頭 1 セグメントだけ"
        );
    }
}
