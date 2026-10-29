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
use crate::presentation::windows::window_state::tree_controller::TreeController;
use crate::presentation::windows::window_state::{FsInvalidation, FsInvalidationController};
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

    // 接続ダイアログはどれも投函してから開く（#1940）。この腕は `&mut WindowState` を
    // 握っている最中で、`run_modal_loop` はその借用と重なる。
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

    /// Microsoft 365 のログアウト。**SharePoint と OneDrive for Business の 2 種別**を落とす
    /// （1 つの認証で両方が開けるため）。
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
            // スロットを `None` にしてもタブは旧 `Arc` を保持したままなので、**接続の切断・
            // 削除と同じ掃き出し口**を通して退避させる（#1593）。SharePoint を渡せば
            // OneDrive for Business ぶんも掃かれる。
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

    /// モーダルダイアログの要求を投函する（#1940）。
    ///
    /// `dispatch_commands!` の腕も各 `handle_*` も `&mut WindowState` を握っているので、
    /// そこで開いてはいけない。投函すれば処理が終わってから開く＝そのときは借用が 1 つも
    /// 生きていない。
    pub(crate) fn post_modal(window: HWND, kind: ModalDialogKind) {
        post_app_message(window, AppMessage::ShowModalDialog(kind));
    }

    /// SMB 接続ダイアログを開く（[`ModalDialogKind::SmbConnect`] の配送先, #1940）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）:
    /// 1. **開く前**——フォントだけを**値で**取る。
    /// 2. **モーダル中**——借用ゼロ。接続そのもの（`SmbConnectionManager::connect`）も
    ///    `WindowState` を要らないので、ここに入れて借用を作らずに済ませる。
    /// 3. **閉じた後**——取り直して接続先へ移動する。
    ///
    /// `navigate_to` が `Some` なら、そのパスへ移動する（アドレスバー / 移動先ダイアログで
    /// UNC を開こうとして自動接続に失敗した経路。入力どおりの深さへ戻す）。`None` なら
    /// 接続した共有そのものへ移動する（メニュー起動）。ダイアログで接続先を書き換えたときも
    /// 接続した共有そのものへ移動する（[`smb_connect_target`]）。
    ///
    /// 接続に失敗したら、[`SmbConnectInitial::retry_after`] が開き直すと決めた失敗（認証系・
    /// 共有名の誤り 67 / 1244・直前の失敗の残り 31, #2503）では、書き換えた後の入力でダイアログを
    /// 開き直す。それ以外はエラーを出して終える。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn open_smb_connect(
        window: HWND,
        initial: SmbConnectInitial,
        navigate_to: Option<&str>,
    ) {
        use crate::presentation::windows::window_state::popup_host;

        // 区間 1。
        let Some(h_font) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.ui.theme_state.h_font.unwrap_or_default())
        else {
            return;
        };
        // 区間 2。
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
                // 区間 3。接続した UNC パス（または入力されたパス）へナビゲートする。
                let Some(state) = (unsafe { popup_host::state_of(window) }) else {
                    return;
                };
                let target = smb_connect_target(navigate_to, &result.server, &result.share);
                let vpath = crate::domain::virtual_path::VirtualPath::from_string(&target);
                let active_idx = state.ui.pane_manager.active_pane_index();
                // 入力経路（`navigate_to`）は書庫内パスを手入力されうるので、Enter と同じ
                // 昇格を通す（#1212 / #1217）。メニュー経路は共有ルートなので素通りする。
                let vpath =
                    crate::presentation::keyboard::KeyboardHandler::resolve_native_archive_path(
                        state, active_idx, vpath,
                    );
                // 描画・アドレスバー・履歴登録は handle_list_dir_complete に集約。
                NavigationController::navigate_to_path(state, window, active_idx, vpath, None);
            }
            // SMB 接続失敗は AppError を「接続に失敗しました: {…}」という操作固有メッセージで包み、
            // 入力で直りうる失敗では入力ダイアログを再表示して再入力を促す特殊フロー。汎用の ErrorPresenter::post_notify
            // では操作文脈と再入力導線を表現できないため、意図的に notify を経由しない例外とする（#696）。
            Err(e) => {
                // 本文はログオン失敗だけ固定文。アクセス拒否（5）は「認証は通ったが権限が無い」
                // こともあるので、原因をそのまま見せる（#2480）。それ以外も `ErrorPresenter::localize`
                // を通す（#1652）。`e.to_string()` は `thiserror` の `Display` で、(1) 前置きが英語固定、
                // (2) 詳細文が `ErrorDetail::Localized` ならキーが生で出る、の 2 点で利用者に見せられない。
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
                // 入力で直りうる失敗（認証系・共有名の誤り・直前の失敗の残り, #2503）ならダイアログを
                // 書き換えた後の入力で開き直す。**直に開かず投函する**——ここは配送中で、直に開くと
                // 2 枚目のモーダルループがこのループの中で回る。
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

    /// SFTP 接続フロー（[`ConnectFlow::connect_sftp`]）を実行し、成功したら接続先へ移動する。
    ///
    /// `initial_*` はアドレスバーで `sftp://user@host:port` を開こうとして未接続だった場合の
    /// フォールバック起動でダイアログの初期値に使う（メニュー起動時は `None`）。
    pub(crate) unsafe fn open_sftp_connect(
        window: HWND,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_user: Option<&str>,
    ) {
        // 区間 1。
        let Some((h_font, connections)) =
            (unsafe { Self::font_and(window, |s| s.services.sftp_connections.clone()) })
        else {
            return;
        };
        // 区間 2。
        let outcome = ConnectFlow::connect_sftp(
            window,
            h_font,
            &connections,
            initial_host,
            initial_port,
            initial_user,
        );
        // 区間 3。
        unsafe { Self::navigate_after_connect(window, outcome) };
    }

    /// 区間 1 の定型——フォントと、接続フローが要る値を**同時に値で**取り出す。
    ///
    /// 4 つの接続フロー（SFTP / FTP / WebDAV / S3）で形が同じなので 1 か所にする。返った時点で
    /// 借用は閉じている（`f` が返せるのは `WindowState` を借りていない値だけ——返り値の型は
    /// 呼び出し側が先に決めるので、借りたものには型が付かない）。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    unsafe fn font_and<T>(
        window: HWND,
        f: impl FnOnce(&WindowState) -> T,
    ) -> Option<(windows::Win32::Graphics::Gdi::HFONT, T)> {
        use crate::presentation::windows::window_state::popup_host;

        let state = unsafe { popup_host::state_of(window) }?;
        Some((state.ui.theme_state.h_font.unwrap_or_default(), f(state)))
    }

    /// 接続フローの結果を受けて、成功なら接続先へ移動し、取り消し・失敗ならフォーカスを戻す。
    ///
    /// **モーダルが閉じた後の区間**。`&mut WindowState` を引数に取らず、ここで取り直す
    /// （取ると呼び出し元がモーダル中も握ったままになる, #1940）。窓が壊れていれば `None` で止まる。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    unsafe fn navigate_after_connect(window: HWND, outcome: Option<ConnectOutcome>) {
        use crate::presentation::windows::window_state::popup_host;

        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(outcome) = outcome else {
            // 取り消し（またはフロー内でエラー提示済み）。エラー表示は ConnectFlow が担う。
            LayoutController::restore_active_pane_focus(state);
            return;
        };
        // 既に開いていた同じエンドポイントへ登録内容を変えて繋ぎ直した場合、ホルダーは旧
        // インスタンスを retire している。そこを開いているタブを新しいインスタンスへ付け替える
        // （#2877）。これから移動させるアクティブタブは再列挙させない（移動がすぐ取り消す）。
        let active_idx = state.ui.pane_manager.active_pane_index();
        FsInvalidationController::rebind_reconnected_before_navigation(
            state,
            std::slice::from_ref(&outcome.profile),
            active_idx,
        );
        // 描画・アドレスバー・履歴登録は handle_list_dir_complete に集約。
        NavigationController::navigate_to_path(state, window, active_idx, outcome.vpath, None);
    }

    /// FTP / FTPS 接続フロー（[`ConnectFlow::connect_ftp`]）を実行し、成功したら接続先へ移動する。
    ///
    /// `initial_*` はアドレスバーで `ftp://` / `ftps://` を開こうとして未接続だった場合の
    /// フォールバック起動でダイアログの初期値に使う（メニュー起動時は `None`）。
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

    /// WebDAV 接続フロー（[`ConnectFlow::connect_webdav`]）を実行し、成功したら接続先へ移動する。
    ///
    /// `initial_*` はアドレスバーで `webdav://` / `davs://` を開こうとして未接続だった場合の
    /// フォールバック起動でダイアログの初期値に使う（メニュー起動時は `None`）。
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

    /// S3 / S3 互換ストレージ接続フロー（[`ConnectFlow::connect_s3`]）を実行し、成功したら
    /// 接続先へ移動する（#407）。
    ///
    /// `initial_*` はアドレスバーで `s3://` / `s3http://` を開こうとして未接続だった場合の
    /// フォールバック起動でダイアログの初期値に使う（メニュー起動時は `None`）。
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

    /// Seafile 接続フロー（[`ConnectFlow::connect_seafile`]）を実行し、成功したら接続先へ
    /// 移動する（#2537）。
    ///
    /// `initial_*` はアドレスバーで `seafile://` / `seafilehttp://` を開こうとして未接続だった
    /// 場合のフォールバック起動でダイアログの初期値に使う（メニュー起動時は `None`）。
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

    /// MEGA 接続フロー（[`ConnectFlow::connect_mega`]）を実行し、成功したら接続先へ移動する
    /// （#2536）。
    ///
    /// `initial_user` はアドレスバーで `mega://` を開こうとして未接続だった場合のフォールバック
    /// 起動でダイアログの初期値に使う（メニュー起動時は `None`）。
    pub(crate) unsafe fn open_mega_connect(window: HWND, initial_user: Option<&str>) {
        let Some((h_font, connections)) =
            (unsafe { Self::font_and(window, |s| s.services.mega_connections.clone()) })
        else {
            return;
        };
        let outcome = ConnectFlow::connect_mega(window, h_font, &connections, initial_user);
        unsafe { Self::navigate_after_connect(window, outcome) };
    }

    /// 接続管理ダイアログ（#1329）を開き、手放した接続を開いているタブを退避させたうえで、
    /// 新規接続した場合はその接続先へ移動する。
    pub(crate) unsafe fn open_connections_manage(window: HWND) {
        // 区間 1。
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
        // 区間 2。
        let result = ConnectionsDialog::show(window, h_font, holders);
        // 区間 3。掃き出しと移動で 2 回借りるが、どちらも `run_modal_loop` を跨がない。
        if !result.invalidated.is_empty() || !result.reconnected.is_empty() {
            use crate::presentation::windows::window_state::popup_host;
            if let Some(state) = unsafe { popup_host::state_of(window) } {
                // 接続し直した接続のタブは同じ場所のまま付け替える（#2877）。手放した接続とは
                // ダイアログ側で重ならないようにしてある（同じ接続は後の操作だけが残る）。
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

    /// SMB の接続一覧を開く（[`ModalDialogKind::SmbConnections`] の配送先, #1940）。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub(crate) unsafe fn open_smb_connections(window: HWND) {
        use crate::presentation::windows::window_state::{LayoutController, popup_host};

        // 区間 1。
        let Some((h_font, ())) = (unsafe { Self::font_and(window, |_| ()) }) else {
            return;
        };
        // 区間 2。
        SmbConnectionsDialog::show(window, h_font);
        // 区間 3。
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

            // Bring-your-own credentials: client_id / client_secret 未登録ならログインを始めず案内する。
            // 通知は AppError::CredentialsNotConfigured を唯一の写像源として ErrorPresenter::post_notify へ寄せる（#696）。
            if !auth.credentials_ready() {
                let err = crate::domain::error::AppError::CredentialsNotConfigured(
                    "Google Drive".to_string(),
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

    /// クラウドの登録先管理を開く（[`ModalDialogKind::CloudManage`] の配送先, #1940）。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub(crate) unsafe fn open_cloud_manage(window: HWND) {
        use crate::presentation::windows::window_state::popup_host;

        // 区間 1。フォルダー管理は `Arc` の写しなので `WindowState` を借りない。
        let Some((h_font, folders)) =
            (unsafe { Self::font_and(window, |s| s.services.registered_folder_manager.clone()) })
        else {
            return;
        };
        // 区間 2。
        let changed = CloudConnectionsDialog::show(window, h_font, &folders);
        // 区間 3。
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if changed {
            LayoutController::save_config(state, None);
            TreeController::refresh_cloud_roots(state);
            // クラウド接続は登録フォルダーとして持つ（フォルダーバー #1431 にも並ぶ）。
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

            // Bring-your-own app key（#2821）: client_id 未登録ならログインを始めず案内する。
            // 通知は AppError::CredentialsNotConfigured を唯一の写像源として ErrorPresenter::post_notify へ寄せる（#696）。
            if !auth.credentials_ready() {
                // 文言の振り分け（`AppError::message_key`）が brand_name と比べるので同じ値から作る。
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

            // Bring-your-own credentials: client_id / client_secret 未登録ならログインを始めず案内する。
            // 通知は AppError::CredentialsNotConfigured を唯一の写像源として ErrorPresenter::post_notify へ寄せる（#696）。
            if !auth.credentials_ready() {
                let err =
                    crate::domain::error::AppError::CredentialsNotConfigured("Box".to_string());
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

    /// pCloud のログイン。資格情報の登録は要らない（埋め込みの公開 client_id とトークンフロー）ので、
    /// Box のような未構成の案内は無く Dropbox と同じ形で始める。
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

/// SMB 接続ダイアログで接続できた後の移動先。
///
/// `navigate_to`（アドレスバー / 移動先ダイアログの入力）の共有が、いま接続した `server` / `share`
/// と同じならそのパス（入力どおりの深さ）。ダイアログで接続先を書き換えていたら、元の入力は別の
/// 共有を指すので、接続した共有そのもの（`\\server\share`）へ移動する（#2503）。比較は大小文字を
/// 区別しない（SMB のサーバー名・共有名と同じ）。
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

    /// smb_connect_target(): 接続先が入力の共有と同じなら入力どおりの深さへ（大小文字は区別しない）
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
        // `navigate_to` は区切りを揃える前の入力のまま来る（navigation.rs の `path_str` / `target_path`）
        assert_eq!(
            smb_connect_target(Some("//srv/share/sub"), "srv", "share"),
            "//srv/share/sub"
        );
    }

    /// smb_connect_target(): ダイアログで共有名かサーバー名を書き換えたら、接続した共有のルートへ（#2503）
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

    /// smb_connect_target(): メニュー起動（入力なし）は接続した共有のルートへ
    #[test]
    fn smb_connect_target_without_input_is_connected_share() {
        assert_eq!(smb_connect_target(None, "srv", "share"), r"\\srv\share");
    }
}
