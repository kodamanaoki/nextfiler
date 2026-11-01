//! The navigation history list popup (#1389).
//!
//! Opened from `Alt+↓` ([`binding`](crate::presentation::keyboard::binding)) and the command
//! palette, it lines up the history stack (`Navigator::get_history`) held by the active tab of the
//! active pane, newest first (descending stack index). Choosing one moves to that point with
//! `NavKind::Jump` ([`NavigationController::navigate_go_history`]).
//!
//! # Ordering rules
//!
//! - The current position (the second value of `Navigator::get_history`) is shown as a disabled
//!   item with a check (choosing it would do nothing, so it is made unpressable). No number is
//!   attached.
//! - The other rows are numbered from the top, starting at 0 ([`numbered_label`] attaches a digit
//!   key accelerator only to the first 9. The numbers keep counting from the 9th on, but the keys
//!   do not work — as per `numbered_label`'s specification).
//! - It is cut off at [`LIMIT`] items on each side of the current position. Lining up a large
//!   history in full would make the list very long at every opening and hard to find the wanted
//!   row in. The number cut off is stated explicitly as a disabled item (cutting silently would
//!   be misread as "this is all").
//!
//! # Division of the borrow into sections (#1725)
//!
//! The command handler that calls [`open`] is in the middle of holding `&mut WindowState`, so it is
//! not opened here — it posts
//! [`AppMessage::ShowPopupMenu`](crate::presentation::windows::main_window::app_message::AppMessage::ShowPopupMenu),
//! and [`popup_host::with_state`] divides the borrow across the menu's modal loop into the 3
//! sections "before opening / during the menu / after closing".

use super::WindowState;
use super::popup_host::{self, PopupRequest};
use crate::application::roles_updater::ViewId;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::windows::window_state::NavigationController;
use windows::Win32::Foundation::HWND;

/// The maximum number allowed on each side of the current position.
pub const LIMIT: usize = 30;

/// One row shown in the popup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRow {
    /// The index in the stack of `Navigator::get_history`.
    pub stack_index: usize,
    /// Whether it is the current position.
    pub is_current: bool,
    /// The number assigned from the top to rows other than the current one (the index of
    /// `numbered_label`). `None` for the current row.
    pub number: Option<usize>,
}

/// The sequence of [`HistoryRow`] and the number cut off.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HistoryRows {
    /// Newest first (descending stack index).
    pub rows: Vec<HistoryRow>,
    /// The number cut off beyond the current position (the forward direction).
    pub dropped_forward: usize,
    /// The number cut off before the current position (the back direction).
    pub dropped_back: usize,
}

impl HistoryRows {
    /// Builds the sequence from only the stack's length and the current position (the contents of
    /// the paths have nothing to do with the sequence, so they are not passed).
    pub fn build(len: usize, current: usize, limit: usize) -> Self {
        if len == 0 {
            return Self::default();
        }
        let hi = (current + limit).min(len - 1);
        let lo = current.saturating_sub(limit);
        let dropped_forward = len - 1 - hi;
        let dropped_back = lo;

        let mut rows = Vec::with_capacity(hi - lo + 1);
        let mut number = 0usize;
        for stack_index in (lo..=hi).rev() {
            let is_current = stack_index == current;
            let number = if is_current {
                None
            } else {
                let n = number;
                number += 1;
                Some(n)
            };
            rows.push(HistoryRow {
                stack_index,
                is_current,
                number,
            });
        }

        Self {
            rows,
            dropped_forward,
            dropped_back,
        }
    }
}

/// "Which history item of which tab" at the time of opening. Used for the check after closing
/// (PR#2083 review P2).
///
/// While the menu is open (section 2 of [`popup_host::with_state`]) `AppMessage`s re-enter, and
/// **an in-progress listing calls `begin_navigation` in its first batch and settles the history**.
/// If the popup is opened with a Push to another folder still in flight, after it is shown that
/// Push cuts off the forward side and adds a new item, so the `stack_index` embedded in a row
/// points at a different path (or out of range) in the updated stack. The active tab may also be
/// replaced because a tab was closed (#1991).
///
/// So **do not carry over the index alone; carry the path and the tab's identity along, and check
/// them against the history looked up again after the selection** ([`entry_still_matches`]). If
/// they do not match, do nothing — giving up is more correct than moving to a place different from
/// the row that was shown.
struct Shown {
    /// The active pane at the time of opening.
    pane_index: usize,
    /// The identity of the active tab at the time of opening (the display index moves with
    /// reordering).
    view_id: ViewId,
    /// `(stack_index, the path at that time)` of the rows lined up. The current row cannot be
    /// chosen, so it is not included.
    entries: Vec<(usize, VirtualPath)>,
}

/// Whether the path that was at `stack_index` when opened is still at the same position.
///
/// The position is looked at, not just the path match, because the semantics of a jump is "move
/// the index to that index" — if the same path has moved to another position, it is a history item
/// different from the row that was shown.
fn entry_still_matches(stack: &[VirtualPath], stack_index: usize, shown: &VirtualPath) -> bool {
    stack.get(stack_index) == Some(shown)
}

/// Opens the navigation history list popup (#1389).
///
/// # Safety
///
/// Call it from the UI thread. `window` must be the main window.
pub unsafe fn open(window: HWND) {
    unsafe {
        popup_host::with_state(
            window,
            |state| build(state, window),
            |state, cmd, shown| {
                if cmd > 0 {
                    jump_if_unchanged(state, window, cmd - 1, &shown);
                }
                || {}
            },
        );
    }
}

/// Moves to the chosen row (section 3; #1725). Checks the [`Shown`] from the time of opening
/// against the current history and jumps only when they match (the reason is in the doc of
/// [`Shown`]).
fn jump_if_unchanged(state: &mut WindowState, window: HWND, stack_index: usize, shown: &Shown) {
    let Some((_, path)) = shown.entries.iter().find(|(i, _)| *i == stack_index) else {
        return;
    };
    let matches = state
        .ui
        .pane_manager
        .panes
        .get(shown.pane_index)
        .map(|pane| pane.active_tab())
        .is_some_and(|tab| {
            tab.view_id == shown.view_id
                && entry_still_matches(tab.navigator.get_history().0, stack_index, path)
        });
    if !matches {
        log::info!(
            "history list: the chosen item (index {stack_index}, {path:?}) moved after the popup was opened, so the move was abandoned"
        );
        return;
    }
    NavigationController::navigate_go_history(state, window, shown.pane_index, stack_index);
}

/// Builds the menu (section 1; #1725).
fn build(state: &mut WindowState, window: HWND) -> Option<PopupRequest<Shown>> {
    use crate::presentation::components::menu_builder::{
        MenuBuilder, MenuIconStyle, numbered_label,
    };
    use crate::presentation::components::popup_menu::MenuPopupStyle;
    use crate::presentation::glyph_icon::glyph;
    use crate::presentation::utils::display_path;

    let active_idx = state.ui.pane_manager.active_pane_index();
    let pane = state.ui.pane_manager.panes.get(active_idx)?;
    let tab = pane.active_tab();
    let (stack, current) = tab.navigator.get_history();
    let rows = HistoryRows::build(stack.len(), current, LIMIT);
    let shown = Shown {
        pane_index: active_idx,
        view_id: tab.view_id,
        entries: rows
            .rows
            .iter()
            .filter(|row| !row.is_current)
            .map(|row| (row.stack_index, stack[row.stack_index].clone()))
            .collect(),
    };
    let anchor = popup_host::active_list_anchor(state, window);

    let theme = &state.ui.theme_state.theme;
    let mut builder = MenuBuilder::new_popup()
        .ok()?
        .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
        .with_style(MenuPopupStyle::from_theme(theme));

    if rows.dropped_forward > 0 {
        builder = builder
            .add_disabled_item(
                0,
                &crate::fl!("nav-history-truncated", count = rows.dropped_forward),
            )
            .add_separator();
    }

    for row in &rows.rows {
        let label = display_path(&stack[row.stack_index]);
        builder = if row.is_current {
            builder.add_check_item(0, &label.replace('&', "&&"), true, false)
        } else {
            builder.add_icon_item(
                row.stack_index + 1,
                &numbered_label(row.number.unwrap(), &label),
                glyph::FOLDER,
            )
        };
    }

    if rows.dropped_back > 0 {
        builder = builder.add_separator().add_disabled_item(
            0,
            &crate::fl!("nav-history-truncated", count = rows.dropped_back),
        );
    }

    Some(PopupRequest::new(builder, window, anchor).with_data(shown))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lined up newest first, and only the current row has no number (of the sides of the current
    /// row, the one before it is the forward direction and the one after it is the back direction).
    #[test]
    fn rows_are_newest_first_with_current_marked_and_unnumbered() {
        let rows = HistoryRows::build(5, 2, 30);
        assert_eq!(
            rows.rows.iter().map(|r| r.stack_index).collect::<Vec<_>>(),
            vec![4, 3, 2, 1, 0]
        );
        for row in &rows.rows {
            assert_eq!(row.is_current, row.stack_index == 2);
        }
        assert_eq!(
            rows.rows.iter().map(|r| r.number).collect::<Vec<_>>(),
            vec![Some(0), Some(1), None, Some(2), Some(3)]
        );
        assert_eq!(rows.dropped_forward, 0);
        assert_eq!(rows.dropped_back, 0);
    }

    /// Cuts off at `limit` items on each side of the current position and reports the number cut
    /// off.
    #[test]
    fn rows_are_truncated_per_side_and_dropped_counts_are_reported() {
        let rows = HistoryRows::build(100, 50, 3);
        assert_eq!(
            rows.rows.iter().map(|r| r.stack_index).collect::<Vec<_>>(),
            vec![53, 52, 51, 50, 49, 48, 47]
        );
        assert_eq!(rows.dropped_forward, 46);
        assert_eq!(rows.dropped_back, 47);

        // When the current position is near an end, only the side it is near becomes 0.
        let rows = HistoryRows::build(10, 9, 3);
        assert_eq!(rows.rows.first().unwrap().stack_index, 9);
        assert_eq!(rows.rows.last().unwrap().stack_index, 6);
        assert_eq!(rows.dropped_forward, 0);
        assert_eq!(rows.dropped_back, 6);

        // If the history has only one item, there is just that one row and no cutting off.
        let rows = HistoryRows::build(1, 0, 30);
        assert_eq!(rows.rows.len(), 1);
        assert!(rows.rows[0].is_current);
        assert_eq!(rows.dropped_forward, 0);
        assert_eq!(rows.dropped_back, 0);
    }

    /// If an in-flight Push settles while it is open and the stack is replaced, the shown row's
    /// `stack_index` points at a different path (or out of range). The matching is done on both
    /// the path and the position (PR#2083 review P2).
    #[test]
    fn entry_matches_only_when_the_same_path_is_still_at_the_same_index() {
        let vp = |s: &str| VirtualPath::from_string(s);
        // At the time of opening it was [a, b, c] (index 2 is the current location), and `&1 b`
        // (index 1) was shown.
        let shown = vp(r"C:\b");
        assert!(entry_still_matches(
            &[vp(r"C:\a"), vp(r"C:\b"), vp(r"C:\c")],
            1,
            &shown
        ));

        // The Push to `C:\d` that was in flight settled at index 0, and it became [a, d].
        assert!(!entry_still_matches(&[vp(r"C:\a"), vp(r"C:\d")], 1, &shown));
        // Truncated and out of range.
        assert!(!entry_still_matches(&[vp(r"C:\a")], 1, &shown));
        // Even the same path is a different history item if the position differs.
        assert!(!entry_still_matches(&[vp(r"C:\b"), vp(r"C:\a")], 1, &shown));
    }
}
