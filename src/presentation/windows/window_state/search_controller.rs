use super::WindowState;
use crate::presentation::components::specs::ListViewOperation;
use std::time::Instant;

pub struct SearchController;

impl SearchController {
    // ========== Incremental search ==========

    /// Starts the search mode and sets the first character.
    ///
    /// **The temporary switches of the match method and the mark search (#2293) are carried
    /// across, without calling `reset_session_overrides`** — merely starting over with another
    /// character during a search (the query missed and was reset) does not mean "that search" has
    /// ended. The temporary switches return to the config default only in
    /// [`end_search`](Self::end_search).
    pub fn start_search(
        state: &mut WindowState,
        window: windows::Win32::Foundation::HWND,
        c: char,
    ) {
        use crate::presentation::constants::{time, timer};
        use windows::Win32::UI::WindowsAndMessaging::SetTimer;

        state.ui.search_state.is_searching = true;
        // The dictionary is taken out as an `Arc` and then passed, so that it can coexist with the
        // mutable borrow of `search_state`.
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

    /// Ends the search mode.
    pub fn end_search(state: &mut WindowState, window: windows::Win32::Foundation::HWND) {
        use crate::presentation::constants::timer;
        use windows::Win32::UI::WindowsAndMessaging::KillTimer;

        state.ui.search_state.is_searching = false;
        state.ui.search_state.clear_query();
        // The match method and the mark search are temporary state of that search only (#2293).
        // The next search starts from the config values.
        state.ui.search_state.reset_session_overrides();
        state.ui.search_state.last_match_index = None;
        state.ui.search_state.origin_view = None;

        unsafe {
            let _ = KillTimer(Some(window), timer::SEARCH_TIMER_ID);
        }
        Self::sync_highlight(state);
        // Part 0 is composed from whether a search is in progress (#2315). Removing the search
        // display is the job of the ending itself, and is not left to the cleanup of each caller.
        super::StatusUiController::update_status_info(state);
    }

    /// Ends the search if the active view has changed from the view the search was started in
    /// (#2296).
    ///
    /// With a keyboard tab / pane switch the keystroke ends the search before moving, but a mouse
    /// switch does not go through a keystroke, so this is called from the merge points of
    /// switching (`PanelHost::url_changed` and the `HVN_GOT_FOCUS` of the Home view).
    /// `url_changed` is also called on a re-listing of the same view, so the decision is made by
    /// the **identity of the view**, not by having been called.
    pub fn end_search_if_active_view_changed(
        state: &mut WindowState,
        window: windows::Win32::Foundation::HWND,
    ) {
        // When the origin of the search is unknown (it became searching without going through
        // `start_search`), the decision is skipped. If compared against `None`, the search would
        // be cut off by the `url_changed` of a re-listing of the same view alone.
        let Some(origin) = state.ui.search_state.origin_view else {
            return;
        };
        if !state.ui.search_state.is_searching || Self::active_view_id(state) == Some(origin) {
            return;
        }
        // The status bar (showing the query during a search) is returned to the count display by
        // `end_search` (#2315).
        Self::end_search(state, window);
    }

    /// The `view_id` of the active tab of the active pane.
    fn active_view_id(state: &WindowState) -> Option<crate::application::roles_updater::ViewId> {
        state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .map(|pane| pane.active_tab().view_id)
    }

    /// Distributes the matcher for the matched-range highlight (#1469 M2) to all views.
    ///
    /// **Only the active tab of the active pane** receives the current matcher, and the others
    /// (not searching, an inactive pane, an inactive tab) get `None`. `set_search_highlight`
    /// falls to a redraw only on a change, so it may be distributed to all views every time even
    /// if the state has not moved.
    ///
    /// It is called only from the 4 places perform_search_and_jump (forward/backward), end_search
    /// and the fallback branch of on_migemo_dictionary_loaded, plus when the match method is
    /// changed by re-applying the settings (the matcher is rebuilt) and the toggle of the mark
    /// search (via reconcile_search_cursor_after_toggle, #2293 M2). A scan after a query change
    /// always goes through one of the 2 scans, forward/backward, and every end of a search goes
    /// through end_search. A tab / pane switch with the mouse also goes through end_search, from
    /// end_search_if_active_view_changed (#2296).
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

    /// Restarts the timer (`SEARCH_TIMER_ID` / `SEARCH_RESET_TIMEOUT`, #2293).
    ///
    /// All operations during a search (character input, next/previous item, mark all, the toggles)
    /// share the same timer.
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

    /// The string of status bar Part 0 during a search (#2293 / #2315).
    ///
    /// The default (Prefix, all items) is `status-search` as before. When the match method is
    /// Substring, or during a mark search, the tag to that effect is inserted into
    /// `status-search-tagged`.
    ///
    /// **This only assembles and does not write.** The write is in a single place only: the
    /// composition of Part 0 (`StatusUiController::status_part0_text`) returns this during a
    /// search. If the search side wrote directly, the selection change notification of the file
    /// list (which arrives late at the next `WM_PAINT` exit) or an asynchronous completion
    /// notification would overwrite it with the count display, and the query would disappear
    /// although a search is in progress (#2315).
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

    /// Whether the display name matches the current hit condition (the common decision for the
    /// mark-all of `Ctrl+Space`, the scan and the current item check; #2293). During a mark search
    /// only checked rows count as hits.
    ///
    /// **Every hit decision of incremental search goes through here.** The definition of the rule
    /// itself is in
    /// [`IncrementalMatcher::is_hit`](crate::application::incremental_matcher::IncrementalMatcher::is_hit),
    /// and this is one of its callers (the scroll markers of the file list view, #2294, are
    /// another caller). Adding more places that call `SearchState::matches` directly would create
    /// an entry point where the rule drifts only with the mark search on/off.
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

    /// Returns the index of the item in the active pane that matches the current query.
    /// start_after: start the search from the one after this index (from the beginning if None)
    ///
    /// The hit decision is left to [`is_hit`](Self::is_hit) (#864 / #2293). Calling `starts_with`
    /// directly here would make the rule drift from the backward scan and the current item check
    /// at the start of a search.
    pub fn find_matching_item_from(state: &WindowState, start_after: Option<i32>) -> Option<i32> {
        let pane = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())?;
        // Single source (#625): the count and names are taken from the model.
        let lv = pane.active_tab().list_view.as_ref()?;
        let item_count = lv.get_item_count();

        if item_count == 0 {
            return None;
        }

        let start_idx = match start_after {
            Some(idx) => (idx + 1) % item_count,
            None => 0,
        };

        // Search once around, wrapping back to the beginning from start_idx
        for offset in 0..item_count {
            let i = ((start_idx + offset) % item_count) as usize;
            if Self::is_hit(state, lv.as_ref(), i) {
                return Some(i as i32);
            }
        }
        None
    }

    /// Returns, in the backward direction, the index of the item in the active pane that matches
    /// the current query.
    /// start_before: start the search in reverse order from the one before this index (from the
    /// end if None)
    ///
    /// As in the forward direction, the hit decision is left to [`is_hit`](Self::is_hit) (#864 /
    /// #2293).
    pub fn find_matching_item_before(
        state: &WindowState,
        start_before: Option<i32>,
    ) -> Option<i32> {
        let pane = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())?;
        // Single source (#625): the count and names are taken from the model.
        let lv = pane.active_tab().list_view.as_ref()?;
        let item_count = lv.get_item_count();

        if item_count == 0 {
            return None;
        }

        let start_idx = match start_before {
            Some(idx) => (idx - 1 + item_count) % item_count,
            None => item_count - 1,
        };

        // Search once around in reverse order, wrapping back to the end from start_idx
        for offset in 0..item_count {
            let i = ((start_idx - offset + item_count) % item_count) as usize;
            if Self::is_hit(state, lv.as_ref(), i) {
                return Some(i as i32);
            }
        }
        None
    }
}
