use super::WindowState;
use std::time::Instant;

impl WindowState {
    // ========== インクリメンタルサーチ ==========

    /// 検索モードを開始し、最初の文字を設定
    pub fn start_search(&mut self, c: char) {
        self.is_searching = true;
        self.search_query.clear();
        self.search_query.push(c.to_ascii_lowercase());
        self.search_last_input = Instant::now();
        self.search_last_match_index = None;
    }

    /// 検索文字列に文字を追加 (タイムアウト時は検索終了)
    #[allow(dead_code)]
    pub fn append_search_char(&mut self, c: char) {
        use crate::presentation::constants::time;
        let now = Instant::now();
        if now.duration_since(self.search_last_input) > time::SEARCH_INPUT_TIMEOUT {
            // タイムアウト: 検索終了
            self.end_search();
            return;
        }
        self.search_query.push(c.to_ascii_lowercase());
        self.search_last_input = now;
    }

    /// 検索モードを終了
    pub fn end_search(&mut self) {
        self.is_searching = false;
        self.search_query.clear();
        self.search_last_match_index = None;
    }

    /// 検索文字列がタイムアウトしているかチェック
    pub fn check_search_timeout(&mut self) -> bool {
        use crate::presentation::constants::time;
        if self.is_searching {
            let now = Instant::now();
            if now.duration_since(self.search_last_input) > time::SEARCH_RESET_TIMEOUT {
                self.end_search();
                return true;
            }
        }
        false
    }

    /// アクティブペインで前方一致するアイテムのインデックスを返す
    /// start_after: このインデックスの次から検索を開始 (Noneなら先頭から)
    pub fn find_matching_item_from(&self, start_after: Option<i32>) -> Option<i32> {
        let pane = self.panes.get(self.active_pane_index)?;
        let query_lower = self.search_query.to_lowercase();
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

    /// 前方一致するアイテムを検索 (後方互換用)
    #[allow(dead_code)]
    pub fn find_matching_item(&self) -> Option<i32> {
        self.find_matching_item_from(None)
    }
}
