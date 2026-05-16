use super::KeyboardHandler;
use super::constants::*;
use crate::application::smb_connection_service::SmbConnectionService;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::smb_filesystem::SmbConnectionManager;
use crate::presentation::components::specs::{AddressBarOperation, TreeViewOperation};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::smb_connect_dialog::SmbConnectDialog;
use crate::presentation::windows::window_state::tree_controller::TreeController;
use crate::presentation::windows::window_state::{LayoutController, PaneController, WindowState};
use std::path::PathBuf;
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, VK_ESCAPE, VK_HOME, VK_RETURN, VK_SPACE, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{GetParent, IsChild};

impl KeyboardHandler {
    pub fn handle_navigation(
        state: &mut WindowState,
        window: HWND,
        vkey: u16,
        shift_pressed: bool,
    ) -> Option<LRESULT> {
        match vkey {
            v if v == VK_RETURN.0 => Self::handle_return_key(state, window),
            v if v == VK_SPACE.0 => Self::handle_space_key(state),
            v if v == VK_HOME.0 => Self::handle_home_key(state),
            KEY_L if shift_pressed => Self::handle_shift_l_key(state, window),
            KEY_L => Self::handle_l_key(state, window),
            KEY_BACKSLASH => Self::handle_backslash_key(state, window),
            v if v == VK_TAB.0 => Self::handle_tab_key(state),
            v if v == VK_ESCAPE.0 => Self::handle_escape_key(state, window),
            _ => None,
        }
    }

    fn handle_return_key(state: &mut WindowState, window: HWND) -> Option<LRESULT> {
        let mut path_to_navigate = None;

        if let Some(ab) = &state.ui.ui_components.address_bar {
            let ab_hwnd = ab.get_handle();
            let (focus_hwnd, _focus_parent) = unsafe {
                let f = GetFocus();
                (f, GetParent(f).unwrap_or_default())
            };
            let is_ab_child = unsafe { IsChild(ab_hwnd, focus_hwnd).as_bool() };

            if ab_hwnd == focus_hwnd || is_ab_child {
                path_to_navigate = Some(ab.get_path());
            }
        }

        if let Some(raw_path) = path_to_navigate {
            let path_str = Self::normalize_drive_letter_input(raw_path.trim_end_matches('/'));

            // UNCパス（\\server\share）の場合は SMB 接続チェックを行う
            if path_str.starts_with(r"\\") || path_str.starts_with("//") {
                let normalized = path_str.replace('/', "\\");
                let pb = PathBuf::from(&normalized);
                match SmbConnectionManager::parse_unc(&pb) {
                    None => {
                        // \\server のみで共有名なし
                        DialogHelper::show_error_message(
                            window,
                            &crate::fl!("unc-path-missing-share-title"),
                            &crate::fl!("unc-path-missing-share"),
                        );
                        return Some(LRESULT(0));
                    }
                    Some((server, share)) => {
                        if Self::ensure_smb_connected(window, state, &server, &share).is_err() {
                            return Some(LRESULT(0));
                        }
                    }
                }
            }

            let active_idx = state.ui.pane_manager.active_pane_index;
            let virtual_path = crate::domain::virtual_path::VirtualPath::from_string(&path_str);

            // Google Drive: 未ログイン時はログイン確認ダイアログを表示する
            if matches!(virtual_path, VirtualPath::GoogleDrive { .. })
                && state.services.google_drive_fs.is_none()
                && state.services.google_drive_auth_service.is_some()
            {
                if DialogHelper::show_login_confirm(window, "Google Drive")
                    && let Some(auth) = state.services.google_drive_auth_service.clone()
                {
                    state.ui.tree_view_state.pending_cloud_nav = Some(virtual_path);
                    use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
                    use crate::presentation::constants::msg::*;
                    use windows::Win32::UI::WindowsAndMessaging::WM_APP;
                    AuthenticationOrchestrator::run_login(
                        window.0 as isize,
                        state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                        auth,
                        "Google Drive",
                        WM_APP + WM_APP_OFFSET_GD_LOGIN_SUCCESS,
                        WM_APP + WM_APP_OFFSET_GD_LOGIN_ERROR,
                    );
                }
                return Some(LRESULT(0));
            }

            // 表示形式 "Google Drive/..." → GD VirtualPath に変換（ログイン済み・未済共通）
            let virtual_path = if matches!(virtual_path, VirtualPath::Physical(_))
                && state.services.google_drive_auth_service.is_some()
            {
                let gd_root = VirtualPath::GoogleDrive {
                    segments: vec![("root".into(), "Google Drive".into())],
                };
                let gd_root_display = gd_root.address_bar_path();
                let gd_prefix = format!("{}/", gd_root_display);
                if path_str == gd_root_display || path_str.starts_with(&gd_prefix) {
                    let gd_target = if path_str == gd_root_display {
                        gd_root.clone()
                    } else {
                        let tab = state.ui.pane_manager.panes[active_idx].active_tab();
                        let resolved = resolve_gd_display_path(
                            &path_str,
                            tab.navigator.get_current_path(),
                            &tab.current_items,
                        );
                        match resolved {
                            Some(vp) => vp,
                            None => {
                                DialogHelper::show_error_message(
                                    window,
                                    &crate::fl!("error-invalid-path-title"),
                                    &crate::fl!(
                                        "error-invalid-path",
                                        message = path_str.as_str()
                                    ),
                                );
                                return Some(LRESULT(0));
                            }
                        }
                    };
                    if state.services.google_drive_fs.is_none() {
                        if DialogHelper::show_login_confirm(window, "Google Drive")
                            && let Some(auth) = state.services.google_drive_auth_service.clone()
                        {
                            state.ui.tree_view_state.pending_cloud_nav = Some(gd_target);
                            use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
                            use crate::presentation::constants::msg::*;
                            use windows::Win32::UI::WindowsAndMessaging::WM_APP;
                            AuthenticationOrchestrator::run_login(
                                window.0 as isize,
                                state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                                auth,
                                "Google Drive",
                                WM_APP + WM_APP_OFFSET_GD_LOGIN_SUCCESS,
                                WM_APP + WM_APP_OFFSET_GD_LOGIN_ERROR,
                            );
                        }
                        return Some(LRESULT(0));
                    }
                    gd_target
                } else {
                    virtual_path
                }
            } else {
                virtual_path
            };

            match PaneController::set_path(state, active_idx, virtual_path) {
                Ok(items) => {
                    let nav_path = state.ui.pane_manager.panes[active_idx]
                        .active_tab()
                        .navigator
                        .get_current_path()
                        .display_path();
                    let display_path = state.ui.pane_manager.panes[active_idx]
                        .active_tab()
                        .navigator
                        .get_current_path()
                        .address_bar_path();

                    if let Some(ab) = &state.ui.ui_components.address_bar {
                        ab.add_history_display(&display_path, &nav_path);
                    }
                    state.services.history_manager.add_history(nav_path).ok();

                    // SharePoint ナビゲーション成功時: 登録フォルダーへ追加して永続化・ツリー更新
                    let current_path = state.ui.pane_manager.panes[active_idx]
                        .active_tab()
                        .navigator
                        .get_current_path()
                        .clone();
                    if let VirtualPath::SharePoint { ref url } = current_path {
                        let url_str = url.clone();
                        let already_registered = state
                            .services
                            .registered_folder_manager
                            .get()
                            .iter()
                            .any(|f| f.path == url_str);
                        if !already_registered {
                            state
                                .services
                                .registered_folder_manager
                                .add(url_str.clone());
                            if let Some(repo) = &state.services.config_repository {
                                let mut config = repo.load();
                                config.registered_folders =
                                    Some(state.services.registered_folder_manager.to_vec());
                                let _ = repo.save(&config);
                            }
                            TreeController::add_sharepoint_site_to_tree(state, &url_str);
                        }
                    }

                    let _ = PaneController::apply_items_to_active_pane(state, items, None);
                    TreeController::sync_tree_with_current_path(state, window);
                    if let Some(lv) = &state.ui.pane_manager.panes[active_idx]
                        .active_tab()
                        .list_view
                    {
                        lv.set_focus();
                    }
                }
                Err(e) => {
                    crate::presentation::error_notification::ErrorPresenter::show_error(
                        state.services.dialog_service.as_ref(),
                        Some(window),
                        &crate::fl!("error-path-not-found-title"),
                        &e,
                    );
                }
            }
            return Some(LRESULT(0));
        }
        None
    }

    fn handle_space_key(state: &mut WindowState) -> Option<LRESULT> {
        let active_idx = state.ui.pane_manager.active_pane_index;
        if let Some(lv) = &state.ui.pane_manager.panes[active_idx]
            .active_tab()
            .list_view
            && let Some(index) = lv.get_focused_item_index()
        {
            let is_parent_dir = state
                .ui
                .pane_manager
                .panes
                .get(active_idx)
                .and_then(|pane| pane.active_tab().current_items.get(index as usize))
                .map(|item| item.file_type == FileType::ParentDir)
                .unwrap_or(false);

            if !is_parent_dir {
                lv.toggle_selection(index);

                let next_index = index + 1;
                if next_index < lv.get_item_count() {
                    lv.remove_selection_and_focus(index);
                    lv.set_selected_item(next_index);
                    lv.ensure_visible(next_index);
                }
            }
        }
        Some(LRESULT(0))
    }

    fn handle_home_key(state: &mut WindowState) -> Option<LRESULT> {
        let active_idx = state.ui.pane_manager.active_pane_index;
        if let Some(lv) = &state.ui.pane_manager.panes[active_idx]
            .active_tab()
            .list_view
        {
            let count = lv.get_item_count();
            if count > 0 {
                let any_checked = lv.has_any_checked();
                lv.select_all(!any_checked);
            }
        }
        Some(LRESULT(0))
    }

    /// UNCパスへの接続を保証する。
    /// 未接続の場合、まず認証情報なしで自動接続を試みる。
    /// 認証エラー（ERROR_LOGON_FAILURE / ERROR_ACCESS_DENIED）の場合は接続ダイアログを表示する。
    /// 接続済みまたは接続成功時は `Ok(())`、接続不可またはキャンセル時は `Err(())` を返す。
    fn ensure_smb_connected(
        window: HWND,
        state: &mut WindowState,
        server: &str,
        share: &str,
    ) -> Result<(), ()> {
        if SmbConnectionManager::is_connected(server, share) {
            return Ok(());
        }

        // 認証情報なしで自動接続を試みる
        log::info!(
            "SMB auto-connect attempt (no credentials): \\\\{}\\{}",
            server,
            share
        );
        match SmbConnectionManager::connect(server, share, None) {
            Ok(()) => {
                log::info!("SMB auto-connect succeeded: \\\\{}\\{}", server, share);
                let result = crate::presentation::dialogs::smb_connect_dialog::SmbConnectResult {
                    server: server.to_string(),
                    share: share.to_string(),
                    credential: None,
                    save_credentials: false,
                };
                if let Err(e) = SmbConnectionService::add(&result) {
                    log::error!("Failed to persist SMB connection: {}", e);
                }
                return Ok(());
            }
            Err(crate::domain::error::AppError::SmbAuthError { .. })
            | Err(crate::domain::error::AppError::SmbConnectionError {
                win32_code: Some(5),
                ..
            })
            | Err(crate::domain::error::AppError::SmbConnectionError {
                win32_code: Some(67),
                ..
            }) => {
                // 認証が必要、または共有名が誤っている → 接続ダイアログへフォールスルー
                log::info!(
                    "SMB auto-connect requires credentials: \\\\{}\\{}",
                    server,
                    share
                );
            }
            Err(e) => {
                // ネットワーク到達不可・タイムアウト等、認証以外のエラー
                DialogHelper::show_error_message(
                    window,
                    &crate::fl!("smb-connect-dialog-title"),
                    &crate::fl!("unc-connect-failed", message = e.to_string()),
                );
                return Err(());
            }
        }

        // 接続ダイアログを表示
        let h_font = state.ui.theme_state.h_font.unwrap_or_default();
        let Some(connect_result) =
            SmbConnectDialog::show(window, h_font, Some(server), Some(share))
        else {
            return Err(());
        };
        match SmbConnectionManager::connect(
            &connect_result.server,
            &connect_result.share,
            connect_result.credential.as_ref(),
        ) {
            Ok(()) => {
                if let Err(e) = SmbConnectionService::add(&connect_result) {
                    log::error!("Failed to persist SMB connection: {}", e);
                }
                Ok(())
            }
            Err(e) => {
                DialogHelper::show_error_message(
                    window,
                    &crate::fl!("smb-connect-dialog-title"),
                    &crate::fl!("unc-connect-failed", message = e.to_string()),
                );
                Err(())
            }
        }
    }

    fn normalize_drive_letter_input(input: &str) -> String {
        let trimmed = input.trim();
        // "C" または "c" -> "C:\"
        if trimmed.len() == 1
            && trimmed
                .chars()
                .next()
                .map(|c| c.is_ascii_alphabetic())
                .unwrap_or(false)
        {
            return format!("{}:\\", trimmed.to_uppercase());
        }
        // "C:" または "c:" -> "C:\"
        if trimmed.len() == 2 {
            let mut chars = trimmed.chars();
            if let (Some(letter), Some(colon)) = (chars.next(), chars.next())
                && letter.is_ascii_alphabetic()
                && colon == ':'
            {
                return format!("{}:\\", letter.to_uppercase());
            }
        }
        input.to_string()
    }

    fn handle_l_key(state: &mut WindowState, window: HWND) -> Option<LRESULT> {
        let active_idx = state.ui.pane_manager.active_pane_index;
        let current_path_str = state.ui.pane_manager.panes[active_idx]
            .active_tab()
            .navigator
            .get_current_path()
            .to_string_lossy();
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            window,
            state.services.history_manager.clone(),
            state.services.registered_folder_manager.clone(),
        );
        if let Some(raw_path) = dialog
            .show(
                &crate::fl!("op-goto-title"),
                &current_path_str,
                state
                    .services
                    .history_manager
                    .get_history()
                    .unwrap_or_default(),
                state.ui.theme_state.ui_font.unwrap_or_default(),
            )
            .unwrap_or_else(|e| {
                log::error!("FileOperationDialog::show failed: {}", e);
                None
            })
        {
            let target_path = Self::normalize_drive_letter_input(&raw_path);

            // UNCパス（\\server\share）の場合は SMB 接続チェックを行う
            if target_path.starts_with(r"\\") || target_path.starts_with("//") {
                let normalized = target_path.replace('/', "\\");
                let pb = PathBuf::from(&normalized);
                match SmbConnectionManager::parse_unc(&pb) {
                    None => {
                        DialogHelper::show_error_message(
                            window,
                            &crate::fl!("unc-path-missing-share-title"),
                            &crate::fl!("unc-path-missing-share"),
                        );
                        LayoutController::restore_active_pane_focus(state);
                        return Some(LRESULT(0));
                    }
                    Some((server, share)) => {
                        if Self::ensure_smb_connected(window, state, &server, &share).is_err() {
                            LayoutController::restore_active_pane_focus(state);
                            return Some(LRESULT(0));
                        }
                    }
                }
            }

            let virtual_path = {
                let candidate = crate::domain::virtual_path::VirtualPath::from_string(&target_path);
                if matches!(
                    candidate,
                    crate::domain::virtual_path::VirtualPath::Physical(_)
                ) {
                    let path_buf = PathBuf::from(&target_path);
                    if path_buf.is_relative() {
                        state.ui.pane_manager.panes[active_idx]
                            .active_tab()
                            .navigator
                            .get_current_path()
                            .join(&path_buf.to_string_lossy())
                    } else {
                        candidate
                    }
                } else {
                    candidate
                }
            };

            match PaneController::set_path(state, active_idx, virtual_path) {
                Ok(items) => {
                    let nav_path = state.ui.pane_manager.panes[active_idx]
                        .active_tab()
                        .navigator
                        .get_current_path()
                        .display_path();
                    let display_path = state.ui.pane_manager.panes[active_idx]
                        .active_tab()
                        .navigator
                        .get_current_path()
                        .address_bar_path();

                    state
                        .services
                        .history_manager
                        .add_history(nav_path.clone())
                        .ok();
                    if let Some(ab) = &state.ui.ui_components.address_bar {
                        ab.add_history_display(&display_path, &nav_path);
                    }

                    let _ = PaneController::apply_items_to_active_pane(state, items, None);
                    if let Some(lv) = &state.ui.pane_manager.panes[active_idx]
                        .active_tab()
                        .list_view
                    {
                        lv.set_focus();
                    }
                }
                Err(e) => {
                    crate::presentation::error_notification::ErrorPresenter::show_error(
                        state.services.dialog_service.as_ref(),
                        Some(window),
                        &crate::fl!("error-path-not-found-title"),
                        &e,
                    );
                }
            }
        }
        LayoutController::restore_active_pane_focus(state);
        Some(LRESULT(0))
    }

    fn handle_shift_l_key(state: &mut WindowState, window: HWND) -> Option<LRESULT> {
        let manager = state.services.registered_folder_manager.clone();
        let h_font = state.ui.theme_state.h_font.unwrap_or_default();
        let (nav_path, changed) = state
            .services
            .dialog_service
            .show_registered_folder_dialog(window, manager, h_font, None);

        if changed {
            crate::presentation::windows::window_state::LayoutController::save_config(state, None);
        }

        if let Some(path_str) = nav_path {
            let path = crate::domain::virtual_path::VirtualPath::from_string(&path_str);
            let active_idx = state.ui.pane_manager.active_pane_index;
            match PaneController::set_path(state, active_idx, path) {
                Ok(items) => {
                    let _ = PaneController::apply_items_to_active_pane(state, items, Some(""));
                }
                Err(e) => {
                    crate::presentation::error_notification::ErrorPresenter::show_error(
                        state.services.dialog_service.as_ref(),
                        Some(window),
                        &crate::fl!("error-path-not-found-title"),
                        &e,
                    );
                }
            }
        }

        LayoutController::restore_active_pane_focus(state);
        Some(LRESULT(0))
    }

    fn handle_backslash_key(state: &mut WindowState, window: HWND) -> Option<LRESULT> {
        let active_idx = state.ui.pane_manager.active_pane_index;
        let current_path = state.ui.pane_manager.panes[active_idx]
            .active_tab()
            .navigator
            .get_current_path();
        let physical = match &current_path {
            crate::domain::virtual_path::VirtualPath::Physical(p) => Some(p),
            crate::domain::virtual_path::VirtualPath::Archive { archive_path, .. } => {
                Some(archive_path)
            }
            _ => None,
        };
        if let Some(p) = physical
            && let Some(root_path) = p.ancestors().last()
        {
            let root_buf = root_path.to_path_buf();
            let virtual_root = crate::domain::virtual_path::VirtualPath::from_physical(root_buf);
            match PaneController::set_path(state, active_idx, virtual_root) {
                Ok(items) => {
                    let _ = PaneController::apply_items_to_active_pane(state, items, Some(""));
                    TreeController::sync_tree_with_current_path(state, window);
                    if let Some(lv) = &state.ui.pane_manager.panes[active_idx]
                        .active_tab()
                        .list_view
                    {
                        lv.set_focus();
                    }
                }
                Err(e) => {
                    crate::presentation::error_notification::ErrorPresenter::show_error(
                        state.services.dialog_service.as_ref(),
                        Some(window),
                        &crate::fl!("error-path-not-found-title"),
                        &e,
                    );
                }
            }
        }
        Some(LRESULT(0))
    }

    fn handle_tab_key(state: &mut WindowState) -> Option<LRESULT> {
        // アドレスバーにフォーカスがあるか確認
        let is_ab_focus = if let Some(ab) = &state.ui.ui_components.address_bar {
            let focus_hwnd = unsafe { GetFocus() };
            let ab_hwnd = ab.get_handle();
            focus_hwnd == ab_hwnd || unsafe { IsChild(ab_hwnd, focus_hwnd).as_bool() }
        } else {
            false
        };

        if is_ab_focus {
            // アドレスバーからの Tab は「直前のビューへの復帰」
            if let Some(last_hwnd) = state.ui.last_focused_hwnd {
                unsafe {
                    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
                    let _ = SetFocus(Some(last_hwnd));
                }
                return Some(LRESULT(0));
            }
        }

        // フォーカス位置の判定 (通常時のペイン切り替え)
        let focus_hwnd = unsafe { GetFocus() };
        let mut is_tree_focused = state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .map(|tv| focus_hwnd == tv.get_handle())
            .unwrap_or(false);

        // リストビューにフォーカスがあるか確認
        let mut current_pane_index = None;
        for (i, pane) in state.ui.pane_manager.panes.iter().enumerate() {
            if let Some(lv) = &pane.active_tab().list_view
                && focus_hwnd == lv.get_handle()
            {
                current_pane_index = Some(i);
                break;
            }
        }

        // 何もフォーカスされていない場合や、他のコントロール（アドレスバー等）の場合は
        // TreeViewが表示されていればTreeViewから、そうでなければPane 0から開始するとみなす
        if !is_tree_focused && current_pane_index.is_none() {
            if state.ui.layout_state.show_tree_view && state.ui.tree_view_state.view.is_some() {
                is_tree_focused = true;
            } else {
                current_pane_index = Some(state.ui.pane_manager.panes.len() - 1); // 次へ進むと 0 になるように
            }
        }

        // 次のフォーカス先を決定
        if is_tree_focused {
            // Tree -> Pane 0 (if valid)
            if !state.ui.pane_manager.panes.is_empty() {
                state.ui.pane_manager.active_pane_index = 0;
                // Trigger UI update to refresh address bar and list view
                PaneController::update_ui_state(state);
                if let Some(lv) = &state.ui.pane_manager.panes[0].active_tab().list_view {
                    lv.set_focus();
                }
            }
        } else if let Some(idx) = current_pane_index {
            // Pane N -> Pane N+1 or Tree
            let next_idx = idx + 1;
            if next_idx < state.ui.pane_manager.panes.len() {
                // Go to next pane
                state.ui.pane_manager.active_pane_index = next_idx;
                // Trigger UI update to refresh address bar and list view
                PaneController::update_ui_state(state);
                if let Some(lv) = &state.ui.pane_manager.panes[next_idx].active_tab().list_view {
                    lv.set_focus();
                }
            } else {
                // End of panes -> TreeView (if shown) or loop to Pane 0
                if state.ui.layout_state.show_tree_view && state.ui.tree_view_state.view.is_some() {
                    if let Some(tv) = &state.ui.tree_view_state.view {
                        tv.set_focus();
                    }
                } else {
                    // Loop to Pane 0
                    state.ui.pane_manager.active_pane_index = 0;
                    PaneController::update_ui_state(state);
                    if let Some(lv) = &state.ui.pane_manager.panes[0].active_tab().list_view {
                        lv.set_focus();
                    }
                }
            }
        }

        Some(LRESULT(0))
    }

    fn handle_escape_key(state: &mut WindowState, window: HWND) -> Option<LRESULT> {
        // アドレスバーにフォーカスがあるか確認
        let is_ab_focus = if let Some(ab) = &state.ui.ui_components.address_bar {
            let focus_hwnd = unsafe { GetFocus() };
            let ab_hwnd = ab.get_handle();
            focus_hwnd == ab_hwnd || unsafe { IsChild(ab_hwnd, focus_hwnd).as_bool() }
        } else {
            false
        };

        if is_ab_focus {
            // アドレスバーからの Escape は終了確認
            if state.services.dialog_service.show_confirm_dialog(
                Some(window),
                &crate::fl!("confirmation-title"),
                &crate::fl!("exit-confirmation-message"),
            ) {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(window);
                }
            } else {
                // 「いいえ」の場合、アドレスバーにフォーカスを戻す
                if let Some(ab) = &state.ui.ui_components.address_bar {
                    ab.set_focus();
                }
            }
            return Some(LRESULT(0));
        }

        if state.services.dialog_service.show_confirm_dialog(
            Some(window),
            &crate::fl!("confirmation-title"),
            &crate::fl!("exit-confirmation-message"),
        ) {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(window);
            }
        }
        Some(LRESULT(0))
    }
}

/// 表示形式パス ("Google Drive/ABC") を、現在ペインの情報だけで GD VirtualPath に解決する。
///
/// - 完全一致: current_path をそのまま返す
/// - 祖先パス: current_path の segments を切り詰めて返す
/// - 直接子パス: current_items から一致する FileItem の ID を使って返す
/// - 解決不能: None（呼び出し元が gd_root にフォールバック）
fn resolve_gd_display_path(
    path_str: &str,
    current_path: &VirtualPath,
    current_items: &[FileItem],
) -> Option<VirtualPath> {
    let VirtualPath::GoogleDrive {
        segments: current_segs,
    } = current_path
    else {
        return None;
    };

    // 完全一致
    if current_path.address_bar_path() == path_str {
        return Some(current_path.clone());
    }

    // 祖先パス: target の "/" 区切り数が current より少ない
    let target_depth = path_str.split('/').count();
    if target_depth < current_segs.len() {
        let candidate = VirtualPath::GoogleDrive {
            segments: current_segs[..target_depth].to_vec(),
        };
        if candidate.address_bar_path() == path_str {
            return Some(candidate);
        }
    }

    // 直接子パス: current_display + "/" で始まり、さらに "/" を含まない
    let current_display = current_path.address_bar_path();
    let gd_prefix = format!("{}/", current_display);
    if let Some(child_name) = path_str.strip_prefix(&gd_prefix)
        && !child_name.contains('/')
        && let Some(item) = current_items.iter().find(|i| i.name == child_name)
    {
        let raw_path = item.path.to_string_lossy();
        let child_id = raw_path
            .strip_prefix("gdrive://")
            .unwrap_or(&raw_path)
            .to_string();
        let mut new_segs = current_segs.clone();
        new_segs.push((child_id, child_name.to_string()));
        return Some(VirtualPath::GoogleDrive { segments: new_segs });
    }

    None
}
