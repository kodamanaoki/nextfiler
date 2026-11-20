use super::KeyboardHandler;
use super::binding::{self, Chord, IncrementalSearchKeys, SearchDirection};
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::windows::window_state::{
    RolesController, SearchController, StatusUiController, WindowState,
};
use windows::Win32::Foundation::LRESULT;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_SPACE, VK_TAB, VK_UP};

/// The behavior that `handle_search` should take from a chord (#1380 / #2293).
///
/// The start modifier is decided from the settings by [`IncrementalSearchKeys`], so the branches
/// from when `Ctrl` was looked at directly (forward / backward / append a character / not a
/// target) were cut out into a pure function that takes the effective value as an argument
/// (because the global [`binding::isearch_keys`] cannot be swapped from tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IsearchAction {
    /// Start the search for the next candidate (forward).
    Forward,
    /// Start the search for the previous candidate (backward).
    Backward,
    /// Append a character to the matching word during a search.
    Append,
    /// Mark all the rows that are hits (`Ctrl+Space`, #2293).
    MarkAll,
    /// Move to the next hit (`↓`, #2293).
    NextHit,
    /// Move to the previous hit (`↑`, #2293).
    PrevHit,
    /// Toggle the match mode (`Tab`, #2293).
    ToggleMatchMode,
    /// Toggle the mark search (`Shift+Space`, #2293).
    ToggleMarkedOnly,
    /// Not a target of the incremental search (left to the search end processing of
    /// `handler.rs`).
    None,
}

/// The chord judgment of the operations that work only during a search (#2293, the table above).
/// It returns a result only when the modifiers match exactly (for example `Ctrl+Shift+Space`
/// matches neither operation and gives `None`).
fn search_ops_action(chord: Chord) -> Option<IsearchAction> {
    match chord.key {
        k if k == VK_SPACE.0 => {
            if chord.ctrl && !chord.shift && !chord.alt {
                Some(IsearchAction::MarkAll)
            } else if chord.shift && !chord.ctrl && !chord.alt {
                Some(IsearchAction::ToggleMarkedOnly)
            } else {
                None
            }
        }
        k if k == VK_TAB.0 && !chord.ctrl && !chord.shift && !chord.alt => {
            Some(IsearchAction::ToggleMatchMode)
        }
        k if k == VK_UP.0 && !chord.ctrl && !chord.shift && !chord.alt => {
            Some(IsearchAction::PrevHit)
        }
        k if k == VK_DOWN.0 && !chord.ctrl && !chord.shift && !chord.alt => {
            Some(IsearchAction::NextHit)
        }
        _ => None,
    }
}

/// Whether, during a search, among the pass-through set of `ListViewKeyHandler` (arrow keys,
/// etc.), the key should be forwarded to the main window so that the search's hit movement
/// (`↑`/`↓`) takes priority over the control default (#2293).
///
/// Only `VK_UP` / `VK_DOWN` without modifiers are targets — `Shift+↓` (range selection) passes
/// through to the list's default as before.
pub fn forwards_during_search(vkey: u16, ctrl: bool, shift: bool, alt: bool) -> bool {
    (vkey == VK_UP.0 || vkey == VK_DOWN.0) && !ctrl && !shift && !alt
}

/// Returns an [`IsearchAction`] from `chord`, the effective start modifier `keys`, whether a
/// search is in progress `is_searching`, and whether the list/tree has focus `in_view_focus`.
///
/// When a search is in progress and `in_view_focus` holds, the search-only operations of the
/// table above (`Ctrl+Space`, etc.) are checked before the A-Z judgment — these are not letters,
/// so if the letter check came first, they would always fall to `None`.
///
/// Otherwise as before: anything other than A-Z is always `None`. If it is a start key
/// (`keys.direction` is `Some`), that direction. If it is not a start key, only a keystroke
/// during a search without `Ctrl`/`Alt` (no modifier, or `Shift` only) is treated as appending a
/// character — a non-start chord with `Ctrl` or `Alt` (for example `Ctrl+Alt+K`) is not appended
/// even during a search.
fn isearch_action(
    chord: Chord,
    keys: IncrementalSearchKeys,
    is_searching: bool,
    in_view_focus: bool,
) -> IsearchAction {
    if is_searching
        && in_view_focus
        && let Some(action) = search_ops_action(chord)
    {
        return action;
    }

    if !(0x41..=0x5A).contains(&chord.key) {
        return IsearchAction::None;
    }

    match keys.direction(chord) {
        Some(SearchDirection::Forward) => IsearchAction::Forward,
        Some(SearchDirection::Backward) => IsearchAction::Backward,
        None => {
            if is_searching && !chord.ctrl && !chord.alt {
                IsearchAction::Append
            } else {
                IsearchAction::None
            }
        }
    }
}

impl KeyboardHandler {
    pub fn handle_search(
        state: &mut WindowState,
        window: windows::Win32::Foundation::HWND,
        chord: Chord,
        in_view_focus: bool,
    ) -> Option<LRESULT> {
        let c = (chord.key as u8) as char;

        match isearch_action(
            chord,
            binding::isearch_keys(),
            state.ui.search_state.is_searching,
            in_view_focus,
        ) {
            IsearchAction::None => None,
            // Mark all the rows that are hits (`Ctrl+Space`, #2293).
            IsearchAction::MarkAll => {
                let hits = Self::mark_all_hits(state);
                if hits == 0 {
                    Self::show_isearch_toast(state, crate::fl!("toast-isearch-mark-none"));
                } else {
                    // Make whether commands are available (`update_command_states`) follow the
                    // change of the marks. Part 0 needs no write-back here, because during a
                    // search the composition returns the search display (#2315).
                    StatusUiController::update_status_bar(state);
                }
                SearchController::restart_timer(window);
                Some(LRESULT(0))
            }
            // Move to the next hit (`↓`, #2293). The same `last_match_index` basis and wraparound
            // as the existing next-item search.
            IsearchAction::NextHit => {
                state.ui.search_state.last_input = std::time::Instant::now();
                Self::perform_search_and_jump(state, true);
                SearchController::restart_timer(window);
                Some(LRESULT(0))
            }
            // Move to the previous hit (`↑`, #2293).
            IsearchAction::PrevHit => {
                state.ui.search_state.last_input = std::time::Instant::now();
                Self::perform_search_and_jump_backward(state, true);
                SearchController::restart_timer(window);
                Some(LRESULT(0))
            }
            // Toggle the match mode (`Tab`, #2293). A temporary switch only for the duration of
            // that search.
            IsearchAction::ToggleMatchMode => {
                state.ui.search_state.toggle_match_mode();
                Self::reconcile_search_cursor_after_toggle(state);
                SearchController::restart_timer(window);
                Some(LRESULT(0))
            }
            // Toggle the mark search (`Shift+Space`, #2293). If there is not a single mark
            // at the moment of trying to turn it on, it is refused and not switched (turning it
            // back off is always allowed).
            IsearchAction::ToggleMarkedOnly => {
                if state.ui.search_state.marked_only() {
                    state.ui.search_state.set_marked_only(false);
                    Self::reconcile_search_cursor_after_toggle(state);
                } else if Self::active_list_has_any_marks(state) {
                    state.ui.search_state.set_marked_only(true);
                    Self::reconcile_search_cursor_after_toggle(state);
                } else {
                    Self::show_isearch_toast(state, crate::fl!("toast-isearch-no-marks"));
                }
                SearchController::restart_timer(window);
                Some(LRESULT(0))
            }
            IsearchAction::Append => {
                Self::handle_search_input(state, window, c);
                Some(LRESULT(0))
            }
            // The start key of the backward search (default Ctrl+Shift).
            IsearchAction::Backward => {
                let c_lower = c.to_ascii_lowercase();
                if state.ui.search_state.is_searching
                    && state.ui.search_state.query().ends_with(c_lower)
                {
                    // Previous-item search: move to a match before the current position
                    state.ui.search_state.last_input = std::time::Instant::now();
                    Self::perform_search_and_jump_backward(state, true);
                    SearchController::restart_timer(window);
                } else {
                    // New backward search: search in reverse order from the one before the
                    // current cursor position
                    let current_focused_index = {
                        let active_pane =
                            &state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()];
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
                Some(LRESULT(0))
            }
            // The start key of the forward search (default Shift): always processed as search input
            // (a new start or an append).
            IsearchAction::Forward => {
                let c_lower = c.to_ascii_lowercase();
                if state.ui.search_state.is_searching
                    && state.ui.search_state.query().ends_with(c_lower)
                {
                    state.ui.search_state.last_input = std::time::Instant::now();
                    Self::perform_search_and_jump(state, true);
                    // Set again in order to reset the timer
                    SearchController::restart_timer(window);
                } else {
                    // If the current item already matches the new query, jump to the **next**
                    // match after it.
                    //
                    // The judgment is made **after** the matcher is built by `start_search`
                    // (#864). If `starts_with` were written directly here, only this side would
                    // miss the names that the scan side hits with migemo, and although the same
                    // key is pressed, only the first time would stay at the current position.
                    SearchController::start_search(state, window, c);

                    let current_focused_index = {
                        let active_pane =
                            &state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()];
                        active_pane
                            .active_tab()
                            .list_view
                            .as_ref()
                            .and_then(|lv| lv.get_focused_item_index())
                    };
                    let start_from_current = current_focused_index.is_some_and(|idx| {
                        let active_pane =
                            &state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()];
                        active_pane
                            .active_tab()
                            .list_view
                            .as_ref()
                            .is_some_and(|lv| {
                                SearchController::is_hit(state, lv.as_ref(), idx as usize)
                            })
                    });

                    if start_from_current {
                        state.ui.search_state.last_match_index = current_focused_index;
                        Self::perform_search_and_jump(state, true);
                    } else {
                        Self::perform_search_and_jump(state, false);
                    }
                }
                Some(LRESULT(0))
            }
        }
    }

    /// The loading of the migemo dictionary has finished (#864,
    /// `AppMessage::MigemoDictionaryLoaded`).
    ///
    /// For what was typed during the loading, the query has been reset to the last 1 character
    /// every time there was no hit (that behavior is correct, as before). Now that the dictionary
    /// has arrived, the **keystroke sequence itself** may hit, so it is evaluated again with that,
    /// and adopted if it hits.
    ///
    /// If it does not hit, return to the current query — to avoid, in the case where the
    /// keystroke sequence was a mere typo, only the query display on the screen growing on its
    /// own.
    pub fn on_migemo_dictionary_loaded(state: &mut WindowState) {
        if !state.ui.search_state.is_searching {
            return;
        }
        let dict = state.ui.migemo.dictionary();
        let typed = state.ui.search_state.typed().to_string();
        if typed == state.ui.search_state.query() {
            // What was typed is the query as it is. Redoing the scan is enough.
            Self::perform_search_and_jump(state, false);
            return;
        }

        let fallback = state.ui.search_state.query().to_string();
        state.ui.search_state.restore_typed(dict.clone());
        if SearchController::find_matching_item_from(state, None).is_some() {
            state.ui.search_state.last_match_index = None;
            Self::perform_search_and_jump(state, false);
        } else {
            // A keystroke sequence migemo leaves undecided (`ka`, #3063) is not a typo, but it
            // does not replace the current query either (that may be a hit, `h` on `help.txt`).
            // It is remembered like an undecided query reset in `handle_search_input`, so the
            // next character is tried on it first (`kai` → `会議`).
            let undecided = state.ui.search_state.migemo_undecided();
            state
                .ui
                .search_state
                .reset_query_keeping_typed(fallback, dict);
            if undecided {
                state.ui.search_state.set_undecided(typed);
            }
            // The only branch that does not redo the scan (it merely put the query back). As in
            // the other 3 places, since the matcher may have changed, the highlight is made to
            // follow here too (#1469 M2).
            SearchController::sync_highlight(state);
        }
    }

    pub fn perform_search_and_jump_backward(state: &mut WindowState, find_prev: bool) {
        // If the loading of the dictionary has finished in the background, make the matcher follow
        // it before the scan (#864). The next-item and previous-item searches do not go through
        // `set_query`, so if it is not picked up here, "even after the loading completes, only
        // that search does not hit Japanese names" remains.
        let dict = state.ui.migemo.dictionary();
        state.ui.search_state.sync_matcher(dict);

        let start_from = if find_prev {
            state.ui.search_state.last_match_index
        } else {
            None
        };

        if let Some(index) = SearchController::find_matching_item_before(state, start_from) {
            Self::apply_jump(state, index);
        }

        StatusUiController::update_status_info(state);
        SearchController::sync_highlight(state);
    }

    pub fn perform_search_and_jump(state: &mut WindowState, find_next: bool) {
        // As with the backward direction, follow the swap of the dictionary before the scan (#864).
        let dict = state.ui.migemo.dictionary();
        state.ui.search_state.sync_matcher(dict);

        let start_from = if find_next {
            state.ui.search_state.last_match_index
        } else {
            None
        };

        if let Some(index) = SearchController::find_matching_item_from(state, start_from) {
            Self::apply_jump(state, index);
        }

        StatusUiController::update_status_info(state);
        SearchController::sync_highlight(state);
    }

    /// Moves the cursor to the jump destination (highlighted selection, making it visible, posting
    /// the role resolution, and updating `last_match_index`, #2293). Used in common by the
    /// forward / backward scan jumps and the search-only operations (the move after toggling the
    /// match mode or the mark search).
    ///
    /// Call [`RolesController::update_roles_viewport_for_active_tab`] **after releasing the borrow
    /// of the view** — `ensure_visible` does not notify the parent of the scroll, so the role
    /// resolution (icons / thumbnails) of the rows that came into view must be posted explicitly
    /// here (#1116).
    fn apply_jump(state: &mut WindowState, index: i32) {
        let pane_index = state.ui.pane_manager.active_pane_index();
        if let Some(lv) = &state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .list_view
        {
            lv.clear_all_selection_and_focus();
            lv.set_selected_item(index);
            lv.ensure_visible(index);
        }
        RolesController::update_roles_viewport_for_active_tab(state, pane_index);
        state.ui.search_state.last_match_index = Some(index);
    }

    /// Marks all the rows of the active pane's list that match the current hit condition
    /// (`SearchController::is_hit`) (`Ctrl+Space`, #2293). Existing checks are kept and added to
    /// (`..` is excluded by [`ItemListController::on_mark_indices`]).
    ///
    /// **The judgment is made per row (display-order index)** — if it were checked by name, in a
    /// view that flattens multiple folders like `search://`, even non-hit rows with the same name
    /// would be marked (the convention of [`specs.rs`](crate::presentation::components::specs):
    /// do not check by name within the same pane).
    ///
    /// The return value is the number of rows that hit (if 0, the caller refuses with a toast).
    ///
    /// [`ItemListController::on_mark_indices`]:
    ///     crate::presentation::itemviews::controller::ItemListController::on_mark_indices
    fn mark_all_hits(state: &mut WindowState) -> usize {
        let pane_index = state.ui.pane_manager.active_pane_index();
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return 0;
        };
        let Some(lv) = pane.active_tab().list_view.as_ref() else {
            return 0;
        };
        let item_count = lv.get_item_count().max(0) as usize;

        let indices: Vec<usize> = (0..item_count)
            .filter(|&i| SearchController::is_hit(state, lv.as_ref(), i))
            .collect();
        if indices.is_empty() {
            return 0;
        }

        lv.mark_indices(&indices)
    }

    /// Whether the active pane's list has even one checked row (the judgment of whether
    /// `Shift+Space` can be turned on, #2293).
    fn active_list_has_any_marks(state: &WindowState) -> bool {
        state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .and_then(|pane| pane.active_tab().list_view.as_ref())
            .is_some_and(|lv| lv.has_any_checked())
    }

    /// Realigns the cursor after toggling the match mode or the mark search (#2293).
    ///
    /// If the cursor row ([`get_focused_item_index`](crate::presentation::components::specs::ListViewOperation::get_focused_item_index))
    /// is still a hit under the new condition, it is not moved and only `last_match_index` is
    /// aligned to it. If it is not a hit, search forward from after the cursor and move. If
    /// nothing is a hit, do not move (the query is kept, not reset to 1 character). Finally, the
    /// status bar display and the highlight are made to follow.
    fn reconcile_search_cursor_after_toggle(state: &mut WindowState) {
        let pane_index = state.ui.pane_manager.active_pane_index();
        let cursor_index = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .list_view
            .as_ref()
            .and_then(|lv| lv.get_focused_item_index());

        let still_hit = match (
            cursor_index,
            state.ui.pane_manager.panes[pane_index]
                .active_tab()
                .list_view
                .as_ref(),
        ) {
            (Some(idx), Some(lv)) => SearchController::is_hit(state, lv.as_ref(), idx as usize),
            _ => false,
        };

        if still_hit {
            state.ui.search_state.last_match_index = cursor_index;
        } else if let Some(index) = SearchController::find_matching_item_from(state, cursor_index) {
            Self::apply_jump(state, index);
        }
        // If nothing is a hit, do not move (the query is kept).

        StatusUiController::update_status_info(state);
        SearchController::sync_highlight(state);
    }

    /// The toast shown when an operation during a search is refused (#2293).
    fn show_isearch_toast(state: &mut WindowState, message: String) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::info(message));
        }
    }

    pub fn handle_search_input(
        state: &mut WindowState,
        window: windows::Win32::Foundation::HWND,
        c: char,
    ) {
        let c_lower = c.to_ascii_lowercase();

        // Reset the timer
        SearchController::restart_timer(window);

        // Take the dictionary out as an `Arc` and then pass it (so that it can coexist with the
        // mutable borrow of `search_state`).
        let dict = state.ui.migemo.dictionary();

        // A query that migemo left undecided before the last reset (#3063) gets the first try:
        // `ka` (`か`, over the candidate limit) was reset to `a`, and `kai` (`かい` → `会議`) is
        // what the user is spelling. If the retry hits, it becomes the query.
        if let Some(mut retry) = state.ui.search_state.take_undecided() {
            retry.push(c_lower);
            let visible = state.ui.search_state.query().to_string();
            state
                .ui
                .search_state
                .reset_query_keeping_typed(retry.clone(), dict.clone());
            if SearchController::find_matching_item_from(state, None).is_some() {
                Self::finish_search_input(state);
                return;
            }
            // Still undecided (`shi`): keep it for the next character. A miss that migemo did
            // decide drops it. Either way the visible query goes on as before.
            if state.ui.search_state.migemo_undecided() {
                state.ui.search_state.set_undecided(retry);
            }
            state
                .ui
                .search_state
                .reset_query_keeping_typed(visible, dict.clone());
        }

        state.ui.search_state.extend_query(c_lower, dict.clone());

        // If the extended query has no hit, replace it with a query of only the 1 character just
        // typed and search again.
        //
        // **This behavior is constant regardless of whether a dictionary exists or its loading
        // state** (#864). If the reset were stopped only during the loading, the way ASCII
        // prefix matching hits would change from before during that time (it would become
        // impossible to jump to `nice.txt`). What was typed is kept separately by
        // `SearchState::typed`, so when the dictionary arrives late, it can simply be evaluated
        // again with that ([`on_migemo_dictionary_loaded`]).
        //
        // A query migemo left undecided (#3063; `ka`, `sh`: over the candidate limit, so only
        // ASCII was looked at) is reset too -- keeping it would stop `Shift+S` → `help` from
        // jumping to `help.txt` at `h` -- but it is remembered, and the next character is tried
        // on it first (above).
        //
        // [`on_migemo_dictionary_loaded`]: Self::on_migemo_dictionary_loaded
        if SearchController::find_matching_item_from(state, None).is_none() {
            if state.ui.search_state.migemo_undecided() && !state.ui.search_state.has_undecided() {
                let undecided = state.ui.search_state.query().to_string();
                state.ui.search_state.set_undecided(undecided);
            }
            state
                .ui
                .search_state
                .reset_query_keeping_typed(c_lower.to_string(), dict);
        }
        Self::finish_search_input(state);
    }

    /// The common tail of [`handle_search_input`](Self::handle_search_input): stamps the input
    /// time and jumps to the first hit of the query that was settled on.
    fn finish_search_input(state: &mut WindowState) {
        state.ui.search_state.last_input = std::time::Instant::now();
        state.ui.search_state.last_match_index = None;
        Self::perform_search_and_jump(state, false);
    }
}

#[cfg(test)]
mod migemo_wiring_tests {
    //! That migemo (#864) reaches **all 3 entry points of the incremental search**.
    //!
    //! The hit judgment originally had `starts_with` written directly in 3 places: the forward
    //! scan, the backward scan, and "whether the current item is already a hit" at the start of a
    //! search. The judgment was gathered into [`SearchState::matches`] for that reason, but
    //! **gathering it and the 3 entry points actually passing through it are different things**
    //! (#708). This looks at the latter — if even one goes back to a direct write, Japanese names
    //! stop hitting only on that route.

    use super::*;
    use crate::application::migemo::MigemoDictionary;
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, seed_list_with_viewport,
    };
    use std::path::PathBuf;
    use windows::Win32::Foundation::HWND;

    fn item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\{name}")),
            FileType::File,
            0,
            None,
            0,
        )
    }

    /// A list with `決算資料.xlsx` placed third. The neighbors have alphabetic names, so with ASCII
    /// prefix matching `kessan` hits none of them (i.e. if it hits, migemo is working).
    fn state_with_japanese_names() -> WindowState {
        let mut state = create_test_state();
        seed_list_with_viewport(
            &mut state,
            vec![
                item("alpha.txt"),
                item("bravo.txt"),
                item("決算資料.xlsx"),
                item("charlie.txt"),
            ],
            10,
        );
        state
            .ui
            .migemo
            .set_dictionary_for_test(MigemoDictionary::parse("けっさん\t決算\n"));
        state
    }

    /// Entry point 1: the forward scan (the first jump of `Shift+[A-Z]`, the next-item search).
    #[test]
    fn forward_scan_finds_japanese_name_by_romaji() {
        let mut state = state_with_japanese_names();
        let dict = state.ui.migemo.dictionary();
        state.ui.search_state.set_query("kessan", dict);

        assert_eq!(
            SearchController::find_matching_item_from(&state, None),
            Some(2),
            "the forward scan hits a Japanese name by romaji"
        );
    }

    /// Entry point 2: the backward scan (`Ctrl+Shift+[A-Z]`).
    #[test]
    fn backward_scan_finds_japanese_name_by_romaji() {
        let mut state = state_with_japanese_names();
        let dict = state.ui.migemo.dictionary();
        state.ui.search_state.set_query("kessan", dict);

        assert_eq!(
            SearchController::find_matching_item_before(&state, None),
            Some(2),
            "the backward scan hits by the same rule"
        );
    }

    /// Entry point 3: "whether the current item is already a hit" at the start of a search.
    ///
    /// If it is a hit, proceed to the **next** match. If only this place stayed `starts_with`,
    /// even pressing `Shift+K` with the cursor already on `決算資料.xlsx` would search again from
    /// the top and stay on the same row (it moves only after pressing the same key once more).
    ///
    /// The crux of this test is to place **2** hits and put the cursor on the first. With only
    /// one, both "from the current item to the next" and "from the top" land on the same row by
    /// wraparound, so the result does not change whichever way the judgment goes = a test that
    /// cannot watch over entry point 3.
    #[test]
    fn start_search_sees_the_current_item_through_the_same_rule() {
        let mut state = create_test_state();
        seed_list_with_viewport(
            &mut state,
            vec![
                item("alpha.txt"),
                item("決算資料.xlsx"),
                item("bravo.txt"),
                item("決算報告.docx"),
            ],
            10,
        );
        state
            .ui
            .migemo
            .set_dictionary_for_test(MigemoDictionary::parse("けっさん\t決算\n"));

        // Put the cursor on the first hit (index 1).
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("there is a list")
            .set_selected_item(1);

        // `Shift+K`. `k` is the first character of the reading of `決算` (`けっさん`).
        KeyboardHandler::handle_search(
            &mut state,
            HWND::default(),
            Chord {
                key: b'K' as u16,
                ctrl: false,
                shift: true,
                alt: false,
            },
            true,
        );

        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(3),
            "the current item is judged to be a hit and it has advanced to the next hit (index 3). \
             If it stayed at index 1, the current-item check is not looking at migemo"
        );
        assert!(
            state.ui.search_state.has_migemo_candidates(),
            "the migemo candidates are built at the start of the search"
        );
    }

    /// Types `Shift+K` -> `essan` through the normal key input route.
    fn type_kessan(state: &mut WindowState) {
        KeyboardHandler::handle_search(
            state,
            HWND::default(),
            Chord {
                key: b'K' as u16,
                ctrl: false,
                shift: true,
                alt: false,
            },
            true,
        );
        for &c in b"ESSAN" {
            KeyboardHandler::handle_search(
                state,
                HWND::default(),
                Chord {
                    key: c as u16,
                    ctrl: false,
                    shift: false,
                    alt: false,
                },
                true,
            );
        }
    }

    /// Types all the way through, **via the normal key input route**, into a list that has only
    /// Japanese names while the dictionary is loading.
    ///
    /// An end-to-end hole pointed out twice in the review (PR#1321). `handle_search_input` resets
    /// to the last 1 character when the extended query has no hit, so before the dictionary
    /// arrives it misses on every character, and `kessan` collapses down to `n`. Even if only the
    /// matcher is rebuilt, **the original input does not remain**.
    ///
    /// The reset itself happens as before (stopping it would break the ASCII fallback below).
    /// `SearchState::typed` keeps the keystroke sequence separately, and uses it at the point the
    /// dictionary arrives.
    #[test]
    fn typed_input_survives_the_reset_and_is_used_once_the_dictionary_arrives() {
        let mut state = create_test_state();
        // Do not place alphabetic names. If placed, an intermediate query would hit by chance and
        // escape the reset, and the test would pass even without keeping the keystroke sequence.
        seed_list_with_viewport(
            &mut state,
            vec![item("決算資料.xlsx"), item("報告書.docx")],
            10,
        );
        state.ui.migemo.set_loading_for_test();

        type_kessan(&mut state);

        assert_eq!(
            state.ui.search_state.query(),
            "n",
            "the query is reset to the last 1 character as before"
        );
        assert_eq!(
            state.ui.search_state.typed(),
            "kessan",
            "the keystroke sequence remains unaffected by the reset"
        );

        // Loading completes -> processing of the completion notification.
        state
            .ui
            .migemo
            .set_dictionary_for_test(MigemoDictionary::parse("けっさん\t決算\n"));
        KeyboardHandler::on_migemo_dictionary_loaded(&mut state);

        assert_eq!(
            state.ui.search_state.query(),
            "kessan",
            "it hit with the keystroke sequence, so the query also goes back to that"
        );
        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(0),
            "jumps to `決算資料.xlsx`"
        );
    }

    /// **Even during the loading, the way ASCII prefix matching hits is as before.**
    ///
    /// A regression pointed out in the review. In the version that stopped the reset only during
    /// the loading, typing `kessan` in this list left the query as `kessan` with nothing
    /// selected. Regardless of the dictionary state, resetting to `n` and jumping to `nice.txt`
    /// is the behavior as before.
    #[test]
    fn ascii_fallback_is_unchanged_while_the_dictionary_is_loading() {
        let mut state = create_test_state();
        seed_list_with_viewport(&mut state, vec![item("alpha.txt"), item("nice.txt")], 10);
        state.ui.migemo.set_loading_for_test();

        type_kessan(&mut state);

        assert_eq!(
            state.ui.search_state.query(),
            "n",
            "resets to the last 1 character even during the loading"
        );
        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(1),
            "`n` hits `nice.txt` (as before)"
        );
    }

    /// The same in a configuration that does not use a dictionary (control).
    #[test]
    fn ascii_fallback_is_unchanged_without_a_dictionary() {
        let mut state = create_test_state();
        seed_list_with_viewport(&mut state, vec![item("alpha.txt"), item("nice.txt")], 10);
        // The dictionary stays disabled (`Disabled`).

        type_kessan(&mut state);

        assert_eq!(state.ui.search_state.query(), "n");
        assert_eq!(state.ui.search_state.last_match_index, Some(1));
    }

    /// If the keystroke sequence does not hit either, the query display does not grow on its own.
    ///
    /// When the dictionary arrives for a search that ended in a typo, this avoids creating a state
    /// where only the query on the screen grows to `kessan` and nothing is selected.
    #[test]
    fn dictionary_arrival_keeps_the_query_when_the_typed_input_still_misses() {
        let mut state = create_test_state();
        seed_list_with_viewport(&mut state, vec![item("alpha.txt"), item("nice.txt")], 10);
        state.ui.migemo.set_loading_for_test();

        type_kessan(&mut state);
        assert_eq!(
            state.ui.search_state.query(),
            "n",
            "premise: already reset to `n`"
        );

        // A dictionary that cannot look up `けっさん` arrives.
        state
            .ui
            .migemo
            .set_dictionary_for_test(MigemoDictionary::parse("ほうこく\t報告\n"));
        KeyboardHandler::on_migemo_dictionary_loaded(&mut state);

        assert_eq!(
            state.ui.search_state.query(),
            "n",
            "the keystroke sequence does not hit either, so the query is not restored"
        );
        assert_eq!(state.ui.search_state.last_match_index, Some(1));
    }

    /// If the loading of the dictionary finishes in the middle of a search, migemo takes effect
    /// from the next jump.
    ///
    /// Right after startup the dictionary is loaded in the background, and a query typed in the
    /// meantime is fixed to the ASCII matcher. **The next-item search does not go through
    /// `set_query`**, so unless the entry of the scan follows the dictionary, "although the loading
    /// has finished, only that search does not hit Japanese names" remains. This checks that the
    /// entry of the scan (`perform_search_and_jump`) picks it up.
    #[test]
    fn jump_picks_up_a_dictionary_that_finished_loading_mid_search() {
        let mut state = create_test_state();
        seed_list_with_viewport(
            &mut state,
            vec![item("alpha.txt"), item("bravo.txt"), item("決算資料.xlsx")],
            10,
        );

        // The state where `kessan` was typed during the loading (there is no dictionary yet).
        state.ui.search_state.set_query("kessan", None);
        KeyboardHandler::perform_search_and_jump(&mut state, false);
        assert_eq!(
            state.ui.search_state.last_match_index, None,
            "premise: without a dictionary, Japanese names are not hit"
        );

        // The loading completes here.
        state
            .ui
            .migemo
            .set_dictionary_for_test(MigemoDictionary::parse("けっさん\t決算\n"));

        // It hits even with the next-item search (the route that does not go through `set_query`).
        KeyboardHandler::perform_search_and_jump(&mut state, true);
        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(2),
            "after the loading completes, it jumps to the Japanese name with the same query"
        );
    }

    /// The backward scan also follows the dictionary in the same way.
    #[test]
    fn backward_jump_picks_up_a_dictionary_that_finished_loading() {
        let mut state = create_test_state();
        seed_list_with_viewport(
            &mut state,
            vec![item("alpha.txt"), item("bravo.txt"), item("決算資料.xlsx")],
            10,
        );
        state.ui.search_state.set_query("kessan", None);

        state
            .ui
            .migemo
            .set_dictionary_for_test(MigemoDictionary::parse("けっさん\t決算\n"));

        KeyboardHandler::perform_search_and_jump_backward(&mut state, false);
        assert_eq!(state.ui.search_state.last_match_index, Some(2));
    }

    /// Without a dictionary, all 3 entry points are as before (the second acceptance criterion).
    #[test]
    fn without_dictionary_all_entry_points_keep_ascii_behaviour() {
        let mut state = create_test_state();
        seed_list_with_viewport(
            &mut state,
            vec![item("alpha.txt"), item("決算資料.xlsx"), item("kessan.txt")],
            10,
        );
        state.ui.search_state.set_query("kessan", None);

        assert_eq!(
            SearchController::find_matching_item_from(&state, None),
            Some(2),
            "without a dictionary, only `kessan.txt` hits by ASCII prefix matching"
        );
        assert_eq!(
            SearchController::find_matching_item_before(&state, None),
            Some(2),
            "the backward direction is the same"
        );
        assert!(
            !state.ui.search_state.has_migemo_candidates(),
            "it has no candidate set"
        );
    }

    /// Types `Shift+<first>` and then `rest` without a modifier, through the normal key route.
    fn type_keys(state: &mut WindowState, first: u8, rest: &[u8]) {
        KeyboardHandler::handle_search(
            state,
            HWND::default(),
            Chord {
                key: first as u16,
                ctrl: false,
                shift: true,
                alt: false,
            },
            true,
        );
        type_keys_without_shift(state, rest);
    }

    /// The folder of #3063 (found in #3026 C-40). `会議資料.txt` is index 2.
    fn state_with_kaigi_folder() -> WindowState {
        let mut state = create_test_state();
        seed_list_with_viewport(
            &mut state,
            vec![
                item("kessan_memo.txt"),
                item("readme.txt"),
                item("会議資料.txt"),
                item("決算報告.txt"),
                item("請求書.txt"),
            ],
            10,
        );
        state
    }

    /// A dictionary in which the syllable `か` alone is over the candidate limit, as in
    /// yet-another-migemo-dict (12,268 candidates), while `かい` is narrow.
    fn dict_with_broad_ka() -> MigemoDictionary {
        let mut text = String::from("かいぎ\t会議\nけっさん\t決算\nせいきゅう\t請求\n");
        for i in 0..(crate::application::migemo::MAX_CANDIDATES + 10) {
            // `し` is over the limit as well, so `sh` is undecided too (as in the real dictionary).
            text.push_str(&format!("か{i}\tダミー{i}\nし{i}\tダミー{i}\n"));
        }
        MigemoDictionary::parse(&text)
    }

    fn focused_index(state: &WindowState) -> Option<i32> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .and_then(|lv| lv.get_focused_item_index())
    }

    /// #3063: a broad first syllable (`ka` → `か`, over the candidate limit) followed by a narrow
    /// one (`kai` → `かい`) reaches `会議資料.txt`.
    ///
    /// Before the fix `ka` found no ASCII hit, was reset to `a` and forgotten, so `kai` was never
    /// looked up and `kaigi` ended up as `gi` on an unrelated item. Now `ka` is still reset (as
    /// before) but remembered, and `i` is tried on it first.
    #[test]
    fn broad_first_syllable_then_narrow_reaches_kaigi() {
        let mut state = state_with_kaigi_folder();
        state
            .ui
            .migemo
            .set_dictionary_for_test(dict_with_broad_ka());

        type_keys(&mut state, b'K', b"A");
        assert_eq!(
            state.ui.search_state.query(),
            "a",
            "the reset to the last character happens as before"
        );
        assert_eq!(
            focused_index(&state),
            Some(0),
            "nothing matches `a`, so the cursor stays on `kessan_memo.txt`"
        );

        type_keys_without_shift(&mut state, b"I");
        assert_eq!(
            state.ui.search_state.query(),
            "kai",
            "the remembered `ka` is tried first and `kai` hits"
        );
        assert_eq!(state.ui.search_state.last_match_index, Some(2));

        type_keys_without_shift(&mut state, b"GI");
        assert_eq!(state.ui.search_state.query(), "kaigi");
        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(2),
            "`kaigi` moves to `会議資料.txt`"
        );
    }

    /// The other side of #3063 (a review finding on the first fix): with a dictionary, an
    /// undecided query (`sh` → `し`) is still reset, so the ASCII restart `Shift+S` → `help`
    /// reaches `help.txt` exactly as without a dictionary.
    #[test]
    fn undecided_query_still_resets_for_the_ascii_restart() {
        let mut state = create_test_state();
        seed_list_with_viewport(&mut state, vec![item("setup.exe"), item("help.txt")], 10);
        state
            .ui
            .migemo
            .set_dictionary_for_test(dict_with_broad_ka());

        type_keys(&mut state, b'S', b"H");
        assert_eq!(state.ui.search_state.query(), "h");
        assert_eq!(state.ui.search_state.last_match_index, Some(1));

        type_keys_without_shift(&mut state, b"ELP");
        assert_eq!(state.ui.search_state.query(), "help");
        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(1),
            "`help` stays on `help.txt`"
        );
    }

    /// #3063 on the late-dictionary route: `ka` typed while the dictionary loads collapses to `a`
    /// (as before); when the dictionary arrives the keystroke sequence `ka` is undecided rather
    /// than a typo, so it is remembered and the next `i` reaches `会議資料.txt`.
    #[test]
    fn dictionary_arrival_remembers_an_undecided_typed_query() {
        let mut state = state_with_kaigi_folder();
        state.ui.migemo.set_loading_for_test();

        type_keys(&mut state, b'K', b"A");
        assert_eq!(
            state.ui.search_state.query(),
            "a",
            "premise: during the loading the reset happens as before"
        );

        state
            .ui
            .migemo
            .set_dictionary_for_test(dict_with_broad_ka());
        KeyboardHandler::on_migemo_dictionary_loaded(&mut state);

        type_keys_without_shift(&mut state, b"I");
        assert_eq!(state.ui.search_state.query(), "kai");
        assert_eq!(state.ui.search_state.last_match_index, Some(2));
    }

    /// The arrival of the dictionary does not replace a query that hits with an undecided
    /// keystroke sequence (a review finding on the first fix): `h` on `help.txt` stays `h`, and
    /// `e` goes on to `he`.
    #[test]
    fn dictionary_arrival_keeps_a_hitting_query_over_an_undecided_one() {
        let mut state = create_test_state();
        seed_list_with_viewport(&mut state, vec![item("setup.exe"), item("help.txt")], 10);
        state.ui.migemo.set_loading_for_test();

        type_keys(&mut state, b'S', b"H");
        assert_eq!(state.ui.search_state.query(), "h", "premise");
        assert_eq!(state.ui.search_state.last_match_index, Some(1), "premise");

        state
            .ui
            .migemo
            .set_dictionary_for_test(dict_with_broad_ka());
        KeyboardHandler::on_migemo_dictionary_loaded(&mut state);
        assert_eq!(
            state.ui.search_state.query(),
            "h",
            "the query that hits is not replaced by `sh`"
        );
        assert_eq!(focused_index(&state), Some(1));

        type_keys_without_shift(&mut state, b"E");
        assert_eq!(state.ui.search_state.query(), "he");
        assert_eq!(state.ui.search_state.last_match_index, Some(1));
    }

    /// Types `keys` without a modifier during a search.
    fn type_keys_without_shift(state: &mut WindowState, keys: &[u8]) {
        for &key in keys {
            KeyboardHandler::handle_search(
                state,
                HWND::default(),
                Chord {
                    key: key as u16,
                    ctrl: false,
                    shift: false,
                    alt: false,
                },
                true,
            );
        }
    }
}

/// The wiring of the match-range highlight (#1469 M2). Fails if even one of the 4 call sites of
/// `SearchController::sync_highlight` (forward/backward jump, `end_search`, the migemo fallback
/// branch) is missing.
#[cfg(test)]
mod search_highlight_wiring_tests {
    use super::*;
    use crate::application::incremental_matcher::IncrementalMatcher;
    use crate::application::migemo::MigemoDictionary;
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use crate::presentation::windows::window_state::SearchController;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, enable_role_resolve_jobs,
    };
    use crate::tests::mocks::MockListView;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use windows::Win32::Foundation::HWND;

    type HighlightHandle = Arc<Mutex<Option<Arc<IncrementalMatcher>>>>;

    fn item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\{name}")),
            FileType::File,
            0,
            None,
            0,
        )
    }

    /// Plugs an observable `MockListView` into `pane_idx`/`tab_index`, and returns a handle for
    /// peeking at the value handed out by `set_search_highlight`.
    fn attach_highlight_mock(
        state: &mut WindowState,
        pane_idx: usize,
        tab_index: usize,
    ) -> HighlightHandle {
        let mock = MockListView::new();
        mock.set_viewport(0, 10);
        let handle = mock.search_highlight.clone();
        state.ui.pane_manager.panes[pane_idx].tabs[tab_index].list_view = Some(Box::new(mock));
        handle
    }

    fn seed_active_pane(state: &mut WindowState, items: Vec<FileItem>) -> HighlightHandle {
        let handle = attach_highlight_mock(state, 0, 0);
        enable_role_resolve_jobs(state);
        crate::presentation::windows::window_state::DirectoryListingController::apply_items_to_pane(
            state, 0, items, None, true,
        )
        .expect("apply_items_to_pane should succeed");
        handle
    }

    fn current(handle: &HighlightHandle) -> Option<Arc<IncrementalMatcher>> {
        handle.lock().unwrap().clone()
    }

    fn state_with_names() -> (WindowState, HighlightHandle) {
        let mut state = create_test_state();
        let handle = seed_active_pane(
            &mut state,
            vec![item("alpha.txt"), item("bravo.txt"), item("charlie.txt")],
        );
        (state, handle)
    }

    /// No highlight is handed out while not searching (a check of the premise).
    #[test]
    fn no_highlight_before_searching() {
        let (state, handle) = state_with_names();
        assert!(!state.ui.search_state.is_searching);
        assert!(current(&handle).is_none());
    }

    /// After any of the start, additional input, next item, Backspace equivalent, and dictionary
    /// loading completion (fallback), the active view's highlight matches the current matcher, and
    /// it is removed by `end_search`.
    #[test]
    fn highlight_follows_every_entry() {
        let (mut state, handle) = state_with_names();
        let window = HWND::default();

        // Entry point 1: the start of a search (via `start_search`).
        SearchController::start_search(&mut state, window, 'a');
        KeyboardHandler::perform_search_and_jump(&mut state, false);
        assert!(state.ui.search_state.is_searching);
        assert!(
            Arc::ptr_eq(
                &current(&handle).expect("the highlight is attached after the start"),
                state.ui.search_state.matcher()
            ),
            "right after the start, the highlight's matcher does not match the current matcher"
        );

        // Entry point 2: additional input (`handle_search_input`).
        KeyboardHandler::handle_search_input(&mut state, window, 'l');
        assert!(
            Arc::ptr_eq(
                &current(&handle).expect("the highlight is also attached after additional input"),
                state.ui.search_state.matcher()
            ),
            "after additional input, the highlight's matcher has not followed"
        );

        // Entry point 3: the next-item search.
        KeyboardHandler::perform_search_and_jump(&mut state, true);
        assert!(
            Arc::ptr_eq(
                &current(&handle)
                    .expect("the highlight is also attached after the next-item search"),
                state.ui.search_state.matcher()
            ),
            "after the next-item search, the highlight's matcher has not followed"
        );

        // Entry point 4: the Backspace equivalent (`pop_char` + `perform_search_and_jump`).
        let dict = state.ui.migemo.dictionary();
        state.ui.search_state.pop_char(dict);
        KeyboardHandler::perform_search_and_jump(&mut state, false);
        assert!(
            Arc::ptr_eq(
                &current(&handle)
                    .expect("the highlight is also attached after the Backspace equivalent"),
                state.ui.search_state.matcher()
            ),
            "after the Backspace equivalent, the highlight's matcher has not followed"
        );

        // The highlight is removed by `end_search`.
        SearchController::end_search(&mut state, window);
        assert!(
            current(&handle).is_none(),
            "the highlight remains even after end_search"
        );
    }

    /// The highlight also follows in the fallback branch of `on_migemo_dictionary_loaded` (the
    /// only route that does not redo the scan).
    #[test]
    fn highlight_follows_the_migemo_fallback_branch() {
        let mut state = create_test_state();
        let handle = seed_active_pane(&mut state, vec![item("alpha.txt"), item("nice.txt")]);
        let window = HWND::default();

        state.ui.migemo.set_loading_for_test();
        SearchController::start_search(&mut state, window, 'k');
        KeyboardHandler::perform_search_and_jump(&mut state, false);
        for c in ['e', 's', 's', 'a', 'n'] {
            KeyboardHandler::handle_search_input(&mut state, window, c);
        }
        // During the loading it should hit no candidate and collapse to `n` (premise).
        assert_eq!(state.ui.search_state.query(), "n");
        assert!(
            current(&handle).is_some(),
            "premise: the highlight is attached during a search"
        );

        // A dictionary that cannot look up `けっさん` arrives -> the fallback branch (it does not
        // hit, so `reset_query_keeping_typed`).
        state
            .ui
            .migemo
            .set_dictionary_for_test(MigemoDictionary::parse("ほうこく\t報告\n"));
        KeyboardHandler::on_migemo_dictionary_loaded(&mut state);

        assert!(
            Arc::ptr_eq(
                &current(&handle).expect("the highlight is also attached after the fallback"),
                state.ui.search_state.matcher()
            ),
            "after the migemo fallback branch, the highlight's matcher has not followed"
        );
    }

    /// Only the active tab of the active pane receives the highlight.
    #[test]
    fn only_active_tab_gets_highlight() {
        let mut state = create_test_state();
        // Add a second tab to the same pane (an inactive tab).
        let second_tab = state.ui.pane_manager.panes[0].add_tab(
            crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from("C:\\")),
        );
        let active_handle = attach_highlight_mock(&mut state, 0, 0);
        let other_tab_handle = attach_highlight_mock(&mut state, 0, second_tab);
        enable_role_resolve_jobs(&mut state);
        crate::presentation::windows::window_state::DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![item("alpha.txt"), item("bravo.txt")],
            None,
            true,
        )
        .expect("apply_items_to_pane should succeed");

        // Add a second pane too (an inactive pane).
        crate::presentation::windows::window_state::pane_test_support::push_second_pane(&mut state);
        let other_pane_handle = attach_highlight_mock(&mut state, 1, 0);

        let window = HWND::default();
        SearchController::start_search(&mut state, window, 'a');
        KeyboardHandler::perform_search_and_jump(&mut state, false);

        assert!(
            current(&active_handle).is_some(),
            "the active tab of the active pane receives the highlight"
        );
        assert!(
            current(&other_tab_handle).is_none(),
            "an inactive tab of the same pane does not receive the highlight"
        );
        assert!(
            current(&other_pane_handle).is_none(),
            "an inactive pane does not receive the highlight"
        );
    }

    /// A state with pane 0 searching and an inactive pane 1.
    fn searching_with_second_pane() -> (WindowState, HighlightHandle) {
        let (mut state, handle) = state_with_names();
        crate::presentation::windows::window_state::pane_test_support::push_second_pane(&mut state);
        attach_highlight_mock(&mut state, 1, 0);
        SearchController::start_search(&mut state, HWND::default(), 'a');
        KeyboardHandler::perform_search_and_jump(&mut state, false);
        assert!(
            current(&handle).is_some(),
            "premise: the highlight is attached to the search origin"
        );
        (state, handle)
    }

    /// Switching panes with the mouse (which joins `url_changed`) ends the search, and the
    /// highlight of the search origin is removed (#2296). Fails if the call from `url_changed` is
    /// missing.
    #[test]
    fn search_ends_when_active_pane_switches() {
        let (mut state, handle) = searching_with_second_pane();
        state.ui.pane_manager.set_active_pane_index(1);
        crate::presentation::panels::PanelHost::url_changed(&mut state, HWND::default());
        assert!(
            !state.ui.search_state.is_searching,
            "switching panes ends the search"
        );
        assert!(
            current(&handle).is_none(),
            "the highlight remains on the search origin"
        );
    }

    /// Switching tabs within the same pane also ends the search (#2296).
    #[test]
    fn search_ends_when_active_tab_switches() {
        let (mut state, handle) = state_with_names();
        let second_tab = state.ui.pane_manager.panes[0].add_tab(
            crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from("C:\\")),
        );
        attach_highlight_mock(&mut state, 0, second_tab);
        SearchController::start_search(&mut state, HWND::default(), 'a');
        KeyboardHandler::perform_search_and_jump(&mut state, false);
        assert!(
            current(&handle).is_some(),
            "premise: the highlight is attached to the search origin"
        );

        state.ui.pane_manager.panes[0].set_active_tab_index(second_tab);
        crate::presentation::panels::PanelHost::url_changed(&mut state, HWND::default());
        assert!(
            !state.ui.search_state.is_searching,
            "switching tabs ends the search"
        );
        assert!(
            current(&handle).is_none(),
            "the highlight remains on the search origin"
        );
    }

    /// The search continues on a `url_changed` where the view does not change (such as the
    /// completion of a re-enumeration of the same view) (#2296). Fails if the judgment is made
    /// "end it when called".
    #[test]
    fn search_survives_url_changed_on_the_same_view() {
        let (mut state, handle) = searching_with_second_pane();
        crate::presentation::panels::PanelHost::url_changed(&mut state, HWND::default());
        assert!(
            state.ui.search_state.is_searching,
            "the search continues on the same view"
        );
        assert!(
            Arc::ptr_eq(
                &current(&handle).expect("the highlight remains"),
                state.ui.search_state.matcher()
            ),
            "the highlight's matcher does not match the current matcher"
        );
    }

    /// When the search origin is unknown (the search began without going through
    /// `start_search`), the judgment is skipped even if the view changes (#2296). Fails if the
    /// skip is removed, because the search would end through a comparison with `None`.
    #[test]
    fn search_without_origin_is_left_alone_on_url_changed() {
        let (mut state, _handle) = state_with_names();
        crate::presentation::windows::window_state::pane_test_support::push_second_pane(&mut state);
        state.ui.search_state.is_searching = true;
        assert!(
            state.ui.search_state.origin_view.is_none(),
            "premise: the search origin is unknown"
        );

        state.ui.pane_manager.set_active_pane_index(1);
        crate::presentation::panels::PanelHost::url_changed(&mut state, HWND::default());
        assert!(
            state.ui.search_state.is_searching,
            "if the search origin is unknown, the search continues even on a switch"
        );
    }

    /// The search also ends when the home view of another pane gains focus (`HVN_GOT_FOCUS`, which
    /// does not go through `url_changed`) (#2296).
    #[test]
    fn search_ends_when_home_view_gains_focus_in_other_pane() {
        use crate::presentation::components::home_view::HVN_GOT_FOCUS;
        use windows::Win32::Foundation::LPARAM;
        use windows::Win32::UI::Controls::NMHDR;

        let (mut state, handle) = searching_with_second_pane();
        let nmhdr = NMHDR {
            hwndFrom: HWND::default(),
            idFrom: crate::presentation::constants::id::HOME_VIEW_2 as usize,
            code: HVN_GOT_FOCUS,
        };
        let handled = unsafe {
            crate::presentation::windows::home_view_notify_handler::handle(
                &mut state,
                HWND::default(),
                LPARAM(&nmhdr as *const NMHDR as isize),
                HVN_GOT_FOCUS,
            )
        };
        assert!(handled.is_some(), "premise: HVN_GOT_FOCUS was handled");
        assert_eq!(state.ui.pane_manager.active_pane_index(), 1);
        assert!(
            !state.ui.search_state.is_searching,
            "moving to the home view ends the search"
        );
        assert!(
            current(&handle).is_none(),
            "the highlight remains on the search origin"
        );
    }

    /// The toggle of the mark search (`Shift+Space`, #2293 M2) hands `marked_only=true` to
    /// the active view, and `end_search` returns it to `false` (and the matcher to `None` too).
    #[test]
    fn marked_only_toggle_is_wired_to_highlight() {
        let mut state = create_test_state();
        let mock = MockListView::new();
        mock.set_viewport(0, 10);
        let matcher_handle = mock.search_highlight.clone();
        let marked_only_handle = mock.search_highlight_marked_only.clone();
        state.ui.pane_manager.panes[0].tabs[0].list_view = Some(Box::new(mock));
        enable_role_resolve_jobs(&mut state);
        crate::presentation::windows::window_state::DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![item("alpha.txt"), item("bravo.txt")],
            None,
            true,
        )
        .expect("apply_items_to_pane should succeed");

        let window = HWND::default();
        SearchController::start_search(&mut state, window, 'a');
        KeyboardHandler::perform_search_and_jump(&mut state, false);
        assert!(
            !*marked_only_handle.lock().unwrap(),
            "premise: marked_only=false before the toggle"
        );

        // Mark one hit row and then toggle (it does not switch without a mark, M1).
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("there is a list")
            .toggle_selection(0);
        KeyboardHandler::handle_search(
            &mut state,
            window,
            Chord {
                key: VK_SPACE.0,
                ctrl: false,
                shift: true,
                alt: false,
            },
            true,
        );
        assert!(
            state.ui.search_state.marked_only(),
            "premise: the toggle turned the mark search ON"
        );
        assert!(
            *marked_only_handle.lock().unwrap(),
            "after the toggle, marked_only=true has not been handed to the active view"
        );

        SearchController::end_search(&mut state, window);
        assert!(
            !*marked_only_handle.lock().unwrap(),
            "after end_search, marked_only has not returned to false"
        );
        assert!(
            matcher_handle.lock().unwrap().is_none(),
            "after end_search, the matcher also returns to None"
        );
    }
}

#[cfg(test)]
mod tests {
    //! That a jump of the incremental search posts the role resolution (icons / thumbnails) of the
    //! rows that became visible for the first time through the programmatic scroll of
    //! `ensure_visible` (#1116).
    //!
    //! The view does not notify the parent of `ensure_visible` (`ILVN_VIEWPORT_CHANGED` is only
    //! for the user's scrolling and resizing). Without posting it, the placeholder icons remain
    //! until the user scrolls by hand.
    use super::*;
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, icon_role_submitted, seed_list_with_viewport,
    };
    use std::path::PathBuf;

    /// A list whose input order is kept even when sorted by name (`f000.txt`..), plus `zebra.txt`
    /// at the end. Placing the matching row at the end makes the jump a distance that the buffer
    /// (`DEFAULT_VIEWPORT_BUFFER` = 10 items) does not reach.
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

    /// Prepares a list of 101 items where only the first 10 rows are visible. The display index of
    /// the last `zebra.txt` is 100.
    fn state_with_far_match() -> WindowState {
        let mut state = create_test_state();
        seed_list_with_viewport(&mut state, far_match_items(100), 10);
        assert!(
            !icon_role_submitted(&state, 100),
            "premise: outside the window (display index 100) is not posted by the seed at enumeration completion"
        );
        state
    }

    #[test]
    fn forward_jump_submits_role_resolve_for_revealed_row() {
        let mut state = state_with_far_match();
        state.ui.search_state.set_query("zebra", None);

        KeyboardHandler::perform_search_and_jump(&mut state, false);

        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(100),
            "premise: it jumped to the matching row at the end"
        );
        assert!(
            icon_role_submitted(&state, 100),
            "role resolution is also posted for a row that became visible for the first time by the jump's scroll (#1116)"
        );
    }

    #[test]
    fn backward_jump_submits_role_resolve_for_revealed_row() {
        let mut state = state_with_far_match();
        state.ui.search_state.set_query("zebra", None);

        // The backward direction searches from the end, so even from the top it jumps to the
        // matching row at the end.
        KeyboardHandler::perform_search_and_jump_backward(&mut state, false);

        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(100),
            "premise: it jumped to the matching row at the end"
        );
        assert!(
            icon_role_submitted(&state, 100),
            "it is also posted for the jump of the backward search (#1116)"
        );
    }
}

#[cfg(test)]
mod isearch_action_tests {
    //! `isearch_action` (#1380): chord x effective start modifier x whether a search is in
    //! progress -> behavior.
    //!
    //! The global [`binding::isearch_keys`] is a single value per process, and swapping it from a
    //! test would leak into other tests running in parallel, so [`IncrementalSearchKeys`] is
    //! built directly and passed in.

    use super::*;
    use crate::presentation::keyboard::constants::KEY_K;

    fn chord(key: u16, ctrl: bool, shift: bool, alt: bool) -> Chord {
        Chord {
            key,
            ctrl,
            shift,
            alt,
        }
    }

    fn modifiers(ctrl: bool, shift: bool, alt: bool) -> binding::Modifiers {
        binding::Modifiers { ctrl, shift, alt }
    }

    /// The behavior with the default setting (forward=Shift / backward=Ctrl+Shift since #2585) and
    /// with an explicit `forward = "Ctrl"`.
    #[test]
    fn isearch_action_follows_keys() {
        let default_keys = IncrementalSearchKeys::default();

        assert_eq!(
            isearch_action(chord(KEY_K, false, true, false), default_keys, false, true),
            IsearchAction::Forward,
            "the default Shift+K starts the forward search"
        );
        assert_eq!(
            isearch_action(chord(KEY_K, true, false, false), default_keys, false, true),
            IsearchAction::None,
            "the default Ctrl+K is no longer a start key (it is handed to the binding)"
        );
        assert_eq!(
            isearch_action(chord(KEY_K, true, true, false), default_keys, false, true),
            IsearchAction::Backward,
            "the default Ctrl+Shift+K starts the backward search"
        );
        assert_eq!(
            isearch_action(chord(KEY_K, true, false, true), default_keys, true, true),
            IsearchAction::None,
            "Ctrl+Alt+K matches neither start key, and is not appended even during a search"
        );
        assert_eq!(
            isearch_action(chord(KEY_K, false, false, false), default_keys, true, true),
            IsearchAction::Append,
            "K without modifiers during a search is appended to the matching word"
        );
        assert_eq!(
            isearch_action(chord(KEY_K, false, true, false), default_keys, true, true),
            IsearchAction::Forward,
            "the default Shift+K during a search is the start key itself (the next candidate if the same character, a restart if different)"
        );

        // A user who explicitly specified `forward = "Ctrl"` (the default before #2585).
        let ctrl_keys = IncrementalSearchKeys {
            forward: Some(modifiers(true, false, false)),
            backward: Some(modifiers(true, true, false)),
        };
        assert_eq!(
            isearch_action(chord(KEY_K, true, false, false), ctrl_keys, false, true),
            IsearchAction::Forward,
            "with the Ctrl setting, Ctrl+K starts the forward search"
        );
        assert_eq!(
            isearch_action(chord(KEY_K, false, true, false), ctrl_keys, true, true),
            IsearchAction::Append,
            "with the Ctrl setting, Shift+K during a search is appended (Shift alone does not involve Ctrl/Alt)"
        );
        assert_eq!(
            isearch_action(chord(KEY_K, false, false, false), default_keys, false, true),
            IsearchAction::None,
            "K without modifiers when not searching is not a target"
        );

        // The Alt setting (forward=Alt, backward=Alt+Shift).
        let alt_keys = IncrementalSearchKeys {
            forward: Some(modifiers(false, false, true)),
            backward: Some(modifiers(false, true, true)),
        };
        assert_eq!(
            isearch_action(chord(KEY_K, false, false, true), alt_keys, false, true),
            IsearchAction::Forward,
            "with the Alt setting, Alt+K starts the forward search"
        );
        assert_eq!(
            isearch_action(chord(KEY_K, true, false, false), alt_keys, false, true),
            IsearchAction::None,
            "with the Alt setting, Ctrl+K is no longer a start key"
        );
        assert_eq!(
            isearch_action(chord(KEY_K, true, false, false), alt_keys, true, true),
            IsearchAction::None,
            "with the Alt setting, Ctrl+K is not appended even during a search (because it involves Ctrl)"
        );

        // The Shift setting (forward=Shift, backward=no binding).
        let shift_keys = IncrementalSearchKeys {
            forward: Some(modifiers(false, true, false)),
            backward: None,
        };
        assert_eq!(
            isearch_action(chord(KEY_K, false, true, false), shift_keys, false, true),
            IsearchAction::Forward,
            "with the Shift setting, Shift+K starts the forward search"
        );
        assert_eq!(
            isearch_action(chord(KEY_K, false, true, false), shift_keys, true, true),
            IsearchAction::Forward,
            "even during a search, the start key itself is always treated as a start (it does not become Append)"
        );
    }
}

#[cfg(test)]
mod search_ops_action_tests {
    //! The chord -> [`IsearchAction`] judgment of the search-only operations (#2293).

    use super::*;

    fn chord(key: u16, ctrl: bool, shift: bool, alt: bool) -> Chord {
        Chord {
            key,
            ctrl,
            shift,
            alt,
        }
    }

    #[test]
    fn isearch_action_in_search_ops_table() {
        // The default is forward `Shift` since #2585. `Shift+Space` (the mark search) does
        // not collide with a start key because `Space` is not a letter and this table is looked up
        // before the letter judgment — the `Shift+Space` row below pins that down.
        let keys = IncrementalSearchKeys::default();
        let cases: &[(u16, bool, bool, bool, IsearchAction, &str)] = &[
            (
                VK_SPACE.0,
                true,
                false,
                false,
                IsearchAction::MarkAll,
                "Ctrl+Space is mark all",
            ),
            (
                VK_SPACE.0,
                false,
                true,
                false,
                IsearchAction::ToggleMarkedOnly,
                "Shift+Space is the toggle of the mark search",
            ),
            (
                VK_TAB.0,
                false,
                false,
                false,
                IsearchAction::ToggleMatchMode,
                "Tab is the toggle of the match mode",
            ),
            (
                VK_UP.0,
                false,
                false,
                false,
                IsearchAction::PrevHit,
                "↑ is the previous hit",
            ),
            (
                VK_DOWN.0,
                false,
                false,
                false,
                IsearchAction::NextHit,
                "↓ is the next hit",
            ),
            // --- Controls: those whose modifiers do not match exactly are None ---
            //
            // The `None` here does not mean "falls to the search end processing". ↑/↓ with
            // modifiers pass through to the list/tree default because `forwards_during_search`
            // is false, and never reach here (`isearch_action`) in the first place. This table
            // checks only that "even if they did arrive, they would not become a search-only
            // operation".
            (
                VK_DOWN.0,
                true,
                false,
                false,
                IsearchAction::None,
                "Ctrl+↓ does not match a search-only operation",
            ),
            (
                VK_DOWN.0,
                false,
                true,
                false,
                IsearchAction::None,
                "Shift+↓ does not match a search-only operation",
            ),
            (
                VK_TAB.0,
                false,
                true,
                false,
                IsearchAction::None,
                "Shift+Tab is not a target",
            ),
            (
                VK_SPACE.0,
                true,
                true,
                false,
                IsearchAction::None,
                "Ctrl+Shift+Space is not a target",
            ),
        ];

        for (key, ctrl, shift, alt, expected, why) in cases {
            assert_eq!(
                isearch_action(chord(*key, *ctrl, *shift, *alt), keys, true, true),
                *expected,
                "{why}"
            );
        }

        // Control: both are None if no search is in progress or the list/tree does not have focus.
        assert_eq!(
            isearch_action(chord(VK_SPACE.0, true, false, false), keys, false, true),
            IsearchAction::None,
            "not a target unless a search is in progress"
        );
        assert_eq!(
            isearch_action(chord(VK_SPACE.0, true, false, false), keys, true, false),
            IsearchAction::None,
            "not a target if the list/tree does not have focus"
        );
    }
}

#[cfg(test)]
mod search_ops_tests {
    //! End-to-end of the operations that work only during a search (#2293). Goes through
    //! `KeyboardHandler::handle_search`.

    use super::*;
    use crate::application::incremental_matcher::IncrementalMatchMode;
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, seed_list_with_viewport,
    };
    use std::path::PathBuf;
    use windows::Win32::Foundation::HWND;

    fn item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\{name}")),
            FileType::File,
            0,
            None,
            0,
        )
    }

    fn parent_dir() -> FileItem {
        FileItem::new(
            "..".to_string(),
            PathBuf::from(".."),
            FileType::ParentDir,
            0,
            None,
            0,
        )
    }

    /// Passes one keystroke on the assumption that the list has focus.
    fn press(state: &mut WindowState, key: u16, ctrl: bool, shift: bool) -> Option<LRESULT> {
        KeyboardHandler::handle_search(
            state,
            HWND::default(),
            Chord {
                key,
                ctrl,
                shift,
                alt: false,
            },
            true,
        )
    }

    #[test]
    fn down_up_move_between_hits_and_keep_searching() {
        let mut state = create_test_state();
        seed_list_with_viewport(
            &mut state,
            vec![
                item("a1.txt"),
                item("b.txt"),
                item("a2.txt"),
                item("a3.txt"),
            ],
            10,
        );

        // Check that it works on the same `last_match_index` basis as the existing next-item /
        // previous-item search. The current position is assumed to be a1.txt (idx0).
        state.ui.search_state.is_searching = true;
        state.ui.search_state.set_query("a", None);
        state.ui.search_state.last_match_index = Some(0);

        press(&mut state, VK_DOWN.0, false, false);
        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(2),
            "skips b.txt and goes to a2.txt"
        );
        assert!(state.ui.search_state.is_searching, "the search continues");

        press(&mut state, VK_UP.0, false, false);
        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(0),
            "goes back to the previous hit (a1.txt)"
        );
        assert!(state.ui.search_state.is_searching);
    }

    #[test]
    fn ctrl_space_marks_all_hits_additively_and_skips_parent() {
        let mut state = create_test_state();
        seed_list_with_viewport(
            &mut state,
            vec![
                parent_dir(),        // ".." -- protected and not marked even if it is a hit
                item("apple.txt"),   // hit
                item("banana"),      // not a hit (already marked beforehand)
                item("avocado.txt"), // hit
            ],
            10,
        );

        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("there is a list")
            .toggle_selection(2);

        state.ui.search_state.is_searching = true;
        state
            .ui
            .search_state
            .set_match_mode(IncrementalMatchMode::Substring);
        state.ui.search_state.set_query(".", None);

        press(&mut state, VK_SPACE.0, true, false);

        let lv = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("there is a list");
        assert!(
            !lv.is_selected(0),
            "`..` is protected and not marked even if it is a hit"
        );
        assert!(lv.is_selected(1), "apple.txt is a hit and is marked");
        assert!(
            lv.is_selected(2),
            "banana, which was already marked, is kept after the addition"
        );
        assert!(lv.is_selected(3), "avocado.txt is a hit and is marked");
    }

    /// In a list with two rows of the same name (simulating a situation where `search://`
    /// flattened multiple folders), if only one is marked during the mark search
    /// (Shift+Space) and `Ctrl+Space` is pressed, the unmarked one is not marked. If checked by
    /// name, both would be marked (the `ListViewOperation::mark_indices` regression, #2293
    /// self-review medium).
    #[test]
    fn mark_all_in_marked_only_does_not_touch_same_named_unhit_rows() {
        let mut state = create_test_state();
        seed_list_with_viewport(
            &mut state,
            vec![
                FileItem::new(
                    "x.txt".to_string(),
                    PathBuf::from("C:\\a\\x.txt"),
                    FileType::File,
                    0,
                    None,
                    0,
                ),
                FileItem::new(
                    "x.txt".to_string(),
                    PathBuf::from("C:\\b\\x.txt"),
                    FileType::File,
                    0,
                    None,
                    0,
                ),
            ],
            10,
        );

        // Mark only idx0 (C:\a\x.txt).
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("there is a list")
            .toggle_selection(0);

        // Start the search with Shift+X -> turn the mark search ON with Shift+Space -> mark
        // all with Ctrl+Space.
        press(&mut state, b'X' as u16, false, true);
        press(&mut state, VK_SPACE.0, false, true);
        assert!(
            state.ui.search_state.marked_only(),
            "premise: the mark search is ON"
        );
        press(&mut state, VK_SPACE.0, true, false);

        let lv = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("there is a list");
        assert!(lv.is_selected(0), "idx0, which was already marked, is kept");
        assert!(
            !lv.is_selected(1),
            "even with the same name, the unmarked idx1 does not satisfy the hit condition of the \
             mark search and is not marked (if checked by name, it would be marked by mistake)"
        );
    }

    #[test]
    fn mark_all_with_no_hit_changes_nothing() {
        let mut state = create_test_state();
        seed_list_with_viewport(&mut state, vec![item("alpha.txt"), item("bravo.txt")], 10);
        state.ui.search_state.is_searching = true;
        state.ui.search_state.set_query("zzz", None);

        press(&mut state, VK_SPACE.0, true, false);

        let lv = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("there is a list");
        assert!(!lv.is_selected(0));
        assert!(!lv.is_selected(1));
        assert!(state.ui.search_state.is_searching, "the search continues");
    }

    #[test]
    fn tab_toggles_match_mode_only_for_this_search() {
        let mut state = create_test_state();
        // `zulu.txt` does not contain "p" (when entering a list the first row is selected
        // automatically, so this avoids a selected row sneaking into the judgment after the
        // toggle, #1405).
        seed_list_with_viewport(&mut state, vec![item("zulu.txt"), item("report.txt")], 10);
        state
            .ui
            .search_state
            .set_match_mode(IncrementalMatchMode::Prefix);

        press(&mut state, b'P' as u16, false, true);
        assert_eq!(
            state.ui.search_state.last_match_index, None,
            "premise: with Prefix there is nothing starting with p"
        );

        press(&mut state, VK_TAB.0, false, false);
        assert_eq!(
            state.ui.search_state.match_mode(),
            IncrementalMatchMode::Substring
        );
        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(1),
            "with Substring, report.txt (which contains p) is a hit and it moves there"
        );

        SearchController::end_search(&mut state, HWND::default());
        assert_eq!(
            state.ui.search_state.match_mode(),
            IncrementalMatchMode::Prefix,
            "after end_search it returns to the setting (Prefix)"
        );
    }

    #[test]
    fn marked_only_restricts_all_entry_points() {
        let mut state = create_test_state();
        seed_list_with_viewport(
            &mut state,
            vec![item("a1.txt"), item("other.txt"), item("a2.txt")],
            10,
        );
        state.ui.search_state.set_query("a", None);

        // The hits are idx0 and idx2. Mark only the later one.
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("there is a list")
            .toggle_selection(2);
        state.ui.search_state.set_marked_only(true);

        assert_eq!(
            SearchController::find_matching_item_from(&state, None),
            Some(2),
            "skips the unmarked idx0"
        );
        assert_eq!(
            SearchController::find_matching_item_before(&state, None),
            Some(2),
            "the backward direction is the same"
        );

        let lv = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("there is a list");
        assert!(
            !SearchController::is_hit(&state, lv.as_ref(), 0),
            "it matches but is unmarked, so is_hit is false (shared with the current-item check at the start of a search)"
        );
        assert!(SearchController::is_hit(&state, lv.as_ref(), 2));
    }

    /// Even if a search is restarted with another letter (even if `start_search` is called
    /// again), the temporary switch is kept (#2293 self-review low). This backs up the intent that
    /// `start_search` does not call `reset_session_overrides` — as long as the search mode
    /// continues, the temporary switch of the match mode is kept until `end_search`.
    #[test]
    fn toggles_survive_restarting_with_another_letter() {
        let mut state = create_test_state();
        seed_list_with_viewport(&mut state, vec![item("alpha.txt"), item("bravo.txt")], 10);

        press(&mut state, b'A' as u16, false, true); // Shift+A: start the search
        assert!(state.ui.search_state.is_searching);

        press(&mut state, VK_TAB.0, false, false); // Tab: the match mode to Substring
        assert_eq!(
            state.ui.search_state.match_mode(),
            IncrementalMatchMode::Substring,
            "premise: the toggle made it Substring"
        );

        // Shift+B: the query does not end with "b", so `start_search` is called again and the
        // search is restarted with another letter.
        press(&mut state, b'B' as u16, false, true);
        assert!(state.ui.search_state.is_searching, "the search continues");
        assert_eq!(
            state.ui.search_state.match_mode(),
            IncrementalMatchMode::Substring,
            "even when restarted with another letter, the temporary switch is kept"
        );

        SearchController::end_search(&mut state, HWND::default());
        assert_eq!(
            state.ui.search_state.match_mode(),
            IncrementalMatchMode::Prefix,
            "after end_search it returns to the default of config"
        );
    }

    #[test]
    fn marked_only_refused_without_marks() {
        let mut state = create_test_state();
        seed_list_with_viewport(&mut state, vec![item("alpha.txt")], 10);
        state.ui.search_state.is_searching = true;
        state.ui.search_state.set_query("a", None);

        press(&mut state, VK_SPACE.0, false, true);

        assert!(
            !state.ui.search_state.marked_only(),
            "there is not a single mark, so it does not switch"
        );
        assert!(state.ui.search_state.is_searching, "the search continues");
    }

    #[test]
    fn toggle_keeps_cursor_when_still_hit_else_moves_forward() {
        let mut state = create_test_state();
        seed_list_with_viewport(
            &mut state,
            vec![
                item("kite.txt"),      // idx0: contains "k"; a hit with both Prefix and Substring
                item("other.txt"),     // idx1: not a hit for either query
                item("important.txt"), // idx2: contains "p" but not at the start (hit only with Substring)
            ],
            10,
        );

        // Case A: if the cursor row keeps being a hit after the toggle, do not move it.
        press(&mut state, b'K' as u16, false, true);
        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(0),
            "premise: Shift+K hits kite.txt"
        );

        press(&mut state, VK_TAB.0, false, false);
        assert_eq!(
            state.ui.search_state.match_mode(),
            IncrementalMatchMode::Substring
        );
        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(0),
            "kite.txt keeps being a hit with Substring too, so it is not moved"
        );

        SearchController::end_search(&mut state, HWND::default());

        // Case B: if it stops being a hit after the toggle, search forward from after the cursor
        // and move.
        press(&mut state, b'P' as u16, false, true);
        assert_eq!(
            state.ui.search_state.last_match_index, None,
            "premise: with Prefix there is nothing starting with p"
        );

        press(&mut state, VK_TAB.0, false, false);
        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(2),
            "with Substring, important.txt (which contains p) is a hit and it moves there"
        );
    }
}
