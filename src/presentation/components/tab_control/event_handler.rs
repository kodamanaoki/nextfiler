use super::scroll::{self, ScrollDir};
use super::state::{CrossDrag, TabDrag, TabDropTarget, TabHoverTarget, TabState};
use super::{DRAG_SCROLL_TIMER_ID, drag, new_tab_button};
use crate::presentation::constants::layout::TAB_DRAG_SCROLL_INTERVAL_MS;
use crate::presentation::windows::main_window::app_message::{AppMessage, send_app_message};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::PtInRect;
use windows::Win32::System::SystemServices::MK_LBUTTON;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GWLP_ID, GetParent, GetSystemMetrics, GetWindowLongPtrW, KillTimer, SM_CXDRAG,
    SM_CYDRAG, SetTimer,
};

/// WM_MOUSEMOVE handler. Updates the hover state and redraws as needed.
pub(crate) unsafe fn handle_mouse_move(
    state: &mut TabState,
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let pt = lparam_to_point(lparam);

        // If a drag reorder (#901) is in progress or about to start, advance that without
        // updating the hover.
        if update_drag(state, window, pt, wparam) {
            return LRESULT(0);
        }

        // The tab bar's attachments (the + button #679 and the horizontal-scroll chevrons #1257)
        // come first. The tab hit test avoids them ([`tab_at`]), so look in the same order here.
        let on_new_tab = hits_new_tab_button(state, pt);
        // A chevron that reached an end does not move when pressed, so do not light it up either.
        let on_scroll = hits_scroll_button(state, pt)
            .filter(|&dir| scroll::can_scroll(&state.geometry, state.scroll_x, dir));

        // Identify the hovered tab
        let new_tab = tab_at(state, pt);

        // Check whether the cursor is over the × button (a locked tab has no ×, so it is not
        // shown, #1395).
        let new_close = new_tab.filter(|&i| hits_close_button(state, i, pt));

        // Merge into one in the priority order attachments → tab body (the three are
        // geometrically exclusive, but if the order is explicit, then even if the hit areas
        // overlap in the future two places will never light up at the same time).
        let target = if on_new_tab {
            Some(TabHoverTarget::NewTab)
        } else if let Some(dir) = on_scroll {
            Some(TabHoverTarget::Scroll(dir))
        } else {
            new_tab.map(TabHoverTarget::Tab)
        };
        // The fade (#682) takes care of the redraw and the timer too.
        let hc = state.colors.high_contrast;
        state.hover.set_target(window, target, hc);
        state.close_hover.set_target(window, new_close, hc);

        // Register tracking in order to receive WM_MOUSELEAVE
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

/// Makes the drag reorder (#901) follow mouse movement. Returns `true` if it handled it.
///
/// The start condition is that "with the left button held down on a tab, it moved beyond
/// `SM_CXDRAG`/`SM_CYDRAG`". `DragDetect` is not used — it runs its own message loop internally,
/// which would interrupt the mouse capture and the drawing flow this bar has.
fn update_drag(state: &mut TabState, window: HWND, pt: POINT, wparam: WPARAM) -> bool {
    let Some(pressed) = state.pressed_tab_index else {
        return false;
    };
    // A move arrived although the button is up = the drop notification was missed. If the grabbed
    // state were carried over, a tab left floating would remain, and on the next press it would
    // look as if the grab continued from there.
    if wparam.0 as u32 & MK_LBUTTON.0 == 0 {
        abandon_cross_drag(state);
        if state.drag.take().is_some() {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
            }
        }
        state.pressed_tab_index = None;
        state.press_origin = None;
        sync_drag_scroll_timer(state, window);
        return false;
    }

    match &mut state.drag {
        Some(drag) => {
            drag.dx = pt.x + state.scroll_x - drag.origin_x;
            drag.pointer_x = pt.x;
        }
        None => {
            let Some(origin) = state.press_origin else {
                return false;
            };
            if !exceeds_drag_threshold(origin, pt) {
                return false;
            }
            state.drag = Some(TabDrag {
                index: pressed,
                // Hold both the start point and the movement in tab strip coordinates (#1257). The
                // scroll offset rides on the difference, so even when the tab bar scrolls at the
                // edge the grabbed tab stays under the pointer.
                origin_x: origin.x + state.scroll_x,
                dx: pt.x - origin.x,
                pointer_x: pt.x,
                cross: None,
                split: false,
            });
        }
    }
    // Whether the pointer is over the opposite pane's tab bar (#1417). While it is, edge scrolling
    // stops (the sync below looks at this).
    track_cross_drag(state, window, pt);
    // Whether it is over the right edge of the list (the drop target for splitting into 2 panes,
    // #1497). Not asked when it is over a tab bar.
    track_split_drag(state, window, pt);
    // While carried past the viewport, keep scrolling the tab bar (#1257).
    sync_drag_scroll_timer(state, window);
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
    }
    true
}

/// Matches the timer for edge scrolling during a drag (#1257) to the current situation.
///
/// **Call this on every path where the drag state or the pointer position changes.** If left
/// armed, the tab bar keeps moving although nothing is grabbed.
pub(crate) fn sync_drag_scroll_timer(state: &mut TabState, window: HWND) {
    // Do not scroll while over the opposite pane's tab bar or the right edge of the list
    // (#1417 / #1497) — there the tab is being carried out of the tab bar rather than "wanting to
    // drop it further on", and scrolling would make its own tab bar flow on by itself.
    let want = state.drag.as_ref().is_some_and(|d| {
        !d.is_carried_out()
            && scroll::drag_scroll_dir(&state.geometry, d.pointer_x)
                .is_some_and(|dir| scroll::can_scroll(&state.geometry, state.scroll_x, dir))
    });
    if want == state.drag_scroll_timer {
        return;
    }
    // A dummy without an HWND (unit tests) holds only the state and does not touch the OS timer.
    if !window.0.is_null() {
        unsafe {
            if want {
                SetTimer(
                    Some(window),
                    DRAG_SCROLL_TIMER_ID,
                    TAB_DRAG_SCROLL_INTERVAL_MS,
                    None,
                );
            } else {
                let _ = KillTimer(Some(window), DRAG_SCROLL_TIMER_ID);
            }
        }
    }
    state.drag_scroll_timer = want;
}

/// One frame of edge scrolling (#1257). Called from `WM_TIMER`.
///
/// The scrolled amount is applied again to the grabbed tab's movement — the layout shifts left, so
/// if the difference were left as is, only the grabbed tab would flow along with the tab bar.
pub(crate) fn on_drag_scroll_tick(state: &mut TabState, window: HWND) {
    let Some(dir) = state
        .drag
        .as_ref()
        .filter(|d| !d.is_carried_out())
        .and_then(|d| scroll::drag_scroll_dir(&state.geometry, d.pointer_x))
    else {
        sync_drag_scroll_timer(state, window);
        return;
    };
    let moved = scroll::set_scroll(
        state,
        state.scroll_x + scroll::drag_step_delta(dir, state.dpi),
    );
    if let Some(drag) = &mut state.drag {
        drag.dx = drag.pointer_x + state.scroll_x - drag.origin_x;
    }
    if !moved {
        // Reached an end = cannot scroll any further. Dismiss the timer (it is re-armed when the
        // tab is next carried the other way).
        sync_drag_scroll_timer(state, window);
        return;
    }
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
    }
}

// ============================================================
// Automatic tab switching during a file drag (#1498)
// ============================================================

/// The tab to switch to when the pointer dwells at `pt`. `None` if there is nothing to switch to.
///
/// The hit test goes through the tab bar's only entry point, [`tab_at`] (8.0), so it does not
/// switch over the + button or the chevrons, or outside the viewport. **The selected tab is also
/// excluded** — besides a switch that does not change what is visible being meaningless, this is
/// itself the brake that "once switched it never fires again there" (because switching makes that
/// tab the selected one).
pub(crate) fn hover_switch_target(state: &TabState, pt: POINT) -> Option<usize> {
    let index = tab_at(state, pt)?;
    (state.selected_index != Some(index)).then_some(index)
}

/// A file drag is passing over the tab bar (`NFTB_DRAG_OVER`). Follows the dwelling target and
/// re-arms the auto-switch timer only when it changes (the count is not restarted while the
/// pointer stays on the same tab).
///
/// The return value is **the tab under `pt`** (the destination of the direct drop of #1730). It is
/// distinct from the auto-switch target ([`hover_switch_target`]); this one **also returns the
/// selected tab** — dropping onto what is visible is a meaningful operation, so whether it is
/// allowed is left to the destination's gatekeeper (the `Redundant` judgment of `evaluate_drop`).
/// The hit test remains the tab bar's only entry point, [`tab_at`], so over the + button or the
/// chevrons, and outside the viewport, is "not a tab" for both uses.
pub(crate) fn on_drag_over(state: &mut TabState, window: HWND, pt: POINT) -> Option<usize> {
    // Show the hover as a signal of dwelling. During an OLE drag `WM_MOUSEMOVE` does not reach
    // this bar, so without moving it here the tab bar would show no reaction at all for 700ms.
    sync_drag_hover_highlight(state, window, pt);

    // Remember the dwelling point itself so it can be looked up again at firing time (because the
    // layout can move).
    state.drag_hover_pt = pt;
    let target = hover_switch_target(state, pt);
    if rearms_switch_timer(state.drag_hover_tab, target) {
        state.drag_hover_tab = target;
        arm_drag_switch_timer(state, window);
    }
    tab_at(state, pt)
}

/// Matches the highlight (hover) of the dwelling position to `pt` (#1498).
///
/// It is decided by [`tab_at`], not by the switch target ([`hover_switch_target`]) — hover shows
/// "which tab is being pointed at right now", so the highlight is shown even if that tab is the
/// selected one (the same as mouse hover).
fn sync_drag_hover_highlight(state: &mut TabState, window: HWND, pt: POINT) {
    let hc = state.colors.high_contrast;
    let hovered = tab_at(state, pt).map(TabHoverTarget::Tab);
    state.hover.set_target(window, hovered, hc);
}

/// Whether the dwelling target changed = whether to re-arm the auto-switch timer (#1498).
///
/// **Do not re-arm while it stays on the same tab.** `SetTimer` with the same ID restarts the
/// count, so re-arming on every `DragOver` would **never fire as long as the pointer jitters even
/// by 1px** (OLE calls `DragOver` on every move).
fn rearms_switch_timer(current: Option<usize>, target: Option<usize>) -> bool {
    current != target
}

/// Discards the dwelling target (#1498) and dismisses the timer. **Call this before and after tabs
/// are added, removed or reordered** (via [`forget_press`](super::TabControl::forget_press)).
///
/// [`TabState::drag_hover_tab`] is an index in display order, so if 700ms passes with the order
/// changed it would **switch to a different tab**. The hover is cleared on the [`move_tab`] side
/// with `clear`, so it is not touched here.
///
/// [`move_tab`]: crate::presentation::components::specs::TabControlOperation::move_tab
pub(crate) fn forget_drag_hover(state: &mut TabState, window: HWND) {
    state.drag_hover_tab = None;
    arm_drag_switch_timer(state, window);
}

/// The file drag left the tab bar / ended (`NFTB_DRAG_LEAVE`).
///
/// The hover is cleared here because during an OLE drag `WM_MOUSELEAVE` does not arrive either
/// ([`handle_mouse_leave`] is not passed through).
pub(crate) fn on_drag_leave(state: &mut TabState, window: HWND) {
    let hc = state.colors.high_contrast;
    state.hover.set_target(window, None, hc);
    forget_drag_hover(state, window);
}

/// Matches the auto-switch timer (#1498) to [`TabState::drag_hover_tab`].
///
/// Call it only **when the dwelling target changes** and after firing. `SetTimer` with the same ID
/// re-arms = restarts the count, so calling it during dwelling would never fire.
fn arm_drag_switch_timer(state: &mut TabState, window: HWND) {
    let want = state.drag_hover_tab.is_some();
    // A dummy without an HWND (unit tests) holds only the state and does not touch the OS timer.
    if !window.0.is_null() {
        unsafe {
            if want {
                SetTimer(
                    Some(window),
                    super::DRAG_SWITCH_TIMER_ID,
                    crate::presentation::constants::drag::SPRING_DELAY_MS,
                    None,
                );
            } else if state.drag_switch_timer {
                let _ = KillTimer(Some(window), super::DRAG_SWITCH_TIMER_ID);
            }
        }
    }
    state.drag_switch_timer = want;
}

/// Firing of the auto-switch timer (#1498). Returns the notification to send to the parent.
///
/// **`SetTimer` is periodic**, so once the dwelling target is taken out, always dismiss the timer
/// (one shot). As with [`select_tab`], it is kept separate from sending — the parent rewrites this
/// bar's selection inside this notification.
///
/// **Whether the layout has moved since arming is checked by looking up the dwelling point
/// again** (the same as the list's spring [`on_spring_tick`] checking "is the target still a
/// folder row" before navigating). Caption updates (`set_item_text`), resizes and DPI changes do
/// not add or remove tabs, so they do not pass through
/// [`forget_press`](super::TabControl::forget_press), and with the pointer still the next
/// `DragOver` does not come either. Trusting only the index would switch to **a tab that is not
/// under the cursor**.
///
/// If it has shifted to another tab, the count restarts as dwelling at that point (waiting 700ms
/// at the new position switches). If we merely did not fire here, it would never switch again
/// until the pointer moved.
///
/// [`on_spring_tick`]: crate::presentation::itemviews::item_list_view
pub(crate) fn take_drag_switch_message(state: &mut TabState, window: HWND) -> Option<AppMessage> {
    let pending = state.drag_hover_tab.take();
    arm_drag_switch_timer(state, window);
    // If it fired although nothing was dwelling (= a missed timer), just dismiss here and finish.
    // Recreating the dwelling would revive the switch that `NFTB_DRAG_LEAVE` was supposed to have
    // erased.
    let tab_index = pending?;

    let current = hover_switch_target(state, state.drag_hover_pt);
    if current != Some(tab_index) {
        // Match the highlight to the re-looked-up point as well. **The premise for reaching this
        // branch is a still pointer**, so we cannot count on the next `DragOver` arriving and
        // self-correcting (left alone, the switch to another tab would be counted while the
        // pre-shift tab stays lit).
        sync_drag_hover_highlight(state, window, state.drag_hover_pt);
        state.drag_hover_tab = current;
        arm_drag_switch_timer(state, window);
        return None;
    }
    Some(AppMessage::TabDragHoverSwitch {
        pane_index: pane_index_of(window),
        tab_index,
    })
}

/// The index of the pane this tab bar belongs to. A tab bar knows its own side only by its control
/// ID.
pub(crate) fn pane_index_of(bar: HWND) -> usize {
    let ctrl_id = unsafe { GetWindowLongPtrW(bar, GWLP_ID) } as i32;
    ctrl_id_to_pane_idx(ctrl_id)
}

/// The tab under `pt`. **This is the only place that looks up the pointer from the tab
/// rectangles.**
///
/// Over the tab bar's attachments (the + button #679, the chevrons #1257), and outside the
/// viewport, is "not a tab". Unless the outside of the viewport is rejected, a tab cut off by
/// horizontal scrolling could be grabbed through a gap in the attachments — an invisible tab would
/// be closed or selected.
pub(crate) fn tab_at(state: &TabState, pt: POINT) -> Option<usize> {
    if hits_new_tab_button(state, pt) || hits_scroll_button(state, pt).is_some() {
        return None;
    }
    if pt.x < state.geometry.viewport_left || pt.x >= state.geometry.viewport_right {
        return None;
    }
    state
        .layouts
        .iter()
        .position(|l| unsafe { PtInRect(&l.tab_rect, pt).as_bool() })
}

/// Whether `pt` is over the new-tab (+) button (#679).
pub(crate) fn hits_new_tab_button(state: &TabState, pt: POINT) -> bool {
    let rect = new_tab_button::rect_for(
        &state.layouts,
        &state.geometry,
        state.client_width,
        state.dpi,
    );
    unsafe { PtInRect(&rect, pt).as_bool() }
}

/// If `pt` is over a horizontal-scroll chevron (#1257), its direction.
///
/// A chevron that reached an end and does not move when pressed also returns `Some`. "Not a tab"
/// has nothing to do with availability, and returning `None` here would grab the tab underneath.
pub(crate) fn hits_scroll_button(state: &TabState, pt: POINT) -> Option<ScrollDir> {
    if !state.geometry.overflow {
        return None;
    }
    [ScrollDir::Left, ScrollDir::Right]
        .into_iter()
        .find(|&dir| {
            let rect = scroll::button_rect(dir, state.client_width, state.dpi);
            unsafe { PtInRect(&rect, pt).as_bool() }
        })
}

/// Whether `pt` is over the × button of the tab at `index` (#1395).
///
/// **A locked tab is always `false`.** The × is not shown
/// ([`draw_tab`](super::renderer::draw_tab)), so looking only at the rectangle would let it slip
/// through — both the hover test ([`handle_mouse_move`]) and the actual close test
/// ([`handle_lbutton_up`]) pass through here, so the judgment is confined to one place.
pub(crate) fn hits_close_button(state: &TabState, index: usize, pt: POINT) -> bool {
    if state.items.get(index).is_some_and(|item| item.locked) {
        return false;
    }
    let Some(layout) = state.layouts.get(index) else {
        return false;
    };
    unsafe { PtInRect(&layout.close_btn_rect, pt).as_bool() }
}

/// Whether the movement from the press point counts as the start of a drag.
fn exceeds_drag_threshold(origin: POINT, pt: POINT) -> bool {
    let (cx, cy) = unsafe { (GetSystemMetrics(SM_CXDRAG), GetSystemMetrics(SM_CYDRAG)) };
    (pt.x - origin.x).abs() > cx || (pt.y - origin.y).abs() > cy
}

/// WM_CAPTURECHANGED handler. When the capture is taken away, cancel **the whole press** (#901).
/// The order is not changed.
///
/// Discarding only the drag and leaving the press is not a cancellation: if the taker releases and
/// the pointer comes back, [`update_drag`] can resume the drag from the remaining start point, and
/// if a `WM_LBUTTONUP` arrives as is it enters the normal click path and selects/closes the tab
/// that was supposed to have been canceled.
///
/// This handler is called synchronously when we release it ourselves too, but
/// [`handle_lbutton_up`] collects all the needed values **before** `ReleaseCapture`, so in that
/// case this passes through.
pub(crate) fn handle_capture_changed(state: &mut TabState, window: HWND) -> LRESULT {
    // If a tab is being carried to the opposite pane, make the other side dismiss its marker too
    // (#1417).
    abandon_cross_drag(state);
    let had_drag = state.drag.take().is_some();
    state.pressed_tab_index = None;
    state.press_origin = None;
    // The press of the + button (#679) is dismissed for the same reason. If left, a
    // `WM_LBUTTONUP` arriving after the capture is taken would open the new tab that was supposed
    // to have been canceled. The same for the chevrons (#1257).
    state.pressed_new_tab = false;
    state.pressed_scroll = None;
    // The grabbed state was discarded, so stop edge scrolling too (if left, only the tab bar would
    // keep moving).
    sync_drag_scroll_timer(state, window);
    if had_drag {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
        }
    }
    LRESULT(0)
}

/// WM_MOUSELEAVE handler. Clears the hover state and redraws.
pub(crate) unsafe fn handle_mouse_leave(state: &mut TabState, window: HWND) -> LRESULT {
    let hc = state.colors.high_contrast;
    state.hover.set_target(window, None, hc);
    state.close_hover.set_target(window, None, hc);
    state.tracking_mouse = false;
    LRESULT(0)
}

/// Frame stepping (`WM_TIMER`) of the hover fade (#682).
pub(crate) fn on_hover_fade_tick(state: &mut TabState, window: HWND) {
    state.hover.tick(window);
}

/// Frame stepping (`WM_TIMER`) of the × button's hover fade (#682).
pub(crate) fn on_close_fade_tick(state: &mut TabState, window: HWND) {
    state.close_hover.tick(window);
}

/// WM_LBUTTONDOWN handler. Records the pressed tab and takes the mouse capture.
pub(crate) unsafe fn handle_lbutton_down(
    state: &mut TabState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let pt = lparam_to_point(lparam);
        // Take the capture first. Taking it back can call WM_CAPTURECHANGED synchronously, and that
        // handler cancels the whole press, so placing it later would erase the current press
        // ourselves (#901).
        SetCapture(window);
        // Pressing the tab bar's attachments (+ #679 / chevrons #1257) does not grab a tab (it is
        // not made the start point of a drag reorder). The order of the tests matches [`tab_at`].
        state.pressed_new_tab = hits_new_tab_button(state, pt);
        state.pressed_scroll = hits_scroll_button(state, pt);
        state.pressed_tab_index = tab_at(state, pt);
        // The drag-start threshold is measured as the distance from this point (#901).
        state.press_origin = state.pressed_tab_index.map(|_| pt);
        state.drag = None;
        LRESULT(0)
    }
}

/// WM_LBUTTONUP handler. Commits the tab selection or close operation.
pub(crate) unsafe fn handle_lbutton_up(
    state: &mut TabState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        // Collect the press and drag state **before** `ReleaseCapture`. The release calls
        // WM_CAPTURECHANGED synchronously, and that handler (which cannot tell it from a capture
        // taken away) discards the whole press as a cancellation (#901).
        let dragged = state.drag.take();
        let pressed = state.pressed_tab_index.take();
        let pressed_new_tab = std::mem::take(&mut state.pressed_new_tab);
        let pressed_scroll = state.pressed_scroll.take();
        state.press_origin = None;
        // The grabbed state was collected, so dismiss edge scrolling too (#1257).
        sync_drag_scroll_timer(state, window);
        let _ = ReleaseCapture();
        let pt = lparam_to_point(lparam);

        // The horizontal-scroll chevrons (#1257). As with the +, it takes effect only when released
        // over the button that was pressed.
        if let Some(dir) = pressed_scroll {
            if hits_scroll_button(state, pt) == Some(dir) {
                let delta = scroll::step_delta(&state.layouts, &state.geometry, dir);
                if scroll::set_scroll(state, state.scroll_x + delta) {
                    let _ =
                        windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
                }
            }
            return LRESULT(0);
        }

        // The new-tab (+) button (#679). It fires only when released over the button that was
        // pressed.
        if pressed_new_tab {
            if hits_new_tab_button(state, pt) {
                let ctrl_id = GetWindowLongPtrW(window, GWLP_ID) as i32;
                send_to_parent(
                    window,
                    AppMessage::NewTab {
                        pane_index: ctrl_id_to_pane_idx(ctrl_id),
                    },
                );
            }
            return LRESULT(0);
        }

        if let Some(drag) = dragged {
            // Released over the opposite pane's tab bar: a move/duplicate across panes (#1417). The
            // drop target is looked up again at the release point — it may have moved since the
            // last `WM_MOUSEMOVE`.
            if let Some(message) = finish_cross_drag(window, &drag, pt) {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
                send_to_parent(window, message);
                return LRESULT(0);
            }
            // Released at the right edge of the list: split into 2 panes (#1497). Check it before
            // the reorder — a point released outside the tab bar would be clamped to an end slot
            // by the reorder.
            if let Some(message) = finish_split_drag(window, &drag, pt) {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
                send_to_parent(window, message);
                return LRESULT(0);
            }
            if let Some(message) = finish_drag(state, window, drag) {
                // Release the borrow before sending (the parent rewrites this bar's order inside
                // this notification).
                send_to_parent(window, message);
            }
            return LRESULT(0);
        }

        let released_on = tab_at(state, pt);

        if let (Some(pressed), Some(released)) = (pressed, released_on)
            && pressed == released
        {
            if hits_close_button(state, pressed, pt) {
                // × button click → send a close message to the parent
                if let Ok(parent) = GetParent(window) {
                    let ctrl_id = GetWindowLongPtrW(window, GWLP_ID) as i32;
                    let pane_idx = ctrl_id_to_pane_idx(ctrl_id);
                    send_app_message(
                        parent,
                        AppMessage::CloseTab {
                            pane_index: pane_idx,
                            tab_index: pressed,
                        },
                    );
                }
            } else {
                // Tab selection
                let message = select_tab(state, window, pressed);
                send_to_parent(window, message);
            }
        }
        LRESULT(0)
    }
}

/// If released over the opposite pane's tab bar, returns the cross-pane move/duplicate
/// notification to send to the parent (#1417).
///
/// The marker is **always dismissed here** (both the counterpart that was being carried over and
/// the one looked up again at the release point). The re-lookup query itself sets a marker on the
/// counterpart, so unless it is cleared before the notification, a vertical line remains on the
/// tab bar that gained a tab.
fn finish_cross_drag(window: HWND, drag: &TabDrag, pt: POINT) -> Option<AppMessage> {
    if window.0.is_null() {
        return None;
    }
    let mut screen_pt = pt;
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(window, &mut screen_pt);
    }
    let bar = super::other_tab_bar_at(window, screen_pt);
    let target = bar.and_then(|bar| super::query_cross_drop(bar, screen_pt));
    if let Some(cross) = drag.cross {
        super::send_cross_leave(cross.bar);
    }
    if let Some(bar) = bar {
        super::send_cross_leave(bar);
    }
    let (bar, target) = (bar?, target?);
    Some(AppMessage::TabDroppedOnPane {
        from_pane: pane_index_of(window),
        tab_index: drag.index,
        to_pane: pane_index_of(bar),
        target,
    })
}

/// If released at the right edge of the list, returns the notification to split into 2 panes to
/// send to the parent (#1497).
///
/// The drop target is **asked of the parent again at the release point** (it may have moved since
/// the last `WM_MOUSEMOVE`). The query shows the marker again, so always erase it once the answer
/// is obtained. The parent judges again with the notification it receives, so the answer here only
/// decides "which way to route it, versus a reorder".
fn finish_split_drag(window: HWND, drag: &TabDrag, pt: POINT) -> Option<AppMessage> {
    if window.0.is_null() || drag.cross.is_some() {
        crate::presentation::components::split_drop_overlay::hide();
        return None;
    }
    let screen_pt = to_screen(window, pt);
    let over = query_split(window, screen_pt);
    crate::presentation::components::split_drop_overlay::hide();
    over.then(|| AppMessage::TabDroppedToSplit {
        from_pane: pane_index_of(window),
        tab_index: drag.index,
        screen_pt,
    })
}

/// Asks the parent whether the pointer during a drag is over the right edge of the list (the drop
/// target for splitting into 2 panes, #1497), and notes it in [`TabDrag::split`]. The parent
/// shows and erases the marker inside the query.
///
/// Not asked while over the opposite pane's tab bar (#1417) (that is the drop target) — in that
/// case the marker that was shown before is erased. Does nothing for a dummy without an HWND (unit
/// tests).
fn track_split_drag(state: &mut TabState, window: HWND, pt: POINT) {
    if window.0.is_null() {
        return;
    }
    let Some(drag) = state.drag.as_mut() else {
        return;
    };
    if drag.cross.is_some() {
        if std::mem::take(&mut drag.split) {
            crate::presentation::components::split_drop_overlay::hide();
        }
        return;
    }
    drag.split = query_split(window, to_screen(window, pt));
}

/// Asks the parent whether the screen coordinates `screen_pt` are the drop target for splitting
/// into 2 panes (#1497). As a side effect the parent shows/erases the marker.
fn query_split(window: HWND, screen_pt: POINT) -> bool {
    let Ok(parent) = (unsafe { GetParent(window) }) else {
        return false;
    };
    send_app_message(parent, AppMessage::TabSplitHover { screen_pt }).0 == 1
}

fn to_screen(window: HWND, pt: POINT) -> POINT {
    let mut screen_pt = pt;
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(window, &mut screen_pt);
    }
    screen_pt
}

/// Tracks whether the pointer during a drag is over the opposite pane's tab bar, and makes the
/// other side show a marker (#1417).
///
/// When the tab bar changes or the pointer leaves, `NFTB_TAB_DRAG_LEAVE` is sent to the previous
/// counterpart. Does nothing for a dummy without an HWND (unit tests).
fn track_cross_drag(state: &mut TabState, window: HWND, pt: POINT) {
    if window.0.is_null() {
        return;
    }
    let Some(drag) = state.drag.as_mut() else {
        return;
    };
    let mut screen_pt = pt;
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(window, &mut screen_pt);
    }
    let next = super::other_tab_bar_at(window, screen_pt).and_then(|bar| {
        super::query_cross_drop(bar, screen_pt).map(|target| CrossDrag { bar, target })
    });
    if let Some(prev) = drag.cross
        && next.is_none_or(|n| n.bar != prev.bar)
    {
        super::send_cross_leave(prev.bar);
    }
    drag.cross = next;
}

/// Abandons a drag that is being carried to the opposite pane (#1417). Makes the other side
/// dismiss its marker and clears [`TabDrag::cross`]. The drag itself is discarded by the caller.
///
/// **Call this from every path where the drag ends (released, capture taken away, button was
/// already up, tabs added or removed).** If even one is missed, the vertical insertion line stays
/// on the other tab bar.
///
/// The marker at the right edge of the list (#1497) is erased here too. **It is not sent to the
/// parent** — this function is also called while the parent has `&mut WindowState` borrowed
/// (`TabControl::forget_press`), so the marker is erased directly with
/// [`split_drop_overlay::hide`], which does not look at `WindowState`.
///
/// [`split_drop_overlay::hide`]: crate::presentation::components::split_drop_overlay::hide
pub(crate) fn abandon_cross_drag(state: &mut TabState) {
    if let Some(cross) = state.drag.as_mut().and_then(|d| d.cross.take()) {
        super::send_cross_leave(cross.bar);
    }
    if let Some(drag) = state.drag.as_mut()
        && std::mem::take(&mut drag.split)
    {
        crate::presentation::components::split_drop_overlay::hide();
    }
}

/// The drop target when a tab grabbed from the opposite pane is over `pt` (client coordinates of
/// this tab bar) (#1417). Over the + button it is a duplicate; elsewhere on the tab bar it is the
/// destination slot of a move.
///
/// **Over a chevron (the left/right buttons of horizontal scrolling, #1257) it is `None`.** The
/// chevrons stand outside `viewport_left..viewport_right` of a tab bar where the tabs do not fit,
/// so unless they are rejected here, an insertion position in front of or behind an invisible tab
/// would be computed.
pub(crate) fn cross_drop_target(state: &TabState, pt: POINT) -> Option<TabDropTarget> {
    if pt.x < 0 || pt.x >= state.client_width {
        return None;
    }
    if hits_new_tab_button(state, pt) {
        return Some(TabDropTarget::NewTab);
    }
    if pt.x < state.geometry.viewport_left || pt.x >= state.geometry.viewport_right {
        return None;
    }
    Some(TabDropTarget::Slot(drag::cross_drop_slot(
        &state.layouts,
        pt.x,
    )))
}

/// `NFTB_TAB_DRAG_OVER` (#1417). Finds the drop target and redraws the marker only when it
/// changes.
pub(crate) fn on_cross_drag_over(
    state: &mut TabState,
    window: HWND,
    pt: POINT,
) -> Option<TabDropTarget> {
    let target = cross_drop_target(state, pt);
    set_cross_drop_hint(state, window, target);
    target
}

/// `NFTB_TAB_DRAG_LEAVE` (#1417). Dismisses the marker.
pub(crate) fn on_cross_drag_leave(state: &mut TabState, window: HWND) {
    set_cross_drop_hint(state, window, None);
}

fn set_cross_drop_hint(state: &mut TabState, window: HWND, hint: Option<TabDropTarget>) {
    if state.cross_drop_hint == hint {
        return;
    }
    state.cross_drop_hint = hint;
    if !window.0.is_null() {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
        }
    }
}

/// Commits the drag reorder and returns the notification to send to the parent. `None` if the
/// position does not change.
///
/// The bar **does not perform the reorder itself**; it only hands the drop target to the parent.
/// The real order lives on the [`Pane::tabs`](crate::presentation::components::pane::Pane::tabs)
/// side, and the parent swaps both the model and this bar at once with
/// [`move_tab`](crate::presentation::components::specs::TabControlOperation::move_tab). Touching
/// items here would apply the same swap twice (unlike selection, it is not idempotent).
///
/// As with [`select_tab`], it is kept separate from sending — the parent reads and writes this bar
/// inside this notification.
fn finish_drag(state: &mut TabState, window: HWND, drag: TabDrag) -> Option<AppMessage> {
    let target = drag::drop_index(&state.layouts, drag.index, drag.dx, &state.geometry);
    // Regardless of the drop target, erase the translation of the grabbed tab.
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
    }

    if target == drag.index {
        return None;
    }
    let ctrl_id = unsafe { GetWindowLongPtrW(window, GWLP_ID) } as i32;
    Some(AppMessage::TabReordered {
        pane_index: ctrl_id_to_pane_idx(ctrl_id),
        from_index: drag.index,
        to_index: target,
    })
}

/// WM_MBUTTONUP handler. Closes a tab with the middle button.
/// The tab to close on a middle click. `None` if there is nothing to close.
///
/// The judgment is the same [`tab_at`] as for press and hover. It is the common gate that keeps an
/// **invisible tab** from being closed over the tab bar's attachments or outside the viewport, and
/// since a middle click cannot be taken back, it matters all the more.
pub(crate) fn close_target(state: &TabState, pt: POINT) -> Option<usize> {
    tab_at(state, pt)
}

pub(crate) unsafe fn handle_mbutton_up(state: &TabState, window: HWND, lparam: LPARAM) -> LRESULT {
    unsafe {
        let pt = lparam_to_point(lparam);
        let tab_idx = close_target(state, pt);
        if let Some(idx) = tab_idx
            && let Ok(parent) = GetParent(window)
        {
            let ctrl_id = GetWindowLongPtrW(window, GWLP_ID) as i32;
            let pane_idx = ctrl_id_to_pane_idx(ctrl_id);
            send_app_message(
                parent,
                AppMessage::CloseTab {
                    pane_index: pane_idx,
                    tab_index: idx,
                },
            );
        }
        LRESULT(0)
    }
}

/// Selects the tab at `index` and returns the notification to send to the parent.
///
/// It is **kept separate from sending ([`send_to_parent`])** because the notification is sent to
/// the parent synchronously and the parent reads this bar back inside it (swapping the tab
/// contents). This lets the state borrow be released before sending. Switching from assistive
/// technology ([`accessible`](super::accessible)) uses this split.
pub(crate) fn select_tab(state: &mut TabState, window: HWND, index: usize) -> AppMessage {
    state.selected_index = Some(index);
    // If a tab cut off at an edge is selected, scroll until it is fully visible (#1257).
    scroll::set_scroll(
        state,
        state.scroll_x + scroll::into_view_delta(&state.layouts, &state.geometry, index),
    );
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
    }
    let ctrl_id = unsafe { GetWindowLongPtrW(window, GWLP_ID) } as i32;
    AppMessage::TabSelected {
        pane_index: ctrl_id_to_pane_idx(ctrl_id),
        tab_index: index,
    }
}

/// WM_MOUSEWHEEL handler. Scrolls the tab bar sideways (#1257).
///
/// The wheel goes to the window that has focus, but this bar does not take focus. Redirecting the
/// destination only when the cursor is over the tab bar is done on the message loop side
/// ([`retarget_wheel`](super::retarget_wheel)), so by the time we get here it is settled that "the
/// wheel was turned over the bar".
pub(crate) unsafe fn handle_mouse_wheel(
    state: &mut TabState,
    window: HWND,
    wparam: WPARAM,
) -> LRESULT {
    let wheel = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
    let (delta, accum) = scroll::wheel_delta(wheel, state.wheel_accum, state.dpi);
    state.wheel_accum = accum;
    if scroll::set_scroll(state, state.scroll_x + delta) {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
        }
    }
    LRESULT(0)
}

/// Sends a notification to the parent. Does nothing if there is no parent.
pub(crate) fn send_to_parent(window: HWND, message: AppMessage) {
    if let Ok(parent) = unsafe { GetParent(window) } {
        send_app_message(parent, message);
    }
}

pub(crate) fn ctrl_id_to_pane_idx(ctrl_id: i32) -> usize {
    if ctrl_id == crate::presentation::constants::id::TAB_CONTROL_1 {
        0
    } else {
        1
    }
}

pub(crate) fn lparam_to_point(lparam: LPARAM) -> POINT {
    POINT {
        x: (lparam.0 & 0xFFFF) as i16 as i32,
        y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::components::tab_control::state::TabLayout;
    use windows::Win32::Foundation::RECT;

    /// A state with 3 tabs of width 100 laid out over [0,300) and a tab bar width of 400.
    ///
    /// The tab bar is made wide so that the + button (#679) does not overlap the tab strip — if
    /// narrow, the + clamped to the right end would cover the last tab, and the test's hit-test
    /// intent would be unreadable.
    fn strip_of_three(selected: usize) -> TabState {
        let layouts = (0..3)
            .map(|i| {
                let rect = RECT {
                    left: i * 100,
                    top: 0,
                    right: i * 100 + 100,
                    bottom: 32,
                };
                TabLayout {
                    tab_rect: rect,
                    icon_rect: rect,
                    text_rect: rect,
                    close_btn_rect: rect,
                }
            })
            .collect();
        TabState {
            client_width: 400,
            layouts,
            items: (0..3)
                .map(|_| super::super::state::TabItem {
                    caption: String::new(),
                    icon: None,
                    loading: false,
                    locked: false,
                    color: None,
                })
                .collect(),
            geometry: super::super::scroll::StripGeometry {
                viewport_left: 0,
                viewport_right: 400,
                overflow: false,
                max_scroll: 0,
            },
            selected_index: Some(selected),
            ..Default::default()
        }
    }

    fn pt(x: i32) -> POINT {
        POINT { x, y: 16 }
    }

    /// The × rectangle of a locked tab (#1395) is not hit. The × is not shown
    /// ([`draw_tab`](super::renderer::draw_tab)), so with a plain rectangle test an invisible ×
    /// would count as pressed.
    #[test]
    fn locked_tab_close_button_not_hit() {
        let mut state = strip_of_three(0);
        // Lock tab 1 ([100,200)).
        state.items[1].locked = true;

        let close_rect_center = pt(150);
        assert!(
            !hits_close_button(&state, 1, close_rect_center),
            "the × of a locked tab is not hit"
        );
        assert!(
            hits_close_button(&state, 0, pt(50)),
            "control: the × of an unlocked tab is hit"
        );
    }

    /// It switches only over another tab. **The selected tab is excluded** — besides having
    /// nothing to switch to, this is itself the brake that "once switched it never fires again
    /// there" (#1498).
    #[test]
    fn hover_switch_targets_another_tab_but_not_the_selected_one() {
        let state = strip_of_three(0);
        assert_eq!(hover_switch_target(&state, pt(150)), Some(1));
        assert_eq!(hover_switch_target(&state, pt(250)), Some(2));
        assert_eq!(
            hover_switch_target(&state, pt(50)),
            None,
            "does not switch on the selected tab"
        );
    }

    /// The judgment goes through the tab bar's only hit test, [`tab_at`] (8.0). It does not switch
    /// over the + button or in the margin to the right of the tab strip. Giving this its own hit
    /// test would let misses recur once per entry point.
    #[test]
    fn hover_switch_ignores_the_bar_furniture_and_the_empty_space() {
        let state = strip_of_three(0);
        // The + button is to the right of the last tab ([300+gap, …]). Its center is not a tab.
        let button = new_tab_button::rect_for(
            &state.layouts,
            &state.geometry,
            state.client_width,
            state.dpi,
        );
        let center = (button.left + button.right) / 2;
        assert_eq!(
            hover_switch_target(&state, pt(center)),
            None,
            "over the + button"
        );
        assert_eq!(
            hover_switch_target(&state, pt(390)),
            None,
            "margin with no tab"
        );
    }

    /// A tab that went outside the viewport by horizontal scrolling is "not a tab" (the rule of
    /// #1257 is carried over as is). A gate so that a drag alone cannot switch to an invisible tab.
    #[test]
    fn hover_switch_does_not_reach_a_tab_outside_the_viewport() {
        let mut state = strip_of_three(2);
        // Narrow the viewport to [120,400) and put the first tab [0,100) outside the viewport
        // (behind the left chevron).
        state.geometry = super::super::scroll::StripGeometry {
            viewport_left: 120,
            viewport_right: 400,
            overflow: true,
            max_scroll: 200,
        };
        assert_eq!(
            hover_switch_target(&state, pt(50)),
            None,
            "tab outside the viewport"
        );
        assert_eq!(
            hover_switch_target(&state, pt(150)),
            Some(1),
            "tab inside the viewport"
        );
    }

    /// Re-arm the timer only when the dwelling target changes (#1498).
    ///
    /// Re-arming while staying on the same tab makes `SetTimer` restart the count, and as long as
    /// the pointer jitters it **never fires**. Conversely, if it changed but is not re-armed, the
    /// switch happens on the previous tab's clock.
    #[test]
    fn the_switch_timer_is_rearmed_only_when_the_hovered_tab_changes() {
        let cases: &[(Option<usize>, Option<usize>, bool, &str)] = &[
            (None, Some(1), true, "entered the tab bar"),
            (Some(1), Some(1), false, "stays on the same tab"),
            (Some(1), Some(2), true, "moved to the next tab"),
            (Some(1), None, true, "left the tabs (+ button / margin)"),
            (None, None, false, "stays outside the tabs"),
        ];
        for (current, target, expected, why) in cases {
            assert_eq!(rearms_switch_timer(*current, *target), *expected, "{why}");
        }
    }

    /// Following of `NFTB_DRAG_OVER`. It is a dummy HWND, so the OS timer is not touched and only
    /// the state moves.
    #[test]
    fn dragging_across_the_strip_follows_the_hovered_tab() {
        let mut state = strip_of_three(0);
        let window = HWND(std::ptr::null_mut());

        on_drag_over(&mut state, window, pt(150));
        assert_eq!(state.drag_hover_tab, Some(1));
        assert!(state.drag_switch_timer, "starts counting the dwell");

        on_drag_over(&mut state, window, pt(160));
        assert_eq!(
            state.drag_hover_tab,
            Some(1),
            "movement within the same tab"
        );
        assert!(state.drag_switch_timer);

        on_drag_over(&mut state, window, pt(250));
        assert_eq!(state.drag_hover_tab, Some(2), "moved to the next tab");

        on_drag_over(&mut state, window, pt(50));
        assert_eq!(state.drag_hover_tab, None, "stops over the selected tab");
        assert!(!state.drag_switch_timer, "stops counting");
    }

    /// The "destination of the direct drop" (#1730) that `NFTB_DRAG_OVER` returns is distinct from
    /// the auto-switch target.
    ///
    /// **It also returns the selected tab** — dropping onto what is visible is a meaningful
    /// operation, and if it is meaningless the destination's gatekeeper (`Redundant` of
    /// `evaluate_drop`) shows the prohibition cursor. Rejecting it here would leave a gap where
    /// only the currently visible folder cannot be dropped onto. The hit test itself is the same as
    /// `tab_at`, so the + button, the margin and outside the viewport remain "not a tab".
    #[test]
    fn dragging_across_the_strip_reports_the_tab_under_the_pointer() {
        let mut state = strip_of_three(0);
        let window = HWND(std::ptr::null_mut());

        assert_eq!(on_drag_over(&mut state, window, pt(150)), Some(1));
        assert_eq!(
            on_drag_over(&mut state, window, pt(50)),
            Some(0),
            "the selected tab is also a destination (it is just not an auto-switch target)"
        );
        assert_eq!(
            state.drag_hover_tab, None,
            "auto-switch still does not count on the selected tab, as before"
        );
        assert_eq!(
            on_drag_over(&mut state, window, pt(390)),
            None,
            "a margin with no tab is not a destination"
        );
    }

    /// When the pointer leaves the tab bar / drops (`NFTB_DRAG_LEAVE`), the dwell is dismissed.
    /// During an OLE drag `WM_MOUSELEAVE` does not arrive, so unless it is dismissed here the timer
    /// and the hover both remain.
    #[test]
    fn leaving_the_bar_stops_the_switch_timer() {
        let mut state = strip_of_three(0);
        let window = HWND(std::ptr::null_mut());

        on_drag_over(&mut state, window, pt(150));
        assert!(state.drag_switch_timer);

        on_drag_leave(&mut state, window);
        assert_eq!(state.drag_hover_tab, None);
        assert!(!state.drag_switch_timer);
    }

    /// Firing is one shot. `SetTimer` is periodic, so once the dwelling target is taken out, the
    /// timer is dismissed — otherwise the tab would keep switching every 700ms while the dwell
    /// continues.
    #[test]
    fn firing_the_switch_consumes_the_hovered_tab() {
        let mut state = strip_of_three(0);
        let window = HWND(std::ptr::null_mut());

        on_drag_over(&mut state, window, pt(150));
        let message = take_drag_switch_message(&mut state, window);
        assert!(
            matches!(
                message,
                Some(AppMessage::TabDragHoverSwitch { tab_index: 1, .. })
            ),
            "hands the parent the switch to the tab that was dwelt on"
        );
        assert_eq!(state.drag_hover_tab, None);
        assert!(!state.drag_switch_timer);

        assert!(
            take_drag_switch_message(&mut state, window).is_none(),
            "firing after it was taken out sends nothing"
        );
    }

    /// If **the layout moved** after arming the timer, it does not fire for that index (review P2).
    ///
    /// Caption updates (`set_item_text`), resizes and DPI changes do not add or remove tabs, so
    /// they do not pass through `forget_press`, and with the pointer still the next `DragOver`
    /// does not come either. Trusting only the index would switch to **a tab that is not under the
    /// cursor**. It looks up the point that was dwelt on again to check, and if it has shifted, the
    /// count restarts as dwelling at that point.
    #[test]
    fn a_layout_shift_under_a_still_pointer_does_not_switch_to_the_old_index() {
        let mut state = strip_of_three(0);
        let window = HWND(std::ptr::null_mut());

        // x=150 is over tab 1. Start dwelling here.
        on_drag_over(&mut state, window, pt(150));
        assert_eq!(state.drag_hover_tab, Some(1));

        // The first tab's caption grew and the layout shifted 100 to the right = under x=150 is
        // now tab 0.
        for layout in &mut state.layouts[1..] {
            layout.tab_rect.left += 100;
            layout.tab_rect.right += 100;
        }
        state.layouts[0].tab_rect.right += 100;

        assert!(
            take_drag_switch_message(&mut state, window).is_none(),
            "does not switch to where it shifted (the selected tab 0)"
        );
        assert_eq!(
            state.drag_hover_tab, None,
            "that point is no longer a switch target, so no recount happens either"
        );

        // If it shifted to another tab, the count restarts as dwelling at that point (waiting 700ms
        // at the new position switches).
        let mut state = strip_of_three(0);
        on_drag_over(&mut state, window, pt(150));
        for layout in &mut state.layouts {
            layout.tab_rect.left -= 100;
            layout.tab_rect.right -= 100;
        }
        assert!(
            take_drag_switch_message(&mut state, window).is_none(),
            "does not fire for the old index"
        );
        assert_eq!(
            state.drag_hover_tab,
            Some(2),
            "recounts as dwelling on the tab now at that point"
        );
        assert!(state.drag_switch_timer);
    }

    /// When the layout shifts, **the highlight is looked up again too** (review P3).
    ///
    /// The premise for reaching this branch is a still pointer, so we cannot count on the next
    /// `NFTB_DRAG_OVER` self-correcting. Left alone, the switch to another tab would be counted
    /// while the pre-shift tab stays lit.
    #[test]
    fn a_layout_shift_moves_the_highlight_with_the_dwell() {
        let window = HWND(std::ptr::null_mut());
        // (layout shift width, expected highlight, why)
        let cases: &[(i32, Option<TabHoverTarget>, &str)] = &[
            (
                -100,
                Some(TabHoverTarget::Tab(2)),
                "shifted to the next tab (matches where the switch is recounted)",
            ),
            (
                100,
                Some(TabHoverTarget::Tab(0)),
                "shifted to the selected tab (not a switch target, but the pointed tab lights up)",
            ),
            (
                -10_000,
                None,
                "the whole tab strip went outside the viewport (no tab is pointed at)",
            ),
        ];
        for (dx, expected, why) in cases {
            let mut state = strip_of_three(0);
            on_drag_over(&mut state, window, pt(150));
            assert_eq!(state.hover.target(), Some(TabHoverTarget::Tab(1)));

            for layout in &mut state.layouts {
                layout.tab_rect.left += dx;
                layout.tab_rect.right += dx;
            }
            let _ = take_drag_switch_message(&mut state, window);

            assert_eq!(state.hover.target(), *expected, "{why}");
        }
    }
}
