//! The input handling and scrolling of the home view (#681).
//!
//! A card is **opened with a single click** (the acceptance criterion of Issue #681, "can be
//! opened with one click"). This deliberately differs from the double-click launch of the
//! list — a card on the home is not a file item but a "destination button", and not something
//! to select and then act on.
//!
//! A card is activated only when the press and the release happen **on the same card** (the
//! usual button etiquette: a mistaken press can be canceled by sliding off the card).

use super::state::HomeViewState;
use crate::presentation::wheel::{
    FIXED_NOTCH_LINES, scaled_notch_distance, wheel_lines, wheel_pixels,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::UI::Controls::SetScrollInfo;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_DOWN, VK_END, VK_HOME, VK_LEFT,
    VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SPACE, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DLGC_WANTARROWS, DLGC_WANTCHARS, GetClientRect, SB_BOTTOM, SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN,
    SB_PAGEUP, SB_THUMBPOSITION, SB_THUMBTRACK, SB_TOP, SB_VERT, SCROLLINFO, SIF_PAGE, SIF_POS,
    SIF_RANGE,
};

/// The scroll amount per line of the wheel (logical px at the 96 DPI baseline). A notch scrolls the
/// lines set in Windows, up to a page, so it does not move by a whole card (that overshoots).
const WHEEL_LINE: i32 = 20;
/// The movement per step of the arrow keys and the scrollbar (logical px).
const LINE_STEP: i32 = 40;

/// Requests a redraw.
pub(crate) fn invalidate(window: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(window), None, false);
    }
}

/// Matches the range, page and position of the vertical scrollbar to the current state.
///
/// When the contents fit entirely, the range is set to 0 and the thumb is removed.
/// `SetScrollInfo` is called every time because both a resize and a model swap change the total
/// height and the page height at the same time.
pub(crate) fn update_scrollbar(window: HWND, state: &HomeViewState) {
    let content_height = state.layout.borrow().content_height;
    let page = state.client_height.get().max(0);
    let info = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
        nMin: 0,
        nMax: (content_height - 1).max(0),
        nPage: page as u32,
        nPos: state.scroll_offset.get(),
        ..Default::default()
    };
    unsafe {
        SetScrollInfo(window, SB_VERT, &info, true);
    }
}

/// Sets the scroll amount, and if it moved, redraws and synchronizes the scrollbar.
fn scroll_to(window: HWND, state: &HomeViewState, offset: i32) {
    if state.set_scroll(offset) {
        update_scrollbar(window, state);
        invalidate(window);
    }
}

/// Logical px to actual px.
fn scaled(state: &HomeViewState, value: i32) -> i32 {
    value * state.dpi.get() as i32 / 96
}

/// Extracts the mouse coordinates (client) from lparam.
fn point_of(lparam: LPARAM) -> POINT {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    POINT { x, y }
}

/// Updates the hover. Redraws if it changed.
pub(crate) fn handle_mouse_move(state: &HomeViewState, window: HWND, lparam: LPARAM) -> LRESULT {
    if !state.tracking_mouse.get() {
        let mut tme = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: window,
            dwHoverTime: 0,
        };
        if unsafe { TrackMouseEvent(&mut tme) }.is_ok() {
            state.tracking_mouse.set(true);
        }
    }
    let pt = point_of(lparam);
    let hit = state
        .layout
        .borrow()
        .hit_test(pt.x, pt.y, state.scroll_offset.get());
    state.set_hover(window, hit);
    LRESULT(0)
}

/// Clears the hover when the cursor leaves.
pub(crate) fn handle_mouse_leave(state: &HomeViewState, window: HWND) -> LRESULT {
    state.tracking_mouse.set(false);
    state.set_hover(window, None);
    LRESULT(0)
}

/// The frame-by-frame advance (`WM_TIMER`) of the hover fade (#682).
pub(crate) fn on_hover_fade_tick(state: &HomeViewState, window: HWND) -> LRESULT {
    state.tick_hover(window);
    LRESULT(0)
}

/// Press. Takes focus and makes the pressed card the focus position (activation happens on
/// release).
pub(crate) fn handle_lbutton_down(state: &HomeViewState, window: HWND, lparam: LPARAM) -> LRESULT {
    unsafe {
        let _ = SetFocus(Some(window));
    }
    let pt = point_of(lparam);
    let hit = state
        .layout
        .borrow()
        .hit_test(pt.x, pt.y, state.scroll_offset.get());
    if hit.is_some() && state.focused_card.get() != hit {
        state.focused_card.set(hit);
    }
    invalidate(window);
    LRESULT(0)
}

/// Release. Activates if it is on the same card as the press (returns `Some(card_index)`).
pub(crate) fn handle_lbutton_up(state: &HomeViewState, lparam: LPARAM) -> Option<usize> {
    let pt = point_of(lparam);
    let hit = state
        .layout
        .borrow()
        .hit_test(pt.x, pt.y, state.scroll_offset.get())?;
    (state.focused_card.get() == Some(hit)).then_some(hit)
}

/// Wheel. Scrolls, apportioned in units of `WHEEL_DELTA`.
pub(crate) fn handle_mouse_wheel(state: &HomeViewState, window: HWND, wparam: WPARAM) -> LRESULT {
    let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
    let page = state.client_height.get().max(0);
    // Ctrl+wheel is outside the Windows setting (#3417): it keeps the fixed distance.
    let notch = if wparam.0 & 0x0008 != 0 {
        FIXED_NOTCH_LINES * WHEEL_LINE * state.dpi.get() as i32 / 96
    } else {
        scaled_notch_distance(wheel_lines(), WHEEL_LINE, state.dpi.get(), page)
    };
    // The wheel is turned off in Windows: nothing scrolls, not even the rest.
    if notch == 0 {
        return LRESULT(0);
    }
    let (step, rest) = wheel_pixels(delta, notch, state.wheel_rest.get());
    state.wheel_rest.set(rest);
    scroll_to(window, state, state.scroll_offset.get() - step);
    LRESULT(0)
}

/// The scrollbar.
pub(crate) fn handle_vscroll(state: &HomeViewState, window: HWND, wparam: WPARAM) -> LRESULT {
    let code = (wparam.0 & 0xFFFF) as i32;
    let pos = ((wparam.0 >> 16) & 0xFFFF) as i32;
    let current = state.scroll_offset.get();
    let page = state.client_height.get().max(1);
    let line = scaled(state, LINE_STEP);
    let next = match code {
        c if c == SB_LINEUP.0 => current - line,
        c if c == SB_LINEDOWN.0 => current + line,
        c if c == SB_PAGEUP.0 => current - page,
        c if c == SB_PAGEDOWN.0 => current + page,
        c if c == SB_TOP.0 => 0,
        c if c == SB_BOTTOM.0 => state.max_scroll(),
        c if c == SB_THUMBPOSITION.0 || c == SB_THUMBTRACK.0 => pos,
        _ => current,
    };
    scroll_to(window, state, next);
    LRESULT(0)
}

/// The result of key input: the card whose activation should be notified to the parent.
pub(crate) enum KeyOutcome {
    /// This view handled it (already redrawn).
    Handled,
    /// Activate the card.
    Activate(usize),
    /// Not handled (to `DefWindowProcW`).
    Ignored,
}

/// Handles the arrows, Enter, Space, Home/End and PageUp/Down.
///
/// If an arrow is pressed while no focus card is set, the first one is selected (so that it can
/// be started with the keyboard alone, #802).
pub(crate) fn handle_key_down(state: &HomeViewState, window: HWND, wparam: WPARAM) -> KeyOutcome {
    let count = state.card_count();
    if count == 0 {
        return KeyOutcome::Ignored;
    }
    let key = windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(wparam.0 as u16);
    let current = state.focused_card.get();

    let next = match key {
        VK_RETURN | VK_SPACE => {
            return match current {
                Some(index) => KeyOutcome::Activate(index),
                None => KeyOutcome::Ignored,
            };
        }
        VK_LEFT => Some(current.map_or(0, |i| i.saturating_sub(1))),
        VK_RIGHT => Some(current.map_or(0, |i| (i + 1).min(count - 1))),
        VK_UP => Some(
            current
                .and_then(|i| state.layout.borrow().vertical_neighbor(i, false))
                .or(current)
                .unwrap_or(0),
        ),
        VK_DOWN => Some(
            current
                .and_then(|i| state.layout.borrow().vertical_neighbor(i, true))
                .or(current)
                .unwrap_or(0),
        ),
        VK_HOME => Some(0),
        VK_END => Some(count - 1),
        VK_PRIOR => {
            scroll_to(
                window,
                state,
                state.scroll_offset.get() - state.client_height.get().max(1),
            );
            return KeyOutcome::Handled;
        }
        VK_NEXT => {
            scroll_to(
                window,
                state,
                state.scroll_offset.get() + state.client_height.get().max(1),
            );
            return KeyOutcome::Handled;
        }
        _ => None,
    };

    let Some(next) = next else {
        return KeyOutcome::Ignored;
    };
    state.focused_card.set(Some(next));
    ensure_visible(window, state, next);
    invalidate(window);
    KeyOutcome::Handled
}

/// Scrolls until the focus card is visible.
pub(crate) fn ensure_visible(window: HWND, state: &HomeViewState, card_index: usize) {
    let offset = state.layout.borrow().reveal_offset(
        card_index,
        state.scroll_offset.get(),
        state.client_height.get(),
        state.max_scroll(),
    );
    scroll_to(window, state, offset);
}

/// It handles the arrow keys and Space itself, so it answers the dialog manager "pass them all
/// to me".
pub(crate) fn handle_getdlgcode() -> LRESULT {
    LRESULT((DLGC_WANTARROWS | DLGC_WANTCHARS) as isize)
}

/// Takes in the change of the client dimensions and rebuilds the layout and the scrollbar.
pub(crate) fn handle_size(state: &HomeViewState, window: HWND) -> LRESULT {
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(window, &mut client);
    }
    let (width, height) = (client.right, client.bottom);
    if width == state.client_width.get() && height == state.client_height.get() {
        return LRESULT(0);
    }
    state.client_width.set(width);
    state.client_height.set(height);
    // If the width changes, the wrapping changes. Even a change in height alone changes the
    // scroll range.
    state.relayout();
    update_scrollbar(window, state);
    invalidate(window);
    LRESULT(0)
}
