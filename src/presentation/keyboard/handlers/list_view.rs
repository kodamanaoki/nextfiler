use super::{KeyHandler, KeyboardStateProvider, shift_pressed};
use crate::presentation::keyboard::binding::Scope;
use crate::presentation::windows::main_window::app_message::send_key_event_via;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_MENU;
use windows::Win32::UI::WindowsAndMessaging::MSG;

pub struct ListViewKeyHandler {
    main_hwnd: HWND,
}

impl ListViewKeyHandler {
    pub fn new(main_hwnd: HWND) -> Self {
        Self { main_hwnd }
    }

    fn is_navigation_key(&self, vkey: u16) -> bool {
        crate::presentation::keyboard::key_mapping::is_navigation_key(vkey)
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
            crate::presentation::keyboard::binding::Scope::List,
        )
    }
}

impl KeyHandler for ListViewKeyHandler {
    fn handle(
        &self,
        vkey: u16,
        ctrl_pressed: bool,
        state: &WindowState,
        message: &MSG,
        provider: &dyn KeyboardStateProvider,
    ) -> bool {
        // Navigation keys are allowed their normal handling. Only when there is an assignment that
        // **exactly matches** the modifiers held and the focus, it turns to interception (#1575).
        // The default table binds none of these keys, so unless the user writes one in
        // `[keybindings]`, this passes through as before.
        if self.is_navigation_key(vkey) {
            // During a search, `↑`/`↓` (unmodified) are forwarded to the main window as the move
            // to the match (#2293) — this takes priority over the control's default cursor
            // movement.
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
                Scope::List,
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

        // An unbound A-Z key is only consumed and does nothing (no WM_CHAR is generated either). In
        // the native ListView era this suppressed the built-in type-to-select, but the list since
        // #480 has no first-character jump at all (#2348). The tree side passes it through, but
        // it is the same in that nothing happens where it arrives.
        if is_alpha {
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
        VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F2, VK_F5, VK_F7, VK_HOME, VK_LEFT,
        VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB, VK_UP,
    };

    /// Passes one keystroke through with the list focused.
    fn press(vkey: u16, ctrl: bool, is_searching: bool) -> Outcome {
        let main_hwnd = test_hwnd(1);
        let list_hwnd = test_hwnd(2);
        let mut state = create_test_state();
        state.ui.search_state.is_searching = is_searching;

        let provider = RecordingProvider::new();
        let handler = ListViewKeyHandler::new(main_hwnd);
        let msg = key_msg(list_hwnd, vkey);
        let consumed = handler.handle(vkey, ctrl, &state, &msg, &provider);
        outcome_of(consumed, provider.take_sent())
    }

    /// The `Shift`-pressed version of [`press`] (`ctrl` can be specified together).
    fn press_shifted(vkey: u16, ctrl: bool, is_searching: bool) -> Outcome {
        let main_hwnd = test_hwnd(1);
        let view_hwnd = test_hwnd(2);
        let mut state = create_test_state();
        state.ui.search_state.is_searching = is_searching;

        let provider = RecordingProvider::new();
        provider.press_shift();
        let handler = ListViewKeyHandler::new(main_hwnd);
        let msg = key_msg(view_hwnd, vkey);
        let consumed = handler.handle(vkey, ctrl, &state, &msg, &provider);
        outcome_of(consumed, provider.take_sent())
    }

    /// A table of chord × expected dispatch (#895). `ListViewKeyHandler` sorts keys into three
    /// choices: "pass through / forward to the main window / consume only".
    /// Looking up chord → Command ID at the forwarding destination is the job of `binding` (the
    /// tests there).
    #[test]
    fn list_view_key_routing_table() {
        // (vkey, ctrl, searching, expected, description)
        let cases: &[(u16, bool, bool, Outcome, &str)] = &[
            // --- Navigation keys pass through to the list default (is_navigation_key) ---
            (VK_UP.0, false, false, Outcome::PassThrough, "↑ selects up"),
            (
                VK_DOWN.0,
                false,
                false,
                Outcome::PassThrough,
                "↓ selects down",
            ),
            (VK_LEFT.0, false, false, Outcome::PassThrough, "← column"),
            (VK_RIGHT.0, false, false, Outcome::PassThrough, "→ column"),
            (
                VK_PRIOR.0,
                false,
                false,
                Outcome::PassThrough,
                "PageUp moves by one page (if intercepted, dispatch has no handling and it would \
                 be a no-op)",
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
                "Enter is left to the list's execute notification",
            ),
            (
                VK_BACK.0,
                false,
                false,
                Outcome::PassThrough,
                "Backspace is handled by the list as ILVN_BACKSPACE",
            ),
            (
                VK_TAB.0,
                false,
                false,
                Outcome::PassThrough,
                "Tab is picked up first by the GlobalKeyHandler in front of this one",
            ),
            // --- Keys that have a command in the binding table are forwarded ---
            (
                KEY_K,
                false,
                false,
                Outcome::Forward(KEY_K),
                "K = New Folder",
            ),
            (KEY_D, false, false, Outcome::Forward(KEY_D), "D = delete"),
            (
                VK_DELETE.0,
                false,
                false,
                Outcome::Forward(VK_DELETE.0),
                "Delete = delete",
            ),
            (
                VK_SPACE.0,
                false,
                false,
                Outcome::Forward(VK_SPACE.0),
                "Space = toggle the selection",
            ),
            (
                VK_HOME.0,
                false,
                false,
                Outcome::Forward(VK_HOME.0),
                "Home = toggle all marks",
            ),
            (
                VK_HOME.0,
                true,
                false,
                Outcome::Forward(VK_HOME.0),
                "Ctrl+Home = move to the first item (#1390)",
            ),
            (
                VK_END.0,
                true,
                false,
                Outcome::Forward(VK_END.0),
                "Ctrl+End = move to the last item (#1390). Forwarded separately from the \
                 PassThrough of a plain End",
            ),
            (
                VK_F2.0,
                false,
                false,
                Outcome::Forward(VK_F2.0),
                "F2 = rename",
            ),
            (
                VK_F5.0,
                false,
                false,
                Outcome::Forward(VK_F5.0),
                "F5 = refresh to the latest information (#1044 removed it from the pass-through \
                 of is_navigation_key)",
            ),
            (
                KEY_BACKSLASH,
                false,
                false,
                Outcome::Forward(KEY_BACKSLASH),
                "\\ = go to the root",
            ),
            (
                KEY_1,
                false,
                false,
                Outcome::Forward(KEY_1),
                "1 = single pane",
            ),
            (
                KEY_CARET,
                false,
                false,
                Outcome::Forward(KEY_CARET),
                "^ = toggle Pinned",
            ),
            // --- Special-tier keys outside the binding table are forwarded too (dispatch handles
            // them) ---
            (
                KEY_SLASH,
                false,
                false,
                Outcome::Forward(KEY_SLASH),
                "/ = start the instant filter",
            ),
            (
                KEY_COLON,
                false,
                false,
                Outcome::Forward(KEY_COLON),
                ": = start the command palette",
            ),
            (
                KEY_S,
                false,
                false,
                Outcome::Forward(KEY_S),
                "S = start search mode",
            ),
            (
                VK_ESCAPE.0,
                false,
                false,
                Outcome::Forward(VK_ESCAPE.0),
                "Esc = end the search, cancel a D&D",
            ),
            // --- Incremental search (Shift+letter / a letter during a search) ---
            (
                KEY_J,
                true,
                false,
                Outcome::Swallow,
                "an unassigned Ctrl+letter does not start the incremental search and is treated as \
                 unbound, like a plain letter (#2585. Shift+letter starts it)",
            ),
            (
                KEY_K,
                true,
                false,
                Outcome::Forward(KEY_K),
                "Ctrl+K is bound (transfer to a bookmark, moved out of Shift+C in #2585), so it is \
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
                Outcome::Swallow,
                "an unbound letter is only consumed (the list has no first-character jump, #2348)",
            ),
            (
                KEY_W,
                false,
                false,
                Outcome::Swallow,
                "W also gave up its default key in #1525 and became an unbound letter (it passes \
                 through in the tree)",
            ),
            (
                VK_END.0,
                false,
                false,
                Outcome::PassThrough,
                "End also gave up its binding in #1525 and returned to the list default (move to \
                 the last item)",
            ),
            (
                KEY_4,
                false,
                false,
                Outcome::PassThrough,
                "4 gave up its binding in #1526. It is not a letter, so it is not even consumed \
                 and falls to the list default",
            ),
            (
                // `F6` became the default key of `focus-other-pane` in #1404, so the representative
                // unbound key was moved to `F7`.
                VK_F7.0,
                false,
                false,
                Outcome::PassThrough,
                "an unassigned chord is not swallowed but falls through to the list default",
            ),
            (
                KEY_INSERT,
                false,
                false,
                Outcome::PassThrough,
                "a plain Insert also had its hard-coded companion (a suppress-only reservation) \
                 removed in #1576 and returned to passing through",
            ),
            (
                KEY_F4,
                false,
                false,
                Outcome::PassThrough,
                "a plain F4 likewise (for these 2 keys only the Ctrl combination is a tab \
                 operation)",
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

    /// During a search, `↑`/`↓` (unmodified) are forwarded to the main window as the move to the
    /// match (#2293). When not searching, they pass through as before. `Shift+↓` (range
    /// selection) keeps passing through even during a search.
    #[test]
    fn search_arrow_keys_are_forwarded_only_when_searching_and_unmodified() {
        let cases: &[(u16, bool, bool, Outcome, &str)] = &[
            (
                VK_UP.0,
                true,
                false,
                Outcome::Forward(VK_UP.0),
                "↑ during a search is forwarded as the move to the match",
            ),
            (
                VK_DOWN.0,
                true,
                false,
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
            (
                VK_DOWN.0,
                true,
                true,
                Outcome::PassThrough,
                "even during a search, Shift+↓ (range selection) keeps passing through",
            ),
        ];

        for (vkey, is_searching, shift, expected, why) in cases {
            let main_hwnd = test_hwnd(1);
            let list_hwnd = test_hwnd(2);
            let mut state = create_test_state();
            state.ui.search_state.is_searching = *is_searching;

            let provider = RecordingProvider::new();
            if *shift {
                provider.press_shift();
            }
            let handler = ListViewKeyHandler::new(main_hwnd);
            let msg = key_msg(list_hwnd, *vkey);
            let got = outcome_of(
                handler.handle(*vkey, false, &state, &msg, &provider),
                provider.take_sent(),
            );
            assert_eq!(got, *expected, "{why}");
        }
    }

    /// `Ctrl+Space` (mark all) and `Shift+Space` (toggle the mark search) are forwarded by
    /// `intercept_in_view` regardless of the modifiers even during a search (#2293, because Space
    /// has an unmodified binding in the List scope). Confirms that they are actually forwarded as
    /// the entry points of the search-only operations.
    #[test]
    fn ctrl_and_shift_space_are_forwarded_during_search() {
        for (ctrl, shift, why) in [
            (true, false, "Ctrl+Space reaches mark-all during a search"),
            (
                false,
                true,
                "Shift+Space reaches the mark search toggle during a search",
            ),
        ] {
            let main_hwnd = test_hwnd(1);
            let list_hwnd = test_hwnd(2);
            let mut state = create_test_state();
            state.ui.search_state.is_searching = true;

            let provider = RecordingProvider::new();
            if shift {
                provider.press_shift();
            }
            let handler = ListViewKeyHandler::new(main_hwnd);
            let msg = key_msg(list_hwnd, VK_SPACE.0);
            let got = outcome_of(
                handler.handle(VK_SPACE.0, ctrl, &state, &msg, &provider),
                provider.take_sent(),
            );
            assert_eq!(got, Outcome::Forward(VK_SPACE.0), "{why}");
        }
    }

    /// `Shift`+letter and `Ctrl+Shift`+letter are reserved for the incremental search while the
    /// list has focus too (#895 / #2585). All 26 letters A–Z must not be intercepted as commands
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

    /// During a search, all of A–Z are forwarded as the matching word (even a command key is not
    /// intercepted).
    #[test]
    fn alpha_during_search_is_always_forwarded() {
        for vkey in KEY_A..=KEY_Z {
            assert_eq!(
                press(vkey, false, true),
                Outcome::Forward(vkey),
                "{} during a search does not reach the matching word",
                char::from(vkey as u8)
            );
        }
    }

    /// Keys in the pass-through set are stolen **only when the default table has an exact-match
    /// binding** (#1575).
    ///
    /// By adding the exact-match lane, these keys for the first time "can be intercepted
    /// conditionally". The default table binds none of them without `Ctrl`
    /// (`free_keys::no_default_binding_lands_on_a_pass_through_key`), so in the plain state only
    /// 5 keys of the `Ctrl` tier are stolen — `Ctrl+PageUp` / `Ctrl+PageDown` for tab operations,
    /// `Ctrl+←` / `Ctrl+→` for drive cycling (#1491), and `Ctrl+↓` for the tab list (#1392). A
    /// mutation that loosens the condition of the lane (such as reverting the exact match to the
    /// per-vkey unit of `intercept_in_view`) fails here, because even `Shift+↑` and a plain
    /// `PageUp` would become Forward.
    ///
    /// On a real machine `Ctrl+PageUp` / `Ctrl+PageDown` are consumed by the `GlobalKeyHandler` in
    /// front, so the behavior does not change even if this is Forward (what is looked up at the
    /// forwarding destination is the same `IDM_TAB_PREV` / `IDM_TAB_NEXT`). It brings into line
    /// the fact that the `Ctrl` lane originally regarded these keys as interception targets
    /// (`test_should_handle_in_list_view_ctrl_only_bindings` in `key_mapping`) while the early
    /// return of the pass-through sat in front of it and kept them from arriving.
    ///
    /// **The reverse direction (intercepted once the user assigns it) cannot be checked here.**
    /// Whether to intercept depends on the one effective table for the whole process
    /// (`binding::table()`), which a test cannot swap. That is checked on the `binding::merge`
    /// side, which can be given a binding table explicitly
    /// (`pass_through_keys_can_be_bound_and_are_intercepted` and others), and by in-app
    /// verification.
    #[test]
    fn pass_through_keys_are_stolen_only_on_an_exact_default_binding() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F10;
        // `F10` comes on the WM_SYSKEYDOWN route (`key_event_filter`), so it does not arrive
        // here, but pin that it is not stolen even if it came as WM_KEYDOWN.
        let keys = [
            VK_UP.0, VK_DOWN.0, VK_LEFT.0, VK_RIGHT.0, VK_PRIOR.0, VK_NEXT.0, VK_F10.0,
        ];
        for vkey in keys {
            for ctrl in [false, true] {
                for shift in [false, true] {
                    let main_hwnd = test_hwnd(1);
                    let list_hwnd = test_hwnd(2);
                    let state = create_test_state();
                    let provider = RecordingProvider::new();
                    if shift {
                        provider.press_shift();
                    }
                    let handler = ListViewKeyHandler::new(main_hwnd);
                    let msg = key_msg(list_hwnd, vkey);
                    let got = outcome_of(
                        handler.handle(vkey, ctrl, &state, &msg, &provider),
                        provider.take_sent(),
                    );
                    // The default table holds only 5 keys of the `Ctrl` tier in this band —
                    // `Ctrl+PageUp` / `Ctrl+PageDown` for tab operations (#878), `Ctrl+←` /
                    // `Ctrl+→` for drive cycling (#1491), and `Ctrl+↓` for the tab list (#1392).
                    // Adding `Shift` is no exact match, so it returns to passing through
                    // (`Ctrl+Shift+←` stays a range selection).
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
