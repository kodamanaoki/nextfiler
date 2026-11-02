//! Key handling while the Omnibar (a COMBOBOX) has focus in the command palette (#42 / Omnibar
//! `Command` mode) and in the tab list (#1392 / `Tabs` mode). The two modes share the same
//! container and the same meaning of the keystrokes, so they share one handler.
//!
//! Character input passes through to the EDIT part of the COMBOBOX (`CBN_EDITCHANGE` filters the
//! candidates); only `Escape` (dismiss the palette) and `Enter` (run the selected command) are
//! intercepted and forwarded to the main window as `AppMessage::KeyEvent`. They are handled by
//! `handle_escape_key` / `handle_return_key` of
//! [`KeyboardHandler`](crate::presentation::keyboard::handler::KeyboardHandler).
//!
//! Unlike the filter mode, `↑` / `↓` are **passed through, not swallowed**, so that the up and
//! down keys can select a candidate while the candidate dropdown is open (the selection change is
//! `CBN_SELCHANGE`, which is not text input in the EDIT part, so the candidates are not filtered
//! again).

use super::{KeyHandler, KeyboardStateProvider};
use crate::presentation::windows::main_window::app_message::send_key_event_via;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::MSG;

pub struct CommandInputKeyHandler {
    main_hwnd: HWND,
}

impl CommandInputKeyHandler {
    pub fn new(main_hwnd: HWND) -> Self {
        Self { main_hwnd }
    }
}

impl KeyHandler for CommandInputKeyHandler {
    fn handle(
        &self,
        vkey: u16,
        _ctrl_pressed: bool,
        _state: &WindowState,
        message: &MSG,
        provider: &dyn KeyboardStateProvider,
    ) -> bool {
        // Esc (dismiss) / Enter (run) are handled on the application side.
        if vkey == VK_ESCAPE.0 || vkey == VK_RETURN.0 {
            send_key_event_via(provider, self.main_hwnd, message.wParam.0 as u16);
            return true;
        }
        // Everything else (character input, candidate selection with ↑ / ↓) passes through to the
        // COMBOBOX.
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::keyboard::constants::{KEY_A, KEY_COLON};
    use crate::presentation::keyboard::handlers::test_support::{
        Outcome, RecordingProvider, key_msg, outcome_of, test_hwnd,
    };
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_BACK, VK_DOWN, VK_F4, VK_UP};

    fn press(vkey: u16, ctrl: bool) -> Outcome {
        let main_hwnd = test_hwnd(1);
        let omnibar_hwnd = test_hwnd(4);
        let state = create_test_state();
        let provider = RecordingProvider::new();
        let handler = CommandInputKeyHandler::new(main_hwnd);
        let msg = key_msg(omnibar_hwnd, vkey);
        let consumed = handler.handle(vkey, ctrl, &state, &msg, &provider);
        outcome_of(consumed, provider.take_sent())
    }

    /// The dispatch table on the Omnibar in command palette mode (#895).
    /// The point is that, unlike the filter mode, it does not swallow `↑` / `↓` / `F4`.
    #[test]
    fn command_input_key_routing_table() {
        // (vkey, ctrl, expected, description)
        let cases: &[(u16, bool, Outcome, &str)] = &[
            (
                VK_ESCAPE.0,
                false,
                Outcome::Forward(VK_ESCAPE.0),
                "Esc = dismiss the palette (handled on the application side)",
            ),
            (
                VK_RETURN.0,
                false,
                Outcome::Forward(VK_RETURN.0),
                "Enter = run the selected command (handled on the application side)",
            ),
            (
                VK_UP.0,
                false,
                Outcome::PassThrough,
                "↑ passes through for candidate selection (filter mode swallows it)",
            ),
            (VK_DOWN.0, false, Outcome::PassThrough, "↓ likewise"),
            (
                VK_F4.0,
                false,
                Outcome::PassThrough,
                "F4 is not swallowed either (the difference from filter mode)",
            ),
            (
                KEY_A,
                false,
                Outcome::PassThrough,
                "characters pass through to the EDIT part (filtering the candidates)",
            ),
            (
                KEY_COLON,
                false,
                Outcome::PassThrough,
                "the launch key : is also typed as a character while in the palette",
            ),
            (
                VK_BACK.0,
                false,
                Outcome::PassThrough,
                "Backspace goes to the character deletion of the EDIT part",
            ),
            (
                KEY_A,
                true,
                Outcome::PassThrough,
                "with Ctrl it also passes through (this handler ignores ctrl)",
            ),
        ];

        for (vkey, ctrl, expected, why) in cases {
            let got = press(*vkey, *ctrl);
            assert_eq!(got, *expected, "vkey={vkey:#x} ctrl={ctrl}: {why}");
        }
    }
}
