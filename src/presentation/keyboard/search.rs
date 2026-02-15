use super::KeyboardHandler;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::LRESULT;

impl KeyboardHandler {
    pub fn handle_search(
        state: &mut WindowState,
        vkey: u16,
        ctrl_pressed: bool,
    ) -> Option<LRESULT> {
        if !(0x41..=0x5A).contains(&vkey) {
            return None;
        }

        let c = (vkey as u8) as char;

        if ctrl_pressed {
            let c_lower = c.to_ascii_lowercase();
            if state.search_state.is_searching
                && state.search_state.query.len() == 1
                && state.search_state.query.starts_with(c_lower)
            {
                state.search_state.last_input = std::time::Instant::now();
                Self::perform_search_and_jump(state, true);
            } else {
                let mut start_from_current = false;
                let mut current_focused_index = None;

                {
                    let active_pane =
                        &state.pane_manager.panes[state.pane_manager.active_pane_index];
                    if let Some(lv) = &active_pane.active_tab().list_view
                        && let Some(idx) = lv.get_focused_item_index()
                        && let Some(item) = active_pane.active_tab().current_items.get(idx as usize)
                        && item.name.to_lowercase().starts_with(c_lower)
                    {
                        start_from_current = true;
                        current_focused_index = Some(idx);
                    }
                }

                state.start_search(c);

                if start_from_current {
                    state.search_state.last_match_index = current_focused_index;
                    Self::perform_search_and_jump(state, true);
                } else {
                    Self::perform_search_and_jump(state, false);
                }
            }
            return Some(LRESULT(0));
        }

        // コマンドキーでない場合のみ検索処理を続行
        if !super::is_command_key(vkey) {
            let timed_out = state.check_search_timeout();
            if timed_out {
                state.update_ui_state();
            }

            if state.search_state.is_searching {
                Self::handle_search_input(state, c);
                return Some(LRESULT(0));
            }
        }

        None
    }

    pub fn perform_search_and_jump(state: &mut WindowState, find_next: bool) {
        let start_from = if find_next {
            state.search_state.last_match_index
        } else {
            None
        };

        if let Some(index) = state.find_matching_item_from(start_from) {
            if let Some(lv) = &state.pane_manager.panes[state.pane_manager.active_pane_index]
                .active_tab()
                .list_view
            {
                lv.clear_all_selection_and_focus();
                lv.set_selected_item(index);
                lv.ensure_visible(index);
            }
            state.search_state.last_match_index = Some(index);
        }

        if let Some(sb) = &state.ui_components.status_bar {
            sb.set_text(&format!("Search: {}", state.search_state.query));
        }
    }

    pub fn handle_search_input(state: &mut WindowState, c: char) {
        let c_lower = c.to_ascii_lowercase();
        let current_query = state.search_state.query.clone();

        if current_query.len() == 1 && current_query.starts_with(c_lower) {
            state.search_state.last_input = std::time::Instant::now();
            Self::perform_search_and_jump(state, true);
        } else {
            let combined_query = format!("{}{}", current_query, c_lower);
            state.search_state.query = combined_query.clone();

            if state.find_matching_item_from(None).is_some() {
                state.search_state.last_input = std::time::Instant::now();
                state.search_state.last_match_index = None;
                Self::perform_search_and_jump(state, false);
            } else {
                state.search_state.query.clear();
                state.search_state.query.push(c_lower);
                state.search_state.last_input = std::time::Instant::now();
                state.search_state.last_match_index = None;
                Self::perform_search_and_jump(state, false);
            }
        }
    }
}
