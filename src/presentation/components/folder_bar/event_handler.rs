//! The mouse, keyboard and drag handling of the persistent bookmark folder bar (#1431).
//!
//! Every action is handed to the parent by **posting** (`post_app_message`). Navigation and
//! popups rewrite the parent's `WindowState`, and a popup runs a modal loop, so they must not be
//! run inside the `&mut FolderBarState` that `wnd_proc` holds (the same reason as the breadcrumb
//! flyout, #825 / #1714). The destination is passed as a pair of the bookmark index and the
//! generation in which that index was counted ([`FolderBarState::generation`]). If the list
//! changed between the post and the handling, the parent discards the message because the
//! generations disagree.

use super::state::{FolderBarState, HitZone};
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, InvalidateRect};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_LEFT,
    VK_RETURN, VK_RIGHT, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DLGC_WANTARROWS, DLGC_WANTCHARS, DefWindowProcW, GetParent, MSG, PM_REMOVE, PeekMessageW,
    WM_CHAR,
};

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

/// The item that `pt` is on. Vertically it looks at the whole band, not the rectangle (so a
/// click in the top or bottom margin is not dropped). `None` outside the band (a position
/// released outside while captured).
pub(crate) fn hit_test(state: &FolderBarState, pt: POINT) -> Option<HitZone> {
    if pt.y < 0 || pt.y >= state.client_height {
        return None;
    }
    let in_columns = |r: &RECT| pt.x >= r.left && pt.x < r.right;
    if let Some(l) = state.layouts.iter().find(|l| in_columns(&l.rect)) {
        return Some(HitZone::Button(l.index));
    }
    state
        .chevron_rect
        .filter(in_columns)
        .map(|_| HitZone::Chevron)
}

fn parent_of(window: HWND) -> Option<HWND> {
    unsafe { GetParent(window) }.ok()
}

/// What is sent to the parent when an item is "opened". It is made only when the press and the
/// release were on the same item.
///
/// A button navigates (a new tab if `new_tab`), and the "»" shows a popup of the list that did
/// not fit.
pub(crate) fn activate(state: &FolderBarState, window: HWND, zone: HitZone, new_tab: bool) {
    let (Some(parent), Some(generation)) = (parent_of(window), state.generation) else {
        return;
    };
    match zone {
        HitZone::Button(index) => {
            post_app_message(
                parent,
                AppMessage::FolderBarActivated {
                    index,
                    generation,
                    new_tab,
                },
            );
        }
        HitZone::Chevron => {
            let Some(rect) = state.chevron_rect else {
                return;
            };
            // Open from the bottom-left of the "»" (directly below the band).
            let mut anchor = POINT {
                x: rect.left,
                y: rect.bottom,
            };
            unsafe {
                let _ = ClientToScreen(window, &mut anchor);
            }
            post_app_message(
                parent,
                AppMessage::FolderBarOverflowRequested {
                    generation,
                    x: anchor.x,
                    y: anchor.y,
                },
            );
        }
    }
}

/// Asks the parent for the context menu of button `index`. `anchor` is in screen coordinates.
fn request_context_menu(state: &FolderBarState, window: HWND, index: usize, anchor: POINT) {
    let (Some(parent), Some(generation)) = (parent_of(window), state.generation) else {
        return;
    };
    post_app_message(
        parent,
        AppMessage::FolderBarContextMenuRequested {
            index,
            generation,
            x: anchor.x,
            y: anchor.y,
        },
    );
}

pub(crate) unsafe fn handle_mouse_move(
    state: &mut FolderBarState,
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let hovered = hit_test(state, lparam_to_point(lparam));
        state
            .hover
            .set_target(window, hovered, state.colors.bar.high_contrast);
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

pub(crate) fn handle_mouse_leave(state: &mut FolderBarState, window: HWND) -> LRESULT {
    state
        .hover
        .set_target(window, None, state.colors.bar.high_contrast);
    state.tracking_mouse = false;
    LRESULT(0)
}

pub(crate) unsafe fn handle_lbutton_down(
    state: &mut FolderBarState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let zone = hit_test(state, lparam_to_point(lparam));
        // Take focus wherever on the band it is pressed (the same as the command bar; the entry
        // point to keyboard operation).
        let _ = SetFocus(Some(window));
        if zone.is_some() {
            state.focused = zone;
        }
        state.pressed = zone;
        SetCapture(window);
        invalidate(window);
        LRESULT(0)
    }
}

pub(crate) unsafe fn handle_lbutton_up(
    state: &mut FolderBarState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let _ = ReleaseCapture();
        let released = hit_test(state, lparam_to_point(lparam));
        let pressed = state.pressed.take();
        invalidate(window);
        if let Some(zone) = same_zone(pressed, released) {
            activate(state, window, zone, false);
        }
        LRESULT(0)
    }
}

/// The middle button opens in a new tab (the same as browser bookmarks). Nothing happens on the
/// "»".
pub(crate) unsafe fn handle_mbutton_down(
    state: &mut FolderBarState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        state.middle_pressed = hit_test(state, lparam_to_point(lparam));
        SetCapture(window);
        invalidate(window);
        LRESULT(0)
    }
}

pub(crate) unsafe fn handle_mbutton_up(
    state: &mut FolderBarState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let _ = ReleaseCapture();
        let released = hit_test(state, lparam_to_point(lparam));
        let pressed = state.middle_pressed.take();
        invalidate(window);
        if let Some(zone @ HitZone::Button(_)) = same_zone(pressed, released) {
            activate(state, window, zone, true);
        }
        LRESULT(0)
    }
}

/// The press of the right button is recorded separately from the left (the same reason as #1714;
/// mixing them makes the action of a button that was not pressed run).
pub(crate) unsafe fn handle_rbutton_down(
    state: &mut FolderBarState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        state.right_pressed = hit_test(state, lparam_to_point(lparam));
        SetCapture(window);
        LRESULT(0)
    }
}

pub(crate) unsafe fn handle_rbutton_up(
    state: &mut FolderBarState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let _ = ReleaseCapture();
        let point = lparam_to_point(lparam);
        let released = hit_test(state, point);
        let pressed = state.right_pressed.take();
        if let Some(index) = context_menu_target(pressed, released) {
            let mut anchor = point;
            let _ = ClientToScreen(window, &mut anchor);
            request_context_menu(state, window, index, anchor);
        }
        LRESULT(0)
    }
}

/// If the press and the release are on the same item, that item (a mismatch is treated as a
/// misclick).
fn same_zone(pressed: Option<HitZone>, released: Option<HitZone>) -> Option<HitZone> {
    match (pressed, released) {
        (Some(p), Some(r)) if p == r => Some(p),
        _ => None,
    }
}

/// The target for which a right-click shows the context menu. Only when pressed and released on
/// a button (the "»" has no target folder).
fn context_menu_target(pressed: Option<HitZone>, released: Option<HitZone>) -> Option<usize> {
    match same_zone(pressed, released) {
        Some(HitZone::Button(index)) => Some(index),
        _ => None,
    }
}

pub(crate) fn handle_getdlgcode() -> LRESULT {
    LRESULT((DLGC_WANTARROWS | DLGC_WANTCHARS) as isize)
}

/// ←→ moves the focus (stops at the ends), Space / Enter opens.
///
/// The context-menu keys (`Shift+F10` / the Application key) are not picked up here. `F10`
/// arrives as `WM_SYSKEYDOWN`, so it never reaches the `WM_KEYDOWN` branch (PR#2748 review P2).
/// `DefWindowProc` turns both keys into a keyboard-originated `WM_CONTEXTMENU` and sends it, so
/// they are received in that one place ([`handle_context_menu`]) — picking them up here too
/// would open the menu twice with the Application key.
pub(crate) unsafe fn handle_key_down(
    state: &mut FolderBarState,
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
            if let Some(zone) = state.focused {
                unsafe { discard_pending_char(window) };
                activate(state, window, zone, false);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

/// `WM_CONTEXTMENU`. **Only when it is keyboard-originated (`Shift+F10` / the Application key;
/// `lparam` is `(-1, -1)`)**, it opens the menu of the focused button from the bottom-left of
/// that button.
///
/// A mouse right-click is handled by `WM_RBUTTONUP` with a check that the press and the release
/// match, and is not passed to `DefWindowProc`, so a mouse-originated `WM_CONTEXTMENU` does not
/// come here (and even if it did, it would not open — opening would show the menu twice for one
/// right-click).
pub(crate) fn handle_context_menu(state: &FolderBarState, window: HWND, lparam: LPARAM) -> LRESULT {
    if let Some(index) = keyboard_menu_target(state.focused, lparam)
        && let Some(layout) = state.layout_of(index)
    {
        let mut anchor = POINT {
            x: layout.rect.left,
            y: layout.rect.bottom,
        };
        unsafe {
            let _ = ClientToScreen(window, &mut anchor);
        }
        request_context_menu(state, window, index, anchor);
    }
    LRESULT(0)
}

/// The button (the bookmark index) that a keyboard-originated `WM_CONTEXTMENU` targets. `None` if
/// it is not keyboard-originated or the focus is not on a button (the "»" or unfocused).
fn keyboard_menu_target(focused: Option<HitZone>, lparam: LPARAM) -> Option<usize> {
    // `GET_X_LPARAM` / `GET_Y_LPARAM` both -1 = keyboard-originated (the WM_CONTEXTMENU
    // convention).
    let from_keyboard = lparam.0 as u32 == u32::MAX;
    match focused {
        Some(HitZone::Button(index)) if from_keyboard => Some(index),
        _ => None,
    }
}

/// Before executing with Space / Enter, discards the paired `WM_CHAR` (the same as the command
/// bar; prevents the popup that was opened from sounding the mnemonic-mismatch beep).
unsafe fn discard_pending_char(window: HWND) {
    let mut msg = MSG::default();
    unsafe {
        let _ = PeekMessageW(&mut msg, Some(window), WM_CHAR, WM_CHAR, PM_REMOVE);
    }
}

fn move_focus(state: &mut FolderBarState, window: HWND, step: i32) {
    if let Some(next) = next_focus(state, step) {
        state.focused = Some(next);
        invalidate(window);
    }
}

/// The next item in the `step` direction. Stops at the ends (does not wrap). When unfocused,
/// starts from the end in the direction of travel.
pub(crate) fn next_focus(state: &FolderBarState, step: i32) -> Option<HitZone> {
    let order = state.focus_order();
    if order.is_empty() {
        return None;
    }
    let current = state
        .focused
        .and_then(|z| order.iter().position(|&o| o == z));
    let next = match current {
        Some(i) => i as i32 + step,
        None if step > 0 => 0,
        None => order.len() as i32 - 1,
    };
    (0..order.len() as i32)
        .contains(&next)
        .then(|| order[next as usize])
}

pub(crate) fn handle_set_focus(state: &mut FolderBarState, window: HWND) -> LRESULT {
    if state.focused.is_none() {
        move_focus(state, window, 1);
    }
    invalidate(window);
    LRESULT(0)
}

pub(crate) fn handle_kill_focus(state: &mut FolderBarState, window: HWND) -> LRESULT {
    // Remove the focus frame (the same as the command bar; start from the front when it comes
    // back).
    state.focused = None;
    invalidate(window);
    LRESULT(0)
}

/// A file drag is at the point `lparam` (`NFFB_DRAG_OVER`). Highlights the button being pointed
/// at and returns "the bookmark index + 1" (0 = pointing at nothing). The "»" is not a drop
/// target.
pub(crate) fn handle_drag_over(
    state: &mut FolderBarState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    let target = match hit_test(state, lparam_to_point(lparam)) {
        Some(HitZone::Button(index)) => Some(index),
        _ => None,
    };
    if state.drag_hover != target {
        state.drag_hover = target;
        invalidate(window);
    }
    LRESULT(target.map_or(0, |i| i as isize + 1))
}

pub(crate) fn handle_drag_leave(state: &mut FolderBarState, window: HWND) -> LRESULT {
    if state.drag_hover.take().is_some() {
        invalidate(window);
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_needs_press_and_release_on_the_same_item() {
        let b = |i| Some(HitZone::Button(i));
        assert_eq!(same_zone(b(1), b(1)), b(1));
        assert_eq!(same_zone(b(0), b(1)), None);
        assert_eq!(same_zone(None, b(1)), None);
        assert_eq!(same_zone(b(1), None), None);
    }

    /// Only a keyboard-originated `WM_CONTEXTMENU` (`lparam` is -1) targets the focused button
    /// (PR#2748 review P2: `Shift+F10` arrives as `WM_SYSKEYDOWN`, so it cannot be picked up in
    /// `WM_KEYDOWN`). It does not open for a mouse-originated one, the "»" or when unfocused.
    #[test]
    fn keyboard_context_menu_targets_the_focused_button() {
        let keyboard = LPARAM(-1);
        let mouse = LPARAM(((40isize) << 16) | 120);
        assert_eq!(
            keyboard_menu_target(Some(HitZone::Button(3)), keyboard),
            Some(3)
        );
        assert_eq!(
            keyboard_menu_target(Some(HitZone::Button(3)), mouse),
            None,
            "a mouse-originated one is handled by the WM_RBUTTONUP side (does not open twice)"
        );
        assert_eq!(keyboard_menu_target(Some(HitZone::Chevron), keyboard), None);
        assert_eq!(keyboard_menu_target(None, keyboard), None);
    }

    #[test]
    fn the_context_menu_targets_only_buttons() {
        assert_eq!(
            context_menu_target(Some(HitZone::Button(2)), Some(HitZone::Button(2))),
            Some(2)
        );
        assert_eq!(
            context_menu_target(Some(HitZone::Chevron), Some(HitZone::Chevron)),
            None
        );
    }
}
