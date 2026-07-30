use super::KeyboardHandler;
use crate::presentation::windows::window_state::{RolesController, SearchController, WindowState};
use windows::Win32::Foundation::LRESULT;

impl KeyboardHandler {
    pub fn handle_search(
        state: &mut WindowState,
        window: windows::Win32::Foundation::HWND,
        vkey: u16,
        ctrl_pressed: bool,
        shift_pressed: bool,
    ) -> Option<LRESULT> {
        // A-Z 以外は検索対象外 -> None -> handler.rs で検索終了処理へ
        if !(0x41..=0x5A).contains(&vkey) {
            return None;
        }

        let c = (vkey as u8) as char;

        // Shift+Ctrl: 逆方向サーチ
        if shift_pressed && ctrl_pressed {
            let c_lower = c.to_ascii_lowercase();
            if state.ui.search_state.is_searching && state.ui.search_state.query.ends_with(c_lower)
            {
                // 前項目サーチ: 現在位置より前のマッチへ移動
                state.ui.search_state.last_input = std::time::Instant::now();
                Self::perform_search_and_jump_backward(state, true);
                use crate::presentation::constants::{time, timer};
                use windows::Win32::UI::WindowsAndMessaging::SetTimer;
                unsafe {
                    let _ = SetTimer(
                        Some(window),
                        timer::SEARCH_TIMER_ID,
                        time::SEARCH_RESET_TIMEOUT.as_millis() as u32,
                        None,
                    );
                }
            } else {
                // 新規逆方向検索: 現在カーソル位置の1つ前から逆順に検索
                let current_focused_index = {
                    let active_pane =
                        &state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index];
                    active_pane
                        .active_tab()
                        .list_view
                        .as_ref()
                        .and_then(|lv| lv.get_focused_item_index())
                };

                SearchController::start_search(state, window, c);
                state.ui.search_state.last_match_index = current_focused_index;
                Self::perform_search_and_jump_backward(state, true);
            }
            return Some(LRESULT(0));
        }

        // Ctrlキー押下時: 常に検索入力として処理（新規開始または追加）
        if ctrl_pressed {
            let c_lower = c.to_ascii_lowercase();
            if state.ui.search_state.is_searching && state.ui.search_state.query.ends_with(c_lower)
            {
                state.ui.search_state.last_input = std::time::Instant::now();
                Self::perform_search_and_jump(state, true);
                // タイマーリセットのために再設定
                use crate::presentation::constants::{time, timer};
                use windows::Win32::UI::WindowsAndMessaging::SetTimer;
                unsafe {
                    let _ = SetTimer(
                        Some(window),
                        timer::SEARCH_TIMER_ID,
                        time::SEARCH_RESET_TIMEOUT.as_millis() as u32,
                        None,
                    );
                }
            } else {
                let mut start_from_current = false;
                let mut current_focused_index = None;

                {
                    let active_pane =
                        &state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index];
                    if let Some(lv) = &active_pane.active_tab().list_view
                        && let Some(idx) = lv.get_focused_item_index()
                        && let Some(item) = lv.item_at(idx as usize)
                        && item.name.to_lowercase().starts_with(c_lower)
                    {
                        start_from_current = true;
                        current_focused_index = Some(idx);
                    }
                }

                SearchController::start_search(state, window, c);

                if start_from_current {
                    state.ui.search_state.last_match_index = current_focused_index;
                    Self::perform_search_and_jump(state, true);
                } else {
                    Self::perform_search_and_jump(state, false);
                }
            }
            return Some(LRESULT(0));
        }

        // Ctrlなし: 検索中なら文字追加として処理
        if state.ui.search_state.is_searching {
            Self::handle_search_input(state, window, c);
            return Some(LRESULT(0));
        }

        None
    }

    pub fn perform_search_and_jump_backward(state: &mut WindowState, find_prev: bool) {
        let start_from = if find_prev {
            state.ui.search_state.last_match_index
        } else {
            None
        };

        if let Some(index) = SearchController::find_matching_item_before(state, start_from) {
            let pane_index = state.ui.pane_manager.active_pane_index;
            if let Some(lv) = &state.ui.pane_manager.panes[pane_index]
                .active_tab()
                .list_view
            {
                lv.clear_all_selection_and_focus();
                lv.set_selected_item(index);
                lv.ensure_visible(index);
            }
            // 一致行が遠ければ `ensure_visible` で大きくスクロールする。ビューはこのプログラム的
            // スクロールを親へ通知しないため、現れた行のアイコン／サムネイル解決をここで投入する
            // （#1116）。ビューの借用を手放した後に呼ぶ。
            RolesController::update_roles_viewport_for_active_tab(state, pane_index);
            state.ui.search_state.last_match_index = Some(index);
        }

        if let Some(sb) = &state.ui.ui_components.status_bar {
            sb.set_text(&crate::fl!(
                "status-search",
                query = state.ui.search_state.query.clone()
            ));
        }
    }

    pub fn perform_search_and_jump(state: &mut WindowState, find_next: bool) {
        let start_from = if find_next {
            state.ui.search_state.last_match_index
        } else {
            None
        };

        if let Some(index) = SearchController::find_matching_item_from(state, start_from) {
            let pane_index = state.ui.pane_manager.active_pane_index;
            if let Some(lv) = &state.ui.pane_manager.panes[pane_index]
                .active_tab()
                .list_view
            {
                lv.clear_all_selection_and_focus();
                lv.set_selected_item(index);
                lv.ensure_visible(index);
            }
            // 逆方向と同じく、ジャンプで現れた行のロール解決を投入する（#1116）。
            RolesController::update_roles_viewport_for_active_tab(state, pane_index);
            state.ui.search_state.last_match_index = Some(index);
        }

        if let Some(sb) = &state.ui.ui_components.status_bar {
            sb.set_text(&crate::fl!(
                "status-search",
                query = state.ui.search_state.query.clone()
            ));
        }
    }

    pub fn handle_search_input(
        state: &mut WindowState,
        window: windows::Win32::Foundation::HWND,
        c: char,
    ) {
        let c_lower = c.to_ascii_lowercase();
        let current_query = state.ui.search_state.query.clone();

        // タイマーリセット
        use crate::presentation::constants::{time, timer};
        use windows::Win32::UI::WindowsAndMessaging::SetTimer;
        unsafe {
            let _ = SetTimer(
                Some(window),
                timer::SEARCH_TIMER_ID,
                time::SEARCH_RESET_TIMEOUT.as_millis() as u32,
                None,
            );
        }

        let combined_query = format!("{}{}", current_query, c_lower);
        state.ui.search_state.query = combined_query.clone();

        if SearchController::find_matching_item_from(state, None).is_some() {
            state.ui.search_state.last_input = std::time::Instant::now();
            state.ui.search_state.last_match_index = None;
            Self::perform_search_and_jump(state, false);
        } else {
            state.ui.search_state.query.clear();
            state.ui.search_state.query.push(c_lower);
            state.ui.search_state.last_input = std::time::Instant::now();
            state.ui.search_state.last_match_index = None;
            Self::perform_search_and_jump(state, false);
        }
    }
}

#[cfg(test)]
mod tests {
    //! インクリメンタルサーチのジャンプが、`ensure_visible` のプログラム的スクロールで初めて
    //! 可視になった行のロール解決（アイコン／サムネイル）を投入すること（#1116）。
    //!
    //! ビューは `ensure_visible` を親へ通知しない（`ILVN_VIEWPORT_CHANGED` はユーザーのスクロールと
    //! リサイズだけ）。投入しないとユーザーが手でスクロールするまで仮アイコンが残る。
    use super::*;
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, icon_role_submitted, seed_list_with_viewport,
    };
    use std::path::PathBuf;

    /// 名前順に並べても入力順が保たれる一覧（`f000.txt`..）＋末尾に `zebra.txt`。
    /// 一致行を末尾に置くことで、バッファ（`DEFAULT_VIEWPORT_BUFFER` = 10 件）では届かない
    /// 距離のジャンプになる。
    fn far_match_items(count: usize) -> Vec<FileItem> {
        let mut items: Vec<FileItem> = (0..count)
            .map(|i| {
                let name = format!("f{i:03}.txt");
                FileItem::new(
                    name.clone(),
                    PathBuf::from(format!("C:\\{name}")),
                    FileType::File,
                    0,
                    None,
                    0,
                )
            })
            .collect();
        items.push(FileItem::new(
            "zebra.txt".to_string(),
            PathBuf::from("C:\\zebra.txt"),
            FileType::File,
            0,
            None,
            0,
        ));
        items
    }

    /// 先頭 10 行だけが見える 101 件の一覧を用意する。末尾 `zebra.txt` の表示 index は 100。
    fn state_with_far_match() -> WindowState {
        let mut state = create_test_state();
        seed_list_with_viewport(&mut state, far_match_items(100), 10);
        assert!(
            !icon_role_submitted(&state, 100),
            "前提: 窓の外（表示 index 100）は列挙完了時の seed では未投入"
        );
        state
    }

    #[test]
    fn forward_jump_submits_role_resolve_for_revealed_row() {
        let mut state = state_with_far_match();
        state.ui.search_state.query = "zebra".to_string();

        KeyboardHandler::perform_search_and_jump(&mut state, false);

        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(100),
            "前提: 末尾の一致行へ飛んでいる"
        );
        assert!(
            icon_role_submitted(&state, 100),
            "ジャンプのスクロールで初めて可視になった行にもロール解決が投入される（#1116）"
        );
    }

    #[test]
    fn backward_jump_submits_role_resolve_for_revealed_row() {
        let mut state = state_with_far_match();
        state.ui.search_state.query = "zebra".to_string();

        // 逆方向は末尾から探すので、先頭にいる状態でも末尾の一致行へ飛ぶ。
        KeyboardHandler::perform_search_and_jump_backward(&mut state, false);

        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(100),
            "前提: 末尾の一致行へ飛んでいる"
        );
        assert!(
            icon_role_submitted(&state, 100),
            "逆方向サーチのジャンプでも投入される（#1116）"
        );
    }
}
