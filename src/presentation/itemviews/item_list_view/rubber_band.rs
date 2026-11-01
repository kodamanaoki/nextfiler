//! The rubber band (drag rectangle) selection of `ItemListView` (#838).
//!
//! Pressing the left button in the margin and dragging stretches a selection rectangle, and the
//! items that intersect the rectangle are selected (equivalent to Explorer / KDE Dolphin). It is
//! common to List / Grid; the geometry is handled by [`Layouter::indices_in_rect`] and reflecting
//! it into the selection set by [`ItemListController::on_rubber_band`], so this file holds only the
//! Win32-side state transitions (start decision, capture, following, edge autoscroll,
//! commit/abort).
//!
//! The split from internal D&D (#587, [`dnd`](super::dnd)) is decided by the press position. On a
//! row it is D&D; in the margin where there is no row it is the rubber band. Both wait for
//! `DragDetect` to pass the threshold before starting, so releasing before the threshold remains a
//! plain click as before (in the margin, it clears the selection).

use super::*;
use crate::presentation::itemviews::layouter::rect_from_points;
use crate::presentation::itemviews::selection_manager::SelectionSnapshot;

/// The progress state of the rubber band (#838). When inactive, `active` is `None`.
#[derive(Default)]
pub(super) struct RubberBand {
    pub active: Option<ActiveBand>,
}

/// The rectangle in progress. Mind how the coordinate systems are handled (see the field docs
/// below).
pub(super) struct ActiveBand {
    /// The anchor's x (client coordinates). This view has no horizontal scrolling, so it is not
    /// affected by scrolling.
    anchor_x: i32,
    /// The anchor's y (**content coordinates**, with just below the header as 0). So that the
    /// grabbed position stays fixed relative to the items even when the content moves due to edge
    /// autoscroll, it is held with the scroll amount folded in. Converting back to client
    /// coordinates is [`Self::anchor_client_y`].
    anchor_content_y: i32,
    /// The most recent cursor position (client coordinates). Kept because the autoscroll tick uses
    /// it too.
    cur: POINT,
    /// `Some` only with Ctrl held (additive). Adds the rectangle on top of the selection and checks
    /// at the moment the drag started.
    base: Option<SelectionSnapshot>,
    /// The full selection state at the start, to restore on abort (Esc / capture loss).
    restore: SelectionSnapshot,
    /// The version number of the ordering at the start ([`SelectionManager::structure_epoch`]).
    ///
    /// `base` / `restore` hold **display indexes**, so the moment rows are inserted, deleted or
    /// reordered during the drag (applying a watcher's differential update, replacing the list,
    /// sorting), they point at different items. The live selection is remapped by stable ID, so
    /// only this copy goes out of step. When the version number changes, the drag is cut off with
    /// [`discard`] (so that the side that changes the structure is not given the responsibility to
    /// "remember the rubber band", it is detected not by enumerating routes but by this value,
    /// which `set_count` / `remap` always advance).
    structure_epoch: u64,
    /// The autoscroll direction for edge hover (`-1` = up / `+1` = down / `0` = stopped).
    /// `AUTOSCROLL_TIMER_ID` is re-armed only at the moment the direction changes.
    autoscroll_dir: i32,
}

impl ActiveBand {
    /// The anchor's client y. Restored from the current scroll amount.
    fn anchor_client_y(&self, state: &ViewState) -> i32 {
        self.anchor_content_y + state.metrics.header_height - state.layouter.scroll_offset()
    }
}

/// Whether this view has a rubber band in progress.
pub(super) fn is_active(state: &ViewState) -> bool {
    state.rubber.active.is_some()
}

/// Returns whether `(x, y)` is a margin where the rubber band can start.
///
/// Only List / Grid are targets (the tree is a single-selection view, so it has no rectangle
/// selection). On a row (including the checkbox and `..`) and the header area are excluded. In the
/// Details view, the margin to the right of the column widths is picked up as a margin here because
/// [`Layouter::hit_test`] returns `None` for it.
pub(super) fn can_start(state: &ViewState, x: i32, y: i32) -> bool {
    if !matches!(state.mode, ViewMode::List | ViewMode::Grid) {
        return false;
    }
    if y < state.metrics.header_height {
        return false;
    }
    state.layouter.hit_test(x, y).is_none()
}

/// Starts the rubber band. Call it after `DragDetect` has confirmed the threshold was passed.
///
/// If `ctrl` is true, it starts in a mode that **adds** to the selection at the start (items that
/// leave the rectangle return to their state at the start). If false, it replaces the selection
/// with the contents of the rectangle.
pub(super) fn begin(hwnd: HWND, x: i32, y: i32, ctrl: bool) {
    {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        let snapshot = state.selection.snapshot();
        state.rubber.active = Some(ActiveBand {
            anchor_x: x,
            anchor_content_y: y - state.metrics.header_height + state.layouter.scroll_offset(),
            cur: POINT { x, y },
            base: ctrl.then(|| snapshot.clone()),
            restore: snapshot,
            structure_epoch: state.selection.structure_epoch(),
            autoscroll_dir: 0,
        });
    }
    // The key filter (`keyboard::navigation`) resolves Esc before the view's `WM_KEYDOWN`, so
    // "Esc during a drag does not show the exit confirmation" is conveyed through a process global
    // (the same mechanism as #587).
    set_rubber_band_in_progress(true);
    unsafe {
        SetCapture(hwnd);
    }
    // Build the first rectangle from **the current cursor position, not the press point**.
    // `DragDetect` waits until the cursor passes the threshold before returning, so at this point
    // the cursor has already moved away from the press point. If the press point were used, a
    // release right after passing the threshold (when the following `WM_MOUSEMOVE` never arrives
    // even once) would commit a 1px rectangle and miss the rows actually crossed.
    let (cx, cy) = cursor_client(hwnd).unwrap_or((x, y));
    on_mouse_move(hwnd, cx, cy);
}

/// Returns the current cursor position in this view's client coordinates. `None` if it cannot be
/// obtained.
fn cursor_client(hwnd: HWND) -> Option<(i32, i32)> {
    let mut pt = POINT::default();
    unsafe {
        if GetCursorPos(&mut pt).is_err() || ScreenToClient(hwnd, &mut pt).0 == 0 {
            return None;
        }
    }
    Some((pt.x, pt.y))
}

/// The Win32-side cleanup done **after** releasing the borrow of `ViewState` (#838).
///
/// A hand-off so that the timer API and capture release are not called while borrowed. In
/// particular, `ReleaseCapture` **synchronously sends `WM_CAPTURECHANGED`**, so calling it while
/// holding `&mut ViewState` would make the handler create a second mutable reference to the same
/// state through `state_mut`.
#[derive(PartialEq, Eq, Clone, Copy)]
enum Post {
    /// Do nothing.
    Nothing,
    /// Entered the edge: arm the autoscroll timer.
    StartScroll,
    /// Left the edge: stop the autoscroll timer.
    StopScroll,
    /// The drag was discarded: stop the timer, release the capture, repaint.
    Discarded,
}

/// Executes a [`Post`]. Call it after leaving the borrow scope.
fn run_post(hwnd: HWND, post: Post) {
    unsafe {
        match post {
            Post::Nothing => {}
            Post::StartScroll => {
                SetTimer(
                    Some(hwnd),
                    AUTOSCROLL_TIMER_ID,
                    AUTOSCROLL_INTERVAL_MS,
                    None,
                );
            }
            Post::StopScroll => {
                let _ = KillTimer(Some(hwnd), AUTOSCROLL_TIMER_ID);
            }
            Post::Discarded => {
                let _ = KillTimer(Some(hwnd), AUTOSCROLL_TIMER_ID);
                // The induced `WM_CAPTURECHANGED`→[`cancel`] is a no-op since `active` is already
                // `None`.
                let _ = ReleaseCapture();
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
            }
        }
    }
}

/// Mouse movement during the drag. Updates the rectangle, reflects it in the selection, and runs
/// autoscroll at the edges.
pub(super) fn on_mouse_move(hwnd: HWND, x: i32, y: i32) {
    let post = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        // The direction decision looks at the whole view (scroll amount, dimensions), so do it
        // before taking `active` mutably.
        let dir = edge_scroll_dir(state, y);
        let Some(band) = state.rubber.active.as_mut() else {
            return;
        };
        band.cur = POINT { x, y };
        let prev_dir = std::mem::replace(&mut band.autoscroll_dir, dir);
        // If discarded, do not arm the timer (otherwise only the shared timer would keep running
        // with no `active`).
        if apply(hwnd, state) {
            Post::Discarded
        } else if dir != 0 && dir != prev_dir {
            Post::StartScroll
        } else if dir == 0 && prev_dir != 0 {
            Post::StopScroll
        } else {
            Post::Nothing
        }
    };
    run_post(hwnd, post);
}

/// Returns `true` if the firing of `AUTOSCROLL_TIMER_ID` was handled as the rubber band. If none is
/// in progress it returns `false`, and the caller passes it on to the D&D autoscroll
/// ([`dnd::on_autoscroll_tick`]).
pub(super) fn on_autoscroll_tick(hwnd: HWND) -> bool {
    let post = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return false;
        };
        let Some(dir) = state.rubber.active.as_ref().map(|b| b.autoscroll_dir) else {
            return false;
        };
        if dir == 0 {
            return true; // In a rubber band but away from the edge (the timer stops on the next move).
        }
        let cmd = if dir < 0 {
            SB_LINEUP.0 as u32
        } else {
            SB_LINEDOWN.0 as u32
        };
        handle_vscroll(hwnd, state, cmd);
        // The content moved, i.e. the rectangle stretches relative to the anchor (fixed in content
        // coordinates). The cursor has not moved, so `cur` is used as is.
        if apply(hwnd, state) {
            Post::Discarded
        } else {
            Post::Nothing
        }
    };
    run_post(hwnd, post);
    // Treat it as scroll activity, the same as normal scrolling, and put it on the role resolution
    // pause/resume.
    on_scroll_activity(hwnd);
    true
}

/// Rebuilds the selection from the current rectangle and requests a repaint.
///
/// If the list's ordering changed during the drag, it drops `active` and returns `true` (= it was
/// discarded). The Win32-side cleanup (stopping the timer, releasing the capture) is done by the
/// caller with [`run_post`] after releasing the borrow.
fn apply(hwnd: HWND, state: &mut ViewState) -> bool {
    // If the ordering changed, `base` / `restore` from here on already point at different items.
    if take_if_list_changed(state) {
        return true;
    }
    let Some(band) = state.rubber.active.as_ref() else {
        return false;
    };
    let rect = rect_from_points(
        (band.anchor_x, band.anchor_client_y(state)),
        (band.cur.x, band.cur.y),
    );
    // For a large rectangle the intersecting indexes grow up to the item count (the set is rebuilt
    // on every move). What is proportional to the item count is only the range the rectangle
    // actually covers; the whole list is not scanned.
    let indices = state.layouter.indices_in_rect(rect);
    let base = band.base.clone();
    // Even when no model is set (right after the list is replaced, for example), stretch and draw
    // the rectangle. The selection cannot change, but returning here would skip the repaint and
    // look like "the drag does not respond".
    if let Some(model) = state.model.as_deref() {
        ItemListController::on_rubber_band(&mut state.selection, model, &indices, base.as_ref());
    }
    // **Do not use the return value (the changed items, #1695); always invalidate the whole
    // surface.** The rectangle itself has moved from its position in the previous frame, so a stale
    // trail remains even in a frame where not a single selection changed. If this were narrowed to
    // "only the changed items", it would break in a way where the rectangle does not stretch only
    // while the selection does not change (the same reason `scroll_shift` forbids pixel shifting
    // during a rubber band).
    //
    // `InvalidateRect` only queues `WM_PAINT` and does not re-enter, so it is safe even while
    // borrowed.
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
    }
    false
}

/// Commits the drag (`WM_LBUTTONUP`). The selection is left as is. `(x, y)` is the release
/// position (client coordinates).
pub(super) fn finish(hwnd: HWND, x: i32, y: i32) {
    if unsafe { state_mut(hwnd) }.is_none_or(|s| s.rubber.active.is_none()) {
        return;
    }
    // Reflect the release position last, then wind down. Because there are cases, such as a release
    // right after `DragDetect`, where not a single following `WM_MOUSEMOVE` has been received (the
    // counterpart of the first reflection in `begin`).
    on_mouse_move(hwnd, x, y);
    stop_autoscroll(hwnd);
    // `ReleaseCapture` induces `WM_CAPTURECHANGED`→[`cancel`], so wind down the state first
    // (`cancel` is a no-op if `active` is `None`).
    if let Some(state) = unsafe { state_mut(hwnd) } {
        state.rubber.active = None;
    }
    set_rubber_band_in_progress(false);
    unsafe {
        let _ = ReleaseCapture();
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
    }
}

/// Aborts the drag (Esc / capture loss). Returns to the selection and focus at the start. Does
/// nothing if none is in progress (safe even if executed twice through re-entry caused by
/// `ReleaseCapture`).
pub(super) fn cancel(hwnd: HWND) {
    // `WM_CAPTURECHANGED` also arrives when a D&D ends, so **confirm one is in progress before
    // touching the timer**. If it were stopped first, `AUTOSCROLL_TIMER_ID`, which is shared with
    // the rubber band, would be stopped from the side during D&D autoscroll.
    let was_active = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        match state.rubber.active.take() {
            Some(band) => {
                // Do not restore after the ordering has changed (the copy holds old display
                // indexes, so it would select and check different items). The live selection has
                // already been remapped by stable ID, so leaving it as is is correct.
                if band.structure_epoch == state.selection.structure_epoch() {
                    state.selection.restore(&band.restore);
                }
                true
            }
            None => false,
        }
    };
    if !was_active {
        return;
    }
    set_rubber_band_in_progress(false);
    // Stop the timer after releasing the borrow. Do not call `ReleaseCapture` here: this function
    // comes either after the capture was lost (`WM_CAPTURECHANGED`) or from an Esc where the caller
    // has already released it, so releasing here could drop the capture of **whoever took the
    // capture**.
    stop_autoscroll(hwnd);
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
    }
}

/// Drops `active` if the list's ordering changed during the drag (#838). Returns `true` if dropped.
///
/// **It does not touch the current selection.** The live selection has already been remapped by
/// stable ID and is correct; only `base` / `restore` (copies of the display indexes at the start)
/// are out of step, and restoring or adding here would select and check items the user has not
/// seen (checked items become targets of copy and delete as they are).
///
/// Here it **only drops the state** and does not touch Win32. Stopping the timer and releasing the
/// capture are done by the caller with [`run_post`] after releasing the borrow
/// (`Post::Discarded`).
fn take_if_list_changed(state: &mut ViewState) -> bool {
    let changed = state
        .rubber
        .active
        .as_ref()
        .is_some_and(|b| b.structure_epoch != state.selection.structure_epoch());
    if changed {
        state.rubber.active = None;
        set_rubber_band_in_progress(false);
    }
    changed
}

/// Stops the autoscroll timer. Called from both commit and abort.
fn stop_autoscroll(hwnd: HWND) {
    unsafe {
        let _ = KillTimer(Some(hwnd), AUTOSCROLL_TIMER_ID);
    }
}

/// The selection rectangle for drawing (client coordinates). `None` if none is in progress.
pub(super) fn band_rect(state: &ViewState) -> Option<Rect> {
    let band = state.rubber.active.as_ref()?;
    Some(rect_from_points(
        (band.anchor_x, band.anchor_client_y(state)),
        (band.cur.x, band.cur.y),
    ))
}

/// The autoscroll direction for a client Y coordinate (`-1` = up / `+1` = down / `0` = stopped).
/// The band width is one row.
///
/// Unlike the same-named decision on the [`dnd`](super::dnd) side, it **treats coordinates outside
/// the view as the edge too**. The rubber band captures the mouse, and scrolling should continue
/// even when the drag is pulled outside the view (on the D&D side, coordinates only arrive for the
/// view directly under the cursor, so this difference does not affect behavior).
fn edge_scroll_dir(state: &ViewState, y: i32) -> i32 {
    if state.layouter.max_scroll_offset() <= 0 {
        return 0;
    }
    let header = state.metrics.header_height;
    let edge = state.metrics.row_height.max(16);
    let bottom = state.viewport_height;
    if y < header + edge {
        -1
    } else if y > bottom - edge {
        1
    } else {
        0
    }
}
