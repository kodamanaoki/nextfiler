//! Keyboard focus on a group heading, and collapse / expand with ←/→ (#1292).
//!
//! # Why "focus on a heading" is needed
//!
//! The collapse of #880 is a projection that **drops items from the visible index on the model
//! side**, and a heading appears as an extra row that only the [`Layouter`](super::Layouter)
//! knows. Thanks to that, the consumers that deal with indices (selection, key movement,
//! rectangle selection, search) needed no changes, but `SelectionManager::current()`, which
//! represents the focus, is also a visible index, so **there is no value that points at a
//! heading**.
//!
//! The problem here is the round trip. When the group of the focused row is collapsed with ←,
//! that row disappears from the visible index and `current` becomes `None`
//! ([`view_ops::reorder_with_selection`](super::view_ops)). There is then no means to point at
//! "which group to reopen", so **even though ← can collapse, → cannot bring it back**.
//!
//! So [`ViewState::focus_group`](super::ViewState) is added. Without touching
//! `SelectionManager`, it expresses within the view alone that "the current keyboard focus is on
//! heading `g`".
//!
//! # Invariants
//!
//! - While `focus_group` is visible as `Some` through [`focused`], it is the keyboard focus of
//!   the view. The focus frame of a row (`selection.current()`) is not drawn, and this is what is
//!   reported to assistive technology.
//! - **The focus target is remembered by a stable key ([`GroupKey`]), not by group position.** If
//!   it were remembered by position, then when the order of the groups changes through a switch
//!   to descending order (#880 reverses the order of the groups along with it), a differential
//!   update from the watcher, or a background sort, **the focus would slip past the validation
//!   if the group count is the same and move to a different group at the same position**.
//!   Afterwards Enter / Space / the arrows, and the name and state that assistive technology
//!   reads, would keep working while pointing at the wrong group. If it is looked up again by
//!   key, it follows the same group even when the order changes, and naturally becomes `None`
//!   when the group is gone ([`grouping::GroupSpan::key`] is the stable key that is also used to
//!   identify collapse).
//! - **Only the keyboard can enter** the heading focus (in the Details view with ←; in the grid
//!   the heading is stepped onto as a stopping point by up/down movement, #1291). Mouse
//!   operations always release it with [`clear`] (so the mouse behavior of #880 does not change).
//! - Distinguish **"do not discard when the heading is merely absent for now" from "discard when
//!   it is gone for good".** [`focused`] returns `None` in a view that is not grouped, but that
//!   only takes the reference off. On the other hand, a switch of the display mode and a
//!   replacement of the model swap out the very world of headings, so
//!   `apply_display_geometry` / `set_model` explicitly drop the raw value. If they did not, the
//!   old heading focus would come back after the geometry is rebuilt.
//!
//! [`grouping::GroupSpan::key`]: crate::application::item_model::GroupSpan::key

use super::*;
use crate::application::item_model::GroupSpan;
use crate::presentation::itemviews::controller::ItemListController;
use crate::presentation::itemviews::layouter::GroupLayout;

// ============================================================
// Pure logic (the part that does not need an HWND; the target of unit tests)
// ============================================================

/// The position of the keyboard focus.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) enum FocusSpot {
    /// A group heading (group position).
    Header(usize),
    /// An item row (visible index).
    Item(usize),
    /// Nowhere.
    Nowhere,
}

/// The result of interpreting a key as a heading operation. To distinguish it from `None` (i.e.
/// not interpreted), "there is no destination so nothing is done, but the key is consumed" is
/// also expressed as [`GroupAction::Keep`].
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) enum GroupAction {
    /// Collapses group `g` and moves the focus to its heading.
    Collapse(usize),
    /// Expands the group and moves the focus to `first_item` (the visible index of the first item
    /// after expanding).
    Expand { group: usize, first_item: usize },
    /// Releases the heading focus, and single-selects and focuses the row at the visible index.
    FocusItem(usize),
    /// Moves the focus to another heading (the collapse state does not change, #1291).
    FocusHeader(usize),
    /// Releases the heading focus and **extends** the selection range to the visible index (with
    /// Shift, #1291). If it became a single selection, the held anchor and range would vanish
    /// merely by crossing one heading.
    ExtendToItem(usize),
    /// Consumes the key while keeping the heading focus (there is no destination).
    Keep,
}

/// How to resolve ↑ / ↓ when a heading has the focus.
///
/// The Details view and the grid have **different geometry**, so they are split here. The caller
/// passes the destination already resolved from the [`Layouter`](super::Layouter), so the key
/// interpretation itself stays a pure function that does not depend on geometry.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) enum HeaderNav {
    /// Details view (#1292): up/down exit, in the visible index space, to the item directly above
    /// or below the heading. A heading is one row, so a route that moves directly to the adjacent
    /// heading is not needed (← is the entry point).
    Rows,
    /// Grid (#1291): up/down are decided by the geometry, **with headings also as stopping
    /// points**. Since they cross the leading block of `..` and collapsed groups, the `Layouter`
    /// resolves the destination.
    Grid {
        up: Option<GridSpot>,
        down: Option<GridSpot>,
    },
}

/// Interprets the key `vk` as a heading operation. If it is not interpreted, `None` (the caller
/// passes it on to the normal handling).
///
/// Take `layout` and `spans` from the same model (so that the meaning of group position `g`
/// agrees between the two).
///
/// `nav` is how to resolve ↑ / ↓ on a heading ([`HeaderNav`]). **In the grid, ← is a horizontal
/// movement and so cannot be taken over**, so ← from an item is interpreted only for
/// [`HeaderNav::Rows`]. The route into a heading in the grid is up/down movement, and from there
/// on ← / → / Enter / Space are shared with the Details view.
///
/// `shift` is whether a range is being extended. A heading cannot be selected, so **↑ / ↓ with
/// Shift cross the heading and extend the range to the item** (if it stopped at the heading, the
/// selection range would be cut off there).
pub(super) fn action_for(
    vk: u16,
    focus: FocusSpot,
    layout: &GroupLayout,
    spans: &[GroupSpan],
    nav: HeaderNav,
    shift: bool,
) -> Option<GroupAction> {
    match focus {
        FocusSpot::Header(g) => header_action(vk, g, layout, spans, nav, shift),
        // From an item, ← only "collapses the group it belongs to" (the same as Explorer).
        // → is not interpreted, because "that group is already expanded".
        FocusSpot::Item(index) if nav == HeaderNav::Rows && vk == VK_LEFT.0 => {
            let g = layout.group_of_index(index)?;
            (!spans.get(g)?.collapsed).then_some(GroupAction::Collapse(g))
        }
        _ => None,
    }
}

/// Key interpretation when a heading has the focus.
fn header_action(
    vk: u16,
    g: usize,
    layout: &GroupLayout,
    spans: &[GroupSpan],
    nav: HeaderNav,
    shift: bool,
) -> Option<GroupAction> {
    let collapsed = spans.get(g)?.collapsed;
    // The visible index of the item that comes directly below the heading. While collapsed, it is
    // the position "where it would come once expanded", and at the same time "the start of the
    // next group" (a collapsed group occupies no visible index at all).
    let first = layout.first_index_of(g)?;
    let expand = GroupAction::Expand {
        group: g,
        first_item: first,
    };
    // Exit to the item one below the heading. If there is no item there, keep the focus.
    let into_group = if first < layout.item_count() {
        GroupAction::FocusItem(first)
    } else {
        GroupAction::Keep
    };
    // Up/down with Shift, regardless of the display mode, "extend the range to the item beyond
    // the heading". The cell directly above or below in the visible index space is the crossing
    // destination as it is (a collapsed group occupies no index).
    if shift && (vk == VK_UP.0 || vk == VK_DOWN.0) {
        let across = if vk == VK_DOWN.0 {
            (first < layout.item_count()).then_some(first)
        } else {
            first.checked_sub(1)
        };
        return Some(across.map_or(GroupAction::Keep, GroupAction::ExtendToItem));
    }
    Some(match vk {
        // If collapsed, expand; if already expanded, enter the group.
        v if v == VK_RIGHT.0 => {
            if collapsed {
                expand
            } else {
                into_group
            }
        }
        // ← on an already collapsed heading has no destination. If the focus were let go here,
        // the focus would vanish merely from "pressing ← once more right after collapsing".
        v if v == VK_LEFT.0 => {
            if collapsed {
                GroupAction::Keep
            } else {
                GroupAction::Collapse(g)
            }
        }
        v if v == VK_RETURN.0 || v == VK_SPACE.0 => {
            if collapsed {
                expand
            } else {
                GroupAction::Collapse(g)
            }
        }
        // The up/down destination is decided by the geometry ([`HeaderNav`]).
        v if v == VK_UP.0 || v == VK_DOWN.0 => match nav {
            // Details view: exit to the item one above / below the heading. For the first
            // heading there is no row above.
            HeaderNav::Rows if v == VK_UP.0 => first
                .checked_sub(1)
                .map_or(GroupAction::Keep, GroupAction::FocusItem),
            HeaderNav::Rows => into_group,
            // Grid: the adjacent heading is also a stopping point. The `Layouter` has already
            // resolved the destination.
            HeaderNav::Grid { up, down } => match if v == VK_UP.0 { up } else { down } {
                Some(GridSpot::Item(index)) => GroupAction::FocusItem(index),
                Some(GridSpot::Header(target)) => GroupAction::FocusHeader(target),
                None => GroupAction::Keep,
            },
        },
        _ => return None,
    })
}

/// Edge wrap (#1482). When ↑ / ↓ on a heading becomes a [`GroupAction::Keep`] with no
/// destination, if `wrap` is enabled it wraps around to the item at the opposite end (↑ to the
/// last, ↓ to the first).
///
/// A heading sits above the first item, so stopping with ↑ from a heading is "the edge at the
/// start". Only the `Keep` of ↑ / ↓ without Shift is wrapped; the `Keep` of ← / Enter etc. and
/// other actions are left unchanged. If there are 0 items there is no destination, so it stays
/// `Keep`.
pub(super) fn wrap_keep(
    action: GroupAction,
    vk: u16,
    shift: bool,
    wrap: bool,
    item_count: usize,
) -> GroupAction {
    if action != GroupAction::Keep || !wrap || shift {
        return action;
    }
    let Some(last) = item_count.checked_sub(1) else {
        return action;
    };
    match vk {
        v if v == VK_UP.0 => GroupAction::FocusItem(last),
        v if v == VK_DOWN.0 => GroupAction::FocusItem(0),
        _ => action,
    }
}

// ============================================================
// Connection to ViewState (depends on the HWND)
// ============================================================

/// The current position of the group that has the stable key `key`. It can follow the same group
/// even when the order changes.
///
/// The number of groups is at most a few dozen, so a linear scan is enough (readers call it per
/// paint, per key stroke, or per query from assistive technology).
pub(super) fn position_of(spans: &[GroupSpan], key: &GroupKey) -> Option<usize> {
    spans.iter().position(|span| &span.key == key)
}

/// The keyboard focus on a heading. Already resolved against the current model and geometry (the
/// "Invariants" at the top of the module).
pub(super) fn focused(state: &ViewState) -> Option<usize> {
    let key = state.focus_group.as_ref()?;
    // If the geometry has no headings (grouping is off), the value is invalid even if it remains.
    state.layouter.group_layout()?;
    position_of(state.model.as_deref()?.group_spans(), key)
}

/// Moves the focus to the heading of group position `g`. If it is out of range, releases it.
pub(super) fn set(state: &mut ViewState, g: usize) {
    state.focus_group = state
        .model
        .as_deref()
        .and_then(|model| model.group_spans().get(g))
        .map(|span| span.key.clone());
}

/// Moves the focus to the heading of group position `g`, scrolls until the heading is visible and
/// repaints.
///
/// The point of application when the grid's up/down movement (#1291) returns a heading as a
/// stopping point. The collapse state does not change, so `ILVN_GROUP_CHANGED` to the parent is
/// not needed.
pub(super) fn move_to_header(hwnd: HWND, state: &mut ViewState, g: usize) {
    set(state, g);
    let offset = state.layouter.offset_to_reveal_header(g);
    reveal(hwnd, state, offset);
}

/// Releases the heading focus. Returns `true` if there was something to release (the caller
/// repaints).
pub(super) fn clear(state: &mut ViewState) -> bool {
    state.focus_group.take().is_some()
}

/// Releases the heading focus if there is one and repaints (#1390). The same processing as the
/// `WM_KEYDOWN` rule "a key that is not handled releases the heading and then goes to the normal
/// handling" (the `resolved.is_none()` branch of [`handle_keydown`]), split out so that
/// `ILVM_NAV_EDGE` can call it too.
pub(super) fn drop_focus(hwnd: HWND) {
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return;
    };
    if clear(state) {
        invalidate(hwnd);
    }
}

/// The current focus position. A heading takes priority; if there is none, the current row of the
/// selection.
pub(super) fn spot(state: &ViewState) -> FocusSpot {
    match (focused(state), state.selection.current()) {
        (Some(g), _) => FocusSpot::Header(g),
        (None, Some(index)) => FocusSpot::Item(index),
        (None, None) => FocusSpot::Nowhere,
    }
}

/// The entry point of `WM_KEYDOWN`. Returns `true` if the key was consumed as a heading
/// operation.
///
/// While a heading has the focus, `Enter` / `Space` are also handled here, so **call this before
/// the activation of a row (`VK_RETURN` → `notify_activated`)**.
///
/// When the collapse state changes, `ILVN_GROUP_CHANGED` is sent to the parent (the same as a
/// mouse click on a heading).
pub(super) fn handle_keydown(hwnd: HWND, vk: u16) -> bool {
    let action = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return false;
        };
        let focus = spot(state);
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        // The destination of ↑ / ↓ on a heading is decided by the geometry. In the grid it crosses
        // collapsed groups and the leading block of `..`, so it is resolved here before being
        // passed to the key interpretation.
        let nav = match focus {
            FocusSpot::Header(g) if state.mode == ViewMode::Grid => HeaderNav::Grid {
                up: state.layouter.grid_neighbor_of_header(g, false),
                down: state.layouter.grid_neighbor_of_header(g, true),
            },
            _ if state.mode == ViewMode::Grid => HeaderNav::Grid {
                up: None,
                down: None,
            },
            _ => HeaderNav::Rows,
        };
        let resolved = match (state.layouter.group_layout(), state.model.as_deref()) {
            (Some(layout), Some(model)) => {
                action_for(vk, focus, layout, model.group_spans(), nav, shift)
                    .map(|a| wrap_keep(a, vk, shift, cursor_wrap_enabled(), layout.item_count()))
            }
            _ => None,
        };
        if resolved.is_none() {
            // An unrelated key came while the focus was on a heading. Release the focus and then
            // pass it to the normal handling (row movement with the arrows, check-all with Home,
            // etc.).
            if clear(state) {
                invalidate(hwnd);
            }
            return false;
        }
        resolved
    };
    let Some(action) = action else {
        return false;
    };
    if apply(hwnd, action) {
        notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_GROUP_CHANGED);
    }
    true
}

/// Collapses / expands the group whose heading has the focus, as `Space` on that heading does
/// (#3122). Returns `false`, doing nothing, when no heading has the focus.
///
/// With the default bindings `Space` never reaches [`handle_keydown`]: it is bound to
/// `IDM_SELECT_TOGGLE`, and the list key filter forwards it to the main window before this
/// control's `WM_KEYDOWN`. The meaning on a heading therefore belongs to the command, whatever key
/// it is bound to: the command calls this first, so that it opens / closes the group instead of
/// marking the item the cursor left (in the grid, ↑ / ↓ onto a heading keep `selection.current`).
///
/// **The parent is not notified (`ILVN_GROUP_CHANGED`).** The caller is a command handler that
/// holds `&mut WindowState`, and a synchronous notification would re-enter the parent's window
/// procedure with that state still borrowed. The caller instead runs what the notification would
/// (the role resync) after releasing its borrow of the view.
pub(super) fn toggle_focused_header(hwnd: HWND) -> bool {
    let action = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return false;
        };
        let FocusSpot::Header(g) = spot(state) else {
            return false;
        };
        let (Some(layout), Some(model)) = (state.layouter.group_layout(), state.model.as_deref())
        else {
            return false;
        };
        // The meaning of `Space` on a heading is decided in the one place that decides it for the
        // keydown route. On a heading it does not depend on the geometry, so `Rows` is enough.
        action_for(
            VK_SPACE.0,
            FocusSpot::Header(g),
            layout,
            model.group_spans(),
            HeaderNav::Rows,
            false,
        )
    };
    let Some(action) = action else {
        return false;
    };
    apply(hwnd, action);
    true
}

/// Applies an already interpreted operation. Returns `true` if the collapse state changed.
fn apply(hwnd: HWND, action: GroupAction) -> bool {
    match action {
        GroupAction::Keep => false,
        GroupAction::FocusItem(index) => {
            focus_item(hwnd, index);
            false
        }
        GroupAction::FocusHeader(target) => {
            if let Some(state) = unsafe { state_mut(hwnd) } {
                move_to_header(hwnd, state, target);
            }
            false
        }
        GroupAction::ExtendToItem(index) => {
            extend_to_item(hwnd, index);
            false
        }
        GroupAction::Collapse(g) => {
            view_ops::reorder_with_selection(hwnd, |model| model.toggle_group_collapsed(g));
            // The items of the collapsed group drop out of the visible index, and `current`
            // becomes `None`. Setting the heading up as the catcher of the focus comes after
            // this.
            if let Some(state) = unsafe { state_mut(hwnd) } {
                set(state, g);
                let offset = state.layouter.offset_to_reveal_header(g);
                reveal(hwnd, state, offset);
            }
            true
        }
        GroupAction::Expand { group, first_item } => {
            view_ops::reorder_with_selection(hwnd, |model| model.toggle_group_collapsed(group));
            focus_item(hwnd, first_item);
            true
        }
    }
}

/// Releases the heading focus, single-selects and focuses the visible index `index`, and scrolls
/// until it is visible.
fn focus_item(hwnd: HWND, index: usize) {
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return;
    };
    let _ = clear(state);
    if index >= state.selection.count() {
        invalidate(hwnd);
        return;
    }
    state.selection.select_single(index);
    let offset = Some(state.layouter.offset_to_reveal(index));
    reveal(hwnd, state, offset);
}

/// Releases the heading focus, **extends** the selection range to the visible index `index`, and
/// scrolls (#1291).
///
/// The difference from [`focus_item`] is that the anchor is kept. If every time Shift+↑ /
/// Shift+↓ crossed a heading the selection dropped to a single selection, the range selection
/// would be cut off at the heading's position each time.
fn extend_to_item(hwnd: HWND, index: usize) {
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return;
    };
    let _ = clear(state);
    if index >= state.selection.count() {
        invalidate(hwnd);
        return;
    }
    // Go through the controller (so that check linkage and change recording are not bypassed,
    // #1423 M2). If there is no model, do nothing as before. The `InputOutcome` may be discarded:
    // the `reveal` below always scrolls and repaints, so there is no need to use the
    // `ensure_visible` / `repaint` information separately.
    let Some(model) = state.model.as_deref() else {
        return;
    };
    ItemListController::on_move_to(&mut state.selection, model, index, true);
    let offset = Some(state.layouter.offset_to_reveal(index));
    reveal(hwnd, state, offset);
}

/// Moves the scroll position to `offset` and repaints. For `None` or the same as the current
/// value, only repaints.
fn reveal(hwnd: HWND, state: &mut ViewState, offset: Option<i32>) {
    match offset {
        Some(offset) if offset != state.layouter.scroll_offset() => {
            state.layouter.set_scroll_offset(offset);
            // Do the scroll bar reflection and the repaint together.
            sync_scroll_pos(hwnd, state);
        }
        _ => invalidate(hwnd),
    }
}

/// Requests a repaint of the whole view.
fn invalidate(hwnd: HWND) {
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::item_model::GroupKey;

    /// A layout with one `..` row and 3 groups (2 items / 3 items collapsed / 1 item).
    ///
    /// Visible index: 0 = `..`, 1..3 = group 0, (group 1 is collapsed, so 0 items), 3 = group 2.
    fn layout() -> GroupLayout {
        GroupLayout::new(1, vec![2, 0, 1])
    }

    /// The group definitions that pair with [`layout`]. Only the middle group is collapsed.
    fn spans() -> Vec<GroupSpan> {
        [("A", 2, false), ("B", 3, true), ("C", 1, false)]
            .into_iter()
            .enumerate()
            .map(|(i, (label, total, collapsed))| GroupSpan {
                key: GroupKey {
                    order: i as u32,
                    text: String::new(),
                },
                label: label.into(),
                total,
                collapsed,
            })
            .collect()
    }

    /// Interpretation as the Details view (the entry point to a heading is ←).
    fn act(vk: u16, focus: FocusSpot) -> Option<GroupAction> {
        action_for(vk, focus, &layout(), &spans(), HeaderNav::Rows, false)
    }

    /// Interpretation as the grid (#1291; ←/→ are horizontal movement and so cannot be taken
    /// over). The up/down destination is decided by the geometry, so the tests give it
    /// explicitly.
    fn act_grid_nav(
        vk: u16,
        focus: FocusSpot,
        up: Option<GridSpot>,
        down: Option<GridSpot>,
    ) -> Option<GroupAction> {
        action_for(
            vk,
            focus,
            &layout(),
            &spans(),
            HeaderNav::Grid { up, down },
            false,
        )
    }

    /// For checks that do not care about the up/down destination (←/→/Enter/Space, etc.).
    fn act_grid(vk: u16, focus: FocusSpot) -> Option<GroupAction> {
        act_grid_nav(vk, focus, None, None)
    }

    /// Edge wrap (#1482): only the Keep of ↑ / ↓ on a heading wraps to the last / first item.
    /// Shift, wrap disabled, the Keep of ←, 0 items, and anything other than Keep are unchanged
    /// (if any of these wrapped, this test fails).
    #[test]
    fn wrap_keep_turns_up_down_keep_into_edge_item_focus() {
        let k = GroupAction::Keep;
        assert_eq!(
            wrap_keep(k, VK_UP.0, false, true, 4),
            GroupAction::FocusItem(3)
        );
        assert_eq!(
            wrap_keep(k, VK_DOWN.0, false, true, 4),
            GroupAction::FocusItem(0)
        );
        // With wrap disabled or Shift held, it stays Keep.
        assert_eq!(wrap_keep(k, VK_UP.0, false, false, 4), k);
        assert_eq!(wrap_keep(k, VK_UP.0, true, true, 4), k);
        // The Keep of ← / Enter is not rewritten.
        assert_eq!(wrap_keep(k, VK_LEFT.0, false, true, 4), k);
        assert_eq!(wrap_keep(k, VK_RETURN.0, false, true, 4), k);
        // With 0 items there is no destination.
        assert_eq!(wrap_keep(k, VK_UP.0, false, true, 0), k);
        assert_eq!(wrap_keep(k, VK_DOWN.0, false, true, 0), k);
        // Anything other than Keep (a normal destination) is left alone.
        let f = GroupAction::FocusItem(1);
        assert_eq!(wrap_keep(f, VK_UP.0, false, true, 4), f);
    }

    /// Interpretation with Shift. Regardless of the display mode, "cross the heading and extend
    /// the range".
    fn act_shift(vk: u16, focus: FocusSpot, nav: HeaderNav) -> Option<GroupAction> {
        action_for(vk, focus, &layout(), &spans(), nav, true)
    }

    /// The focus target is followed by a **stable key**. It must keep pointing at the same group
    /// even when the order changes.
    ///
    /// If it were remembered by position, then when only the order changes with the group count
    /// staying the same, through a switch to descending order (#880 reverses the order of the
    /// groups along with it) or a differential update, it would silently move to a different
    /// group at the same position.
    #[test]
    fn the_focused_group_follows_its_key_when_the_order_changes() {
        let spans = spans();
        let key_of_c = spans[2].key.clone();
        assert_eq!(position_of(&spans, &key_of_c), Some(2));
        // A descending sort reverses the order of the groups along with it. C moves from the end
        // to the start.
        let mut reversed = spans.clone();
        reversed.reverse();
        assert_eq!(position_of(&reversed, &key_of_c), Some(0));
        // It can follow even when a differential update inserts another group at the start (the
        // count has changed).
        let mut inserted = spans.clone();
        inserted.insert(
            0,
            GroupSpan {
                key: GroupKey {
                    order: 99,
                    text: "new".into(),
                },
                label: "0".into(),
                total: 1,
                collapsed: false,
            },
        );
        assert_eq!(position_of(&inserted, &key_of_c), Some(3));
        // If the contents are entirely replaced with the group count staying the same, there is
        // nothing to follow (i.e. the focus is released).
        let replaced: Vec<GroupSpan> = spans
            .iter()
            .enumerate()
            .map(|(i, s)| GroupSpan {
                key: GroupKey {
                    order: 50 + i as u32,
                    text: "other".into(),
                },
                ..s.clone()
            })
            .collect();
        assert_eq!(replaced.len(), spans.len());
        assert_eq!(position_of(&replaced, &key_of_c), None);
    }

    #[test]
    fn left_collapses_the_group_the_focused_item_belongs_to() {
        // Visible index 1 is the start of group 0.
        assert_eq!(
            act(VK_LEFT.0, FocusSpot::Item(1)),
            Some(GroupAction::Collapse(0))
        );
        assert_eq!(
            act(VK_LEFT.0, FocusSpot::Item(2)),
            Some(GroupAction::Collapse(0))
        );
        // Visible index 3 is group 2 (the collapsed group 1 occupies no visible index).
        assert_eq!(
            act(VK_LEFT.0, FocusSpot::Item(3)),
            Some(GroupAction::Collapse(2))
        );
    }

    /// In the grid (#1291), ← on an item is not interpreted. ← is already assigned to horizontal
    /// movement, and taking it over would mean "cannot move to the cell on the left". A heading
    /// is entered by up/down movement, so the round trip is not lost.
    #[test]
    fn in_the_grid_left_stays_a_horizontal_move_for_items() {
        for index in [1, 2, 3] {
            assert_eq!(act_grid(VK_LEFT.0, FocusSpot::Item(index)), None, "{index}");
            // In the Details view the same input becomes a collapse (the control).
            assert!(act(VK_LEFT.0, FocusSpot::Item(index)).is_some(), "{index}");
        }
        // The interpretation when a heading has the focus is the same regardless of the display
        // mode.
        assert_eq!(
            act_grid(VK_LEFT.0, FocusSpot::Header(0)),
            Some(GroupAction::Collapse(0))
        );
        assert_eq!(
            act_grid(VK_RIGHT.0, FocusSpot::Header(1)),
            Some(GroupAction::Expand {
                group: 1,
                first_item: 3
            })
        );
    }

    /// ↑ / ↓ on a heading in the grid follow the **destination decided by the geometry** (#1291).
    /// If it fell back to the arithmetic of the visible index space (the Details view's rule), it
    /// would skip the heading after a collapsed group.
    #[test]
    fn in_the_grid_the_header_follows_the_geometry_for_up_and_down() {
        // The case where the adjacent heading becomes the stopping point.
        assert_eq!(
            act_grid_nav(
                VK_DOWN.0,
                FocusSpot::Header(1),
                None,
                Some(GridSpot::Header(2))
            ),
            Some(GroupAction::FocusHeader(2))
        );
        assert_eq!(
            act_grid_nav(
                VK_UP.0,
                FocusSpot::Header(2),
                Some(GridSpot::Header(1)),
                None
            ),
            Some(GroupAction::FocusHeader(1))
        );
        // The case where an item is the destination.
        assert_eq!(
            act_grid_nav(
                VK_DOWN.0,
                FocusSpot::Header(0),
                None,
                Some(GridSpot::Item(1))
            ),
            Some(GroupAction::FocusItem(1))
        );
        // With no destination, keep the focus (if it were `None`, the caller would release the
        // heading focus).
        assert_eq!(
            act_grid_nav(VK_UP.0, FocusSpot::Header(0), None, None),
            Some(GroupAction::Keep)
        );
        // The Details view resolves in the visible index space as before (the control). ↓ on
        // collapsed group 1 exits to the first item of the next group.
        assert_eq!(
            act(VK_DOWN.0, FocusSpot::Header(1)),
            Some(GroupAction::FocusItem(3))
        );
    }

    /// ↑ / ↓ with Shift cross the heading and **extend the range** (#1291). If it dropped to a
    /// single selection, the held anchor and range would vanish merely by crossing one heading.
    #[test]
    fn shift_extends_the_selection_across_the_header() {
        for nav in [
            HeaderNav::Rows,
            HeaderNav::Grid {
                up: Some(GridSpot::Header(2)),
                down: Some(GridSpot::Header(2)),
            },
        ] {
            // Directly below the heading of collapsed group 1 is visible index 3, directly above
            // is 2.
            assert_eq!(
                act_shift(VK_DOWN.0, FocusSpot::Header(1), nav),
                Some(GroupAction::ExtendToItem(3)),
                "{nav:?}"
            );
            assert_eq!(
                act_shift(VK_UP.0, FocusSpot::Header(1), nav),
                Some(GroupAction::ExtendToItem(2)),
                "{nav:?}"
            );
            // In a direction with no crossing destination, keep the focus.
            assert_eq!(
                act_shift(VK_UP.0, FocusSpot::Header(0), nav),
                Some(GroupAction::ExtendToItem(0)),
                "{nav:?}"
            );
            // Even with Shift, the interpretation of the collapse-type keys does not change.
            assert_eq!(
                act_shift(VK_RETURN.0, FocusSpot::Header(0), nav),
                Some(GroupAction::Collapse(0)),
                "{nav:?}"
            );
        }
    }

    /// `..` belongs to no group, so it is not a target of ← (the convention of #880).
    #[test]
    fn left_on_the_leading_row_is_not_a_group_action() {
        assert_eq!(act(VK_LEFT.0, FocusSpot::Item(0)), None);
    }

    /// → from an item, and any key when there is no focus, are not interpreted (they go to the
    /// normal handling).
    #[test]
    fn other_keys_from_an_item_are_left_to_the_normal_handling() {
        for vk in [VK_RIGHT.0, VK_UP.0, VK_DOWN.0, VK_RETURN.0, VK_SPACE.0] {
            assert_eq!(act(vk, FocusSpot::Item(1)), None, "vk={vk:#x}");
            assert_eq!(act(vk, FocusSpot::Nowhere), None, "vk={vk:#x}");
        }
        assert_eq!(act(VK_LEFT.0, FocusSpot::Nowhere), None);
    }

    /// The round trip of collapsing with ← and returning with → holds (the core of this Issue).
    #[test]
    fn collapse_and_expand_round_trip_through_the_header() {
        // ← from an item of group 0 → collapse group 0 and go to the heading.
        assert_eq!(
            act(VK_LEFT.0, FocusSpot::Item(1)),
            Some(GroupAction::Collapse(0))
        );
        // → from the heading after collapsing → expand and go to the first item. In the collapsed
        // state `first_index_of(1)` is 3, which is the visible index of the first item of group 1
        // after expanding.
        assert_eq!(
            act(VK_RIGHT.0, FocusSpot::Header(1)),
            Some(GroupAction::Expand {
                group: 1,
                first_item: 3
            })
        );
    }

    /// Enter / Space toggle the heading. If collapsed, expand; if expanded, collapse.
    #[test]
    fn enter_and_space_toggle_the_focused_header() {
        for vk in [VK_RETURN.0, VK_SPACE.0] {
            assert_eq!(
                act(vk, FocusSpot::Header(1)),
                Some(GroupAction::Expand {
                    group: 1,
                    first_item: 3
                }),
                "collapsed heading vk={vk:#x}"
            );
            assert_eq!(
                act(vk, FocusSpot::Header(0)),
                Some(GroupAction::Collapse(0)),
                "expanded heading vk={vk:#x}"
            );
        }
    }

    /// ↑ / ↓ exit from a heading to the adjacent visible item (they do not stay on the heading).
    #[test]
    fn up_and_down_leave_the_header_for_the_adjacent_item() {
        // Above the heading of group 0 is `..` (visible index 0), below is the first item
        // (visible index 1).
        assert_eq!(
            act(VK_UP.0, FocusSpot::Header(0)),
            Some(GroupAction::FocusItem(0))
        );
        assert_eq!(
            act(VK_DOWN.0, FocusSpot::Header(0)),
            Some(GroupAction::FocusItem(1))
        );
        // Below the heading of collapsed group 1 is the first item of the next group (visible
        // index 3).
        assert_eq!(
            act(VK_DOWN.0, FocusSpot::Header(1)),
            Some(GroupAction::FocusItem(3))
        );
    }

    /// A direction with no destination consumes the key while keeping the focus (if it were
    /// `None`, the caller would regard it as an "unrelated key" and release the heading focus).
    #[test]
    fn directions_without_a_destination_keep_the_header_focus() {
        // In a layout with no `..` at the start, there is no row above the heading of group 0.
        let no_leading = GroupLayout::new(0, vec![2]);
        let one = &spans()[..1];
        assert_eq!(
            action_for(
                VK_UP.0,
                FocusSpot::Header(0),
                &no_leading,
                one,
                HeaderNav::Rows,
                false
            ),
            Some(GroupAction::Keep)
        );
        // Below the heading of the collapsed group at the end there is no item.
        let trailing = GroupLayout::new(0, vec![2, 0]);
        let two = &spans()[..2];
        assert_eq!(
            action_for(
                VK_DOWN.0,
                FocusSpot::Header(1),
                &trailing,
                two,
                HeaderNav::Rows,
                false
            ),
            Some(GroupAction::Keep)
        );
        // The same goes for ← on a collapsed heading.
        assert_eq!(
            act(VK_LEFT.0, FocusSpot::Header(1)),
            Some(GroupAction::Keep)
        );
    }

    /// Even when a heading has the focus, a key that is not handled goes to the normal handling
    /// (i.e. the caller releases the heading focus).
    #[test]
    fn unrelated_keys_are_not_group_actions_even_on_a_header() {
        for vk in [VK_HOME.0, VK_END.0, VK_PRIOR.0, VK_NEXT.0, VK_BACK.0] {
            assert_eq!(act(vk, FocusSpot::Header(0)), None, "vk={vk:#x}");
        }
    }

    /// A group position out of range is not interpreted (insurance against a value that slipped
    /// past the validation of `focused`).
    #[test]
    fn out_of_range_groups_are_not_actions() {
        for vk in [VK_LEFT.0, VK_RIGHT.0, VK_UP.0, VK_DOWN.0, VK_RETURN.0] {
            assert_eq!(act(vk, FocusSpot::Header(9)), None, "vk={vk:#x}");
        }
    }
}
