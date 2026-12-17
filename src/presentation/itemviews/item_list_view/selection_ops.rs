//! The public API of `ItemListView` for selection / focus / checks.
//!
//! Formerly the "public API for selection / focus / checks" section (#480 Phase G-1). It exposes
//! operations on `SelectionManager` so that the real app (pane_controller / command_handler /
//! keyboard) can call the equivalent of the current native ListView's `ListViewOperation`. The
//! semantics follow the two-system vocabulary of `SelectionManager` (selected = highlighted
//! selection / checked = check set).

use super::*;
use crate::presentation::utils::{SelectionSummary, summarize_selection};

impl ItemListView {
    /// The display-order indices that are highlighted-selected (ascending).
    pub fn selected_indices(&self) -> Vec<usize> {
        unsafe { state_mut(self.handle) }.map_or_else(Vec::new, |s| s.selection.selected_indices())
    }

    /// The focused row (the current row). `None` if it is not settled yet.
    pub fn focused_index(&self) -> Option<usize> {
        unsafe { state_mut(self.handle) }.and_then(|s| s.selection.current())
    }

    /// A summary of the operation target (count / total size of files only / whether it contains
    /// a file, #680 / #2424).
    ///
    /// **What is counted is the same set as the operation target**: if there is even one check
    /// (mark), the check set; otherwise the single focused row (the cursor row). This is the same
    /// rule as [`Pane::get_selected_file_items`], which copy, delete and the like actually
    /// receive, and `..` is not counted in either case. It used to count the highlighted
    /// selection, but the highlight is in effect the single cursor row, so even with 5 rows
    /// marked it showed "1 selected", which contributed to accidents where a delete was approved
    /// without reading the count in the confirmation (#2424).
    ///
    /// Because the status bar calls this path on every selection change, the following two
    /// measures keep it from being dragged by either the total count or the mark count:
    ///
    /// - The aggregation itself neither clones `item_at` nor allocates the `Vec` of
    ///   `checked_indices`; it folds over references on the model alone (the scan is
    ///   proportional to the mark count and does not depend on the total count of the list).
    /// - When there are marks, the result is cached keyed by the `check_epoch` of the check set.
    ///   `ILVN_COMMAND_TARGET_CHANGED` fires even when only the focus moves, so in a case like
    ///   moving only the focus with the arrow keys while 100,000 items stay marked, the cache
    ///   hits and no re-aggregation happens at all. Replacing the list, applying a differential
    ///   update, filtering and sorting also write into the check set through `set_count` /
    ///   `remap`, so the cache is invalidated naturally when the content changes.
    /// - The single cursor row when there are no marks is O(1), so it is not cached (if the focus
    ///   movement were included in the key, even the side with marks would re-aggregate on every
    ///   focus movement).
    ///
    /// [`Pane::get_selected_file_items`]: crate::presentation::components::pane::Pane::get_selected_file_items
    pub fn selection_summary(&self) -> SelectionSummary {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return SelectionSummary::default();
        };
        if !state.selection.has_any_checked() {
            let Some(model) = state.model.as_deref() else {
                return SelectionSummary::default();
            };
            return summarize_selection(
                state
                    .selection
                    .current()
                    .and_then(|i| model.item_at(i))
                    .into_iter(),
            );
        }
        let check_epoch = state.selection.check_epoch();
        if let Some((cached_epoch, cached)) = state.selection_summary_cache
            && cached_epoch == check_epoch
        {
            return cached;
        }
        let Some(model) = state.model.as_deref() else {
            return SelectionSummary::default();
        };
        let summary = summarize_selection(
            state
                .selection
                .checked_iter()
                .filter_map(|i| model.item_at(i)),
        );
        state.selection_summary_cache = Some((check_epoch, summary));
        summary
    }

    /// The first index that is highlighted-selected. Equivalent to the native ListView's
    /// `get_selected_item_index` (the first `LVNI_SELECTED`).
    pub fn selected_index(&self) -> Option<usize> {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.selection.selected_indices().first().copied())
    }

    /// Whether `index` is highlighted-selected.
    pub fn is_selected(&self, index: usize) -> bool {
        unsafe { state_mut(self.handle) }.is_some_and(|s| s.selection.is_selected(index))
    }

    /// Whether `index` is checked. Equivalent to the native ListView's `is_selected` (which in
    /// substance is the check test). Used by the collection of file-operation targets
    /// (`Pane::get_selected_items`).
    pub fn is_checked(&self, index: usize) -> bool {
        unsafe { state_mut(self.handle) }.is_some_and(|s| s.selection.is_checked(index))
    }

    /// The total number of items.
    pub fn item_count(&self) -> usize {
        unsafe { state_mut(self.handle) }.map_or(0, |s| s.selection.count())
    }

    /// Whether there is even one check.
    pub fn has_any_checked(&self) -> bool {
        unsafe { state_mut(self.handle) }.is_some_and(|s| s.selection.has_any_checked())
    }

    /// The display-order index when exactly one item is checked (#1501). Does not allocate a `Vec`.
    pub fn single_checked_index(&self) -> Option<usize> {
        unsafe { state_mut(self.handle) }.and_then(|s| s.selection.single_checked_index())
    }

    /// The display-order indices that are checked (ascending).
    pub fn checked_indices(&self) -> Vec<usize> {
        unsafe { state_mut(self.handle) }.map_or_else(Vec::new, |s| s.selection.checked_indices())
    }

    /// Highlight-selects `index` alone and puts the focus on it (other selections are cleared).
    pub fn set_selected(&self, index: usize) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        state.selection.select_single(index);
        self.invalidate();
    }

    /// Check all / uncheck all (not a toggle). `..` is never checked.
    pub fn select_all(&self, select: bool) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        ItemListController::on_select_all(&mut state.selection, model, select);
        self.invalidate();
    }

    /// Moves the checks of the rows that match the pattern as `spec` prescribes (#860 / #1487,
    /// the confirmation of `G`). The default (no switch) is an additive grant that keeps the
    /// existing checks.
    pub fn mark_by_pattern(&self, spec: &MarkPatternSpec) {
        self.with_spec(spec, ItemListController::on_mark_by_pattern);
    }

    /// Toggles the checks of the rows that match the pattern (#860, `mark-pattern-toggle`). If all
    /// the matches are already checked, they are unchecked; otherwise they are checked. The
    /// operation switches of `spec` are not consulted.
    pub fn toggle_mark_by_pattern(&self, spec: &MarkPatternSpec) {
        self.with_spec(spec, ItemListController::on_toggle_mark_by_pattern);
    }

    /// [`mark_by_pattern`](Self::mark_by_pattern) /
    /// [`toggle_mark_by_pattern`](Self::toggle_mark_by_pattern). The shared part: passes the model
    /// along to the controller's `op` and repaints.
    fn with_spec(
        &self,
        spec: &MarkPatternSpec,
        op: fn(&mut SelectionManager, &dyn ItemModel, &MarkPatternSpec),
    ) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        op(&mut state.selection, model, spec);
        self.invalidate();
    }

    /// Checks at once the rows that match `criteria` in a comparison with the opposite pane (#861,
    /// `compare-mark`). The existing checks are kept (the grant is additive).
    pub fn mark_by_compare(&self, other: &FolderIndex, criteria: CompareCriteria) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        ItemListController::on_mark_by_compare(&mut state.selection, model, other, criteria);
        self.invalidate();
    }

    /// The real paths of the checked rows (display order, #1407). The collection point for
    /// carrying marks across a re-enumeration of the same folder; the restore is received by
    /// [`set_checks_by_path`](Self::set_checks_by_path).
    ///
    /// Checks hidden by the instant filter (#642) are not included (those in `filter_sel_backup`
    /// have no display index in the model and there is no way to look up their paths).
    pub fn checked_paths(&self) -> Vec<std::path::PathBuf> {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return Vec::new();
        };
        // Normally there is no check at all, so cut off before consulting the model.
        if !state.selection.has_any_checked() {
            return Vec::new();
        }
        let Some(model) = state.model.as_deref() else {
            return Vec::new();
        };
        ItemListController::checked_paths(&state.selection, model)
    }

    /// Leaves only the rows given by path checked (#1407). The checks of rows not given are
    /// dropped.
    pub fn set_checks_by_path(&self, paths: &std::collections::HashSet<std::path::PathBuf>) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        ItemListController::on_set_checks_by_path(&mut state.selection, model, paths);
        self.invalidate();
    }

    /// The names of the checked rows (display order, #1459 M3). The collection point for copying
    /// marks over to the opposite pane.
    pub fn checked_names(&self) -> Vec<String> {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return Vec::new();
        };
        if !state.selection.has_any_checked() {
            return Vec::new();
        }
        let Some(model) = state.model.as_deref() else {
            return Vec::new();
        };
        ItemListController::checked_names(&state.selection, model)
    }

    /// Additively checks the displayed rows whose name is one of `names` by the rule `case`
    /// (#1459 M3, copying marks over to the opposite pane). The existing checks are kept. The
    /// return value is the number of rows that matched.
    pub fn mark_by_names(
        &self,
        names: &[String],
        case: crate::domain::file_system::NameEquivalence,
    ) -> usize {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return 0;
        };
        let Some(model) = state.model.as_deref() else {
            return 0;
        };
        let matched =
            ItemListController::on_mark_by_names(&mut state.selection, model, names, case);
        if matched > 0 {
            self.invalidate();
        }
        matched
    }

    /// Additively checks the rows whose display-order index is in `indices` (#2293, mark-all
    /// during a search). The existing checks are kept. The return value is the number of rows
    /// that matched (excluding protected rows).
    pub fn mark_indices(&self, indices: &[usize]) -> usize {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return 0;
        };
        let Some(model) = state.model.as_deref() else {
            return 0;
        };
        let matched = ItemListController::on_mark_indices(&mut state.selection, model, indices);
        if matched > 0 {
            self.invalidate();
        }
        matched
    }

    /// Inverts the checks of all rows except `..` (#860, `Shift+Home`).
    pub fn invert_checks(&self) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        ItemListController::on_invert_checks(&mut state.selection, model);
        self.invalidate();
    }

    /// Marks from the cursor onward (#1346). Of the displayed rows, additively marks those from
    /// the cursor row to the end (excluding `..`). The existing marks are kept.
    pub fn mark_to_end(&self) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        ItemListController::on_mark_to_end(&mut state.selection, model);
        self.invalidate();
    }

    /// Marks up to the cursor (#1346). The opposite direction of [`Self::mark_to_end`].
    pub fn mark_to_start(&self) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        ItemListController::on_mark_to_start(&mut state.selection, model);
        self.invalidate();
    }

    /// Range mark from the previous mark position (#1346). If there is no anchor, does nothing and
    /// returns `false`.
    pub fn mark_range_from_anchor(&self) -> bool {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return false;
        };
        let Some(model) = state.model.as_deref() else {
            return false;
        };
        let applied = ItemListController::on_mark_range_from_anchor(&mut state.selection, model);
        if applied {
            self.invalidate();
        }
        applied
    }

    /// Same-kind mark (#1459 M2). Additively marks at once the displayed rows of the same kind as
    /// the cursor row by the criterion `kind` (`..` is excluded). `None` when there is no cursor
    /// or the cursor is on `..`.
    pub fn mark_similar(
        &self,
        kind: crate::presentation::itemviews::controller::SimilarKind,
        case: crate::domain::file_system::NameEquivalence,
    ) -> Option<usize> {
        let state = (unsafe { state_mut(self.handle) })?;
        let model = state.model.as_deref()?;
        let matched = ItemListController::on_mark_similar(&mut state.selection, model, kind, case);
        if matched.is_some() {
            self.invalidate();
        }
        matched
    }

    /// Inverts the check of `index` (no selection accompanies it). `..` is not inverted.
    pub fn toggle_selection(&self, index: usize) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        ItemListController::on_toggle_check(&mut state.selection, model, index);
        self.invalidate();
    }

    /// Collapses / expands the group whose heading has the keyboard focus (`Space` on a heading,
    /// #3122). `false` when no heading has the focus. Does not notify the parent: see
    /// [`group_focus::toggle_focused_header`].
    pub fn toggle_focused_group(&self) -> bool {
        group_focus::toggle_focused_header(self.handle)
    }

    /// Clears all of the highlighted selection and the focus (the checks are kept).
    pub fn clear_selection_and_focus(&self) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        state.selection.clear_selection();
        self.invalidate();
    }

    /// Removes `index` alone from the highlighted selection and the focus (the checks are kept).
    pub fn remove_selection_and_focus(&self, index: usize) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        state.selection.deselect(index);
        self.invalidate();
    }

    /// Scrolls so that the whole row `index` is visible.
    ///
    /// Does not send `ILVN_VIEWPORT_CHANGED` to the parent. For the caller's responsibility, see
    /// the doc of
    /// [`ListViewOperation::ensure_visible`](crate::presentation::components::specs::ListViewOperation::ensure_visible)
    /// (#1116).
    pub fn ensure_visible(&self, index: usize) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let offset = state.layouter.offset_to_reveal(index);
        if offset != state.layouter.scroll_offset() {
            state.layouter.set_scroll_offset(offset);
            sync_scroll_pos(self.handle, state); // reflect on the scroll bar + repaint
        }
    }

    /// The current scroll position (px, #1407). The collection point for keeping the appearance
    /// across a re-enumeration of the same folder; the restore is received by
    /// [`set_scroll_offset`](Self::set_scroll_offset).
    pub fn scroll_offset(&self) -> i32 {
        unsafe { state_mut(self.handle) }.map_or(0, |s| s.layouter.scroll_offset())
    }

    /// Restores the scroll position (px, #1407). A value that overshoots because the count has
    /// shrunk is clamped to `[0, max]` on the `Layouter` side.
    pub fn set_scroll_offset(&self, offset: i32) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        if offset == state.layouter.scroll_offset() {
            return;
        }
        state.layouter.set_scroll_offset(offset);
        sync_scroll_pos(self.handle, state); // reflect on the scroll bar + repaint
    }

    /// Posts a cursor move to the top / end to its own view (`Ctrl+Home` / `Ctrl+End` etc.,
    /// #1390).
    ///
    /// Called from the production implementations of
    /// [`ListViewOperation::navigate_to_edge`](crate::presentation::components::specs::ListViewOperation::navigate_to_edge)
    /// and
    /// [`TreeViewOperation::navigate_to_edge`](crate::presentation::components::specs::TreeViewOperation::navigate_to_edge).
    /// The actual application is done by the receiver of `ILVM_NAV_EDGE`
    /// (`input::handle_edge_nav`), through the same route as a real key press.
    pub fn post_nav_edge(&self, to_end: bool, extend: bool) {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                Some(self.handle),
                ILVM_NAV_EDGE,
                encode_nav_edge(to_end, extend),
                LPARAM(0),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::item_model::FileItemModel;
    use crate::domain::file_system::FileType;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    /// Creates a real view that has `..` first, followed by `item1` to `item{n-1}` (size =
    /// number). The caller calls `DestroyWindow` on the returned host.
    fn view_with_items(n: usize) -> (HWND, ItemListView) {
        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                600,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("failed to create the verification window");
        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("failed to create the list view");
        let items: Vec<FileItem> = (0..n)
            .map(|i| {
                if i == 0 {
                    FileItem::new(
                        "..".to_string(),
                        PathBuf::from(".."),
                        FileType::ParentDir,
                        0,
                        None,
                        0,
                    )
                } else {
                    FileItem::new(
                        format!("item{i}.txt"),
                        PathBuf::from(format!("item{i}.txt")),
                        FileType::File,
                        i as u64,
                        None,
                        0,
                    )
                }
            })
            .collect();
        view.set_model(Box::new(FileItemModel::new(items)));
        (host, view)
    }

    fn with_selection(view: &ItemListView, f: impl FnOnce(&mut SelectionManager)) {
        let state = unsafe { state_mut(view.handle) }.expect("the view has no state");
        f(&mut state.selection);
    }

    /// "N selected" counts the marks (checks) and does not count the highlight (i.e. the cursor
    /// row) (#2424). With the old implementation (which folds in the highlight) it would come out
    /// as the single cursor row and fail.
    #[test]
    fn selection_summary_counts_the_marks_not_the_highlight() {
        let (host, view) = view_with_items(30);
        with_selection(&view, |s| {
            s.select_single(25);
            s.set_checked(3, true);
            s.set_checked(5, true);
            s.set_checked(7, true);
        });
        assert_eq!(
            view.selection_summary(),
            SelectionSummary {
                count: 3,
                size: 3 + 5 + 7,
                has_file: true,
            }
        );
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// Without marks, the operation target is the single cursor row (the same as
    /// `Pane::get_selected_file_items`). If the cursor is on `..`, it is not counted.
    #[test]
    fn selection_summary_falls_back_to_the_cursor_row_without_marks() {
        let (host, view) = view_with_items(30);
        with_selection(&view, |s| s.set_focus(12));
        assert_eq!(
            view.selection_summary(),
            SelectionSummary {
                count: 1,
                size: 12,
                has_file: true,
            }
        );
        with_selection(&view, |s| s.set_focus(0));
        assert_eq!(view.selection_summary(), SelectionSummary::default());
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// Even when only the marks change without moving the cursor, the cache does not return a
    /// stale value. If the cache key were reverted to the highlight's `epoch`, adding and
    /// inverting marks would not reach the display, and this test fails.
    #[test]
    fn selection_summary_follows_mark_changes_without_moving_the_cursor() {
        let (host, view) = view_with_items(10);
        with_selection(&view, |s| {
            s.select_single(1);
            s.set_checked(2, true);
        });
        assert_eq!(view.selection_summary().count, 1);

        with_selection(&view, |s| s.set_checked(4, true));
        assert_eq!(view.selection_summary().count, 2);
        assert_eq!(view.selection_summary().size, 2 + 4);

        // Invert the marks (of the 9 rows excluding `..`, 2 are already marked → 7 rows).
        view.invert_checks();
        assert_eq!(view.selection_summary().count, 7);

        // Removing all the marks returns to the cursor row (1).
        with_selection(&view, |s| s.clear_checks());
        assert_eq!(
            view.selection_summary(),
            SelectionSummary {
                count: 1,
                size: 1,
                has_file: true,
            }
        );
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// Even when marks already exist and only the marks increase, with neither the focus nor the
    /// highlight count changing, the command-target summary changes (i.e.
    /// `ILVN_COMMAND_TARGET_CHANGED` is sent and the status bar follows). If `check_epoch` were
    /// removed from the summary, this test fails because `has_checked` stays true.
    #[test]
    fn command_target_summary_changes_when_only_the_marks_change() {
        let (host, view) = view_with_items(10);
        let summary_now = || {
            let state = unsafe { state_mut(view.handle) }.expect("the view has no state");
            super::super::command_target_summary(state)
        };
        // With 0 marks, a count update that merely writes into the check set (which a batch
        // append of streaming enumeration and a differential update go through) does not change
        // the summary, i.e. it does not add notifications.
        with_selection(&view, |s| s.select_single(1));
        let before = summary_now();
        with_selection(&view, |s| s.set_count(10));
        assert_eq!(
            summary_now(),
            before,
            "the summary changed on a count update with 0 marks"
        );

        with_selection(&view, |s| s.set_checked(2, true));
        let before = summary_now();
        with_selection(&view, |s| s.set_checked(5, true));
        assert_ne!(
            summary_now(),
            before,
            "the summary did not change on adding a mark"
        );

        let before = summary_now();
        view.invert_checks();
        assert_ne!(
            summary_now(),
            before,
            "the summary did not change on inverting marks"
        );
        unsafe {
            let _ = DestroyWindow(host);
        }
    }
}
