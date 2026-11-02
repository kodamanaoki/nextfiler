//! Key handling while the Omnibar (a COMBOBOX) has focus in filter mode (#642 / Omnibar #644).
//!
//! Character input passes through to the EDIT part of the COMBOBOX (`CBN_EDITCHANGE` reflects the
//! filtering); only `Escape` (clear the filter) and `Enter` (move focus to the list) are
//! intercepted and forwarded to the main window as `AppMessage::KeyEvent`. They are handled by
//! `handle_escape_key` / `handle_return_key` of
//! [`KeyboardHandler`](crate::presentation::keyboard::handler::KeyboardHandler).
//!
//! In addition, because the unified target is a COMBOBOX, `F4` / `↑` / `↓` (the keys that open
//! the history dropdown / walk through the history) are swallowed here (consumed, not handed to
//! the COMBOBOX). Showing and selecting the path history is meaningless while in filter mode
//! (#644).
//!
//! Search mode (#649 / Omnibar `Search` mode) needs the same key handling (forward Esc/Enter plus
//! swallow the history keys), so it shares this handler. What Enter/Esc actually do branches on
//! the mode (`handle_return_key` / `handle_escape_key`).

use super::{KeyHandler, KeyboardStateProvider};
use crate::presentation::windows::main_window::app_message::send_key_event_via;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_F4, VK_RETURN, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::MSG;

pub struct FilterInputKeyHandler {
    main_hwnd: HWND,
}

impl FilterInputKeyHandler {
    pub fn new(main_hwnd: HWND) -> Self {
        Self { main_hwnd }
    }
}

impl KeyHandler for FilterInputKeyHandler {
    fn handle(
        &self,
        vkey: u16,
        _ctrl_pressed: bool,
        _state: &WindowState,
        message: &MSG,
        provider: &dyn KeyboardStateProvider,
    ) -> bool {
        // Esc / Enter are handled on the application side (clear / focus the list).
        if vkey == VK_ESCAPE.0 || vkey == VK_RETURN.0 {
            send_key_event_via(provider, self.main_hwnd, message.wParam.0 as u16);
            return true;
        }
        // F4 / ↑ / ↓ are the COMBOBOX keys that open the history dropdown and walk through the
        // history. They are meaningless in filter mode, so consume them and do not hand them to
        // the COMBOBOX (so the dropdown does not open, #644).
        if vkey == VK_F4.0 || vkey == VK_DOWN.0 || vkey == VK_UP.0 {
            return true;
        }
        // Everything else passes through to the EDIT part of the COMBOBOX (character input →
        // CBN_EDITCHANGE).
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::keyboard::constants::{KEY_A, KEY_K, KEY_SLASH};
    use crate::presentation::keyboard::handlers::test_support::{
        Outcome, RecordingProvider, key_msg, outcome_of, test_hwnd,
    };
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_BACK, VK_LEFT, VK_TAB};

    fn press(vkey: u16, ctrl: bool) -> Outcome {
        let main_hwnd = test_hwnd(1);
        let omnibar_hwnd = test_hwnd(4);
        let state = create_test_state();
        let provider = RecordingProvider::new();
        let handler = FilterInputKeyHandler::new(main_hwnd);
        let msg = key_msg(omnibar_hwnd, vkey);
        let consumed = handler.handle(vkey, ctrl, &state, &msg, &provider);
        outcome_of(consumed, provider.take_sent())
    }

    /// The dispatch table on the Omnibar in filter / search / mark mode (#895).
    #[test]
    fn filter_input_key_routing_table() {
        // (vkey, ctrl, expected, description)
        let cases: &[(u16, bool, Outcome, &str)] = &[
            (
                VK_ESCAPE.0,
                false,
                Outcome::Forward(VK_ESCAPE.0),
                "Esc = clear the filter (handled on the application side)",
            ),
            (
                VK_RETURN.0,
                false,
                Outcome::Forward(VK_RETURN.0),
                "Enter = confirm (handled on the application side)",
            ),
            (
                VK_F4.0,
                false,
                Outcome::Swallow,
                "F4 is swallowed so the history dropdown does not open",
            ),
            (
                VK_DOWN.0,
                false,
                Outcome::Swallow,
                "↓ is swallowed to prevent walking through the history",
            ),
            (VK_UP.0, false, Outcome::Swallow, "↑ likewise"),
            (
                KEY_A,
                false,
                Outcome::PassThrough,
                "characters pass through to the EDIT part (CBN_EDITCHANGE filters)",
            ),
            (
                KEY_K,
                false,
                Outcome::PassThrough,
                "a command key is also just a character while filtering",
            ),
            (
                KEY_SLASH,
                false,
                Outcome::PassThrough,
                "the launch key / is also typed as a character while filtering",
            ),
            (
                VK_BACK.0,
                false,
                Outcome::PassThrough,
                "Backspace goes to the character deletion of the EDIT part",
            ),
            (
                VK_LEFT.0,
                false,
                Outcome::PassThrough,
                "← moves the caret (unlike ↑↓, it is not swallowed)",
            ),
            (
                VK_TAB.0,
                false,
                Outcome::PassThrough,
                "Tab is picked up first by the GlobalKeyHandler in front of this one",
            ),
            (
                KEY_A,
                true,
                Outcome::PassThrough,
                "with Ctrl it also passes through to EDIT (this handler ignores ctrl)",
            ),
        ];

        for (vkey, ctrl, expected, why) in cases {
            let got = press(*vkey, *ctrl);
            assert_eq!(got, *expected, "vkey={vkey:#x} ctrl={ctrl}: {why}");
        }
    }
}
