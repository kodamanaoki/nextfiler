use super::WindowState;
use crate::presentation::components::specs::ListViewOperation;
use std::time::Instant;

pub struct SearchController;

impl SearchController {
    // ========== インクリメンタルサーチ ==========

    /// 検索モードを開始し、最初の文字を設定。
    ///
    /// **一致方式・マークサーチの一時切り替え（#2293）は `reset_session_overrides` を呼ばず、
    /// またぐ**——検索中に別の文字で始め直した（クエリが空振りしてリセットされた）だけでは
    /// 「その検索」が終わったことにならない。一時切り替えが config の既定へ戻るのは
    /// [`end_search`](Self::end_search) だけ。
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
        state.ui.search_state.set_query(c.to_string(), dict);
        state.ui.search_state.last_input = Instant::now();
        state.ui.search_state.last_match_index = None;
        state.ui.search_state.origin_view = Self::active_view_id(state);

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
        // 一致方式・マークサーチはその検索だけの一時状態（#2293）。次の検索は config の値から
        // 始まる。
        state.ui.search_state.reset_session_overrides();
        state.ui.search_state.last_match_index = None;
        state.ui.search_state.origin_view = None;

        unsafe {
            let _ = KillTimer(Some(window), timer::SEARCH_TIMER_ID);
        }
        Self::sync_highlight(state);
        // Part 0 は検索中かどうかから合成される（#2315）。検索表示を消すのは終了そのものの
        // 仕事で、呼び出し元それぞれの後始末に任せない。
        super::StatusUiController::update_status_info(state);
    }

    /// アクティブビューが検索を始めたビューから変わっていたら検索を終える（#2296）。
    ///
    /// キーボードでのタブ / ペイン切り替えは打鍵が検索を終えてから移るが、マウスでの切り替えは
    /// 打鍵を通らないので、切り替えの合流点（`PanelHost::url_changed` とホームビューの
    /// `HVN_GOT_FOCUS`）からこれを呼ぶ。`url_changed` は同じビューの再列挙でも呼ばれるため、
    /// 呼ばれたことではなく**ビューの同一性**で判定する。
    pub fn end_search_if_active_view_changed(
        state: &mut WindowState,
        window: windows::Win32::Foundation::HWND,
    ) {
        // 検索元が分からない（`start_search` を通らずに検索中になった）ときは判定を見送る。
        // `None` と比べると、同じビューの再列挙の `url_changed` だけで検索が切れる。
        let Some(origin) = state.ui.search_state.origin_view else {
            return;
        };
        if !state.ui.search_state.is_searching || Self::active_view_id(state) == Some(origin) {
            return;
        }
        // 状態バー（検索中はクエリを表示している）は `end_search` が件数表示へ戻す（#2315）。
        Self::end_search(state, window);
    }

    /// アクティブペインのアクティブタブの `view_id`。
    fn active_view_id(state: &WindowState) -> Option<crate::application::roles_updater::ViewId> {
        state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .map(|pane| pane.active_tab().view_id)
    }

    /// 一致範囲ハイライト（#1469 M2）の照合器を全ビューへ配る。
    ///
    /// **アクティブペインのアクティブタブだけ**が現在の照合器を受け取り、それ以外（検索して
    /// いない・非アクティブペイン・非アクティブタブ）は `None` になる。`set_search_highlight`
    /// が変化時だけ再描画へ落とすので、状態が動いていなくても全ビューへ毎回配ってよい。
    ///
    /// 呼び出しは perform_search_and_jump（前方/後方）・end_search・
    /// on_migemo_dictionary_loaded の fallback 分岐の 4 か所と、設定の再適用で一致方式を
    /// 変えたとき（照合器が組み直る）、マークサーチのトグル（reconcile_search_cursor_after_toggle
    /// 経由、#2293 M2）に限る。クエリ変更後の走査は必ず前方/後方の走査 2 本の
    /// どちらかを通り、検索の終了はすべて end_search を通る。マウスでのタブ / ペイン切り替えも
    /// end_search_if_active_view_changed から end_search を通る（#2296）。
    pub fn sync_highlight(state: &mut WindowState) {
        let active_pane = state.ui.pane_manager.active_pane_index();
        let is_searching = state.ui.search_state.is_searching;
        let matcher = state.ui.search_state.matcher().clone();
        let marked_only = state.ui.search_state.marked_only();
        for (pane_index, pane) in state.ui.pane_manager.panes.iter().enumerate() {
            let active_tab = pane.active_tab_index();
            for (tab_index, tab) in pane.tabs.iter().enumerate() {
                let Some(lv) = &tab.list_view else {
                    continue;
                };
                let active = is_searching && pane_index == active_pane && tab_index == active_tab;
                lv.set_search_highlight(active.then(|| matcher.clone()), active && marked_only);
            }
        }
    }

    /// タイマーを張り直す（`SEARCH_TIMER_ID` / `SEARCH_RESET_TIMEOUT`、#2293）。
    ///
    /// 検索中の全ての操作（文字入力・次/前項目・全マーク・トグル系）が同じタイマーを共有する。
    pub fn restart_timer(window: windows::Win32::Foundation::HWND) {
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
    }

    /// 検索中の状態バー Part 0 の文字列（#2293 / #2315）。
    ///
    /// 既定（Prefix・全項目）は従来どおり `status-search`。一致方式が Substring、または
    /// マークサーチ中は、その旨のタグを `status-search-tagged` へ差し込む。
    ///
    /// **ここは組み立てるだけで書かない。** 書き込みは Part 0 の合成
    /// （`StatusUiController::status_part0_text`）が検索中にこれを返す形の 1 か所だけ。
    /// サーチ側が直接書くと、一覧の選択変更通知（次の `WM_PAINT` 出口で遅れて届く）や非同期の
    /// 完了通知が件数表示で上書きし、検索中なのにクエリが消える（#2315）。
    pub fn search_status_text(state: &WindowState) -> String {
        let query = state.ui.search_state.query().to_string();
        let substring = state.ui.search_state.match_mode()
            == crate::application::incremental_matcher::IncrementalMatchMode::Substring;
        let marked_only = state.ui.search_state.marked_only();

        if !substring && !marked_only {
            return crate::fl!("status-search", query = query);
        }

        let mut tags = Vec::new();
        if substring {
            tags.push(crate::fl!("status-search-tag-substring"));
        }
        if marked_only {
            tags.push(crate::fl!("status-search-tag-marked"));
        }
        crate::fl!(
            "status-search-tagged",
            tags = tags.join(&crate::fl!("status-search-tag-separator")),
            query = query
        )
    }

    /// 表示名が現在の該当条件に一致するか（`Ctrl+Space` の全マーク・走査・現在項目チェックの
    /// 共通判定、#2293）。マークサーチ中はチェック済みの行だけを該当とする。
    ///
    /// **インクリメンタルサーチのすべての該当判定はここを通す。** 規則自体の定義は
    /// [`IncrementalMatcher::is_hit`](crate::application::incremental_matcher::IncrementalMatcher::is_hit)
    /// にあり、ここはその呼び出し元の 1 つ（一覧ビューのスクロールマーカー、#2294 が別の呼び出し元）。
    /// `SearchState::matches` を直接呼ぶ箇所を増やすと、マークサーチのオン/オフだけ規則がずれる
    /// 入口ができる。
    pub fn is_hit(state: &WindowState, lv: &dyn ListViewOperation, index: usize) -> bool {
        let Some(item) = lv.item_at(index) else {
            return false;
        };
        state.ui.search_state.matcher().is_hit(
            &item.name,
            state.ui.search_state.marked_only(),
            lv.is_selected(index as i32),
        )
    }

    /// アクティブペインで現在のクエリに該当するアイテムのインデックスを返す
    /// start_after: このインデックスの次から検索を開始 (Noneなら先頭から)
    ///
    /// 該当判定は [`is_hit`](Self::is_hit) に任せる（#864 / #2293）。ここで直接 `starts_with` すると、
    /// 逆方向の走査・検索開始時の現在項目チェックと規則がずれる。
    pub fn find_matching_item_from(state: &WindowState, start_after: Option<i32>) -> Option<i32> {
        let pane = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())?;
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
            if Self::is_hit(state, lv.as_ref(), i) {
                return Some(i as i32);
            }
        }
        None
    }

    /// アクティブペインで現在のクエリに該当するアイテムのインデックスを逆方向に返す
    /// start_before: このインデックスの1つ前から逆順に検索を開始 (Noneなら末尾から)
    ///
    /// 該当判定は順方向と同じく [`is_hit`](Self::is_hit) に任せる（#864 / #2293）。
    pub fn find_matching_item_before(
        state: &WindowState,
        start_before: Option<i32>,
    ) -> Option<i32> {
        let pane = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())?;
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
            if Self::is_hit(state, lv.as_ref(), i) {
                return Some(i as i32);
            }
        }
        None
    }
}
