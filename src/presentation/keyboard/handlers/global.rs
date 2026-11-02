use super::{KeyHandler, KeyboardStateProvider};
use crate::presentation::keyboard::binding;
use crate::presentation::windows::main_window::app_message::send_key_event_via;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_F4, VK_INSERT, VK_MENU, VK_NEXT, VK_PRIOR, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{MSG, WM_COMMAND};

pub struct GlobalKeyHandler {
    main_hwnd: HWND,
}

impl GlobalKeyHandler {
    pub fn new(main_hwnd: HWND) -> Self {
        Self { main_hwnd }
    }
}

/// If the keystroke is addressed to the list (the active tab of each pane) or the tree, the scope
/// of its binding table (#1351).
fn view_scope_of(
    state: &WindowState,
    hwnd: windows::Win32::Foundation::HWND,
) -> Option<binding::Scope> {
    let is_list = state
        .ui
        .pane_manager
        .panes
        .iter()
        .filter_map(|pane| pane.active_tab().list_view.as_ref())
        .any(|lv| lv.get_handle() == hwnd);
    if is_list {
        return Some(binding::Scope::List);
    }
    let is_tree = state
        .ui
        .tree_view_state
        .view
        .as_ref()
        .is_some_and(|tv| tv.get_handle() == hwnd);
    is_tree.then_some(binding::Scope::Tree)
}

impl KeyHandler for GlobalKeyHandler {
    fn handle(
        &self,
        vkey: u16,
        ctrl_pressed: bool,
        state: &WindowState,
        message: &MSG,
        provider: &dyn KeyboardStateProvider,
    ) -> bool {
        // There used to be a hard-coded `Shift+Q` (Cloud Management) in front of this. #2585 handed
        // `Shift`+letter over to the forward direction of the incremental search, so it was removed
        // (the command remains in the Network menu and the command palette, and can be
        // re-assigned in `[keybindings]`).

        // Of the binding table, the commands that "take effect even while text is being typed"
        // (the shortcut list of #906). The chord is not held fixed but looked up from the table,
        // so it follows a re-assignment made in #41. They are taken here because, unless this
        // comes before the focus check, they are consumed by the dedicated handlers of the address
        // bar and of each Omnibar mode and never reach the binding table.
        let chord = binding::Chord {
            key: vkey,
            ctrl: ctrl_pressed,
            shift: provider.get_key_state(0x10) < 0,
            alt: provider.get_key_state(VK_MENU.0 as i32) < 0,
        };
        // A keystroke from the list / tree is looked up by the scope of that view, and yields to
        // the prefix of a two-stroke sequence (#1351. Without that, the first stroke of
        // `Shift+F1 K` would become the help of F1 through the modifier fallback). While in an
        // input field, it is looked up by the assignment of the pane to return to (the bindings
        // split by the context-specific sections).
        let command = match view_scope_of(state, message.hwnd) {
            Some(scope) => binding::focus_independent_command_in_view(chord, scope),
            None => binding::focus_independent_command_for(
                chord,
                state.ui.layout_state.last_focused_pane.binding_scope(),
            ),
        };
        if let Some(id) = command {
            provider.send_message(self.main_hwnd, WM_COMMAND, WPARAM(id), LPARAM(0));
            return true;
        }

        // Handling of the Tab key
        if vkey == VK_TAB.0 {
            send_key_event_via(provider, self.main_hwnd, vkey);
            return true;
        }

        // View operations with the 1, 2, 3 keys (only while the list view has focus)
        //
        // `4` (focus the address bar) was also removed from here, because #1526 gave up its
        // default binding. Unlike the interception derived from the binding table
        // (`intercept_in_view`), this condition is hard-coded, so if it stayed, the global tier
        // would keep swallowing the unbound `4` and it would become a key with no response.
        if vkey == 0x31 || vkey == 0x32 || vkey == 0x33 {
            let mut active_list_views = Vec::new();
            for pane in &state.ui.pane_manager.panes {
                if let Some(lv) = &pane.active_tab().list_view {
                    active_list_views.push(lv.get_handle());
                }
            }
            if active_list_views.contains(&message.hwnd) {
                send_key_event_via(provider, self.main_hwnd, vkey);
                return true;
            }
        }

        // Tab operation shortcuts (Ctrl + Insert, Ctrl + F4, Ctrl + PageUp, Ctrl + PageDown)
        if ctrl_pressed
            && (vkey == VK_INSERT.0 || vkey == VK_F4.0 || vkey == VK_PRIOR.0 || vkey == VK_NEXT.0)
        {
            send_key_event_via(provider, self.main_hwnd, vkey);
            return true;
        }

        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::components::menu::IDM_HELP_SHORTCUTS;
    use crate::presentation::keyboard::constants::{
        KEY_1, KEY_2, KEY_3, KEY_4, KEY_A, KEY_K, KEY_Q, KEY_Z,
    };
    use crate::presentation::keyboard::handlers::test_support::{
        Outcome, RecordingProvider, key_msg, outcome_of, test_hwnd,
    };
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use crate::tests::mocks::MockListView;
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_F11;

    /// Where the message came from. `1` to `3` are intercepted only when they come from the list
    /// view.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum From {
        ListView,
        Other,
    }

    fn press(vkey: u16, ctrl: bool, shift: bool, from: From) -> Outcome {
        let main_hwnd = test_hwnd(1);
        let list_hwnd = test_hwnd(2);
        let other_hwnd = test_hwnd(9);

        let mut state = create_test_state();
        let mut list_view = MockListView::new();
        list_view.handle = list_hwnd;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(list_view));

        let provider = RecordingProvider::new();
        if shift {
            provider.press_shift();
        }
        let handler = GlobalKeyHandler::new(main_hwnd);
        let msg = key_msg(
            match from {
                From::ListView => list_hwnd,
                From::Other => other_hwnd,
            },
            vkey,
        );
        let consumed = handler.handle(vkey, ctrl, &state, &msg, &provider);
        outcome_of(consumed, provider.take_sent())
    }

    /// One row of the table: `(vkey, ctrl, shift, source, expected dispatch, description)`.
    type Case = (u16, bool, bool, From, Outcome, &'static str);

    /// The dispatch table of the global tier, which runs first regardless of focus (#895).
    /// A key that is not taken returns `false` and falls to the per-focus handlers.
    #[test]
    fn global_key_routing_table() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F1, VK_F5};

        let cases: &[Case] = &[
            // --- Keys that used to send a fixed command ---
            (
                KEY_Q,
                false,
                true,
                From::Other,
                Outcome::PassThrough,
                "Shift+Q had its hard-coded Cloud Management removed in #2585 (a capital Q in an \
                 input field, the launch key of the incremental search in the list)",
            ),
            (
                KEY_Q,
                false,
                false,
                From::Other,
                Outcome::PassThrough,
                "plain Q falls to the binding table (the bookmark toggle)",
            ),
            (
                VK_F11.0,
                false,
                false,
                From::Other,
                Outcome::PassThrough,
                "F11 is not handled with a fixed action in this tier (#1531 moved the preview \
                 toggle to the ordinary binding of F3, leaving F11 neither reserved nor assigned)",
            ),
            // The shortcut list (#906). Wherever the focus is (i.e. even when it does not come
            // from the list view), the global tier takes it. In the address bar / Omnibar it would
            // be consumed by the dedicated handlers and never reach the binding table, so it
            // cannot be opened unless it is taken here.
            (
                VK_F1.0,
                false,
                false,
                From::Other,
                Outcome::Command(IDM_HELP_SHORTCUTS),
                "F1 = shortcut list (works even with focus in an input field)",
            ),
            (
                VK_F1.0,
                true,
                true,
                From::Other,
                Outcome::Command(IDM_HELP_SHORTCUTS),
                "through the modifier fallback, Ctrl+Shift+F1 also goes to the same command",
            ),
            // --- Keys forwarded to the main window ---
            (
                VK_TAB.0,
                false,
                false,
                From::Other,
                Outcome::Forward(VK_TAB.0),
                "Tab = move focus between panes",
            ),
            (
                KEY_1,
                false,
                false,
                From::ListView,
                Outcome::Forward(KEY_1),
                "1 = single pane (only when it comes from the list view)",
            ),
            (
                KEY_3,
                false,
                false,
                From::ListView,
                Outcome::Forward(KEY_3),
                "3 = toggle the folder tree (the end of the digit tier)",
            ),
            (
                KEY_4,
                false,
                false,
                From::ListView,
                Outcome::PassThrough,
                "4 lost its default binding in #1526, so the global tier does not take it",
            ),
            (
                KEY_1,
                false,
                false,
                From::Other,
                Outcome::PassThrough,
                "a 1 from anything but the list view is not taken by the global tier",
            ),
            // --- Tab operations require Ctrl ---
            (
                VK_INSERT.0,
                true,
                false,
                From::Other,
                Outcome::Forward(VK_INSERT.0),
                "Ctrl+Insert = add a tab",
            ),
            (
                VK_F4.0,
                true,
                false,
                From::Other,
                Outcome::Forward(VK_F4.0),
                "Ctrl+F4 = close the tab",
            ),
            (
                VK_PRIOR.0,
                true,
                false,
                From::Other,
                Outcome::Forward(VK_PRIOR.0),
                "Ctrl+PageUp = previous tab",
            ),
            (
                VK_NEXT.0,
                true,
                false,
                From::Other,
                Outcome::Forward(VK_NEXT.0),
                "Ctrl+PageDown = next tab",
            ),
            (
                VK_INSERT.0,
                false,
                false,
                From::Other,
                Outcome::PassThrough,
                "a plain Insert is not taken by the global tier",
            ),
            (
                VK_PRIOR.0,
                false,
                false,
                From::ListView,
                Outcome::PassThrough,
                "a plain PageUp goes to the control's page movement",
            ),
            // --- Keys that the global tier does not have fall to the per-focus handlers ---
            (
                KEY_K,
                false,
                false,
                From::ListView,
                Outcome::PassThrough,
                "an ordinary command key is the business of the per-control handlers",
            ),
            (
                VK_F5.0,
                false,
                false,
                From::ListView,
                Outcome::PassThrough,
                "F5 (refresh) is not in the global tier either; it belongs to the binding table \
                 side (the per-control handlers)",
            ),
        ];

        for (vkey, ctrl, shift, from, expected, why) in cases {
            let got = press(*vkey, *ctrl, *shift, *from);
            assert_eq!(
                got, *expected,
                "vkey={vkey:#x} ctrl={ctrl} shift={shift} from={from:?}: {why}"
            );
        }
    }

    /// The global tier consumes no modifier + letter (#895). `Shift`+letter is the capital letter
    /// of an input field and the launch of the incremental search (#2585), and `Ctrl`+letter is
    /// the business of the list / tree bindings (the `Ctrl` lane). The global tier takes only the
    /// allowlist of function keys.
    #[test]
    fn modified_alpha_is_never_consumed_globally() {
        for vkey in KEY_A..=KEY_Z {
            for (ctrl, shift) in [(true, false), (true, true), (false, true)] {
                assert_eq!(
                    press(vkey, ctrl, shift, From::ListView),
                    Outcome::PassThrough,
                    "{}{}{} is consumed by the global tier",
                    if ctrl { "Ctrl+" } else { "" },
                    if shift { "Shift+" } else { "" },
                    char::from(vkey as u8)
                );
            }
        }
    }

    /// The global tier takes only [`FOCUS_INDEPENDENT_COMMANDS`] from the binding table (#906 /
    /// #1362).
    ///
    /// If it also took the other function-key bindings (`F2` = edit in place / `F5` = refresh)
    /// here, the list would move or an edit would start while a path is being typed in the address
    /// bar. This pins that they fall to the per-focus handlers (i.e. they take effect only in the
    /// list / tree).
    ///
    /// **`F3` (open and close the preview) moved to the allowlist in #1362**, so here it is on the
    /// taken side. The preview itself became able to hold focus, and with focus there it could no
    /// longer be closed.
    ///
    /// [`FOCUS_INDEPENDENT_COMMANDS`]: crate::presentation::keyboard::binding::FOCUS_INDEPENDENT_COMMANDS
    #[test]
    fn only_the_allowlisted_commands_are_taken_globally() {
        use crate::presentation::components::menu::IDM_VIEW_PREVIEW;
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F2, VK_F3, VK_F5};
        for vkey in [VK_F2.0, VK_F5.0] {
            assert_eq!(
                press(vkey, false, false, From::ListView),
                Outcome::PassThrough,
                "vkey={vkey:#x} is the business of the per-focus handlers"
            );
        }
        assert_eq!(
            press(VK_F3.0, false, false, From::ListView),
            Outcome::Command(IDM_VIEW_PREVIEW),
            "F3 is taken by the global tier regardless of focus (#1362)"
        );
    }

    /// Even if the list is re-assigned to a character key, the keystrokes of an input field are
    /// not stolen (#906).
    ///
    /// [`focus_independent_command_for`] is limited to function keys, so a character key such as
    /// `K` passes through the global tier and falls to the per-focus handlers. If this loosens, a
    /// user who wrote `"K" = "shortcuts_help"` in `[keybindings]` can no longer type `K` into the
    /// address bar.
    ///
    /// [`focus_independent_command_for`]: crate::presentation::keyboard::binding::focus_independent_command_for
    #[test]
    fn character_keys_never_reach_the_global_allowlist() {
        use crate::presentation::keyboard::binding::{Chord, Scope, focus_independent_command_for};
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_HOME, VK_SPACE};
        for key in [KEY_K, KEY_Q, VK_SPACE.0, VK_HOME.0] {
            assert_eq!(
                focus_independent_command_for(
                    Chord {
                        key,
                        ctrl: false,
                        shift: false,
                        alt: false,
                    },
                    Scope::List
                ),
                None,
                "key={key:#x} is not taken by the global tier"
            );
        }
    }

    /// `2` is also forwarded only when it comes from the list view (the same rule as the two
    /// representative rows of the table).
    ///
    /// Only `1` to `3` of the display mode are intercepted. `4` gave up its default binding in
    /// #1526, so it falls to the per-focus handlers whatever its source (this condition is
    /// hard-coded and not derived from the binding table, so unless it is pinned here, the key
    /// keeps being swallowed as a key with no response).
    #[test]
    fn view_mode_digits_require_list_view_origin() {
        for vkey in [KEY_1, KEY_2, KEY_3] {
            assert_eq!(
                press(vkey, false, false, From::ListView),
                Outcome::Forward(vkey)
            );
            assert_eq!(press(vkey, false, false, From::Other), Outcome::PassThrough);
        }
        for from in [From::ListView, From::Other] {
            assert_eq!(press(KEY_4, false, false, from), Outcome::PassThrough);
        }
    }
}
