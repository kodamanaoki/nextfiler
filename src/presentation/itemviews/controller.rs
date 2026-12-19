//! `ItemListController`, which converts mouse and keyboard input into changes of the selection
//! state (the equivalent of Dolphin's `KItemListController`).
//!
//! It turns the input that the `WndProc` of
//! [`ItemListView`](crate::presentation::itemviews::item_list_view) received (a hit-tested index
//! and the modifier key state) into operations on [`SelectionManager`] and [`ItemModel`]. It does
//! not depend on Win32 messages or virtual key codes; on the premise that the view side converts
//! them into abstract input such as [`NavKey`] before passing them in, it is made unit-testable.
//!
//! `..` (the parent folder, display order 0) is **excluded from the check targets**.

use crate::application::folder_compare::{CompareCriteria, FolderIndex};
use crate::application::item_model::ItemModel;
use crate::application::mark_pattern::{MarkAction, MarkPatternSpec};
use crate::domain::file_system::NameEquivalence;
use crate::presentation::itemviews::selection_manager::{
    ItemChanges, SelectionManager, SelectionSnapshot,
};

/// An abstraction of key input that involves moving the focus. The view converts it from virtual
/// key codes.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum NavKey {
    /// ↑.
    Up,
    /// ↓.
    Down,
    /// ← (the previous item in the grid, #535).
    Left,
    /// → (the next item in the grid, #535).
    Right,
    /// Home (to the start).
    Home,
    /// End (to the end).
    End,
    /// PageUp.
    PageUp,
    /// PageDown.
    PageDown,
}

/// What the same-kind mark (#1459 M2) uses as the criterion to compare with the cursor row.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum SimilarKind {
    /// The same kind (file / folder) and the same extension (decided by
    /// [`extension_str`](crate::domain::file_system::FileItem::extension_str)).
    Extension,
    /// The same base name (`Path::file_stem`). The kind does not matter.
    BaseName,
}

/// The result of input handling. The view looks at it and does the repaint and scroll following.
#[derive(Default, PartialEq, Eq, Debug)]
pub struct InputOutcome {
    /// The range to repaint (#1695). **Only the items whose display changed**, the whole area, or
    /// nothing needed.
    pub repaint: ItemChanges,
    /// The index to bring into the visible range (if any).
    pub ensure_visible: Option<usize>,
}

/// On the premise that `..` (the parent folder) appears only at display order 0, decides whether
/// it is a check-protected target.
///
/// The **only source of definition** of this rule. Not just the route of user operations
/// ([`ItemListController::on_toggle_check`] / [`ItemListController::on_checkbox_click`]) but also
/// the Toggle from assistive technology (`item_list_view::uia`) goes through here. If it were
/// written separately, `..` could become an operation target only through the assistive
/// technology route (the #1223 review).
pub(crate) fn is_protected(model: &dyn ItemModel, index: usize) -> bool {
    index == 0 && model.data(0).is_some_and(|r| r.name == "..")
}

/// Equivalent to a Shift click: replaces the checks to match the highlight range from the anchor
/// to `index` (existing checks outside the range are cleared, making the highlight and the checks
/// agree). `..` is excluded.
///
/// Shared by the Shift branch of [`ItemListController::on_row_click`] and the `Extend` of
/// [`ItemListController::on_accessible_select`] (when `link_checks`).
fn shift_select_replace_checks(sel: &mut SelectionManager, model: &dyn ItemModel, index: usize) {
    sel.select_range_to(index);
    // Replace the checks to match the highlight range (.. is excluded). The reason for applying
    // them with a range check right after clearing all is to leave the base (empty) and the
    // applied range in place (#1423). If they were applied individually with `set_checked`, the
    // base would be discarded, and the following Shift+arrow would take the checks of this click
    // in as "marks that came from outside the range", so they would not come off even when
    // shrinking.
    sel.clear_checks();
    sel.extend_checks_over_range(|i| is_protected(model, i));
}

/// Equivalent to a Ctrl click: inverts the selection of `index`; if the selection is now On,
/// checks all the rows currently highlighted (`..` is excluded, unrelated existing checks are
/// kept); if the selection is now Off, also removes the check of `index`.
///
/// Shared by the Ctrl branch of [`ItemListController::on_row_click`] and the `Add` of
/// [`ItemListController::on_accessible_select`] (when `link_checks`, only when it changed from
/// unselected to selected).
fn ctrl_toggle_select_sync_checks(sel: &mut SelectionManager, model: &dyn ItemModel, index: usize) {
    sel.toggle_select(index);
    if sel.is_selected(index) {
        // Additive selection: check all the rows currently highlighted, including the row that
        // was the single highlight until just before (.. is excluded, unrelated existing checks
        // are kept).
        check_all_highlighted(sel, model);
    } else {
        // The check of a row whose selection was cleared is also removed.
        sel.set_checked(index, false);
    }
}

/// Checks all the rows currently highlighted (`..` is excluded, unrelated existing checks are
/// kept).
///
/// The common rule for operations that "add" to the selection. Shared by the addition by Ctrl
/// click ([`ctrl_toggle_select_sync_checks`]) and the addition of a range by assistive technology
/// ([`AccessibleSelect::ExtendAdd`]). If only the added rows were checked, a row that had been
/// highlighted alone from before (with no check) would be left behind, and because there is at
/// least one check it would silently drop out of the operation target.
fn check_all_highlighted(sel: &mut SelectionManager, model: &dyn ItemModel) {
    for i in sel.selected_indices() {
        if !is_protected(model, i) {
            sel.set_checked(i, true);
        }
    }
}

/// Whether the result of applying the selection request `req` from assistive technology to
/// `index` fits within a single selection (0 or 1 items).
///
/// The tree publishes the contract that the selection is always one (the MSAA container state
/// does not set `MULTISELECTABLE`, and the UIA root's `CanSelectMultiple` is also false). Both
/// MSAA `accSelect` and UIA `SelectionItemPattern` call this predicate via
/// [`ViewMode::accepts_accessible_select`](crate::presentation::itemviews::item_list_view::ViewMode::accepts_accessible_select),
/// which is combined with the mode check (#2238).
///
/// **Premise: the selection of `sel` is at most 1 item** (the invariant of a single-selection
/// view). Under this premise it agrees with "is it at most 1 item after applying". Letting `Take`
/// / `Remove` / `ExtendRemove` through unconditionally relies on this premise (in a list with 3
/// selected, removing 1 still leaves 2), so do not reuse it for a multi-selection view.
///
/// The range is the anchor to `index` (only `index` if there is no anchor), and is read with the
/// same meaning as [`SelectionManager::select_range_to`] / [`SelectionManager::extend_range_to`].
pub fn accessible_select_keeps_single(
    sel: &SelectionManager,
    index: usize,
    req: AccessibleSelect,
) -> bool {
    let others_selected = sel.selected_iter().any(|i| i != index);
    let range_is_self = sel.anchor().is_none_or(|a| a == index);
    match req {
        AccessibleSelect::Take | AccessibleSelect::Remove | AccessibleSelect::ExtendRemove => true,
        AccessibleSelect::Add => !others_selected,
        AccessibleSelect::Extend => range_is_self,
        AccessibleSelect::ExtendAdd => range_is_self && !others_selected,
    }
}

/// A selection request from assistive technology (MSAA `accSelect` / UIA
/// `SelectionItemPattern`).
///
/// In a single-selection view (the tree), it is rejected before application by
/// [`accessible_select_keeps_single`] (#2238).
///
/// MSAA's `SELFLAG_*` can be combined except for `TAKESELECTION`, but the combinations actually
/// used are limited to the following 6 (wired in `item_list_view::accessible` /
/// `item_list_view::uia`).
///
/// | Variant        | MSAA SELFLAG                          | UIA SelectionItemPattern       |
/// |----------------|----------------------------------------|---------------------------------|
/// | `Take`         | `TAKESELECTION`                         | `Select` (replaces the existing selection with a single one) |
/// | `Extend`       | `EXTENDSELECTION`                       | (no direct equivalent in UIA)    |
/// | `ExtendAdd`    | `EXTENDSELECTION \| ADDSELECTION`       | (same as above)                  |
/// | `ExtendRemove` | `EXTENDSELECTION \| REMOVESELECTION`    | (same as above)                  |
/// | `Add`          | `ADDSELECTION`                          | `AddToSelection`                 |
/// | `Remove`       | `REMOVESELECTION`                       | `RemoveFromSelection`            |
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum AccessibleSelect {
    /// Replaces with a single selection (equivalent to an unmodified click).
    Take,
    /// Replaces the selection with the range from the anchor to `index` (equivalent to a Shift
    /// click).
    Extend,
    /// Adds the range from the anchor to `index` to the selection while keeping the existing
    /// selection (equivalent to a Ctrl+Shift click).
    ExtendAdd,
    /// Removes the range from the anchor to `index` from the selection.
    ExtendRemove,
    /// Adds `index` to the selection (equivalent to the case where a Ctrl click turns the
    /// selection On).
    Add,
    /// Removes `index` from the selection.
    Remove,
}

/// Reflects input into the selection state. A pure converter that holds no state.
pub struct ItemListController;

impl ItemListController {
    /// Runs the selection operation `op` **while recording the items whose display changed**
    /// (#1695). The index that `op` returned becomes [`InputOutcome::ensure_visible`] as it is
    /// (`None` if not needed).
    ///
    /// **Every route that returns an [`InputOutcome`] goes through here.** What knows which items'
    /// appearance changes is the mutators of [`SelectionManager`], so the recording is placed there
    /// ([`SelectionManager::track_changes`]). If it is only bracketed here, "forgetting to record"
    /// cannot occur even as branches increase — in a form where the set is written out per branch,
    /// even if one forgets, the symptom is only "a stale highlight remains on screen", and the
    /// unit tests stay green.
    fn tracked(
        sel: &mut SelectionManager,
        op: impl FnOnce(&mut SelectionManager) -> Option<usize>,
    ) -> InputOutcome {
        sel.track_changes();
        let ensure_visible = op(sel);
        InputOutcome {
            repaint: sel.take_changes(),
            ensure_visible,
        }
    }

    /// A click on a row (the icon / label area). The modifier keys switch between single / toggle /
    /// range.
    ///
    /// With a Shift / Ctrl click, the **check marks are also linked** to the highlighted selection
    /// (#600). A single click is not linked to checks, as before. `..` (the parent folder) is not
    /// checked even by the linkage.
    ///
    /// - **Shift**: replaces the checks to match the highlight range from the anchor to `index`
    ///   (existing checks outside the range are cleared, making the highlight and the checks
    ///   agree).
    /// - **Ctrl**: when `index` is added to the selection, **checks all the rows currently
    ///   highlighted**, including the row that was the single highlight until just before (an
    ///   additive update that keeps existing unrelated checks). When `index` is deselected, the
    ///   check of that row is also removed.
    pub fn on_row_click(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        index: usize,
        ctrl: bool,
        shift: bool,
    ) -> InputOutcome {
        Self::tracked(sel, |sel| {
            if shift {
                shift_select_replace_checks(sel, model, index);
            } else if ctrl {
                ctrl_toggle_select_sync_checks(sel, model, index);
            } else {
                sel.select_single(index);
            }
            Some(index)
        })
    }

    /// Realigns the target right before running a command from a double click with a modifier key
    /// (#1737).
    ///
    /// The `WM_LBUTTONDOWN` of the first hit has gone through [`Self::on_row_click`], and Ctrl
    /// toggles and Shift ranges **down to the checks** (#600). The target of a file operation is
    /// the check set, so making only the highlight single does not change the target — with Ctrl it
    /// drags in the row that was the single highlight just before, with Shift the range from the
    /// anchor, and if a row that is already checked is double-clicked with Ctrl, only that row
    /// drops out of the target.
    ///
    /// So the target is decided after returning to `before` (the state kept just before the first
    /// hit):
    ///
    /// - If the double-clicked row was **already checked before the click**, that check set is the
    ///   target (the checks remain and the row is merely highlighted alone).
    /// - If the row is **outside** the checks, the checks are removed and that one row becomes the
    ///   target.
    ///
    /// The target always "includes the row pointed at". If, as with key operations, "if there are
    /// checks, the checks are the target" were applied, then since the way of taking the target
    /// differs by command (opening in a new tab etc. uses the focus; properties, delete etc. use
    /// the checks), when B and C are chosen with Ctrl clicks and then D is Ctrl+double-clicked, it
    /// would split so that D is opened but B and C are deleted (found by checking on a real
    /// machine).
    ///
    /// When there is no `before` (it could not be kept, or it is invalid because the order
    /// changed), the same decision is made with the current check state.
    pub fn on_modifier_dblclick_command(
        sel: &mut SelectionManager,
        before: Option<&SelectionSnapshot>,
        index: usize,
    ) -> InputOutcome {
        Self::tracked(sel, |sel| {
            if let Some(before) = before {
                sel.restore(before);
            }
            if !sel.is_checked(index) {
                sel.clear_checks();
            }
            sel.select_single(index);
            Some(index)
        })
    }

    /// Turns a selection request from assistive technology (MSAA `accSelect` / UIA
    /// `SelectionItemPattern`) into the same selection / check linkage rules as a user operation
    /// ([`Self::on_row_click`]) (#2231).
    ///
    /// If `link_checks` is false (a view with no concept of checks, such as tree mode), the checks
    /// are not touched at all. If true, they are linked by the following rules.
    ///
    /// - [`AccessibleSelect::Take`]: replaces with `index` alone (equivalent to an unmodified
    ///   click). The checks are unchanged.
    /// - [`AccessibleSelect::Extend`]: the same rule as a Shift click (the checks are replaced too
    ///   only when `link_checks`; if false, only the highlight).
    /// - [`AccessibleSelect::Add`]: if already selected, only [`SelectionManager::set_focus`] (no
    ///   inversion, the checks are also unchanged). If unselected, toggles by the same rule as a
    ///   Ctrl click.
    /// - [`AccessibleSelect::Remove`]: [`SelectionManager::deselect`] (not `toggle_select`; it
    ///   also drops the focus). When linked, the check of `index` is also removed.
    /// - [`AccessibleSelect::ExtendAdd`] / [`AccessibleSelect::ExtendRemove`]:
    ///   [`SelectionManager::extend_range_to`] (the accumulating type). When linked, adding checks
    ///   all the rows being highlighted as with `Add` (including a row that was the single
    ///   highlight outside the section), and removing removes the checks of the section that was
    ///   moved. [`SelectionManager::extend_checks_over_range`] (the replacing type) is not used —
    ///   shrinking the range returns to the base, so its meaning drifts from the accumulating
    ///   highlight of `extend_range_to` (even if the range is shrunk the highlight remains, yet
    ///   only the checks would shrink).
    pub fn on_accessible_select(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        index: usize,
        req: AccessibleSelect,
        link_checks: bool,
    ) -> InputOutcome {
        Self::tracked(sel, |sel| {
            match req {
                AccessibleSelect::Take => {
                    sel.select_single(index);
                }
                AccessibleSelect::Extend => {
                    if link_checks {
                        shift_select_replace_checks(sel, model, index);
                    } else {
                        sel.select_range_to(index);
                    }
                }
                AccessibleSelect::Add => {
                    if sel.is_selected(index) {
                        sel.set_focus(index);
                    } else if link_checks {
                        ctrl_toggle_select_sync_checks(sel, model, index);
                    } else {
                        sel.toggle_select(index);
                    }
                }
                AccessibleSelect::Remove => {
                    sel.deselect(index);
                    if link_checks {
                        sel.set_checked(index, false);
                    }
                }
                AccessibleSelect::ExtendAdd | AccessibleSelect::ExtendRemove => {
                    let remove = req == AccessibleSelect::ExtendRemove;
                    let moved = sel.extend_range_to(index, remove);
                    match moved {
                        Some(_) if link_checks && !remove => check_all_highlighted(sel, model),
                        Some((lo, hi)) if link_checks => {
                            for i in lo..=hi {
                                sel.set_checked(i, false);
                            }
                        }
                        _ => {}
                    }
                }
            }
            None
        })
    }

    /// A click on the checkbox area. Except for `..`, selects the row alone and inverts the check.
    ///
    /// As with the current native ListView, a click on the check icon also involves the selection
    /// (focus) of the row. `..` can be neither checked nor selected, so nothing is done.
    pub fn on_checkbox_click(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        index: usize,
    ) -> InputOutcome {
        Self::tracked(sel, |sel| {
            if is_protected(model, index) {
                return None;
            }
            sel.select_single(index);
            sel.toggle_check(index);
            sel.set_mark_anchor(model.stable_id(index));
            Some(index)
        })
    }

    /// A click on the margin (the area with no rows). Clears all of the highlighted selection and
    /// the checks.
    pub fn on_empty_click(sel: &mut SelectionManager) -> InputOutcome {
        Self::tracked(sel, |sel| {
            sel.clear_selection();
            sel.clear_checks();
            None
        })
    }

    /// Selection by the rubber band (a rectangle dragged from the margin) (#838). `rect_indices`
    /// are the display-order indices that intersect the rectangle, returned by
    /// [`Layouter::indices_in_rect`](crate::presentation::itemviews::layouter::Layouter::indices_in_rect)
    /// (ascending).
    ///
    /// `base` is `Some` only with Ctrl (additive): the rectangle is **added** to the selection and
    /// checks at the start of the drag. With `None` (unmodified), it is replaced with the content
    /// of the rectangle. During the drag, "the start state + the current rectangle" is rebuilt by
    /// this function every time, so rows that fall out when the rectangle shrinks return to their
    /// original state.
    ///
    /// The checks (i.e. the set of file-operation targets) are linked to the highlighted selection
    /// just as with Shift / Ctrl clicks (#600, [`Self::on_row_click`]). If they were not linked,
    /// the rows enclosed by the rectangle would be shown as selected yet not be the target of copy
    /// or delete (the target would be empty and fall to the one focused item). `..` is not checked
    /// even by the linkage.
    ///
    /// The focus and anchor are put on the first row of the rectangle (if the rectangle is empty,
    /// cleared only when unmodified). `ensure_visible` is not returned, because scrolling is not
    /// wanted during a drag.
    pub fn on_rubber_band(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        rect_indices: &[usize],
        base: Option<&SelectionSnapshot>,
    ) -> InputOutcome {
        Self::tracked(sel, |sel| {
            // Highlighted selection: for additive, the union with the start state; for replacing,
            // the rectangle only.
            let mut selected = rect_indices.to_vec();
            if let Some(base) = base {
                selected.extend(base.selected.iter().copied());
            }
            sel.replace_selection(selected);

            // Rebuild the checks by the same rule (the base of the addition is the check set at the
            // start).
            sel.clear_checks();
            if let Some(base) = base {
                for &i in &base.checked {
                    sel.set_checked(i, true);
                }
            }
            for &i in rect_indices {
                if !is_protected(model, i) {
                    sel.set_checked(i, true);
                }
            }

            match rect_indices.first() {
                Some(&first) => sel.set_focus(first),
                // An unmodified drag whose rectangle became empty goes to the same state as a click
                // on the margin (neither selection nor focus). While additive, the focus at the
                // start is kept.
                None if base.is_none() => sel.clear_selection(),
                None => {}
            }
            None
        })
    }

    /// Focus movement by the arrows, Home, End and PageUp/Down.
    ///
    /// `page_rows` is the number of (cell) rows in one page (for PageUp/Down). `columns` is the
    /// number of items per row; pass 1 for row-based (details/tree) and the column count for the
    /// grid (#535). Up/down move in steps of `columns` and left/right in steps of 1 (in a row-based
    /// view with `columns == 1`, up/down = ±1 agrees with before, and left/right are not used).
    /// With `shift`, the range is widened.
    ///
    /// With Shift, the checks (i.e. the file-operation targets) are also linked (#1423 M2; the same
    /// reason as the Shift click of #600 and the rubber band of #838 — if not linked, they would be
    /// shown inverted yet not be operation targets). However, unlike a Shift click
    /// ([`Self::on_row_click`]), existing checks outside the range are **not erased**
    /// ([`SelectionManager::extend_checks_over_range`] adds to the checks at the start of the
    /// range). Range selection by keyboard is expected to be used together with Space to add and
    /// subtract the marks of individual rows, so if unrelated marks vanished merely by extending
    /// with Shift, the accumulation with Space would break. Unmodified (`shift == false`) does not
    /// touch the marks at all — it merely moves the cursor.
    pub fn on_nav(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        key: NavKey,
        shift: bool,
        page_rows: usize,
        columns: usize,
    ) -> InputOutcome {
        Self::tracked(sel, |sel| {
            let count = sel.count();
            if count == 0 {
                return None;
            }
            let last = count - 1;
            let page = page_rows.max(1);
            let cols = columns.max(1);
            // The first direction key from an undetermined focus (such as after an empty click)
            // heads to the start / end. A relative-movement key regards "just before the start" as
            // the anchor and selects row 0 (the same as the current native LV).
            let target = match key {
                NavKey::Home => 0,
                NavKey::End => last,
                NavKey::Up => sel.current().map_or(0, |c| c.saturating_sub(cols)),
                NavKey::Down => sel.current().map_or(0, |c| (c + cols).min(last)),
                NavKey::Left => sel.current().map_or(0, |c| c.saturating_sub(1)),
                NavKey::Right => sel.current().map_or(0, |c| (c + 1).min(last)),
                NavKey::PageUp => sel.current().map_or(0, |c| c.saturating_sub(page * cols)),
                NavKey::PageDown => sel.current().map_or(0, |c| (c + page * cols).min(last)),
            };
            sel.move_to(target, shift);
            if shift {
                sel.extend_checks_over_range(|i| is_protected(model, i));
            }
            Some(target)
        })
    }

    /// Focus movement whose destination is decided by the geometry (the grid and group display of
    /// #1291).
    ///
    /// Whereas [`Self::on_nav`] derives the destination by arithmetic on the visible index, this
    /// applies as it is the `target` resolved by the caller (`Layouter`). It is placed here **to
    /// gather the routes that change the selection state into the controller** — if the view side
    /// touched `SelectionManager` directly, it would fall outside the bracket of [`Self::tracked`]
    /// and the recording of changes would leak (#1695).
    ///
    /// The check linkage with Shift is the same as [`Self::on_nav`] (#1423 M2).
    pub fn on_move_to(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        target: usize,
        shift: bool,
    ) -> InputOutcome {
        Self::tracked(sel, |sel| {
            sel.move_to(target, shift);
            if shift {
                sel.extend_checks_over_range(|i| is_protected(model, i));
            }
            Some(target)
        })
    }

    /// Space. Inverts the check of the focused row (not allowed for `..`) and moves the focus to
    /// the next row.
    ///
    /// Equivalent to the current `handle_space_key`: toggles the check and then single-selects the
    /// row below.
    pub fn on_space(sel: &mut SelectionManager, model: &dyn ItemModel) -> InputOutcome {
        Self::tracked(sel, |sel| {
            let index = sel.current()?;
            if is_protected(model, index) {
                return None;
            }
            sel.toggle_check(index);
            sel.set_mark_anchor(model.stable_id(index));
            let next = index + 1;
            if next < sel.count() {
                sel.select_single(next);
                return Some(next);
            }
            None
        })
    }

    /// Ctrl+A (toggle select-all). If there is even one check, clears all; if none, checks
    /// everything except `..`.
    ///
    /// Equivalent to the current `handle_home_key` (inverting by `has_any_checked`).
    pub fn on_toggle_check_all(sel: &mut SelectionManager, model: &dyn ItemModel) -> InputOutcome {
        Self::tracked(sel, |sel| {
            if sel.has_any_checked() {
                sel.clear_checks();
            } else {
                for index in 0..sel.count() {
                    if !is_protected(model, index) {
                        sel.set_checked(index, true);
                    }
                }
            }
            None
        })
    }

    /// Check all / uncheck all (not a toggle). `..` is never checked.
    pub fn on_select_all(sel: &mut SelectionManager, model: &dyn ItemModel, select: bool) {
        for index in 0..sel.count() {
            if select && is_protected(model, index) {
                continue;
            }
            sel.set_checked(index, select);
        }
    }

    /// Inverts the check of `index` (no selection accompanies it). `..` is not inverted.
    pub fn on_toggle_check(sel: &mut SelectionManager, model: &dyn ItemModel, index: usize) {
        if is_protected(model, index) {
            return;
        }
        sel.toggle_check(index);
        sel.set_mark_anchor(model.stable_id(index));
    }

    /// Marks the displayed rows `lo..=hi` (both ends included) at once (additive; `..` is
    /// excluded). The shared part of the 3 range-mark functions (#1346 M1).
    fn mark_range(sel: &mut SelectionManager, model: &dyn ItemModel, lo: usize, hi: usize) {
        for index in lo..=hi {
            if !is_protected(model, index) {
                sel.set_checked(index, true);
            }
        }
    }

    /// Marks from the cursor onward (#1346 M1). Adds the cursor row to the end (both ends included;
    /// `..` is excluded) to the existing marks and updates the anchor to the cursor row. If there
    /// is no cursor, does nothing.
    pub fn on_mark_to_end(sel: &mut SelectionManager, model: &dyn ItemModel) {
        let Some(cursor) = sel.current() else {
            return;
        };
        Self::mark_range(sel, model, cursor, sel.count() - 1);
        sel.set_mark_anchor(model.stable_id(cursor));
    }

    /// Marks up to the cursor (#1346 M1). Adds the start to the cursor row (both ends included;
    /// `..` is excluded) to the existing marks and updates the anchor to the cursor row. If there
    /// is no cursor, does nothing.
    pub fn on_mark_to_start(sel: &mut SelectionManager, model: &dyn ItemModel) {
        let Some(cursor) = sel.current() else {
            return;
        };
        Self::mark_range(sel, model, 0, cursor);
        sel.set_mark_anchor(model.stable_id(cursor));
    }

    /// Range-marks from the previous mark position (the anchor) to the cursor row (#1346 M1; both
    /// ends included in either direction; `..` is excluded). The anchor is held as a stable ID
    /// ([`SelectionManager::mark_anchor`]), so if it cannot be resolved by
    /// [`ItemModel::visible_index_of`] (not recorded, hidden by a filter, etc.), it is treated as
    /// having no anchor, does nothing and returns `false`. The same when there is no cursor. If
    /// applied, updates the anchor to the cursor row and returns `true`.
    pub fn on_mark_range_from_anchor(sel: &mut SelectionManager, model: &dyn ItemModel) -> bool {
        let Some(cursor) = sel.current() else {
            return false;
        };
        let Some(anchor_index) = sel.mark_anchor().and_then(|id| model.visible_index_of(id)) else {
            return false;
        };
        let (lo, hi) = if anchor_index <= cursor {
            (anchor_index, cursor)
        } else {
            (cursor, anchor_index)
        };
        Self::mark_range(sel, model, lo, hi);
        sel.set_mark_anchor(model.stable_id(cursor));
        true
    }

    /// Same-kind mark (#1459 M2, the equivalent of Directory Opus's Select SIMILAR / SIMILARBASE).
    /// Additively marks at once the **displayed** rows of the same kind as the cursor row by the
    /// criterion `kind` (`..` is excluded).
    ///
    /// If `kind` is [`SimilarKind::Extension`], the criterion is "the same kind (file / folder) and
    /// the same extension"; if [`SimilarKind::BaseName`], "the same base name" (the kind does not
    /// matter). The name comparison follows `case` (the rule of the folder shown in the active
    /// pane, #3396), and the caller does not fold case on its own (the convention of #970). As in
    /// [`on_mark_by_names`](Self::on_mark_by_names), [`path_identity::same_name`] decides: an
    /// ordinary Windows folder keeps some spellings apart that share a lowercase form (`K` U+212A
    /// and `k`, #3391).
    ///
    /// When there is no cursor or the cursor row is `..`, does nothing and returns `None`.
    /// Otherwise returns the number of matching rows (including the cursor row itself and rows
    /// already marked) as `Some`. The anchor of the range mark is not moved.
    ///
    /// [`path_identity::same_name`]: crate::infrastructure::path_identity::same_name
    pub fn on_mark_similar(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        kind: SimilarKind,
        case: NameEquivalence,
    ) -> Option<usize> {
        use crate::infrastructure::path_identity::same_name;
        let cursor = sel.current()?;
        if is_protected(model, cursor) {
            return None;
        }
        let cursor_item = model.item_at(cursor)?;
        let cursor_is_dir = cursor_item.is_dir();
        let cursor_part = match kind {
            SimilarKind::Extension => cursor_item.extension_str().map(str::to_string),
            SimilarKind::BaseName => Some(base_name(&cursor_item.name).to_string()),
        };
        // Two parts are alike when both are absent (no extension) or Windows / the rule takes them
        // for one name.
        let alike = |part: Option<&str>| match (part, cursor_part.as_deref()) {
            (Some(part), Some(cursor)) => same_name(case, part, cursor),
            (None, None) => true,
            _ => false,
        };

        let mut matched = 0usize;
        for index in 0..sel.count() {
            if is_protected(model, index) {
                continue;
            }
            let Some(item) = model.item_at(index) else {
                continue;
            };
            let is_match = match kind {
                SimilarKind::Extension => {
                    item.is_dir() == cursor_is_dir && alike(item.extension_str())
                }
                SimilarKind::BaseName => alike(Some(base_name(&item.name))),
            };
            if is_match {
                sel.set_checked(index, true);
                matched += 1;
            }
        }
        Some(matched)
    }

    /// Pattern bulk mark (#860, the confirmation of `G`). Moves the checks of the matching rows as
    /// `spec` prescribes.
    ///
    /// The default (no switch) is to **always check**, adding the matches while keeping the
    /// existing checks (typing `*.bak` after `*.txt` marks both). `-U` removes the checks of the
    /// matching rows, and `-!` **inverts row by row** the matching rows (#1487).
    ///
    /// The inversion of `-!` is a different thing from the **set** toggle of
    /// [`on_toggle_mark_by_pattern`](Self::on_toggle_mark_by_pattern). That one is "if all the
    /// matching rows are already checked, clear; otherwise grant", and moves in the direction of
    /// aligning the check state of the matching rows.
    pub fn on_mark_by_pattern(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        spec: &MarkPatternSpec,
    ) {
        for index in matched_indices(sel, model, spec) {
            match spec.action() {
                MarkAction::Mark => sel.set_checked(index, true),
                MarkAction::Unmark => sel.set_checked(index, false),
                MarkAction::Invert => sel.toggle_check(index),
            }
        }
    }

    /// The toggle of the pattern bulk mark (#860, `mark-pattern-toggle`). If the matching rows are
    /// **all already checked, clear them**; otherwise grant. If there are 0 matches, does nothing.
    ///
    /// That the decision is the opposite of the check-all toggle
    /// ([`on_toggle_check_all`](Self::on_toggle_check_all)), which is "if there is even one, clear
    /// all", is intentional: when the matching rows are partially checked, this falls to **the side
    /// that fills in the shortfall** (the main use is to undo the marks just applied, and it would
    /// be more surprising for everything to vanish because of one row removed by hand).
    ///
    /// **The operation switches of `spec` (`-U` / `-!`) are not consulted** (#1487). The meaning of
    /// this command is "fold / restore the marks applied by the previous pattern", and the
    /// operation is decided by the command side — when this is pressed after confirming an input
    /// that contains `-U`, it cannot be decided what "clearing the clear" would mean. Only the
    /// narrowing of the target (`-D` / `-F` and the matcher) is carried over.
    pub fn on_toggle_mark_by_pattern(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        spec: &MarkPatternSpec,
    ) {
        let matched = matched_indices(sel, model, spec);
        if matched.is_empty() {
            return;
        }
        let checked = !matched.iter().all(|&index| sel.is_checked(index));
        for index in matched {
            sel.set_checked(index, checked);
        }
    }

    /// Invert checks (#860, `Shift+Home`). Inverts the check of each row except `..`.
    pub fn on_invert_checks(sel: &mut SelectionManager, model: &dyn ItemModel) {
        for index in 0..sel.count() {
            if !is_protected(model, index) {
                sel.toggle_check(index);
            }
        }
    }

    /// Folder compare mark (#861, `compare-mark`). Matches against the opposite pane's index
    /// `other` and checks the rows that satisfy `criteria`.
    ///
    /// The grant is additive, and neither existing checks nor the checks of rows that did not match
    /// are removed (the same semantics as the pattern bulk mark
    /// [`on_mark_by_pattern`](Self::on_mark_by_pattern)). Running twice with different conditions
    /// yields the union, and removal is handled by `Home` (the all-mark toggle).
    ///
    /// The matching target is **only the displayed rows** (for the same reason as
    /// [`matched_indices`], rows hidden by the instant filter are not marked). `..` is always
    /// excluded.
    pub fn on_mark_by_compare(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        other: &FolderIndex,
        criteria: CompareCriteria,
    ) {
        for index in 0..sel.count() {
            if is_protected(model, index) {
                continue;
            }
            let Some(item) = model.item_at(index) else {
                continue;
            };
            if other.diff_of(item).matches(criteria) {
                sel.set_checked(index, true);
            }
        }
    }

    /// Collects the **real paths** of the checked rows in display order (#1407, carrying marks
    /// across a re-enumeration).
    ///
    /// A re-enumeration does not carry over stable IDs (the new model renumbers from the
    /// enumeration result), so carrying over needs a key derived from the content. So the **path**
    /// is used — a name is not enough: search results (`search://`) flatten multiple folders, so
    /// **files of the same name from different places can be lined up at the same time**. If it
    /// were restored by name, a mark on only one of them would spread to both by the
    /// re-enumeration, and the subsequent delete / move would be directed at more files than
    /// intended (the PR#1648 review P2). The same reason that the restoration of the cursor (#1049)
    /// takes the real path as the first candidate.
    ///
    /// **No fallback to the name is provided.** The cursor is looked up again by name in order to
    /// follow a rename, but doing the same with marks would bring back the spreading above. The
    /// mark of a renamed item is dropped (the narrow side).
    ///
    /// What is collected is **only the rows the model currently holds as checked**. Checks hidden
    /// by the instant filter (#642) are in the view side's backup and cannot be seen from here.
    pub fn checked_paths(sel: &SelectionManager, model: &dyn ItemModel) -> Vec<std::path::PathBuf> {
        sel.checked_indices()
            .into_iter()
            .filter_map(|index| model.item_at(index).map(|item| item.path.clone()))
            .collect()
    }

    /// Leaves only the rows in `paths` checked (#1407). The checks of rows not in it are
    /// **dropped** (a replacement, not an addition). `..` is never checked.
    ///
    /// It is not additive because this is the entry point for "returning to the state before the
    /// re-enumeration". If additive, then when something was checked before the call, the set would
    /// become wider than the one that should have been carried over — marks are the target of file
    /// operations, so it must not fall to the wide side.
    pub fn on_set_checks_by_path(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        paths: &std::collections::HashSet<std::path::PathBuf>,
    ) {
        for index in 0..sel.count() {
            let checked = !is_protected(model, index)
                && model
                    .item_at(index)
                    .is_some_and(|item| paths.contains(&item.path));
            sel.set_checked(index, checked);
        }
    }

    /// The **names** of the checked rows (display order, #1459 M3). The collection point for using
    /// names as the collation key when copying marks over to the opposite pane.
    ///
    /// [`checked_paths`](Self::checked_paths) uses paths in order to carry across a re-enumeration
    /// of the same folder, but here the result is handed **to the opposite pane**, so a path has no
    /// meaning (a path in the other pane points at a different real entity, and in the cloud
    /// (Google Drive / Box) the path is an ID and cannot serve as a collation key). It looks up by
    /// name, and the identity of names is decided by the caller from the FS of both panes and
    /// passed in (the convention of #970).
    ///
    /// What is collected is **only the rows the model currently holds as checked**. Checks hidden
    /// by the instant filter are in the view side's backup and cannot be seen from here. `..` is
    /// not included.
    pub fn checked_names(sel: &SelectionManager, model: &dyn ItemModel) -> Vec<String> {
        sel.checked_indices()
            .into_iter()
            .filter_map(|index| model.item_at(index).map(|item| item.name.clone()))
            .collect()
    }

    /// Additively checks the **displayed** rows whose name is one of `names` by the rule `case`
    /// (#1459 M3, copying marks over to the opposite pane). The existing checks are kept (the same
    /// semantics as the other mark-type commands). `..` is never checked.
    ///
    /// The key only gathers the candidates and [`path_identity::same_name`] decides: an ordinary
    /// Windows folder keeps some names apart that share a lowercase form (#3392). The return value
    /// is the number of matching rows (including rows already checked).
    ///
    /// [`path_identity::same_name`]: crate::infrastructure::path_identity::same_name
    pub fn on_mark_by_names(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        names: &[String],
        case: NameEquivalence,
    ) -> usize {
        use crate::infrastructure::path_identity::same_name;
        let mut by_key: std::collections::HashMap<String, Vec<&str>> =
            std::collections::HashMap::new();
        for name in names {
            by_key.entry(case.name_key(name)).or_default().push(name);
        }
        let mut matched = 0usize;
        for index in 0..sel.count() {
            if is_protected(model, index) {
                continue;
            }
            let Some(item) = model.item_at(index) else {
                continue;
            };
            let same_key = by_key.get(&case.name_key(&item.name));
            if same_key.is_some_and(|c| c.iter().any(|name| same_name(case, name, &item.name))) {
                sel.set_checked(index, true);
                matched += 1;
            }
        }
        matched
    }

    /// Additively checks the rows whose **display-order index** is in `indices` (#2293, mark-all
    /// during a search). The existing checks are kept (the same semantics as the other mark-type
    /// commands). `..` is never checked. Out-of-range indices are ignored.
    ///
    /// Unlike [`on_mark_by_names`](Self::on_mark_by_names), it decides by index rather than by name
    /// because, in a view that flattens multiple folders like `search://`, name matching would also
    /// pick up non-matching rows of the same name — the caller passes the set of indices for which
    /// the per-row match decision is already done, as it is. The return value is the number of rows
    /// that matched (excluding protected rows).
    pub fn on_mark_indices(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        indices: &[usize],
    ) -> usize {
        let mut matched = 0usize;
        let count = sel.count();
        for &index in indices {
            if index >= count || is_protected(model, index) {
                continue;
            }
            sel.set_checked(index, true);
            matched += 1;
        }
        matched
    }
}

/// For the base-name comparison of the same-kind mark (#1459 M2,
/// [`ItemListController::on_mark_similar`]), takes out of a file name the part before the last
/// `.`.
///
/// `Path::file_stem` is not used — because it **reads a `/` or `\` inside the display name as a
/// separator** (`file_stem` is specified to take out the last component of the `Path` and then
/// strip the extension, so if the name contains the same characters as a path separator, it gets
/// torn off partway). Here it is handled purely as a string, splitting before and after the last
/// `.`. For a name that has only a leading `.` (`.gitignore`), `rsplit_once` returns
/// `("", "gitignore")`, but the empty stem is not taken and the whole name is used (the same as
/// the behavior of the previous `file_stem`).
fn base_name(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => name,
    }
}

/// The display-order indices of the rows that match `spec` (excluding `..`) (#860 / #1487 /
/// #1459).
///
/// The matching target is **only the displayed rows** (rows hidden by the instant filter do not
/// match). If a row that is not visible were marked, the target of the subsequent file operation
/// could no longer be read off the screen.
///
/// The matcher ([`MarkPatternSpec::matcher`]) is built only once before the scan — if built per
/// item, the lowercasing and the date time-zone resolution on the `ItemCondition` side would be
/// repeated as many times as there are items. The conditions on size, date and attributes require
/// the entity (`FileItem`), so it is looked up from [`ItemModel::item_at`].
fn matched_indices(
    sel: &SelectionManager,
    model: &dyn ItemModel,
    spec: &MarkPatternSpec,
) -> Vec<usize> {
    let matcher = spec.matcher();
    (0..sel.count())
        .filter(|&index| !is_protected(model, index))
        .filter(|&index| {
            model
                .item_at(index)
                .is_some_and(|item| matcher.matches(item, model.metadata_at(index)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::item_model::{ItemRoles, SortRole};

    /// A minimal model representing `..` plus n ordinary rows. Display order 0 is `..`.
    struct TestModel {
        count: usize,
    }

    impl ItemModel for TestModel {
        fn count(&self) -> usize {
            self.count
        }
        fn data(&self, index: usize) -> Option<ItemRoles> {
            if index >= self.count {
                return None;
            }
            let name = if index == 0 {
                "..".to_string()
            } else {
                format!("item{index}")
            };
            Some(ItemRoles {
                name,
                size_text: String::new(),
                type_text: String::new(),
                modified_text: String::new(),
                location_text: String::new(),
                icon: crate::application::item_model::IconRef::default(),
                is_dir: index == 0,
                level: 0,
                expandable: false,
                expanded: false,
                ..Default::default()
            })
        }
        fn sort_role(&self) -> SortRole {
            SortRole::Name
        }
        fn set_sort_role(&mut self, _role: SortRole) {}
        fn is_expanded(&self, _index: usize) -> bool {
            false
        }
        fn set_expanded(&mut self, _index: usize, _expanded: bool) {}
        // `stable_id` stays the default (identity). So that the tests of the range mark (#1346 M1)
        // can resolve the anchor, only `visible_index_of`, which returns `None` by default, is
        // overridden to match the identity.
        fn visible_index_of(&self, id: usize) -> Option<usize> {
            (id < self.count).then_some(id)
        }
    }

    fn setup(count: usize) -> (SelectionManager, TestModel) {
        let mut sel = SelectionManager::new();
        sel.set_count(count);
        (sel, TestModel { count })
    }

    /// A model with `..` first, followed by arbitrary names and kinds (for matching the pattern
    /// bulk mark #860 / #1487 / #1459). Matching the size condition (#1459) needs the entity
    /// `FileItem`, so a row holds the `FileItem` itself rather than a string and a kind (implements
    /// [`item_at`](ItemModel::item_at)).
    struct NamedModel {
        rows: Vec<crate::domain::file_system::FileItem>,
        /// The metadata per row (#2578). By default all rows are unscanned. `..` is the leading
        /// `Scanned(None)`.
        metas: Vec<crate::application::item_model::MetadataKey>,
    }

    impl NamedModel {
        /// Builds a model with `..` added at display order 0. Rows given only a name are all
        /// treated as files.
        fn new(names: &[&str]) -> Self {
            Self::with_kinds(&names.iter().map(|n| (*n, false)).collect::<Vec<_>>())
        }

        /// Builds it specifying even the kind (`is_dir`) (`-D` / `-F` of #1487).
        fn with_kinds(rows: &[(&str, bool)]) -> Self {
            let mut all = vec![Self::item("..", true, 0)];
            all.extend(rows.iter().map(|(n, d)| Self::item(n, *d, 0)));
            Self::from_rows(all)
        }

        fn from_rows(rows: Vec<crate::domain::file_system::FileItem>) -> Self {
            use crate::application::item_model::MetadataKey;
            let metas = rows
                .iter()
                .map(|r| {
                    if r.is_dir() {
                        MetadataKey::Scanned(None)
                    } else {
                        MetadataKey::Unscanned
                    }
                })
                .collect();
            Self { rows, metas }
        }

        /// Builds it specifying even the scanned width (`None` is unscanned) (the `width:`
        /// condition of #2578). All rows are treated as files.
        fn with_widths(rows: &[(&str, Option<u32>)]) -> Self {
            use crate::application::item_model::MetadataKey;
            use crate::domain::item_metadata::{ItemMetadata, MetadataSortValues};
            let mut model = Self::new(&rows.iter().map(|(n, _)| *n).collect::<Vec<_>>());
            for (i, (_, width)) in rows.iter().enumerate() {
                if let Some(width) = width {
                    model.metas[i + 1] = MetadataKey::Scanned(Some(MetadataSortValues::from(
                        std::sync::Arc::new(ItemMetadata {
                            width: Some(*width),
                            ..Default::default()
                        }),
                    )));
                }
            }
            model
        }

        /// Builds it specifying even the size (the `size:` condition of #1459). All rows are
        /// treated as files.
        fn with_sizes(rows: &[(&str, u64)]) -> Self {
            let mut all = vec![Self::item("..", true, 0)];
            all.extend(rows.iter().map(|(n, size)| Self::item(n, false, *size)));
            Self::from_rows(all)
        }

        fn item(name: &str, is_dir: bool, size: u64) -> crate::domain::file_system::FileItem {
            crate::domain::file_system::FileItem::new(
                name.to_string(),
                std::path::PathBuf::from(format!(r"C:\dir\{name}")),
                if is_dir {
                    crate::domain::file_system::FileType::Directory
                } else {
                    crate::domain::file_system::FileType::File
                },
                size,
                None,
                0,
            )
        }
    }

    impl ItemModel for NamedModel {
        fn count(&self) -> usize {
            self.rows.len()
        }
        fn data(&self, index: usize) -> Option<ItemRoles> {
            let item = self.rows.get(index)?;
            Some(ItemRoles {
                name: item.name.clone(),
                is_dir: item.is_dir(),
                ..Default::default()
            })
        }
        fn item_at(&self, index: usize) -> Option<&crate::domain::file_system::FileItem> {
            self.rows.get(index)
        }
        fn metadata_at(
            &self,
            index: usize,
        ) -> Option<&crate::application::item_model::MetadataKey> {
            self.metas.get(index)
        }
        fn sort_role(&self) -> SortRole {
            SortRole::Name
        }
        fn set_sort_role(&mut self, _role: SortRole) {}
        fn is_expanded(&self, _index: usize) -> bool {
            false
        }
        fn set_expanded(&mut self, _index: usize, _expanded: bool) {}
    }

    fn setup_named(names: &[&str]) -> (SelectionManager, NamedModel) {
        with_model(NamedModel::new(names))
    }

    /// Starts with a list that specifies even the kind (#1487).
    fn setup_kinds(rows: &[(&str, bool)]) -> (SelectionManager, NamedModel) {
        with_model(NamedModel::with_kinds(rows))
    }

    /// Starts with a list that specifies even the size (#1459).
    fn setup_sizes(rows: &[(&str, u64)]) -> (SelectionManager, NamedModel) {
        with_model(NamedModel::with_sizes(rows))
    }

    fn with_model(model: NamedModel) -> (SelectionManager, NamedModel) {
        let mut sel = SelectionManager::new();
        sel.set_count(model.count());
        (sel, model)
    }

    fn matcher(pattern: &str) -> MarkPatternSpec {
        MarkPatternSpec::parse(pattern).expect("a non-empty pattern")
    }

    #[test]
    fn row_click_variants() {
        let (mut sel, m) = setup(10);
        ItemListController::on_row_click(&mut sel, &m, 2, false, false);
        assert_eq!(sel.selected_indices(), vec![2]);
        // Add with Ctrl.
        ItemListController::on_row_click(&mut sel, &m, 5, true, false);
        assert_eq!(sel.selected_indices(), vec![2, 5]);
        // 5..=7 with Shift (the anchor is the preceding 5).
        ItemListController::on_row_click(&mut sel, &m, 7, false, true);
        assert_eq!(sel.selected_indices(), vec![5, 6, 7]);
    }

    #[test]
    fn single_click_does_not_touch_checks() {
        let (mut sel, m) = setup(10);
        sel.set_checked(3, true);
        // An unmodified single click is not linked to checks (existing checks are kept too).
        ItemListController::on_row_click(&mut sel, &m, 5, false, false);
        assert_eq!(sel.selected_indices(), vec![5]);
        assert_eq!(sel.checked_indices(), vec![3]);
    }

    #[test]
    fn ctrl_click_syncs_check_with_selection() {
        let (mut sel, m) = setup(10);
        // A Ctrl click turns the selection On → the check is On too.
        ItemListController::on_row_click(&mut sel, &m, 2, true, false);
        assert_eq!(sel.selected_indices(), vec![2]);
        assert_eq!(sel.checked_indices(), vec![2]);
        // Add another row with a further Ctrl click.
        ItemListController::on_row_click(&mut sel, &m, 5, true, false);
        assert_eq!(sel.checked_indices(), vec![2, 5]);
        // Ctrl-clicking the same row again turns the selection Off → the check is Off too.
        ItemListController::on_row_click(&mut sel, &m, 2, true, false);
        assert_eq!(sel.selected_indices(), vec![5]);
        assert_eq!(sel.checked_indices(), vec![5]);
    }

    #[test]
    fn ctrl_click_also_checks_previously_highlighted() {
        let (mut sel, m) = setup(10);
        // A single click only highlights (does not check).
        ItemListController::on_row_click(&mut sel, &m, 2, false, false);
        assert_eq!(sel.selected_indices(), vec![2]);
        assert!(!sel.has_any_checked());
        // Adding to the selection with a Ctrl+click also checks the preceding highlight (2).
        ItemListController::on_row_click(&mut sel, &m, 5, true, false);
        assert_eq!(sel.selected_indices(), vec![2, 5]);
        assert_eq!(sel.checked_indices(), vec![2, 5]);
    }

    #[test]
    fn accessible_take_keeps_checks() {
        let (mut sel, m) = setup(10);
        sel.set_checked(3, true);
        ItemListController::on_row_click(&mut sel, &m, 2, false, false);
        ItemListController::on_accessible_select(&mut sel, &m, 5, AccessibleSelect::Take, true);
        assert_eq!(sel.selected_indices(), vec![5]);
        assert_eq!(sel.checked_indices(), vec![3]);
    }

    #[test]
    fn accessible_extend_replaces_checks_like_shift_click() {
        let (mut sel_a, m) = setup(10);
        ItemListController::on_row_click(&mut sel_a, &m, 2, false, false);
        ItemListController::on_row_click(&mut sel_a, &m, 7, false, true);

        let (mut sel_b, _) = setup(10);
        ItemListController::on_row_click(&mut sel_b, &m, 2, false, false);
        ItemListController::on_accessible_select(&mut sel_b, &m, 7, AccessibleSelect::Extend, true);

        assert_eq!(sel_a.selected_indices(), sel_b.selected_indices());
        assert_eq!(sel_a.checked_indices(), sel_b.checked_indices());

        // `..` (index 0) is not checked even if included in the range.
        let (mut sel_dot, m2) = setup(10);
        ItemListController::on_accessible_select(
            &mut sel_dot,
            &m2,
            0,
            AccessibleSelect::Take,
            true,
        );
        ItemListController::on_accessible_select(
            &mut sel_dot,
            &m2,
            3,
            AccessibleSelect::Extend,
            true,
        );
        assert_eq!(sel_dot.selected_indices(), vec![0, 1, 2, 3]);
        assert_eq!(sel_dot.checked_indices(), vec![1, 2, 3]);
    }

    #[test]
    fn accessible_add_checks_all_highlighted() {
        let (mut sel, m) = setup(10);
        ItemListController::on_accessible_select(&mut sel, &m, 2, AccessibleSelect::Take, true);
        ItemListController::on_accessible_select(&mut sel, &m, 5, AccessibleSelect::Add, true);
        assert_eq!(sel.selected_indices(), vec![2, 5]);
        assert_eq!(sel.checked_indices(), vec![2, 5]);
    }

    #[test]
    fn accessible_add_on_selected_is_noop() {
        let (mut sel, m) = setup(10);
        ItemListController::on_accessible_select(&mut sel, &m, 2, AccessibleSelect::Take, true);
        ItemListController::on_accessible_select(&mut sel, &m, 2, AccessibleSelect::Add, true);
        assert_eq!(sel.selected_indices(), vec![2]);
        assert!(!sel.has_any_checked());
    }

    #[test]
    fn accessible_remove_unchecks() {
        let (mut sel, m) = setup(10);
        ItemListController::on_accessible_select(&mut sel, &m, 2, AccessibleSelect::Take, true);
        ItemListController::on_accessible_select(&mut sel, &m, 5, AccessibleSelect::Add, true);
        ItemListController::on_accessible_select(&mut sel, &m, 5, AccessibleSelect::Remove, true);
        assert_eq!(sel.selected_indices(), vec![2]);
        assert_eq!(sel.checked_indices(), vec![2]);
    }

    #[test]
    fn accessible_extend_add_then_shrink_keeps_checks() {
        let (mut sel, m) = setup(15);
        ItemListController::on_accessible_select(&mut sel, &m, 2, AccessibleSelect::Take, true);
        ItemListController::on_accessible_select(
            &mut sel,
            &m,
            10,
            AccessibleSelect::ExtendAdd,
            true,
        );
        ItemListController::on_accessible_select(
            &mut sel,
            &m,
            5,
            AccessibleSelect::ExtendAdd,
            true,
        );
        let expected: Vec<usize> = (2..=10).collect();
        assert_eq!(sel.selected_indices(), expected);
        assert_eq!(sel.checked_indices(), expected);
    }

    /// A row that was the single highlight outside the section is also checked at the moment the
    /// range is added (the same additive rule as `Add`). If checks were applied only to the
    /// section, row 2 would silently drop out of the operation target while still shown inverted.
    #[test]
    fn accessible_extend_add_checks_highlight_outside_the_range() {
        let (mut sel, m) = setup(15);
        ItemListController::on_accessible_select(&mut sel, &m, 2, AccessibleSelect::Take, true);
        // Moving only the focus (MSAA's SELFLAG_TAKEFOCUS alone) also moves the anchor to 7.
        sel.set_focus(7);
        ItemListController::on_accessible_select(
            &mut sel,
            &m,
            9,
            AccessibleSelect::ExtendAdd,
            true,
        );
        assert_eq!(sel.selected_indices(), vec![2, 7, 8, 9]);
        assert_eq!(sel.checked_indices(), vec![2, 7, 8, 9]);
    }

    /// Even when a range is added, `..` (display order 0) is not checked.
    #[test]
    fn accessible_extend_add_skips_parent_entry() {
        let (mut sel, m) = setup(10);
        ItemListController::on_accessible_select(&mut sel, &m, 0, AccessibleSelect::Take, true);
        ItemListController::on_accessible_select(
            &mut sel,
            &m,
            3,
            AccessibleSelect::ExtendAdd,
            true,
        );
        assert_eq!(sel.selected_indices(), vec![0, 1, 2, 3]);
        assert_eq!(sel.checked_indices(), vec![1, 2, 3]);
    }

    #[test]
    fn accessible_extend_remove_unchecks_range() {
        let (mut sel, m) = setup(15);
        ItemListController::on_accessible_select(&mut sel, &m, 2, AccessibleSelect::Take, true);
        ItemListController::on_accessible_select(
            &mut sel,
            &m,
            10,
            AccessibleSelect::ExtendAdd,
            true,
        );
        ItemListController::on_accessible_select(
            &mut sel,
            &m,
            10,
            AccessibleSelect::ExtendRemove,
            true,
        );
        assert!(sel.selected_indices().is_empty());
        assert!(sel.checked_indices().is_empty());
    }

    #[test]
    fn accessible_select_without_link_leaves_checks() {
        let (mut sel, m) = setup(10);
        ItemListController::on_accessible_select(&mut sel, &m, 2, AccessibleSelect::Take, false);
        ItemListController::on_accessible_select(&mut sel, &m, 5, AccessibleSelect::Extend, false);
        ItemListController::on_accessible_select(&mut sel, &m, 6, AccessibleSelect::Add, false);
        ItemListController::on_accessible_select(
            &mut sel,
            &m,
            9,
            AccessibleSelect::ExtendAdd,
            false,
        );
        ItemListController::on_accessible_select(&mut sel, &m, 6, AccessibleSelect::Remove, false);
        ItemListController::on_accessible_select(
            &mut sel,
            &m,
            9,
            AccessibleSelect::ExtendRemove,
            false,
        );
        assert!(sel.checked_indices().is_empty());
    }

    const ALL_ACCESSIBLE_SELECTS: [AccessibleSelect; 6] = [
        AccessibleSelect::Take,
        AccessibleSelect::Extend,
        AccessibleSelect::ExtendAdd,
        AccessibleSelect::ExtendRemove,
        AccessibleSelect::Add,
        AccessibleSelect::Remove,
    ];

    #[test]
    fn accessible_keeps_single_allows_requests_that_end_single() {
        // From a state where nothing is selected (and there is no anchor either), any request fits
        // within 1 item or fewer.
        let (sel, _) = setup(10);
        for req in ALL_ACCESSIBLE_SELECTS {
            assert!(accessible_select_keeps_single(&sel, 4, req), "{req:?}");
        }
        // If only itself is selected (and the anchor is itself too), adding and extending also stay
        // single.
        let (mut sel, _) = setup(10);
        sel.select_single(4);
        for req in ALL_ACCESSIBLE_SELECTS {
            assert!(accessible_select_keeps_single(&sel, 4, req), "{req:?}");
        }
        // Even if another node is selected, replace and remove requests are accepted.
        for req in [
            AccessibleSelect::Take,
            AccessibleSelect::Remove,
            AccessibleSelect::ExtendRemove,
        ] {
            assert!(accessible_select_keeps_single(&sel, 7, req), "{req:?}");
        }
    }

    #[test]
    fn accessible_keeps_single_rejects_requests_that_grow_the_selection() {
        let (mut sel, _) = setup(10);
        sel.select_single(2);
        for req in [
            AccessibleSelect::Add,
            AccessibleSelect::Extend,
            AccessibleSelect::ExtendAdd,
        ] {
            assert!(!accessible_select_keeps_single(&sel, 5, req), "{req:?}");
        }
        // Moving only the focus (`SELFLAG_TAKEFOCUS` alone) also moves the anchor, away from the
        // selection (2). The range is read from the anchor, so the replacement range to the anchor
        // is single, and to anything other than the anchor it is 2 or more items.
        sel.set_focus(5);
        assert_eq!(sel.selected_indices(), vec![2]);
        assert!(accessible_select_keeps_single(
            &sel,
            5,
            AccessibleSelect::Extend
        ));
        assert!(!accessible_select_keeps_single(
            &sel,
            7,
            AccessibleSelect::Extend
        ));
        // The selected 2 remains, so an add request is rejected even on the anchor.
        assert!(!accessible_select_keeps_single(
            &sel,
            5,
            AccessibleSelect::ExtendAdd
        ));
        assert!(!accessible_select_keeps_single(
            &sel,
            5,
            AccessibleSelect::Add
        ));
    }

    /// The predicate agrees with "is the actually applied result at most 1 item" (#2238). Matched
    /// against the states reachable in the tree (empty, single selection, after removing the
    /// selection, after moving only the focus) with all requests and all rows.
    #[test]
    fn accessible_keeps_single_matches_the_applied_result() {
        const N: usize = 4;
        let mut starts: Vec<(String, SelectionManager)> = Vec::new();
        starts.push(("fresh".into(), setup(N).0));
        for s in 0..N {
            let (mut sel, _) = setup(N);
            sel.select_single(s);
            starts.push((format!("single({s})"), sel));
            let (mut sel, _) = setup(N);
            sel.select_single(s);
            sel.deselect(s);
            starts.push((format!("deselected({s})"), sel));
            for f in 0..N {
                let (mut sel, _) = setup(N);
                sel.select_single(s);
                sel.set_focus(f);
                starts.push((format!("single({s})+focus({f})"), sel));
            }
        }
        let m = TestModel { count: N };
        for (label, start) in &starts {
            for req in ALL_ACCESSIBLE_SELECTS {
                for index in 0..N {
                    let expected = accessible_select_keeps_single(start, index, req);
                    // SelectionManager cannot be cloned, so restore from the snapshot and apply the
                    // same steps.
                    let mut sel = SelectionManager::new();
                    sel.set_count(N);
                    sel.restore(&start.snapshot());
                    ItemListController::on_accessible_select(&mut sel, &m, index, req, false);
                    assert_eq!(
                        expected,
                        sel.selected_count() <= 1,
                        "{label} / {req:?} → {index}: after applying {:?}",
                        sel.selected_indices()
                    );
                }
            }
        }
    }

    #[test]
    fn ctrl_click_preserves_unrelated_checks() {
        let (mut sel, m) = setup(10);
        // An existing check unrelated to the highlight, such as one that came from a checkbox.
        sel.set_checked(8, true);
        ItemListController::on_row_click(&mut sel, &m, 2, false, false);
        ItemListController::on_row_click(&mut sel, &m, 5, true, false);
        // Keeping the existing 8, additively check the highlights 2 and 5.
        assert_eq!(sel.checked_indices(), vec![2, 5, 8]);
    }

    #[test]
    fn ctrl_click_on_parent_dir_does_not_check() {
        let (mut sel, m) = setup(5);
        // ".." is highlighted by a Ctrl click but not checked.
        ItemListController::on_row_click(&mut sel, &m, 0, true, false);
        assert_eq!(sel.selected_indices(), vec![0]);
        assert!(!sel.has_any_checked());
    }

    #[test]
    fn shift_click_replaces_checks_over_range() {
        let (mut sel, m) = setup(10);
        // Place an existing check outside the range.
        sel.set_checked(8, true);
        // Put the anchor at 3, then range-select 3..=6 with a Shift click.
        ItemListController::on_row_click(&mut sel, &m, 3, false, false);
        ItemListController::on_row_click(&mut sel, &m, 6, false, true);
        assert_eq!(sel.selected_indices(), vec![3, 4, 5, 6]);
        // The checks are replaced by the highlight range, and the existing check outside the range
        // disappears.
        assert_eq!(sel.checked_indices(), vec![3, 4, 5, 6]);
    }

    /// When a range made by a Shift click is shrunk with Shift+↑, the checks of the rows that fall
    /// out are also removed (#1423).
    ///
    /// If the Shift click applied the checks through a route other than range checking, the base
    /// would be discarded, and the following Shift+↑ would take in the 6 applied by the click as
    /// the base — a row that fell out of the inverted display would remain in the operation target.
    #[test]
    fn shift_nav_shrinks_a_range_made_by_shift_click() {
        let (mut sel, m) = setup(10);
        ItemListController::on_row_click(&mut sel, &m, 2, false, false);
        ItemListController::on_row_click(&mut sel, &m, 6, false, true);
        assert_eq!(sel.checked_indices(), vec![2, 3, 4, 5, 6]);
        ItemListController::on_nav(&mut sel, &m, NavKey::Up, true, 3, 1);
        assert_eq!(sel.selected_indices(), vec![2, 3, 4, 5]);
        assert_eq!(sel.checked_indices(), vec![2, 3, 4, 5]);
    }

    #[test]
    fn shift_click_range_excludes_parent_dir() {
        let (mut sel, m) = setup(5);
        // Put the anchor at 0 (".."), and range-select 0..=2 with Shift.
        ItemListController::on_row_click(&mut sel, &m, 0, false, false);
        ItemListController::on_row_click(&mut sel, &m, 2, false, true);
        // The highlight includes "..", but the checks exclude "..".
        assert_eq!(sel.selected_indices(), vec![0, 1, 2]);
        assert_eq!(sel.checked_indices(), vec![1, 2]);
    }

    #[test]
    fn checkbox_click_skips_parent_dir() {
        let (mut sel, m) = setup(5);
        // ".." can be neither checked nor selected.
        ItemListController::on_checkbox_click(&mut sel, &m, 0);
        assert!(!sel.has_any_checked());
        assert_eq!(sel.current(), None);
        // An ordinary row toggles the check and is single-selected.
        ItemListController::on_checkbox_click(&mut sel, &m, 2);
        assert_eq!(sel.checked_indices(), vec![2]);
        assert_eq!(sel.selected_indices(), vec![2]);
        assert_eq!(sel.current(), Some(2));
        ItemListController::on_checkbox_click(&mut sel, &m, 2);
        assert!(!sel.has_any_checked());
    }

    /// Marks from the cursor onward (#1346 M1). Existing marks (above the cursor) are kept, and
    /// unmarked rows above the cursor do not increase.
    #[test]
    fn mark_to_end_adds_from_cursor_keeps_existing() {
        let (mut sel, m) = setup(10);
        sel.set_checked(1, true);
        sel.select_single(5);
        ItemListController::on_mark_to_end(&mut sel, &m);
        assert_eq!(sel.checked_indices(), vec![1, 5, 6, 7, 8, 9]);
    }

    /// Marks up to the cursor (#1346 M1). `..` (index 0) is not marked, and 1..=cursor are marked.
    #[test]
    fn mark_to_start_skips_parent_dir() {
        let (mut sel, m) = setup(10);
        sel.select_single(4);
        ItemListController::on_mark_to_start(&mut sel, &m);
        assert_eq!(sel.checked_indices(), vec![1, 2, 3, 4]);
    }

    /// Range mark from the previous mark position (#1346 M1). After on_space records the anchor,
    /// the cursor is moved, and the range mark marks the section with both ends included. The same
    /// for the opposite direction (the cursor above the anchor).
    #[test]
    fn mark_range_from_anchor_after_space() {
        let (mut sel, m) = setup(10);
        sel.select_single(2);
        ItemListController::on_space(&mut sel, &m); // toggles 2, anchor = 2, cursor → 3.
        assert_eq!(sel.checked_indices(), vec![2]);
        sel.select_single(6);
        let applied = ItemListController::on_mark_range_from_anchor(&mut sel, &m);
        assert!(applied);
        assert_eq!(sel.checked_indices(), vec![2, 3, 4, 5, 6]);

        // Opposite direction: from the anchor (6) to the cursor (1).
        sel.select_single(1);
        let applied = ItemListController::on_mark_range_from_anchor(&mut sel, &m);
        assert!(applied);
        assert_eq!(sel.checked_indices(), vec![1, 2, 3, 4, 5, 6]);
    }

    /// Without an anchor, the range mark does nothing (`false`, checks unchanged).
    #[test]
    fn mark_range_without_anchor_is_noop() {
        let (mut sel, m) = setup(10);
        sel.select_single(3);
        sel.set_checked(5, true);
        let applied = ItemListController::on_mark_range_from_anchor(&mut sel, &m);
        assert!(!applied);
        assert_eq!(sel.checked_indices(), vec![5]);
    }

    /// on_checkbox_click / on_toggle_check record the anchor, but do not record it for an operation
    /// on `..` (#1346 M1).
    #[test]
    fn checkbox_click_and_toggle_check_set_anchor() {
        let (mut sel, m) = setup(10);
        assert_eq!(sel.mark_anchor(), None);
        ItemListController::on_checkbox_click(&mut sel, &m, 0);
        assert_eq!(
            sel.mark_anchor(),
            None,
            "the anchor is not recorded for `..`"
        );
        ItemListController::on_checkbox_click(&mut sel, &m, 3);
        assert_eq!(sel.mark_anchor(), Some(3));

        sel.set_mark_anchor(None);
        ItemListController::on_toggle_check(&mut sel, &m, 0);
        assert_eq!(
            sel.mark_anchor(),
            None,
            "the anchor is not recorded for `..`"
        );
        ItemListController::on_toggle_check(&mut sel, &m, 4);
        assert_eq!(sel.mark_anchor(), Some(4));
    }

    /// The 3 range-mark operations update the anchor to the stable ID of the cursor row after
    /// running (#1346 M1).
    #[test]
    fn range_commands_move_anchor_to_cursor() {
        let (mut sel, m) = setup(10);
        sel.select_single(2);
        ItemListController::on_mark_to_end(&mut sel, &m);
        assert_eq!(sel.mark_anchor(), Some(2));

        sel.select_single(3);
        ItemListController::on_mark_to_start(&mut sel, &m);
        assert_eq!(sel.mark_anchor(), Some(3));

        sel.select_single(6);
        assert!(ItemListController::on_mark_range_from_anchor(&mut sel, &m));
        assert_eq!(sel.mark_anchor(), Some(6));
    }

    /// The same-kind mark by extension (#1459 M2) also matches the kind. For the cursor `a.txt` (a
    /// file), `b.txt` of the same kind and extension is marked, while `c.log` with a different
    /// extension and the folder `d.txt` of a different kind are not marked.
    #[test]
    fn mark_same_extension_same_kind_only() {
        let (mut sel, m) = setup_kinds(&[
            ("a.txt", false),
            ("b.txt", false),
            ("c.log", false),
            ("d.txt", true),
        ]);
        sel.select_single(1); // a.txt
        let matched = ItemListController::on_mark_similar(
            &mut sel,
            &m,
            SimilarKind::Extension,
            NameEquivalence::IgnoreCase,
        );
        assert_eq!(matched, Some(2));
        assert_eq!(sel.checked_indices(), vec![1, 2]);
    }

    /// The same-kind mark by extension follows the name identity rule (#970). With `IgnoreCase`
    /// both are marked, and with `Exact` only the cursor itself is marked.
    #[test]
    fn mark_same_extension_follows_name_equivalence() {
        let (mut sel, m) = setup_kinds(&[("a.txt", false), ("B.TXT", false)]);
        sel.select_single(1); // a.txt
        let matched = ItemListController::on_mark_similar(
            &mut sel,
            &m,
            SimilarKind::Extension,
            NameEquivalence::IgnoreCase,
        );
        assert_eq!(matched, Some(2));
        assert_eq!(sel.checked_indices(), vec![1, 2]);

        let (mut sel, m) = setup_kinds(&[("a.txt", false), ("B.TXT", false)]);
        sel.select_single(1); // a.txt
        let matched = ItemListController::on_mark_similar(
            &mut sel,
            &m,
            SimilarKind::Extension,
            NameEquivalence::Exact,
        );
        assert_eq!(matched, Some(1));
        assert_eq!(sel.checked_indices(), vec![1]);
    }

    /// The same base name follows the rule too (#3396): in a case-sensitive folder (`Exact`) the
    /// cursor `r.txt` marks `r.log` and not `R.log`; in an ordinary one both.
    ///
    /// Fails when: the base name is compared case-insensitively whatever the rule is.
    #[test]
    fn mark_same_basename_follows_name_equivalence() {
        for (case, expected) in [
            (NameEquivalence::Exact, vec![1, 3]),
            (NameEquivalence::IgnoreCaseAsWindows, vec![1, 2, 3]),
        ] {
            let (mut sel, m) =
                setup_kinds(&[("r.txt", false), ("R.log", false), ("r.log", false)]);
            sel.select_single(1); // r.txt
            let matched =
                ItemListController::on_mark_similar(&mut sel, &m, SimilarKind::BaseName, case);
            assert_eq!(matched, Some(expected.len()), "{case:?}");
            assert_eq!(sel.checked_indices(), expected, "{case:?}");
        }
    }

    /// In an ordinary Windows folder, Windows decides which spellings are one name (#3396, the
    /// same as copying marks in #3392): the Kelvin sign `K` (U+212A) lowercases to `k`, yet Windows
    /// keeps `x.\u{212A}` and `y.k` apart, while the ASCII `z.K` is the same extension as `y.k`.
    ///
    /// Fails when: the lowercase keys alone decide, so `x.\u{212A}` is marked too.
    #[test]
    fn mark_similar_keeps_apart_what_windows_keeps_apart() {
        let (mut sel, m) = setup_kinds(&[
            ("y.k", false),
            ("x.\u{212A}", false),
            ("z.K", false),
            ("\u{212A}.txt", false),
            ("k.log", false),
        ]);
        sel.select_single(1); // y.k
        let matched = ItemListController::on_mark_similar(
            &mut sel,
            &m,
            SimilarKind::Extension,
            NameEquivalence::IgnoreCaseAsWindows,
        );
        assert_eq!(matched, Some(2));
        assert_eq!(sel.checked_indices(), vec![1, 3]);

        let (mut sel, m) = setup_kinds(&[("k.log", false), ("\u{212A}.txt", false)]);
        sel.select_single(1); // k.log
        let matched = ItemListController::on_mark_similar(
            &mut sel,
            &m,
            SimilarKind::BaseName,
            NameEquivalence::IgnoreCaseAsWindows,
        );
        assert_eq!(matched, Some(1), "`\u{212A}` is another base name than `k`");
    }

    /// Files with no extension are treated alike (#1459 M2). For the cursor `README` (no
    /// extension), `LICENSE`, which has no extension, is marked, while `x.txt`, which has one, is
    /// not marked.
    #[test]
    fn mark_same_extension_without_extension() {
        let (mut sel, m) = setup_kinds(&[("README", false), ("LICENSE", false), ("x.txt", false)]);
        sel.select_single(1); // README
        let matched = ItemListController::on_mark_similar(
            &mut sel,
            &m,
            SimilarKind::Extension,
            NameEquivalence::IgnoreCase,
        );
        assert_eq!(matched, Some(2));
        assert_eq!(sel.checked_indices(), vec![1, 2]);
    }

    /// The same-kind mark by base name (#1459 M2) does not care about the kind. For the cursor
    /// `a.psd`, `a.png` (a file) and the folder `a` are marked, while `ab.png` is not marked.
    #[test]
    fn mark_same_basename_crosses_kinds() {
        let (mut sel, m) = setup_kinds(&[
            ("a.psd", false),
            ("a.png", false),
            ("a", true),
            ("ab.png", false),
        ]);
        sel.select_single(1); // a.psd
        let matched = ItemListController::on_mark_similar(
            &mut sel,
            &m,
            SimilarKind::BaseName,
            NameEquivalence::IgnoreCase,
        );
        assert_eq!(matched, Some(3));
        assert_eq!(sel.checked_indices(), vec![1, 2, 3]);
    }

    /// The base-name comparison handles a name purely as a string and does not read `/` `\` as a
    /// separator (self-review #1459: `Path::file_stem` takes the last component of the `Path` and
    /// then strips the extension, so if the name contained the same characters as a separator it
    /// got torn off partway). The base name of `2024/b.txt` is `2024/b`, and `b.png` (base name
    /// `b`) is not marked.
    #[test]
    fn base_name_does_not_split_on_slashes() {
        let (mut sel, m) = setup_kinds(&[
            ("2024/b.txt", false),
            ("2024/b.png", false),
            ("b.png", false),
        ]);
        sel.select_single(1); // 2024/b.txt
        let matched = ItemListController::on_mark_similar(
            &mut sel,
            &m,
            SimilarKind::BaseName,
            NameEquivalence::IgnoreCase,
        );
        assert_eq!(matched, Some(2));
        assert_eq!(sel.checked_indices(), vec![1, 2]);
        assert!(
            !sel.checked_indices().contains(&3),
            "`b.png` has the base name `b`, which is different from `2024/b`"
        );
    }

    /// The same-kind mark is additive, unrelated existing marks remain, and `..` is not marked
    /// (#1459 M2).
    #[test]
    fn mark_similar_is_additive_and_skips_parent() {
        let (mut sel, m) = setup_kinds(&[("a.txt", false), ("b.txt", false), ("c.log", false)]);
        sel.set_checked(3, true); // mark c.log first, unrelated
        sel.select_single(1); // a.txt
        let matched = ItemListController::on_mark_similar(
            &mut sel,
            &m,
            SimilarKind::Extension,
            NameEquivalence::IgnoreCase,
        );
        assert_eq!(matched, Some(2));
        assert_eq!(sel.checked_indices(), vec![1, 2, 3]);
        assert!(!sel.checked_indices().contains(&0), "`..` is not marked");
    }

    /// When the cursor is on `..` (the parent folder), nothing is marked and `None` is returned
    /// (#1459 M2).
    #[test]
    fn mark_similar_on_parent_dir_is_none() {
        let (mut sel, m) = setup_kinds(&[("a.txt", false)]);
        sel.select_single(0); // ..
        let matched = ItemListController::on_mark_similar(
            &mut sel,
            &m,
            SimilarKind::Extension,
            NameEquivalence::IgnoreCase,
        );
        assert_eq!(matched, None);
        assert!(sel.checked_indices().is_empty());
    }

    #[test]
    fn empty_click_clears_all() {
        let (mut sel, _m) = setup(5);
        sel.select_single(1);
        sel.set_checked(2, true);
        ItemListController::on_empty_click(&mut sel);
        assert!(sel.selected_indices().is_empty());
        assert!(!sel.has_any_checked());
        assert_eq!(sel.current(), None);
    }

    #[test]
    fn nav_moves_focus_and_clamps() {
        let (mut sel, m) = setup(5);
        sel.select_single(0);
        let out = ItemListController::on_nav(&mut sel, &m, NavKey::Down, false, 3, 1);
        assert_eq!(sel.current(), Some(1));
        assert_eq!(out.ensure_visible, Some(1));
        // End → the end.
        ItemListController::on_nav(&mut sel, &m, NavKey::End, false, 3, 1);
        assert_eq!(sel.current(), Some(4));
        // Down stops at the end.
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, false, 3, 1);
        assert_eq!(sel.current(), Some(4));
        // Home → the start.
        ItemListController::on_nav(&mut sel, &m, NavKey::Home, false, 3, 1);
        assert_eq!(sel.current(), Some(0));
        // PageDown advances by page_rows and stops at the end.
        ItemListController::on_nav(&mut sel, &m, NavKey::PageDown, false, 3, 1);
        assert_eq!(sel.current(), Some(3));
    }

    #[test]
    fn nav_from_no_focus_lands_on_edge() {
        // The first direction key from an undetermined focus (such as after an empty click).
        let (mut sel, m) = setup(5);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, false, 3, 1);
        assert_eq!(sel.current(), Some(0)); // the start, not 1.

        sel.clear_selection();
        ItemListController::on_nav(&mut sel, &m, NavKey::Up, false, 3, 1);
        assert_eq!(sel.current(), Some(0));

        sel.clear_selection();
        ItemListController::on_nav(&mut sel, &m, NavKey::End, false, 3, 1);
        assert_eq!(sel.current(), Some(4)); // End is the end.

        sel.clear_selection();
        ItemListController::on_nav(&mut sel, &m, NavKey::PageDown, false, 3, 1);
        assert_eq!(sel.current(), Some(0));
    }

    #[test]
    fn nav_with_shift_extends_range() {
        let (mut sel, m) = setup(10);
        sel.select_single(2);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        assert_eq!(sel.selected_indices(), vec![2, 3, 4]);
    }

    /// A highlight extended with Shift+↓ is also linked to the checks (i.e. the operation target)
    /// (#1423 M2). If the call to `extend_checks_over_range` were removed, checked would stay empty
    /// and this test fails.
    #[test]
    fn shift_nav_marks_the_passed_range() {
        let (mut sel, m) = setup(10);
        sel.select_single(2);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        assert_eq!(sel.checked_indices(), vec![2, 3, 4]);
    }

    /// A check that was applied earlier outside the range does not vanish with range selection by
    /// keyboard (unlike the Shift click's "erase outside the range"; so as not to break combined
    /// use with Space).
    #[test]
    fn shift_nav_keeps_marks_made_before_the_range() {
        let (mut sel, m) = setup(10);
        sel.set_checked(8, true);
        sel.select_single(2);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        assert_eq!(sel.checked_indices(), vec![2, 3, 4, 8]);
    }

    /// When the range is shrunk, the differential application of
    /// [`SelectionManager::extend_checks_over_range`] returns the checks on the shrunk side to the
    /// base (the state at the start of the range).
    #[test]
    fn shift_nav_retracting_restores_the_base_state() {
        let (mut sel, m) = setup(10);
        sel.select_single(2);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        ItemListController::on_nav(&mut sel, &m, NavKey::Up, true, 3, 1);
        assert_eq!(sel.checked_indices(), vec![2, 3]);
    }

    /// `..` (the parent folder) enters the highlight range but is always excluded from the check
    /// linkage.
    #[test]
    fn shift_nav_never_marks_parent_dir() {
        let (mut sel, m) = setup(10);
        sel.select_single(2);
        ItemListController::on_nav(&mut sel, &m, NavKey::Up, true, 3, 1);
        ItemListController::on_nav(&mut sel, &m, NavKey::Up, true, 3, 1);
        assert_eq!(sel.selected_indices(), vec![0, 1, 2]);
        assert!(!sel.checked_indices().contains(&0));
    }

    /// After a range selection, an unmodified arrow key only moves the cursor and does not touch
    /// the marks.
    #[test]
    fn plain_nav_after_a_range_keeps_the_marks() {
        let (mut sel, m) = setup(10);
        sel.select_single(2);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, false, 3, 1);
        assert_eq!(sel.selected_indices(), vec![5]);
        assert_eq!(sel.checked_indices(), vec![2, 3, 4]);
    }

    /// An individual mark made between steps of range extension with Shift (the equivalent of
    /// Space) is not overwritten by the next Shift+↓ (keyboard range selection is additive, unlike
    /// the replacement of the Shift click).
    #[test]
    fn a_mark_between_shift_steps_is_not_overwritten() {
        let (mut sel, m) = setup(10);
        sel.select_single(2);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        sel.set_checked(9, true);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        assert!(sel.checked_indices().contains(&9));
    }

    #[test]
    fn grid_nav_moves_by_columns_and_ones() {
        // Imitates a 3-column grid (columns=3). 10 items.
        let (mut sel, m) = setup(10);
        sel.select_single(0);
        // → moves in steps of 1.
        ItemListController::on_nav(&mut sel, &m, NavKey::Right, false, 2, 3);
        assert_eq!(sel.current(), Some(1));
        // ↓ moves in steps of the column count (3). 1 → 4.
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, false, 2, 3);
        assert_eq!(sel.current(), Some(4));
        // ← moves in steps of 1. 4 → 3.
        ItemListController::on_nav(&mut sel, &m, NavKey::Left, false, 2, 3);
        assert_eq!(sel.current(), Some(3));
        // ↑ moves in steps of the column count. 3 → 0.
        ItemListController::on_nav(&mut sel, &m, NavKey::Up, false, 2, 3);
        assert_eq!(sel.current(), Some(0));
        // ← stays at 0 at the start (saturates).
        ItemListController::on_nav(&mut sel, &m, NavKey::Left, false, 2, 3);
        assert_eq!(sel.current(), Some(0));
    }

    #[test]
    fn grid_nav_down_clamps_to_last_on_partial_row() {
        // 10 items, 3 columns → the last row has only index 9. ↓ from index 8 stops at the end, 9.
        let (mut sel, m) = setup(10);
        sel.select_single(8);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, false, 2, 3);
        assert_eq!(sel.current(), Some(9));
        // PageDown moves in steps of page_rows(2)*cols(3)=6. Stays at 9 (the end).
        ItemListController::on_nav(&mut sel, &m, NavKey::PageDown, false, 2, 3);
        assert_eq!(sel.current(), Some(9));
    }

    #[test]
    fn space_toggles_check_and_advances() {
        let (mut sel, m) = setup(5);
        sel.select_single(1);
        let out = ItemListController::on_space(&mut sel, &m);
        assert_eq!(sel.checked_indices(), vec![1]);
        // The focus moves to the next row.
        assert_eq!(sel.current(), Some(2));
        assert_eq!(out.ensure_visible, Some(2));
    }

    #[test]
    fn space_on_parent_dir_is_noop() {
        let (mut sel, m) = setup(5);
        sel.select_single(0); // ".."
        ItemListController::on_space(&mut sel, &m);
        assert!(!sel.has_any_checked());
        assert_eq!(sel.current(), Some(0));
    }

    #[test]
    fn toggle_check_all_skips_parent_then_clears() {
        let (mut sel, m) = setup(4);
        ItemListController::on_toggle_check_all(&mut sel, &m);
        // Everything except ".." (0).
        assert_eq!(sel.checked_indices(), vec![1, 2, 3]);
        // Doing it once more clears all.
        ItemListController::on_toggle_check_all(&mut sel, &m);
        assert!(!sel.has_any_checked());
    }

    #[test]
    fn select_all_checks_all_but_parent_and_clears() {
        let (mut sel, m) = setup(4);
        ItemListController::on_select_all(&mut sel, &m, true);
        // Check everything except ".." (0).
        assert_eq!(sel.checked_indices(), vec![1, 2, 3]);
        // Clearing targets all items including `..` (protection applies only when selecting).
        ItemListController::on_select_all(&mut sel, &m, false);
        assert!(!sel.has_any_checked());
    }

    #[test]
    fn toggle_check_flips_without_selecting() {
        let (mut sel, m) = setup(5);
        ItemListController::on_toggle_check(&mut sel, &m, 2);
        assert_eq!(sel.checked_indices(), vec![2]);
        // No selection (focus) accompanies it.
        assert_eq!(sel.current(), None);
        assert!(sel.selected_indices().is_empty());
        // Doing it once more removes it.
        ItemListController::on_toggle_check(&mut sel, &m, 2);
        assert!(!sel.has_any_checked());
        // ".." is not inverted.
        ItemListController::on_toggle_check(&mut sel, &m, 0);
        assert!(!sel.has_any_checked());
    }

    // ─── Pattern bulk mark (#860) ───────────────────────────────────────────

    #[test]
    fn mark_by_pattern_adds_to_the_existing_marks() {
        // 0: ".." / 1: a.txt / 2: b.txt / 3: c.bak
        let (mut sel, m) = setup_named(&["a.txt", "b.txt", "c.bak"]);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("*.txt"));
        assert_eq!(sel.checked_indices(), vec![1, 2]);
        // Even if another pattern is confirmed next, the existing marks remain (the grant is
        // additive).
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("*.bak"));
        assert_eq!(sel.checked_indices(), vec![1, 2, 3]);
    }

    #[test]
    fn mark_by_pattern_is_idempotent_and_never_unmarks() {
        let (mut sel, m) = setup_named(&["a.txt", "b.txt"]);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("*.txt"));
        // Confirming the same pattern twice does not unmark (unmarking is the job of the End
        // toggle).
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("*.txt"));
        assert_eq!(sel.checked_indices(), vec![1, 2]);
    }

    #[test]
    fn mark_by_pattern_never_marks_the_parent_dir() {
        // `*` also matches `..`, but the parent folder is not a mark target.
        let (mut sel, m) = setup_named(&["a.txt"]);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("*"));
        assert_eq!(sel.checked_indices(), vec![1]);
    }

    #[test]
    fn mark_by_pattern_uses_the_shared_matcher_rules() {
        // Case insensitivity, whole-match of the mask, and the OR of `;` follow NameMatcher (shared
        // with the filter).
        let (mut sel, m) = setup_named(&["Photo.JPG", "notes.txt", "shot.png"]);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("*.jpg;*.PNG"));
        assert_eq!(sel.checked_indices(), vec![1, 3]);
    }

    #[test]
    fn toggle_unmarks_when_every_match_is_already_marked() {
        let (mut sel, m) = setup_named(&["a.txt", "b.txt", "c.bak"]);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("*.txt"));
        // All the matches are already marked → clear (undoes what the first round applied).
        ItemListController::on_toggle_mark_by_pattern(&mut sel, &m, &matcher("*.txt"));
        assert!(!sel.has_any_checked());
        // Doing it once more applies them again.
        ItemListController::on_toggle_mark_by_pattern(&mut sel, &m, &matcher("*.txt"));
        assert_eq!(sel.checked_indices(), vec![1, 2]);
    }

    #[test]
    fn toggle_fills_in_when_matches_are_partially_marked() {
        // When mixed, it falls to the side that "fills in the shortfall" (the decision is the
        // opposite of Home, the check-all toggle).
        let (mut sel, m) = setup_named(&["a.txt", "b.txt"]);
        sel.set_checked(1, true);
        ItemListController::on_toggle_mark_by_pattern(&mut sel, &m, &matcher("*.txt"));
        assert_eq!(sel.checked_indices(), vec![1, 2]);
    }

    #[test]
    fn toggle_keeps_marks_outside_the_pattern() {
        let (mut sel, m) = setup_named(&["a.txt", "c.bak"]);
        sel.set_checked(2, true); // mark c.bak by hand
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("*.txt"));
        ItemListController::on_toggle_mark_by_pattern(&mut sel, &m, &matcher("*.txt"));
        // Only *.txt comes off, and the unrelated c.bak remains.
        assert_eq!(sel.checked_indices(), vec![2]);
    }

    #[test]
    fn toggle_does_nothing_when_nothing_matches() {
        let (mut sel, m) = setup_named(&["a.txt"]);
        sel.set_checked(1, true);
        ItemListController::on_toggle_mark_by_pattern(&mut sel, &m, &matcher("*.zzz"));
        assert_eq!(sel.checked_indices(), vec![1]);
    }

    // ─── Switches (#1487) ─────────────────────────────────────────────────

    #[test]
    fn the_kind_switch_limits_which_rows_are_touched() {
        // 0: ".." / 1: docs(dir) / 2: a.txt / 3: img(dir)
        let rows = &[("docs", true), ("a.txt", false), ("img", true)];
        let (mut sel, m) = setup_kinds(rows);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("-D *"));
        assert_eq!(sel.checked_indices(), vec![1, 3]);

        let (mut sel, m) = setup_kinds(rows);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("-F *"));
        assert_eq!(sel.checked_indices(), vec![2]);
    }

    #[test]
    fn the_unmark_switch_only_clears_the_matches() {
        let (mut sel, m) = setup_named(&["a.txt", "b.txt", "c.bak"]);
        ItemListController::on_select_all(&mut sel, &m, true);
        assert_eq!(sel.checked_indices(), vec![1, 2, 3]);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("-U *.txt"));
        // Only the matches come off, and the unrelated c.bak remains.
        assert_eq!(sel.checked_indices(), vec![3]);
    }

    #[test]
    fn the_invert_switch_flips_each_matching_row_on_its_own() {
        // Applied to a half-marked state, the part that was marked and the part that was not swap
        // places. The set toggle (`on_toggle_mark_by_pattern`) falls to the side that "fills in the
        // shortfall" here, so these two give different results for the same input.
        let (mut sel, m) = setup_named(&["a.txt", "b.txt", "c.bak"]);
        sel.set_checked(1, true);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("-! *.txt"));
        assert_eq!(sel.checked_indices(), vec![2]);

        let (mut sel, m) = setup_named(&["a.txt", "b.txt", "c.bak"]);
        sel.set_checked(1, true);
        ItemListController::on_toggle_mark_by_pattern(&mut sel, &m, &matcher("*.txt"));
        assert_eq!(sel.checked_indices(), vec![1, 2]);
    }

    #[test]
    fn no_switch_can_reach_the_parent_dir() {
        // `..` is a folder, so it looks like a target of `-D`, but it is always excluded from the
        // check targets.
        let (mut sel, m) = setup_kinds(&[("docs", true)]);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("-D *"));
        assert_eq!(sel.checked_indices(), vec![1]);
        // The same for inversion and for clearing (`..` is never marked, so there is nothing to
        // remove).
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("-! *"));
        assert!(!sel.has_any_checked());
    }

    // ─── Condition tokens (#1459) ────────────────────────────────────────────

    /// A mark by a metadata condition is evaluated with the scanned values the model returns
    /// (unscanned rows do not match).
    ///
    /// Fails when: `matched_indices` does not pass `metadata_at` to the matcher (no row matches) /
    /// lets unscanned rows through / marks even `..` or rows that do not satisfy the condition.
    #[test]
    fn mark_by_metadata_uses_scanned_values() {
        let m = NamedModel::with_widths(&[
            ("big.jpg", Some(2000)),
            ("small.jpg", Some(10)),
            ("unscanned.jpg", None),
        ]);
        let (mut sel, m) = with_model(m);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("width:>1000"));
        assert_eq!(sel.checked_indices(), vec![1]);
    }

    #[test]
    fn mark_by_pattern_with_size_condition() {
        // 0: ".." / 1: small.txt(100B) / 2: big.txt(5000B)
        let (mut sel, m) = setup_sizes(&[("small.txt", 100), ("big.txt", 5000)]);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("size:>1KB"));
        // Only the matching rows are marked, and `..` is not marked.
        assert_eq!(sel.checked_indices(), vec![2]);
    }

    #[test]
    fn a_regex_pattern_marks_by_the_untouched_name() {
        // If matching were done on the already-lowercased name, the distinction of `(?-i)` could
        // not be made (#1487).
        let (mut sel, m) = setup_named(&["IMG_0001.jpg", "img_0002.jpg", "notes.txt"]);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("m/(?-i)^IMG_/"));
        assert_eq!(sel.checked_indices(), vec![1]);
    }

    #[test]
    fn the_last_pattern_toggle_ignores_the_action_switch_but_keeps_the_target() {
        // The action (grant / clear / invert) is decided by the command side, but the narrowing of
        // the target is carried over.
        let rows = &[("docs", true), ("a.txt", false)];
        let (mut sel, m) = setup_kinds(rows);
        // Even with input that contains `-U`, the toggle works as "grant unless all the matches are
        // already marked".
        ItemListController::on_toggle_mark_by_pattern(&mut sel, &m, &matcher("-D -U *"));
        assert_eq!(
            sel.checked_indices(),
            vec![1],
            "the narrowing by `-D` takes effect"
        );
        // All the matches are now marked, so next it clears.
        ItemListController::on_toggle_mark_by_pattern(&mut sel, &m, &matcher("-D -U *"));
        assert!(!sel.has_any_checked());
    }

    #[test]
    fn invert_checks_flips_everything_but_the_parent_dir() {
        let (mut sel, m) = setup_named(&["a.txt", "b.txt", "c.bak"]);
        sel.set_checked(2, true);
        ItemListController::on_invert_checks(&mut sel, &m);
        assert_eq!(sel.checked_indices(), vec![1, 3]);
        // Twice returns to the original. `..` is never marked.
        ItemListController::on_invert_checks(&mut sel, &m);
        assert_eq!(sel.checked_indices(), vec![2]);
    }

    // ---- Folder compare mark (#861) ----
    //
    // The comparison decision itself is covered by the unit tests of the application layer
    // ([`FolderIndex`]). Here only "how the decision result is reflected into the check set" is
    // pinned down, i.e. the protection of `..`, the additive grant, and leaving non-matching rows
    // as they are. The decision needs a real `FileItem`, so the model uses the real
    // `FileItemModel` rather than a stub with names only.

    use crate::application::item_model::FileItemModel;
    use crate::domain::file_system::{FileItem, FileType};
    use std::path::PathBuf;
    use std::time::{Duration, UNIX_EPOCH};

    fn cmp_file(name: &str, size: u64, mtime_secs: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(name),
            FileType::File,
            size,
            Some(UNIX_EPOCH + Duration::from_secs(mtime_secs)),
            0,
        )
    }

    /// A real model with `..` placed at display order 0, and a selection state matched to its
    /// count.
    fn setup_compare(items: &[FileItem]) -> (SelectionManager, FileItemModel) {
        let mut all = vec![FileItem::new(
            "..".to_string(),
            PathBuf::from(".."),
            FileType::ParentDir,
            0,
            None,
            0,
        )];
        all.extend(items.iter().cloned());
        let mut sel = SelectionManager::new();
        sel.set_count(all.len());
        (sel, FileItemModel::new(all))
    }

    fn folder_index(items: &[FileItem]) -> FolderIndex {
        let mut index = FolderIndex::new(
            crate::domain::file_system::NameEquivalence::IgnoreCase,
            Default::default(),
        );
        for item in items {
            index.add(item);
        }
        index
    }

    /// The default criteria (missing + newer).
    fn default_criteria() -> CompareCriteria {
        CompareCriteria::default()
    }

    /// The anchor of the range mark (a stable ID) keeps pointing at the same item across a sort
    /// (#1346 M1), and `on_mark_range_from_anchor` correctly marks from that item to the cursor.
    #[test]
    fn mark_anchor_follows_sort_by_stable_id() {
        // Initial arrangement in name order: .. , a.txt(50,100), b.txt(10,300), c.txt(30,200)
        let (mut sel, mut m) = setup_compare(&[
            cmp_file("a.txt", 50, 100),
            cmp_file("b.txt", 10, 300),
            cmp_file("c.txt", 30, 200),
        ]);
        // Record the anchor at b.txt (display index 2).
        sel.select_single(2);
        sel.set_mark_anchor(m.stable_id(2));
        let anchor_id = sel.mark_anchor().expect("the anchor is already recorded");

        // Sort by size: b(10) < c(30) < a(50) → the new order is .., b, c, a.
        m.set_sort_role(SortRole::Size);
        let b_index = m
            .visible_index_of(anchor_id)
            .expect("it can be resolved even after sorting");
        assert_eq!(
            m.data(b_index).unwrap().name,
            "b.txt",
            "the anchor points at the same item"
        );

        // Put the cursor at the position of a.txt after sorting, and range-mark from the anchor (b)
        // to the cursor (a).
        let a_index = (0..m.count())
            .find(|&i| m.data(i).unwrap().name == "a.txt")
            .expect("look for a.txt");
        sel.select_single(a_index);
        assert!(ItemListController::on_mark_range_from_anchor(&mut sel, &m));

        let (lo, hi) = (b_index.min(a_index), b_index.max(a_index));
        assert_eq!(sel.checked_indices(), (lo..=hi).collect::<Vec<_>>());
        assert_eq!(sel.mark_anchor(), m.stable_id(a_index));
    }

    /// If the anchor's item is hidden by the instant filter, the range mark is treated as having no
    /// anchor (#1346). It returns `false` and no mark is added — if a hidden anchor were
    /// reinterpreted as the nearest row, the range would extend from a position the user cannot
    /// see.
    #[test]
    fn mark_range_with_filtered_out_anchor_is_noop() {
        let (mut sel, mut m) = setup_compare(&[
            cmp_file("apple.txt", 1, 1),
            cmp_file("banana.txt", 1, 1),
            cmp_file("cherry.txt", 1, 1),
        ]);
        // Record the anchor at banana.txt.
        let banana = (0..m.count())
            .find(|&i| m.data(i).unwrap().name == "banana.txt")
            .unwrap();
        sel.set_mark_anchor(m.stable_id(banana));

        m.set_filter(Some("apple"));
        sel.set_count(m.count());
        let apple = (0..m.count())
            .find(|&i| m.data(i).unwrap().name == "apple.txt")
            .expect("apple.txt is displayed");
        sel.select_single(apple);

        assert!(!ItemListController::on_mark_range_from_anchor(&mut sel, &m));
        assert!(!sel.has_any_checked());
    }

    #[test]
    fn compare_marks_missing_and_newer_items() {
        // 1: only.txt (not on the opposite side) / 2: new.txt (newer than the opposite side) / 3:
        // same.txt (identical)
        let (mut sel, m) = setup_compare(&[
            cmp_file("only.txt", 10, 100),
            cmp_file("new.txt", 10, 300),
            cmp_file("same.txt", 10, 100),
        ]);
        let other = folder_index(&[cmp_file("new.txt", 10, 100), cmp_file("same.txt", 10, 100)]);
        ItemListController::on_mark_by_compare(&mut sel, &m, &other, default_criteria());
        assert_eq!(sel.checked_indices(), vec![1, 2]);
    }

    #[test]
    fn compare_never_marks_the_parent_dir() {
        // `..` has no same-named entry in the opposite pane, i.e. it is missing, but it must not be
        // a mark target.
        let (mut sel, m) = setup_compare(&[cmp_file("a.txt", 10, 100)]);
        let other = folder_index(&[cmp_file("a.txt", 10, 100)]);
        ItemListController::on_mark_by_compare(&mut sel, &m, &other, default_criteria());
        assert!(!sel.has_any_checked());
    }

    #[test]
    fn compare_adds_to_existing_marks_and_keeps_non_matching_ones() {
        // 1: same.txt (identical, already marked by hand) / 2: only.txt (missing)
        let (mut sel, m) =
            setup_compare(&[cmp_file("same.txt", 10, 100), cmp_file("only.txt", 10, 100)]);
        sel.set_checked(1, true);
        let other = folder_index(&[cmp_file("same.txt", 10, 100)]);
        ItemListController::on_mark_by_compare(&mut sel, &m, &other, default_criteria());
        // Manual marks on non-matches are not removed; the matches are merely added (the grant is
        // additive).
        assert_eq!(sel.checked_indices(), vec![1, 2]);
    }

    #[test]
    fn compare_honors_the_selected_criteria() {
        // 1: only.txt (missing) / 2: resized.txt (same time, different size)
        let (mut sel, m) = setup_compare(&[
            cmp_file("only.txt", 10, 100),
            cmp_file("resized.txt", 20, 100),
        ]);
        let other = folder_index(&[cmp_file("resized.txt", 10, 100)]);
        // If only size difference is chosen, missing items are out of scope.
        ItemListController::on_mark_by_compare(
            &mut sel,
            &m,
            &other,
            CompareCriteria {
                missing: false,
                newer: false,
                size_differs: true,
                exists: false,
                same_name_size: false,
                content_equal: false,
            },
        );
        assert_eq!(sel.checked_indices(), vec![2]);
    }

    // ─── The target of a double click with a modifier key (#1737) ─────────────────────
    //
    // The modifier click of the first hit rewrites even the checks (#600). Unless it is returned to
    // the kept state right before the command, the target (i.e. the check set) drifts from the
    // double-clicked row.

    /// Builds the selection state for when row `index` is clicked once with a modifier and the
    /// command is launched by that double click (keep → first hit → realign).
    fn modifier_dblclick(
        sel: &mut SelectionManager,
        m: &TestModel,
        index: usize,
        ctrl: bool,
        shift: bool,
    ) {
        let before = sel.snapshot();
        ItemListController::on_row_click(sel, m, index, ctrl, shift);
        ItemListController::on_modifier_dblclick_command(sel, Some(&before), index);
    }

    /// The row that was single-highlighted just before is not checked by the first hit with Ctrl
    /// and does not get mixed into the target.
    #[test]
    fn ctrl_dblclick_command_targets_only_the_clicked_row() {
        let (mut sel, m) = setup(6);
        ItemListController::on_row_click(&mut sel, &m, 1, false, false);
        modifier_dblclick(&mut sel, &m, 4, true, false);
        assert_eq!(sel.checked_indices(), Vec::<usize>::new());
        assert_eq!(sel.selected_indices(), vec![4]);
        assert_eq!(sel.current(), Some(4));
    }

    /// Double-clicking an already checked row with Ctrl targets the check set that includes that
    /// row (the first hit's toggle does not remove only that row).
    #[test]
    fn ctrl_dblclick_on_a_checked_row_keeps_the_checks() {
        let (mut sel, m) = setup(6);
        // Highlight and check 1 to 3 with Ctrl clicks (#600). In this state, pressing 2 with Ctrl
        // removes the highlight and check of 2 through the first hit's toggle.
        ItemListController::on_row_click(&mut sel, &m, 1, false, false);
        ItemListController::on_row_click(&mut sel, &m, 2, true, false);
        ItemListController::on_row_click(&mut sel, &m, 3, true, false);
        assert_eq!(sel.checked_indices(), vec![1, 2, 3]);
        modifier_dblclick(&mut sel, &m, 2, true, false);
        assert_eq!(sel.checked_indices(), vec![1, 2, 3]);
        assert_eq!(sel.current(), Some(2));
    }

    /// The range made by the first hit with Shift (both the highlight and the checks) does not
    /// remain in the target.
    #[test]
    fn shift_dblclick_command_does_not_target_the_range() {
        let (mut sel, m) = setup(6);
        ItemListController::on_row_click(&mut sel, &m, 1, false, false);
        modifier_dblclick(&mut sel, &m, 4, false, true);
        assert_eq!(sel.checked_indices(), Vec::<usize>::new());
        assert_eq!(sel.selected_indices(), vec![4]);
        assert_eq!(sel.anchor(), Some(4));
    }

    /// Double-clicking a row outside the checks with Ctrl removes the existing checks and targets
    /// that one row (found by checking on a real machine: if the checks remained, commands that
    /// take their target from the checks, such as properties and delete, would act on B and C,
    /// which were not pointed at).
    #[test]
    fn ctrl_dblclick_outside_the_checks_targets_only_the_clicked_row() {
        let (mut sel, m) = setup(6);
        ItemListController::on_row_click(&mut sel, &m, 1, false, false);
        ItemListController::on_row_click(&mut sel, &m, 2, true, false);
        assert_eq!(sel.checked_indices(), vec![1, 2]);
        modifier_dblclick(&mut sel, &m, 4, true, false);
        assert_eq!(sel.checked_indices(), Vec::<usize>::new());
        assert_eq!(sel.selected_indices(), vec![4]);
        assert_eq!(sel.current(), Some(4));
    }

    /// When there is no kept state, the decision is made with the current check state. For a row
    /// outside the checks, the checks are removed.
    #[test]
    fn modifier_dblclick_without_snapshot_judges_by_current_checks() {
        let (mut sel, _m) = setup(6);
        sel.set_checked(0, true);
        ItemListController::on_modifier_dblclick_command(&mut sel, None, 3);
        assert_eq!(sel.checked_indices(), Vec::<usize>::new());
        assert_eq!(sel.selected_indices(), vec![3]);

        sel.set_checked(0, true);
        sel.set_checked(3, true);
        ItemListController::on_modifier_dblclick_command(&mut sel, None, 3);
        assert_eq!(sel.checked_indices(), vec![0, 3]);
    }

    // ─── Rubber band rectangle selection (#838) ───────────────────────────────
    //
    // The geometry (rectangle → indices) is held by the tests on the `Layouter::indices_in_rect`
    // side. Here only how "the intersecting indices" are reflected into the selection, checks and
    // focus is pinned down.

    #[test]
    fn rubber_band_replaces_the_selection_and_mirrors_it_to_checks() {
        let (mut sel, m) = setup(6);
        let outcome = ItemListController::on_rubber_band(&mut sel, &m, &[2, 3, 4], None);
        assert_eq!(sel.selected_indices(), vec![2, 3, 4]);
        // The checks (i.e. the file-operation targets) are linked to the highlighted selection (the
        // same as the click rule of #600).
        assert_eq!(sel.checked_indices(), vec![2, 3, 4]);
        // The focus and anchor are the first row of the rectangle.
        assert_eq!(sel.current(), Some(2));
        assert_eq!(sel.anchor(), Some(2));
        // Following into view is not requested, so as not to cause scrolling during a drag.
        assert_eq!(
            outcome,
            InputOutcome {
                repaint: ItemChanges::Items(vec![2, 3, 4]),
                ensure_visible: None
            }
        );
    }

    #[test]
    fn rubber_band_shrinking_drops_rows_that_left_the_rect() {
        let (mut sel, m) = setup(6);
        ItemListController::on_rubber_band(&mut sel, &m, &[1, 2, 3], None);
        // Shrink the rectangle (it is rebuilt every time, so rows that fell out lose both selection
        // and check).
        ItemListController::on_rubber_band(&mut sel, &m, &[1], None);
        assert_eq!(sel.selected_indices(), vec![1]);
        assert_eq!(sel.checked_indices(), vec![1]);
    }

    #[test]
    fn rubber_band_never_checks_the_parent_entry() {
        let (mut sel, m) = setup(6);
        // Display order 0 is `..`. It is highlighted but not checked.
        ItemListController::on_rubber_band(&mut sel, &m, &[0, 1], None);
        assert_eq!(sel.selected_indices(), vec![0, 1]);
        assert_eq!(sel.checked_indices(), vec![1]);
    }

    #[test]
    fn rubber_band_with_ctrl_adds_to_the_starting_selection() {
        let (mut sel, m) = setup(8);
        // Select and check 5 before the drag starts.
        ItemListController::on_row_click(&mut sel, &m, 5, false, false);
        sel.set_checked(5, true);
        let base = sel.snapshot();

        ItemListController::on_rubber_band(&mut sel, &m, &[1, 2], Some(&base));
        assert_eq!(
            sel.selected_indices(),
            vec![1, 2, 5],
            "it is added to the selection at the start"
        );
        assert_eq!(sel.checked_indices(), vec![1, 2, 5]);

        // Even if the rectangle shrinks, the 5 from the start remains (only the 2 that fell out of
        // the rectangle goes back).
        ItemListController::on_rubber_band(&mut sel, &m, &[1], Some(&base));
        assert_eq!(sel.selected_indices(), vec![1, 5]);
        assert_eq!(sel.checked_indices(), vec![1, 5]);
    }

    #[test]
    fn rubber_band_with_ctrl_keeps_base_checks_outside_the_rect() {
        let (mut sel, m) = setup(8);
        // A check applied by hand (independent of the highlighted selection) is also kept as the
        // base of the addition.
        sel.set_checked(6, true);
        let base = sel.snapshot();
        ItemListController::on_rubber_band(&mut sel, &m, &[1], Some(&base));
        assert_eq!(sel.checked_indices(), vec![1, 6]);
        assert_eq!(sel.selected_indices(), vec![1]);
    }

    #[test]
    fn rubber_band_empty_rect_clears_when_not_additive() {
        let (mut sel, m) = setup(6);
        ItemListController::on_row_click(&mut sel, &m, 3, false, false);
        sel.set_checked(3, true);
        // A drag over the margin only, touching no row, goes to the same state as a margin click.
        ItemListController::on_rubber_band(&mut sel, &m, &[], None);
        assert!(sel.selected_indices().is_empty());
        assert!(sel.checked_indices().is_empty());
        assert_eq!(sel.current(), None);
        assert_eq!(sel.anchor(), None);
    }

    #[test]
    fn rubber_band_empty_rect_keeps_the_base_when_additive() {
        let (mut sel, m) = setup(6);
        ItemListController::on_row_click(&mut sel, &m, 3, false, false);
        sel.set_checked(3, true);
        let base = sel.snapshot();
        ItemListController::on_rubber_band(&mut sel, &m, &[], Some(&base));
        assert_eq!(sel.selected_indices(), vec![3]);
        assert_eq!(sel.checked_indices(), vec![3]);
        // While additive, the focus also stays as it was at the start.
        assert_eq!(sel.current(), Some(3));
    }

    // ---- Carrying marks across a re-enumeration (#1407) ----------------------------------
    //
    // The collation key is neither a stable ID nor a name but the **real path**. It is meaningless
    // if the material for the decision differs from the real thing, so only here is the model
    // seated with the real one (`FileItemModel`) (the `item_at` of `NamedModel` is merely a
    // container that assembles `C:\dir\<name>` for the pattern bulk mark of #1459, and is different
    // from the paths of real operation across folders).

    /// Builds a real model with `..` first, followed by `C:\dir\<name>` entries (an ordinary folder
    /// display).
    fn real_model(
        names: &[&str],
    ) -> (
        SelectionManager,
        crate::application::item_model::FileItemModel,
    ) {
        let rows: Vec<(&str, String)> = names
            .iter()
            .map(|n| (*n, format!("C:\\dir\\{n}")))
            .collect();
        model_of(&rows)
    }

    /// Builds a real model with `..` first, followed by `(name, path)` entries. The name and path
    /// can be passed separately so as to build a list like search results (`search://`) where
    /// **files of the same name from different places are lined up**.
    fn model_of(
        rows: &[(&str, String)],
    ) -> (
        SelectionManager,
        crate::application::item_model::FileItemModel,
    ) {
        use crate::domain::FileItem;
        use crate::domain::file_system::FileType;
        let mut items = vec![FileItem::new(
            "..".to_string(),
            std::path::PathBuf::from("C:\\"),
            FileType::ParentDir,
            0,
            None,
            0,
        )];
        items.extend(rows.iter().map(|(name, path)| {
            FileItem::new(
                (*name).to_string(),
                std::path::PathBuf::from(path),
                FileType::File,
                0,
                None,
                0,
            )
        }));
        let model = crate::application::item_model::FileItemModel::new(items);
        let mut sel = SelectionManager::new();
        sel.set_count(model.count());
        (sel, model)
    }

    fn paths_of(v: &[&str]) -> std::collections::HashSet<std::path::PathBuf> {
        v.iter().map(std::path::PathBuf::from).collect()
    }

    #[test]
    fn checked_paths_reports_the_marked_rows_in_display_order() {
        let (mut sel, m) = real_model(&["a.txt", "b.txt", "c.txt"]);
        sel.set_checked(1, true); // a.txt
        sel.set_checked(3, true); // c.txt
        assert_eq!(
            ItemListController::checked_paths(&sel, &m),
            vec![
                std::path::PathBuf::from("C:\\dir\\a.txt"),
                std::path::PathBuf::from("C:\\dir\\c.txt"),
            ]
        );
    }

    /// Restoring by path keeps **the same files marked even if the order changes**. If carried over
    /// by index, the marks would move to different files here (i.e. the file-operation target
    /// would drift).
    #[test]
    fn checks_restore_by_path_across_a_reordered_listing() {
        let (mut sel, m) = real_model(&["c.txt", "a.txt", "b.txt"]);
        ItemListController::on_set_checks_by_path(
            &mut sel,
            &m,
            &paths_of(&["C:\\dir\\a.txt", "C:\\dir\\b.txt"]),
        );
        assert_eq!(sel.checked_indices(), vec![2, 3]);
    }

    /// **It does not spread to a same-named file in another folder** (the PR#1648 review P2).
    ///
    /// Search results (`search://`) flatten multiple folders, so two `report.txt` are lined up. If
    /// the name were the collation key, merely marking one of them and re-enumerating would check
    /// both, and the subsequent delete / move would be directed at more files than intended.
    #[test]
    fn checks_restore_does_not_spread_to_same_named_rows_elsewhere() {
        let (mut sel, m) = model_of(&[
            ("report.txt", "C:\\docs\\2025\\report.txt".to_string()),
            ("report.txt", "C:\\docs\\2026\\report.txt".to_string()),
        ]);
        ItemListController::on_set_checks_by_path(
            &mut sel,
            &m,
            &paths_of(&["C:\\docs\\2026\\report.txt"]),
        );
        assert_eq!(
            sel.checked_indices(),
            vec![2],
            "only the one in 2026 was marked; it must not spread to the 2025 side"
        );
    }

    /// The mark of an item that is gone drops naturally because its path is not found (only the
    /// part for surviving items is restored).
    #[test]
    fn checks_restore_drops_paths_that_are_gone() {
        let (mut sel, m) = real_model(&["a.txt", "c.txt"]);
        ItemListController::on_set_checks_by_path(
            &mut sel,
            &m,
            &paths_of(&["C:\\dir\\a.txt", "C:\\dir\\b.txt", "C:\\dir\\c.txt"]),
        );
        assert_eq!(sel.checked_indices(), vec![1, 2]);
    }

    /// The mark of a renamed item drops (no fallback to the name is provided).
    ///
    /// The cursor follows a rename (#1049), but doing the same with marks would bring back the
    /// spreading of [`checks_restore_does_not_spread_to_same_named_rows_elsewhere`] above. Marks
    /// fall to the narrow side.
    #[test]
    fn checks_restore_drops_a_renamed_row() {
        let (mut sel, m) = real_model(&["z.txt"]);
        ItemListController::on_set_checks_by_path(&mut sel, &m, &paths_of(&["C:\\dir\\b.txt"]));
        assert!(sel.checked_indices().is_empty());
    }

    /// The name collection point for copying marks over to the opposite pane (#1459 M3). Display
    /// order, `..` excluded.
    #[test]
    fn checked_names_lists_visible_checked_rows_without_parent() {
        let (mut sel, m) = real_model(&["a.txt", "b.txt", "c.txt"]);
        sel.set_checked(1, true); // a.txt
        sel.set_checked(3, true); // c.txt
        assert_eq!(
            ItemListController::checked_names(&sel, &m),
            vec!["a.txt".to_string(), "c.txt".to_string()]
        );
    }

    fn names_of(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// Additively marks by name (#1459 M3). Existing checks are kept and `..` is not marked.
    /// The return value is the number of displayed rows that matched.
    #[test]
    fn mark_by_names_is_additive_and_skips_parent() {
        let (mut sel, m) = real_model(&["a.txt", "b.txt", "c.txt"]);
        sel.set_checked(3, true); // mark c.txt first, unrelated
        let matched = ItemListController::on_mark_by_names(
            &mut sel,
            &m,
            &names_of(&["a.txt"]),
            NameEquivalence::IgnoreCase,
        );
        assert_eq!(matched, 1);
        assert_eq!(sel.checked_indices(), vec![1, 3]);
        assert!(!sel.checked_indices().contains(&0), "`..` is not marked");
    }

    /// The matching of names follows the identity rule passed in (#970). With
    /// `IgnoreCase` it also hits rows that differ in case, and with `Exact` it does not.
    #[test]
    fn mark_by_names_follows_name_equivalence() {
        let (mut sel, m) = real_model(&["A.TXT"]);
        let matched = ItemListController::on_mark_by_names(
            &mut sel,
            &m,
            &names_of(&["a.txt"]),
            NameEquivalence::IgnoreCase,
        );
        assert_eq!(matched, 1);
        assert_eq!(sel.checked_indices(), vec![1]);

        let (mut sel, m) = real_model(&["A.TXT"]);
        let matched = ItemListController::on_mark_by_names(
            &mut sel,
            &m,
            &names_of(&["a.txt"]),
            NameEquivalence::Exact,
        );
        assert_eq!(matched, 0);
        assert!(sel.checked_indices().is_empty());
    }

    /// Names that share a lowercase form are confirmed with Windows in a local folder (#3392).
    ///
    /// Fails when: the key alone decides (both rows get marked), an ordinary case difference stops
    /// matching, or only one of several names with the same key is tried.
    #[test]
    fn mark_by_names_leaves_names_that_windows_keeps_apart() {
        let rows = ["\u{E5}.txt", "\u{212B}.txt", "k.txt", "\u{212A}.txt"];
        for (names, expected) in [
            (&["\u{212B}.txt"][..], vec![2]),
            (&["\u{E5}.txt"][..], vec![1]),
            (&["\u{C5}.TXT"][..], vec![1]),
            (&["K.txt"][..], vec![3]),
            (&["\u{212A}.txt"][..], vec![4]),
            (&["\u{212B}.txt", "\u{E5}.txt"][..], vec![1, 2]),
        ] {
            let (mut sel, m) = real_model(&rows);
            let matched = ItemListController::on_mark_by_names(
                &mut sel,
                &m,
                &names_of(names),
                NameEquivalence::IgnoreCaseAsWindows,
            );
            assert_eq!(sel.checked_indices(), expected, "{names:?}");
            assert_eq!(matched, expected.len(), "{names:?}");
        }
    }

    /// Additively marks by index (#2293, mark-all during a search). Existing checks are kept and
    /// `..` is not marked. The return value is the number of rows that matched (excluding
    /// protected rows).
    #[test]
    fn mark_indices_is_additive_and_skips_parent() {
        let (mut sel, m) = real_model(&["a.txt", "b.txt", "c.txt"]);
        sel.set_checked(3, true); // mark c.txt first, unrelated
        // Index 0 is `..` (a protected row). b.txt (2) stays out of scope.
        let matched = ItemListController::on_mark_indices(&mut sel, &m, &[0, 1]);
        assert_eq!(
            matched, 1,
            "`..` is excluded, and only 1 item was actually marked"
        );
        assert_eq!(sel.checked_indices(), vec![1, 3]);
        assert!(!sel.checked_indices().contains(&0), "`..` is not marked");
    }

    /// An out-of-range index is ignored (it does not panic).
    #[test]
    fn mark_indices_ignores_out_of_range() {
        let (mut sel, m) = real_model(&["a.txt"]);
        let matched = ItemListController::on_mark_indices(&mut sel, &m, &[99]);
        assert_eq!(matched, 0);
        assert!(sel.checked_indices().is_empty());
    }

    /// The restore is a **replacement**, not an addition. A check that was applied before the call
    /// drops if it is not in the carried-over set. If additive, "a set wider than before the
    /// re-enumeration" would result, and delete / move, which take the marks as their target, would
    /// be directed at more files than intended.
    #[test]
    fn checks_restore_replaces_rather_than_adds() {
        let (mut sel, m) = real_model(&["a.txt", "b.txt"]);
        sel.set_checked(2, true); // mark b.txt beforehand
        ItemListController::on_set_checks_by_path(&mut sel, &m, &paths_of(&["C:\\dir\\a.txt"]));
        assert_eq!(sel.checked_indices(), vec![1]);
    }

    /// `..` is not marked even if the path matches (the exclusion from the check targets takes
    /// effect here too).
    #[test]
    fn checks_restore_never_marks_the_parent_row() {
        let (mut sel, m) = real_model(&["a.txt"]);
        ItemListController::on_set_checks_by_path(
            &mut sel,
            &m,
            &paths_of(&["C:\\", "C:\\dir\\a.txt"]),
        );
        assert_eq!(sel.checked_indices(), vec![1]);
    }

    // ─── The repaint range (#1695) ─────────────────────────────────────
    //
    // The correctness of the set itself is held by the brute-force tests of `SelectionManager`.
    // Here only two things are pinned down: **one input's worth comes out carried in the
    // `InputOutcome`**, and an input that cannot be narrowed falls to the whole area.

    #[test]
    fn nav_repaints_only_the_two_rows_involved() {
        let (mut sel, m) = setup(200);
        sel.select_single(10);
        let out = ItemListController::on_nav(&mut sel, &m, NavKey::Down, false, 3, 1);
        // One arrow key stroke repaints only the move source and the move destination.
        assert_eq!(out.repaint, ItemChanges::Items(vec![10, 11]));
    }

    #[test]
    fn grid_group_nav_repaints_only_the_two_cells_involved() {
        let (mut sel, m) = setup(200);
        sel.select_single(10);
        // The route that resolves the destination from the geometry and passes it in (#1291) rides
        // the same container too.
        let out = ItemListController::on_move_to(&mut sel, &m, 16, false);
        assert_eq!(out.repaint, ItemChanges::Items(vec![10, 16]));
    }

    /// Also on `on_move_to`, the route that crosses headings in the grid's group display (#1291),
    /// Shift involves the check linkage (#1423 M2, the same rule as `on_nav`).
    #[test]
    fn grid_group_shift_move_marks_too() {
        let (mut sel, m) = setup(10);
        sel.select_single(2);
        ItemListController::on_move_to(&mut sel, &m, 4, true);
        assert_eq!(sel.selected_indices(), vec![2, 3, 4]);
        assert_eq!(sel.checked_indices(), vec![2, 3, 4]);
    }

    #[test]
    fn a_wide_shift_range_repaints_everything() {
        let (mut sel, m) = setup(500);
        sel.select_single(0);
        let out = ItemListController::on_nav(&mut sel, &m, NavKey::End, true, 3, 1);
        // A range extension that exceeds the limit falls to the whole area (the decision is in one
        // place, the recorder of `SelectionManager`).
        assert_eq!(out.repaint, ItemChanges::Full);
    }

    #[test]
    fn a_narrow_shift_range_still_repaints_only_that_range() {
        let (mut sel, m) = setup(500);
        sel.select_single(0);
        let out = ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        assert_eq!(out.repaint, ItemChanges::Items(vec![0, 1]));
    }

    #[test]
    fn empty_click_repaints_the_rows_it_cleared() {
        let (mut sel, m) = setup(100);
        ItemListController::on_row_click(&mut sel, &m, 4, false, false);
        let out = ItemListController::on_empty_click(&mut sel);
        assert_eq!(out.repaint, ItemChanges::Items(vec![4]));
    }

    #[test]
    fn an_input_that_changes_nothing_repaints_nothing() {
        let (mut sel, m) = setup(100);
        // The checkbox of `..` (display order 0) cannot be operated, so there is nothing to
        // repaint.
        let out = ItemListController::on_checkbox_click(&mut sel, &m, 0);
        assert_eq!(out.repaint, ItemChanges::None);
        assert_eq!(out.ensure_visible, None);
        // The same for an arrow key in an empty list.
        let (mut empty, _m) = setup(0);
        let out = ItemListController::on_nav(&mut empty, &m, NavKey::Down, false, 3, 1);
        assert_eq!(out.repaint, ItemChanges::None);
    }

    #[test]
    fn toggle_check_all_repaints_per_row_in_a_small_folder_and_fully_in_a_large_one() {
        let (mut small, m) = setup(4);
        let out = ItemListController::on_toggle_check_all(&mut small, &m);
        // The 3 rows excluding `..`.
        assert_eq!(out.repaint, ItemChanges::Items(vec![1, 2, 3]));

        let (mut large, m) = setup(500);
        let out = ItemListController::on_toggle_check_all(&mut large, &m);
        assert_eq!(out.repaint, ItemChanges::Full);
    }

    #[test]
    fn space_repaints_the_toggled_row_and_the_next_one() {
        let (mut sel, m) = setup(100);
        sel.select_single(1);
        let out = ItemListController::on_space(&mut sel, &m);
        // The row whose check was inverted, and the next row to which the focus moved.
        assert_eq!(out.repaint, ItemChanges::Items(vec![1, 2]));
    }
}
