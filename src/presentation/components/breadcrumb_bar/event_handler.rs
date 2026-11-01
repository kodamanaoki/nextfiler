use super::state::{BreadcrumbState, HitZone};
use crate::presentation::windows::main_window::app_message::{
    AppMessage, post_app_message, send_app_message,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, InvalidateRect};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{DefWindowProcW, GetParent};

pub(crate) fn lparam_to_point(lparam: LPARAM) -> POINT {
    POINT {
        x: (lparam.0 & 0xFFFF) as i16 as i32,
        y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    }
}

/// Determines the region `pt` is on.
fn hit_test(state: &BreadcrumbState, pt: POINT) -> HitZone {
    // The rectangles are inside the island's frame (narrower vertically by the inset, #2609). The
    // vertical extent is judged by the whole bar, not by the rectangle, so that a click at the
    // frame's position does not fall into Blank. Outside the bar (a position released outside
    // during `SetCapture`) is Blank as before — it disagrees with the press and is treated as a
    // mis-click.
    if pt.y < 0 || pt.y >= state.client_height {
        return HitZone::Blank;
    }
    let in_columns = |r: &RECT| pt.x >= r.left && pt.x < r.right;
    if let Some(mark) = state.overflow_rect
        && in_columns(&mark)
    {
        return HitZone::Overflow;
    }
    for layout in &state.layouts {
        if in_columns(&layout.segment_rect) {
            return HitZone::Segment(layout.index);
        }
        if let Some(chevron) = layout.chevron_rect
            && in_columns(&chevron)
        {
            return HitZone::Chevron(layout.index);
        }
    }
    HitZone::Blank
}

/// A public wrapper of [`hit_test`] for tests (to verify the judgment table itself).
#[cfg(test)]
pub(crate) fn hit_zone_for_test(state: &BreadcrumbState, pt: POINT) -> HitZone {
    hit_test(state, pt)
}

/// The target to draw the hover backplate for. `None` for true blank space.
///
/// Besides segments, chevrons and the "…" are targets too (all of them can be pressed = it shows
/// that they can be pressed).
fn hovered_zone(state: &BreadcrumbState, pt: POINT) -> Option<HitZone> {
    match hit_test(state, pt) {
        HitZone::Blank => None,
        zone => Some(zone),
    }
}

/// The WM_MOUSEMOVE handler. Updates the hover state and repaints only on change.
pub(crate) unsafe fn handle_mouse_move(
    state: &mut BreadcrumbState,
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let new_hovered = hovered_zone(state, lparam_to_point(lparam));
        // The fade (#682) takes care of the repaint and the timer too.
        state
            .hover
            .set_target(window, new_hovered, state.colors.high_contrast);
        // While the cursor is over the bar, the island's surface is also moved toward the hover
        // color (#2609).
        state
            .field_hover
            .set_target(window, Some(()), state.colors.high_contrast);

        // Register tracking so that WM_MOUSELEAVE is received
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

/// The WM_MOUSELEAVE handler. Clears hover and repaints.
pub(crate) unsafe fn handle_mouse_leave(state: &mut BreadcrumbState, window: HWND) -> LRESULT {
    state
        .hover
        .set_target(window, None, state.colors.high_contrast);
    state
        .field_hover
        .set_target(window, None, state.colors.high_contrast);
    state.tracking_mouse = false;
    LRESULT(0)
}

/// The frame-by-frame advance (`WM_TIMER`) of the hover fade (#682).
pub(crate) fn on_hover_fade_tick(state: &mut BreadcrumbState, window: HWND) -> LRESULT {
    state.hover.tick(window);
    LRESULT(0)
}

/// The frame-by-frame advance (`WM_TIMER`) of the island's hover fade (#2609).
pub(crate) fn on_field_hover_fade_tick(state: &mut BreadcrumbState, window: HWND) -> LRESULT {
    state.field_hover.tick(window);
    LRESULT(0)
}

/// The WM_LBUTTONDOWN handler. Records the press position and takes capture.
pub(crate) unsafe fn handle_lbutton_down(
    state: &mut BreadcrumbState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let zone = hit_test(state, lparam_to_point(lparam));
        state.pressed = Some(zone);
        // Anything but blank space draws the pressed backplate, so repaint.
        if zone != HitZone::Blank {
            let _ = InvalidateRect(Some(window), None, false);
        }
        SetCapture(window);
        LRESULT(0)
    }
}

/// The WM_LBUTTONUP handler.
///
/// Acts only when released at the same place as the press (a mismatch is treated as a mis-click
/// and does nothing). A segment navigates to that level, a chevron / the "…" opens a flyout
/// (#825), and blank space enters edit mode.
pub(crate) unsafe fn handle_lbutton_up(
    state: &mut BreadcrumbState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let _ = ReleaseCapture();
        let released_on = hit_test(state, lparam_to_point(lparam));
        let pressed = state.pressed.take();
        let _ = InvalidateRect(Some(window), None, false);

        let Ok(parent) = GetParent(window) else {
            return LRESULT(0);
        };

        match (pressed, released_on) {
            // A click on a segment → navigate to that level
            (Some(HitZone::Segment(p)), HitZone::Segment(r)) if p == r => {
                send_app_message(
                    parent,
                    AppMessage::BreadcrumbSegmentClicked { segment_index: p },
                );
            }
            // A click on a chevron → the flyout of that level's child folders (#825)
            (Some(HitZone::Chevron(p)), HitZone::Chevron(r)) if p == r => {
                if let Some(request) = flyout_request(state, window, FlyoutOrigin::Chevron(p)) {
                    post_flyout_request(parent, request);
                }
            }
            // A click on the "…" → the flyout of the omitted ancestors (#825)
            (Some(HitZone::Overflow), HitZone::Overflow) => {
                if let Some(request) = flyout_request(state, window, FlyoutOrigin::Overflow) {
                    post_flyout_request(parent, request);
                }
            }
            // A click on blank space → enter edit mode (the same as Explorer / Files).
            // A click on a chevron or the "…" must not fall through to here.
            (Some(HitZone::Blank), HitZone::Blank) => {
                send_app_message(parent, AppMessage::BreadcrumbEditRequested);
            }
            _ => {}
        }
        LRESULT(0)
    }
}

/// The WM_RBUTTONDOWN handler (#1714). Records the press position and takes capture.
///
/// Unlike the left button it **does not draw the pressed backplate** (Explorer / Files also give
/// no tactile feedback when invoking a context menu). It also records into a place separate from
/// the left's,
/// [`BreadcrumbState::right_pressed`](super::state::BreadcrumbState::right_pressed).
pub(crate) unsafe fn handle_rbutton_down(
    state: &mut BreadcrumbState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        state.right_pressed = Some(hit_test(state, lparam_to_point(lparam)));
        SetCapture(window);
        LRESULT(0)
    }
}

/// The WM_RBUTTONUP handler (#1714).
///
/// Requests the context menu only when released over the same segment as the press. Nothing is
/// shown on a chevron, the "…" or blank space — each has a meaning specific to the left click
/// (flyout / edit mode), and showing an "open this folder" menu there would make the target
/// ambiguous.
pub(crate) unsafe fn handle_rbutton_up(
    state: &mut BreadcrumbState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let _ = ReleaseCapture();
        let point = lparam_to_point(lparam);
        let released_on = hit_test(state, point);
        let pressed = state.right_pressed.take();

        let Ok(parent) = GetParent(window) else {
            return LRESULT(0);
        };
        if let Some(index) = context_menu_segment(pressed, released_on) {
            // The anchor is the click position itself (the convention for a context menu). This
            // differs from the chevron's flyout (#825), which opens from the lower left of the
            // rectangle.
            let mut anchor = point;
            let _ = ClientToScreen(window, &mut anchor);
            post_context_menu_request(parent, index, anchor);
        }
        LRESULT(0)
    }
}

/// The condition under which a right click shows the context menu (#1714). If it does, the
/// absolute index of the target segment.
///
/// It is not shown unless the press and release are on the **same segment**. By the same
/// discipline as the left click, releasing somewhere different from where it was pressed is
/// treated as a mis-click. Zones other than a segment (chevron, "…", blank space) have no target
/// folder to begin with, so nothing is shown.
fn context_menu_segment(pressed: Option<HitZone>, released_on: HitZone) -> Option<usize> {
    match (pressed, released_on) {
        (Some(HitZone::Segment(p)), HitZone::Segment(r)) if p == r => Some(p),
        _ => None,
    }
}

/// Asks the parent to show the context menu (#1714).
///
/// Like the flyout ([`post_flyout_request`]), it is **posted**. `TrackPopupMenu` is a modal loop
/// that does not return until closed, so sending synchronously would run the menu inside the
/// `&mut BreadcrumbState` that `wnd_proc` holds, and with the mouse capture still held. Posting
/// opens it after `wnd_proc` has returned and the capture has been released.
fn post_context_menu_request(parent: HWND, segment_index: usize, anchor: POINT) {
    post_app_message(
        parent,
        AppMessage::BreadcrumbContextMenuRequested {
            segment_index,
            x: anchor.x,
            y: anchor.y,
        },
    );
}

/// Where a flyout comes from.
pub(crate) enum FlyoutOrigin {
    /// The chevron right after a segment. The value is the segment's absolute index.
    Chevron(usize),
    /// The ellipsis "…".
    Overflow,
}

/// A request to open a flyout (passed to [`post_flyout_request`]).
pub(crate) struct FlyoutRequest {
    /// The target segment whose children to list. `None` means the "…" (the omitted ancestors).
    pub segment_index: Option<usize>,
    /// The screen coordinates to open the menu at.
    pub anchor: POINT,
}

/// Builds a flyout request from the rectangle of `origin` (#825).
///
/// The anchor is the **lower left** of the rectangle mapped to screen coordinates, and the menu
/// opens right below the bar. `None` when there is no rectangle (a collapsed ancestor, a chevron
/// squeezed out at the right edge, or nothing omitted), because the position to open at cannot be
/// decided. It is kept separate from sending so that the bar's state is not borrowed while
/// sending to the parent (the parent reads and writes this bar during this notification).
pub(crate) fn flyout_request(
    state: &BreadcrumbState,
    window: HWND,
    origin: FlyoutOrigin,
) -> Option<FlyoutRequest> {
    let (rect, segment_index) = match origin {
        FlyoutOrigin::Chevron(index) => {
            let layout = state.layouts.iter().find(|l| l.index == index)?;
            (layout.chevron_rect?, Some(index))
        }
        FlyoutOrigin::Overflow => (state.overflow_rect?, None),
    };
    let mut anchor = POINT {
        x: rect.left,
        y: rect.bottom,
    };
    unsafe {
        let _ = ClientToScreen(window, &mut anchor);
    }
    Some(FlyoutRequest {
        segment_index,
        anchor,
    })
}

/// Asks the parent to show the flyout. The parent (`OmnibarController`) posts the fetching of the
/// child list asynchronously, so all that is passed here is the target and the position.
///
/// Unlike notifications originating from other child windows, it **posts rather than sending
/// synchronously (`send_app_message`)**. The parent's processing rewrites this bar's state (it puts
/// the chevron waiting for the fetch into the pressed state), so doing it synchronously would
/// mutably borrow the same state a second time inside the `&mut BreadcrumbState` that `wnd_proc`
/// holds. Posting is processed after `wnd_proc` returns, so that nesting structurally cannot
/// happen. The flyout is asynchronous to begin with (it waits for the child list to be
/// enumerated), so a delay of one message is invisible.
pub(crate) fn post_flyout_request(parent: HWND, request: FlyoutRequest) {
    post_app_message(
        parent,
        AppMessage::BreadcrumbFlyoutRequested {
            segment_index: request.segment_index,
            x: request.anchor.x,
            y: request.anchor.y,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The menu is shown only when pressed on a segment and released on the same segment (#1714).
    #[test]
    fn the_context_menu_targets_the_segment_that_was_pressed_and_released() {
        assert_eq!(
            context_menu_segment(Some(HitZone::Segment(2)), HitZone::Segment(2)),
            Some(2)
        );
    }

    /// If the pressed and released segments differ, it is a mis-click (the same discipline as the
    /// left click). If this were loosened, a menu targeting the folder where the finger was
    /// released, not the ancestor that was pressed, would appear.
    #[test]
    fn a_release_on_another_segment_opens_nothing() {
        assert_eq!(
            context_menu_segment(Some(HitZone::Segment(0)), HitZone::Segment(1)),
            None
        );
    }

    /// Nothing is shown for zones other than a segment. A chevron and the "…" open a flyout on a
    /// left click, and blank space enters edit mode — each has its own meaning, and no target
    /// folder is decided either.
    #[test]
    fn non_segment_zones_open_nothing() {
        for zone in [HitZone::Chevron(0), HitZone::Overflow, HitZone::Blank] {
            assert_eq!(
                context_menu_segment(Some(zone), zone),
                None,
                "{zone:?} must not show the menu"
            );
        }
    }

    /// Nothing is shown even if only a release arrives without the right button having been pressed
    /// (`None`). This is the case of pressing outside the bar and releasing over it (the button on
    /// the side that did not take capture).
    #[test]
    fn a_release_without_a_press_opens_nothing() {
        assert_eq!(context_menu_segment(None, HitZone::Segment(0)), None);
    }
}
