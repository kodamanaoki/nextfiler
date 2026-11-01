//! Mouse and keyboard handling of the command bar (#677).
//!
//! A click only sends `WM_COMMAND(IDM_*)` to the parent and joins the same dispatch as the menu
//! and the command palette (the command bar has no execution route of its own).

use super::state::CommandBarState;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{InvalidateRect, PtInRect};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_LEFT,
    VK_RETURN, VK_RIGHT, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DLGC_WANTARROWS, DLGC_WANTCHARS, DefWindowProcW, GetParent, MSG, PM_REMOVE, PeekMessageW,
    SendMessageW, WM_CHAR, WM_COMMAND,
};

/// The index of the **enabled** button at client coordinates `pt`.
fn hit_test(state: &CommandBarState, pt: POINT) -> Option<usize> {
    state
        .layouts
        .iter()
        .position(|l| unsafe { PtInRect(&l.rect, pt).as_bool() })
        .filter(|&i| state.enabled_at(i))
}

fn lparam_to_point(lparam: LPARAM) -> POINT {
    POINT {
        x: (lparam.0 & 0xFFFF) as i16 as i32,
        y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    }
}

fn invalidate(window: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(window), None, false);
    }
}

/// The WM_MOUSEMOVE handler. Updates hover and repaints only when it changed.
pub(crate) unsafe fn handle_mouse_move(
    state: &mut CommandBarState,
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let hovered = hit_test(state, lparam_to_point(lparam));
        // The fade (#682) takes care of the repaint and the timer too.
        state
            .hover
            .set_target(window, hovered, state.colors.high_contrast);

        if !state.tracking_mouse {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: window,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut tme);
            state.tracking_mouse = true;
        }

        DefWindowProcW(window, message, wparam, lparam)
    }
}

/// The WM_MOUSELEAVE handler. Clears hover.
pub(crate) unsafe fn handle_mouse_leave(state: &mut CommandBarState, window: HWND) -> LRESULT {
    state
        .hover
        .set_target(window, None, state.colors.high_contrast);
    state.tracking_mouse = false;
    LRESULT(0)
}

/// The frame-by-frame advance (`WM_TIMER`) of the fade (#682).
pub(crate) fn handle_hover_fade_tick(state: &mut CommandBarState, window: HWND) -> LRESULT {
    state.hover.tick(window);
    LRESULT(0)
}

/// The WM_LBUTTONDOWN handler. Records the pressed button and takes capture.
pub(crate) unsafe fn handle_lbutton_down(
    state: &mut CommandBarState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let pressed = hit_test(state, lparam_to_point(lparam));
        // Take focus wherever on the bar it is pressed. If focus were taken only on a button, the
        // only way into keyboard operation (←→ / Space) would be "first run one command" (this bar
        // is not in the Tab cycle yet).
        let _ = SetFocus(Some(window));
        if pressed.is_some() {
            state.focused = pressed;
        }
        state.pressed = pressed;
        SetCapture(window);
        invalidate(window);
        LRESULT(0)
    }
}

/// The WM_LBUTTONUP handler. Runs the command only when released over the button that was pressed.
pub(crate) unsafe fn handle_lbutton_up(
    state: &mut CommandBarState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let _ = ReleaseCapture();
        let released = hit_test(state, lparam_to_point(lparam));
        let pressed = state.pressed.take();
        invalidate(window);

        if let (Some(p), Some(r)) = (pressed, released)
            && p == r
        {
            activate(state, window, p);
        }
        LRESULT(0)
    }
}

/// What happens when a button is pressed.
///
/// The decision of "what to do" ([`activation_for`]) and its execution ([`perform`]) are separated
/// because the execution in both cases **sends synchronously to the parent**, and the parent
/// reads this bar back during it (recomputing availability, building the menu), so the borrow of
/// the state is released before sending. Execution from assistive technology
/// ([`accessible`](super::accessible)) uses this split.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(crate) enum Activation {
    /// Sends `WM_COMMAND(id)` to the parent.
    Command(usize),
    /// Asks the parent to show the overflow menu (the values are screen coordinates).
    Overflow { x: i32, y: i32 },
}

/// The action when the button at `index` (an index into `layouts`) is pressed. `None` for a
/// button that cannot be pressed.
pub(crate) unsafe fn activation_for(
    state: &CommandBarState,
    window: HWND,
    index: usize,
) -> Option<Activation> {
    if index == state.overflow_index() {
        // Show the menu right below the "…". Building the menu is the responsibility of the parent,
        // which holds `WindowState` (i18n and command availability), so here the request goes to
        // the parent with the screen coordinates attached.
        let layout = state.layouts.get(state.overflow_index())?;
        let mut pt = POINT {
            x: layout.rect.left,
            y: layout.rect.bottom,
        };
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::ClientToScreen(window, &mut pt);
        }
        return Some(Activation::Overflow { x: pt.x, y: pt.y });
    }
    let button = state.button_at(index)?;
    button.enabled.then_some(Activation::Command(button.id))
}

/// Executes the action [`activation_for`] decided. Call it from a place that does not hold a
/// borrow of the state.
pub(crate) unsafe fn perform(window: HWND, activation: Activation) {
    unsafe {
        let Ok(parent) = GetParent(window) else {
            return;
        };
        match activation {
            // Make it the same form as a menu selection (`code` = 0).
            Activation::Command(id) => {
                SendMessageW(
                    parent,
                    WM_COMMAND,
                    Some(WPARAM(id & 0xFFFF)),
                    Some(LPARAM(0)),
                );
            }
            Activation::Overflow { x, y } => {
                crate::presentation::windows::main_window::app_message::send_app_message(
                    parent,
                    crate::presentation::windows::main_window::app_message::AppMessage::ShowCommandOverflow {
                        x,
                        y,
                    },
                );
            }
        }
    }
}

/// Runs the command of the button at `index`. For the "…" it asks the parent to show the overflow
/// menu.
pub(crate) unsafe fn activate(state: &CommandBarState, window: HWND, index: usize) {
    if let Some(activation) = unsafe { activation_for(state, window, index) } {
        unsafe { perform(window, activation) };
    }
}

/// The WM_GETDLGCODE handler. Declares that ←→ and Space/Enter are handled by this control itself.
pub(crate) fn handle_getdlgcode() -> LRESULT {
    LRESULT((DLGC_WANTARROWS | DLGC_WANTCHARS) as isize)
}

/// The WM_KEYDOWN handler. Moves focus with ←→ and runs with Space / Enter.
///
/// The destination walks **enabled buttons only** (if focus stopped on a disabled button, it
/// would be a dead end where pressing does nothing).
pub(crate) unsafe fn handle_key_down(
    state: &mut CommandBarState,
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let vkey = wparam.0 as u16;
    match vkey {
        v if v == VK_LEFT.0 => {
            move_focus(state, window, -1);
            LRESULT(0)
        }
        v if v == VK_RIGHT.0 => {
            move_focus(state, window, 1);
            LRESULT(0)
        }
        v if v == VK_SPACE.0 || v == VK_RETURN.0 => {
            if let Some(focused) = state.focused {
                unsafe {
                    discard_pending_char(window);
                    activate(state, window, focused);
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

/// Discards the `WM_CHAR` queued before running via Space / Enter.
///
/// The message loop's `TranslateMessage` generates a `WM_CHAR` from `WM_KEYDOWN(VK_SPACE /
/// VK_RETURN)` and queues it. This code, while handling that `WM_KEYDOWN`, enters a menu
/// (`TrackPopupMenu`) or a dialog, i.e. a **nested modal loop**, so the leftover `WM_CHAR` flows
/// into it. The execution is already decided by the key press, so the paired character is spent
/// and may be discarded.
///
/// Symptoms confirmed on a real machine (both disappear with this one line):
/// - Opening the "…" with Space / Enter makes the menu treat the `WM_CHAR` as a mnemonic mismatch
///   and sound a warning beep (the popup itself does appear)
/// - Running Copy and the like with Space puts a space into the input field of the dialog that
///   opened
unsafe fn discard_pending_char(window: HWND) {
    let mut msg = MSG::default();
    unsafe {
        let _ = PeekMessageW(&mut msg, Some(window), WM_CHAR, WM_CHAR, PM_REMOVE);
    }
}

/// Moves focus to the next enabled button in direction `step`, and repaints if it changed.
fn move_focus(state: &mut CommandBarState, window: HWND, step: i32) {
    if let Some(next) = next_focus(state, step) {
        state.focused = Some(next);
        invalidate(window);
    }
}

/// The next enabled button in direction `step`. Stops at the ends (does not wrap). `None` if there
/// is nowhere to go.
///
/// Walks **enabled buttons only** (if focus stopped on a disabled button, it would be a dead end
/// where pressing does nothing). When nothing has focus, it starts walking from outside the end
/// in the direction of travel.
fn next_focus(state: &CommandBarState, step: i32) -> Option<usize> {
    let count = state.layouts.len() as i32;
    if count == 0 {
        return None;
    }
    let current = match state.focused {
        Some(i) => i as i32,
        None => {
            if step > 0 {
                -1
            } else {
                count
            }
        }
    };

    let mut next = current + step;
    while next >= 0 && next < count {
        if state.enabled_at(next as usize) {
            return Some(next as usize);
        }
        next += step;
    }
    None
}

/// The WM_SETFOCUS handler. When nothing has focus, starts from the first enabled button.
pub(crate) unsafe fn handle_set_focus(state: &mut CommandBarState, window: HWND) -> LRESULT {
    if state.focused.is_none() {
        move_focus(state, window, 1);
    }
    invalidate(window);
    LRESULT(0)
}

/// The WM_KILLFOCUS handler. Clears the focus frame.
pub(crate) unsafe fn handle_kill_focus(state: &mut CommandBarState, window: HWND) -> LRESULT {
    state.focused = None;
    invalidate(window);
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::components::toolbar::HOVER_FADE_TIMER_ID;
    use crate::presentation::components::toolbar::state::{ButtonItem, ButtonLayout};
    use crate::presentation::motion::WindowHoverFade;
    use crate::presentation::theme::CommandBarColors;
    use windows::Win32::Foundation::RECT;

    /// Builds a state with primary buttons in the order of `enabled` plus an always-enabled "…".
    /// The layout places them 10px wide each with no gaps (`next_focus` does not look at the
    /// rectangles, so the values are arbitrary).
    fn state_with(enabled: &[bool]) -> CommandBarState {
        let layouts = (0..enabled.len() + 1)
            .map(|i| {
                let rect = RECT {
                    left: i as i32 * 10,
                    top: 0,
                    right: i as i32 * 10 + 10,
                    bottom: 10,
                };
                ButtonLayout {
                    rect,
                    icon_rect: rect,
                }
            })
            .collect();
        CommandBarState {
            group_breaks: Vec::new(),
            buttons: enabled
                .iter()
                .map(|&e| ButtonItem {
                    id: 1,
                    enabled: e,
                    icon: None,
                    icon_disabled: None,
                })
                .collect(),
            overflow: ButtonItem {
                id: 0,
                enabled: true,
                icon: None,
                icon_disabled: None,
            },
            layouts,
            primary_shown: enabled.len(),
            separators: Vec::new(),
            hover: WindowHoverFade::new(HOVER_FADE_TIMER_ID),
            pressed: None,
            focused: None,
            tracking_mouse: false,
            context: Default::default(),
            colors: CommandBarColors::default(),
            dpi: 96,
            mica_active: false,
            last_a11y: Default::default(),
        }
    }

    #[test]
    fn unfocused_right_starts_at_the_first_enabled_button() {
        let s = state_with(&[true, true]);
        assert_eq!(next_focus(&s, 1), Some(0));
    }

    /// All that a press does is send the `IDM_*` of the button pressed. If this drifts, execution
    /// from assistive technology (#1222) or the keyboard would run a different command.
    #[test]
    fn activation_carries_the_command_of_the_pressed_button() {
        let mut s = state_with(&[true, true]);
        s.buttons[0].id = 42;
        s.buttons[1].id = 43;
        let window = HWND(std::ptr::null_mut());
        assert_eq!(
            unsafe { activation_for(&s, window, 0) },
            Some(Activation::Command(42))
        );
        assert_eq!(
            unsafe { activation_for(&s, window, 1) },
            Some(Activation::Command(43))
        );
    }

    #[test]
    fn disabled_buttons_do_not_activate() {
        // A grayed-out button is not run, whichever entry point it comes from.
        let s = state_with(&[false, true]);
        assert_eq!(
            unsafe { activation_for(&s, HWND(std::ptr::null_mut()), 0) },
            None
        );
    }

    #[test]
    fn the_overflow_slot_opens_the_menu_instead_of_sending_a_command() {
        // The "…" layout comes right after the primary buttons. Looking it up by `buttons.len()`
        // here would run a command shifted by one when buttons have dropped for lack of width.
        let s = state_with(&[true, true]);
        let overflow = s.overflow_index();
        assert!(matches!(
            unsafe { activation_for(&s, HWND(std::ptr::null_mut()), overflow) },
            Some(Activation::Overflow { .. })
        ));
    }

    #[test]
    fn slots_without_a_button_activate_nothing() {
        // An index not in the layout (pointing at a button dropped for width) does nothing.
        let s = state_with(&[true, true]);
        assert_eq!(
            unsafe { activation_for(&s, HWND(std::ptr::null_mut()), 99) },
            None
        );
    }

    #[test]
    fn unfocused_left_starts_at_the_last_slot() {
        let s = state_with(&[true, true]);
        // The last is the always-enabled "…".
        assert_eq!(next_focus(&s, -1), Some(2));
    }

    #[test]
    fn walk_skips_disabled_buttons() {
        // 1 and 2 are disabled → moving right from 0 jumps to 3 (the "…").
        let mut s = state_with(&[true, false, false]);
        s.focused = Some(0);
        assert_eq!(next_focus(&s, 1), Some(3));
    }

    #[test]
    fn walk_stops_at_the_ends_without_wrapping() {
        let mut s = state_with(&[true, true]);
        s.focused = Some(2); // the "…" = the last
        assert_eq!(next_focus(&s, 1), None, "must not wrap around to the front");

        s.focused = Some(0);
        assert_eq!(next_focus(&s, -1), None, "must not wrap around to the back");
    }

    #[test]
    fn all_primaries_disabled_still_reaches_the_overflow() {
        // Even with no selection (the "all gray" state confirmed on a real machine), the "…" can
        // be reached.
        let s = state_with(&[false, false, false, false]);
        assert_eq!(next_focus(&s, 1), Some(4));
    }

    #[test]
    fn no_layout_means_nowhere_to_go() {
        let mut s = state_with(&[true]);
        s.layouts.clear();
        assert_eq!(next_focus(&s, 1), None);
        assert_eq!(next_focus(&s, -1), None);
    }
}
