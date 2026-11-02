use super::{KeyHandler, KeyboardStateProvider};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::windows::main_window::app_message::send_key_event_via;
use crate::presentation::windows::window_state::{OmnibarController, WindowState};
use std::sync::Mutex;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::MSG;

enum AddressBarMode {
    Normal,
    History { cursor: usize, saved_text: String },
    RegisteredFolder { cursor: usize, saved_text: String },
}

struct ModeState {
    mode: AddressBarMode,
}

pub struct AddressBarKeyHandler {
    main_hwnd: HWND,
    mode_state: Mutex<ModeState>,
}

impl AddressBarKeyHandler {
    pub fn new(main_hwnd: HWND) -> Self {
        Self {
            main_hwnd,
            mode_state: Mutex::new(ModeState {
                mode: AddressBarMode::Normal,
            }),
        }
    }
}

impl KeyHandler for AddressBarKeyHandler {
    fn handle(
        &self,
        vkey: u16,
        ctrl_pressed: bool,
        state: &WindowState,
        message: &MSG,
        provider: &dyn KeyboardStateProvider,
    ) -> bool {
        // ↑/↓ (without Ctrl): while the candidates of the subfolder completion (#1377) are open,
        // pass them through to the COMBOBOX so that it selects a candidate (the selection change
        // is `CBN_SELCHANGE`. No cycling while on a candidate).
        if !ctrl_pressed
            && (vkey == VK_UP.0 || vkey == VK_DOWN.0)
            && OmnibarController::path_completion_open(state)
        {
            return false;
        }

        // ↑/↓ (without Ctrl): custom mode navigation
        if !ctrl_pressed && (vkey == VK_UP.0 || vkey == VK_DOWN.0) {
            return self.handle_arrow_key(vkey, state);
        }

        // Ctrl+Backspace: delete the preceding path segment (#1139). Pass it neither to the
        // COMBOBOX default nor to the main window; finish it here.
        if ctrl_pressed && vkey == VK_BACK.0 {
            self.reset_mode();
            if let Some(ab) = &state.ui.ui_components.address_bar {
                ab.delete_word_backwards();
            }
            return true;
        }

        // Enter / Tab: normal handling after resetting the mode
        if vkey == VK_RETURN.0 || vkey == VK_TAB.0 {
            // On the Enter key, while cycling through history/bookmarks, set nav_path in the
            // address bar
            if vkey == VK_RETURN.0 {
                self.restore_nav_path_for_enter(state);
            }
            self.reset_mode();
            send_key_event_via(provider, self.main_hwnd, message.wParam.0 as u16);
            return true;
        }

        // Escape: if in a mode, restore the original text and then send it to the main window
        if vkey == VK_ESCAPE.0 {
            self.restore_and_reset(state);
            send_key_event_via(provider, self.main_hwnd, message.wParam.0 as u16);
            return true;
        }

        // Any other key (a printable character, etc.) resets the mode
        if !ctrl_pressed {
            self.reset_mode();
        }

        // Leave it to the standard behavior of the COMBOBOX
        false
    }
}

impl AddressBarKeyHandler {
    fn reset_mode(&self) {
        if let Ok(mut ms) = self.mode_state.lock() {
            ms.mode = AddressBarMode::Normal;
        }
    }

    /// When Enter is pressed while cycling through history/bookmarks, replaces the displayed text
    /// with nav_path. This lets handle_return_key of main_window receive a string that
    /// from_string() can parse.
    fn restore_nav_path_for_enter(&self, state: &WindowState) {
        let Ok(ms) = self.mode_state.lock() else {
            return;
        };
        let nav = match &ms.mode {
            AddressBarMode::History { cursor, .. } => state
                .services
                .history_manager
                .get_history()
                .unwrap_or_default()
                .get(*cursor)
                .cloned(),
            AddressBarMode::RegisteredFolder { cursor, .. } => state
                .services
                .registered_folder_manager
                .get()
                .get(*cursor)
                .map(|f| f.path.clone()),
            AddressBarMode::Normal => None,
        };
        drop(ms);
        if let Some(nav) = nav
            && let Some(ab) = &state.ui.ui_components.address_bar
        {
            ab.set_path(&nav);
        }
    }

    fn restore_and_reset(&self, state: &WindowState) {
        if let Ok(mut ms) = self.mode_state.lock() {
            let saved = match &ms.mode {
                AddressBarMode::History { saved_text, .. } => Some(saved_text.clone()),
                AddressBarMode::RegisteredFolder { saved_text, .. } => Some(saved_text.clone()),
                AddressBarMode::Normal => None,
            };
            ms.mode = AddressBarMode::Normal;
            drop(ms); // release the lock before accessing address_bar

            if let Some(text) = saved
                && let Some(ab) = &state.ui.ui_components.address_bar
            {
                ab.set_path(&text);
            }
        }
    }

    fn handle_arrow_key(&self, vkey: u16, state: &WindowState) -> bool {
        let Ok(mut ms) = self.mode_state.lock() else {
            return false;
        };

        match &ms.mode {
            AddressBarMode::Normal => {
                if vkey == VK_UP.0 {
                    // Move to history mode (do nothing if there are 0 history entries)
                    let history = state
                        .services
                        .history_manager
                        .get_history()
                        .unwrap_or_default();
                    if history.is_empty() {
                        return true;
                    }
                    let saved_text = get_address_bar_text(state);
                    let first = history[0].clone();
                    let first_display = VirtualPath::from_string(&first).address_bar_path();
                    ms.mode = AddressBarMode::History {
                        cursor: 0,
                        saved_text,
                    };
                    drop(ms);
                    set_address_bar_text(state, &first_display);
                } else {
                    // Move to bookmark mode (do nothing if there are 0 bookmarks)
                    let folders = state.services.registered_folder_manager.get();
                    if folders.is_empty() {
                        return true;
                    }
                    let saved_text = get_address_bar_text(state);
                    let first = folders[0].path.clone();
                    let first_display = VirtualPath::from_string(&first).address_bar_path();
                    ms.mode = AddressBarMode::RegisteredFolder {
                        cursor: 0,
                        saved_text,
                    };
                    drop(ms);
                    set_address_bar_text(state, &first_display);
                }
                true
            }

            AddressBarMode::History { cursor, saved_text } => {
                let history = state
                    .services
                    .history_manager
                    .get_history()
                    .unwrap_or_default();
                let cursor = *cursor;
                let saved_text = saved_text.clone();

                if vkey == VK_UP.0 {
                    // To an older history entry (stop at the end, no cycling)
                    if cursor + 1 < history.len() {
                        let new_cursor = cursor + 1;
                        let path = history[new_cursor].clone();
                        let display = VirtualPath::from_string(&path).address_bar_path();
                        ms.mode = AddressBarMode::History {
                            cursor: new_cursor,
                            saved_text,
                        };
                        drop(ms);
                        set_address_bar_text(state, &display);
                    }
                    // At the end, do nothing
                } else {
                    // ↓: to a newer history entry, or back to normal mode
                    if cursor == 0 {
                        ms.mode = AddressBarMode::Normal;
                        drop(ms);
                        set_address_bar_text(state, &saved_text);
                    } else {
                        let new_cursor = cursor - 1;
                        let path = history[new_cursor].clone();
                        let display = VirtualPath::from_string(&path).address_bar_path();
                        ms.mode = AddressBarMode::History {
                            cursor: new_cursor,
                            saved_text,
                        };
                        drop(ms);
                        set_address_bar_text(state, &display);
                    }
                }
                true
            }

            AddressBarMode::RegisteredFolder { cursor, saved_text } => {
                let folders = state.services.registered_folder_manager.get();
                let cursor = *cursor;
                let saved_text = saved_text.clone();

                if vkey == VK_DOWN.0 {
                    // To the next bookmark (stop at the end, no cycling)
                    if cursor + 1 < folders.len() {
                        let new_cursor = cursor + 1;
                        let path = folders[new_cursor].path.clone();
                        let display = VirtualPath::from_string(&path).address_bar_path();
                        ms.mode = AddressBarMode::RegisteredFolder {
                            cursor: new_cursor,
                            saved_text,
                        };
                        drop(ms);
                        set_address_bar_text(state, &display);
                    }
                    // At the end, do nothing
                } else {
                    // ↑: to the previous bookmark, or back to normal mode
                    if cursor == 0 {
                        ms.mode = AddressBarMode::Normal;
                        drop(ms);
                        set_address_bar_text(state, &saved_text);
                    } else {
                        let new_cursor = cursor - 1;
                        let path = folders[new_cursor].path.clone();
                        let display = VirtualPath::from_string(&path).address_bar_path();
                        ms.mode = AddressBarMode::RegisteredFolder {
                            cursor: new_cursor,
                            saved_text,
                        };
                        drop(ms);
                        set_address_bar_text(state, &display);
                    }
                }
                true
            }
        }
    }
}

fn get_address_bar_text(state: &WindowState) -> String {
    state
        .ui
        .ui_components
        .address_bar
        .as_ref()
        .map(|ab| ab.get_path())
        .unwrap_or_default()
}

fn set_address_bar_text(state: &WindowState, path: &str) {
    if let Some(ab) = &state.ui.ui_components.address_bar {
        ab.set_path(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::components::specs::AddressBarOperation;
    use crate::presentation::keyboard::constants::KEY_A;
    use crate::presentation::keyboard::handlers::test_support::{
        Outcome, RecordingProvider, key_msg, outcome_of, test_hwnd,
    };
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use crate::tests::mocks::MockAddressBar;

    /// Reproduces the state where the address bar (the path-editing mode of the Omnibar) has
    /// focus. The handler holds the history / bookmark cycling mode internally, so one `Fixture`
    /// runs a series of key operations.
    struct Fixture {
        state: WindowState,
        address_bar: MockAddressBar,
        provider: RecordingProvider,
        handler: AddressBarKeyHandler,
        omnibar_hwnd: HWND,
    }

    impl Fixture {
        /// `history` is given in **display order (newest first)** and `registered` in registration
        /// order.
        fn new(history: &[&str], registered: &[&str], initial_text: &str) -> Self {
            let mut state = create_test_state();
            // add_history pushes to the front, so insert in the reverse of the display order.
            for path in history.iter().rev() {
                state
                    .services
                    .history_manager
                    .add_history((*path).to_string())
                    .unwrap();
            }
            for path in registered {
                state
                    .services
                    .registered_folder_manager
                    .add((*path).to_string());
            }
            let address_bar = MockAddressBar::new();
            address_bar.set_path(initial_text);
            state.ui.ui_components.address_bar = Some(Box::new(address_bar.clone()));

            Self {
                state,
                address_bar,
                provider: RecordingProvider::new(),
                handler: AddressBarKeyHandler::new(test_hwnd(1)),
                omnibar_hwnd: test_hwnd(4),
            }
        }

        fn press(&self, vkey: u16, ctrl: bool) -> Outcome {
            let msg = key_msg(self.omnibar_hwnd, vkey);
            let consumed = self
                .handler
                .handle(vkey, ctrl, &self.state, &msg, &self.provider);
            outcome_of(consumed, self.provider.take_sent())
        }

        /// The string currently displayed in the address bar.
        fn text(&self) -> String {
            self.address_bar.path()
        }
    }

    /// `↑` enters history mode, walks toward the older entries and stops at the end, and `↓`
    /// goes back and returns to the normal text.
    #[test]
    fn arrow_up_walks_history_and_returns_to_saved_text() {
        let f = Fixture::new(&["C:\\newer", "C:\\older"], &[], "C:\\current");

        assert_eq!(f.press(VK_UP.0, false), Outcome::Swallow);
        assert_eq!(f.text(), "C:\\newer", "↑ goes to the newest history entry");
        assert_eq!(f.press(VK_UP.0, false), Outcome::Swallow);
        assert_eq!(
            f.text(),
            "C:\\older",
            "another ↑ goes to the history entry one older"
        );
        assert_eq!(f.press(VK_UP.0, false), Outcome::Swallow);
        assert_eq!(f.text(), "C:\\older", "it stops at the end (no cycling)");
        assert_eq!(f.press(VK_DOWN.0, false), Outcome::Swallow);
        assert_eq!(f.text(), "C:\\newer", "↓ goes back toward the newer");
        assert_eq!(f.press(VK_DOWN.0, false), Outcome::Swallow);
        assert_eq!(
            f.text(),
            "C:\\current",
            "another ↓ from the front returns to the original text"
        );
    }

    /// `↓` enters bookmark mode and stops at the end, and `↑` goes back and returns to the normal
    /// text.
    #[test]
    fn arrow_down_walks_registered_folders_and_returns_to_saved_text() {
        let f = Fixture::new(&[], &["C:\\reg1", "C:\\reg2"], "C:\\current");

        assert_eq!(f.press(VK_DOWN.0, false), Outcome::Swallow);
        assert_eq!(f.text(), "C:\\reg1", "↓ goes to the first bookmark");
        assert_eq!(f.press(VK_DOWN.0, false), Outcome::Swallow);
        assert_eq!(f.text(), "C:\\reg2");
        assert_eq!(f.press(VK_DOWN.0, false), Outcome::Swallow);
        assert_eq!(f.text(), "C:\\reg2", "it stops at the end");
        assert_eq!(f.press(VK_UP.0, false), Outcome::Swallow);
        assert_eq!(f.text(), "C:\\reg1");
        assert_eq!(f.press(VK_UP.0, false), Outcome::Swallow);
        assert_eq!(
            f.text(),
            "C:\\current",
            "another ↑ from the front returns to the original text"
        );
    }

    /// Even with 0 history entries / 0 bookmarks the key is consumed, but the text does not move.
    #[test]
    fn empty_sources_keep_the_text_untouched() {
        let f = Fixture::new(&[], &[], "C:\\current");

        assert_eq!(f.press(VK_UP.0, false), Outcome::Swallow);
        assert_eq!(
            f.text(),
            "C:\\current",
            "with 0 history entries it does not enter history mode"
        );
        assert_eq!(f.press(VK_DOWN.0, false), Outcome::Swallow);
        assert_eq!(
            f.text(),
            "C:\\current",
            "with 0 bookmarks it does not enter bookmark mode"
        );
    }

    /// `Esc` while cycling restores the original text and then forwards to the main window.
    #[test]
    fn escape_restores_saved_text_and_forwards() {
        let f = Fixture::new(&["C:\\newer"], &[], "C:\\current");

        f.press(VK_UP.0, false);
        assert_eq!(f.text(), "C:\\newer");
        assert_eq!(f.press(VK_ESCAPE.0, false), Outcome::Forward(VK_ESCAPE.0));
        assert_eq!(
            f.text(),
            "C:\\current",
            "Esc returns to the text from before the edit"
        );
    }

    /// `Enter` while cycling writes back not the display string but the **raw path** that
    /// `from_string()` can parse, and then forwards (because `handle_return_key` on the main
    /// window side parses it).
    #[test]
    fn enter_writes_back_the_raw_nav_path_and_forwards() {
        // With a pseudo root whose display name ("OneDrive") and raw path ("onedrive-root://")
        // differ, confirm that it is the raw path that gets written back.
        let f = Fixture::new(&["onedrive-root://"], &[], "C:\\current");

        f.press(VK_UP.0, false);
        assert_eq!(
            f.text(),
            "OneDrive",
            "while cycling, the display is the friendly name"
        );
        assert_eq!(f.press(VK_RETURN.0, false), Outcome::Forward(VK_RETURN.0));
        assert_eq!(
            f.text(),
            "onedrive-root://",
            "Enter swaps in the parsable raw path"
        );
    }

    /// `Tab` resets the mode and then forwards (if the reset were missed, the next `↓` would
    /// behave as a continuation of history mode).
    #[test]
    fn tab_resets_the_mode_and_forwards() {
        let f = Fixture::new(&["C:\\newer"], &["C:\\reg1"], "C:\\current");

        f.press(VK_UP.0, false);
        assert_eq!(f.text(), "C:\\newer");
        assert_eq!(f.press(VK_TAB.0, false), Outcome::Forward(VK_TAB.0));
        // If it was reset, the next ↓ is a transition from normal mode = bookmark mode.
        f.press(VK_DOWN.0, false);
        assert_eq!(f.text(), "C:\\reg1");
    }

    /// `Ctrl+Backspace` finishes the word deletion right here (#1139). It neither forwards nor
    /// passes through to the control, and the result of `delete_word_backwards()` is reflected in
    /// the address bar.
    #[test]
    fn ctrl_backspace_deletes_the_last_segment() {
        let f = Fixture::new(&["C:\\newer"], &[], "C:\\Users\\user\\");

        assert_eq!(f.press(VK_BACK.0, true), Outcome::Swallow);
        assert_eq!(
            f.text(),
            "C:\\Users\\",
            "the preceding segment is deleted whole"
        );
        assert_eq!(f.press(VK_BACK.0, true), Outcome::Swallow);
        assert_eq!(
            f.text(),
            "C:\\",
            "repeating it makes the path one level shallower each time"
        );
        // Backspace without Ctrl passes through to the COMBOBOX default (delete one character).
        assert_eq!(f.press(VK_BACK.0, false), Outcome::PassThrough);
        assert_eq!(
            f.text(),
            "C:\\",
            "when passing through, the handler does not touch the text"
        );
    }

    /// `Ctrl+Backspace` while cycling through history/bookmarks leaves the mode and then deletes
    /// (if the reset were missed, the next `↓` would behave as a continuation of the cycling).
    #[test]
    fn ctrl_backspace_resets_the_mode() {
        let f = Fixture::new(&["C:\\newer"], &["C:\\reg1"], "C:\\current");

        f.press(VK_UP.0, false);
        assert_eq!(f.text(), "C:\\newer");
        f.press(VK_BACK.0, true);
        // If it was reset, the next ↓ is a transition from normal mode = bookmark mode.
        f.press(VK_DOWN.0, false);
        assert_eq!(f.text(), "C:\\reg1");
    }

    /// A printable key passes through to the COMBOBOX and resets the mode.
    #[test]
    fn printable_key_passes_through_and_resets_the_mode() {
        let f = Fixture::new(&["C:\\newer"], &["C:\\reg1"], "C:\\current");

        f.press(VK_UP.0, false);
        assert_eq!(f.press(KEY_A, false), Outcome::PassThrough);
        // If it was reset, the next ↓ is a transition to bookmark mode.
        f.press(VK_DOWN.0, false);
        assert_eq!(f.text(), "C:\\reg1");
    }

    /// While the candidates of the subfolder completion (#1377) are **open**, `↑` / `↓` do not
    /// enter the cycling but pass through to the COMBOBOX (selecting a candidate). Even if
    /// candidates are lined up, if they are closed it cycles as before.
    #[test]
    fn arrows_pick_completion_candidates_only_while_they_are_open() {
        use crate::presentation::components::omnibar::OmnibarMode;
        use crate::presentation::components::specs::AddressBarOperation;
        use crate::presentation::windows::window_state::ui_components::{
            CompletionRow, PathCompletionState, PathListing,
        };

        let mut f = Fixture::new(&["C:\\newer"], &["C:\\reg1"], "C:\\W");
        f.state.ui.ui_components.omnibar_mode = OmnibarMode::Edit;
        f.state.ui.ui_components.path_completion = Some(PathCompletionState {
            parent_text: "C:\\".into(),
            listing: PathListing::Ready(vec!["Windows".into()]),
            shown: vec![CompletionRow {
                row: "C:\\Windows".into(),
                accept: "C:\\Windows\\".into(),
            }],
        });
        f.address_bar.show_dropdown();

        assert_eq!(f.press(VK_DOWN.0, false), Outcome::PassThrough);
        assert_eq!(f.press(VK_UP.0, false), Outcome::PassThrough);
        assert_eq!(f.text(), "C:\\W", "the cycling does not rewrite it");

        f.address_bar.close_dropdown();
        assert_eq!(f.press(VK_DOWN.0, false), Outcome::Swallow);
        assert_eq!(
            f.text(),
            "C:\\reg1",
            "when closed, the bookmark cycling works as before"
        );
    }

    /// `Ctrl+↑` / `Ctrl+↓` are not used for cycling and pass through to the COMBOBOX default.
    #[test]
    fn ctrl_arrow_keys_pass_through() {
        let f = Fixture::new(&["C:\\newer"], &["C:\\reg1"], "C:\\current");

        assert_eq!(f.press(VK_UP.0, true), Outcome::PassThrough);
        assert_eq!(f.press(VK_DOWN.0, true), Outcome::PassThrough);
        assert_eq!(f.text(), "C:\\current", "the text does not move");
    }
}
