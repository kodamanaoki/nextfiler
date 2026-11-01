//! The input state machine of `ItemListView` (click, double click, keyboard → selection / expansion
//! state).
//!
//! Called from each `WM_*` of `wnd_proc`, it updates the selection, check and expansion state of
//! [`ViewState`](super::ViewState) via [`ItemListController`](super::ItemListController). The hit
//! tests (checkbox / expand toggle glyph) and the List / Tree key assignments are gathered here,
//! separated from drawing and D&D. Notifications to the parent (`ILVN_*`) go through state flags,
//! and the parent's `notify_*` sends them after the borrow is released.

use super::*;
use crate::presentation::keyboard::binding::Modifiers;
#[cfg(not(test))]
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

/// Whether ↑↓ wrap around to the opposite end at the end of the list (#1482). The view has no
/// config, so one app-wide setting is received through a process-wide flag (the same shape as
/// `name_sort`). Disabled by default.
#[cfg(not(test))]
static WRAP_CURSOR: AtomicBool = AtomicBool::new(false);

// In the test build it is held per thread. With a process-wide flag, the `WindowState::new` of
// another test running in parallel (→ `UIComponents::apply_cursor_navigation` →
// `set_cursor_wrap(false)`) would write back the flag of a test that is in the middle of sending
// keys with edge wrap enabled. Even serializing with a Mutex would not isolate them, because the
// initialization side does not take part in the lock. The view's window procedure runs on the
// thread of the test that created the view, so a thread-local closes the reads and writes.
#[cfg(test)]
thread_local! {
    static WRAP_CURSOR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether edge wrap is enabled.
pub fn cursor_wrap_enabled() -> bool {
    #[cfg(not(test))]
    {
        WRAP_CURSOR.load(AtomicOrdering::Relaxed)
    }
    #[cfg(test)]
    {
        WRAP_CURSOR.with(|c| c.get())
    }
}

/// Sets edge wrap on or off. Called when the settings are applied at startup and on
/// `SettingsChanged`.
pub fn set_cursor_wrap(enabled: bool) {
    #[cfg(not(test))]
    WRAP_CURSOR.store(enabled, AtomicOrdering::Relaxed);
    #[cfg(test)]
    WRAP_CURSOR.with(|c| c.set(enabled));
}

/// An RAII guard that fixes edge wrap on or off only for the duration of a test (#1482). `Drop`
/// restores the original value.
///
/// The flag of the test build is thread-local (above), so no lock is needed to isolate it from
/// other tests. It is restored so as not to carry the value over to a test that runs later on the
/// same thread (the test runner may reuse threads).
#[cfg(test)]
pub(crate) struct CursorWrapGuard {
    previous: bool,
}

#[cfg(test)]
impl CursorWrapGuard {
    pub(crate) fn set(enabled: bool) -> Self {
        let previous = cursor_wrap_enabled();
        set_cursor_wrap(enabled);
        Self { previous }
    }
}

#[cfg(test)]
impl Drop for CursorWrapGuard {
    fn drop(&mut self) {
        set_cursor_wrap(self.previous);
    }
}

/// Converts a left click into a selection operation. Distinguishes the checkbox area, a row and
/// the margin.
pub(super) fn handle_click(
    hwnd: HWND,
    state: &mut ViewState,
    x: i32,
    y: i32,
    ctrl: bool,
    shift: bool,
) {
    // Tree mode: on the expand toggle area, expand / collapse; otherwise select a single item (no
    // multiple selection).
    if state.mode == ViewMode::Tree {
        match state.layouter.hit_test(x, y) {
            Some(index) => {
                if click_in_expander(state, index, x, y) {
                    // A click on the expand toggle glyph only expands, without changing the
                    // selection (navigation).
                    on_tree_toggle(hwnd, state, index, false);
                } else if let Some(model) = state.model.as_deref() {
                    let outcome = ItemListController::on_row_click(
                        &mut state.selection,
                        model,
                        index,
                        false,
                        false,
                    );
                    apply_outcome(hwnd, state, outcome);
                }
            }
            None => {
                let outcome = ItemListController::on_empty_click(&mut state.selection);
                apply_outcome(hwnd, state, outcome);
            }
        }
        return;
    }

    let outcome = match state.layouter.hit_test(x, y) {
        Some(index) => {
            let Some(model) = state.model.as_deref() else {
                return;
            };
            // The grid (#535) has no checkbox (the whole cell is the click target).
            if state.mode == ViewMode::List && click_in_checkbox(state, index, x, y) {
                ItemListController::on_checkbox_click(&mut state.selection, model, index)
            } else {
                ItemListController::on_row_click(&mut state.selection, model, index, ctrl, shift)
            }
        }
        None => ItemListController::on_empty_click(&mut state.selection),
    };
    apply_outcome(hwnd, state, outcome);
}

/// Returns whether the click coordinates are inside the checkbox glyph of row `index`.
///
/// **The grid has no Name column** (the `columns` of `build_grid_metrics` is empty), so it is
/// always `false`. This is a by-product of looking up the geometry from the row (#1907); before
/// that, `row_rect` returned the band of the row model even for the grid — it did not become `None`
/// and quietly pointed at a different place — so a point near the top left of a cell was judged to
/// be "on the checkbox", and starting a drag from there ([`super::dnd`]) was dead.
pub(super) fn click_in_checkbox(state: &ViewState, index: usize, x: i32, y: i32) -> bool {
    let Some(geom) = renderer::row_name_cell_geometry(state, index) else {
        return false;
    };
    let cb = geom.glyph;
    x >= cb.left && x < cb.right && y >= cb.top && y < cb.bottom
}

/// In tree mode, returns whether the click coordinates are inside the expand toggle glyph of row
/// `index`. Always `false` for a node that cannot be expanded (a file).
pub(super) fn click_in_expander(state: &ViewState, index: usize, x: i32, y: i32) -> bool {
    let Some(roles) = state.model.as_deref().and_then(|m| m.data(index)) else {
        return false;
    };
    if !roles.expandable {
        return false;
    }
    let Some(geom) = renderer::row_name_cell_geometry(state, index) else {
        return false;
    };
    let g = geom.glyph;
    x >= g.left && x < g.right && y >= g.top && y < g.bottom
}

/// A double click in tree mode. On the label / icon area of an expandable node, toggles
/// expand / collapse.
///
/// A double click on the toggle glyph is excluded. On the glyph, the preceding `WM_LBUTTONDOWN`
/// ([`handle_click`]→[`on_tree_toggle`]) has already toggled once, and toggling again here would
/// make it "open and immediately close".
pub(super) fn handle_dblclick(hwnd: HWND, state: &mut ViewState, x: i32, y: i32) {
    if state.mode != ViewMode::Tree {
        return;
    }
    let Some(index) = state.layouter.hit_test(x, y) else {
        return;
    };
    if click_in_expander(state, index, x, y) {
        return;
    }
    let expandable = state
        .model
        .as_deref()
        .and_then(|m| m.data(index))
        .is_some_and(|r| r.expandable);
    if expandable {
        // Double click on the label: the row was already selected by the preceding single click.
        on_tree_toggle(hwnd, state, index, true);
    }
}

/// Whether the client coordinate `y` is inside the column header band. When there is no header
/// (tree, grid), `header_height` is 0, so it is always `false`.
///
/// The decision is kept independently, without borrowing from `header_click_to_pending_sort`,
/// because that is a predicate returning "**whether a sort request could be raised**". It returns
/// `false` for a column that does not support sorting ("Location" column #653, "Status" column
/// #1105) and for the remainder to the right of the last column, so it cannot be used to decide
/// whether the point is in the header band.
pub(super) fn in_column_header(state: &ViewState, y: i32) -> bool {
    let header_h = state.metrics.header_height;
    header_h > 0 && y >= 0 && y < header_h
}

/// The action to take for a double click. The return value of [`dblclick_action`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum DblClickAction {
    /// Only send an `ILVN_*` notification to the parent (as before).
    Notify(u32),
    /// Select row `index` alone, then run command `id` (#1737).
    Command { index: usize, id: usize },
}

/// Decides the action to take for a double click. `hit` is the result of
/// [`Layouter::hit_test`](crate::presentation::itemviews::layouter::Layouter::hit_test),
/// `in_column_header` is the result of [`in_column_header`], `mods` is the modifier keys held, and
/// `lookup` is the equivalent of
/// [`binding::double_click_command`](crate::presentation::keyboard::binding::double_click_command)
/// (replaced in tests).
///
/// - On a row (`Some(index)`) with **one or more modifier keys held** and an assignment in
///   `lookup(mods)` → [`DblClickAction::Command`] (#1737. In the `WM_LBUTTONDOWN` of the first
///   click, Ctrl has already toggled the selection and Shift has already extended the range, so
///   [`ItemListController::on_modifier_dblclick_command`] realigns the target)
/// - On a row with no modifier key, or with no assignment → `Notify(ILVN_ITEM_ACTIVATED)` (enter
///   the folder / run. As before)
/// - The margin of the list (`None`) → `Notify(ILVN_BLANK_DBLCLK)` (move to the parent folder
///   #1506. Whether it is allowed is decided by the parent from the settings). Modifier keys are
///   not looked at.
/// - The column header band → `None` (the caller handles sorting first. **What gets this far is a
///   column that does not support sorting and the part to the right of the last column**, which is
///   not the margin of the list, so it is not a target of "go up")
/// - Tree → `None` (entering is handled by the node selection. Expansion is the province of
///   [`handle_dblclick`]. It is assumed that tree-only commands are already excluded on the
///   `lookup` side, but the tree does not call `lookup` at all)
///
/// `lookup` is not called when no modifier key is held — a lookup without a modifier has no
/// meaning, and cannot be told apart from a miss that pretends to be unassigned.
///
/// **This is the only place that splits on the hit-test result.** Before #1506, a List/Grid double
/// click sent `ILVN_ITEM_ACTIVATED` regardless of the hit test, and the margin did no harm only
/// because the preceding `WM_LBUTTONDOWN` cleared the focus row with `on_empty_click` — the parent
/// was merely idling, and it was not written down as a rule. Since the margin is given a meaning,
/// "which to send" is reduced to one expression that does not depend on state.
pub(super) fn dblclick_action(
    mode: ViewMode,
    in_column_header: bool,
    hit: Option<usize>,
    mods: Modifiers,
    lookup: impl Fn(Modifiers) -> Option<usize>,
) -> Option<DblClickAction> {
    match mode {
        ViewMode::List | ViewMode::Grid => match hit {
            Some(index) => {
                let has_modifier = mods.ctrl || mods.shift || mods.alt;
                if has_modifier && let Some(id) = lookup(mods) {
                    Some(DblClickAction::Command { index, id })
                } else {
                    Some(DblClickAction::Notify(ILVN_ITEM_ACTIVATED))
                }
            }
            None if in_column_header => None,
            None => Some(DblClickAction::Notify(ILVN_BLANK_DBLCLK)),
        },
        ViewMode::Tree => None,
    }
}

/// Toggles the expansion state of node `index` in tree mode. Following the change in count, updates
/// the layouter, the selection count and the scroll bar. If the children are not loaded on
/// expansion, sets `pending_expand` (the `ILVN_EXPAND_NEEDED` notification to the parent is sent by
/// [`notify_expand_if_pending`](super::notify_expand_if_pending) after the borrow is released).
///
/// Only when `select` is true is the toggled row selected alone. A click on the expand toggle glyph
/// uses `select = false` and, as with the native TreeView, does not change the selection (=
/// navigation). The ←/→ keys and a double click on the label use `select = true` because the node
/// is already selected.
pub(super) fn on_tree_toggle(hwnd: HWND, state: &mut ViewState, index: usize, select: bool) {
    // Save the selected node before the change, so that the selection stays on the same node even
    // when a structural change shifts the display index. The selection is held by index, so
    // expanding above the selected node moves the same index onto an inserted child, and the
    // following `notify_tree_select_if_changed` would falsely notify it as the selection of a
    // different node (an unintended navigation would occur on a glyph click). When
    // `select == false`, return to this saved node.
    let prev_selected = current_selected_node(state);
    let (count, pending) = {
        let Some(model) = state.model.as_deref_mut() else {
            return;
        };
        let was = model.is_expanded(index);
        model.set_expanded(index, !was);
        // Raise the load request only on expansion (not collapse) with the children not loaded.
        let pending = if was { None } else { model.pending_load(index) };
        (model.count(), pending)
    };
    sync_model_layout(state);
    state.selection.set_count(count);
    if select {
        state.selection.select_single(index);
    } else {
        // Glyph click: do not change the selection (navigation). Correct the index shift and return
        // to the original node.
        restore_selection_to_node(state, prev_selected);
    }
    state.tree.pending_expand = pending;
    // The expansion state changed, so after the borrow is released, notify the parent to re-follow
    // the tree watch (including stopping on collapse).
    state.tree.pending_expansion_changed = true;
    update_scrollbar(hwnd, state);
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
    }
}

/// Converts a virtual key code into a keyboard operation and reflects it in the selection state.
///
/// **The key handling inside this view is a foothold for the Phase D demo verification**, and the
/// assignments match the [keyboard](crate::presentation::keyboard) layer of the current app
/// (`Home` = toggle all checks, `Ctrl+A` is reserved for incremental search = not handled here). In
/// the integration into the real app (#494 Phase G), the view will not grab the keys directly;
/// instead the keyboard layer will call the primitives.
pub(super) fn handle_keydown(hwnd: HWND, state: &mut ViewState, vk: u16) {
    if state.mode == ViewMode::Tree {
        handle_tree_keydown(hwnd, state, vk);
        return;
    }

    let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
    let page = page_rows(state);
    // Edge wrap (#1482) is read only once at the entry, then carried as an argument (to separate
    // the pure functions from static state).
    let wrap = cursor_wrap_enabled();

    let outcome = if vk == VK_HOME.0 {
        // As with the current handle_home_key, Home toggles all checks.
        match state.model.as_deref() {
            Some(model) => ItemListController::on_toggle_check_all(&mut state.selection, model),
            None => return,
        }
    } else if vk == VK_SPACE.0 {
        match state.model.as_deref() {
            Some(model) => ItemListController::on_space(&mut state.selection, model),
            None => return,
        }
    } else if let Some(nav) = nav_from_vk(vk, state.mode == ViewMode::Grid) {
        apply_nav(hwnd, state, nav, shift, page, wrap);
        return;
    } else {
        return;
    };
    apply_outcome(hwnd, state, outcome);
}

/// Applies a resolved [`NavKey`] (Details / grid, not tree). Also shared with calls that do not go
/// through the conversion from `vk` ([`nav_from_vk`]) (`ILVM_NAV_EDGE`, #1390).
///
/// `wrap` is edge wrap (#1482). ↑ on the first and ↓ on the last wrap to the item at the opposite
/// end ([`wrap_target`]).
fn apply_nav(hwnd: HWND, state: &mut ViewState, nav: NavKey, shift: bool, page: usize, wrap: bool) {
    // While the grid shows groups (#1291), look up the destination again from the geometry. The
    // last cell row has fewer cells than the column count, so with `± column count` arithmetic the
    // moment a group boundary is crossed it jumps into the middle of a different group.
    if state.mode == ViewMode::Grid && state.layouter.group_layout().is_some() {
        grid_group_nav(hwnd, state, nav, shift, page, wrap);
        return;
    }
    // Edge wrap (#1482). In the grid's group display the headings are also stopping points, so do
    // not wrap here and leave it to the "no destination" end of `grid_group_nav` and to `wrap_keep`
    // on a heading — wrapping at the first item would make it impossible to enter the first heading
    // or the heading of a collapsed group at the end with ↑ / ↓.
    if let Some(target) = wrap_target(
        nav,
        state.selection.current(),
        state.selection.count(),
        shift,
        wrap,
    ) {
        let outcome = match state.model.as_deref() {
            Some(model) => {
                ItemListController::on_move_to(&mut state.selection, model, target, false)
            }
            None => return,
        };
        apply_outcome(hwnd, state, outcome);
        return;
    }
    // The grid (#535) steps by the column count for up / down and by 1 for left / right. Row-based
    // is a column count of 1 (left / right are unmapped).
    let columns = if state.mode == ViewMode::Grid {
        state.layouter.columns_per_row()
    } else {
        1
    };
    let outcome = match state.model.as_deref() {
        Some(model) => {
            ItemListController::on_nav(&mut state.selection, model, nav, shift, page, columns)
        }
        None => return,
    };
    apply_outcome(hwnd, state, outcome);
}

/// The number of rows in one page, obtained from the current viewport height (PageUp/PageDown,
/// #1390). Both the Details / grid and the tree `handle_*_keydown` did the same calculation, so it
/// is gathered here.
fn page_rows(state: &ViewState) -> usize {
    let row_h = state.metrics.row_height;
    if row_h > 0 {
        (state.rows_viewport_height() / row_h).max(1) as usize
    } else {
        1
    }
}

/// Cursor movement to the first / last (`Ctrl+Home` / `Ctrl+End`, etc., #1390). It goes through the
/// same [`apply_nav`] as a real key press / the tree's [`ItemListController::on_nav`]. The tree
/// ignores `extend` because it is single selection (used as the equivalent of Shift only by
/// Details / grid).
///
/// `shift` is not read with `GetKeyState` because `ILVM_NAV_EDGE` arrives as a post from the
/// command handler, and there is no guarantee that it matches the actual key state (the key press
/// of the sender) — the `extend` that the caller stated explicitly is used as it is.
pub(super) fn handle_edge_nav(hwnd: HWND, state: &mut ViewState, to_end: bool, extend: bool) {
    let nav = if to_end { NavKey::End } else { NavKey::Home };
    let page = page_rows(state);
    if state.mode == ViewMode::Tree {
        let outcome = match state.model.as_deref() {
            Some(model) => {
                ItemListController::on_nav(&mut state.selection, model, nav, false, page, 1)
            }
            None => return,
        };
        apply_outcome(hwnd, state, outcome);
        return;
    }
    // Home / End are not subject to edge wrap, so wrap is always false.
    apply_nav(hwnd, state, nav, extend, page, false);
}

/// Focus movement while the grid shows groups (#1291).
///
/// Up / down move by one cell row keeping the same column with
/// [`Layouter::grid_neighbor`](crate::presentation::itemviews::Layouter::grid_neighbor), and at the
/// end of a block **step on the heading as a stopping point**. The heading is the only keyboard
/// route into collapse operations in the grid (from there ← / → / Enter / Space are handed to
/// [`group_focus`] of #1292). Left / right and End are the visible index ±1 / the last, the same as
/// the Details display.
///
/// **A range extension with Shift does not step on a heading.** If the range selection stopped at
/// an element that cannot be selected, it would become "the selection does not grow even if
/// Shift+↓ is held".
///
/// If `wrap` is enabled and ↑ / ↓ is at an end with no destination (`target` is `None`), it wraps
/// to the item at the opposite end (#1482).
fn grid_group_nav(
    hwnd: HWND,
    state: &mut ViewState,
    nav: NavKey,
    shift: bool,
    page: usize,
    wrap: bool,
) {
    let count = state.selection.count();
    if count == 0 {
        return;
    }
    let last = count - 1;
    // With no focus established (after an empty click, etc.), head for the first / last as the
    // existing convention says.
    let Some(index) = state.selection.current() else {
        let outcome = match state.model.as_deref() {
            Some(model) => {
                ItemListController::on_nav(&mut state.selection, model, nav, shift, page, 1)
            }
            None => return,
        };
        apply_outcome(hwnd, state, outcome);
        return;
    };
    let step = |down: bool| {
        if shift {
            // While Shift is held, skip the headings and follow only the items.
            state
                .layouter
                .grid_neighbor_item(index, down)
                .map(GridSpot::Item)
        } else {
            state.layouter.grid_neighbor(index, down)
        }
    };
    let target = match nav {
        NavKey::Home => Some(GridSpot::Item(0)),
        NavKey::End => Some(GridSpot::Item(last)),
        NavKey::Left => Some(GridSpot::Item(index.saturating_sub(1))),
        NavKey::Right => Some(GridSpot::Item((index + 1).min(last))),
        NavKey::Up => step(false),
        NavKey::Down => step(true),
        // A page move is "a one-step move, `page` times". It crosses headings without stepping on
        // them — if it caught on a group break in the middle of an operation that jumps a whole
        // screen, the number of presses and the distance advanced would stop corresponding.
        NavKey::PageUp | NavKey::PageDown => {
            let down = nav == NavKey::PageDown;
            let mut at = index;
            for _ in 0..page.max(1) {
                match state.layouter.grid_neighbor_item(at, down) {
                    Some(next) => at = next,
                    None => break,
                }
            }
            (at != index).then_some(GridSpot::Item(at))
        }
    };
    match target {
        Some(GridSpot::Item(target)) => {
            let outcome = match state.model.as_deref() {
                Some(model) => {
                    ItemListController::on_move_to(&mut state.selection, model, target, shift)
                }
                None => return,
            };
            apply_outcome(hwnd, state, outcome);
        }
        Some(GridSpot::Header(g)) => group_focus::move_to_header(hwnd, state, g),
        // No destination (↑ from the first row of the first block, etc.). If edge wrap is enabled,
        // wrap to the opposite end. If disabled, move neither the selection nor the scroll.
        None => {
            if let Some(target) = wrap_edge_target(nav, shift, wrap, last) {
                let outcome = match state.model.as_deref() {
                    Some(model) => {
                        ItemListController::on_move_to(&mut state.selection, model, target, false)
                    }
                    None => return,
                };
                apply_outcome(hwnd, state, outcome);
            }
        }
    }
}

/// The notification code sent to the parent for ←/→ (no modifier key) in the Details display
/// without groups (#1482).
///
/// The parent can use it for "go to the parent folder" only in scenes where it has no other use:
/// ←/→ in the grid is horizontal movement, in the tree it is expand / collapse, and in the group
/// display ←/→ collapses a heading (#1292). With Shift / Ctrl it is not sent, because it may be
/// used for range selection or user assignments.
pub(super) fn side_arrow_notification(
    vk: u16,
    mode: ViewMode,
    grouped: bool,
    shift: bool,
    ctrl: bool,
) -> Option<u32> {
    if mode != ViewMode::List || grouped || shift || ctrl {
        return None;
    }
    match vk {
        v if v == VK_LEFT.0 => Some(ILVN_LEFT_ARROW),
        v if v == VK_RIGHT.0 => Some(ILVN_RIGHT_ARROW),
        _ => None,
    }
}

/// The destination of edge wrap (#1482). ↑ on the first item goes to the last, ↓ on the last item
/// goes to the first.
///
/// Only ↑ / ↓ without Shift wrap (a range selection is not thrown to the opposite end. PageUp/Down,
/// Home/End and ←/→ stop at the end). `None` if `wrap` is disabled, the count is 0, or no focus is
/// established.
fn wrap_target(
    nav: NavKey,
    current: Option<usize>,
    count: usize,
    shift: bool,
    wrap: bool,
) -> Option<usize> {
    let current = current?;
    let last = count.checked_sub(1)?;
    match nav {
        NavKey::Up if current == 0 => wrap_edge_target(nav, shift, wrap, last),
        NavKey::Down if current == last => wrap_edge_target(nav, shift, wrap, last),
        _ => None,
    }
}

/// Assuming we are at an end, the place ↑ / ↓ wrap to (↑ goes to the last `last`, ↓ to the first
/// 0). The conditions for not wrapping are shared with [`wrap_target`] (Shift held, `wrap`
/// disabled, anything other than ↑ / ↓).
fn wrap_edge_target(nav: NavKey, shift: bool, wrap: bool, last: usize) -> Option<usize> {
    if !wrap || shift {
        return None;
    }
    match nav {
        NavKey::Up => Some(last),
        NavKey::Down => Some(0),
        _ => None,
    }
}

/// Key operations in tree mode. ←/→ collapse / expand and move between parent and child;
/// Home/End/arrows/PageUp/Down move the focus.
fn handle_tree_keydown(hwnd: HWND, state: &mut ViewState, vk: u16) {
    let page = page_rows(state);

    if vk == VK_LEFT.0 {
        tree_collapse_or_parent(hwnd, state);
    } else if vk == VK_RIGHT.0 {
        tree_expand_or_child(hwnd, state);
    } else if vk == VK_HOME.0 {
        // In the tree, Home goes to the first node (unlike the toggle-all-checks of List).
        let outcome = match state.model.as_deref() {
            Some(model) => ItemListController::on_nav(
                &mut state.selection,
                model,
                NavKey::Home,
                false,
                page,
                1,
            ),
            None => return,
        };
        apply_outcome(hwnd, state, outcome);
    } else if let Some(nav) = nav_from_vk(vk, false) {
        // The tree is single selection and single column, so neither Shift extension nor stepping
        // by the column count is used.
        let outcome = match state.model.as_deref() {
            Some(model) => {
                ItemListController::on_nav(&mut state.selection, model, nav, false, page, 1)
            }
            None => return,
        };
        apply_outcome(hwnd, state, outcome);
    }
}

/// ← key: if expanded, collapse; if collapsed (or a leaf), move the focus to the parent node.
fn tree_collapse_or_parent(hwnd: HWND, state: &mut ViewState) {
    let Some(index) = state.selection.current() else {
        return;
    };
    let expanded = state.model.as_deref().is_some_and(|m| m.is_expanded(index));
    if expanded {
        // The node is already selected (current), so keep it with select=true.
        on_tree_toggle(hwnd, state, index, true);
    } else if let (Some(parent), Some(model)) =
        (tree_parent_index(state, index), state.model.as_deref())
    {
        let outcome =
            ItemListController::on_row_click(&mut state.selection, model, parent, false, false);
        apply_outcome(hwnd, state, outcome);
    }
}

/// → key: if an expandable node is collapsed, expand it; if expanded, move the focus to the first
/// child.
fn tree_expand_or_child(hwnd: HWND, state: &mut ViewState) {
    let Some(index) = state.selection.current() else {
        return;
    };
    let Some(roles) = state.model.as_deref().and_then(|m| m.data(index)) else {
        return;
    };
    if !roles.expandable {
        return;
    }
    if !roles.expanded {
        // The node is already selected (current), so keep it with select=true.
        on_tree_toggle(hwnd, state, index, true);
        return;
    }
    // Already expanded: if the next row is a child (a larger level), move there.
    let next = index + 1;
    let has_child = state
        .model
        .as_deref()
        .and_then(|m| m.data(next))
        .is_some_and(|r| r.level > roles.level);
    if let Some(model) = state.model.as_deref().filter(|_| has_child) {
        let outcome =
            ItemListController::on_row_click(&mut state.selection, model, next, false, false);
        apply_outcome(hwnd, state, outcome);
    }
}

/// Returns the display-order index of the parent node of `index` in the visible list (the nearest
/// preceding row with a smaller level).
fn tree_parent_index(state: &ViewState, index: usize) -> Option<usize> {
    let model = state.model.as_deref()?;
    let level = model.data(index)?.level;
    if level == 0 {
        return None;
    }
    let mut i = index;
    while i > 0 {
        i -= 1;
        if let Some(r) = model.data(i)
            && r.level < level
        {
            return Some(i);
        }
    }
    None
}

/// Maps the virtual keys of arrows, End and PageUp/Down to [`NavKey`](super::NavKey). `None` for
/// anything else.
///
/// `Home` is assigned to toggle-all-checks ([`handle_keydown`]), so it is not included here. Only
/// when `grid` is true are ←/→ mapped to [`NavKey::Left`]/[`NavKey::Right`] (horizontal movement in
/// the grid, #535). In the row-based modes (details/tree), ←/→ are left to other uses
/// (history / expansion), so `None`.
fn nav_from_vk(vk: u16, grid: bool) -> Option<NavKey> {
    match vk {
        v if v == VK_UP.0 => Some(NavKey::Up),
        v if v == VK_DOWN.0 => Some(NavKey::Down),
        v if v == VK_END.0 => Some(NavKey::End),
        v if v == VK_PRIOR.0 => Some(NavKey::PageUp),
        v if v == VK_NEXT.0 => Some(NavKey::PageDown),
        v if grid && v == VK_LEFT.0 => Some(NavKey::Left),
        v if grid && v == VK_RIGHT.0 => Some(NavKey::Right),
        _ => None,
    }
}

/// Follows the scroll and repaints according to the result of the input handling.
///
/// The repaint is narrowed to **only the rectangles of the items whose display changed** (#1695).
/// While an arrow key is held this happens once per keystroke as one frame, so repainting the whole
/// surface took 31 ms per frame (78% occupancy of the UI thread) in a 4K maximized grid.
fn apply_outcome(hwnd: HWND, state: &mut ViewState, outcome: InputOutcome) {
    if let Some(index) = outcome.ensure_visible {
        let prev_offset = state.layouter.scroll_offset();
        let offset = state.layouter.offset_to_reveal(index);
        if offset != prev_offset {
            state.layouter.set_scroll_offset(offset);
            // Reflect the scroll bar + shift the pixels + invalidate the changed items.
            sync_scroll_pos_changed(hwnd, state, prev_offset, &outcome.repaint);
            return;
        }
    }
    invalidate_changes(hwnd, state, &outcome.repaint);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ←/→ notification (#1482) is sent only for List, no groups and no modifier key (it fails
    /// if any of them is dropped).
    #[test]
    fn side_arrow_notification_only_for_plain_ungrouped_list() {
        let n = side_arrow_notification;
        assert_eq!(
            n(VK_LEFT.0, ViewMode::List, false, false, false),
            Some(ILVN_LEFT_ARROW)
        );
        assert_eq!(
            n(VK_RIGHT.0, ViewMode::List, false, false, false),
            Some(ILVN_RIGHT_ARROW)
        );
        // Grid (horizontal movement), tree (expansion) and group display (collapse) are not taken.
        assert_eq!(n(VK_LEFT.0, ViewMode::Grid, false, false, false), None);
        assert_eq!(n(VK_RIGHT.0, ViewMode::Tree, false, false, false), None);
        assert_eq!(n(VK_LEFT.0, ViewMode::List, true, false, false), None);
        // With a modifier key.
        assert_eq!(n(VK_LEFT.0, ViewMode::List, false, true, false), None);
        assert_eq!(n(VK_RIGHT.0, ViewMode::List, false, false, true), None);
        // Other keys.
        assert_eq!(n(VK_UP.0, ViewMode::List, false, false, false), None);
    }

    /// Even if a test on another thread calls `set_cursor_wrap(false)`, the equivalent of
    /// `WindowState::new`, while a test has the edge wrap flag enabled, this value does not break
    /// (P2 of PR#2383. It fails if reverted to a process-wide flag).
    #[test]
    fn cursor_wrap_flag_is_not_overwritten_by_another_test_thread() {
        let _guard = CursorWrapGuard::set(true);
        std::thread::spawn(|| set_cursor_wrap(false))
            .join()
            .expect("write on another thread");
        assert!(
            cursor_wrap_enabled(),
            "the write on another thread has leaked"
        );
    }

    /// Edge wrap (#1482): ↑ on the first goes to the last, ↓ on the last goes to the first.
    #[test]
    fn wrap_target_wraps_up_at_first_and_down_at_last() {
        assert_eq!(wrap_target(NavKey::Up, Some(0), 5, false, true), Some(4));
        assert_eq!(wrap_target(NavKey::Down, Some(4), 5, false, true), Some(0));
        // With a single item it wraps to itself (it does not fail even with a count of 1).
        assert_eq!(wrap_target(NavKey::Up, Some(0), 1, false, true), Some(0));
    }

    /// It does not wrap away from an end, with Shift, with wrap disabled, with a count of 0, with
    /// PageUp/Down and the like, or with no focus established (it fails if any becomes Some).
    #[test]
    fn wrap_target_is_none_unless_plain_up_down_at_the_edge() {
        // A row in the middle.
        assert_eq!(wrap_target(NavKey::Up, Some(2), 5, false, true), None);
        assert_eq!(wrap_target(NavKey::Down, Some(2), 5, false, true), None);
        // The opposite end.
        assert_eq!(wrap_target(NavKey::Down, Some(0), 5, false, true), None);
        assert_eq!(wrap_target(NavKey::Up, Some(4), 5, false, true), None);
        // With Shift it is a range selection, so no wrap.
        assert_eq!(wrap_target(NavKey::Up, Some(0), 5, true, true), None);
        assert_eq!(wrap_target(NavKey::Down, Some(4), 5, true, true), None);
        // wrap disabled.
        assert_eq!(wrap_target(NavKey::Up, Some(0), 5, false, false), None);
        // Count 0, no focus established.
        assert_eq!(wrap_target(NavKey::Up, Some(0), 0, false, true), None);
        assert_eq!(wrap_target(NavKey::Up, None, 5, false, true), None);
        // Keys other than up / down stop at the end.
        for nav in [
            NavKey::PageUp,
            NavKey::PageDown,
            NavKey::Home,
            NavKey::End,
            NavKey::Left,
            NavKey::Right,
        ] {
            assert_eq!(wrap_target(nav, Some(0), 5, false, true), None);
            assert_eq!(wrap_target(nav, Some(4), 5, false, true), None);
        }
    }

    #[test]
    fn nav_from_vk_maps_navigation_keys_only() {
        assert_eq!(nav_from_vk(VK_UP.0, false), Some(NavKey::Up));
        assert_eq!(nav_from_vk(VK_DOWN.0, false), Some(NavKey::Down));
        assert_eq!(nav_from_vk(VK_END.0, false), Some(NavKey::End));
        assert_eq!(nav_from_vk(VK_PRIOR.0, false), Some(NavKey::PageUp));
        assert_eq!(nav_from_vk(VK_NEXT.0, false), Some(NavKey::PageDown));
        // Home is assigned to toggle-all-checks and is not mapped to a NavKey.
        assert_eq!(nav_from_vk(VK_HOME.0, false), None);
        assert_eq!(nav_from_vk(VK_RETURN.0, false), None);
    }

    #[test]
    fn nav_from_vk_maps_left_right_only_in_grid() {
        // In the row-based modes ←/→ are unmapped (left to history / expansion).
        assert_eq!(nav_from_vk(VK_LEFT.0, false), None);
        assert_eq!(nav_from_vk(VK_RIGHT.0, false), None);
        // In the grid ←/→ become horizontal movement (#535).
        assert_eq!(nav_from_vk(VK_LEFT.0, true), Some(NavKey::Left));
        assert_eq!(nav_from_vk(VK_RIGHT.0, true), Some(NavKey::Right));
        // Up / down are common to both modes.
        assert_eq!(nav_from_vk(VK_UP.0, true), Some(NavKey::Up));
    }

    /// Represents no modifier.
    fn no_mods() -> Modifiers {
        Modifiers {
            ctrl: false,
            shift: false,
            alt: false,
        }
    }

    /// A double click in the content pane activates when on a row (no modifier) and goes "up" when
    /// on the margin (#1506).
    ///
    /// **It fails if reverted to an implementation that ignores the hit test.** Before #1506,
    /// List/Grid always sent `ILVN_ITEM_ACTIVATED`, and the meaning of the margin was not written
    /// down as a rule.
    #[test]
    fn a_content_dblclick_splits_into_activation_and_go_up() {
        for mode in [ViewMode::List, ViewMode::Grid] {
            assert_eq!(
                dblclick_action(mode, false, Some(3), no_mods(), |_| None),
                Some(DblClickAction::Notify(ILVN_ITEM_ACTIVATED)),
                "{mode:?}: on a row it activates"
            );
            assert_eq!(
                dblclick_action(mode, false, None, no_mods(), |_| None),
                Some(DblClickAction::Notify(ILVN_BLANK_DBLCLK)),
                "{mode:?}: the margin goes \"up\""
            );
        }
    }

    /// The column header band is not the margin of the list (#1506).
    ///
    /// What gets this far is only a **column that does not support sorting ("Location" column #653,
    /// "Status" column #1105) and the part to the right of the last column** (a sortable column is
    /// handled first by `header_click_to_pending_sort`, which returns early). `hit_test` returns
    /// `None` even in the header band, so dropping the band check would jump to the parent folder
    /// just by double clicking an empty part of the header.
    #[test]
    fn the_column_header_band_is_not_blank_space() {
        assert_eq!(
            dblclick_action(ViewMode::List, true, None, no_mods(), |_| None),
            None
        );
    }

    /// The tree is out of scope. Entering is handled by the node selection
    /// (`ILVN_TREE_SELECTION_CHANGED`), and the double click is the province of the expand toggle
    /// (`handle_dblclick`).
    #[test]
    fn a_tree_dblclick_notifies_nothing() {
        assert_eq!(
            dblclick_action(ViewMode::Tree, false, Some(0), no_mods(), |_| None),
            None
        );
        assert_eq!(
            dblclick_action(ViewMode::Tree, false, None, no_mods(), |_| None),
            None
        );
    }

    /// A double click with a modifier key that has an assignment runs the command on a single row
    /// (#1737).
    ///
    /// **Fails when**: it returns `Notify(ILVN_ITEM_ACTIVATED)` despite the assignment (= ignores
    /// the modifier and activates as before).
    #[test]
    fn modifier_dblclick_on_row_runs_assigned_command() {
        let ctrl = Modifiers {
            ctrl: true,
            shift: false,
            alt: false,
        };
        for mode in [ViewMode::List, ViewMode::Grid] {
            assert_eq!(
                dblclick_action(mode, false, Some(5), ctrl, |m| (m == ctrl).then_some(42)),
                Some(DblClickAction::Command { index: 5, id: 42 }),
                "{mode:?}: with an assignment the command runs"
            );
        }
    }

    /// If a modifier key is held but the table has no assignment, it activates as before (#1737).
    ///
    /// **Fails when**: it returns `Command` despite no assignment, or returns `None`.
    #[test]
    fn unassigned_modifier_falls_back_to_activation() {
        let alt = Modifiers {
            ctrl: false,
            shift: false,
            alt: true,
        };
        assert_eq!(
            dblclick_action(ViewMode::List, false, Some(1), alt, |_| None),
            Some(DblClickAction::Notify(ILVN_ITEM_ACTIVATED))
        );
    }

    /// `lookup` is not called when no modifier key is held (#1737).
    ///
    /// **Fails when**: the table is looked up even without a modifier (detected by a `lookup` that
    /// panics if called).
    #[test]
    fn no_modifier_ignores_lookup() {
        assert_eq!(
            dblclick_action(ViewMode::List, false, Some(1), no_mods(), |_| panic!(
                "lookup must not be called without a modifier"
            )),
            Some(DblClickAction::Notify(ILVN_ITEM_ACTIVATED))
        );
    }

    /// Even with a modifier key held, the results for the margin, the column header band and the
    /// tree do not change (#1737).
    ///
    /// **Fails when**: given a `lookup` that always returns an assignment, `Command` is returned
    /// for the margin, the header or the tree (the modifier key decision has spread beyond rows).
    #[test]
    fn modifier_on_blank_or_header_or_tree_unchanged() {
        let ctrl = Modifiers {
            ctrl: true,
            shift: false,
            alt: false,
        };
        let always_some = |_: Modifiers| Some(99);
        assert_eq!(
            dblclick_action(ViewMode::List, false, None, ctrl, always_some),
            Some(DblClickAction::Notify(ILVN_BLANK_DBLCLK)),
            "the margin stays \"up\" even with a modifier"
        );
        assert_eq!(
            dblclick_action(ViewMode::List, true, None, ctrl, always_some),
            None,
            "the column header band stays None even with a modifier"
        );
        assert_eq!(
            dblclick_action(ViewMode::Tree, false, Some(0), ctrl, always_some),
            None,
            "the tree stays None even with a modifier"
        );
    }
}
