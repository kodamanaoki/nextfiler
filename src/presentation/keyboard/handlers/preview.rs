//! Key handling of the preview pane (#1362).
//!
//! Up to #1361 the preview was a display-only window that took no input, so key dispatch had no
//! room for it either. To add in-body search, two lanes, [`ActiveControl::Preview`] and
//! [`ActiveControl::PreviewFind`], were added, and their receiving end is placed here.
//!
//! [`ActiveControl::Preview`]: crate::presentation::key_event_filter
//! [`ActiveControl::PreviewFind`]: crate::presentation::key_event_filter
//!
//! # Not a single list key is stolen
//!
//! What is picked up here is **only while the preview has focus**, and the lanes of
//! `should_handle_in_list_view` (the incremental search and the binding table) are not consulted
//! at all. So the body's `Ctrl+C` (the EDIT default behavior) needs no binding either, and even
//! if `/` is used to start the search, it is structurally a different thing from the list's
//! filter launch (the special tier of `handler.rs`). The same is why `Ctrl+A` is consumed here:
//! not a single character is stolen from the list's incremental search.
//!
//! # But "all keys of the body go to the EDIT" is not true
//!
//! This lane is consulted **after** the [`GlobalKeyHandler`](super::global), so a chord that it
//! picks up first behaves the same in the preview body too — focus-independent bindings (`F1`
//! and others), `Tab`, and `Ctrl+{Insert, F4, PageUp, PageDown}` (tab operations).
//! **`Ctrl+Insert` is one of the standard copy chords of an EDIT, but here it becomes a new
//! tab** (`Ctrl+C` is not in the global tier, so the body can use it for copying as it is).
//! `Ctrl+C` is **consumed here only when there is a rectangular selection** (#2003) — if there is
//! none, it passes through to the default copy of the EDIT as before.
//!
//! # Keys combined with `Alt` arrive by a different route (`WM_SYSKEYDOWN`)
//!
//! `Alt+Shift+arrow/Home/End` (keyboard extension of the rectangular selection, #2050) arrive not
//! as `WM_KEYDOWN` but as `WM_SYSKEYDOWN`. Separately from the list / tree lanes that look up the
//! binding table, the syskey branch of `KeyEventFilter` calls
//! [`PreviewKeyHandler::handle_body_syskey`] only when the preview body has focus. It consumes
//! only those 6 keys combined with `Shift`, and `Alt+←` / `Alt+→` (history navigation) are
//! distinguished by the presence of `Shift` — in the preview lane they pass through as before
//! (the EDIT does nothing).
//!
//! # The tag chips of the Details tab (#2611)
//!
//! The Details tab has no EDIT, and the host itself holds the focus. There, `←` `→` `Home` `End`
//! select a chip, `Enter` presses it, and `Delete` presses its "×". It consumes only while
//! [`PreviewBodyState::chips`] is true (the Details tab has a chip that can be selected by key),
//! `Delete` only when the selected chip has a "×", and while text or an image is shown the keys
//! pass through as before (#1379). Combinations with `Ctrl` / `Shift` are different chords, so
//! they are not stolen (modifier combinations are not stolen).
//!
//! `↑` `↓` `PageUp` `PageDown` scroll the rows of that tab (#3382), and are consumed only while
//! [`PreviewBodyState::rows_overflow`] is true (the rows do not all fit).
//!
//! # The find input is cut off before the global tier
//!
//! The input field is **a place to type text**, so `KeyEventFilter` handles it before the
//! [`GlobalKeyHandler`](super::global). If it were let through, `Tab` and the focus-independent
//! bindings (`F1` and others) would be taken first and never reach the input field (the same
//! reason the EDIT of the inline rename is protected by an early return).

use super::KeyboardStateProvider;
use crate::presentation::components::menu;
use crate::presentation::components::preview_host::block_selection::BlockStep;
use crate::presentation::components::preview_host::info_view::{ChipStep, InfoScroll};
use crate::presentation::components::preview_host::{
    ImageOp, NFPV_BLOCK_STEP, NFPV_CHIP_ACTIVATE, NFPV_CHIP_REMOVE, NFPV_CHIP_STEP,
    NFPV_CLEAR_BLOCK, NFPV_CLOSE_FIND, NFPV_FIND_NEXT, NFPV_FIND_PREV, NFPV_IMAGE_OP,
    NFPV_INFO_SCROLL, NFPV_OPEN_FIND, NFPV_SELECT_ALL,
};
use crate::presentation::keyboard::constants::{KEY_A, KEY_C, KEY_SLASH};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_NEXT, VK_OEM_4, VK_OEM_6, VK_PRIOR,
    VK_RETURN, VK_RIGHT, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{WM_CLOSE, WM_COMMAND};

/// The state of the host that the key handling of the body looks at (#1362).
///
/// `PreviewHost` itself is not passed so that the table can be pinned without creating a window
/// (as with the other handlers, what was sent is observed with a `RecordingProvider`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewBodyState {
    /// Whether text is shown (i.e. whether it can be searched).
    pub shows_text: bool,
    /// Whether an image is shown (i.e. whether rotate / flip work, #1488).
    pub shows_image: bool,
    /// Whether the find bar is open (i.e. whether `Esc` has something to close).
    pub find_open: bool,
    /// Whether there is a rectangular selection (i.e. whether this lane consumes `Ctrl+C` and
    /// `Esc`, #2003).
    pub block_selected: bool,
    /// Whether the Details tab has one or more tag chips selectable by key (i.e. whether it
    /// consumes `←` `→` `Home` `End` `Enter`, #2611).
    pub chips: bool,
    /// Whether the selected chip has a "×" (i.e. whether it consumes `Delete`, #2611).
    pub chip_removable: bool,
    /// Whether the rows of the Details tab do not all fit (i.e. whether it consumes `↑` `↓`
    /// `PageUp` `PageDown`, #3382).
    pub rows_overflow: bool,
    /// The window, if it is shown in a floating separate window (#1443). `←` `→` are used for
    /// advancing, and `Esc` when there is nothing to cancel is used for "close". `None` in the
    /// right dock (pass through as before). The host does not know the container, so
    /// `KeyEventFilter` fills it in.
    pub floating_window: Option<HWND>,
}

/// Key handling while the preview pane has focus.
pub struct PreviewKeyHandler {
    /// The destination of commands (`WM_COMMAND`). Only the copy of the rectangle goes here (the
    /// rest are private messages to the host).
    main_hwnd: HWND,
}

impl PreviewKeyHandler {
    pub fn new(main_hwnd: HWND) -> Self {
        Self { main_hwnd }
    }

    /// When the body (the host itself or the EDIT of the body) has focus.
    ///
    /// It consumes only opening and closing the search, and hands the rest to the default
    /// handling of the EDIT — selection, copying, scrolling and `PageUp`/`Home` are all carried
    /// by the Win32 implementation.
    pub fn handle_body(
        &self,
        vkey: u16,
        ctrl_pressed: bool,
        host_hwnd: HWND,
        state: PreviewBodyState,
        provider: &dyn KeyboardStateProvider,
    ) -> bool {
        // The tag chips of the Details tab (#2611). The Details tab has no EDIT and the focus is on
        // the host itself, so `←` `→` `Home` `End` `Enter` `Delete` arrive here. **When there is no
        // chip (text or image shown, or no tag field) it does not consume** (#1379). `Delete` only
        // when the selected chip has a "×".
        if !ctrl_pressed && !super::shift_pressed(provider) && state.chips {
            let msg = match vkey {
                v if v == VK_LEFT.0 => Some((NFPV_CHIP_STEP, ChipStep::Prev.to_wparam())),
                v if v == VK_RIGHT.0 => Some((NFPV_CHIP_STEP, ChipStep::Next.to_wparam())),
                v if v == VK_HOME.0 => Some((NFPV_CHIP_STEP, ChipStep::First.to_wparam())),
                v if v == VK_END.0 => Some((NFPV_CHIP_STEP, ChipStep::Last.to_wparam())),
                v if v == VK_RETURN.0 => Some((NFPV_CHIP_ACTIVATE, 0)),
                v if v == VK_DELETE.0 && state.chip_removable => Some((NFPV_CHIP_REMOVE, 0)),
                _ => None,
            };
            if let Some((msg, wparam)) = msg {
                provider.send_message(host_hwnd, msg, WPARAM(wparam), LPARAM(0));
                return true;
            }
        }
        // The rows of the Details tab scroll (#3382). **When all of them fit it does not consume**
        // (#1379), and a combination with a modifier is a different chord (`Ctrl+PageUp` switches
        // the tab).
        if !ctrl_pressed && !super::shift_pressed(provider) && state.rows_overflow {
            let op = match vkey {
                v if v == VK_UP.0 => Some(InfoScroll::LineUp),
                v if v == VK_DOWN.0 => Some(InfoScroll::LineDown),
                v if v == VK_PRIOR.0 => Some(InfoScroll::PageUp),
                v if v == VK_NEXT.0 => Some(InfoScroll::PageDown),
                _ => None,
            };
            if let Some(op) = op {
                provider.send_message(
                    host_hwnd,
                    NFPV_INFO_SCROLL,
                    WPARAM(op.to_wparam()),
                    LPARAM(0),
                );
                return true;
            }
        }
        // In the floating separate window (#1443), `←` `→` advance to the previous / next file
        // (flip-through reading). The advance lands on the same `IDM_PREVIEW_NEXT` / `PREV` as the
        // commands (the rules for the toast at the edge and for boundary crossing are the same
        // too). **It does not steal while text is shown** — the caret movement of the EDIT of the
        // body needs them. In the Details tab where chips (above) can be selected, the chips take
        // them first. In the right dock it does not consume, as before (#1379).
        if state.floating_window.is_some()
            && !ctrl_pressed
            && !super::shift_pressed(provider)
            && !state.shows_text
        {
            let cmd = match vkey {
                v if v == VK_LEFT.0 => Some(menu::IDM_PREVIEW_PREV),
                v if v == VK_RIGHT.0 => Some(menu::IDM_PREVIEW_NEXT),
                _ => None,
            };
            if let Some(cmd) = cmd {
                provider.send_message(self.main_hwnd, WM_COMMAND, WPARAM(cmd), LPARAM(0));
                return true;
            }
        }
        // `/` opens the find bar. `Ctrl+/` is a different thing, so let it through.
        //
        // **When there is no body to search, it does not consume.** If it were swallowed while an
        // image or a PDF is shown, one more "key with no response" would appear, where nothing
        // happens and only the key disappears (the principle of #1379).
        if vkey == KEY_SLASH && !ctrl_pressed && state.shows_text {
            provider.send_message(host_hwnd, NFPV_OPEN_FIND, WPARAM(0), LPARAM(0));
            return true;
        }
        // `Esc` when the user clicked the body and came back with the bar still open. **When it
        // is not open, it does not consume** — so as not to give `Esc` another meaning in the
        // preview, and if it were swallowed although there is nothing to close, one more "key
        // that does nothing" would appear.
        if vkey == VK_ESCAPE.0 && state.find_open {
            provider.send_message(host_hwnd, NFPV_CLOSE_FIND, WPARAM(0), LPARAM(0));
            return true;
        }
        // `Esc` while the bar is closed (or absent) drops the rectangular selection (#2003). **If
        // the bar is open, that is closed first** (the branch above) — `Esc` has to be pressed
        // twice, but if one press cleared both, the user could no longer see "what was cleared".
        // If there is no rectangle, it does not consume (#1379).
        if vkey == VK_ESCAPE.0 && state.block_selected {
            provider.send_message(host_hwnd, NFPV_CLEAR_BLOCK, WPARAM(0), LPARAM(0));
            return true;
        }
        // In the separate window (#1443), `Esc` when there is nothing to cancel (the find bar,
        // the rectangle) closes the window. What does the closing is the same as `×` (`WM_CLOSE`
        // of the separate window → post "close" to the main window). In the right dock `Esc` is
        // not given another meaning (the comments of the 2 branches above). With a modifier
        // (`Shift+Esc` and so on) it is a different chord, so it does not close (handled the same
        // as `←` `→`).
        if vkey == VK_ESCAPE.0
            && !ctrl_pressed
            && !super::shift_pressed(provider)
            && let Some(window) = state.floating_window
        {
            provider.send_message(window, WM_CLOSE, WPARAM(0), LPARAM(0));
            return true;
        }
        // `Ctrl+A` selects the whole body.
        //
        // **A read-only (`ES_READONLY`) EDIT does not implement `Ctrl+A`** (measured. It works
        // when the same window is returned to writable with `EM_SETREADONLY(0)`, and it works in
        // the writable find input field too). Unlike `Ctrl+C` it cannot be left to the default
        // handling, so it is picked up here and turned into `EM_SETSEL`.
        //
        // The list's incremental search (`Shift`+letter) is **not consulted in this lane**, so
        // even if it is consumed here, not a single list key is lost.
        if vkey == KEY_A && ctrl_pressed && state.shows_text {
            provider.send_message(host_hwnd, NFPV_SELECT_ALL, WPARAM(0), LPARAM(0));
            return true;
        }
        // `Ctrl+C` is consumed **only when there is a rectangular selection** (#2003). The EDIT's
        // own (linear) selection is copied by the default handling as it is, so without a
        // rectangle this does nothing and passes through — the global tier has no `Ctrl+C`, so
        // what it passes through to is the default copy of the EDIT.
        //
        // **What is sent is not a private message to the host but the `IDM_PREVIEW_COPY_TEXT`
        // command.** It lands on the same `PreviewController::copy_text` as the right-click "Copy
        // Selection", and the toast for when nothing reached the clipboard is shown from one place
        // (the host has no `WindowState`, and writing it to the log would not reach the user).
        if vkey == KEY_C && ctrl_pressed && state.block_selected {
            provider.send_message(
                self.main_hwnd,
                WM_COMMAND,
                WPARAM(menu::IDM_PREVIEW_COPY_TEXT),
                LPARAM(0),
            );
            return true;
        }
        // `[` / `]` rotate the image 90 degrees left / right (#1488).
        if let Some(op) = Self::image_op_for_key(vkey, ctrl_pressed, state) {
            provider.send_message(host_hwnd, NFPV_IMAGE_OP, op.to_wparam(), LPARAM(0));
            return true;
        }
        false
    }

    /// `WM_SYSKEYDOWN` while the body has focus (combined with `Alt`, #2050).
    ///
    /// It consumes only **`Alt+Shift+{↑, ↓, ←, →, Home, End}`**. It sends the host
    /// [`NFPV_BLOCK_STEP`], which moves the diagonal of the rectangular selection (#2003) by one
    /// step (if there is no rectangle, the host side starts it with the caret as the anchor).
    /// Anything else is handed to the default handling with `false` — `Alt+←` / `Alt+→` are
    /// distinguished by the presence of `Shift`, and the combination with `Ctrl` is a different
    /// chord, so it is not swallowed.
    ///
    /// **When text is not shown, it does not consume** (the principle of #1379. Stealing them
    /// for an image or a PDF would add 6 keys with no response). It does not look at whether a
    /// rectangle exists — because the case where there is none is the "create" operation.
    pub fn handle_body_syskey(
        &self,
        vkey: u16,
        ctrl_pressed: bool,
        shift_pressed: bool,
        host_hwnd: HWND,
        state: PreviewBodyState,
        provider: &dyn KeyboardStateProvider,
    ) -> bool {
        if ctrl_pressed || !shift_pressed || !state.shows_text {
            return false;
        }
        let Some(step) = Self::block_step_for_key(vkey) else {
            return false;
        };
        provider.send_message(
            host_hwnd,
            NFPV_BLOCK_STEP,
            WPARAM(step.to_wparam()),
            LPARAM(0),
        );
        true
    }

    /// Maps the 6 keys of `Alt+Shift+` to one step of the rectangle (#2050).
    fn block_step_for_key(vkey: u16) -> Option<BlockStep> {
        match vkey {
            v if v == VK_UP.0 => Some(BlockStep::Up),
            v if v == VK_DOWN.0 => Some(BlockStep::Down),
            v if v == VK_LEFT.0 => Some(BlockStep::Left),
            v if v == VK_RIGHT.0 => Some(BlockStep::Right),
            v if v == VK_HOME.0 => Some(BlockStep::LineStart),
            v if v == VK_END.0 => Some(BlockStep::LineEnd),
            _ => None,
        }
    }

    /// Maps the keys while an image is shown to an operation (#1488).
    ///
    /// # Why `[` / `]`
    ///
    /// **These two cannot be written in `[keybindings]`.** The only symbols that
    /// `parse::key_to_vk` accepts as a chord are the 4 kinds `\` `:` `^` `/`, so using them here
    /// never collides with the binding table **permanently**, and not a single place for the
    /// user's bindings is lost. Plain-press letters are down to the last 4 (`F` / `H` / `J` /
    /// `W`), and judged by principle 1 of #1379 (no default key is handed out even if it is
    /// free), taking one from there for a preview-only operation is expensive.
    ///
    /// Not handing out keys for flipping and zooming is by the same principle. The permanent
    /// entry points are the right-click menu of the preview and the command palette, and whoever
    /// needs them can assign any key from `[keybindings]`.
    ///
    /// **When no image is shown, it does not consume** (#1379). If `[` were stolen while the body
    /// is shown, `[` could no longer be typed into a search word.
    fn image_op_for_key(vkey: u16, ctrl_pressed: bool, state: PreviewBodyState) -> Option<ImageOp> {
        if ctrl_pressed || !state.shows_image {
            return None;
        }
        match vkey {
            v if v == VK_OEM_4.0 => Some(ImageOp::RotateLeft),
            v if v == VK_OEM_6.0 => Some(ImageOp::RotateRight),
            _ => None,
        }
    }

    /// When the input field of the find bar has focus.
    ///
    /// The keystrokes of the word itself go to the EDIT (the host that receives `EN_CHANGE`
    /// matches again), and what is handled here is only cycling through the candidates and how
    /// to close.
    pub fn handle_find(
        &self,
        vkey: u16,
        shift_pressed: bool,
        host_hwnd: HWND,
        provider: &dyn KeyboardStateProvider,
    ) -> bool {
        let msg = match vkey {
            v if v == VK_RETURN.0 => {
                if shift_pressed {
                    NFPV_FIND_PREV
                } else {
                    NFPV_FIND_NEXT
                }
            }
            v if v == VK_ESCAPE.0 => NFPV_CLOSE_FIND,
            // `Tab` closes the bar and returns to the body. Handing it to the EDIT would do
            // nothing and a user who does not know `Esc` would be trapped in the input field, so
            // one more way out is provided (pressing `Tab` again returns to the normal cycle).
            v if v == VK_TAB.0 => NFPV_CLOSE_FIND,
            // Everything else is word input. Hand it to the default handling of the EDIT.
            _ => return false,
        };
        provider.send_message(host_hwnd, msg, WPARAM(0), LPARAM(0));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::keyboard::handlers::test_support::{
        RecordingProvider, Sent, test_hwnd,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_HOME, VK_NEXT};

    const HOST: usize = 1;
    const MAIN: usize = 2;

    fn host() -> HWND {
        test_hwnd(HOST)
    }

    fn main() -> HWND {
        test_hwnd(MAIN)
    }

    /// The result of one keystroke. Looks at the private message ID carried in `Sent::Other` as
    /// it is.
    fn body_in(vkey: u16, ctrl: bool, state: PreviewBodyState) -> (bool, Vec<Sent>) {
        let p = RecordingProvider::new();
        let consumed = PreviewKeyHandler::new(main()).handle_body(vkey, ctrl, host(), state, &p);
        (consumed, p.take_sent())
    }

    /// The default state: text is shown and the search is closed.
    fn body(vkey: u16, ctrl: bool, find_open: bool) -> (bool, Vec<Sent>) {
        body_in(
            vkey,
            ctrl,
            PreviewBodyState {
                shows_text: true,
                shows_image: false,
                find_open,
                block_selected: false,
                chips: false,
                chip_removable: false,
                rows_overflow: false,
                floating_window: None,
            },
        )
    }

    /// The state where an image is shown (#1488). There is no body, so neither search nor
    /// selection has a target.
    fn image(vkey: u16, ctrl: bool) -> (bool, Vec<Sent>) {
        body_in(
            vkey,
            ctrl,
            PreviewBodyState {
                shows_text: false,
                shows_image: true,
                find_open: false,
                block_selected: false,
                chips: false,
                chip_removable: false,
                rows_overflow: false,
                floating_window: None,
            },
        )
    }

    /// The state where text is shown and there is a rectangular selection (#2003). The search is
    /// closed.
    fn block(vkey: u16, ctrl: bool, find_open: bool) -> (bool, Vec<Sent>) {
        body_in(
            vkey,
            ctrl,
            PreviewBodyState {
                shows_text: true,
                shows_image: false,
                find_open,
                block_selected: true,
                chips: false,
                chip_removable: false,
                rows_overflow: false,
                floating_window: None,
            },
        )
    }

    /// The result of one `WM_SYSKEYDOWN` (combined with `Alt`) keystroke (#2050).
    fn syskey_in(vkey: u16, ctrl: bool, shift: bool, state: PreviewBodyState) -> (bool, Vec<Sent>) {
        let p = RecordingProvider::new();
        let consumed =
            PreviewKeyHandler::new(main()).handle_body_syskey(vkey, ctrl, shift, host(), state, &p);
        (consumed, p.take_sent())
    }

    fn text_state() -> PreviewBodyState {
        PreviewBodyState {
            shows_text: true,
            shows_image: false,
            find_open: false,
            block_selected: false,
            chips: false,
            chip_removable: false,
            rows_overflow: false,
            floating_window: None,
        }
    }

    fn find(vkey: u16, shift: bool) -> (bool, Vec<Sent>) {
        let p = RecordingProvider::new();
        let consumed = PreviewKeyHandler::new(main()).handle_find(vkey, shift, host(), &p);
        (consumed, p.take_sent())
    }

    #[test]
    fn slash_opens_the_find_bar() {
        assert_eq!(
            body(KEY_SLASH, false, false),
            (true, vec![Sent::Other(NFPV_OPEN_FIND, 0)])
        );
    }

    /// `Ctrl+/` is a different chord. If it were swallowed, it would become a "key that does
    /// nothing" when something is assigned there in the future.
    #[test]
    fn ctrl_slash_is_not_the_find_key() {
        assert_eq!(body(KEY_SLASH, true, false), (false, vec![]));
    }

    /// `/` while an image or a PDF is shown is **not consumed**. There is no body to search, so
    /// opening it would do nothing, and swallowing it would add one more key with no response.
    #[test]
    fn slash_is_left_alone_when_there_is_no_text_to_search() {
        assert_eq!(image(KEY_SLASH, false), (false, vec![]));
    }

    /// **Most keys of the body pass through.** Movement, scrolling and copying are carried by the
    /// default handling of the EDIT, so if they were consumed here they would all die.
    ///
    /// The point is that `Ctrl+C` is on this side — copying works with the default handling
    /// (measured), so it has no binding.
    #[test]
    fn everything_else_reaches_the_read_only_edit() {
        for (vkey, ctrl) in [
            (VK_DOWN.0, false),
            (VK_NEXT.0, false),
            (VK_HOME.0, false),
            (b'C' as u16, true),
        ] {
            assert_eq!(
                body(vkey, ctrl, false),
                (false, vec![]),
                "vkey={vkey:#x} ctrl={ctrl} is handed to the EDIT"
            );
        }
    }

    /// `Ctrl+A` is **handled by the code itself**.
    ///
    /// A read-only EDIT does not implement `Ctrl+A` (measured. It works when the same window is
    /// returned to writable), so passing it through would make it "documented as working but
    /// unresponsive". A change that returns this to passing through is caught by this test
    /// failing.
    #[test]
    fn ctrl_a_selects_all_because_the_read_only_edit_will_not() {
        assert_eq!(
            body(KEY_A, true, false),
            (true, vec![Sent::Other(NFPV_SELECT_ALL, 0)])
        );
    }

    /// When text is not shown, `Ctrl+A` is not consumed either (there is no body to select).
    #[test]
    fn ctrl_a_is_left_alone_without_text() {
        assert_eq!(image(KEY_A, true), (false, vec![]));
    }

    /// `[` / `]` rotate the image left / right (#1488).
    ///
    /// **It looks at the `WPARAM` too.** Left and right share the same message ID and differ only
    /// here, so if the value carried were mixed up, an implementation that "rotates left when
    /// right was meant" would be green on the message ID match alone.
    #[test]
    fn bracket_keys_rotate_while_an_image_is_shown() {
        assert_eq!(
            image(VK_OEM_4.0, false),
            (
                true,
                vec![Sent::Other(
                    NFPV_IMAGE_OP,
                    ImageOp::RotateLeft.to_wparam().0
                )]
            ),
            "`[` rotates left"
        );
        assert_eq!(
            image(VK_OEM_6.0, false),
            (
                true,
                vec![Sent::Other(
                    NFPV_IMAGE_OP,
                    ImageOp::RotateRight.to_wparam().0
                )]
            ),
            "`]` rotates right"
        );
        assert_ne!(
            ImageOp::RotateLeft.to_wparam(),
            ImageOp::RotateRight.to_wparam(),
            "if left and right have the same value, the two above are not told apart"
        );
    }

    /// **`[` `]` while the body is shown are not consumed.** Stealing them would make `[`
    /// impossible to type into a search word.
    #[test]
    fn bracket_keys_reach_the_text_body() {
        for vkey in [VK_OEM_4.0, VK_OEM_6.0] {
            assert_eq!(body(vkey, false, false), (false, vec![]), "vkey={vkey:#x}");
        }
    }

    /// `Ctrl+[` / `Ctrl+]` are different chords. If they were swallowed, they would die when
    /// something is assigned there in the future.
    #[test]
    fn ctrl_bracket_is_not_the_rotate_key() {
        for vkey in [VK_OEM_4.0, VK_OEM_6.0] {
            assert_eq!(image(vkey, true), (false, vec![]), "vkey={vkey:#x}");
        }
    }

    /// Even while an image is shown, other keys are not stolen (so as not to add keys with no
    /// response).
    #[test]
    fn other_keys_are_left_alone_while_an_image_is_shown() {
        for vkey in [VK_DOWN.0, VK_HOME.0, b'R' as u16, b'L' as u16] {
            assert_eq!(image(vkey, false), (false, vec![]), "vkey={vkey:#x}");
        }
    }

    /// `Alt+Shift+{↑,↓,←,→,Home,End}` are one step of the rectangle (#2050). **It looks at the
    /// `WPARAM` too** — the 6 share the same message ID and differ only here, so even if the
    /// mapping were wrong, it would be green on the ID match alone. It consumes even when there
    /// is no rectangle (the case where there is none is the "create" operation).
    #[test]
    fn alt_shift_arrows_step_the_block() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_END;
        for (vkey, step) in [
            (VK_UP.0, BlockStep::Up),
            (VK_DOWN.0, BlockStep::Down),
            (VK_LEFT.0, BlockStep::Left),
            (VK_RIGHT.0, BlockStep::Right),
            (VK_HOME.0, BlockStep::LineStart),
            (VK_END.0, BlockStep::LineEnd),
        ] {
            assert_eq!(
                syskey_in(vkey, false, true, text_state()),
                (true, vec![Sent::Other(NFPV_BLOCK_STEP, step.to_wparam())]),
                "vkey={vkey:#x}"
            );
        }
    }

    /// **Without `Shift`, with `Ctrl`, without a body, and keys other than the 6 are not
    /// consumed.** Stealing `Alt+←` (the chord of history navigation) would kill it when it is
    /// wanted to work in the preview too in the future, and stealing while an image is shown
    /// would add 6 keys with no response.
    #[test]
    fn syskeys_without_shift_or_without_text_are_left_alone() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_END;
        let image = PreviewBodyState {
            shows_text: false,
            shows_image: true,
            find_open: false,
            block_selected: false,
            chips: false,
            chip_removable: false,
            rows_overflow: false,
            floating_window: None,
        };
        for vkey in [
            VK_UP.0, VK_DOWN.0, VK_LEFT.0, VK_RIGHT.0, VK_HOME.0, VK_END.0,
        ] {
            assert_eq!(
                syskey_in(vkey, false, false, text_state()),
                (false, vec![]),
                "without Shift vkey={vkey:#x}"
            );
            assert_eq!(
                syskey_in(vkey, true, true, text_state()),
                (false, vec![]),
                "with Ctrl vkey={vkey:#x}"
            );
            assert_eq!(
                syskey_in(vkey, false, true, image),
                (false, vec![]),
                "while an image is shown vkey={vkey:#x}"
            );
        }
        for vkey in [VK_NEXT.0, KEY_C, KEY_A, VK_ESCAPE.0] {
            assert_eq!(
                syskey_in(vkey, false, true, text_state()),
                (false, vec![]),
                "keys other than the 6 vkey={vkey:#x}"
            );
        }
    }

    /// `Esc` is consumed **only while the bar is open**. If it were swallowed although there is
    /// nothing to close, `Esc` would die only while the preview has focus.
    #[test]
    fn escape_is_consumed_only_while_the_find_bar_is_open() {
        assert_eq!(body(VK_ESCAPE.0, false, false), (false, vec![]));
        assert_eq!(
            body(VK_ESCAPE.0, false, true),
            (true, vec![Sent::Other(NFPV_CLOSE_FIND, 0)])
        );
    }

    /// `Ctrl+C` is consumed only while there is a rectangular selection (#2003). If there is
    /// none, it passes through to the default copy of the EDIT.
    ///
    /// **The destination is not a private message to the host but `IDM_PREVIEW_COPY_TEXT` to the
    /// main window.** By landing on the same `copy_text` as the right-click, the toast for when
    /// nothing reached the clipboard appears with `Ctrl+C` too. A change that returns this to
    /// being addressed to the host is caught by this test failing.
    #[test]
    fn ctrl_c_copies_the_block_only_while_one_exists() {
        assert_eq!(
            block(KEY_C, true, false),
            (true, vec![Sent::Command(menu::IDM_PREVIEW_COPY_TEXT)])
        );
        assert_eq!(body(KEY_C, true, false), (false, vec![]));
    }

    /// `Esc` closes the bar first if it is open, and drops the rectangular selection after that
    /// (or if there was no bar to begin with). If there is neither, it passes through (#2003).
    #[test]
    fn escape_closes_the_find_bar_before_dropping_the_block() {
        assert_eq!(
            block(VK_ESCAPE.0, false, true),
            (true, vec![Sent::Other(NFPV_CLOSE_FIND, 0)])
        );
        assert_eq!(
            block(VK_ESCAPE.0, false, false),
            (true, vec![Sent::Other(NFPV_CLEAR_BLOCK, 0)])
        );
        assert_eq!(body(VK_ESCAPE.0, false, false), (false, vec![]));
    }

    /// Without a rectangle, `C` reaches the EDIT whether or not `Ctrl` is held (#2003).
    #[test]
    fn plain_c_and_ctrl_c_without_a_block_reach_the_edit() {
        assert_eq!(block(KEY_C, false, false), (false, vec![]));
        assert_eq!(image(KEY_C, true), (false, vec![]));
    }

    /// The state where chips can be selected in the Details tab (#2611).
    fn chips_state(chip_removable: bool) -> PreviewBodyState {
        PreviewBodyState {
            shows_text: false,
            shows_image: false,
            find_open: false,
            block_selected: false,
            chips: true,
            chip_removable,
            rows_overflow: false,
            floating_window: None,
        }
    }

    /// While there are chips, `←` `→` `Home` `End` `Enter` are consumed, and sent correctly
    /// **down to the `wparam`** (the 4 share the same message ID and differ only in the value).
    /// In displays without chips (text, image) they are not consumed, and the combination with
    /// `Ctrl` is not stolen either.
    #[test]
    fn chip_keys_are_consumed_only_while_chips_are_shown() {
        for (vkey, step) in [
            (VK_LEFT.0, ChipStep::Prev),
            (VK_RIGHT.0, ChipStep::Next),
            (VK_HOME.0, ChipStep::First),
            (VK_END.0, ChipStep::Last),
        ] {
            assert_eq!(
                body_in(vkey, false, chips_state(false)),
                (true, vec![Sent::Other(NFPV_CHIP_STEP, step.to_wparam())]),
                "vkey={vkey:#x}"
            );
            assert_eq!(
                body_in(vkey, true, chips_state(true)),
                (false, vec![]),
                "with Ctrl vkey={vkey:#x}"
            );
            assert_eq!(body(vkey, false, false), (false, vec![]), "text shown");
            assert_eq!(image(vkey, false), (false, vec![]), "image shown");
        }
        assert_eq!(
            body_in(VK_RETURN.0, false, chips_state(false)),
            (true, vec![Sent::Other(NFPV_CHIP_ACTIVATE, 0)])
        );
        assert_eq!(
            body_in(VK_RETURN.0, true, chips_state(true)),
            (false, vec![])
        );
        assert_eq!(body(VK_RETURN.0, false, false), (false, vec![]));
        assert_eq!(image(VK_RETURN.0, false), (false, vec![]));
    }

    /// `Delete` is consumed only when the selected chip has a "×". If it were swallowed on a chip
    /// without a "×", nothing would happen and only the key would disappear (#1379).
    #[test]
    fn delete_removes_only_a_removable_chip() {
        assert_eq!(
            body_in(VK_DELETE.0, false, chips_state(true)),
            (true, vec![Sent::Other(NFPV_CHIP_REMOVE, 0)])
        );
        assert_eq!(
            body_in(VK_DELETE.0, false, chips_state(false)),
            (false, vec![])
        );
        assert_eq!(
            body_in(VK_DELETE.0, true, chips_state(true)),
            (false, vec![])
        );
        assert_eq!(body(VK_DELETE.0, false, false), (false, vec![]));
    }

    /// The `Shift` combinations `Shift+←` `Shift+Enter` `Shift+Delete` are not stolen as chip
    /// operations.
    #[test]
    fn shift_chords_are_not_taken_by_the_chips() {
        for vkey in [VK_LEFT.0, VK_RETURN.0, VK_DELETE.0] {
            let p = RecordingProvider::new();
            p.press_shift();
            let consumed = PreviewKeyHandler::new(main()).handle_body(
                vkey,
                false,
                host(),
                chips_state(true),
                &p,
            );
            assert_eq!((consumed, p.take_sent()), (false, vec![]), "vkey={vkey:#x}");
        }
    }

    /// `↑` `↓` `PageUp` `PageDown` scroll only while the rows of the Details tab do not all fit
    /// (#3382). When they fit, and with a modifier, they are not consumed; the chip keys work the
    /// same in both states.
    #[test]
    fn scroll_keys_are_consumed_only_while_the_rows_overflow() {
        let overflowing = PreviewBodyState {
            rows_overflow: true,
            ..chips_state(true)
        };
        for (vkey, op) in [
            (VK_UP.0, InfoScroll::LineUp),
            (VK_DOWN.0, InfoScroll::LineDown),
            (VK_PRIOR.0, InfoScroll::PageUp),
            (VK_NEXT.0, InfoScroll::PageDown),
        ] {
            for state in [overflowing, floating(overflowing)] {
                assert_eq!(
                    body_in(vkey, false, state),
                    (true, vec![Sent::Other(NFPV_INFO_SCROLL, op.to_wparam())]),
                    "vkey={vkey:#x}"
                );
            }
            assert_eq!(InfoScroll::from_wparam(op.to_wparam()), Some(op));
            assert_eq!(body_in(vkey, false, chips_state(true)), (false, vec![]));
            assert_eq!(body_in(vkey, true, overflowing), (false, vec![]), "Ctrl");
            let p = RecordingProvider::new();
            p.press_shift();
            let consumed =
                PreviewKeyHandler::new(main()).handle_body(vkey, false, host(), overflowing, &p);
            assert_eq!((consumed, p.take_sent()), (false, vec![]), "Shift");
        }
        assert_eq!(
            body_in(VK_HOME.0, false, overflowing),
            (
                true,
                vec![Sent::Other(NFPV_CHIP_STEP, ChipStep::First.to_wparam())]
            )
        );
        assert_eq!(InfoScroll::from_wparam(usize::MAX), None);
    }

    #[test]
    fn enter_walks_the_matches_in_both_directions() {
        assert_eq!(
            find(VK_RETURN.0, false),
            (true, vec![Sent::Other(NFPV_FIND_NEXT, 0)])
        );
        assert_eq!(
            find(VK_RETURN.0, true),
            (true, vec![Sent::Other(NFPV_FIND_PREV, 0)])
        );
    }

    /// `Esc` and `Tab` both close the bar (`Tab` is the way out for a user who does not know
    /// `Esc`).
    #[test]
    fn escape_and_tab_both_leave_the_find_bar() {
        for vkey in [VK_ESCAPE.0, VK_TAB.0] {
            assert_eq!(
                find(vkey, false),
                (true, vec![Sent::Other(NFPV_CLOSE_FIND, 0)]),
                "vkey={vkey:#x}"
            );
        }
    }

    /// **The keystrokes of a word are handed to the input field.** Unless this passes through, a
    /// search word cannot be typed — `/` and letters are keys that mean something on the body
    /// side, so this is the crux of having separate lanes.
    #[test]
    fn typing_reaches_the_find_input() {
        for vkey in [KEY_SLASH, b'A' as u16, b'Z' as u16, VK_DOWN.0] {
            assert_eq!(find(vkey, false), (false, vec![]), "vkey={vkey:#x}");
        }
    }

    // ─── The floating separate window (#1443) ────────────────────────────────

    const WINDOW: usize = 3;

    fn floating(state: PreviewBodyState) -> PreviewBodyState {
        PreviewBodyState {
            floating_window: Some(test_hwnd(WINDOW)),
            ..state
        }
    }

    fn image_state() -> PreviewBodyState {
        PreviewBodyState {
            shows_image: true,
            shows_text: false,
            ..text_state()
        }
    }

    /// While an image is viewed in the separate window, `←` `→` advance to the previous / next
    /// file (the same id as the commands).
    #[test]
    fn arrows_advance_in_the_floating_image_view() {
        assert_eq!(
            body_in(VK_RIGHT.0, false, floating(image_state())),
            (true, vec![Sent::Command(menu::IDM_PREVIEW_NEXT)])
        );
        assert_eq!(
            body_in(VK_LEFT.0, false, floating(image_state())),
            (true, vec![Sent::Command(menu::IDM_PREVIEW_PREV)])
        );
    }

    /// In the right dock `←` `→` are not stolen (#1379). If this fails, the check for the
    /// separate window was dropped.
    #[test]
    fn arrows_are_left_alone_in_the_docked_image_view() {
        assert_eq!(body_in(VK_RIGHT.0, false, image_state()), (false, vec![]));
    }

    /// While text is shown they are needed for caret movement, so they are not stolen in the
    /// separate window either.
    #[test]
    fn arrows_in_a_floating_text_body_are_left_to_the_edit() {
        assert_eq!(
            body_in(VK_RIGHT.0, false, floating(text_state())),
            (false, vec![])
        );
    }

    /// With a modifier it is a different chord.
    #[test]
    fn ctrl_arrows_are_not_the_advance() {
        assert_eq!(
            body_in(VK_RIGHT.0, true, floating(image_state())),
            (false, vec![])
        );
    }

    /// When chips can be selected in the Details tab, the chips take the keys first (they do not
    /// turn into an advance).
    #[test]
    fn chips_take_the_arrows_before_the_advance() {
        assert_eq!(
            body_in(VK_RIGHT.0, false, floating(chips_state(false))),
            (
                true,
                vec![Sent::Other(NFPV_CHIP_STEP, ChipStep::Next.to_wparam())]
            )
        );
    }

    /// In the separate window, `Esc` with nothing to cancel closes the window (the same
    /// `WM_CLOSE` as `×`).
    #[test]
    fn esc_closes_the_floating_window_when_nothing_else_cancels() {
        assert_eq!(
            body_in(VK_ESCAPE.0, false, floating(image_state())),
            (true, vec![Sent::Other(WM_CLOSE, 0)])
        );
    }

    /// If the find bar is open, that is closed first (one press does not close both).
    #[test]
    fn esc_closes_the_find_bar_before_the_floating_window() {
        let state = floating(PreviewBodyState {
            find_open: true,
            ..text_state()
        });
        assert_eq!(
            body_in(VK_ESCAPE.0, false, state),
            (true, vec![Sent::Other(NFPV_CLOSE_FIND, 0)])
        );
    }

    /// `Esc` in the right dock is not consumed, as before.
    #[test]
    fn esc_is_not_consumed_by_the_docked_pane() {
        assert_eq!(body_in(VK_ESCAPE.0, false, image_state()), (false, vec![]));
    }
}
