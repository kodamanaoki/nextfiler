//! The internal D&D protocol of `ItemListView` (#587), and the auto-scroll and spring-loaded
//! navigation during a drag (#590 / #902).
//!
//! Both the source side (holding the mouse capture, tracking the target view under the cursor,
//! confirming the drop) and the target side (receiving `ILVM_DRAG_OVER` / `ILVM_DRAG_LEAVE`,
//! deciding the drop target highlight, auto-scroll on hovering at an edge, auto-expansion / screen
//! transition on dwelling over a folder) are gathered here. Local sources hand over to an OLE drag
//! with `CF_HDROP`, and non-local ones with their own lazily rendered `IDataObject` (#597); only
//! when neither can be created does it fall to the manual internal D&D.
//!
//! The process-global drag progress flag and cursor (`DRAG_IN_PROGRESS` / `DRAG_CURSOR`) and the
//! entry points for external D&D ([`send_external_drag_over`](super::send_external_drag_over),
//! etc.) stay on the parent module side. `wnd_proc` calls the `pub(super)` handlers.

use super::*;
use crate::presentation::components::specs::DragStartPlan;

/// The target of the spring-loaded navigation that fires on a drag dwelling (#590 / #902). Found
/// from under the cursor on `ILVM_DRAG_OVER`, and `SPRING_TIMER_ID` is re-armed every time it
/// changes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SpringTarget {
    /// Expands a collapsed folder row of the tree (#590). The value is the display index.
    TreeExpand(usize),
    /// Navigates the screen to a folder row of List/Grid (including `..`) (#902). The value is the
    /// display index.
    ListNavigate(usize),
}

/// The progress state of internal / external D&D (#587/#588/#590). Gathers into one place the
/// fields used in both roles, the drag source (mouse capture, target view tracking, drop
/// confirmation, pending right drag) and the drop target (highlight, auto-scroll on hovering at an
/// edge, spring-loaded navigation). Pulling it out of `ViewState` lets #838 (rubber band
/// rectangle selection) add state here without colliding with the drag state.
#[derive(Default)]
pub(super) struct DndState {
    /// Whether this view is in progress as the drag source of an internal D&D (#587). While `true`
    /// it holds the mouse capture and routes `WM_MOUSEMOVE`/`WM_LBUTTONUP` to the drag handling.
    pub dragging: bool,
    /// The note of the marks (#1394) that the manual internal D&D took at its start.
    /// `finish_drag`/`cancel_drag` clean it up (discarded if nothing was carried. #2463).
    pub mark_capture: Option<CaptureUndo>,
    /// The target view to which `ILVM_DRAG_OVER` was last sent during the drag (used only on the
    /// source side). Tracking so that, when the target changes, `ILVM_DRAG_LEAVE` is sent to the
    /// old target to clear the highlight.
    pub last_over_view: Option<HWND>,
    /// The drop target highlight this view is receiving (set and drawn on the target side).
    pub drop_highlight: DropHighlight,
    /// The drop confirmation information (#587). Confirmed on `WM_LBUTTONUP`, and the parent takes
    /// it with `take_pending_drop`.
    pub pending_drop: Option<PendingDrop>,
    /// The direction of auto-scroll on hovering at an edge (#590). `-1` = up / `+1` = down / `0` =
    /// stopped. Updated on `ILVM_DRAG_OVER`, and scrolls one row at a time when
    /// `AUTOSCROLL_TIMER_ID` fires. Used on the target side.
    pub autoscroll_dir: i32,
    /// The last drag-over position (client coordinates), for recomputing the highlight when the
    /// auto-scroll fires. Makes the row under the cursor follow even if the contents move by
    /// scrolling.
    pub drag_over_pt: POINT,
    /// The target the spring-loading timer is aiming at (#590 tree expansion / #902 list
    /// navigation). The timer is re-armed every time the target changes on `ILVM_DRAG_OVER`.
    /// Executed when `SPRING_TIMER_ID` fires.
    pub spring_target: Option<SpringTarget>,
    /// Whether re-arming is stopped after the list's spring transition (#902) fired. The navigation
    /// is asynchronous (an enumeration job), so without this it would fire repeatedly over **the
    /// stale list from before the navigation** and dive into an unintended level. Released by
    /// [`ItemListView::set_model`](super::ItemListView::set_model) (= the destination's list
    /// arrived) and by `ILVM_DRAG_LEAVE`.
    pub spring_disarmed: bool,
    /// The display index of the destination of the spring transition (#902). Set when
    /// `SPRING_TIMER_ID` fires, and the parent takes it with `take_pending_spring` on receiving
    /// `ILVN_SPRING_NAVIGATE`.
    pub pending_spring: Option<usize>,
    /// Whether the latest drag-over position was droppable (#590). Auto-scroll runs regardless of
    /// whether a drop is possible, but the highlight is shown only when it is, so this is consulted
    /// when recomputing the highlight during scrolling.
    pub drag_over_droppable: bool,
    /// The pending state of a right-button drag (#590). `WM_RBUTTONDOWN` sets `(start screen
    /// coordinates, grabbed row)` and calls `SetCapture`; `WM_MOUSEMOVE` starts the right drag if
    /// the threshold is exceeded; `WM_RBUTTONUP` with no movement goes to an ordinary right click
    /// (the context menu). `DragDetect` is for the left button only, so detection is done by
    /// ourselves.
    pub rdrag: Option<(POINT, usize)>,
}

/// Decides whether `(x, y)` is a drag start candidate row, and returns the display index of the
/// target. On the checkbox / expand toggle glyph, `..`, and outside a row are out of scope
/// (`None`).
pub(super) fn drag_candidate_index(state: &ViewState, x: i32, y: i32) -> Option<usize> {
    let index = state.layouter.hit_test(x, y)?;
    if state.mode == ViewMode::Tree {
        if input::click_in_expander(state, index, x, y) {
            return None;
        }
    } else if input::click_in_checkbox(state, index, x, y) {
        return None;
    }
    let is_parent = state
        .model
        .as_deref()
        .and_then(|m| m.data(index))
        .is_some_and(|r| r.name == "..");
    if is_parent { None } else { Some(index) }
}

/// Takes out the parent's (main window's) `WindowState` via `GWLP_USERDATA` and hands it to the
/// closure together with the parent HWND. The same access route as `drop_effect_for`.
fn with_window_state<R>(view: HWND, f: impl FnOnce(HWND, &mut WindowState) -> R) -> Option<R> {
    unsafe {
        let parent = GetParent(view).ok()?;
        let state = (GetWindowLongPtrW(parent, GWLP_USERDATA) as *mut WindowState).as_mut()?;
        Some(f(parent, state))
    }
}

/// The drag start point. Discards the frozen drag source left by the spring transition (#902), and
/// if the grabbed node is a pin of the tree, arms the reordering (#1899).
///
/// **Both are decided anew here each time a drag starts.** If the value of the previous drag
/// remained, the freeze would transfer a different file, and the arming would turn a drag from the
/// outside into a reorder.
///
/// If `allow_pinned_reorder` is false, it does not arm and disarms. The right-button drag (#590) is
/// that case: it shows a copy / move / shortcut menu on the drop — reordering has no such three
/// choices, so to avoid showing "an item that can be pressed but does nothing", the whole gesture
/// is left to the conventional transfer.
///
/// The return value is the cancel handle of the note of the previous marks (#1394). If the drag did
/// not start, [`try_begin_external_drag`] cancels the note with it (#2448). `None` if no note was
/// taken (from the tree, or the state cannot be found).
fn begin_drag_source(view: HWND, allow_pinned_reorder: bool) -> Option<CaptureUndo> {
    with_window_state(view, |_parent, state| {
        // A drag from the list is also an operation that takes the marks as its target, so note the
        // previous marks (#1394). The tree also passes here through the same `ItemListView` (tree
        // mode), but what it carries is nodes of the tree, not the marks of the list, so it does
        // not note them — noting would make an operation that does not use marks crush the previous
        // generation.
        let from_tree = state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .is_some_and(|tv| tv.get_handle() == view);
        let undo = (!from_tree).then(|| MarkMemoryController::capture(state));
        FileOperationController::clear_drag_source(state);
        if allow_pinned_reorder {
            FileOperationController::arm_pinned_drag(state, view);
        } else {
            FileOperationController::disarm_pinned_drag(state);
        }
        undo
    })
    .flatten()
}

/// Whether the row being grabbed now is a pin of the tree (= a row whose drag means reordering)
/// (#1899).
///
/// The `DragDetect` branch of `WM_LBUTTONDOWN` has already selected the grabbed row alone, so this
/// is exactly the same derivation as the arming ([`begin_drag_source`]) = it reads the view's
/// selected node.
pub(super) fn grabbed_pinned_row(view: HWND) -> bool {
    with_window_state(view, |_parent, state| {
        FileOperationController::is_pinned_row_selected(state, view)
    })
    .unwrap_or(false)
}

/// The end of a drag. Disarms the arming of pin reordering (#1899).
fn disarm_pinned_drag(view: HWND) {
    with_window_state(view, |_parent, state| {
        FileOperationController::disarm_pinned_drag(state);
    });
}

/// Attempts a NextFiler → external drag (#589 / #597). A local source starts `DoDragDrop` (modal)
/// with the shell-made `IDataObject` via `CF_HDROP`, and a non-local one (cloud / archive) with its
/// own lazily rendered `IDataObject`, and has the OS / the registered `IDropTarget` dispatch drops
/// to both the outside and the inside. If an external move is confirmed, the source is deleted
/// (local = permanent deletion / cloud = a delete job). `true` if an OLE drag was performed,
/// `false` if nothing could be done (the caller falls back to the manual internal D&D).
///
/// **A drag that did not start, or ended without carrying anything, does not leave the note of the
/// previous marks (#1394)** (#2448 / #2463). The note must be taken before the marks change in the
/// modal drop, so it is taken first, and discarded if the drag did not start (`false`) or started
/// but carried nothing (Esc, no drop target, a cancel of the right menu of our own drop target). A
/// right drag that did not start ends there doing nothing, and a left drag has the following manual
/// internal D&D's [`begin_drag`] note it again.
pub(super) fn try_begin_external_drag(hwnd: HWND, right: bool) -> bool {
    // The start of a new drag. Discard the frozen source left by the previous drag (#902), and arm
    // the pin reordering (#1899).
    let mark_capture = begin_drag_source(hwnd, !right);
    let outcome = run_external_drag(hwnd, right);
    let started = !matches!(outcome, ExternalDragOutcome::NotStarted);
    if started {
        // The OLE drag (`SHDoDragDrop`) is modal, so by the time we return here the drop is
        // already done = the end of the drag. **Do not disarm on `false`** — the drag continues by
        // falling back to the manual internal D&D (which `finish_drag`/`cancel_drag` disarm).
        disarm_pinned_drag(hwnd);
    }
    if let Some(undo) = mark_capture {
        with_window_state(hwnd, |_parent, state| {
            settle_mark_capture(state, outcome.keeps_mark_capture(), undo);
        });
    }
    started
}

/// Cleanup of the note of the marks (#1394) taken by [`begin_drag_source`]. `keep` is "whether to
/// keep this note as the previous marks". If the drag carried something, keep it; if it did not
/// start or ended without carrying anything, discard it and return to the previous generation
/// (#2448 / #2463).
fn settle_mark_capture(state: &mut WindowState, keep: bool, undo: CaptureUndo) {
    if !keep {
        undo.revert(state);
    }
}

/// The result of [`run_external_drag`].
#[derive(Clone, Copy, Debug)]
enum ExternalDragOutcome {
    /// The OLE drag could not be started (the caller falls back to the manual internal D&D).
    NotStarted,
    /// The OLE drag was performed. `transferred` is whether it carried something.
    Started { transferred: bool },
}

impl ExternalDragOutcome {
    /// Whether to keep the note of the marks (#1394) taken at the drag start as the previous marks.
    /// Kept only when it started and carried something (#2448 / #2463). For a left drag that did
    /// not start, the following manual internal D&D notes it again.
    fn keeps_mark_capture(self) -> bool {
        matches!(self, Self::Started { transferred: true })
    }
}

/// The body of [`try_begin_external_drag`] (the part excluding the management of arming).
fn run_external_drag(hwnd: HWND, right: bool) -> ExternalDragOutcome {
    // How to carry (and the effects allowed as the drag source) is decided from the selection
    // (#2447. The root of a synced folder allows only copy and link). The judgment is gathered in
    // `drag_start_plan`, and this only follows it.
    let Some(plan) = with_window_state(hwnd, |_p, state| {
        FileOperationController::drag_start_plan(state)
    }) else {
        return ExternalDragOutcome::NotStarted;
    };
    match plan {
        DragStartPlan::Manual => return ExternalDragOutcome::NotStarted,
        // Local source: start the shell-made IDataObject with `CF_HDROP` (physical paths) (#589).
        DragStartPlan::Local { paths, ok_effects } => {
            // If it could not be started (the shell-made `IDataObject` cannot be built, e.g. items
            // with different parent folders are mixed), go to the manual internal D&D with `false`.
            // Better than silently doing nothing.
            let Some(outcome) = crate::presentation::itemviews::drag_source::run_file_drag(
                hwnd, &paths, right, ok_effects,
            ) else {
                return ExternalDragOutcome::NotStarted;
            };
            if outcome.delete_source {
                FileOperationController::remove_moved_out_sources(&paths);
            }
            return ExternalDragOutcome::Started {
                transferred: outcome.transferred,
            };
        }
        DragStartPlan::Virtual => {}
    }

    // Non-local source (cloud / archive): start the lazily rendered own IDataObject (#597). A drop
    // onto an internal pane is recognized by ExternalDropTarget as originating from our own
    // instance and joins the cross-FS transfer. **The collection of the entry list is not awaited
    // here** (#1521). The recursive enumeration of a selection that includes folders runs in the
    // background, and the drop target's thread waits for it when a descriptor is requested.
    // Therefore it no longer falls to the manual internal D&D here because of an enumeration
    // failure (the failure is conveyed by a toast).
    if let Some((main_hwnd, Some((fs, entries, items)))) =
        with_window_state(hwnd, |parent, state| {
            (
                parent,
                FileOperationController::drag_source_virtual_entries(state, parent),
            )
        })
    {
        // move_sources (top-level) are the deletion targets when an external move completes. For an
        // asynchronous transfer, EndOperation posts AppMessage::VirtualMoveDelete, and for the
        // synchronous fallback **the targets of the return value** are submitted here. The return
        // value is narrowed to "the top-levels that may be deleted" — an item whose links below it
        // were omitted was not fully carried, so it is not included (#1535). Do not restore and
        // pass the `items` at hand.
        let fallback_fs = fs.clone();
        let outcome = crate::presentation::itemviews::virtual_data_object::run_virtual_file_drag(
            main_hwnd, fs, entries, items, right,
        );
        let moved_out = outcome.delete_targets;
        if !moved_out.is_empty() {
            with_window_state(hwnd, |parent, state| {
                FileOperationController::submit_virtual_move_delete(
                    state,
                    parent,
                    fallback_fs,
                    moved_out,
                );
            });
        }
        return ExternalDragOutcome::Started {
            transferred: outcome.transferred,
        };
    }

    ExternalDragOutcome::NotStarted
}

/// Called while a right-button drag is pending (the state set by `WM_RBUTTONDOWN`), and starts the
/// right drag if the threshold is exceeded (#590). `SHDoDragDrop` is confirmed by the release of
/// the right button, and the drop target shows a copy / move / shortcut menu. A non-local source
/// also right-drags with the lazily rendered own `IDataObject` (#597). If it could not start (there
/// is no item that can be carried, or the data object cannot be built) or it started but carried
/// nothing, nothing is done, and the note of the marks (#1394) is not left either (#2448 / #2463).
pub(super) fn maybe_begin_right_drag(hwnd: HWND) {
    let Some((start, grabbed)) = (unsafe { state_mut(hwnd) }).and_then(|s| s.dnd.rdrag) else {
        return;
    };
    let mut cur = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut cur);
    }
    if !exceeds_drag_threshold(start, cur) {
        return;
    }
    // Threshold exceeded: release the pending state, fix the payload and release the capture, then
    // start the right drag (modal).
    if let Some(state) = unsafe { state_mut(hwnd) } {
        state.dnd.rdrag = None;
        if !state.selection.has_any_checked() {
            state.selection.select_single(grabbed);
        }
    }
    unsafe {
        let _ = ReleaseCapture();
    }
    let _ = try_begin_external_drag(hwnd, true);
}

/// Whether the move from screen coordinates `start` to `cur` exceeded the system's drag start
/// threshold (`SM_CXDRAG`/`SM_CYDRAG`).
fn exceeds_drag_threshold(start: POINT, cur: POINT) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXDRAG, SM_CYDRAG};
    let cx = unsafe { GetSystemMetrics(SM_CXDRAG) }.max(1);
    let cy = unsafe { GetSystemMetrics(SM_CYDRAG) }.max(1);
    (cur.x - start.x).abs() >= cx || (cur.y - start.y).abs() >= cy
}

/// Starts an internal D&D. If the check set is empty, selects the grabbed row `grabbed` alone to
/// fix the payload (plan A: follows the existing vocabulary "check set = operation target" while
/// making a single drag of an unchecked row work). Captures the mouse and enters the drag state.
pub(super) fn begin_drag(hwnd: HWND, grabbed: usize) {
    // The start of a new drag. Always discard the frozen source left by the previous drag (#902),
    // and arm the pin reordering (#1899) (if `try_begin_external_drag` returned false and fell here
    // it is called twice, but it is idempotent). The note of the marks (#1394) is carried over to
    // the end (`finish_drag`/`cancel_drag`) and discarded if nothing was carried (#2463).
    let mark_capture = begin_drag_source(hwnd, true);
    {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            // The view's state cannot be found, so the drag cannot start. Nothing is carried, so
            // discard the note.
            if let Some(undo) = mark_capture {
                with_window_state(hwnd, |_p, state| settle_mark_capture(state, false, undo));
            }
            return;
        };
        if !state.selection.has_any_checked() {
            state.selection.select_single(grabbed);
        }
        // The note of the previous drag is always taken out by `finish_drag`/`cancel_drag` (only
        // those two lower `dragging`), so none remains here.
        debug_assert!(state.dnd.mark_capture.is_none());
        state.dnd.mark_capture = mark_capture;
        state.dnd.dragging = true;
        state.dnd.last_over_view = None;
        state.dnd.drop_highlight = DropHighlight::None;
    }
    set_drag_in_progress(true);
    unsafe {
        SetCapture(hwnd);
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
    }
    // As the documentation recommends, set the cursor at the moment the drag starts (WM_SETCURSOR
    // does not arrive during capture, so it is updated by WM_MOUSEMOVE afterwards). Right after the
    // start, the move cursor is shown provisionally, and on the first WM_MOUSEMOVE it is updated
    // to the correct cursor linked to whether a drop is possible.
    apply_drag_cursor(hwnd, Some(DropEffectKind::Move));
}

/// Mouse movement during a drag. Determines the view under the cursor and updates the highlight
/// update message and the cursor. `mk` is the wparam of `WM_MOUSEMOVE` (modifier key bits).
pub(super) fn on_drag_move(hwnd: HWND, mk: usize) {
    let ctrl = mk & MK_CONTROL_BIT != 0;
    let shift = mk & MK_SHIFT_BIT != 0;
    let mut screen = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut screen);
    }
    // Find the view under the cursor (regardless of whether a drop is possible) and the actual drop
    // effect there (linked to whether a drop is possible). When the effect is invalid (None), show
    // no highlight and use the forbidden cursor.
    let target = drop_view_at(screen);
    let (effect, client): (Option<DropEffectKind>, Option<POINT>) = match target {
        Some(t) => {
            let mut c = screen;
            unsafe {
                let _ = ScreenToClient(t, &mut c);
            }
            (drop_effect_for(hwnd, t, c.x, c.y, ctrl, shift), Some(c))
        }
        None => (None, None),
    };

    // When the target view (the view under the cursor regardless of whether a drop is possible)
    // changes, clear the old target's highlight and auto-scroll / expansion timers.
    let prev = unsafe { state_mut(hwnd) }.and_then(|s| s.dnd.last_over_view);
    if prev != target {
        if let Some(p) = prev {
            unsafe {
                SendMessageW(p, ILVM_DRAG_LEAVE, None, None);
            }
        }
        if let Some(state) = unsafe { state_mut(hwnd) } {
            state.dnd.last_over_view = target;
        }
    }
    // As long as the cursor is over a view, notify the drag position every time with the
    // possibility flag (wparam). This keeps the auto-scroll at the edge going regardless of whether
    // a drop is possible, and only the highlight and auto-expansion are switched by it (#590).
    if let (Some(t), Some(c)) = (target, client) {
        let droppable = effect.is_some();
        unsafe {
            SendMessageW(
                t,
                ILVM_DRAG_OVER,
                Some(WPARAM(droppable as usize)),
                Some(LPARAM(pack_point(c.x, c.y))),
            );
        }
    }

    apply_drag_cursor(hwnd, effect);
}

/// Takes the `WindowState` from the source view's parent (the main window) and determines the
/// actual drop effect at the coordinates on the target view (#587 cursor linked to whether a drop
/// is possible). `Some(Copy/Move)` = can be submitted, `None` = cannot. As with
/// `key_event_filter`, it refers to the `WindowState` via `GWLP_USERDATA`.
fn drop_effect_for(
    source: HWND,
    target: HWND,
    x: i32,
    y: i32,
    ctrl: bool,
    shift: bool,
) -> Option<DropEffectKind> {
    let parent = unsafe { GetParent(source) }.ok()?;
    let state = unsafe { (GetWindowLongPtrW(parent, GWLP_USERDATA) as *mut WindowState).as_mut() }?;
    FileOperationController::drop_effect_at(
        state,
        DropDestination::View { view: target, x, y },
        ctrl,
        shift,
    )
}

/// Confirms the drop. Saves the confirmation information, folds up the drag state, and after
/// clearing the highlight and restoring the cursor notifies the parent with `ILVN_DROP`. `mk` is
/// the wparam of `WM_LBUTTONUP` (modifier key bits).
pub(super) fn finish_drag(hwnd: HWND, mk: usize) {
    let mut screen = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut screen);
    }
    let target = drop_view_at(screen);
    let effect = drag_effect_from_modifiers(mk);
    let prev = unsafe { state_mut(hwnd) }.and_then(|s| s.dnd.last_over_view);

    // ReleaseCapture triggers `WM_CAPTURECHANGED`→`cancel_drag`, so fold up the state first
    // (`cancel_drag` becomes a no-op with `dragging=false`).
    let mut notify = false;
    let mut mark_capture = None;
    if let Some(state) = unsafe { state_mut(hwnd) } {
        mark_capture = state.dnd.mark_capture.take();
        if let Some(t) = target {
            let mut c = screen;
            unsafe {
                let _ = ScreenToClient(t, &mut c);
            }
            state.dnd.pending_drop = Some(PendingDrop {
                target: DropDestination::View {
                    view: t,
                    x: c.x,
                    y: c.y,
                },
                effect,
            });
            notify = true;
        }
        state.dnd.dragging = false;
        state.dnd.last_over_view = None;
        state.dnd.drop_highlight = DropHighlight::None;
    }
    set_drag_in_progress(false);
    set_global_drag_cursor(None);
    if let Some(p) = prev {
        unsafe {
            SendMessageW(p, ILVM_DRAG_LEAVE, None, None);
        }
    }
    set_default_cursor();
    unsafe {
        let _ = ReleaseCapture();
    }
    // Keep the note of the previous marks only when accepted (LRESULT 1). A drop with no drop
    // target, or one that was silently ignored, carried nothing, so discard it (#2463).
    let accepted = notify && notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_DROP).0 != 0;
    if let Some(undo) = mark_capture {
        with_window_state(hwnd, |_p, state| settle_mark_capture(state, accepted, undo));
    }
    // The end of the drag. `notify_parent` is a `SendMessage`, so by the time we get here the drop
    // handling (including reordering) is already done (#1899).
    disarm_pinned_drag(hwnd);
}

/// Aborts the drag (capture lost, Esc). Folds up the state and restores the highlight / cursor.
/// Does nothing unless `dragging` (safe even if executed twice by a re-entry caused by
/// `ReleaseCapture`).
pub(super) fn cancel_drag(hwnd: HWND) {
    let prev = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        if !state.dnd.dragging {
            return;
        }
        let prev = state.dnd.last_over_view;
        state.dnd.dragging = false;
        state.dnd.last_over_view = None;
        state.dnd.drop_highlight = DropHighlight::None;
        (prev, state.dnd.mark_capture.take())
    };
    let (prev, mark_capture) = prev;
    set_drag_in_progress(false);
    set_global_drag_cursor(None);
    if let Some(p) = prev {
        unsafe {
            SendMessageW(p, ILVM_DRAG_LEAVE, None, None);
        }
    }
    set_default_cursor();
    // It ended without carrying anything, so discard the note of the previous marks (#2463).
    if let Some(undo) = mark_capture {
        with_window_state(hwnd, |_p, state| settle_mark_capture(state, false, undo));
    }
    // The end of the drag (Esc, capture lost). Paths that did not reach a drop also disarm here —
    // if the disarming were missed, the next external drag would turn into a reorder (#1899).
    disarm_pinned_drag(hwnd);
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
    }
}

/// Returns the HWND of the window under the screen coordinates if it is a NextFiler item view.
fn drop_view_at(screen: POINT) -> Option<HWND> {
    let hwnd = unsafe { WindowFromPoint(screen) };
    if hwnd.0.is_null() || !is_item_list_view(hwnd) {
        None
    } else {
        Some(hwnd)
    }
}

/// Decides the D&D operation kind from the modifier key bits (`MK_CONTROL`/`MK_SHIFT`). It uses
/// the same priority as the cursor possibility check of `drop_effect_at` (Ctrl+Shift = creating a
/// shortcut takes top priority) to prevent a mismatch between the confirmation and the display
/// during the drag (#590).
fn drag_effect_from_modifiers(mk: usize) -> DropEffectKind {
    let ctrl = mk & MK_CONTROL_BIT != 0;
    let shift = mk & MK_SHIFT_BIT != 0;
    if ctrl && shift {
        DropEffectKind::Link
    } else if ctrl {
        DropEffectKind::Copy
    } else if shift {
        DropEffectKind::Move
    } else {
        DropEffectKind::Default
    }
}

/// Packs client coordinates into an `LPARAM` (`MAKELPARAM`).
pub(super) fn pack_point(x: i32, y: i32) -> isize {
    (((y as u16 as u32) << 16) | (x as u16 as u32)) as i32 as isize
}

/// Decides this view's drop target highlight from the coordinates. List: folder row → `Row`,
/// file / margin → `View` (the current directory). Tree: node row → `Row`, outside a node →
/// `None`.
fn compute_drop_highlight(state: &ViewState, x: i32, y: i32) -> DropHighlight {
    match state.mode {
        // List/Grid (#535) is the content pane. Folder → Row, file / margin → View (the current
        // directory).
        ViewMode::List | ViewMode::Grid => match list_folder_index_at(state, x, y) {
            Some(i) => DropHighlight::Row(i),
            None => DropHighlight::View,
        },
        ViewMode::Tree => match state.layouter.hit_test(x, y) {
            Some(i) => DropHighlight::Row(i),
            None => DropHighlight::None,
        },
    }
}

/// If the client coordinates `(x, y)` of List/Grid are a folder item, its display index (`..`
/// excluded, #535).
pub(super) fn list_folder_index_at(state: &ViewState, x: i32, y: i32) -> Option<usize> {
    if !matches!(state.mode, ViewMode::List | ViewMode::Grid) {
        return None;
    }
    let index = state.layouter.hit_test(x, y)?;
    let roles = state.model.as_deref()?.data(index)?;
    if roles.is_dir && roles.name != ".." {
        Some(index)
    } else {
        None
    }
}

/// For a reorder within the pinned section (#1899), the highlight is an **insertion line**, not a
/// frame around the row.
///
/// The view does not know "whether what was grabbed is a pin" (it exists only in the arming of
/// `WindowState`), so the decision is asked of exactly the same predicate as the accept/reject
/// decision and the submission (`pinned_insertion_row`).
///
/// **Call it before borrowing `ViewState`.** It passes through the tree's own `state_mut` inside,
/// so calling it while holding a borrow would make a double `&mut` to the same `ViewState`.
fn pinned_insertion_at(view: HWND, x: i32, y: i32) -> Option<DropHighlight> {
    with_window_state(view, |_parent, state| {
        FileOperationController::pinned_insertion_row(state, view, x, y)
    })
    .flatten()
    .map(|(row, below)| DropHighlight::Insertion { row, below })
}

/// The node handle at the Tree's client coordinates `(x, y)`.
pub(super) fn tree_node_at(state: &ViewState, x: i32, y: i32) -> Option<usize> {
    if state.mode != ViewMode::Tree {
        return None;
    }
    let index = state.layouter.hit_test(x, y)?;
    state
        .model
        .as_deref()
        .and_then(|m| m.as_tree())
        .and_then(|t| t.node_at_visible(index))
}

// ============================================================
// Auto-scroll and spring-loaded navigation during a drag (#590 / #902)
// ============================================================

/// The handling when the target view receives `ILVM_DRAG_OVER`. The auto-scroll on hovering at the
/// view edge is driven regardless of whether a drop is possible (so that even a margin with
/// `droppable=false` can scroll without stopping at the edge, #590), and the highlight and the
/// spring-loaded navigation are done only when `droppable`. The timer API is called after the
/// `ViewState` borrow is released.
pub(super) fn on_drag_over_target(hwnd: HWND, x: i32, y: i32, droppable: bool) {
    // Pin reordering (#1899) reads `WindowState`, so find it before borrowing `ViewState`.
    let insertion = pinned_insertion_at(hwnd, x, y);
    let (start_scroll, stop_scroll, expand_changed, has_candidate) = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        let hl = if droppable {
            insertion.unwrap_or_else(|| compute_drop_highlight(state, x, y))
        } else {
            DropHighlight::None
        };
        if state.dnd.drop_highlight != hl {
            state.dnd.drop_highlight = hl;
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
            }
        }
        state.dnd.drag_over_pt = POINT { x, y };
        state.dnd.drag_over_droppable = droppable;

        // The auto-scroll direction of hovering at an edge. The timer is re-armed only at the
        // moment the direction changes (while dwelling it is not re-armed and fires continuously).
        // Evaluated regardless of whether a drop is possible.
        let prev_dir = state.dnd.autoscroll_dir;
        let dir = edge_scroll_dir(state, y);
        state.dnd.autoscroll_dir = dir;
        let start_scroll = dir != 0 && dir != prev_dir;
        let stop_scroll = dir == 0 && prev_dir != 0;

        // The spring candidate (only when a drop is possible). Reset the timer when the candidate
        // changes. While the insertion line is shown, stop the spring expansion (#590) (#1899). If
        // the hovered pin were expanded in the middle of a reorder, the rows would shift under the
        // cursor and the intended position could no longer be hit.
        let candidate = spring_candidate_if_armed(state, x, y, droppable && insertion.is_none());
        let changed = candidate != state.dnd.spring_target;
        state.dnd.spring_target = candidate;
        (start_scroll, stop_scroll, changed, candidate.is_some())
    };

    unsafe {
        if start_scroll {
            SetTimer(
                Some(hwnd),
                AUTOSCROLL_TIMER_ID,
                AUTOSCROLL_INTERVAL_MS,
                None,
            );
        } else if stop_scroll {
            let _ = KillTimer(Some(hwnd), AUTOSCROLL_TIMER_ID);
        }
        if has_candidate {
            if expand_changed {
                SetTimer(Some(hwnd), SPRING_TIMER_ID, SPRING_DELAY_MS, None);
            }
        } else {
            let _ = KillTimer(Some(hwnd), SPRING_TIMER_ID);
        }
    }
}

/// If the client Y coordinate is in the band at the top / bottom edge of the view, returns the
/// auto-scroll direction (`-1` = up / `+1` = down). `0` if no scrolling is needed (the contents
/// fit) or it is outside the band. The band width is one row.
fn edge_scroll_dir(state: &ViewState, y: i32) -> i32 {
    if state.layouter.max_scroll_offset() <= 0 {
        return 0;
    }
    let header = state.metrics.header_height;
    let edge = state.metrics.row_height.max(16);
    let bottom = state.viewport_height;
    if y >= header && y < header + edge {
        -1
    } else if y > bottom - edge && y <= bottom {
        1
    } else {
        0
    }
}

/// The spring-loaded navigation candidate at client coordinates `(x, y)` (#590 / #902). It is
/// responsible only for the hit test and fetching the roles, and leaves the decision itself to the
/// pure function [`spring_target_for`]. Both `ILVM_DRAG_OVER` and the auto-scroll tick pass through
/// this one route.
fn spring_candidate_if_armed(
    state: &ViewState,
    x: i32,
    y: i32,
    droppable: bool,
) -> Option<SpringTarget> {
    let armed = droppable && !state.dnd.spring_disarmed;
    let index = state.layouter.hit_test(x, y)?;
    let roles = state.model.as_deref()?.data(index)?;
    spring_target_for(state.mode, armed, index, &roles)
}

/// Decides the spring-loaded navigation target from the row roles and the view mode (#590 / #902).
///
/// The Tree makes only node rows that are "collapsed and expandable" targets for expansion
/// (already expanded ones and leaves are `None`). List/Grid make folder rows navigation targets and
/// **include `..` too** — without it, springing could only dive deeper and there would be no way
/// back without aborting the drag (the tree has no such hole because the parent node is visible).
/// Archive rows have `is_dir` false, so they are out of scope (read-only and meaningless as a
/// destination).
///
/// `armed` is whether a drop is possible (`droppable`) and it is re-armed
/// ([`DndState::spring_disarmed`] is false). This one argument expresses that no expansion or
/// navigation happens at a position where a drop is impossible, and that it does not fire
/// repeatedly over the stale list right after a spring transition.
fn spring_target_for(
    mode: ViewMode,
    armed: bool,
    index: usize,
    roles: &crate::application::item_model::ItemRoles,
) -> Option<SpringTarget> {
    if !armed {
        return None;
    }
    match mode {
        ViewMode::Tree => {
            (roles.expandable && !roles.expanded).then_some(SpringTarget::TreeExpand(index))
        }
        ViewMode::List | ViewMode::Grid => {
            roles.is_dir.then_some(SpringTarget::ListNavigate(index))
        }
    }
}

/// The auto-scroll timer fires. Scrolls one row according to the direction, and makes the
/// highlight and the auto-expansion target follow to under the cursor.
pub(super) fn on_autoscroll_tick(hwnd: HWND) {
    let (pt, droppable) = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        if state.dnd.autoscroll_dir == 0 {
            return;
        }
        let cmd = if state.dnd.autoscroll_dir < 0 {
            SB_LINEUP.0 as u32
        } else {
            SB_LINEDOWN.0 as u32
        };
        handle_vscroll(hwnd, state, cmd);
        (state.dnd.drag_over_pt, state.dnd.drag_over_droppable)
    };
    // Pin reordering (#1899) reads `WindowState`, so find it outside the `ViewState` borrow. Find
    // it **after** the contents moved by scrolling (the rows shift by one).
    let insertion = droppable
        .then(|| pinned_insertion_at(hwnd, pt.x, pt.y))
        .flatten();
    let (expand_changed, has_candidate) = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        // The contents moved, so update the highlight and the auto-expansion target to the row
        // under the fixed cursor position (only when a drop is possible. This prevents the
        // highlight and expansion from happening while scrolling over an impossible margin). While
        // scrolling, the row under the cursor changes at every tick, so when the target changes the
        // auto-expansion timer is re-armed, to prevent expanding an old row that the cursor has
        // left.
        if droppable {
            state.dnd.drop_highlight =
                insertion.unwrap_or_else(|| compute_drop_highlight(state, pt.x, pt.y));
        }
        // While the insertion line is shown, stop the spring expansion (for the same reason as
        // `on_drag_over_target`, #1899).
        let candidate =
            spring_candidate_if_armed(state, pt.x, pt.y, droppable && insertion.is_none());
        let changed = candidate != state.dnd.spring_target;
        state.dnd.spring_target = candidate;
        (changed, candidate.is_some())
    };
    unsafe {
        if has_candidate {
            if expand_changed {
                SetTimer(Some(hwnd), SPRING_TIMER_ID, SPRING_DELAY_MS, None);
            }
        } else {
            let _ = KillTimer(Some(hwnd), SPRING_TIMER_ID);
        }
    }
    // Treat auto-scroll as scroll activity just like ordinary scrolling, and put it on the pause /
    // resume of role resolution (`ILVN_SCROLL_BEGIN`/`END`). This prevents submission /
    // cancellation from running every 80 ms, and resumes after it stops via `SCROLL_END_TIMER`
    // (after the borrow is released).
    on_scroll_activity(hwnd);
}

/// The spring-loading timer fires (only once).
///
/// For the tree (#590), if the target is still a collapsed folder it is expanded, and the parent is
/// notified of the lazy-load request for the children and the re-following of the tree watch. For
/// List/Grid (#902), if the target is still a folder row the destination is set pending and
/// `ILVN_SPRING_NAVIGATE` is sent to the parent (the navigation itself is driven by the parent).
/// Both notify after releasing the borrow.
pub(super) fn on_spring_tick(hwnd: HWND) {
    let _ = unsafe { KillTimer(Some(hwnd), SPRING_TIMER_ID) };
    let fired = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        let Some(target) = state.dnd.spring_target.take() else {
            return;
        };
        match target {
            SpringTarget::TreeExpand(index) => {
                let still = state
                    .model
                    .as_deref()
                    .and_then(|m| m.data(index))
                    .is_some_and(|r| r.expandable && !r.expanded);
                if !still {
                    return;
                }
                input::on_tree_toggle(hwnd, state, index, false);
                SpringTarget::TreeExpand(index)
            }
            SpringTarget::ListNavigate(index) => {
                // The list may have been swapped since the timer was armed, so check that the
                // target is still a folder row before handing it to the parent.
                let still = state
                    .model
                    .as_deref()
                    .and_then(|m| m.data(index))
                    .is_some_and(|r| r.is_dir);
                if !still {
                    return;
                }
                state.dnd.pending_spring = Some(index);
                // Do not re-arm until the destination's list arrives (`set_model`). The only guard
                // against firing repeatedly over the stale list.
                state.dnd.spring_disarmed = true;
                SpringTarget::ListNavigate(index)
            }
        }
    };
    match fired {
        SpringTarget::TreeExpand(_) => {
            notify_expand_if_pending(hwnd);
            notify_tree_expansion_changed_if_pending(hwnd);
        }
        SpringTarget::ListNavigate(_) => {
            notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_SPRING_NAVIGATE);
        }
    }
}

/// Takes out the display index of the destination of the spring transition (#902) (cleared when
/// taken out).
pub(super) fn take_pending_spring(state: &mut ViewState) -> Option<usize> {
    state.dnd.pending_spring.take()
}

/// Applies the drag cursor corresponding to the drop effect and keeps it in the view. An `effect`
/// of `None` means a drop is impossible. `SetCursor(None)` removes the cursor, so always fall back
/// to the arrow.
fn apply_drag_cursor(hwnd: HWND, effect: Option<DropEffectKind>) {
    let size = drag_cursor_size(hwnd);
    let cursor =
        drag_cursor_for(effect, size).or_else(|| unsafe { LoadCursorW(None, IDC_ARROW) }.ok());
    let Some(cursor) = cursor else {
        return;
    };
    unsafe {
        SetCursor(Some(cursor));
    }
    set_global_drag_cursor(Some(cursor));
}

/// Returns to the default arrow cursor.
fn set_default_cursor() {
    let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.ok();
    unsafe {
        SetCursor(arrow);
    }
}

// The Windows standard drag cursors (`ole32.dll` resources). The same look as Explorer.
// 2=Drag (move: arrow + dotted frame) / 3=Drag Copy (copy: arrow + frame + "+") /
// 4=Drag Link (link: arrow + frame + curved arrow). For "not allowed" the stock IDC_NO is used.
const OLE_CURSOR_MOVE: u16 = 2;
const OLE_CURSOR_COPY: u16 = 3;
const OLE_CURSOR_LINK: u16 = 4;

/// The D&D cursor corresponding to the drop effect. It uses the real Windows standard drag cursors
/// (`ole32.dll`) to look the same as Explorer. Only when they cannot be loaded does it fall back to
/// the self-made composite cursor / the stock one.
///
/// `IDC_ARROW` is not used as the fallback for move because the stock arrow is not displayed during
/// a drag (it cannot be told from the ordinary pointer and looks as if it "vanished") (#587).
fn drag_cursor_for(effect: Option<DropEffectKind>, size: i32) -> Option<HCURSOR> {
    match effect {
        // Not allowed: the ole32 version blurs at high DPI (there is no high-resolution resource),
        // so use the stock IDC_NO, which is DPI-aware and sharp (the same circle-slash look).
        None => unsafe { LoadCursorW(None, IDC_NO) }.ok(),
        Some(DropEffectKind::Copy) => load_ole_cursor(OLE_CURSOR_COPY, size)
            .or_else(|| badge_cursor(true))
            .or_else(|| unsafe { LoadCursorW(None, IDC_ARROW) }.ok()),
        // Creating a shortcut (#590) and assigning a tag (#1770) are neither a copy nor a move, so
        // both use the link picture (the same as what the OS shows on the OLE route). The composite
        // fallback has none for link, so it falls to the frame-only badge, the same as move.
        Some(DropEffectKind::Link) => load_ole_cursor(OLE_CURSOR_LINK, size)
            .or_else(|| badge_cursor(false))
            .or_else(|| unsafe { LoadCursorW(None, IDC_ARROW) }.ok()),
        Some(_) => load_ole_cursor(OLE_CURSOR_MOVE, size)
            .or_else(|| badge_cursor(false))
            .or_else(|| unsafe { LoadCursorW(None, IDC_ARROW) }.ok()),
    }
}

/// The side of the cursor (px) corresponding to the window's DPI. Made the same size as the
/// standard cursor.
fn drag_cursor_size(hwnd: HWND) -> i32 {
    use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
    use windows::Win32::UI::WindowsAndMessaging::SM_CXCURSOR;
    let s = unsafe { GetSystemMetricsForDpi(SM_CXCURSOR, current_dpi(hwnd)) };
    if s > 0 { s } else { 32 }
}

/// Loads the drag cursor resource of `ole32.dll` at `size` px (resident if OLE is initialized).
/// `None` on failure.
///
/// Passes `LoadImageW` an explicit DPI-aware size (the same dimensions as the standard cursor) and
/// lets it choose the best resource for that resolution. `LoadCursorW` and `LR_DEFAULTSIZE` give
/// the base / a different size and blur at high DPI or come out too large, so they are not used
/// (#587). `LR_SHARED` makes it a shared handle (no leak even if called every time).
fn load_ole_cursor(id: u16, size: i32) -> Option<HCURSOR> {
    use windows::Win32::UI::WindowsAndMessaging::{IMAGE_CURSOR, LR_SHARED, LoadImageW};
    unsafe {
        let module =
            windows::Win32::System::LibraryLoader::GetModuleHandleW(w!("ole32.dll")).ok()?;
        let h = LoadImageW(
            Some(HINSTANCE(module.0)),
            PCWSTR(id as usize as *const u16),
            IMAGE_CURSOR,
            size,
            size,
            LR_SHARED,
        )
        .ok()?;
        Some(HCURSOR(h.0))
    }
}

/// Gets the drag cursor with a badge. `with_plus=true` is copy (arrow + frame + "+"), `false` is
/// move (arrow + frame). It is composed on the first call and cached thread-locally. `None` on
/// failure.
fn badge_cursor(with_plus: bool) -> Option<HCURSOR> {
    let cache = if with_plus {
        &COPY_CURSOR
    } else {
        &MOVE_CURSOR
    };
    cache.with(|cell| {
        let cached = cell.get();
        if cached != 0 {
            return Some(HCURSOR(cached as *mut std::ffi::c_void));
        }
        let built = unsafe { build_badge_cursor(with_plus) };
        if let Some(c) = built {
            cell.set(c.0 as isize);
        }
        built
    })
}

/// Generates a drag cursor in which a badge (white ground, black frame, and a black "+" if
/// `with_plus`) is composited at the lower right of the standard arrow cursor. Copy =
/// `with_plus=true`, move = `false`.
///
/// Modern arrow cursors have a 32-bit alpha. `GetDIBits` drops the alpha and yields a transparent
/// cursor, so it is not used; instead the arrow's color bitmap is **raw-copied** into a 32-bit DIB
/// section with `BitBlt` to keep the alpha. The badge is written directly into the memory of that
/// DIB, and `CreateIconIndirect` makes the cursor with alpha. The hotspot is inherited from the
/// original arrow.
unsafe fn build_badge_cursor(with_plus: bool) -> Option<HCURSOR> {
    use windows::Win32::Graphics::Gdi::{
        BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
        GdiFlush, GetDC, GetObjectW, ReleaseDC,
    };
    use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, GetIconInfo, ICONINFO};

    unsafe {
        let arrow = LoadCursorW(None, IDC_ARROW).ok()?;
        let mut ii = ICONINFO::default();
        GetIconInfo(HICON(arrow.0), &mut ii).ok()?;
        let cleanup = |ii: &ICONINFO| {
            if !ii.hbmColor.is_invalid() {
                let _ = DeleteObject(ii.hbmColor.into());
            }
            if !ii.hbmMask.is_invalid() {
                let _ = DeleteObject(ii.hbmMask.into());
            }
        };
        if ii.hbmColor.is_invalid() {
            cleanup(&ii);
            return None;
        }

        let mut bm = BITMAP::default();
        if GetObjectW(
            ii.hbmColor.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut _),
        ) == 0
            || bm.bmWidth <= 0
            || bm.bmHeight <= 0
        {
            cleanup(&ii);
            return None;
        }
        let cx = bm.bmWidth;
        let cy = bm.bmHeight;

        let screen = GetDC(None);
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: cx,
                biHeight: -cy, // top-down (row 0 = top row)
                biPlanes: 1,
                biBitCount: 32,
                biCompression: 0, // BI_RGB
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let dib = match CreateDIBSection(Some(screen), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(h) if !bits.is_null() => h,
            _ => {
                ReleaseDC(None, screen);
                cleanup(&ii);
                return None;
            }
        };

        // Raw-copy the arrow color bitmap into the DIB (BitBlt also keeps the alpha byte of
        // 32-bit).
        let src_dc = CreateCompatibleDC(Some(screen));
        let dst_dc = CreateCompatibleDC(Some(screen));
        let os = SelectObject(src_dc, ii.hbmColor.into());
        let od = SelectObject(dst_dc, dib.into());
        let _ = BitBlt(dst_dc, 0, 0, cx, cy, Some(src_dc), 0, 0, SRCCOPY);
        let _ = GdiFlush(); // Commit the result to the DIB memory before writing directly.
        SelectObject(src_dc, os);
        SelectObject(dst_dc, od);
        let _ = DeleteDC(src_dc);
        let _ = DeleteDC(dst_dc);

        // Write the badge directly to memory as ARGB (premultiplied, opaque). The memory order is
        // BGRA. As u32 (LE) it is 0xAARRGGBB. White = 0xFFFFFFFF, black = 0xFF000000.
        let px = bits as *mut u32;
        let idx = |x: i32, y: i32| (y * cx + x) as isize;
        let bw = (cx * 5) / 8;
        let bh = (cy * 5) / 8;
        let bx0 = cx - bw;
        let by0 = cy - bh;
        let white: u32 = 0xFFFF_FFFF;
        let black: u32 = 0xFF00_0000;
        for y in by0..cy {
            for x in bx0..cx {
                let on_border = x == bx0 || x == cx - 1 || y == by0 || y == cy - 1;
                *px.offset(idx(x, y)) = if on_border { black } else { white };
            }
        }
        // Only copy draws the black "+". Move is the frame only (no symbol).
        if with_plus {
            let cxb = (bx0 + cx) / 2;
            let cyb = (by0 + cy) / 2;
            let arm = (bw / 4).max(2);
            let th = (bw / 10).max(1);
            for y in (cyb - arm)..(cyb + arm) {
                for x in (cxb - th)..(cxb + th) {
                    if x >= 0 && x < cx && y >= 0 && y < cy {
                        *px.offset(idx(x, y)) = black;
                    }
                }
            }
            for y in (cyb - th)..(cyb + th) {
                for x in (cxb - arm)..(cxb + arm) {
                    if x >= 0 && x < cx && y >= 0 && y < cy {
                        *px.offset(idx(x, y)) = black;
                    }
                }
            }
        }

        let mask = CreateBitmap(cx, cy, 1, 1, None);
        let info = ICONINFO {
            fIcon: false.into(),
            xHotspot: ii.xHotspot,
            yHotspot: ii.yHotspot,
            hbmMask: mask,
            hbmColor: dib,
        };
        let cursor = CreateIconIndirect(&info).ok();

        let _ = DeleteObject(dib.into());
        if !mask.is_invalid() {
            let _ = DeleteObject(mask.into());
        }
        ReleaseDC(None, screen);
        cleanup(&ii);
        cursor.map(|c| HCURSOR(c.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::item_model::ItemRoles;
    use crate::presentation::windows::window_state::DirectoryListingController;
    use crate::presentation::windows::window_state::pane_test_support::{
        attach_mock_list_view, create_test_state, mk_item,
    };

    /// A state where `a.txt` / `b.txt` are listed, the generation of `a.txt` has been noted, and
    /// then `b.txt` is marked.
    fn state_with_previous_generation() -> WindowState {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        let items = ["a.txt", "b.txt"].iter().map(|n| mk_item(n)).collect();
        DirectoryListingController::apply_items_to_pane(&mut state, 0, items, None, true)
            .expect("apply_items_to_pane should succeed");
        mark_only(&state, "a.txt");
        let _ = MarkMemoryController::capture(&mut state);
        mark_only(&state, "b.txt");
        state
    }

    fn mark_only(state: &WindowState, name: &str) {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("the list exists")
            .set_checks_by_path(&[mk_item(name).path].into_iter().collect());
    }

    fn saved_paths(state: &WindowState) -> Vec<std::path::PathBuf> {
        state
            .ui
            .mark_memory
            .as_ref()
            .expect("the note exists")
            .paths
            .iter()
            .cloned()
            .collect()
    }

    /// A drag that carried nothing (#2448: could not start / #2463: Esc, no drop target, cancel of
    /// the right menu) discards the note taken at the drag start and keeps the previous
    /// generation.
    #[test]
    fn drag_that_transferred_nothing_keeps_the_previous_mark_generation() {
        let mut state = state_with_previous_generation();
        let undo = MarkMemoryController::capture(&mut state);

        settle_mark_capture(&mut state, false, undo);

        assert_eq!(saved_paths(&state), vec![mk_item("a.txt").path]);
    }

    /// A drag that carried something is an operation that took the marks as its target, so it
    /// keeps the note it took (#1394).
    #[test]
    fn drag_that_transferred_keeps_the_new_mark_generation() {
        let mut state = state_with_previous_generation();
        let undo = MarkMemoryController::capture(&mut state);

        settle_mark_capture(&mut state, true, undo);

        assert_eq!(saved_paths(&state), vec![mk_item("b.txt").path]);
    }

    /// Only an OLE drag that "started and carried something" keeps the note (#2463). **Fails
    /// when**: it is kept merely because it started (it would be overwritten even on Esc or with no
    /// drop target), or it is discarded despite having carried something.
    #[test]
    fn only_a_transferring_ole_drag_keeps_the_mark_capture() {
        assert!(ExternalDragOutcome::Started { transferred: true }.keeps_mark_capture());
        assert!(!ExternalDragOutcome::Started { transferred: false }.keeps_mark_capture());
        assert!(!ExternalDragOutcome::NotStarted.keeps_mark_capture());
    }

    /// A file row of the list (`is_dir=false`).
    fn file_row() -> ItemRoles {
        ItemRoles {
            name: "a.txt".to_string(),
            ..Default::default()
        }
    }

    /// A folder row of the list.
    fn dir_row() -> ItemRoles {
        ItemRoles {
            name: "sub".to_string(),
            is_dir: true,
            ..Default::default()
        }
    }

    /// The `..` (parent directory) row of the list. `FileType::ParentDir` also has `is_dir` true.
    fn parent_row() -> ItemRoles {
        ItemRoles {
            name: "..".to_string(),
            is_dir: true,
            ..Default::default()
        }
    }

    /// A collapsed node of the tree (expandable).
    fn collapsed_node() -> ItemRoles {
        ItemRoles {
            name: "node".to_string(),
            is_dir: true,
            expandable: true,
            expanded: false,
            ..Default::default()
        }
    }

    /// An expanded node of the tree.
    fn expanded_node() -> ItemRoles {
        ItemRoles {
            expanded: true,
            ..collapsed_node()
        }
    }

    /// A leaf node of the tree (cannot be expanded).
    fn leaf_node() -> ItemRoles {
        ItemRoles {
            expandable: false,
            ..collapsed_node()
        }
    }

    /// Every combination of mode × row kind. The tree expands only collapsed nodes, and List/Grid
    /// make only folder rows (including `..`) navigation targets.
    #[test]
    fn spring_target_for_covers_mode_and_row_kind() {
        let cases: &[(ViewMode, ItemRoles, Option<SpringTarget>, &str)] = &[
            // Tree: only a collapsed node is expanded.
            (
                ViewMode::Tree,
                collapsed_node(),
                Some(SpringTarget::TreeExpand(3)),
                "collapsed node of the tree",
            ),
            (
                ViewMode::Tree,
                expanded_node(),
                None,
                "expanded node of the tree",
            ),
            (ViewMode::Tree, leaf_node(), None, "leaf node of the tree"),
            // List: folder rows and `..` are navigation targets, file rows are out of scope.
            (
                ViewMode::List,
                dir_row(),
                Some(SpringTarget::ListNavigate(3)),
                "folder row of List",
            ),
            (
                ViewMode::List,
                parent_row(),
                Some(SpringTarget::ListNavigate(3)),
                "`..` of List (included as a way back)",
            ),
            (ViewMode::List, file_row(), None, "file row of List"),
            // Grid follows the same rule as List (it only shows the same content with a different
            // geometry).
            (
                ViewMode::Grid,
                dir_row(),
                Some(SpringTarget::ListNavigate(3)),
                "folder row of Grid",
            ),
            (ViewMode::Grid, file_row(), None, "file row of Grid"),
        ];
        for (mode, roles, expected, label) in cases {
            assert_eq!(
                spring_target_for(*mode, true, 3, roles),
                *expected,
                "{label}"
            );
        }
    }

    /// A collapsed node of the tree is also `is_dir`, but the target is decided exclusively by the
    /// mode (the tree never causes a navigation, and List never causes an expansion).
    #[test]
    fn spring_target_for_never_crosses_modes() {
        let node = collapsed_node();
        assert_eq!(
            spring_target_for(ViewMode::Tree, true, 0, &node),
            Some(SpringTarget::TreeExpand(0))
        );
        // The same roles become the navigation side in List.
        assert_eq!(
            spring_target_for(ViewMode::List, true, 0, &node),
            Some(SpringTarget::ListNavigate(0))
        );
        // Conversely, even if expanded (= out of scope in the tree), a folder row is a navigation
        // target in List.
        assert_eq!(
            spring_target_for(ViewMode::Tree, true, 0, &expanded_node()),
            None
        );
        assert_eq!(
            spring_target_for(ViewMode::List, true, 0, &expanded_node()),
            Some(SpringTarget::ListNavigate(0))
        );
    }

    /// With `armed=false` (a position where a drop is impossible, or right after a spring
    /// navigation and before re-arming) nothing fires on any row. Without this, since the
    /// navigation is asynchronous it would fire repeatedly over **the stale list from before the
    /// navigation**.
    #[test]
    fn spring_target_for_is_silent_while_disarmed() {
        for roles in [
            collapsed_node(),
            dir_row(),
            parent_row(),
            file_row(),
            leaf_node(),
        ] {
            for mode in [ViewMode::Tree, ViewMode::List, ViewMode::Grid] {
                assert_eq!(
                    spring_target_for(mode, false, 1, &roles),
                    None,
                    "{mode:?} / {}",
                    roles.name
                );
            }
        }
    }

    /// The target carries the display index as it is (used for the re-check when the timer fires).
    #[test]
    fn spring_target_for_carries_display_index() {
        assert_eq!(
            spring_target_for(ViewMode::List, true, 42, &dir_row()),
            Some(SpringTarget::ListNavigate(42))
        );
        assert_eq!(
            spring_target_for(ViewMode::Tree, true, 7, &collapsed_node()),
            Some(SpringTarget::TreeExpand(7))
        );
    }
}
