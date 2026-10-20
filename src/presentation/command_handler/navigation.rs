use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::menu;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, PopupMenuKind, post_app_message,
};
use crate::presentation::windows::window_state::NavigationController;
use crate::presentation::windows::window_state::tab_set_menu::TabSetPurpose;
use crate::presentation::windows::window_state::{
    WindowState, file_execute_controller::FileExecuteController,
    search_controller::SearchController,
};
use windows::Win32::Foundation::{HWND, LRESULT};

pub struct NavigationHandler;

dispatch_commands! {
    /// 終了・ナビゲーション・タブ操作。
    NavigationHandler(window, state, id_val);

    // 新しいウィンドウ（#798）。アクティブタブの現在地を左ペインの 1 枚目にして建てる。
    // **建てるのは投函してから**——ここは `&mut WindowState` を握っている最中で、
    // `CreateWindowExW` が新しい窓の `WM_CREATE` からこの窓へ同期でメッセージを届ける
    // （`AppMessage::OpenWindow` の doc）。
    menu::IDM_FILE_NEW_WINDOW => {
        use crate::presentation::windows::window_state::startup_tabs::StartupTabs;
        let active_idx = state.ui.pane_manager.active_pane_index();
        let here = state.ui.pane_manager.panes[active_idx]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();
        crate::presentation::windows::main_window::app_message::post_app_message(
            window,
            crate::presentation::windows::main_window::app_message::AppMessage::OpenWindow(
                crate::presentation::windows::window_state::WindowOpen::Tabs(
                    StartupTabs::single(here),
                ),
            ),
        );
    }

    // 「終了」はプロセスを終える＝**全窓**を閉じる（#798）。この窓だけを閉じるのは
    // Esc の確認・×・Alt+F4 の側。トレイの「終了」と同じ合流点 `resident::quit_all`
    // （#1441）——終了の印を立ててから台帳の窓へ `WM_CLOSE` を**投函**する。ここは
    // `&mut WindowState` を握っている最中で、`DestroyWindow` を同期で呼ぶと `WM_DESTROY` が
    // この状態を `Box::from_raw` で落とす。台帳が空（テスト）でも自分は閉じる。
    menu::IDM_FILE_EXIT => {
        crate::presentation::windows::resident::quit_all(Some(window));
    }

    // ===== ナビゲーション（#878 キーボード束縛）=====
    // Goto（L）・ルート（\）は Enter の handle_return_key と経路を共有するため、
    // 実装はキーボードモジュール側に置き、ここからは委譲する。
    menu::IDM_NAV_GOTO => {
        crate::presentation::keyboard::KeyboardHandler::request_goto_dialog(window);
    }
    menu::IDM_NAV_ROOT => {
        crate::presentation::keyboard::KeyboardHandler::navigate_to_drive_root(state, window);
    }

    // ===== ナビゲーション履歴（#900）=====
    // 主な入口はマウスのサイドボタン（`WM_APPCOMMAND`、`main_window/input.rs`）。
    // 履歴が空なら `prepare_go_back` / `prepare_go_forward` が再列挙へフォールバックする。
    menu::IDM_NAV_BACK => {
        let active_idx = state.ui.pane_manager.active_pane_index();
        NavigationController::navigate_go_back(state, window, active_idx);
    }
    menu::IDM_NAV_FORWARD => {
        let active_idx = state.ui.pane_manager.active_pane_index();
        NavigationController::navigate_go_forward(state, window, active_idx);
    }
    // 場所へ移動（#1425）。タブ一覧と同じく Omnibar のモード切替で、モーダルループを持たない
    // ので `&mut WindowState` を握ったままここで開いてよい。
    menu::IDM_NAV_GO_TO_PLACE => {
        crate::presentation::windows::window_state::OmnibarController::activate_go(state, window);
    }
    // 履歴の一覧ポップアップ（#1389）。**開くのは投函してから**（#1725）——ここは
    // `&mut WindowState` を握っている最中で、ポップアップのモーダルループはその借用と重なる。
    menu::IDM_NAV_HISTORY_LIST => {
        crate::presentation::windows::main_window::app_message::post_app_message(
            window,
            crate::presentation::windows::main_window::app_message::AppMessage::ShowPopupMenu(
                crate::presentation::windows::main_window::app_message::PopupMenuKind::NavHistory,
            ),
        );
    }

    // ===== 前後の有効ドライブへの巡回（#1491）=====
    menu::IDM_NAV_PREV_DRIVE => {
        NavigationController::cycle_drive(state, window, false);
    }
    menu::IDM_NAV_NEXT_DRIVE => {
        NavigationController::cycle_drive(state, window, true);
    }

    // ===== 2 ペインのパス同期（#869）=====
    menu::IDM_PANE_SYNC_TO_OTHER => {
        NavigationController::sync_pane_path(state, window, true);
    }
    menu::IDM_PANE_SYNC_FROM_OTHER => {
        NavigationController::sync_pane_path(state, window, false);
    }

    // ===== 継続的パス同期（#1432）=====
    menu::IDM_VIEW_NAV_SYNC => {
        NavigationController::toggle_nav_sync(state, window);
    }

    // ===== 2 ペインの表示内容の交換（#1393）=====
    menu::IDM_PANE_SWAP => {
        NavigationController::swap_pane_paths(state, window);
    }

    // ===== カーソル位置のフォルダーをもう一方のペインで開く（#1496）=====
    menu::IDM_PANE_OPEN_IN_OTHER => {
        Self::open_focused_folder_in_other_pane(state, window);
    }

    // ===== 対ペインへのフォーカス一発切替（#1404）=====
    menu::IDM_PANE_FOCUS_OTHER => {
        let active = state.ui.pane_manager.active_pane_index();
        let other = if active == 0 { 1 } else { 0 };
        Self::focus_pane_command(state, other, window);
    }
    menu::IDM_PANE_FOCUS_LEFT => {
        Self::focus_pane_command(state, 0, window);
    }
    menu::IDM_PANE_FOCUS_RIGHT => {
        Self::focus_pane_command(state, 1, window);
    }

    // ===== タブ操作（#878 キーボード束縛）=====
    menu::IDM_TAB_NEW => {
        unsafe { crate::presentation::keyboard::tab_ops::open_new_tab(state, window) };
    }
    menu::IDM_TAB_CLOSE => {
        unsafe { crate::presentation::keyboard::tab_ops::close_active_tab(state, window) };
    }
    menu::IDM_TAB_PREV => {
        unsafe { crate::presentation::keyboard::tab_ops::switch_tab(state, window, false) };
    }
    menu::IDM_TAB_NEXT => {
        unsafe { crate::presentation::keyboard::tab_ops::switch_tab(state, window, true) };
    }
    menu::IDM_TAB_OPEN_IN_NEW_TAB => {
        Self::open_focused_folder_in_new_tab(state, window);
    }

    // ===== タブ操作の拡充（#1428）=====
    menu::IDM_TAB_DUPLICATE => {
        unsafe { crate::presentation::keyboard::tab_ops::duplicate_active_tab(state, window) };
    }
    menu::IDM_TAB_MOVE_TO_OTHER_PANE => {
        unsafe {
            crate::presentation::keyboard::tab_ops::transfer_active_tab(
                state,
                window,
                crate::presentation::keyboard::tab_ops::TransferMode::Move,
            )
        };
    }
    menu::IDM_TAB_COPY_TO_OTHER_PANE => {
        unsafe {
            crate::presentation::keyboard::tab_ops::transfer_active_tab(
                state,
                window,
                crate::presentation::keyboard::tab_ops::TransferMode::Copy,
            )
        };
    }
    menu::IDM_TAB_CLOSE_OTHERS => {
        unsafe {
            crate::presentation::keyboard::tab_ops::close_tabs_around_active(
                state,
                window,
                crate::presentation::keyboard::tab_ops::CloseRange::Others,
            )
        };
    }
    menu::IDM_TAB_CLOSE_LEFT => {
        unsafe {
            crate::presentation::keyboard::tab_ops::close_tabs_around_active(
                state,
                window,
                crate::presentation::keyboard::tab_ops::CloseRange::Left,
            )
        };
    }
    menu::IDM_TAB_CLOSE_RIGHT => {
        unsafe {
            crate::presentation::keyboard::tab_ops::close_tabs_around_active(
                state,
                window,
                crate::presentation::keyboard::tab_ops::CloseRange::Right,
            )
        };
    }
    menu::IDM_TAB_REOPEN_CLOSED => {
        unsafe {
            crate::presentation::keyboard::tab_ops::reopen_closed_tab_in_active_pane(state, window)
        };
    }
    // タブ一覧（#1392）。Omnibar のモード切替は同期でモーダルループを持たないので、
    // `&mut WindowState` を握ったままここで開いてよい（コマンドパレットの `:` と同じ）。
    menu::IDM_TAB_LIST => {
        crate::presentation::windows::window_state::OmnibarController::activate_tabs(state, window);
    }
    menu::IDM_TAB_MOVE_LEFT => {
        crate::presentation::keyboard::tab_ops::move_active_tab(state, false);
    }
    menu::IDM_TAB_MOVE_RIGHT => {
        crate::presentation::keyboard::tab_ops::move_active_tab(state, true);
    }
    // 番号選択は 0 起点へ直してから渡す（コマンド名の `1` は利用者から見た「1 番目」）。
    menu::IDM_TAB_SELECT_1 => {
        unsafe { crate::presentation::keyboard::tab_ops::select_tab_at(state, window, 0) };
    }
    menu::IDM_TAB_SELECT_2 => {
        unsafe { crate::presentation::keyboard::tab_ops::select_tab_at(state, window, 1) };
    }
    menu::IDM_TAB_SELECT_3 => {
        unsafe { crate::presentation::keyboard::tab_ops::select_tab_at(state, window, 2) };
    }
    menu::IDM_TAB_SELECT_4 => {
        unsafe { crate::presentation::keyboard::tab_ops::select_tab_at(state, window, 3) };
    }
    menu::IDM_TAB_SELECT_5 => {
        unsafe { crate::presentation::keyboard::tab_ops::select_tab_at(state, window, 4) };
    }
    menu::IDM_TAB_SELECT_6 => {
        unsafe { crate::presentation::keyboard::tab_ops::select_tab_at(state, window, 5) };
    }
    menu::IDM_TAB_SELECT_7 => {
        unsafe { crate::presentation::keyboard::tab_ops::select_tab_at(state, window, 6) };
    }
    menu::IDM_TAB_SELECT_8 => {
        unsafe { crate::presentation::keyboard::tab_ops::select_tab_at(state, window, 7) };
    }
    menu::IDM_TAB_SELECT_LAST => {
        unsafe { crate::presentation::keyboard::tab_ops::select_last_tab(state, window) };
    }
    // ===== タブロックのトグル（#1395）=====
    menu::IDM_TAB_TOGGLE_LOCK => {
        let pane_index = state.ui.pane_manager.active_pane_index();
        if let Some(tab_index) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|pane| pane.active_tab_index())
        {
            crate::presentation::keyboard::tab_ops::toggle_tab_lock(state, pane_index, tab_index);
        }
    }

    // ===== タブセット（#1396）=====
    // どの腕もダイアログ・ポップアップをここで直接開かない（#1940 / #1725）——
    // `&mut WindowState` を握っている最中で、モーダルループはその借用と重なる。
    menu::IDM_TAB_SET_SAVE => {
        post_app_message(window, AppMessage::ShowModalDialog(ModalDialogKind::TabSetSave));
    }
    menu::IDM_TAB_SET_OPEN => {
        post_app_message(window, AppMessage::ShowPopupMenu(PopupMenuKind::TabSet(TabSetPurpose::Open)));
    }
    menu::IDM_TAB_SET_APPEND => {
        post_app_message(window, AppMessage::ShowPopupMenu(PopupMenuKind::TabSet(TabSetPurpose::Append)));
    }
    menu::IDM_TAB_SET_DELETE => {
        post_app_message(window, AppMessage::ShowPopupMenu(PopupMenuKind::TabSet(TabSetPurpose::Delete)));
    }

    // ===== タブ名の変更（#1437）=====
    // ここでダイアログを直接開かない（#1940）——アクティブタブのパスだけを確定させ、
    // モーダル投函の配送先（`tab_ops::rename_tab`）で開く。
    menu::IDM_TAB_RENAME => {
        let pane_index = state.ui.pane_manager.active_pane_index();
        if let Some(path) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|pane| pane.tabs.get(pane.active_tab_index()))
            .map(|tab| tab.navigator.get_current_path().clone())
        {
            post_app_message(window, AppMessage::ShowModalDialog(ModalDialogKind::TabRename { path }));
        }
    }

    menu::IDM_FILE_OPEN => {
        Self::open_focused_item(state, window);
    }

    // ===== 先頭/末尾へのカーソルジャンプ（#1390）=====
    // `Ctrl+Home`/`Ctrl+End`/`Ctrl+Shift+Home`/`Ctrl+Shift+End` は `Scope::Any` で束縛されて
    // いるため、対象はフォーカスのある側（`last_focused_pane`）で振り分ける。
    menu::IDM_CURSOR_FIRST => {
        Self::navigate_to_edge(state, false, false);
    }
    menu::IDM_CURSOR_LAST => {
        Self::navigate_to_edge(state, true, false);
    }
    menu::IDM_EXTEND_TO_FIRST => {
        Self::navigate_to_edge(state, false, true);
    }
    menu::IDM_EXTEND_TO_LAST => {
        Self::navigate_to_edge(state, true, true);
    }
}

impl NavigationHandler {
    /// カーソル位置のフォルダーをバックグラウンドの新規タブで開く
    /// （[`menu::IDM_TAB_OPEN_IN_NEW_TAB`]、#1418）。中クリック・右クリックメニューと同じ
    /// [`tab_ops::open_path_in_background_tab`] へ合流する。
    ///
    /// 対象の解決は [`focused_folder_target`]（「もう一方のペインで開く」と共有）。フォルダーで
    /// なければ何も起きない。
    ///
    /// タブが増える先は**どちらの経路でもアクティブペイン**。ツリーは 1 つしかなく、そこから
    /// 開くタブの行き先は「いま操作しているペイン」以外に決めようがない。
    ///
    /// [`tab_ops::open_path_in_background_tab`]:
    ///     crate::presentation::keyboard::tab_ops::open_path_in_background_tab
    /// [`focused_folder_target`]: Self::focused_folder_target
    fn open_focused_folder_in_new_tab(state: &mut WindowState, window: HWND) {
        let pane_index = state.ui.pane_manager.active_pane_index();
        let Some(target) = Self::focused_folder_target(state, pane_index) else {
            return;
        };
        unsafe {
            crate::presentation::keyboard::tab_ops::open_path_in_background_tab(
                state, window, pane_index, target,
            );
        }
    }

    /// カーソル位置のフォルダーを**もう一方のペイン**で開く（[`menu::IDM_PANE_OPEN_IN_OTHER`]、
    /// #1496）。一覧 / ツリーの右クリックメニューとコマンドパレットが使う。
    ///
    /// 対象の選び方は「新しいタブで開く」と同じ 1 か所（[`focused_folder_target`]）。単一ペイン
    /// 表示のときに 2 ペインを作るところまで含め、遷移は #1714 の合流点
    /// [`NavigationController::open_path_in_other_pane`] が引き受ける——パンくずセグメントの
    /// 右クリックと同じ規約（フォーカスとアクティブペインは動かさない）で開く。
    ///
    /// [`focused_folder_target`]: Self::focused_folder_target
    fn open_focused_folder_in_other_pane(state: &mut WindowState, window: HWND) {
        let pane_index = state.ui.pane_manager.active_pane_index();
        let Some(target) = Self::focused_folder_target(state, pane_index) else {
            return;
        };
        NavigationController::open_path_in_other_pane(state, window, target);
    }

    /// `pane_index` へフォーカスを移す（[`menu::IDM_PANE_FOCUS_OTHER`] /
    /// [`menu::IDM_PANE_FOCUS_LEFT`] / [`menu::IDM_PANE_FOCUS_RIGHT`]、#1404）。
    ///
    /// 対象ペインが無い（単一ペイン表示で右ペインを指した等）ときは、`sync_pane_path` /
    /// `swap_pane_paths` と同じく警告トーストを出して何もしない。**ここで単一ペイン表示から
    /// 2 ペインの器を作らない**——「もう一方のペインで開く」（#1496）が器を作るのは右クリックと
    /// いう明示的な意図がある場面だからで、フォーカスキーの誤打でレイアウトが変わるのは避ける。
    ///
    /// 移る前に Omnibar の**ペインに結びつかない**入力モード（コマンドパレット / タブ一覧 #1392）を
    /// 畳む——候補のドロップダウンを帯に残したままアクティブペインだけ移さない。即時フィルター /
    /// 検索 / マークは**畳まない**（#2216）。これらは始めた一覧に結びついていて（`OmnibarOrigin`）、
    /// 反対側へ移ったあとの `Esc` も起点側を解除するので、絞り込んだ一覧を見ながら反対側を操作
    /// できる（`Tab` 巡回やマウスクリックで移ったときと同じ）。`F6` は `GlobalKeyHandler` が
    /// モード別ハンドラーより手前で拾うため入力中でも届くが、入力欄のフォーカスが一覧へ移るだけで
    /// 照合語は残る。パス編集モードは畳まなくてよい（`SetFocus` で `CBN_KILLFOCUS` →
    /// `on_edit_focus_lost` がパンくずへ戻す。`Tab` と同じ経路）。
    fn focus_pane_command(state: &mut WindowState, pane_index: usize, window: HWND) {
        use crate::presentation::components::toast_notification::ToastOptions;
        use crate::presentation::windows::window_state::{LayoutController, OmnibarController};

        if pane_index >= state.ui.pane_manager.panes.len() {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-pane-focus-needs-dual"
                )));
            }
            return;
        }
        OmnibarController::dismiss_pane_unbound_modes(state, window);
        LayoutController::focus_pane(state, window, pane_index);
    }

    /// 「カーソル位置のフォルダー」を解決する（#1418 / #1496）。フォルダーでなければ `None`。
    ///
    /// **フォーカスのある側で決める**（`last_focused_pane`。削除・コピーなど「対象を取る」
    /// コマンドと同じ選び方）。ツリーなら選択ノードの `VirtualPath` をそのまま、それ以外は
    /// アクティブペインのフォーカス行を [`focused_new_tab_target`] で解決する（一覧の中クリック
    /// と同じ 1 か所）。
    ///
    /// 「新しいタブで開く」と「もう一方のペインで開く」で共有する——同じ右クリックメニューに
    /// 並ぶ 2 項目が別々に対象を導出していると、除外条件を足したときに片方だけ直って
    /// 「同じ行を指しているのに一方だけ開ける」状態になる。
    ///
    /// [`focused_new_tab_target`]:
    ///     crate::presentation::windows::listview_notify_handler::focused_new_tab_target
    fn focused_folder_target(state: &WindowState, pane_index: usize) -> Option<VirtualPath> {
        use crate::presentation::windows::window_state::FocusedPane;

        if state.ui.layout_state.last_focused_pane == FocusedPane::TreeView {
            crate::presentation::windows::window_state::TreeController::get_tree_selected_vpath(
                state,
            )
        } else {
            crate::presentation::windows::listview_notify_handler::focused_new_tab_target(
                state, pane_index,
            )
        }
    }

    /// フォーカス項目を開く（[`menu::IDM_FILE_OPEN`]）。ディレクトリ / アーカイブはその中へ
    /// 移動し、それ以外は関連付け実行へ回す。
    ///
    /// **ディレクトリの行き先は一覧の活性化（ダブルクリック / Enter）・`X` と同じ 1 か所**
    /// （[`open_directory_listing_item`]）。疑似ルートの合成リスティング（`onedrive-root://` /
    /// `sharepoint-root://` / `sharepoint-site://` / `cloud://` / `pinned://`）の専用経路も、
    /// 通常の場所の [`VirtualPath::child_for_listing_item`]（#485 / #1715）も、そこが持つ。
    /// ここへ分岐を書き足すと、活性化では開ける行が「開く」ではエラーになる型の食い違いが
    /// 再発する（#1718）。
    ///
    /// [`open_directory_listing_item`]:
    ///     crate::presentation::windows::listview_notify_handler::open_directory_listing_item
    fn open_focused_item(state: &mut WindowState, window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let Some(item) = NavigationController::get_focused_item(state, active_idx) else {
            return;
        };

        match item.file_type {
            crate::domain::FileType::Directory => {
                if state.ui.search_state.is_searching {
                    SearchController::end_search(state, window);
                }
                crate::presentation::windows::listview_notify_handler::open_directory_listing_item(
                    state, window, active_idx, &item,
                );
            }
            crate::domain::FileType::Archive => {
                let target = {
                    let current = state.ui.pane_manager.panes[active_idx]
                        .active_tab()
                        .navigator
                        .get_current_path();
                    VirtualPath::enter_archive(current, item.path.clone())
                };
                if state.ui.search_state.is_searching {
                    SearchController::end_search(state, window);
                }
                NavigationController::navigate_to_path(
                    state,
                    window,
                    active_idx,
                    target,
                    Some(String::new()),
                );
            }
            _ => {
                FileExecuteController::handle_execute_file(state, active_idx, window);
            }
        }
    }

    /// フォーカス項目を先頭/末尾へ移す（#1390）。**フォーカスのある側で決める**
    /// （`last_focused_pane`。[`focused_folder_target`](Self::focused_folder_target) と同じ選び方）。
    /// ツリーなら [`TreeViewOperation::navigate_to_edge`]、それ以外はアクティブペインの
    /// アクティブタブの一覧へ委譲する。どちらも自ビューへ非同期に `PostMessage` するだけなので、
    /// ここでは `update_roles_viewport` を呼び直さなくてよい（実装側の doc を参照）。
    ///
    /// [`TreeViewOperation::navigate_to_edge`]:
    ///     crate::presentation::components::specs::TreeViewOperation::navigate_to_edge
    fn navigate_to_edge(state: &mut WindowState, to_end: bool, extend: bool) {
        use crate::presentation::windows::window_state::FocusedPane;

        if state.ui.layout_state.last_focused_pane == FocusedPane::TreeView {
            if let Some(tv) = state.ui.tree_view_state.view.as_ref() {
                tv.navigate_to_edge(to_end, extend);
            }
            return;
        }
        let active_idx = state.ui.pane_manager.active_pane_index();
        if let Some(lv) = state
            .ui
            .pane_manager
            .panes
            .get(active_idx)
            .and_then(|pane| pane.active_tab().list_view.as_ref())
        {
            lv.navigate_to_edge(to_end, extend);
        }
    }
}
