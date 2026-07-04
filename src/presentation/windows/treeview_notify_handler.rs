//! ツリービュー（オーナードロー統一ビュー `ItemListView` の tree モード）からの `WM_NOTIFY`
//! カスタム通知 `ILVN_*` を処理する。#480 Phase G-3 でネイティブ TreeView の `TVN_*` / `NM_*`
//! 通知から全面置換した。
//!
//! - `ILVN_TREE_SELECTION_CHANGED`（ネイティブの `TVN_SELCHANGEDW` 相当）: 選択ノードへナビゲート。
//!   クラウドルート/プレースホルダーは未ログイン時にログイン確認を表示する。
//! - `ILVN_EXPAND_NEEDED`（`TVN_ITEMEXPANDINGW` 相当）: 展開された未ロードノードの子を遅延 populate。
//! - `ILVN_GOT_FOCUS`（`NM_SETFOCUS` 相当）: 最後にフォーカスしたペインをツリーとして記録。
//! - `ILVN_VIEWPORT_CHANGED`（スクロール/リサイズ）: 可視ノードのアイコンをロール解決ジョブで投入。

use crate::domain::virtual_path::VirtualPath;
use crate::presentation::itemviews::item_list_view::{
    ILVN_BACKSPACE, ILVN_DROP, ILVN_EXPAND_NEEDED, ILVN_GOT_FOCUS, ILVN_TREE_EXPANSION_CHANGED,
    ILVN_TREE_SELECTION_CHANGED, ILVN_VIEWPORT_CHANGED,
};
use crate::presentation::windows::window_state::tree_controller::{
    ONEDRIVE_BUSINESS_PATH, ONEDRIVE_PERSONAL_PATH,
};
use crate::presentation::windows::window_state::tree_view_state::OneDrivePending;
use crate::presentation::windows::window_state::{
    PaneController, SearchController, TreeController, WindowState,
};
use windows::Win32::Foundation::{LPARAM, LRESULT};
use windows::Win32::UI::Controls::NMHDR;

/// # Safety
///
/// This function is unsafe because it handles Win32 notifications and raw pointer operations.
pub unsafe fn handle(
    state: &mut WindowState,
    window: windows::Win32::Foundation::HWND,
    _lparam: LPARAM,
    _nmhdr: *const NMHDR,
    code: u32,
) -> Option<LRESULT> {
    if code == ILVN_TREE_SELECTION_CHANGED {
        handle_selection_changed(state, window);
        Some(LRESULT(0))
    } else if code == ILVN_GOT_FOCUS {
        state.ui.layout_state.last_focused_pane =
            crate::presentation::windows::window_state::FocusedPane::TreeView;
        if let Some(tv) = &state.ui.tree_view_state.view {
            state.ui.last_focused_hwnd = Some(tv.get_handle());
        }
        Some(LRESULT(0))
    } else if code == ILVN_EXPAND_NEEDED {
        handle_expand_needed(state, window);
        Some(LRESULT(0))
    } else if code == ILVN_TREE_EXPANSION_CHANGED {
        // 展開/折りたたみでツリー監視 watcher を再追従させる（折りたたみで停止）(#537)。
        TreeController::reconcile_tree_watchers(state, window);
        Some(LRESULT(0))
    } else if code == ILVN_VIEWPORT_CHANGED {
        // スクロール/リサイズで可視範囲が変わった。新たに可視になったノードのアイコンを
        // ロール解決ジョブで投入し、範囲外の in-flight はキャンセルする (#477)。
        TreeController::submit_role_resolves_for_visible_tree_nodes(state);
        Some(LRESULT(0))
    } else if code == ILVN_DROP {
        handle_drop(state, window);
        Some(LRESULT(0))
    } else if code == ILVN_BACKSPACE {
        // ツリーフォーカス時の BackSpace はハイライト中の選択ノードの親へ移動する（#656）。
        // current_path 基準ではなく選択ノード基準にすることで、未認証クラウドノード選択
        // （ログイン確認だけで navigate しない）等で current_path と選択が乖離していても、
        // ユーザーが見ているノードから正しく遡れる。親が無いトップノード（ホーム/ドライブ/
        // ネットワーク/ごみ箱, cloud:// 見出し）では何もしない。
        if let Some(selected) = TreeController::get_tree_selected_vpath(state)
            && let Some(parent) = selected.parent()
        {
            let active_idx = state.ui.pane_manager.active_pane_index;
            PaneController::navigate_to_path(
                state,
                window,
                active_idx,
                parent,
                selected.file_name(),
            );
        }
        Some(LRESULT(0))
    } else {
        None
    }
}

/// 内部 D&D（#587）のドロップ確定（`ILVN_DROP`、ツリーがソース）。ツリービューから確定情報を
/// 引き取り、転送を投入する。
fn handle_drop(state: &mut WindowState, window: windows::Win32::Foundation::HWND) {
    let Some(drop) = state
        .ui
        .tree_view_state
        .view
        .as_ref()
        .and_then(|tv| tv.take_pending_drop())
    else {
        return;
    };
    crate::presentation::windows::window_state::FileOperationController::handle_internal_drop(
        state, window, drop,
    );
}

/// 選択ノードへナビゲートする。コンテナ/クラウドルートはナビせずログイン確認等を行う。
fn handle_selection_changed(state: &mut WindowState, window: windows::Win32::Foundation::HWND) {
    if state.ui.tree_view_state.ignore_selection_change {
        return;
    }
    let Some(node) = state
        .ui
        .tree_view_state
        .view
        .as_ref()
        .and_then(|tv| tv.selected_node())
    else {
        return;
    };
    let Some(vpath) = state.ui.tree_view_state.item_map.get(&node).cloned() else {
        return;
    };

    let active_idx = state.ui.pane_manager.active_pane_index;

    // クラウドルート/プレースホルダーは未ログイン時にログイン確認を表示する。
    if let VirtualPath::Physical(p) = &vpath {
        let s = p.to_string_lossy();
        // sharepoint-root:// / sharepoint-site:// は疑似 FS で登録サイト/ライブラリを
        // ListView に列挙する（#609）。トップノードは登録サイト＋デフォルトサイトの
        // ライブラリ、サイトノードはそのサイトのドキュメントライブラリを表示する。
        // 認証済みなら return せず末尾の navigate_to_path に流す。未認証時は従来どおり
        // ログイン確認ダイアログを出して return する。
        // onedrive-root:// も同様に疑似 FS で Personal/Business を列挙する（#608）。
        if s == "sharepoint-root://" || s.starts_with("sharepoint-site://") {
            let is_authed = state
                .services
                .auth_service
                .as_ref()
                .and_then(|a| a.is_authenticated().ok())
                .unwrap_or(false);
            if !is_authed {
                confirm_login_if_needed(state, window, LoginTarget::SharePointRoot);
                return;
            }
            // 認証済み: fall through して navigate_to_path で ListView へ列挙する。
        }
        if s == ONEDRIVE_PERSONAL_PATH {
            confirm_login_if_needed(state, window, LoginTarget::OneDrivePersonal);
            return;
        }
        if s == ONEDRIVE_BUSINESS_PATH {
            confirm_login_if_needed(state, window, LoginTarget::OneDriveBusiness);
            return;
        }
    }
    if let VirtualPath::Dropbox { .. } = &vpath
        && confirm_dropbox_login_if_needed(state, window)
    {
        return;
    }
    if let VirtualPath::GoogleDrive { .. } = &vpath
        && confirm_google_drive_login_if_needed(state, window)
    {
        return;
    }
    if let VirtualPath::Box { .. } = &vpath
        && confirm_box_login_if_needed(state, window)
    {
        return;
    }

    // item_map から VirtualPath を直接使用することで表示名（name）が保持される。
    // 描画・履歴登録は handle_list_dir_complete に集約。
    if state.ui.search_state.is_searching {
        SearchController::end_search(state, window);
    }
    PaneController::navigate_to_path(state, window, active_idx, vpath, None);
}

/// 展開された未ロードノードの子を遅延 populate する。
fn handle_expand_needed(state: &mut WindowState, window: windows::Win32::Foundation::HWND) {
    let Some(node) = state
        .ui
        .tree_view_state
        .view
        .as_ref()
        .and_then(|tv| tv.take_pending_expand())
    else {
        return;
    };
    let Some(vpath) = state.ui.tree_view_state.item_map.get(&node).cloned() else {
        return;
    };
    let path_buf = vpath.to_path_buf();
    TreeController::populate_tree_children(state, window, node, &path_buf);
}

/// ログイン確認の対象種別。
pub(crate) enum LoginTarget {
    SharePointRoot,
    OneDrivePersonal,
    OneDriveBusiness,
}

/// SharePoint / OneDrive の各ルートで未ログインならログイン確認ダイアログを表示し、確認時は
/// ログインフローを起動する。
pub(crate) fn confirm_login_if_needed(
    state: &mut WindowState,
    window: windows::Win32::Foundation::HWND,
    target: LoginTarget,
) {
    use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
    use crate::presentation::constants::msg::*;
    use windows::Win32::UI::WindowsAndMessaging::WM_APP;

    let font = state.ui.theme_state.h_font.unwrap_or_default().0 as isize;
    let hwnd_raw = window.0 as isize;

    match target {
        LoginTarget::SharePointRoot => {
            let is_authed = state
                .services
                .auth_service
                .as_ref()
                .and_then(|a| a.is_authenticated().ok())
                .unwrap_or(false);
            if is_authed {
                return;
            }
            let confirmed =
                crate::presentation::dialogs::dialog_helper::DialogHelper::show_login_confirm(
                    window,
                    "SharePoint",
                );
            if confirmed && let Some(auth) = state.services.auth_service.clone() {
                state.ui.tree_view_state.pending_sharepoint_root_expand = true;
                AuthenticationOrchestrator::run_login(
                    hwnd_raw,
                    font,
                    auth,
                    "SharePoint/OneDrive Business",
                    WM_APP + WM_APP_OFFSET_SP_LOGIN_SUCCESS,
                    WM_APP + WM_APP_OFFSET_SP_LOGIN_ERROR,
                );
            }
        }
        LoginTarget::OneDrivePersonal => {
            let is_authed = state
                .services
                .onedrive_personal_auth_service
                .as_ref()
                .and_then(|a| a.is_authenticated().ok())
                .unwrap_or(false);
            if is_authed {
                return;
            }
            let confirmed =
                crate::presentation::dialogs::dialog_helper::DialogHelper::show_login_confirm(
                    window,
                    "OneDrive Personal",
                );
            if confirmed && let Some(auth) = state.services.onedrive_personal_auth_service.clone() {
                state.ui.tree_view_state.pending_onedrive_nav = Some(OneDrivePending::Personal);
                AuthenticationOrchestrator::run_login(
                    hwnd_raw,
                    font,
                    auth,
                    "OneDrive Personal",
                    WM_APP + WM_APP_OFFSET_ODP_LOGIN_SUCCESS,
                    WM_APP + WM_APP_OFFSET_ODP_LOGIN_ERROR,
                );
            }
        }
        LoginTarget::OneDriveBusiness => {
            let is_authed = state
                .services
                .onedrive_business_auth_service
                .as_ref()
                .and_then(|a| a.is_authenticated().ok())
                .unwrap_or(false);
            if is_authed {
                return;
            }
            let confirmed =
                crate::presentation::dialogs::dialog_helper::DialogHelper::show_login_confirm(
                    window,
                    "OneDrive Business",
                );
            if confirmed && let Some(auth) = state.services.auth_service.clone() {
                state.ui.tree_view_state.pending_onedrive_nav = Some(OneDrivePending::Business);
                AuthenticationOrchestrator::run_login(
                    hwnd_raw,
                    font,
                    auth,
                    "SharePoint/OneDrive Business",
                    WM_APP + WM_APP_OFFSET_SP_LOGIN_SUCCESS,
                    WM_APP + WM_APP_OFFSET_SP_LOGIN_ERROR,
                );
            }
        }
    }
}

/// Dropbox ルートで未ログインならログイン確認を表示し、確認時はログインフローを起動する。
/// 未ログイン（ナビゲートすべきでない）なら `true` を返す。
pub(crate) fn confirm_dropbox_login_if_needed(
    state: &mut WindowState,
    window: windows::Win32::Foundation::HWND,
) -> bool {
    let is_authed = state
        .services
        .dropbox_auth_service
        .as_ref()
        .and_then(|a| a.is_authenticated().ok())
        .unwrap_or(false);
    if is_authed {
        return false;
    }
    let confirmed = crate::presentation::dialogs::dialog_helper::DialogHelper::show_login_confirm(
        window, "Dropbox",
    );
    if confirmed && let Some(auth) = state.services.dropbox_auth_service.clone() {
        use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
        use crate::presentation::constants::msg::*;
        use windows::Win32::UI::WindowsAndMessaging::WM_APP;
        AuthenticationOrchestrator::run_login(
            window.0 as isize,
            state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
            auth,
            "Dropbox",
            WM_APP + WM_APP_OFFSET_DROPBOX_LOGIN_SUCCESS,
            WM_APP + WM_APP_OFFSET_DROPBOX_LOGIN_ERROR,
        );
    }
    true
}

/// Google Drive ルートで未ログインならログイン確認を表示し、確認時はログインフローを起動する。
/// 未ログイン（ナビゲートすべきでない）なら `true` を返す。展開時 (`populate_tree_children`) の
/// 挙動と揃えるため、未ログイン判定は `cloud_fs.google_drive()` の有無で行う。
pub(crate) fn confirm_google_drive_login_if_needed(
    state: &mut WindowState,
    window: windows::Win32::Foundation::HWND,
) -> bool {
    if state.services.cloud_fs.google_drive().is_some() {
        return false;
    }
    let confirmed = crate::presentation::dialogs::dialog_helper::DialogHelper::show_login_confirm(
        window,
        "Google Drive",
    );
    if confirmed && let Some(auth) = state.services.google_drive_auth_service.clone() {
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
    true
}

/// Box ルートで未ログインならログイン確認を表示し、確認時はログインフローを起動する。
/// 未ログイン（ナビゲートすべきでない）なら `true` を返す。展開時 (`populate_tree_children`) の
/// 挙動と揃えるため、未ログイン判定は `cloud_fs.box_storage()` の有無で行う。
pub(crate) fn confirm_box_login_if_needed(
    state: &mut WindowState,
    window: windows::Win32::Foundation::HWND,
) -> bool {
    if state.services.cloud_fs.box_storage().is_some() {
        return false;
    }
    let confirmed = crate::presentation::dialogs::dialog_helper::DialogHelper::show_login_confirm(
        window, "Box",
    );
    if confirmed && let Some(auth) = state.services.box_auth_service.clone() {
        use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
        use crate::presentation::constants::msg::*;
        use windows::Win32::UI::WindowsAndMessaging::WM_APP;
        AuthenticationOrchestrator::run_login(
            window.0 as isize,
            state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
            auth,
            "Box",
            WM_APP + WM_APP_OFFSET_BOX_LOGIN_SUCCESS,
            WM_APP + WM_APP_OFFSET_BOX_LOGIN_ERROR,
        );
    }
    true
}
