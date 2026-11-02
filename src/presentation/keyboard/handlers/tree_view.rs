use super::{KeyHandler, KeyboardStateProvider, shift_pressed};
use crate::presentation::keyboard::binding::Scope;
use crate::presentation::windows::main_window::app_message::send_key_event_via;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_MENU;
use windows::Win32::UI::WindowsAndMessaging::MSG;

pub struct TreeViewKeyHandler {
    main_hwnd: HWND,
}

impl TreeViewKeyHandler {
    pub fn new(main_hwnd: HWND) -> Self {
        Self { main_hwnd }
    }

    fn is_tree_navigation_key(&self, vkey: u16) -> bool {
        crate::presentation::keyboard::key_mapping::is_tree_navigation_key(vkey)
    }

    fn should_handle_as_command(
        &self,
        vkey: u16,
        ctrl_pressed: bool,
        shift_pressed: bool,
        alt_pressed: bool,
        is_alpha: bool,
        is_searching: bool,
    ) -> bool {
        crate::presentation::keyboard::key_mapping::should_handle_in_list_view(
            vkey,
            ctrl_pressed,
            shift_pressed,
            alt_pressed,
            is_alpha,
            is_searching,
            crate::presentation::keyboard::binding::Scope::Tree,
        )
    }
}

impl KeyHandler for TreeViewKeyHandler {
    fn handle(
        &self,
        vkey: u16,
        ctrl_pressed: bool,
        state: &WindowState,
        message: &MSG,
        provider: &dyn KeyboardStateProvider,
    ) -> bool {
        // The default behavior (expand, select) takes priority. Turning to interception only when
        // there is an exact-match assignment is the same as in the list (#1575). The `scope`
        // differs, so even if `Left` is assigned to a command for the list, the collapse in the
        // tree survives.
        if self.is_tree_navigation_key(vkey) {
            // During a search, `↑`/`↓` (unmodified) are forwarded to the main window as the move
            // to the match (#2293) — this takes priority over the control's default cursor
            // movement (the same branch as in `ListViewKeyHandler`).
            if state.ui.search_state.is_searching
                && crate::presentation::keyboard::search::forwards_during_search(
                    vkey,
                    ctrl_pressed,
                    shift_pressed(provider),
                    false,
                )
            {
                send_key_event_via(provider, self.main_hwnd, vkey);
                return true;
            }
            if crate::presentation::keyboard::key_mapping::intercept_pass_through_key(
                vkey,
                ctrl_pressed,
                shift_pressed(provider),
                // Keys combined with Alt never arrive on the WM_KEYDOWN route (those come as
                // WM_SYSKEYDOWN).
                false,
                Scope::Tree,
            ) {
                send_key_event_via(provider, self.main_hwnd, vkey);
                return true;
            }
            return false;
        }

        let is_alpha = (0x41..=0x5A).contains(&vkey);
        // So that the decision also works with a setting where the launch modifier of the
        // incremental search includes Alt (#1380), read whether Alt is pressed here too and pass
        // it on (written the same way as `GlobalKeyHandler::handle`).
        let alt_pressed = provider.get_key_state(VK_MENU.0 as i32) < 0;
        if self.should_handle_as_command(
            vkey,
            ctrl_pressed,
            shift_pressed(provider),
            alt_pressed,
            is_alpha,
            state.ui.search_state.is_searching,
        ) {
            send_key_event_via(provider, self.main_hwnd, message.wParam.0 as u16);
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::keyboard::constants::*;
    use crate::presentation::keyboard::handlers::test_support::{
        Outcome, RecordingProvider, key_msg, outcome_of, test_hwnd,
    };
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F5, VK_F7, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN,
        VK_RIGHT, VK_SPACE, VK_UP,
    };

    /// During a search, `↑`/`↓` (unmodified) are forwarded as the move to the match even when the
    /// tree has focus (#2293 self-review medium). When not searching, they pass through as
    /// before. `Shift+↓` (range selection) keeps passing through even during a search (the
    /// counterpart of `search_arrow_keys_are_forwarded_only_when_searching_and_unmodified` in
    /// `list_view`).
    #[test]
    fn search_arrow_keys_are_forwarded_only_when_searching_and_unmodified() {
        let cases: &[(u16, bool, bool, Outcome, &str)] = &[
            (
                VK_UP.0,
                false,
                true,
                Outcome::Forward(VK_UP.0),
                "↑ during a search is forwarded as the move to the match",
            ),
            (
                VK_DOWN.0,
                false,
                true,
                Outcome::Forward(VK_DOWN.0),
                "↓ during a search is forwarded as the move to the match",
            ),
            (
                VK_UP.0,
                false,
                false,
                Outcome::PassThrough,
                "when not searching, passes through as before",
            ),
            (
                VK_DOWN.0,
                false,
                false,
                Outcome::PassThrough,
                "when not searching, passes through as before",
            ),
        ];

        for (vkey, ctrl, is_searching, expected, why) in cases {
            let got = press(*vkey, *ctrl, *is_searching);
            assert_eq!(
                got, *expected,
                "vkey={vkey:#x} ctrl={ctrl} searching={is_searching}: {why}"
            );
        }
    }

    /// Even during a search, `Shift+↓` (range selection) keeps passing through (only the
    /// unmodified key is forwarded).
    #[test]
    fn search_down_with_shift_stays_pass_through_while_searching() {
        let main_hwnd = test_hwnd(1);
        let tree_hwnd = test_hwnd(2);
        let mut state = create_test_state();
        state.ui.search_state.is_searching = true;
        let provider = RecordingProvider::new();
        provider.press_shift();
        let handler = TreeViewKeyHandler::new(main_hwnd);
        let msg = key_msg(tree_hwnd, VK_DOWN.0);
        let got = outcome_of(
            handler.handle(VK_DOWN.0, false, &state, &msg, &provider),
            provider.take_sent(),
        );
        assert_eq!(
            got,
            Outcome::PassThrough,
            "even during a search, Shift+↓ passes through as the range selection"
        );
    }

    /// Passes one keystroke through with the tree focused.
    fn press(vkey: u16, ctrl: bool, is_searching: bool) -> Outcome {
        let main_hwnd = test_hwnd(1);
        let tree_hwnd = test_hwnd(3);
        let mut state = create_test_state();
        state.ui.search_state.is_searching = is_searching;

        let provider = RecordingProvider::new();
        let handler = TreeViewKeyHandler::new(main_hwnd);
        let msg = key_msg(tree_hwnd, vkey);
        let consumed = handler.handle(vkey, ctrl, &state, &msg, &provider);
        outcome_of(consumed, provider.take_sent())
    }

    /// The `Shift`-pressed version of [`press`] (`ctrl` can be specified together).
    fn press_shifted(vkey: u16, ctrl: bool, is_searching: bool) -> Outcome {
        let main_hwnd = test_hwnd(1);
        let view_hwnd = test_hwnd(3);
        let mut state = create_test_state();
        state.ui.search_state.is_searching = is_searching;

        let provider = RecordingProvider::new();
        provider.press_shift();
        let handler = TreeViewKeyHandler::new(main_hwnd);
        let msg = key_msg(view_hwnd, vkey);
        let consumed = handler.handle(vkey, ctrl, &state, &msg, &provider);
        outcome_of(consumed, provider.take_sent())
    }

    /// It uses the same [`crate::presentation::keyboard::key_mapping::should_handle_in_list_view`],
    /// but the set that passes through (`is_tree_navigation_key`) and the handling of the
    /// fall-through differ from the list (#895).
    #[test]
    fn tree_view_key_routing_table() {
        // (vkey, ctrl, searching, expected, description)
        let cases: &[(u16, bool, bool, Outcome, &str)] = &[
            // --- The tree defaults (expand, select, page movement) take priority ---
            (VK_UP.0, false, false, Outcome::PassThrough, "↑ selects up"),
            (
                VK_DOWN.0,
                false,
                false,
                Outcome::PassThrough,
                "↓ selects down",
            ),
            (VK_LEFT.0, false, false, Outcome::PassThrough, "← collapses"),
            (VK_RIGHT.0, false, false, Outcome::PassThrough, "→ expands"),
            (
                VK_PRIOR.0,
                false,
                false,
                Outcome::PassThrough,
                "PageUp moves by one page",
            ),
            (
                VK_NEXT.0,
                false,
                false,
                Outcome::PassThrough,
                "PageDown likewise",
            ),
            (
                VK_RETURN.0,
                false,
                false,
                Outcome::PassThrough,
                "Enter is handed to the tree (unlike is_navigation_key of the list, it has no \
                 binding either, so it ends up passing through)",
            ),
            // --- Keys that have a command in the binding table are forwarded ---
            (
                KEY_K,
                false,
                false,
                Outcome::Forward(KEY_K),
                "K = New Folder (focus-independent)",
            ),
            (
                VK_DELETE.0,
                false,
                false,
                Outcome::Forward(VK_DELETE.0),
                "Delete = delete",
            ),
            (
                KEY_I,
                false,
                false,
                Outcome::Forward(KEY_I),
                "I resolves to a different command in the tree (the dispatch side sorts it out)",
            ),
            (
                KEY_E,
                false,
                false,
                Outcome::Forward(KEY_E),
                "E, which is List-only, is also intercepted in common (unbound at the forwarding \
                 destination = swallowed)",
            ),
            (
                VK_SPACE.0,
                false,
                false,
                Outcome::Forward(VK_SPACE.0),
                "Space is also intercepted in common",
            ),
            (
                VK_F5.0,
                false,
                false,
                Outcome::Forward(VK_F5.0),
                "F5 = refresh to the latest information (focus-independent, #1044)",
            ),
            (
                VK_ESCAPE.0,
                false,
                false,
                Outcome::Forward(VK_ESCAPE.0),
                "Esc is forwarded to the special tier",
            ),
            // --- Incremental search ---
            (
                KEY_J,
                true,
                false,
                Outcome::PassThrough,
                "an unassigned Ctrl+letter does not start the incremental search and is treated as \
                 unbound, like a plain letter (#2585. Shift+letter starts it)",
            ),
            (
                KEY_B,
                true,
                false,
                Outcome::Forward(KEY_B),
                "Ctrl+B is bound (bookmark, moved out of Shift+L in #2585. Any scope), so it is \
                 forwarded",
            ),
            (
                KEY_F,
                false,
                true,
                Outcome::Forward(KEY_F),
                "a letter during a search is added to the matching word",
            ),
            // --- Unbound keys ---
            (
                KEY_F,
                false,
                false,
                Outcome::PassThrough,
                "an unbound letter passes through to the tree (unlike the list, it is not \
                 consumed)",
            ),
            (
                KEY_W,
                false,
                false,
                Outcome::PassThrough,
                "W, whose binding was given up in #1525, also passes through in the tree (the \
                 tree does not handle letters and nothing happens, #2348)",
            ),
            (
                VK_END.0,
                false,
                false,
                Outcome::PassThrough,
                "End likewise passes through and returns to the tree default (to the last node)",
            ),
            (
                VK_END.0,
                true,
                false,
                Outcome::Forward(VK_END.0),
                "Ctrl+End is forwarded to the command route (a jump to the last node) in the tree \
                 too (#1390)",
            ),
            (
                KEY_4,
                false,
                false,
                Outcome::PassThrough,
                "4 gave up its binding in #1526. It passes through in the tree too (the tree has \
                 no digit default and nothing happens)",
            ),
            (
                // `F6` became the default key of `focus-other-pane` in #1404, so the representative
                // unbound key was moved to `F7`.
                VK_F7.0,
                false,
                false,
                Outcome::PassThrough,
                "an unassigned chord is not swallowed but falls through to the tree default",
            ),
            (
                KEY_INSERT,
                false,
                false,
                Outcome::PassThrough,
                "a plain Insert had its hard-coded companion removed in #1576. It passes through \
                 in the tree too",
            ),
            (
                KEY_F4,
                false,
                false,
                Outcome::PassThrough,
                "a plain F4 likewise (the interception is a common decision, so it is pinned \
                 together with the list side)",
            ),
        ];

        for (vkey, ctrl, is_searching, expected, why) in cases {
            let got = press(*vkey, *ctrl, *is_searching);
            assert_eq!(
                got, *expected,
                "vkey={vkey:#x} ctrl={ctrl} searching={is_searching}: {why}"
            );
        }
    }

    /// `Shift`+letter and `Ctrl+Shift`+letter are reserved for the incremental search while the
    /// tree has focus too (#895 / #2585). All 26 letters A–Z must not be intercepted as commands
    /// and must always be forwarded to the main window.
    #[test]
    fn shift_alpha_is_always_forwarded_for_incremental_search() {
        for vkey in KEY_A..=KEY_Z {
            for ctrl in [false, true] {
                assert_eq!(
                    press_shifted(vkey, ctrl, false),
                    Outcome::Forward(vkey),
                    "{}Shift+{} does not reach the search",
                    if ctrl { "Ctrl+" } else { "" },
                    char::from(vkey as u8)
                );
            }
        }
    }

    /// In the tree too, keys in the pass-through set are stolen only when there is an exact-match
    /// binding (#1575).
    ///
    /// This pins the same as the list side
    /// (`pass_through_keys_are_stolen_only_on_an_exact_default_binding` in `list_view`).
    /// **Among the arrows, losing `←` / `→` of the tree (collapse / expand) hurts the most**, so
    /// this side also checks that **not a single plain press or `Shift`
    /// combination is stolen**. Only the `Ctrl` tier of the `Any` scope is stolen — tab
    /// operations (#878), drive cycling (#1491) and the tab list (#1392), all only on an exact
    /// match.
    #[test]
    fn pass_through_keys_are_stolen_only_on_an_exact_default_binding() {
        for vkey in [
            VK_UP.0, VK_DOWN.0, VK_LEFT.0, VK_RIGHT.0, VK_PRIOR.0, VK_NEXT.0,
        ] {
            for ctrl in [false, true] {
                for shift in [false, true] {
                    let main_hwnd = test_hwnd(1);
                    let tree_hwnd = test_hwnd(2);
                    let state = create_test_state();
                    let provider = RecordingProvider::new();
                    if shift {
                        provider.press_shift();
                    }
                    let handler = TreeViewKeyHandler::new(main_hwnd);
                    let msg = key_msg(tree_hwnd, vkey);
                    let got = outcome_of(
                        handler.handle(vkey, ctrl, &state, &msg, &provider),
                        provider.take_sent(),
                    );
                    let is_ctrl_binding = ctrl
                        && !shift
                        && (vkey == VK_PRIOR.0
                            || vkey == VK_NEXT.0
                            || vkey == VK_LEFT.0
                            || vkey == VK_RIGHT.0
                            || vkey == VK_DOWN.0);
                    let expected = if is_ctrl_binding {
                        Outcome::Forward(vkey)
                    } else {
                        Outcome::PassThrough
                    };
                    assert_eq!(
                        got, expected,
                        "vkey={vkey:#x} ctrl={ctrl} shift={shift} is dispatched wrongly"
                    );
                }
            }
        }
    }
}
