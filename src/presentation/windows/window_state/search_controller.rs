use super::WindowState;
use std::time::Instant;

pub struct SearchController;

impl SearchController {
    // ========== インクリメンタルサーチ ==========

    /// 検索モードを開始し、最初の文字を設定
    pub fn start_search(
        state: &mut WindowState,
        window: windows::Win32::Foundation::HWND,
        c: char,
    ) {
        use crate::presentation::constants::{time, timer};
        use windows::Win32::UI::WindowsAndMessaging::SetTimer;

        state.ui.search_state.is_searching = true;
        // 辞書は `Arc` で取り出してから渡す。`search_state` の可変借用と同居させるため。
        let dict = state.ui.migemo.dictionary();
        state
            .ui
            .search_state
            .set_query(c.to_string(), dict.as_deref());
        state.ui.search_state.last_input = Instant::now();
        state.ui.search_state.last_match_index = None;

        unsafe {
            let _ = SetTimer(
                Some(window),
                timer::SEARCH_TIMER_ID,
                time::SEARCH_RESET_TIMEOUT.as_millis() as u32,
                None,
            );
        }
    }

    /// 検索モードを終了
    pub fn end_search(state: &mut WindowState, window: windows::Win32::Foundation::HWND) {
        use crate::presentation::constants::timer;
        use windows::Win32::UI::WindowsAndMessaging::KillTimer;

        state.ui.search_state.is_searching = false;
        state.ui.search_state.clear_query();
        state.ui.search_state.last_match_index = None;

        unsafe {
            let _ = KillTimer(Some(window), timer::SEARCH_TIMER_ID);
        }
    }

    /// アクティブペインで現在のクエリに該当するアイテムのインデックスを返す
    /// start_after: このインデックスの次から検索を開始 (Noneなら先頭から)
    ///
    /// 該当判定は [`SearchState::matches`] に任せる（#864）。ここで直接 `starts_with` すると、
    /// 逆方向の走査・検索開始時の現在項目チェックと規則がずれる。
    ///
    /// [`SearchState::matches`]: super::search_state::SearchState::matches
    pub fn find_matching_item_from(state: &WindowState, start_after: Option<i32>) -> Option<i32> {
        let pane = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index)?;
        // 単一ソース化 (#625): 件数・名前はモデルから引く。
        let lv = pane.active_tab().list_view.as_ref()?;
        let item_count = lv.get_item_count();

        if item_count == 0 {
            return None;
        }

        let start_idx = match start_after {
            Some(idx) => (idx + 1) % item_count,
            None => 0,
        };

        // start_idxから先頭に戻って一周検索
        for offset in 0..item_count {
            let i = ((start_idx + offset) % item_count) as usize;
            if let Some(item) = lv.item_at(i)
                && state.ui.search_state.matches(&item.name)
            {
                return Some(i as i32);
            }
        }
        None
    }

    /// アクティブペインで現在のクエリに該当するアイテムのインデックスを逆方向に返す
    /// start_before: このインデックスの1つ前から逆順に検索を開始 (Noneなら末尾から)
    ///
    /// 該当判定は順方向と同じく [`SearchState::matches`] に任せる（#864）。
    ///
    /// [`SearchState::matches`]: super::search_state::SearchState::matches
    pub fn find_matching_item_before(
        state: &WindowState,
        start_before: Option<i32>,
    ) -> Option<i32> {
        let pane = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index)?;
        // 単一ソース化 (#625): 件数・名前はモデルから引く。
        let lv = pane.active_tab().list_view.as_ref()?;
        let item_count = lv.get_item_count();

        if item_count == 0 {
            return None;
        }

        let start_idx = match start_before {
            Some(idx) => (idx - 1 + item_count) % item_count,
            None => item_count - 1,
        };

        // start_idxから末尾に折り返して逆順に一周検索
        for offset in 0..item_count {
            let i = ((start_idx - offset + item_count) % item_count) as usize;
            if let Some(item) = lv.item_at(i)
                && state.ui.search_state.matches(&item.name)
            {
                return Some(i as i32);
            }
        }
        None
    }
}
