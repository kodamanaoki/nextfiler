use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::menu;
use crate::presentation::windows::window_state::NavigationController;
use crate::presentation::windows::window_state::{
    WindowState, file_execute_controller::FileExecuteController,
    search_controller::SearchController,
};
use windows::Win32::Foundation::{HWND, LRESULT};

pub struct NavigationHandler;

impl NavigationHandler {
    pub fn handle(window: HWND, state: &mut WindowState, id: u32) -> Option<LRESULT> {
        let id_val = id as usize;
        if id_val == menu::IDM_FILE_EXIT {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(window);
            }
            return Some(LRESULT(0));
        }

        // ===== ナビゲーション（#878 キーボード束縛）=====
        // Goto（L）・ルート（\）は Enter の handle_return_key と経路を共有するため、
        // 実装はキーボードモジュール側に置き、ここからは委譲する。
        if id_val == menu::IDM_NAV_GOTO {
            crate::presentation::keyboard::KeyboardHandler::open_goto_dialog(state, window);
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_NAV_ROOT {
            crate::presentation::keyboard::KeyboardHandler::navigate_to_drive_root(state, window);
            return Some(LRESULT(0));
        }

        // ===== ナビゲーション履歴（#900）=====
        // 主な入口はマウスのサイドボタン（`WM_APPCOMMAND`、`main_window/input.rs`）。
        // 履歴が空なら `prepare_go_back` / `prepare_go_forward` が再列挙へフォールバックする。
        if id_val == menu::IDM_NAV_BACK {
            let active_idx = state.ui.pane_manager.active_pane_index;
            NavigationController::navigate_go_back(state, window, active_idx);
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_NAV_FORWARD {
            let active_idx = state.ui.pane_manager.active_pane_index;
            NavigationController::navigate_go_forward(state, window, active_idx);
            return Some(LRESULT(0));
        }

        // ===== 2 ペインのパス同期（#869）=====
        if id_val == menu::IDM_PANE_SYNC_TO_OTHER {
            NavigationController::sync_pane_path(state, window, true);
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_PANE_SYNC_FROM_OTHER {
            NavigationController::sync_pane_path(state, window, false);
            return Some(LRESULT(0));
        }

        // ===== タブ操作（#878 キーボード束縛）=====
        if id_val == menu::IDM_TAB_NEW {
            unsafe { crate::presentation::keyboard::tab_ops::open_new_tab(state, window) };
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_TAB_CLOSE {
            unsafe { crate::presentation::keyboard::tab_ops::close_active_tab(state, window) };
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_TAB_PREV {
            unsafe { crate::presentation::keyboard::tab_ops::switch_tab(state, window, false) };
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_TAB_NEXT {
            unsafe { crate::presentation::keyboard::tab_ops::switch_tab(state, window, true) };
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_FILE_OPEN {
            let active_idx = state.ui.pane_manager.active_pane_index;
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
                            return Some(LRESULT(0));
                        }
                        // Google Drive / Box は ID チェーン方式のため、子の box://{id} を親
                        // segments に表示名つきで連結する（join だと表示名を item_id として
                        // 積み、ナビゲーションに失敗する）。
                        let path_cow = item.path.to_string_lossy();
                        target_virtual_path = Some(match current {
                            VirtualPath::GoogleDrive { .. } => {
                                let file_id =
                                    path_cow.strip_prefix("gdrive://").unwrap_or(&path_cow);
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
            return Some(LRESULT(0));
        }

        None
    }
}
