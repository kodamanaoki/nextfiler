//! ツリービュー（オーナードロー統一ビュー `ItemListView` の tree モード）からの `WM_NOTIFY`
//! カスタム通知 `ILVN_*` を処理する。#480 Phase G-3 でネイティブ TreeView の `TVN_*` / `NM_*`
//! 通知から全面置換した。
//!
//! - `ILVN_TREE_SELECTION_CHANGED`（ネイティブの `TVN_SELCHANGEDW` 相当）: 選択ノードへナビゲート。
//!   クラウドルート/プレースホルダーは未ログイン時にログイン確認を表示する。
//! - `ILVN_EXPAND_NEEDED`（`TVN_ITEMEXPANDINGW` 相当）: 展開された未ロードノードの子を遅延 populate。
//! - `ILVN_GOT_FOCUS`（`NM_SETFOCUS` 相当）: 最後にフォーカスしたペインをツリーとして記録。
//! - `ILVN_VIEWPORT_CHANGED`（スクロール/リサイズ）: 可視ノードのアイコンをロール解決ジョブで投入。
//! - `ILVN_TREE_EXPANSION_CHANGED`（展開/折りたたみ）: ツリー監視の再追従＋可視ノードの投入。
//! - `ILVN_DROP`: 内部 D&D（#587）のドロップ確定。転送を投入する。
//! - `ILVN_RENAME_COMMIT`: その場編集（#1050）の確定。改名ジョブ経路へ流す。
//! - `ILVN_MIDDLE_CLICK`: 中クリックされたノードをバックグラウンドの新規タブで開く（#1418）。
//! - `ILVN_TREE_MODIFIER_CLICK`: `Alt+クリック` で新規タブ、`Ctrl+クリック` でもう一方の
//!   ペインへ（#1468）。
//! - `ILVN_BACKSPACE`（`LVN_KEYDOWN`(VK_BACK) 相当）: 選択ノードの親へ移動（#656）。
//!   ツリー選択のロック中（#1898）は親ノードへ選択だけ移す。
//! - `ILVN_ITEM_ACTIVATED`（Enter）: ロック中（#1898）だけ選択ノードへナビゲート。
//!   ロック中は `ILVN_TREE_SELECTION_CHANGED` がナビゲートしない。

use crate::domain::auth::ServiceType;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::itemviews::item_list_view::{
    ILVN_BACKSPACE, ILVN_DROP, ILVN_EXPAND_NEEDED, ILVN_GOT_FOCUS, ILVN_ITEM_ACTIVATED,
    ILVN_MIDDLE_CLICK, ILVN_RENAME_COMMIT, ILVN_TREE_EXPANSION_CHANGED, ILVN_TREE_MODIFIER_CLICK,
    ILVN_TREE_SELECTION_CHANGED, ILVN_VIEWPORT_CHANGED,
};
use crate::presentation::windows::main_window::app_message::{
    CloudLoginRequest, PendingAfterLogin,
};
use crate::presentation::windows::window_state::tree_controller::{
    ONEDRIVE_BUSINESS_PATH, ONEDRIVE_PERSONAL_PATH,
};
use crate::presentation::windows::window_state::tree_view_state::OneDrivePending;
use crate::presentation::windows::window_state::{NavigationController, StatusUiController};
use crate::presentation::windows::window_state::{SearchController, TreeController, WindowState};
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
        // 二段ストロークの 2 打目待ち（#1351）はフォーカスを得たビューへ持ち越さない。
        crate::presentation::windows::window_state::KeyPrefixController::cancel(state);
        state.ui.layout_state.last_focused_pane =
            crate::presentation::windows::window_state::FocusedPane::TreeView;
        if let Some(tv) = &state.ui.tree_view_state.view {
            state.ui.last_focused_hwnd = Some(tv.get_handle());
        }
        // 操作対象はフォーカスのあるペインで決まる（#677）。ツリーへ移った時点で対象は
        // ツリーの選択ノードへ変わるため、選択そのものが動いていなくてもボタン可否を
        // 計算し直す。選択変化の通知だけに頼ると、既に選択済みのノードへフォーカスを
        // 移しただけのときに可否が古いまま残る。
        StatusUiController::update_command_states(state);
        Some(LRESULT(0))
    } else if code == ILVN_EXPAND_NEEDED {
        handle_expand_needed(state, window);
        Some(LRESULT(0))
    } else if code == ILVN_TREE_EXPANSION_CHANGED {
        // 監視 watcher の再追従 (#537) と可視ノードのロール解決投入 (#1104)。
        TreeController::on_tree_expansion_changed(state, window);
        Some(LRESULT(0))
    } else if code == ILVN_VIEWPORT_CHANGED {
        // スクロール/リサイズで可視範囲が変わった。新たに可視になったノードのアイコンを
        // ロール解決ジョブで投入し、範囲外の in-flight はキャンセルする (#477)。
        TreeController::submit_role_resolves_for_visible_tree_nodes(state);
        Some(LRESULT(0))
    } else if code == ILVN_DROP {
        handle_drop(state, window);
        Some(LRESULT(0))
    } else if code == ILVN_RENAME_COMMIT {
        handle_rename_commit(state, window);
        Some(LRESULT(0))
    } else if code == ILVN_MIDDLE_CLICK {
        handle_middle_click(state, window);
        Some(LRESULT(0))
    } else if code == ILVN_TREE_MODIFIER_CLICK {
        handle_modifier_click(state, window);
        Some(LRESULT(0))
    } else if code == ILVN_ITEM_ACTIVATED {
        // Enter（#1898）。通常時は選択の時点で移動済みなので何もしない。ロック中は選択が
        // ナビゲーションを駆動しないので、ここが選択ノードへ移動する唯一の口になる。
        if TreeController::is_locked(state) {
            navigate_to_selected_node(state, window);
        }
        Some(LRESULT(0))
    } else if code == ILVN_BACKSPACE && TreeController::is_locked(state) {
        // ロック中（#1898）は「選ぶが開かない」に揃え、ツリー上の親ノードへ選択だけ移す。
        // 親は `VirtualPath::parent` ではなくツリー構造の親——セクション直下（ピン留め等）の
        // ノードはパスの親とツリーの親が別物で、パスの親はツリーに居ないことがある。
        // トップノード（親なし）では何もしない。プログラム的選択なので選択変化の通知は
        // 出ず、コマンド可否だけ追随させる。絞り込み中（#1447）でも親は表示外にならない
        // ——表示中のノードの祖先は必ず残る（`TreeItemModel` の `has_shown_child`）。
        if let Some(tv) = &state.ui.tree_view_state.view
            && let Some(parent) = tv.selected_node().and_then(|n| tv.node_parent(n))
        {
            tv.select_node(parent);
            StatusUiController::update_command_states(state);
        }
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
            let active_idx = state.ui.pane_manager.active_pane_index();
            NavigationController::navigate_to_path(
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

/// 中クリック（`ILVN_MIDDLE_CLICK`、#1418）。カーソル下のノードを**アクティブペインの**
/// バックグラウンド新規タブで開く。
///
/// ツリーは選択を動かさない（`ILVN_TREE_SELECTION_CHANGED` を伴わない）ので、対象は選択ノード
/// ではなくビューが控えた**中クリックされたノード**。ハイライトを動かさずに何枚でも開ける。
///
/// 一覧側（`listview_notify_handler::handle_middle_click`）と違い合成リスティングの除外が要らない
/// ——ツリーは `item_map` に確定した `VirtualPath` を持っており、項目名から join して導出する
/// 段が無いため。開く先はツリーが左クリックでナビゲートするのと同じパスになる。
fn handle_middle_click(state: &mut WindowState, window: windows::Win32::Foundation::HWND) {
    let Some(node) = state
        .ui
        .tree_view_state
        .view
        .as_ref()
        .and_then(|tv| tv.take_pending_middle_click_node())
    else {
        return;
    };
    open_node_in_background_tab(state, window, node);
}

/// 修飾キー付き左クリック（`ILVN_TREE_MODIFIER_CLICK`、#1468）。押されたノードを
/// `Alt` なら**アクティブペインの**バックグラウンド新規タブ、`Ctrl` なら**もう一方のペイン**で
/// 開く。
///
/// 中クリック（[`handle_middle_click`]）と同じく、対象は選択ノードではなくビューが控えた
/// **押されたノード**——修飾キー付きのクリックは選択を動かさないので、選択ノードから引くと
/// 押していない場所が開く。
///
/// `Alt` の側は中クリックと同じ [`open_node_in_background_tab`] へ合流する。押し方が違うだけで
/// 「そのフォルダーを背景タブへ」は同じ操作なので、設定 `new_tab_find_existing`（#1712）や
/// 遅延ロードの規約が片方だけ違う、という分岐を作らない。
fn handle_modifier_click(state: &mut WindowState, window: windows::Win32::Foundation::HWND) {
    use crate::presentation::itemviews::item_list_view::ModifierClickAction;

    let Some((node, action)) = state
        .ui
        .tree_view_state
        .view
        .as_ref()
        .and_then(|tv| tv.take_pending_modifier_click_node())
    else {
        return;
    };
    match action {
        ModifierClickAction::BackgroundTab => open_node_in_background_tab(state, window, node),
        ModifierClickAction::OtherPane => {
            let Some(path) = state.ui.tree_view_state.item_map.get(&node).cloned() else {
                return;
            };
            // 単一ペイン表示のときに 2 ペインを作るのは合流点の責務（#1496）。押した側から
            // 見ると「開き先が無いなら作られる」だけで、ここに分岐は要らない。
            NavigationController::open_path_in_other_pane(state, window, path);
        }
    }
}

/// ノード `node` の指すフォルダーを、アクティブペインのバックグラウンド新規タブで開く。
/// 中クリック（#1418）と `Alt+クリック`（#1468）の共通経路。
fn open_node_in_background_tab(
    state: &mut WindowState,
    window: windows::Win32::Foundation::HWND,
    node: usize,
) {
    let Some(path) = state.ui.tree_view_state.item_map.get(&node).cloned() else {
        return;
    };
    let pane_index = state.ui.pane_manager.active_pane_index();
    unsafe {
        crate::presentation::keyboard::tab_ops::open_path_in_background_tab(
            state, window, pane_index, path,
        );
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

/// ツリーのインラインリネーム（#1050）の確定（`ILVN_RENAME_COMMIT`）。ビューから
/// `(ノードハンドル, 新しい名前)` を引き取り、ダイアログ経路と同じ改名ジョブ投入（Undo 登録
/// 込み）へ流す。
fn handle_rename_commit(state: &mut WindowState, window: windows::Win32::Foundation::HWND) {
    let Some((node, new_name)) = state
        .ui
        .tree_view_state
        .view
        .as_ref()
        .and_then(|tv| tv.take_pending_rename_node())
    else {
        return;
    };
    crate::presentation::windows::window_state::FileOperationController::commit_inline_rename_tree(
        state, window, node, new_name,
    );
}

/// 選択ノードへナビゲートする。コンテナ/クラウドルートはナビせずログイン確認等を行う。
fn handle_selection_changed(state: &mut WindowState, window: windows::Win32::Foundation::HWND) {
    if state.ui.tree_view_state.ignore_selection_change {
        return;
    }
    // ロック中（#1898）は選択を動かしてもナビゲートしない。対象（＝選択ノード）は変わった
    // ので、コマンド可否（疑似ノードでは名前の変更が立たない等）だけ追随させる。通常時は
    // 移動先の列挙完了がこれを担うが、ロック中は移動が起きないので自分で呼ぶ。
    if TreeController::is_locked(state) {
        StatusUiController::update_command_states(state);
        return;
    }
    navigate_to_selected_node(state, window);
}

/// 選択ノードへアクティブペインをナビゲートする。通常時の選択変化と、ロック中の Enter
/// （#1898）が共有する。未ログインのクラウドノードではログイン確認を出して移動しない。
fn navigate_to_selected_node(state: &mut WindowState, window: windows::Win32::Foundation::HWND) {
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

    let active_idx = state.ui.pane_manager.active_pane_index();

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
                .auth_services
                .get(ServiceType::SharePoint)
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
    if let VirtualPath::PCloud { .. } = &vpath
        && confirm_pcloud_login_if_needed(state, window)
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

    // UNC の共有ルートでも SMB の下ごしらえ（`preflight_unc`）は**掛けない**（#1489）。選択の
    // 変化は矢印キーで通り過ぎるだけでも起き、未接続の共有ごとに到達性の判定（最大で予算ぶん）と
    // 接続が UI スレッドで走り、資格情報の要る共有では通過するたびに接続ダイアログが出る。
    // 列挙は背景ジョブなので、繋がらなければ一覧のエラーになるだけ。資格情報の入力は一覧の
    // 行を開く（Enter / ダブルクリック）かアドレスバーから。

    // item_map から VirtualPath を直接使用することで表示名（name）が保持される。
    // 描画・履歴登録は handle_list_dir_complete に集約。
    if state.ui.search_state.is_searching {
        SearchController::end_search(state, window);
    }
    NavigationController::navigate_to_path(state, window, active_idx, vpath, None);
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

/// SharePoint / OneDrive の各ルートで未ログインならログイン確認ダイアログを**投函**し、確認時は
/// ログインフローを起動する（#1957）。
///
/// 訊くかどうかの門番（未認証か）はここに残し、訊く以降は
/// [`AuthenticationOrchestrator::confirm_and_login`] が受け持つ。`MessageBoxW` も OS の中で
/// 投函済みの `AppMessage` を同じスレッドの `wnd_proc` へ配送するので、`&mut WindowState` を
/// 握ったまま出すと排他参照が重なる。
pub(crate) fn confirm_login_if_needed(
    state: &WindowState,
    window: windows::Win32::Foundation::HWND,
    target: LoginTarget,
) {
    use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;

    let request = login_request(target);
    let authed = state
        .services
        .auth_services
        .get(request.auth_service)
        .as_ref()
        .and_then(|a| a.is_authenticated().ok())
        .unwrap_or(false);
    if authed {
        return;
    }
    AuthenticationOrchestrator::post_login_confirm(window, request);
}

/// [`LoginTarget`] からログイン確認の要求を組む（#1957）。
///
/// **`auth_service` と `login_service` が食い違うのは OneDrive Business だけ**——`AuthService`
/// は `OneDriveBusiness` の鍵で引き、認証そのものは SharePoint として走らせる（`AppMessage::
/// LoginSuccess(OneDriveBusiness)` は来ない、という `app_messages.rs` 側の前提と対）。
/// 引数の並びで取り違えても型では落ちないので、対応は
/// [`the_login_request_keeps_the_business_split`] が直に固定する。
///
/// [`the_login_request_keeps_the_business_split`]: tests::the_login_request_keeps_the_business_split
fn login_request(target: LoginTarget) -> CloudLoginRequest {
    match target {
        LoginTarget::SharePointRoot => CloudLoginRequest {
            auth_service: ServiceType::SharePoint,
            login_service: ServiceType::SharePoint,
            label: "SharePoint".to_string(),
            log_name: "SharePoint/OneDrive Business",
            pending: PendingAfterLogin::SharepointRootExpand,
        },
        LoginTarget::OneDrivePersonal => CloudLoginRequest {
            auth_service: ServiceType::OneDrivePersonal,
            login_service: ServiceType::OneDrivePersonal,
            label: "OneDrive Personal".to_string(),
            log_name: "OneDrive Personal",
            pending: PendingAfterLogin::OneDrive(OneDrivePending::Personal),
        },
        LoginTarget::OneDriveBusiness => CloudLoginRequest {
            auth_service: ServiceType::OneDriveBusiness,
            login_service: ServiceType::SharePoint,
            label: "OneDrive Business".to_string(),
            log_name: "SharePoint/OneDrive Business",
            pending: PendingAfterLogin::OneDrive(OneDrivePending::Business),
        },
    }
}

/// Dropbox ルートで未ログインならログイン確認を投函し、確認時はログインフローを起動する。
/// 未ログイン（ナビゲートすべきでない）なら `true` を返す。
pub(crate) fn confirm_dropbox_login_if_needed(
    state: &WindowState,
    window: windows::Win32::Foundation::HWND,
) -> bool {
    use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
    use crate::presentation::windows::main_window::app_message::PendingAfterLogin;

    let is_authed = state
        .services
        .auth_services
        .get(ServiceType::Dropbox)
        .as_ref()
        .and_then(|a| a.is_authenticated().ok())
        .unwrap_or(false);
    if is_authed {
        return false;
    }
    AuthenticationOrchestrator::post_login_confirm(
        window,
        CloudLoginRequest {
            auth_service: ServiceType::Dropbox,
            login_service: ServiceType::Dropbox,
            label: "Dropbox".to_string(),
            log_name: "Dropbox",
            pending: PendingAfterLogin::None,
        },
    );
    true
}

/// pCloud ルートで未ログインならログイン確認を投函し、確認時はログインフローを起動する（#2534）。
/// 未ログイン（ナビゲートすべきでない）なら `true` を返す。資格情報の登録は要らないので、
/// Box のような未構成の案内は無く Dropbox と同じ形（認証状態で判定）。
pub(crate) fn confirm_pcloud_login_if_needed(
    state: &WindowState,
    window: windows::Win32::Foundation::HWND,
) -> bool {
    use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
    use crate::presentation::windows::main_window::app_message::PendingAfterLogin;

    let is_authed = state
        .services
        .auth_services
        .get(ServiceType::PCloud)
        .as_ref()
        .and_then(|a| a.is_authenticated().ok())
        .unwrap_or(false);
    if is_authed {
        return false;
    }
    AuthenticationOrchestrator::post_login_confirm(
        window,
        CloudLoginRequest {
            auth_service: ServiceType::PCloud,
            login_service: ServiceType::PCloud,
            label: "pCloud".to_string(),
            log_name: "pCloud",
            pending: PendingAfterLogin::None,
        },
    );
    true
}

/// Google Drive ルートで未ログインならログイン確認を投函し、確認時はログインフローを起動する。
/// 未ログイン（ナビゲートすべきでない）なら `true` を返す。展開時 (`populate_tree_children`) の
/// 挙動と揃えるため、未ログイン判定は `cloud_fs.google_drive()` の有無で行う。
pub(crate) fn confirm_google_drive_login_if_needed(
    state: &WindowState,
    window: windows::Win32::Foundation::HWND,
) -> bool {
    use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
    use crate::presentation::windows::main_window::app_message::PendingAfterLogin;

    if state.services.cloud_fs.google_drive().is_some() {
        return false;
    }
    AuthenticationOrchestrator::post_login_confirm(
        window,
        CloudLoginRequest {
            auth_service: ServiceType::GoogleDrive,
            login_service: ServiceType::GoogleDrive,
            label: "Google Drive".to_string(),
            log_name: "Google Drive",
            pending: PendingAfterLogin::None,
        },
    );
    true
}

/// Box ルートで未ログインならログイン確認を投函し、確認時はログインフローを起動する。
/// 未ログイン（ナビゲートすべきでない）なら `true` を返す。展開時 (`populate_tree_children`) の
/// 挙動と揃えるため、未ログイン判定は `cloud_fs.box_storage()` の有無で行う。
pub(crate) fn confirm_box_login_if_needed(
    state: &WindowState,
    window: windows::Win32::Foundation::HWND,
) -> bool {
    use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
    use crate::presentation::windows::main_window::app_message::PendingAfterLogin;

    if state.services.cloud_fs.box_storage().is_some() {
        return false;
    }
    AuthenticationOrchestrator::post_login_confirm(
        window,
        CloudLoginRequest {
            auth_service: ServiceType::Box,
            login_service: ServiceType::Box,
            label: "Box".to_string(),
            log_name: "Box",
            pending: PendingAfterLogin::None,
        },
    );
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use crate::tests::mocks::MockTreeView;
    use std::path::PathBuf;
    use windows::Win32::Foundation::HWND;

    /// ログイン確認の要求で、**`AuthService` を引く鍵と認証を走らせる種別が別**であることを
    /// 固定する（#1957）。
    ///
    /// 食い違うのは OneDrive Business だけ——`AuthService` は `OneDriveBusiness` の鍵で引き、
    /// 認証そのものは SharePoint として走る。どちらも `ServiceType` なので、
    /// [`login_request`] の 2 つを取り違えても**型では落ちない**。取り違えると
    /// `AppMessage::LoginSuccess(OneDriveBusiness)` が飛び、`app_messages.rs` の
    /// 「SharePoint のログインが Business を兼ねる」前提が崩れて、承諾したのに何も開かない。
    ///
    /// ラベル（ダイアログ本文）とログ名も**別物**なので併せて見る。SharePoint ルートは
    /// 「SharePoint」と訊きながらログ名は "SharePoint/OneDrive Business" である。
    #[test]
    fn the_login_request_keeps_the_business_split() {
        let sp = login_request(LoginTarget::SharePointRoot);
        assert_eq!(sp.auth_service, ServiceType::SharePoint);
        assert_eq!(sp.login_service, ServiceType::SharePoint);
        assert_eq!(sp.label, "SharePoint");
        assert_eq!(sp.log_name, "SharePoint/OneDrive Business");
        assert!(matches!(
            sp.pending,
            PendingAfterLogin::SharepointRootExpand
        ));

        let personal = login_request(LoginTarget::OneDrivePersonal);
        assert_eq!(personal.auth_service, ServiceType::OneDrivePersonal);
        assert_eq!(personal.login_service, ServiceType::OneDrivePersonal);
        assert_eq!(personal.label, "OneDrive Personal");
        assert!(matches!(
            personal.pending,
            PendingAfterLogin::OneDrive(OneDrivePending::Personal)
        ));

        let business = login_request(LoginTarget::OneDriveBusiness);
        assert_eq!(
            business.auth_service,
            ServiceType::OneDriveBusiness,
            "`AuthService` は Business の鍵で引く"
        );
        assert_eq!(
            business.login_service,
            ServiceType::SharePoint,
            "認証は SharePoint として走らせる（`LoginSuccess(OneDriveBusiness)` は来ない）"
        );
        assert_eq!(business.label, "OneDrive Business");
        assert!(matches!(
            business.pending,
            PendingAfterLogin::OneDrive(OneDrivePending::Business)
        ));
    }

    /// ノード 0 = `C:\dir` のツリーを据え、中クリックの保留値を仕込む。
    fn setup(pending: Option<usize>) -> WindowState {
        let mut state = create_test_state();
        let node = FileItem::new(
            "dir".to_string(),
            PathBuf::from(r"C:\dir"),
            FileType::Directory,
            0,
            None,
            0,
        );
        let tv = MockTreeView::new(vec![node]);
        *tv.pending_middle_click.lock().unwrap() = pending;
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(0, VirtualPath::Physical(PathBuf::from(r"C:\dir")));
        state
    }

    fn send_middle_click(state: &mut WindowState) {
        unsafe {
            handle(
                state,
                HWND(std::ptr::null_mut()),
                LPARAM(0),
                std::ptr::null(),
                ILVN_MIDDLE_CLICK,
            );
        }
    }

    /// ツリーの中クリックはアクティブペインへバックグラウンドの新規タブを開く（#1418）。
    /// **対象は選択ノードではなく中クリックされたノード**——ツリーは中クリックで選択を
    /// 動かさないので、選択を見ると常にハイライト行が開いてしまう。
    #[test]
    fn middle_clicking_a_node_opens_a_background_tab_in_the_active_pane() {
        let mut state = setup(Some(0));
        // 選択は別のところ（未選択）のまま。中クリックしたノードが開くことを見る。
        assert_eq!(
            state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .and_then(|tv| tv.selected_node()),
            None,
            "前提: 中クリックは選択を動かさない"
        );

        send_middle_click(&mut state);

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            2,
            "アクティブペインにタブが 1 枚増えるべき"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].tabs[1]
                .navigator
                .get_current_path(),
            &VirtualPath::Physical(PathBuf::from(r"C:\dir")),
            "増えたタブは `item_map` のパスを指すべき"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            0,
            "表示中のタブは切り替わらない"
        );
    }

    /// 行に当たらなかった中クリック（保留値が無い）では何も起きない。
    #[test]
    fn middle_click_without_a_target_node_opens_nothing() {
        let mut state = setup(None);

        send_middle_click(&mut state);

        assert_eq!(state.ui.pane_manager.panes[0].tabs.len(), 1);
    }

    /// ツリー選択のロック（#1898）の通知側の規約。ツリーは `C:\dir`（ノード 0）の下に
    /// `C:\dir\sub` を 1 つ持ち、`sub` を選んだ状態から始める。
    mod tree_lock {
        use super::*;
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::presentation::windows::window_state::tree_view_state::NodeHandle;

        const SUB: &str = r"C:\dir\sub";

        /// 返り値: `(state, 列挙要求の受け口, sub のノード)`。
        fn setup_locked(
            locked: bool,
        ) -> (
            WindowState,
            std::sync::mpsc::Receiver<VirtualPath>,
            NodeHandle,
        ) {
            let mut state = setup(None);
            let sub = {
                let tv = state.ui.tree_view_state.view.as_ref().unwrap();
                tv.expand_node(0);
                let kids = tv.set_children(
                    0,
                    vec![FileItem::new(
                        "sub".to_string(),
                        PathBuf::from(SUB),
                        FileType::Directory,
                        0,
                        None,
                        0,
                    )],
                );
                tv.select_node(kids[0]);
                kids[0]
            };
            state
                .ui
                .tree_view_state
                .item_map
                .insert(sub, VirtualPath::Physical(PathBuf::from(SUB)));
            state.ui.tree_view_state.locked = locked;
            let rx = attach_listing_job_manager(&mut state);
            (state, rx, sub)
        }

        fn send(state: &mut WindowState, code: u32) {
            let consumed = unsafe {
                handle(
                    state,
                    HWND(std::ptr::null_mut()),
                    LPARAM(0),
                    std::ptr::null(),
                    code,
                )
            };
            assert!(
                consumed.is_some(),
                "ツリーのハンドラーが消費すべき: {code:#x}"
            );
        }

        fn active_pane_moving(state: &WindowState) -> bool {
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some()
        }

        fn selected(state: &WindowState) -> Option<NodeHandle> {
            state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .and_then(|tv| tv.selected_node())
        }

        /// ロック中は選択が変わってもナビゲートしない。
        ///
        /// **落ちる条件**: `handle_selection_changed` のロック判定が無い。対照としてロック
        /// していなければ同じ通知で選択ノードへ移動することも見る。
        #[test]
        fn locked_tree_selection_does_not_navigate() {
            let (mut state, rx, _) = setup_locked(true);
            send(&mut state, ILVN_TREE_SELECTION_CHANGED);
            assert!(
                !active_pane_moving(&state),
                "ロック中はペインが動かないべき"
            );
            assert!(rx.try_recv().is_err(), "列挙要求も出ないべき");

            let (mut control, rx, _) = setup_locked(false);
            send(&mut control, ILVN_TREE_SELECTION_CHANGED);
            assert_eq!(
                rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                    .expect("対照: ロックしていなければ選択ノードへ移動する"),
                VirtualPath::Physical(PathBuf::from(SUB))
            );
            assert!(active_pane_moving(&control));
        }

        /// ロック中の Enter は選択ノードへ移動する。ロックが無ければ Enter は何もしない
        /// （選択の時点で移動済み。再ナビゲートは未ログインのクラウドで確認を出し直す）。
        ///
        /// **落ちる条件**: `ILVN_ITEM_ACTIVATED` を処理しない（ロック中に移動する口が消える）／
        /// ロックの有無を見ずに移動する。
        #[test]
        fn enter_on_locked_tree_opens_the_selected_node() {
            let (mut state, rx, _) = setup_locked(true);
            send(&mut state, ILVN_ITEM_ACTIVATED);
            assert_eq!(
                rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                    .expect("ロック中の Enter は選択ノードへの列挙を投入すべき"),
                VirtualPath::Physical(PathBuf::from(SUB))
            );
            assert!(active_pane_moving(&state));

            let (mut unlocked, rx, _) = setup_locked(false);
            send(&mut unlocked, ILVN_ITEM_ACTIVATED);
            assert!(
                !active_pane_moving(&unlocked),
                "ロックが無ければ Enter は何もしない"
            );
            assert!(rx.try_recv().is_err());
        }

        /// ロック中の BackSpace はツリー上の親ノードへ選択だけ移す。トップノードでは何もしない。
        ///
        /// **落ちる条件**: 従来どおり親フォルダーへナビゲートする／選択を動かさない。
        #[test]
        fn backspace_on_locked_tree_selects_the_parent_without_navigating() {
            let (mut state, rx, _) = setup_locked(true);

            send(&mut state, ILVN_BACKSPACE);
            assert_eq!(
                selected(&state),
                Some(0),
                "親ノード C:\\dir へ選択が移るべき"
            );
            assert!(!active_pane_moving(&state), "ナビゲートはしないべき");
            assert!(rx.try_recv().is_err());

            send(&mut state, ILVN_BACKSPACE);
            assert_eq!(selected(&state), Some(0), "トップノードでは何もしない");
            assert!(!active_pane_moving(&state));
        }
    }

    /// 修飾キークリック（#1468）。保留値は `(ノード, 意図)` の対で仕込む。
    mod modifier_click {
        use super::*;
        use crate::presentation::itemviews::item_list_view::ModifierClickAction;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, push_second_pane,
        };

        /// ノード 0 = `C:\dir` のツリーを据え、修飾キークリックの保留値を仕込む。
        fn setup_modifier(pending: Option<(usize, ModifierClickAction)>) -> WindowState {
            // `item_map` の中身は `setup` と同じでよい。ツリーだけ、修飾キークリックの保留値を
            // 積んだものへ据え直す（`Box<dyn TreeViewOperation>` へ入れた後は中を触れない）。
            let mut state = setup(None);
            let node = FileItem::new(
                "dir".to_string(),
                PathBuf::from(r"C:\dir"),
                FileType::Directory,
                0,
                None,
                0,
            );
            let tv = MockTreeView::new(vec![node]);
            *tv.pending_modifier_click.lock().unwrap() = pending;
            state.ui.tree_view_state.view = Some(Box::new(tv));
            state
        }

        fn send_modifier_click(state: &mut WindowState) {
            unsafe {
                handle(
                    state,
                    HWND(std::ptr::null_mut()),
                    LPARAM(0),
                    std::ptr::null(),
                    ILVN_TREE_MODIFIER_CLICK,
                );
            }
        }

        /// `Alt+クリック` は中クリックと同じくアクティブペインの**バックグラウンド**新規タブ。
        /// 表示中のタブは切り替わらない。
        #[test]
        fn alt_click_opens_a_background_tab_in_the_active_pane() {
            let mut state = setup_modifier(Some((0, ModifierClickAction::BackgroundTab)));

            send_modifier_click(&mut state);

            assert_eq!(
                state.ui.pane_manager.panes[0].tabs.len(),
                2,
                "アクティブペインにタブが 1 枚増えるべき"
            );
            assert_eq!(
                state.ui.pane_manager.panes[0].tabs[1]
                    .navigator
                    .get_current_path(),
                &VirtualPath::Physical(PathBuf::from(r"C:\dir")),
                "増えたタブは `item_map` のパスを指すべき"
            );
            assert_eq!(
                state.ui.pane_manager.panes[0].active_tab_index(),
                0,
                "表示中のタブは切り替わらない"
            );
        }

        /// `Ctrl+クリック` は**もう一方のペイン**が動く。アクティブペインはタブも表示先も
        /// 動かない（#869 / #1714 と同じ規約）。ここが逆になると、押した側の表示が飛ぶ。
        #[test]
        fn ctrl_click_navigates_the_other_pane() {
            let mut state = setup_modifier(Some((0, ModifierClickAction::OtherPane)));
            push_second_pane(&mut state);
            let rx = attach_listing_job_manager(&mut state);

            send_modifier_click(&mut state);

            let requested = rx
                .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .expect("逆ペインへの列挙要求が投入されるべき");
            assert_eq!(
                requested,
                VirtualPath::Physical(PathBuf::from(r"C:\dir")),
                "押したノードのパスへ遷移すべき"
            );
            assert!(
                state.ui.pane_manager.panes[1]
                    .active_tab()
                    .in_flight_listing
                    .is_some(),
                "逆ペインが動くべき"
            );
            assert!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .in_flight_listing
                    .is_none(),
                "アクティブペインは動かないべき"
            );
            assert_eq!(
                state.ui.pane_manager.panes[0].tabs.len(),
                1,
                "タブは増えないべき（新規タブは Alt 側）"
            );
        }

        /// 行に当たらなかった修飾キークリック（保留値が無い）では何も起きない。
        #[test]
        fn modifier_click_without_a_target_node_does_nothing() {
            let mut state = setup_modifier(None);
            push_second_pane(&mut state);
            let rx = attach_listing_job_manager(&mut state);

            send_modifier_click(&mut state);

            assert_eq!(state.ui.pane_manager.panes[0].tabs.len(), 1);
            assert!(rx.try_recv().is_err(), "逆ペインへの列挙要求も出ないべき");
        }
    }
}
