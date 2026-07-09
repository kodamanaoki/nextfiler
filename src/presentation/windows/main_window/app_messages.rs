use crate::presentation::keyboard::KeyboardHandler;
use crate::presentation::panels::PanelHost;
use crate::presentation::windows::window_state::{
    WindowState, file_operation_controller::FileOperationController,
    pane_controller::PaneController, tree_controller::TreeController,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};

/// トークンリフレッシュ失敗時の共通処理。
/// `log_prefix`: ログに出力するサービス名プレフィックス
/// `timer_id`: 停止するタイマーの ID
/// `clear_fs`: サービスの fs フィールドをクリアするクロージャ
///
/// # Safety
/// Win32 API と生ポインタを使用するため unsafe。
unsafe fn handle_token_refresh_failed(
    hwnd: HWND,
    err: String,
    state_ptr: *mut WindowState,
    log_prefix: &str,
    timer_id: usize,
    clear_fs: impl FnOnce(&mut WindowState),
) -> LRESULT {
    log::error!("{}: {}", log_prefix, err);

    if !state_ptr.is_null() {
        let state = unsafe { &mut *state_ptr };
        clear_fs(state);
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::KillTimer(Some(hwnd), timer_id) };
        // アイコンはクラウド接続状態が変わると update_state() で自動的に消える
        PaneController::update_status_bar(state);
    }
    LRESULT(0)
}

/// # Safety
///
/// This function is unsafe because it handles Win32 application messages and raw pointer operations.
pub unsafe fn handle(
    hwnd: HWND,
    msg: u32,
    _wparam: WPARAM,
    lparam: LPARAM,
    state_ptr: *mut WindowState,
) -> Option<LRESULT> {
    // #685: 集約後の単一ディスパッチ。全メッセージは WM_APP_DISPATCH で搬送され、ここで所有権を
    // 回収して単一 match で分岐する。match の網羅性チェックが処理漏れをコンパイルエラー化する。
    use crate::presentation::windows::main_window::app_message::{
        AppMessage, WM_APP_DISPATCH, from_lparam,
    };
    if msg == WM_APP_DISPATCH {
        // 回収先行: null 判定より前に無条件で Box を回収し、box leak を構造的に防ぐ。
        let app_msg = unsafe { from_lparam(lparam) };
        match app_msg {
            AppMessage::FileOpComplete(payload) => {
                if !state_ptr.is_null() {
                    FileOperationController::handle_file_op_complete(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        payload,
                    );
                }
            }
            AppMessage::FileOpProgress(payload) => {
                if !state_ptr.is_null() {
                    FileOperationController::handle_file_op_progress(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        payload,
                    );
                }
            }
            AppMessage::FileOpCancel { job_id } => {
                if !state_ptr.is_null() {
                    FileOperationController::handle_file_op_cancel(
                        unsafe { &mut *state_ptr },
                        job_id,
                    );
                }
            }
            AppMessage::ListDirComplete(completion) => {
                if !state_ptr.is_null() {
                    PaneController::handle_list_dir_complete(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        completion,
                    );
                }
            }
            AppMessage::ListDirPartial(partial) => {
                if !state_ptr.is_null() {
                    PaneController::handle_list_dir_partial(unsafe { &mut *state_ptr }, partial);
                }
            }
            AppMessage::RoleResolved(payload) => {
                if !state_ptr.is_null() {
                    PaneController::handle_role_resolved(unsafe { &mut *state_ptr }, payload);
                }
            }
            AppMessage::SortDone(completion) => {
                if !state_ptr.is_null() {
                    PaneController::handle_sort_done(unsafe { &mut *state_ptr }, completion);
                }
            }
            AppMessage::TreeExpandComplete(completion) => {
                if !state_ptr.is_null() {
                    TreeController::handle_tree_expansion_complete(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        completion,
                    );
                }
            }
            AppMessage::VirtualMoveDelete(payload) => {
                if !state_ptr.is_null() {
                    FileOperationController::handle_virtual_move_delete(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        payload,
                    );
                }
            }
            // --- ローカルフォルダー監視 (#536/#537) ---
            AppMessage::FsChanged { pane_index } => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    // 表示フォルダー自身が外部削除/リネームで消えていれば最寄りの祖先へフォール
                    // バックし、差分適用はスキップする (#552)。健在なら従来どおり差分適用へ進む。
                    if !PaneController::handle_self_deletion(state, hwnd, pane_index) {
                        PaneController::apply_fs_events(state, pane_index);
                    }
                }
            }
            AppMessage::TreeFsChanged => {
                if !state_ptr.is_null() {
                    unsafe {
                        TreeController::handle_tree_fs_change(&mut *state_ptr, hwnd);
                    }
                }
            }

            // --- 認証ログイン成功 / 失敗 ---
            AppMessage::SpLoginSuccess => on_sp_login_success(hwnd, state_ptr),
            AppMessage::SpLoginError => on_login_error(
                hwnd,
                state_ptr,
                &crate::fl!("error-sp-login-title"),
                &crate::fl!("error-sp-login-message"),
            ),
            AppMessage::OdpLoginSuccess => on_odp_login_success(hwnd, state_ptr),
            AppMessage::OdpLoginError => on_login_error(
                hwnd,
                state_ptr,
                &crate::fl!("error-odp-login-title"),
                &crate::fl!("error-odp-login-message"),
            ),
            AppMessage::GdLoginSuccess => on_gd_login_success(hwnd, state_ptr),
            AppMessage::GdLoginError => on_login_error(
                hwnd,
                state_ptr,
                &crate::fl!("error-gd-login-title"),
                &crate::fl!("error-gd-login-message"),
            ),
            AppMessage::DropboxLoginSuccess => on_dropbox_login_success(hwnd, state_ptr),
            AppMessage::DropboxLoginError => on_login_error(
                hwnd,
                state_ptr,
                &crate::fl!("error-dropbox-login-title"),
                &crate::fl!("error-dropbox-login-message"),
            ),
            AppMessage::BoxLoginSuccess => on_box_login_success(hwnd, state_ptr),
            AppMessage::BoxLoginError => on_login_error(
                hwnd,
                state_ptr,
                &crate::fl!("error-box-login-title"),
                &crate::fl!("error-box-login-message"),
            ),

            // --- トークンリフレッシュ ---
            AppMessage::TokenRefreshed => {
                on_token_refreshed(state_ptr, "Token refreshed successfully in background")
            }
            AppMessage::TokenRefreshFailed(err) => {
                // SharePoint と OneDrive for Business は認証を共有するため、両方クリア
                unsafe {
                    handle_token_refresh_failed(
                        hwnd,
                        err,
                        state_ptr,
                        "Background token refresh failed",
                        crate::presentation::constants::timer::TOKEN_REFRESH_TIMER_ID,
                        |state| {
                            state.services.cloud_fs.set_sharepoint(None);
                            state.services.cloud_fs.set_onedrive_business(None);
                        },
                    );
                }
            }
            AppMessage::OdbTokenRefreshed => on_token_refreshed(
                state_ptr,
                "OneDrive for Business token refreshed successfully in background",
            ),
            AppMessage::OdbTokenRefreshFailed(err) => unsafe {
                handle_token_refresh_failed(
                    hwnd,
                    err,
                    state_ptr,
                    "OneDrive for Business background token refresh failed",
                    crate::presentation::constants::timer::ONEDRIVE_BUSINESS_TOKEN_REFRESH_TIMER_ID,
                    |state| {
                        state.services.cloud_fs.set_onedrive_business(None);
                    },
                );
            },
            AppMessage::OdpTokenRefreshed => on_token_refreshed(
                state_ptr,
                "OneDrive Personal token refreshed successfully in background",
            ),
            AppMessage::OdpTokenRefreshFailed(err) => unsafe {
                handle_token_refresh_failed(
                    hwnd,
                    err,
                    state_ptr,
                    "OneDrive Personal background token refresh failed",
                    crate::presentation::constants::timer::ONEDRIVE_PERSONAL_TOKEN_REFRESH_TIMER_ID,
                    |state| {
                        state.services.cloud_fs.set_onedrive_personal(None);
                    },
                );
            },
            AppMessage::GdTokenRefreshed => on_token_refreshed(
                state_ptr,
                "Google Drive token refreshed successfully in background",
            ),
            AppMessage::GdTokenRefreshFailed(err) => unsafe {
                handle_token_refresh_failed(
                    hwnd,
                    err,
                    state_ptr,
                    "Google Drive background token refresh failed",
                    crate::presentation::constants::timer::GOOGLE_DRIVE_TOKEN_REFRESH_TIMER_ID,
                    |state| {
                        state.services.cloud_fs.set_google_drive(None);
                    },
                );
            },
            AppMessage::DropboxTokenRefreshed => on_token_refreshed(
                state_ptr,
                "Dropbox token refreshed successfully in background",
            ),
            AppMessage::DropboxTokenRefreshFailed(err) => unsafe {
                handle_token_refresh_failed(
                    hwnd,
                    err,
                    state_ptr,
                    "Dropbox background token refresh failed",
                    crate::presentation::constants::timer::DROPBOX_TOKEN_REFRESH_TIMER_ID,
                    |state| {
                        state.services.cloud_fs.set_dropbox(None);
                    },
                );
            },
            AppMessage::BoxTokenRefreshed => {
                on_token_refreshed(state_ptr, "Box token refreshed successfully in background")
            }
            AppMessage::BoxTokenRefreshFailed(err) => unsafe {
                handle_token_refresh_failed(
                    hwnd,
                    err,
                    state_ptr,
                    "Box background token refresh failed",
                    crate::presentation::constants::timer::BOX_TOKEN_REFRESH_TIMER_ID,
                    |state| {
                        state.services.cloud_fs.set_box_storage(None);
                    },
                );
            },

            // --- 同期メッセージ (SendMessage) ---
            AppMessage::KeyEvent { vkey } => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    unsafe {
                        KeyboardHandler::handle_app_key_event(state, hwnd, vkey);
                    }
                }
            }
            AppMessage::CloseTab {
                pane_index,
                tab_index,
            } => {
                if !state_ptr.is_null() {
                    unsafe {
                        PaneController::close_tab(
                            &mut *state_ptr,
                            hwnd,
                            pane_index,
                            LPARAM(tab_index as isize),
                        );
                    }
                }
            }
            AppMessage::TabSelected {
                pane_index,
                tab_index,
            } => on_tab_selected(hwnd, state_ptr, pane_index, tab_index),

            // --- 単発 ---
            AppMessage::SyncTree => {
                if !state_ptr.is_null() {
                    unsafe {
                        // 明示的なツリー同期要求: 同一 URL でも強制的に全 Panel を再同期する。
                        PanelHost::reload(&mut *state_ptr, hwnd);
                    }
                }
            }
            AppMessage::ApplyTheme => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    use crate::presentation::windows::window_state::LayoutController;
                    LayoutController::apply_theme_all(state, hwnd);
                }
            }
            AppMessage::SettingsChanged => on_settings_changed(hwnd, state_ptr),
            AppMessage::AuthDialogClosed => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    use crate::presentation::windows::window_state::LayoutController;
                    LayoutController::restore_active_pane_focus(state);
                }
            }
        }
        return Some(LRESULT(0));
    }

    /// ログイン失敗の共通処理: エラーダイアログ表示＋アクティブペインへフォーカス復帰。
    fn on_login_error(hwnd: HWND, state_ptr: *mut WindowState, title: &str, message: &str) {
        use crate::presentation::dialogs::dialog_helper::DialogHelper;
        DialogHelper::show_error_message(hwnd, title, message);
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            use crate::presentation::windows::window_state::LayoutController;
            LayoutController::restore_active_pane_focus(state);
        }
    }

    /// トークンリフレッシュ成功の共通処理: ログ出力＋ステータスバー更新。
    fn on_token_refreshed(state_ptr: *mut WindowState, log_msg: &str) {
        log::info!("{}", log_msg);
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            PaneController::update_status_bar(state);
        }
    }

    fn on_sp_login_success(hwnd: HWND, state_ptr: *mut WindowState) {
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            let auth_opt = state.services.auth_service.clone();
            if let Some(auth) = auth_opt {
                use crate::infrastructure::onedrive_filesystem::{
                    OneDriveFileSystem, OneDriveType,
                };
                use crate::infrastructure::sharepoint_filesystem::SharePointFileSystem;
                use std::sync::Arc;
                // SharePoint と OneDrive for Business は同一の認証を共有するため、両方を有効化
                state
                    .services
                    .cloud_fs
                    .set_sharepoint(Some(Arc::new(SharePointFileSystem::new(auth.clone()))));
                state.services.cloud_fs.set_onedrive_business(Some(Arc::new(
                    OneDriveFileSystem::new(auth.clone(), OneDriveType::Business),
                )));
                PaneController::update_ui_state(state);
                // OneDrive ツリーノードを最新の認証状態でリフレッシュ
                TreeController::refresh_onedrive_root_children(state);
                // OneDrive ルートノードの Personal/Business を再展開
                {
                    use crate::domain::virtual_path::VirtualPath;
                    use crate::presentation::windows::window_state::tree_controller::ONEDRIVE_ROOT_PATH;
                    let od_root =
                        VirtualPath::Physical(std::path::PathBuf::from(ONEDRIVE_ROOT_PATH));
                    if let Some(h_od) =
                        TreeController::find_tree_item_by_virtual_path(state, &od_root)
                    {
                        TreeController::populate_onedrive_root_children(state, hwnd, h_od);
                    }
                }
                // Business ペンディングナビゲーション: ルート URL を API で取得してナビゲート
                use crate::presentation::windows::window_state::tree_view_state::OneDrivePending;
                if let Some(OneDrivePending::Business) =
                    state.ui.tree_view_state.pending_onedrive_nav.take()
                    && let Some(auth) = state.services.auth_service.clone()
                {
                    use crate::infrastructure::onedrive_filesystem::{
                        OneDriveFileSystem, OneDriveType,
                    };
                    let odb_fs = OneDriveFileSystem::new(auth, OneDriveType::Business);
                    let root_url_opt = crate::infrastructure::async_utils::block_on_async(
                        odb_fs.get_drive_root_url(),
                    )
                    .ok()
                    .and_then(|r| r.ok());
                    if let Some(root_url) = root_url_opt {
                        let vpath =
                            crate::domain::virtual_path::VirtualPath::OneDrive { url: root_url };
                        let active_idx = state.ui.pane_manager.active_pane_index;
                        PaneController::navigate_to_path(state, hwnd, active_idx, vpath, None);
                    }
                }
                // SharePoint サイト登録ペンディングがあれば処理する
                if let Some((url, label)) = state.ui.tree_view_state.pending_sharepoint_site.take()
                {
                    let label_opt = if label.is_empty() || label == url {
                        None
                    } else {
                        Some(label)
                    };
                    state
                        .services
                        .registered_folder_manager
                        .add_with_label(url, label_opt);
                    use crate::presentation::windows::window_state::LayoutController;
                    LayoutController::save_config(state, None);
                    // SP ルートのダミー経由で再展開
                    use crate::domain::virtual_path::VirtualPath;
                    use crate::presentation::windows::window_state::tree_controller::SHAREPOINT_ROOT_PATH;
                    use std::path::PathBuf;
                    let sp_root = VirtualPath::Physical(PathBuf::from(SHAREPOINT_ROOT_PATH));
                    if let Some(h_sp) =
                        TreeController::find_tree_item_by_virtual_path(state, &sp_root)
                    {
                        TreeController::populate_sharepoint_root_children(state, hwnd, h_sp);
                    }
                }
                // SP ルートノード選択からのログインなら SP ルートを展開する
                if state.ui.tree_view_state.pending_sharepoint_root_expand {
                    state.ui.tree_view_state.pending_sharepoint_root_expand = false;
                    use crate::domain::virtual_path::VirtualPath;
                    use crate::presentation::windows::window_state::tree_controller::SHAREPOINT_ROOT_PATH;
                    use std::path::PathBuf;
                    let sp_root = VirtualPath::Physical(PathBuf::from(SHAREPOINT_ROOT_PATH));
                    if let Some(h_sp) =
                        TreeController::find_tree_item_by_virtual_path(state, &sp_root)
                    {
                        TreeController::populate_sharepoint_root_children(state, hwnd, h_sp);
                    }
                }
                use crate::presentation::windows::window_state::LayoutController;
                LayoutController::restore_active_pane_focus(state);

                // Start background token refresh timer (共有認証のため SP タイマー1本のみ)
                let interval =
                    crate::presentation::constants::time::TOKEN_REFRESH_INTERVAL.as_millis() as u32;
                let _ = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::SetTimer(
                        Some(hwnd),
                        crate::presentation::constants::timer::TOKEN_REFRESH_TIMER_ID,
                        interval,
                        None,
                    )
                };
                log::info!(
                    "Token refresh timer started after Microsoft Business login (via SharePoint)"
                );
            }
        }
    }

    fn on_odp_login_success(hwnd: HWND, state_ptr: *mut WindowState) {
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            let auth_opt = state.services.onedrive_personal_auth_service.clone();
            if let Some(auth) = auth_opt {
                use crate::infrastructure::onedrive_filesystem::{
                    OneDriveFileSystem, OneDriveType,
                };
                use std::sync::Arc;
                state.services.cloud_fs.set_onedrive_personal(Some(Arc::new(
                    OneDriveFileSystem::new(auth.clone(), OneDriveType::Personal),
                )));
                PaneController::update_ui_state(state);
                // OneDrive ツリーノードを最新の認証状態でリフレッシュ
                TreeController::refresh_onedrive_root_children(state);
                // OneDrive ルートノードの Personal/Business を再展開
                {
                    use crate::domain::virtual_path::VirtualPath;
                    use crate::presentation::windows::window_state::tree_controller::ONEDRIVE_ROOT_PATH;
                    let od_root =
                        VirtualPath::Physical(std::path::PathBuf::from(ONEDRIVE_ROOT_PATH));
                    if let Some(h_od) =
                        TreeController::find_tree_item_by_virtual_path(state, &od_root)
                    {
                        TreeController::populate_onedrive_root_children(state, hwnd, h_od);
                    }
                }
                // Personal ペンディングナビゲーション
                use crate::presentation::windows::window_state::tree_view_state::OneDrivePending;
                if let Some(OneDrivePending::Personal) =
                    state.ui.tree_view_state.pending_onedrive_nav.take()
                {
                    use crate::domain::virtual_path::VirtualPath;
                    let vpath = VirtualPath::OneDrive {
                        url: "https://onedrive.live.com".to_string(),
                    };
                    let active_idx = state.ui.pane_manager.active_pane_index;
                    PaneController::navigate_to_path(state, hwnd, active_idx, vpath, None);
                }
                use crate::presentation::windows::window_state::LayoutController;
                LayoutController::restore_active_pane_focus(state);

                let interval =
                    crate::presentation::constants::time::TOKEN_REFRESH_INTERVAL.as_millis() as u32;
                let _ = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::SetTimer(
                        Some(hwnd),
                        crate::presentation::constants::timer::ONEDRIVE_PERSONAL_TOKEN_REFRESH_TIMER_ID,
                        interval,
                        None,
                    )
                };
                log::info!("OneDrive Personal token refresh timer started after login");
            }
        }
    }

    fn on_gd_login_success(hwnd: HWND, state_ptr: *mut WindowState) {
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            let auth_opt = state.services.google_drive_auth_service.clone();
            if let Some(auth) = auth_opt {
                use crate::infrastructure::google_drive_filesystem::GoogleDriveFileSystem;
                use std::sync::Arc;
                state
                    .services
                    .cloud_fs
                    .set_google_drive(Some(Arc::new(GoogleDriveFileSystem::new(auth.clone()))));
                PaneController::update_ui_state(state);
                // GD ルートノードの子ロードとペインナビゲーション
                {
                    use crate::domain::virtual_path::VirtualPath;
                    let gd_root = VirtualPath::GoogleDrive {
                        segments: vec![("root".into(), "Google Drive".into())],
                    };
                    if let Some(h_gd) =
                        TreeController::find_tree_item_by_virtual_path(state, &gd_root)
                    {
                        let path = gd_root.to_path_buf();
                        TreeController::populate_tree_children(state, hwnd, h_gd, &path);
                    }
                    // アドレスバー履歴からのペンディングナビゲーションがあればそこへ、なければ GD ルート
                    let nav_target = state
                        .ui
                        .tree_view_state
                        .pending_cloud_nav
                        .take()
                        .filter(|p| matches!(p, VirtualPath::GoogleDrive { .. }))
                        .unwrap_or(gd_root);
                    let active_idx = state.ui.pane_manager.active_pane_index;
                    // 描画・ツリー同期は handle_list_dir_complete に集約。
                    PaneController::navigate_to_path(state, hwnd, active_idx, nav_target, None);
                }
                use crate::presentation::windows::window_state::LayoutController;
                LayoutController::restore_active_pane_focus(state);

                let interval =
                    crate::presentation::constants::time::TOKEN_REFRESH_INTERVAL.as_millis() as u32;
                let _ = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::SetTimer(
                        Some(hwnd),
                        crate::presentation::constants::timer::GOOGLE_DRIVE_TOKEN_REFRESH_TIMER_ID,
                        interval,
                        None,
                    )
                };
                log::info!("Google Drive token refresh timer started after login");
            }
        }
    }

    fn on_dropbox_login_success(hwnd: HWND, state_ptr: *mut WindowState) {
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            let auth_opt = state.services.dropbox_auth_service.clone();
            if let Some(auth) = auth_opt {
                use crate::infrastructure::dropbox_filesystem::DropboxFileSystem;
                use std::sync::Arc;
                state
                    .services
                    .cloud_fs
                    .set_dropbox(Some(Arc::new(DropboxFileSystem::new(auth.clone()))));
                PaneController::update_ui_state(state);
                // Dropbox ルートのペンディングナビゲーション
                let nav_target = state
                    .ui
                    .tree_view_state
                    .pending_cloud_nav
                    .take()
                    .filter(|p| p.is_dropbox())
                    .unwrap_or(crate::domain::virtual_path::VirtualPath::Dropbox {
                        url: "https://www.dropbox.com/home".to_string(),
                    });
                let active_idx = state.ui.pane_manager.active_pane_index;
                // 描画・ツリー同期は handle_list_dir_complete に集約。
                PaneController::navigate_to_path(state, hwnd, active_idx, nav_target, None);
                use crate::presentation::windows::window_state::LayoutController;
                LayoutController::restore_active_pane_focus(state);

                let interval =
                    crate::presentation::constants::time::TOKEN_REFRESH_INTERVAL.as_millis() as u32;
                let _ = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::SetTimer(
                        Some(hwnd),
                        crate::presentation::constants::timer::DROPBOX_TOKEN_REFRESH_TIMER_ID,
                        interval,
                        None,
                    )
                };
                log::info!("Dropbox token refresh timer started after login");
            }
        }
    }

    fn on_box_login_success(hwnd: HWND, state_ptr: *mut WindowState) {
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            let auth_opt = state.services.box_auth_service.clone();
            if let Some(auth) = auth_opt {
                use crate::infrastructure::box_filesystem::BoxFileSystem;
                use std::sync::Arc;
                state
                    .services
                    .cloud_fs
                    .set_box_storage(Some(Arc::new(BoxFileSystem::new(auth.clone()))));
                PaneController::update_ui_state(state);
                // Box ルートノードの子ロードとペインナビゲーション
                {
                    use crate::domain::virtual_path::VirtualPath;
                    let box_root = VirtualPath::Box {
                        segments: vec![("0".into(), "Box".into())],
                    };
                    if let Some(h_box) =
                        TreeController::find_tree_item_by_virtual_path(state, &box_root)
                    {
                        let path = box_root.to_path_buf();
                        TreeController::populate_tree_children(state, hwnd, h_box, &path);
                    }
                    // アドレスバー履歴からのペンディングナビゲーションがあればそこへ、なければ Box ルート
                    let nav_target = state
                        .ui
                        .tree_view_state
                        .pending_cloud_nav
                        .take()
                        .filter(|p| matches!(p, VirtualPath::Box { .. }))
                        .unwrap_or(box_root);
                    let active_idx = state.ui.pane_manager.active_pane_index;
                    // 描画・ツリー同期は handle_list_dir_complete に集約。
                    PaneController::navigate_to_path(state, hwnd, active_idx, nav_target, None);
                }
                use crate::presentation::windows::window_state::LayoutController;
                LayoutController::restore_active_pane_focus(state);

                let interval =
                    crate::presentation::constants::time::TOKEN_REFRESH_INTERVAL.as_millis() as u32;
                let _ = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::SetTimer(
                        Some(hwnd),
                        crate::presentation::constants::timer::BOX_TOKEN_REFRESH_TIMER_ID,
                        interval,
                        None,
                    )
                };
                log::info!("Box token refresh timer started after login");
            }
        }
    }

    fn on_tab_selected(
        hwnd: HWND,
        state_ptr: *mut WindowState,
        pane_idx: usize,
        new_tab_index: usize,
    ) {
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };

            if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_idx) {
                let active_tab_index = pane.active_tab_index;
                if new_tab_index < pane.tabs.len() && new_tab_index != active_tab_index {
                    if let Some(lv) = &pane.active_tab().list_view {
                        lv.set_visible(false);
                    }
                    pane.active_tab_index = new_tab_index;
                    if let Some(lv) = &pane.active_tab().list_view {
                        lv.set_visible(true);
                    }

                    state.ui.pane_manager.active_pane_index = pane_idx;

                    if let Err(e) = PaneController::refresh_pane(state, pane_idx, None) {
                        log::error!("Failed to refresh pane {}: {}", pane_idx, e);
                    }

                    // タブ切替でアクティブ URL が変わるため、列挙完了を待たず即時に全 Panel へ
                    // 通知する（キーボード Ctrl+PageUp/Down 経路と挙動を揃える）。
                    PanelHost::url_changed(state, hwnd);

                    // 切替後タブの表示フォルダーへ監視を張り替える (#536)。
                    PaneController::reattach_watcher(state, hwnd, pane_idx);

                    unsafe {
                        use crate::presentation::windows::window_state::LayoutController;
                        LayoutController::restore_active_pane_focus(state);

                        let mut rect = windows::Win32::Foundation::RECT::default();
                        let _ =
                            windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rect);
                        crate::presentation::windows::main_window_layout::MainWindowLayout::layout(
                            hwnd,
                            state,
                            rect.right - rect.left,
                            rect.bottom - rect.top,
                        );
                    }
                } else if pane_idx != state.ui.pane_manager.active_pane_index {
                    // 別ペインのタブをクリックしたときはアクティブペインだけ切り替える
                    state.ui.pane_manager.active_pane_index = pane_idx;
                    // ペイン切替もアクティブ URL の変更。全 Panel へ通知する。
                    PanelHost::url_changed(state, hwnd);
                    use crate::presentation::windows::window_state::LayoutController;
                    LayoutController::restore_active_pane_focus(state);
                }
            }
        }
    }

    fn on_settings_changed(hwnd: HWND, state_ptr: *mut WindowState) {
        if state_ptr.is_null() {
            return;
        }
        let state = unsafe { &mut *state_ptr };

        let config = if let Some(repo) = &state.services.config_repository {
            repo.load()
        } else {
            return;
        };

        // クラウドの有効/無効が変わったときだけツリールートを再構築する（#639）。
        // テーマ/フォント/言語のみの変更で毎回ツリーを畳まないよう、差分があるときに限る。
        {
            use crate::domain::virtual_path::VirtualPath;
            use crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH;
            use crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_ROOT_PATH;
            let item_map = &state.ui.tree_view_state.item_map;
            let any = |pred: &dyn Fn(&VirtualPath) -> bool| item_map.values().any(pred);
            let cur_sp = any(
                &|v| matches!(v, VirtualPath::Physical(p) if p.as_os_str() == SHAREPOINT_ROOT_PATH),
            );
            let cur_od = any(
                &|v| matches!(v, VirtualPath::Physical(p) if p.as_os_str() == ONEDRIVE_ROOT_PATH),
            );
            let cur_gd = any(&|v| matches!(v, VirtualPath::GoogleDrive { .. }));
            let cur_db = any(&|v| matches!(v, VirtualPath::Dropbox { .. }));
            let cur_box = any(&|v| matches!(v, VirtualPath::Box { .. }));
            let changed = cur_sp != config.sharepoint_enabled()
                || cur_od != config.onedrive_enabled()
                || cur_gd != config.google_drive_enabled()
                || cur_db != config.dropbox_enabled()
                || cur_box != config.box_enabled();
            if changed {
                use crate::presentation::windows::main_window_initializer::MainWindowInitializer;
                MainWindowInitializer::rebuild_tree_roots(state);
            }
        }

        // テーマ・フォントの即時反映
        let current_dpi = state.ui.theme_state.theme.dpi;
        let new_theme = crate::presentation::theme::Theme::new(&config.theme);
        state.ui.theme_state.theme = new_theme;
        state.ui.theme_state.update_dpi(current_dpi);
        use crate::presentation::windows::window_state::LayoutController;
        LayoutController::apply_theme_all(state, hwnd);

        // デュアルペイン切り替え
        let want_dual = config.window.is_dual_pane;
        let have_dual = state.ui.pane_manager.panes.len() > 1;
        if want_dual != have_dual {
            PaneController::set_dual_mode(state, want_dual, hwnd);
        }

        // ツリービュー切り替え
        let want_tree = config.window.show_tree_view;
        let have_tree = state.ui.layout_state.show_tree_view;
        if want_tree != have_tree {
            state.ui.layout_state.show_tree_view = want_tree;
            if !want_tree {
                state.ui.layout_state.last_focused_pane =
                    crate::presentation::windows::window_state::FocusedPane::ListView;
            }
        }

        // レイアウト再計算
        unsafe {
            let mut rect = windows::Win32::Foundation::RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rect);
            crate::presentation::windows::main_window_layout::MainWindowLayout::layout(
                hwnd,
                state,
                rect.right - rect.left,
                rect.bottom - rect.top,
            );
        }

        // ツリービューを表示した場合は現在パスと同期（同一 URL でも強制再同期）
        if want_tree && !have_tree {
            PanelHost::reload(state, hwnd);
        } else if !want_tree {
            LayoutController::restore_active_pane_focus(state);
        }

        // 言語変更の即時反映
        let new_lang = config.language.clone();
        let old_lang = state.ui.theme_state.language.clone();
        if new_lang != old_lang {
            state.ui.theme_state.language = new_lang.clone();
            if let Err(e) = crate::infrastructure::i18n::change_language(new_lang) {
                log::error!("Failed to change language: {}", e);
            } else {
                // メニューの再構築
                unsafe {
                    use windows::Win32::UI::WindowsAndMessaging::{
                        DestroyMenu, DrawMenuBar, GetMenu,
                    };
                    let old_menu = GetMenu(hwnd);
                    if let Err(e) = crate::presentation::components::menu::create_menu(hwnd) {
                        log::error!("Failed to rebuild menu after language change: {}", e);
                    } else {
                        if !old_menu.0.is_null() {
                            let _ = DestroyMenu(old_menu);
                        }
                        let _ = DrawMenuBar(hwnd);
                    }
                }

                // ListView カラムヘッダーのテキストのみ更新（アイテムデータを破壊しない）
                for pane in state.ui.pane_manager.panes.iter() {
                    for tab in &pane.tabs {
                        if let Some(lv) = &tab.list_view {
                            lv.update_column_headers(&state.ui.theme_state.theme);
                        }
                    }
                }
            }
        }

        // Google Drive 認証情報（BYO）の即時反映。
        // client_id は config.toml、client_secret は DPAPI ストアから読み直し、
        // 実行中の AuthService の設定を差し替える（再起動不要）。
        if let Some(gd_auth) = state.services.google_drive_auth_service.clone() {
            let client_id = config
                .google_drive
                .as_ref()
                .and_then(|c| c.client_id.clone());
            let secret = crate::infrastructure::auth::dpapi_secret_store::DpapiSecretStore::with_key(
                crate::infrastructure::auth::dpapi_secret_store::SECRET_KEY_GOOGLE_DRIVE_CLIENT_SECRET,
            )
            .load()
            .unwrap_or(None);
            let new_config = crate::domain::auth::AuthConfig::for_google_drive(client_id, secret);

            // 資格情報が実際に変わったかを差し替え前に判定する。
            // 保存済みトークン / refresh token は旧 OAuth client に紐づくため、別 client に
            // 変更した場合は旧トークンのままだと Drive 操作や期限切れ後の refresh が失敗する。
            let (old_id, old_secret) = gd_auth.current_credentials();
            let credentials_changed =
                old_id != new_config.client_id || old_secret != new_config.client_secret;

            gd_auth.update_config(new_config);

            if credentials_changed {
                // 旧 credentials に紐づくセッション一式を破棄して再ログインを促す
                // （handle_gd_logout と同等のクリーンアップ）。
                if let Err(e) = gd_auth.logout() {
                    log::error!("Google Drive logout on credentials change failed: {e}");
                }
                let _ = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::KillTimer(
                        Some(hwnd),
                        crate::presentation::constants::timer::GOOGLE_DRIVE_TOKEN_REFRESH_TIMER_ID,
                    )
                };
                if let Some(sb) = &state.ui.ui_components.status_bar {
                    sb.set_part_text(3, "");
                }
                state.services.cloud_fs.set_google_drive(None);
                PaneController::update_status_bar(state);
                log::info!("Google Drive credentials changed; cleared session and stale token");
            }
        }

        // Box も同様に実行中の AuthService の設定を差し替える（再起動不要）。
        if let Some(box_auth) = state.services.box_auth_service.clone() {
            let client_id = config
                .box_storage
                .as_ref()
                .and_then(|c| c.client_id.clone());
            let secret =
                crate::infrastructure::auth::dpapi_secret_store::DpapiSecretStore::with_key(
                    crate::infrastructure::auth::dpapi_secret_store::SECRET_KEY_BOX_CLIENT_SECRET,
                )
                .load()
                .unwrap_or(None);
            let new_config = crate::domain::auth::AuthConfig::for_box(client_id, secret);

            let (old_id, old_secret) = box_auth.current_credentials();
            let credentials_changed =
                old_id != new_config.client_id || old_secret != new_config.client_secret;

            box_auth.update_config(new_config);

            if credentials_changed {
                if let Err(e) = box_auth.logout() {
                    log::error!("Box logout on credentials change failed: {e}");
                }
                let _ = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::KillTimer(
                        Some(hwnd),
                        crate::presentation::constants::timer::BOX_TOKEN_REFRESH_TIMER_ID,
                    )
                };
                state.services.cloud_fs.set_box_storage(None);
                PaneController::update_status_bar(state);
                log::info!("Box credentials changed; cleared session and stale token");
            }
        }

        // 設定変更を全 Panel へ通知する（Dolphin の Panel::readSettings 相当の足場）。
        PanelHost::refresh_settings(state, hwnd);
    }

    None
}
