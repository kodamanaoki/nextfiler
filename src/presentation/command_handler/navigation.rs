use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::menu;
use crate::presentation::windows::window_state::NavigationController;
use crate::presentation::windows::window_state::{
    WindowState, file_execute_controller::FileExecuteController,
    search_controller::SearchController,
};
use windows::Win32::Foundation::{HWND, LRESULT};

pub struct NavigationHandler;

dispatch_commands! {
    /// 終了・ナビゲーション・タブ操作。
    NavigationHandler(window, state, id_val);

    menu::IDM_FILE_EXIT => {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(window);
        }
    }

    // ===== ナビゲーション（#878 キーボード束縛）=====
    // Goto（L）・ルート（\）は Enter の handle_return_key と経路を共有するため、
    // 実装はキーボードモジュール側に置き、ここからは委譲する。
    menu::IDM_NAV_GOTO => {
        crate::presentation::keyboard::KeyboardHandler::open_goto_dialog(state, window);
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

    // ===== 2 ペインの表示内容の交換（#1393）=====
    menu::IDM_PANE_SWAP => {
        NavigationController::swap_pane_paths(state, window);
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

    menu::IDM_FILE_OPEN => {
        Self::open_focused_item(state, window);
    }
}

impl NavigationHandler {
    /// カーソル位置のフォルダーをバックグラウンドの新規タブで開く
    /// （[`menu::IDM_TAB_OPEN_IN_NEW_TAB`]、#1418）。中クリック・右クリックメニューと同じ
    /// [`tab_ops::open_path_in_background_tab`] へ合流する。
    ///
    /// 対象はフォーカスのある側で決める（`last_focused_pane`。削除・コピーなど「対象を取る」
    /// コマンドと同じ選び方）。ツリーなら選択ノードの `VirtualPath` をそのまま、それ以外は
    /// アクティブペインのフォーカス行を [`focused_new_tab_target`] で解決する（中クリックと
    /// 同じ 1 か所）。フォルダーでなければ何も起きない。
    ///
    /// タブが増える先は**どちらの経路でもアクティブペイン**。ツリーは 1 つしかなく、そこから
    /// 開くタブの行き先は「いま操作しているペイン」以外に決めようがない。
    ///
    /// [`tab_ops::open_path_in_background_tab`]:
    ///     crate::presentation::keyboard::tab_ops::open_path_in_background_tab
    /// [`focused_new_tab_target`]:
    ///     crate::presentation::windows::listview_notify_handler::focused_new_tab_target
    fn open_focused_folder_in_new_tab(state: &mut WindowState, window: HWND) {
        use crate::presentation::windows::window_state::FocusedPane;

        let pane_index = state.ui.pane_manager.active_pane_index();
        let target = if state.ui.layout_state.last_focused_pane == FocusedPane::TreeView {
            crate::presentation::windows::window_state::TreeController::get_tree_selected_vpath(
                state,
            )
        } else {
            crate::presentation::windows::listview_notify_handler::focused_new_tab_target(
                state, pane_index,
            )
        };
        let Some(target) = target else {
            return;
        };
        unsafe {
            crate::presentation::keyboard::tab_ops::open_path_in_background_tab(
                state, window, pane_index, target,
            );
        }
    }

    /// フォーカス項目を開く（[`menu::IDM_FILE_OPEN`]）。ディレクトリ / アーカイブはその中へ
    /// 移動し、それ以外は関連付け実行へ回す。
    fn open_focused_item(state: &mut WindowState, window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let mut target_virtual_path = None;
        let active_pane = &state.ui.pane_manager.panes[active_idx];
        if let Some(lv) = &active_pane.active_tab().list_view
            && let Some(index) = lv.get_focused_item_index()
            && let Some(item) = lv.item_at(index as usize)
        {
            match item.file_type {
                crate::domain::FileType::Directory => {
                    let current = active_pane.active_tab().navigator.get_current_path();
                    // ピン留め一覧（pinned://, #657）は項目が各ピンの実体。疑似ルートとの
                    // join はゴミパスになり、サービスルートのピンはログイン確認も要るため、
                    // activation と同一の共有経路へ合流する。
                    if crate::presentation::utils::is_pinned_root(current) {
                        let path_str = item.path.to_string_lossy().to_string();
                        if state.ui.search_state.is_searching {
                            SearchController::end_search(state, window);
                        }
                        crate::presentation::windows::listview_notify_handler::open_pinned_listing_item(
                            state, window, &path_str,
                        );
                        return;
                    }
                    // Google Drive / Box は ID チェーン方式のため、子の box://{id} を親
                    // segments に表示名つきで連結する（join だと表示名を item_id として
                    // 積み、ナビゲーションに失敗する）。
                    let path_cow = item.path.to_string_lossy();
                    target_virtual_path = Some(match current {
                        VirtualPath::GoogleDrive { .. } => {
                            let file_id = path_cow.strip_prefix("gdrive://").unwrap_or(&path_cow);
                            current
                                .google_drive_child(file_id, &item.name)
                                .unwrap_or_else(|| VirtualPath::from_string(&path_cow))
                        }
                        VirtualPath::Box { .. } => {
                            let file_id = path_cow.strip_prefix("box://").unwrap_or(&path_cow);
                            current
                                .box_child(file_id, &item.name)
                                .unwrap_or_else(|| VirtualPath::from_string(&path_cow))
                        }
                        // 検索結果（#482）の項目は base 直下とは限らない（任意の
                        // サブフォルダー）。join(name) だと base\name に誤解決するため、
                        // item.path が持つ実体の絶対パスへ直接ナビゲートする。
                        VirtualPath::Search { .. } => VirtualPath::from_string(&path_cow),
                        _ => current.join(&item.name),
                    });
                }
                crate::domain::FileType::Archive => {
                    let current = active_pane.active_tab().navigator.get_current_path();
                    target_virtual_path =
                        Some(VirtualPath::enter_archive(current, item.path.clone()));
                }
                _ => {
                    FileExecuteController::handle_execute_file(state, active_idx, window);
                }
            }
        }

        if let Some(path) = target_virtual_path {
            if state.ui.search_state.is_searching {
                SearchController::end_search(state, window);
            }
            NavigationController::navigate_to_path(
                state,
                window,
                active_idx,
                path,
                Some(String::new()),
            );
        }
    }
}
