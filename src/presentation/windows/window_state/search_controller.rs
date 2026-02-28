use super::WindowState;
use std::time::Instant;

impl WindowState {
    // ========== インクリメンタルサーチ ==========

    /// 検索モードを開始し、最初の文字を設定
    pub fn start_search(&mut self, window: windows::Win32::Foundation::HWND, c: char) {
        use crate::presentation::constants::{time, timer};
        use windows::Win32::UI::WindowsAndMessaging::SetTimer;

        self.ui.search_state.is_searching = true;
        self.ui.search_state.query.clear();
        self.ui.search_state.query.push(c);
        self.ui.search_state.last_input = Instant::now();
        self.ui.search_state.last_match_index = None;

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
    pub fn end_search(&mut self, window: windows::Win32::Foundation::HWND) {
        use crate::presentation::constants::timer;
        use windows::Win32::UI::WindowsAndMessaging::KillTimer;

        self.ui.search_state.is_searching = false;
        self.ui.search_state.query.clear();
        self.ui.search_state.last_match_index = None;

        unsafe {
            let _ = KillTimer(Some(window), timer::SEARCH_TIMER_ID);
        }
    }

    /// アクティブペインで前方一致するアイテムのインデックスを返す
    /// start_after: このインデックスの次から検索を開始 (Noneなら先頭から)
    pub fn find_matching_item_from(&self, start_after: Option<i32>) -> Option<i32> {
        let pane = self
            .ui
            .pane_manager
            .panes
            .get(self.ui.pane_manager.active_pane_index)?;
        let query_lower = self.ui.search_state.query.to_lowercase();
        let item_count = pane.active_tab().current_items.len() as i32;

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
            if pane.active_tab().current_items[i]
                .name
                .to_lowercase()
                .starts_with(&query_lower)
            {
                return Some(i as i32);
            }
        }
        None
    }
}
