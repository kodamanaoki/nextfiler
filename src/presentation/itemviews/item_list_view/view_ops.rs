//! The public API of `ItemListView` for column definitions, column width persistence, sorting, the
//! instant filter and row data queries.
//!
//! It bundles the details columns (#836), column width drag/save (#834), the sort pipeline (#540),
//! the instant filter (#642), and stable ID / row data access (`stable_id` / `item_at` /
//! `for_each_item`). It depends on the main body ([`super`]) through `use super::*` for state
//! accessors, free functions and constants.

use super::*;
use crate::application::item_model::ViewChange;

impl ItemListView {
    /// Rebuilds and applies the column definitions (the columns, widths and labels according to the
    /// mode and the current DPI).
    ///
    /// Equivalent to the native ListView's `set_columns(theme)`. It uses `state.dpi` for the DPI
    /// and `column_label` (`fl!`) for the labels, so no arguments are needed. In tree mode, the
    /// Name column follows the client width.
    pub fn set_columns(&self) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        // Whether the search results' "Location" column (#653) is present, the visible columns
        // (#836) and the icon size tier (#883) keep the current display state.
        let mut metrics = build_metrics_for(
            state.mode,
            state.dpi,
            state.show_location,
            state.visible_columns.as_deref(),
            state.icon_size,
            state.label.line_height(),
        );
        apply_width_overrides(&mut metrics.columns, &state.columns.widths, state.dpi);
        install_metrics(state, metrics, None);
        sync_tree_column_width(state);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// Applies the "columns to show (visible columns)" the user chose (#836). `columns` is the set
    /// of toggleable basic columns (Name/Size/Type/Modified/Status), and `None` returns to the
    /// default display columns (the "Status" column drops out because it is hidden by default,
    /// #1105). Name is required, so it is always included internally, and the column order is
    /// normalized to the canonical order (Name→Size→Type→Modified→Status). The search results'
    /// "Location" column (#653) is on a separate axis, so this setting does not control it (it
    /// keeps the current display state and is appended at the end).
    ///
    /// Only the column layout changes; the item count, scroll amount, selection and model are kept
    /// (no re-enumeration is needed; it just pulls each cell text from the existing `ItemRoles`).
    /// In modes other than List it only remembers the visible set and does not change the current
    /// columns (tree = one Name column / grid = no columns).
    pub fn set_visible_columns(&self, visible: Option<Vec<ColumnId>>) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        // The remembered value is normalized to the canonical order with Name required. The default
        // (all columns) is held as `None`, matching the TOML / menu representation too.
        state.visible_columns = visible.map(|cols| normalize_visible_columns(Some(&cols)));
        // Only List mode has columns. Tree/Grid do not change the column layout and only update the
        // remembered value.
        if state.mode != ViewMode::List {
            return;
        }
        let mut metrics = build_metrics_for(
            state.mode,
            state.dpi,
            state.show_location,
            state.visible_columns.as_deref(),
            state.icon_size,
            state.label.line_height(),
        );
        // Even when the columns are rebuilt by switching the visible columns, keep the column
        // widths the user changed (#834).
        apply_width_overrides(&mut metrics.columns, &state.columns.widths, state.dpi);
        install_metrics(state, metrics, None);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// Returns the current effective visible columns (the set of basic columns) in canonical order
    /// (#836). The default (unset) is the default display columns (Name/Size/Type/Modified; the
    /// "Status" column is hidden by default, #1105). The search results' "Location" column (#653)
    /// is not included because it is on a separate axis. The parent (`PaneController`) uses it for
    /// the check state of the column selection menu and as the base set for toggling.
    pub fn visible_columns(&self) -> Vec<ColumnId> {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return default_visible_columns();
        };
        normalize_visible_columns(state.visible_columns.as_deref())
    }

    /// Returns whether the screen coordinates `(screen_x, screen_y)` are inside the List mode
    /// column header band (#836). The parent (`WM_CONTEXTMENU`) uses it to decide whether to show
    /// the column selection menu (header right-click). `false` for Tree/Grid mode (no header) or
    /// out of range.
    pub fn point_in_header(&self, screen_x: i32, screen_y: i32) -> bool {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return false;
        };
        if state.mode != ViewMode::List {
            return false;
        }
        let header_h = state.metrics.header_height;
        if header_h <= 0 {
            return false;
        }
        let mut pt = POINT {
            x: screen_x,
            y: screen_y,
        };
        // Screen→client conversion. A failure (invalid window, etc.) is treated as outside the
        // band.
        if unsafe { ScreenToClient(self.handle, &mut pt) }.0 == 0 {
            return false;
        }
        pt.y >= 0 && pt.y < header_h && pt.x >= 0 && pt.x < state.layouter.total_columns_width()
    }

    /// The display index of the row under the screen coordinates (#884). `None` for a margin where
    /// there is no row.
    ///
    /// Used to decide whether to show the context menu as "for an item" or "for the folder (new,
    /// paste)". The selection or focus cannot stand in for it — right-clicking a margin does not
    /// move the focused row (Explorer always shows the folder menu for a margin).
    pub fn index_at_point(&self, screen_x: i32, screen_y: i32) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        let mut pt = POINT {
            x: screen_x,
            y: screen_y,
        };
        if unsafe { ScreenToClient(self.handle, &mut pt) }.0 == 0 {
            return None;
        }
        state.layouter.hit_test(pt.x, pt.y)
    }

    /// Rebuilds only the column header labels in the current locale and repaints.
    ///
    /// Equivalent to the native ListView's `update_column_headers(theme)` (on a locale switch). The
    /// column widths and layout do not change. The `theme` argument is not taken because it is
    /// unused even in the native one.
    pub fn update_column_headers(&self) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        relabel_headers(state);
        self.invalidate();
    }

    /// Moves keyboard focus to this view.
    pub fn set_focus(&self) {
        unsafe {
            let _ = SetFocus(Some(self.handle));
        }
    }

    /// Internal D&D (#587). If the row at the client coordinates `(x, y)` is a folder row that can
    /// be dropped on, returns its display index (`..` is excluded). File rows and margins give
    /// `None` (= a drop onto the current directory).
    pub fn folder_index_at(&self, x: i32, y: i32) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        dnd::list_folder_index_at(state, x, y)
    }

    /// Internal D&D (#587). Returns the tree node handle at the client coordinates `(x, y)` (tree
    /// mode only).
    pub fn node_at(&self, x: i32, y: i32) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        dnd::tree_node_at(state, x, y)
    }

    /// The tree node handle under the screen coordinates (#1742). `None` for a margin where there
    /// is no node.
    ///
    /// Used to decide the target of the right-click menu. `WM_CONTEXTMENU` carries screen
    /// coordinates, so the only difference from [`node_at`](Self::node_at) is `ScreenToClient`. It
    /// is symmetric with the list side's [`index_at_point`](Self::index_at_point).
    pub fn node_at_point(&self, screen_x: i32, screen_y: i32) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        let mut pt = POINT {
            x: screen_x,
            y: screen_y,
        };
        if unsafe { ScreenToClient(self.handle, &mut pt) }.0 == 0 {
            return None;
        }
        dnd::tree_node_at(state, pt.x, pt.y)
    }

    /// Internal D&D (#587). Takes out the committed drop information (taking it out clears it).
    pub fn take_pending_drop(&self) -> Option<PendingDrop> {
        let state = unsafe { state_mut(self.handle) }?;
        state.dnd.pending_drop.take()
    }

    /// Takes out the sort request [`SortSpec`] committed by a column header click (#540 Phase 2).
    /// Taking it out clears it. The parent (`listview_notify_handler`) calls it on receiving
    /// `ILVN_HEADER_CLICK`.
    pub fn take_pending_sort(&self) -> Option<SortSpec> {
        let state = unsafe { state_mut(self.handle) }?;
        state.sort.pending.take()
    }

    /// The current sort [`SortSpec`] as the user sees it (#1480). It prefers the last requested
    /// sort (as requested even before a background sort completes) and otherwise returns the
    /// model's value. The header's ascending/descending toggle base, the menu check marks and the
    /// "current value" of the sort commands all read this. If the view is uninitialized, the
    /// default (a single key of name, ascending).
    pub fn current_sort(&self) -> SortSpec {
        unsafe { state_mut(self.handle) }
            .map(|state| current_sort_of(state))
            .unwrap_or_default()
    }

    /// The sort the model actually has (not looking at the record of the request). An access point
    /// for observing "requested" and "applied" separately in tests. `None` if no model is set.
    #[cfg(test)]
    pub fn model_sort(&self) -> Option<SortSpec> {
        let state = unsafe { state_mut(self.handle) }?;
        state.model.as_deref().map(|m| m.sort_spec())
    }

    /// Records a sort requested through a route other than the header (the sort command, #1480) as
    /// the toggle base for the next header click. Without recording it, pressing the header before
    /// a background sort completes would decide ascending/descending from the old request.
    pub fn note_requested_sort(&self, spec: SortSpec) {
        if let Some(state) = unsafe { state_mut(self.handle) } {
            state.sort.requested = Some(spec);
        }
    }

    /// Discards the recorded request (#1480). When a background sort's result is discarded because
    /// the tab was deactivated, leaving only the request would keep the menu check marks and the
    /// header toggle base out of step with the actual order.
    pub fn forget_requested_sort(&self) {
        if let Some(state) = unsafe { state_mut(self.handle) } {
            state.sort.requested = None;
        }
    }

    /// Applies the saved column widths (#834, from `ViewProperties.column_widths`) to this view.
    /// `widths` maps a column config key ("name", etc.) to **96dpi logical px**. Unknown keys and
    /// the Location column key are ignored. The overrides are held in the ViewState and kept across
    /// later column rebuilds (mode switch, DPI change). The parent (`PaneController`) calls it with
    /// the resolved values when navigation completes. An empty map clears them (all columns use the
    /// hard-coded defaults).
    pub fn apply_saved_column_widths(&self, widths: &std::collections::BTreeMap<String, i32>) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let mut overrides = HashMap::new();
        for (key, &w) in widths {
            // The Location column (#653) is a separate search-only axis whose width is not
            // persisted, so ignore it even if the key is present.
            if let Some(col) =
                columns::column_by_config_str(key).filter(|c| *c != columns::LOCATION)
            {
                // A floor so that a broken value (0 or negative) is not carried in as a saved
                // value. **The effective lower bound is not decided here** — the per-column lower
                // bound is applied in device px by `apply_width_overrides` (`col_min_width` of
                // #1911).
                overrides.insert(col, w.max(COL_MIN_WIDTH));
            }
        }
        // If nothing changed, avoid rebuilding (suppresses a needless invalidate on every
        // navigation).
        if state.columns.widths == overrides {
            return;
        }
        state.columns.widths = overrides;
        // Reflect it immediately in the current column definitions (only List is affected;
        // Tree/Grid have no columns and it is effectively a no-op). The widths are overridden after
        // also respecting the visible columns (#836) filter.
        let mut metrics = build_metrics_for(
            state.mode,
            state.dpi,
            state.show_location,
            state.visible_columns.as_deref(),
            state.icon_size,
            state.label.line_height(),
        );
        apply_width_overrides(&mut metrics.columns, &state.columns.widths, state.dpi);
        install_metrics(state, metrics, None);
        sync_tree_column_width(state);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// Fits the width of column `column` to its contents (autofit, #1499). Returns `true` if it
    /// could be fitted.
    ///
    /// For how the width is decided and the cap on the number of measured items, see
    /// [`autofit`](super::autofit). The committed width goes into the same `pending_widths` as a
    /// column drag, so the caller must take it with [`take_pending_column_widths`] and save it to
    /// `ViewProperties.column_widths` (if not saved, it disappears on the next navigation).
    /// `false` for Tree/Grid mode, which has no header, and for hidden columns.
    ///
    /// [`take_pending_column_widths`]: Self::take_pending_column_widths
    pub fn autofit_column(&self, column: ColumnId) -> bool {
        autofit::autofit(self.handle, autofit::Target::One(column))
    }

    /// Fits the widths of all displayed columns to their contents (autofit, #1499). The details are
    /// the same as [`autofit_column`](Self::autofit_column).
    pub fn autofit_all_columns(&self) -> bool {
        autofit::autofit(self.handle, autofit::Target::All)
    }

    /// Requests a refit for always-on autofit (#1829). Call it right after the setting is turned
    /// on.
    ///
    /// It sets the mark and arms the debounce timer immediately (without waiting for a paint), so
    /// [`autofit::DEBOUNCE_MS`] after OK is pressed in the settings dialog, all open tabs are
    /// fitted. If the setting is off, only the mark remains and is picked up by the first paint the
    /// next time it is turned on.
    pub fn request_auto_fit(&self) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        autofit::mark_dirty(state);
        autofit::arm_if_dirty(self.handle, state);
    }

    /// Re-decides automatic column hiding (#1422) with the current setting and width. Call it right
    /// after the setting is switched. Only when the visible columns change does it reseat them and
    /// repaint.
    pub fn refresh_column_layout(&self) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        if refresh_auto_hide(state) {
            update_scrollbar(self.handle, state);
            self.invalidate();
        }
    }

    /// The stable ID of the column under the screen coordinates `(screen_x, screen_y)` (#1499).
    /// `None` outside the header band and in Tree/Grid mode. The header right-click menu uses it to
    /// grab the "column that was pressed".
    ///
    /// What it returns is a stable ID, not an order index. Even if the visible columns change while
    /// the menu is open, it does not point to a different column (#1440).
    pub fn column_at_point(&self, screen_x: i32, screen_y: i32) -> Option<ColumnId> {
        let state = unsafe { state_mut(self.handle) }?;
        if state.mode != ViewMode::List || state.metrics.header_height <= 0 {
            return None;
        }
        let mut pt = POINT {
            x: screen_x,
            y: screen_y,
        };
        unsafe {
            if ScreenToClient(self.handle, &mut pt).0 == 0 {
                return None;
            }
        }
        if pt.y < 0 || pt.y >= state.metrics.header_height {
            return None;
        }
        let index = state.layouter.hit_test_column(pt.x)?;
        column_id_at(state, index)
    }

    /// Takes out the column width map (#834) handed to the parent when a column resize is committed
    /// (taking it out clears it). The parent (`listview_notify_handler`) calls it on receiving
    /// `ILVN_COLUMN_RESIZED` and saves it to the config. The values are **96dpi logical px** of the
    /// columns to save (all columns except the Location column; the key is [`ColumnId::as_str`]).
    pub fn take_pending_column_widths(&self) -> Option<std::collections::BTreeMap<String, i32>> {
        let state = unsafe { state_mut(self.handle) }?;
        state.columns.pending_widths.take()
    }

    /// Returns the stable ID (the source index for the flat model) of display order `index` (#540
    /// Phase 2). Used, when `roles_updater` is re-registered in the new display order after a sort,
    /// to align each `RoleItem.index` to the same stable key as the resolved icons
    /// (`icon_overrides`).
    pub fn stable_id(&self, index: usize) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        state.model.as_deref().and_then(|m| m.stable_id(index))
    }

    /// Returns a clone of the item at display order `index` (#625 single-sourcing). The model sits
    /// behind the HWND userdata and a borrow cannot be taken outside, so a clone is returned.
    /// `None` if out of range or no model is set.
    pub fn item_at(&self, index: usize) -> Option<FileItem> {
        let state = unsafe { state_mut(self.handle) }?;
        state
            .model
            .as_deref()
            .and_then(|m| m.item_at(index))
            .cloned()
    }

    /// Returns a clone of the value, with its metadata scan state, of the row at display order
    /// `index` (#2578). `None` if out of range, no model is set, or the model has no such value
    /// (the tree).
    pub fn metadata_at(&self, index: usize) -> Option<crate::application::item_model::MetadataKey> {
        let state = unsafe { state_mut(self.handle) }?;
        state
            .model
            .as_deref()
            .and_then(|m| m.metadata_at(index))
            .cloned()
    }

    /// The list of paths of rows that are `prefix` itself or under it (with a separator boundary)
    /// (#2250).
    ///
    /// Empty for anything other than the flat model (the tree). The entry point for removing, by
    /// path from the list, the search result list's `LiveSearchChange::Remove { subtree: true, ..
    /// }`.
    pub fn paths_under_any(
        &self,
        prefixes: &std::collections::HashSet<std::path::PathBuf>,
    ) -> Vec<std::path::PathBuf> {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return Vec::new();
        };
        state
            .model
            .as_deref()
            .and_then(|m| m.as_flat())
            .map(|flat| flat.paths_under_any(prefixes))
            .unwrap_or_default()
    }

    /// Scans all items in display order and passes each `(display index, stable ID, &FileItem)` to
    /// `f` (#625 single-sourcing). An entry point for consuming iteratively (roles registration,
    /// name resolution, count aggregation) while avoiding cloning every item. Touching the view
    /// again inside `f` would double-borrow `state_mut`, so the stable ID needed for roles
    /// registration (the source index for the flat model) is passed as an argument.
    /// Scans all items ignoring the instant filter (#642) (#861 folder comparison).
    ///
    /// The **other side** of a folder comparison must be the items that actually exist in the
    /// folder, whether or not they are hidden by narrowing (see
    /// [`ItemModel::for_each_unfiltered`]). For uses that need only the displayed rows, use
    /// [`for_each_item`](Self::for_each_item).
    pub fn for_each_unfiltered_item(&self, f: &mut dyn FnMut(&FileItem)) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        model.for_each_unfiltered(f);
    }

    /// Iterates over all items ignoring the filter, with their stable IDs (source index) (#1385).
    pub fn for_each_unfiltered_item_with_id(&self, f: &mut dyn FnMut(usize, &FileItem)) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        model.for_each_unfiltered_with_id(f);
    }

    pub fn for_each_item(&self, f: &mut dyn FnMut(usize, usize, &FileItem)) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        for i in 0..model.count() {
            if let Some(item) = model.item_at(i) {
                let stable = model.stable_id(i).unwrap_or(i);
                f(i, stable, item);
            }
        }
    }

    /// Builds the aggregation for the file type summary (#1467) for both the **displayed list** and
    /// the **check set** together. If nothing is checked (or only `..`), the second is `None`.
    ///
    /// **What is counted is the checks, not the highlight.** What other commands call the "selected
    /// items" is the check set (what `Pane::get_selected_file_items` looks at), and `Space` and
    /// `Ctrl`/`Shift` clicks all go into it. The highlight, by contrast, is **effectively the
    /// cursor row** — `select_single(0)` runs every time the list is replaced, and the arrow keys'
    /// `move_to(_, false)` is also `select_single`, so exactly one is always set. If the highlight
    /// were counted, "selected items only" would by default be a table of just the one cursor row,
    /// and the 20 items chosen with `Space` would not be included at all (the status bar's "N
    /// selected" counts the checks for the same reason, #2424. But that one is the number of
    /// operation targets, so with no checks it falls back to the one cursor row).
    ///
    /// It folds using only references on the model, without cloning via `item_at` (the same manner
    /// as [`selection_summary`](Self::selection_summary)). **Both are built in a single
    /// `state_mut`** because calling [`is_checked`](Self::is_checked) from inside
    /// [`for_each_item`](Self::for_each_item) would double-borrow `state_mut`, so the caller is not
    /// given a form in which it can be split into two calls. The `Vec` allocation of
    /// `checked_indices` is used as is, because this is passed through only once, when the command
    /// is pressed (unlike the status bar, which runs on every selection).
    ///
    /// What is counted is **the displayed rows after the filter is applied** (not
    /// `for_each_unfiltered`). That is because it must not disagree with the status bar's count and
    /// because the question is "the breakdown of what is visible now"; counting items hidden by
    /// narrowing would not match the screen.
    pub fn file_type_summaries(
        &self,
    ) -> (
        crate::application::file_type_summary::FileTypeSummary,
        Option<crate::application::file_type_summary::FileTypeSummary>,
    ) {
        use crate::application::file_type_summary::{FileTypeSummary, summarize};

        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return (FileTypeSummary::default(), None);
        };
        let checked = state.selection.checked_indices();
        let Some(model) = state.model.as_deref() else {
            return (FileTypeSummary::default(), None);
        };
        let all = summarize((0..model.count()).filter_map(|i| model.item_at(i)));
        let selected = summarize(checked.into_iter().filter_map(|i| model.item_at(i)));
        // If not a single countable item is selected, treat it the same as "no selection" (the
        // state with only `..` checked comes here). Do not offer a check that switches to an empty
        // table.
        let selected = (!selected.is_empty()).then_some(selected);
        (all, selected)
    }

    /// The targets of the list export (#1366). If the **check set** has even one item other than
    /// `..`, returns those; otherwise returns **all displayed rows**, in display order. The second
    /// value is whether it is the former (taken from the checks).
    ///
    /// It looks at the checks, not the highlight, for the same reason as
    /// [`file_type_summaries`](Self::file_type_summaries) (the highlight is effectively the cursor
    /// row, and exactly one is always set). `..` is dropped either way — its path is the parent
    /// folder itself, so writing it out would mix in a row from outside the current folder. All
    /// rows means the **visible rows** after the filter is applied (what is written out is the same
    /// as the screen).
    pub fn export_targets(&self) -> (Vec<crate::domain::FileItem>, bool) {
        use crate::domain::file_system::FileType;

        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return (Vec::new(), false);
        };
        let mut checked = state.selection.checked_indices();
        checked.sort_unstable();
        let Some(model) = state.model.as_deref() else {
            return (Vec::new(), false);
        };
        let pick = |indices: &mut dyn Iterator<Item = usize>| -> Vec<crate::domain::FileItem> {
            indices
                .filter_map(|i| model.item_at(i))
                .filter(|item| item.file_type != FileType::ParentDir)
                .cloned()
                .collect()
        };
        let from_checked = pick(&mut checked.into_iter());
        if !from_checked.is_empty() {
            return (from_checked, true);
        }
        (pick(&mut (0..model.count())), false)
    }

    /// The common processing that changes the display order (#540 Phase 2). Keeps the scroll offset
    /// and remaps the selection, checks, focus and anchor by **stable ID** so they follow "the same
    /// item" (the same manner as [`apply_diff`](Self::apply_diff)). `mutate` changes the model's
    /// display order. If `mutate` returns `false` (anything other than the flat model = the tree),
    /// it does nothing.
    fn reorder_with_selection<F>(&self, mutate: F)
    where
        F: FnOnce(&mut dyn ItemModel) -> bool,
    {
        reorder_with_selection(self.handle, mutate);
    }

    /// Sets the criterion for group view (#880). `None` clears it. When the criterion changes, the
    /// display order and the item count (collapsing) change, so the selection follows by stable ID
    /// in the same manner as [`reorder_with_selection`]. Does nothing for anything other than the
    /// flat model (the tree).
    pub fn set_group_role(&self, role: Option<SortRole>) {
        self.reorder_with_selection(|model| {
            if model.as_flat_mut().is_none() {
                return false;
            }
            model.set_group_role(role);
            true
        });
        // When the criterion changes, the meaning of the groups themselves changes. A different
        // group comes to the same position, so keyboard focus on a heading (#1292) cannot be
        // protected by range validation — drop it here.
        if let Some(state) = unsafe { state_mut(self.handle) } {
            let _ = group_focus::clear(state);
        }
    }

    /// The current group view criterion (#880). `None` if not grouped.
    pub fn group_role(&self) -> Option<SortRole> {
        let state = unsafe { state_mut(self.handle) }?;
        state.model.as_deref().and_then(|m| m.group_role())
    }

    /// Whether the instant filter contains a metadata condition (#2572). False with no model.
    pub fn filter_reads_metadata(&self) -> bool {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return false;
        };
        state
            .model
            .as_deref()
            .is_some_and(|m| m.filter_reads_metadata())
    }

    /// Whether the displayed rows (other than `..`) include an item whose metadata is unscanned
    /// (#2578). False with no model.
    pub fn mark_awaits_metadata(&self) -> bool {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return false;
        };
        state
            .model
            .as_deref()
            .is_some_and(crate::application::item_model::has_unscanned_visible_row)
    }

    /// Applies a sort specification (primary key + secondary key) **synchronously** and rebuilds
    /// the display order (#540 Phase 2a). Used for small lists and as the synchronous fallback of
    /// the background sort. Does nothing for anything other than the flat model.
    pub fn set_sort(&self, spec: SortSpec) {
        self.reorder_with_selection(|model| {
            if model.as_flat_mut().is_none() {
                return false;
            }
            model.set_sort(spec);
            true
        });
    }

    /// Puts the total size of the contents computed on demand (#39) into the comparison key
    /// (#1426). `sizes` is `(stable ID, byte count)`. **Returns `true` if the display order
    /// changed** (= the current sort was on the size column).
    ///
    /// If rows moved, in the same manner as [`set_sort`](Self::set_sort), the selection, checks,
    /// focus and anchor follow by stable ID and the scroll offset is kept.
    ///
    /// If they did not move (the sort is not on the size column / the measured rows stayed in the
    /// same position), it only writes the values into the key and **performs no cleanup at all** —
    /// `reorder_with_selection` collapses an in-progress inline rename only when rows have moved,
    /// so input is not lost even by going through this route. Does nothing for anything other than
    /// the flat model (the tree).
    pub fn apply_measured_sizes(&self, sizes: &[(usize, u64)]) -> bool {
        let mut reordered = false;
        self.reorder_with_selection(|model| {
            let Some(flat) = model.as_flat_mut() else {
                return false;
            };
            reordered = flat.set_measured_sizes(sizes.iter().copied());
            reordered
        });
        reordered
    }

    /// The stable IDs of rows whose metadata has not been scanned yet (#1385). Empty for anything
    /// other than the flat model.
    pub fn unscanned_metadata_ids(&self) -> Vec<usize> {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return Vec::new();
        };
        state
            .model
            .as_deref()
            .and_then(|m| m.as_flat())
            .map(|flat| flat.unscanned_metadata_ids())
            .unwrap_or_default()
    }

    /// Puts the metadata read by the all-items scan (#1385) into the comparison key. `entries` is
    /// `(stable ID, value)`. **Returns `true` if the order of the rows changed** (= the sort or the
    /// grouping involved the metadata). How the selection, focus and scroll follow when rows moved
    /// is the same as [`apply_measured_sizes`](Self::apply_measured_sizes), and if nothing changed
    /// no cleanup is done at all. When only the headings change (#2570), the layout is synchronized
    /// but an in-progress inline rename is not collapsed and `false` is returned
    /// ([`apply_view_change`]). Does nothing for anything other than the flat model (the tree).
    pub fn apply_item_metadata(
        &self,
        entries: &[(
            usize,
            Option<std::sync::Arc<crate::domain::item_metadata::ItemMetadata>>,
        )],
    ) -> bool {
        let mut change = ViewChange::Unchanged;
        apply_view_change(self.handle, |model| {
            let Some(flat) = model.as_flat_mut() else {
                return ViewChange::Unchanged;
            };
            change = flat.set_item_metadata(entries.iter().cloned());
            change
        });
        change == ViewChange::Rows
    }

    /// Applies a switch of natural-order sorting (#1357) and rebuilds the display order. Used on
    /// the route that reflects a change in the settings dialog immediately in the open list and
    /// tree.
    ///
    /// It affects **both** the flat model and the tree model (unlike `set_sort`, it does not stop
    /// at the tree). The tree in the left pane is ordered by the same rule, and if only one side
    /// switched, the order would look inconsistent between the list and the tree. If the value does
    /// not change, the model side returns `false` and no re-sort occurs.
    ///
    /// The route is split because how the selection is followed differs by model kind. The flat
    /// model can be remapped by stable ID (source index), but **the tree's stable ID is identical
    /// to its display index** (the icon cache key depends on it, #548), so it cannot link before
    /// and after a sort. The tree is set aside and restored by node handle, the same as expand /
    /// collapse.
    pub fn set_natural_sort(&self, natural: bool) {
        if self.is_tree_mode_model() {
            self.set_natural_sort_tree(natural);
            return;
        }
        self.reorder_with_selection(|model| model.set_natural_sort(natural));
    }

    /// Whether the model is the tree.
    fn is_tree_mode_model(&self) -> bool {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .is_some_and(|m| m.as_tree().is_some())
    }

    /// Applies a natural-order switch to the tree model (the same manner as [`set_node_expanded`]).
    fn set_natural_sort_tree(&self, natural: bool) {
        // A sort shifts the display indexes. Collapse an in-progress inline rename (#1050).
        inline_edit::cancel(self.handle);
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let prev_selected = current_selected_node(state);
        let count = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return;
            };
            if !tree.set_natural_sort(natural) {
                return;
            }
            tree.count()
        };
        sync_model_layout(state);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// Takes out a snapshot of the current key and display order for the background sort (#540
    /// Phase 2b route B). `Some` only for the flat model (the tree sorts synchronously).
    pub fn sort_snapshot(&self) -> Option<crate::application::item_model::SortSnapshot> {
        let state = unsafe { state_mut(self.handle) }?;
        state.model.as_deref().and_then(|m| m.sort_snapshot())
    }

    /// Applies the new display order `order` computed by the background sort (#540 Phase 2b route
    /// B). The selection and scroll are kept by stable ID, the same as
    /// [`set_sort`](Self::set_sort).
    pub fn apply_sorted_order(&self, spec: SortSpec, order: Vec<usize>) {
        self.reorder_with_selection(move |model| {
            if model.as_flat_mut().is_none() {
                return false;
            }
            model.apply_sorted_order(spec, order);
            true
        });
    }

    /// Applies the matching word of the instant filter (#642). Hides non-matching rows. Clears it
    /// when `query` is empty / `None`. Does nothing for anything other than the flat model.
    ///
    /// The selection, checks and focus are kept in a **backup in stable ID space**. Unlike
    /// `reorder_with_selection`, the filter "hides" items, so selections with
    /// `visible_index_of=None` appear. If these were dropped every time, they could not be restored
    /// on clearing (the hidden selection would be lost). So while filtering, "the whole selection
    /// as if there were no filter" is kept in `filter_sel_backup` by stable ID and restored to all
    /// items on clearing.
    pub fn set_filter(&self, query: Option<&str>) {
        self.set_filter_impl(query, false);
    }

    /// The same as [`set_filter`](Self::set_filter), but exempts folders from matching and always
    /// shows them (for the held filter of #1347, #2229). This keeps a route to reach and select
    /// folders even when a mask such as `*.jpg` is applied while held. The selection set-aside and
    /// restore are shared with `set_filter`.
    pub fn set_held_filter(&self, query: &str) {
        self.set_filter_impl(Some(query), true);
    }

    /// Sets the tree's narrowing matching word (`None` / empty clears it, #1447).
    ///
    /// The expansion state does not change. The selection is kept if the previously selected node
    /// is still displayed after narrowing, and cleared otherwise. Landing on an ancestor
    /// (`restore_selection_to_node`) is not used — so that narrowing does not move the selection to
    /// an unrelated ancestor. The navigation notification (`ILVN_TREE_SELECTION_CHANGED`) is not
    /// sent either.
    pub fn set_tree_filter(&self, query: Option<&str>) {
        inline_edit::cancel(self.handle);
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        if state.model.as_deref().and_then(|m| m.as_tree()).is_none() {
            return;
        }
        let prev_node = current_selected_node(state);
        let (count, kept) = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return;
            };
            tree.set_filter(query);
            (
                tree.count(),
                prev_node.and_then(|n| tree.visible_index_of(n)),
            )
        };
        sync_model_layout(state);
        state.selection.set_count(count);
        match kept {
            Some(index) => state.selection.select_single(index),
            None => {
                state.selection.clear_selection();
                state.tree.last_selected_node = None;
            }
        }
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// Whether the tree is being narrowed (#1447).
    pub fn tree_filter_active(&self) -> bool {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .is_some_and(|m| m.as_tree().is_some() && m.is_filtered())
    }

    /// The common body of `set_filter` / `set_held_filter` (#2229).
    fn set_filter_impl(&self, query: Option<&str>, keep_dirs: bool) {
        // When narrowing hides rows, the display index being edited points to a different item.
        // Collapse it (#899).
        inline_edit::cancel(self.handle);
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        // Only the flat model is supported (the tree uses
        // [`set_tree_filter`](Self::set_tree_filter),
        // #1447).
        if state.model.as_deref().and_then(|m| m.as_tree()).is_some() || state.model.is_none() {
            return;
        }

        let entering = query.map(|q| !q.trim().is_empty()).unwrap_or(false);

        // Turn the current visible selection into stable IDs, based on the pre-apply model.
        let cur = {
            let model = state.model.as_deref();
            let to_sids = |idxs: Vec<usize>| -> Vec<usize> {
                idxs.into_iter()
                    .filter_map(|i| model.and_then(|m| m.stable_id(i)))
                    .collect()
            };
            FilterSelBackup {
                selected: to_sids(state.selection.selected_indices()),
                checked: to_sids(state.selection.checked_indices()),
                current: state
                    .selection
                    .current()
                    .and_then(|i| model.and_then(|m| m.stable_id(i))),
                anchor: state
                    .selection
                    .anchor()
                    .and_then(|i| model.and_then(|m| m.stable_id(i))),
            }
        };

        // backup = the whole selection as if there were no filter (stable IDs). Take the union of
        // "the part of the previous backup that is currently invisible (the hidden selection)" and
        // "the current visible selection". This satisfies all of (a) keeping the hidden selection,
        // (b) keeping new selections made while filtering, and (c) reflecting the deselection of
        // visible items. On clearing (entering=false) the same merge is done, so items newly
        // selected while filtering are not missed.
        let backup: FilterSelBackup = {
            let prev = state.filter_sel_backup.take().unwrap_or_default();
            let m = state.model.as_deref();
            let merge = |cur_visible: Vec<usize>, prev_all: Vec<usize>| -> Vec<usize> {
                let mut out: Vec<usize> = prev_all
                    .into_iter()
                    .filter(|s| m.and_then(|mm| mm.visible_index_of(*s)).is_none())
                    .collect();
                for s in cur_visible {
                    if !out.contains(&s) {
                        out.push(s);
                    }
                }
                out
            };
            FilterSelBackup {
                selected: merge(cur.selected, prev.selected),
                checked: merge(cur.checked, prev.checked),
                current: cur.current.or(prev.current),
                anchor: cur.anchor.or(prev.anchor),
            }
        };
        // Keep the backup only while the filter continues. Discard it on clearing (the selection
        // has been restored to all items).
        state.filter_sel_backup = entering.then(|| backup.clone());

        // Apply the filter to the model. With keep_dirs (the held filter, #2229), folders are
        // always shown.
        if let Some(flat) = state.model.as_deref_mut().and_then(|m| m.as_flat_mut()) {
            match query {
                Some(q) if keep_dirs => flat.set_filter_keeping_dirs(q),
                _ => flat.set_filter(query),
            }
        }

        // Remap the backup's stable IDs to the new display indexes (invisible ones drop out as
        // None). On clearing, all items become visible, so the selection that was hidden is also
        // restored here.
        let count = state.model.as_deref().map_or(0, |m| m.count());
        let m2 = state.model.as_deref();
        let to_idx = |sids: &[usize]| -> Vec<usize> {
            sids.iter()
                .filter_map(|&s| m2.and_then(|m| m.visible_index_of(s)))
                .collect()
        };
        let selected = to_idx(&backup.selected);
        let checked = to_idx(&backup.checked);
        let current = backup
            .current
            .and_then(|s| m2.and_then(|m| m.visible_index_of(s)));
        let anchor = backup
            .anchor
            .and_then(|s| m2.and_then(|m| m.visible_index_of(s)));

        state
            .selection
            .remap(count, selected, checked, current, anchor);
        sync_model_layout(state);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// Whether the instant filter is active (#642).
    pub fn filter_active(&self) -> bool {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return false;
        };
        state.model.as_deref().is_some_and(|m| m.is_filtered())
    }

    /// The total item count excluding `..`, ignoring the filter (the denominator M of the status
    /// bar's "N / M" display, #642).
    pub fn total_item_count(&self) -> usize {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return 0;
        };
        state.model.as_deref().map_or(0, |m| m.total_count())
    }

    /// Sets the state of the in-view placeholder (#897).
    ///
    /// The controller calls it according to the enumeration lifecycle (start → `Loading`,
    /// completion → `EmptyFolder` / `NoSearchResults` / `None`, failure → `Error`). If there is
    /// even one row, the drawing side stays silent, so only the "state" needs to be conveyed
    /// without worrying about the item count. A filter with 0 matches is derived from the model by
    /// the view side, so it is not handled here.
    ///
    /// Repaints only when the value changes (does not repaint the whole surface on every automatic
    /// refresh).
    pub fn set_placeholder(&self, placeholder: ViewPlaceholder) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        if state.placeholder == placeholder {
            return;
        }
        // The unlock hint of a device listing is drawn once it has waited long enough (#3330): the
        // time is noted here and a one-shot timer repaints when it is due. Any other value stops
        // it. A repeated `LoadingDevice` returned above, so the wait is not restarted by it: the
        // view cannot tell a new listing from the same one, and moving from one device folder to
        // another before the first answered keeps the earlier start. The hint may then show early
        // for the new folder; it is conditional ("if it is locked") and goes with its first batch.
        let device_wait = matches!(placeholder, ViewPlaceholder::LoadingDevice);
        state.placeholder_since = device_wait.then(std::time::Instant::now);
        // SAFETY: the timer of this view's own window, on its UI thread.
        unsafe {
            if device_wait {
                SetTimer(
                    Some(self.handle),
                    DEVICE_HINT_TIMER_ID,
                    placeholder::DEVICE_WAIT_HINT_MS,
                    None,
                );
            } else {
                let _ = KillTimer(Some(self.handle), DEVICE_HINT_TIMER_ID);
            }
        }
        state.placeholder = placeholder;
        self.invalidate();
    }
}

/// The body of [`ItemListView::reorder_with_selection`] (the window handle version).
///
/// It is also called from the `WndProc` side (clicking a group heading, #880), so it is a free
/// function that takes the handle rather than a `&self` method. If the selection set-aside and
/// remap were written in two places, only one of them would diverge, for example in "dropping the
/// selection of items that vanished by collapsing".
pub(super) fn reorder_with_selection<F>(handle: HWND, mutate: F)
where
    F: FnOnce(&mut dyn ItemModel) -> bool,
{
    apply_view_change(handle, |model| {
        if mutate(model) {
            ViewChange::Rows
        } else {
            ViewChange::Unchanged
        }
    });
}

/// The general form of [`reorder_with_selection`]. `mutate` returns how the display changed
/// ([`ViewChange`]).
///
/// For [`ViewChange::Layout`] (the row order is the same and only the headings changed, #2570), the
/// correspondence between visible indexes and rows is preserved, so it **does not collapse an
/// in-progress inline rename**. Adding or removing headings can shift rows vertically, so after
/// synchronizing the layout, the EDIT is made to follow the new row position (PR#2576 review).
///
/// While the instant filter is active (`filter_sel_backup` present), the backup-side selection and
/// checks that were **invisible before the change** are also added to the remap candidates (#2572).
/// A metadata condition makes rows appear only once the scan completes, so unless the marks of the
/// rows that appeared are added, they appear unchecked and are then also dropped from the merge on
/// clearing the filter (the invisible part of the previous backup + the current visible selection)
/// and lost. The part that was visible before the change is not added (so a selection the user
/// removed while filtering is not revived). Those still invisible drop out naturally in `to_idx`.
/// `filter_sel_backup` itself is not rewritten.
pub(super) fn apply_view_change<F>(handle: HWND, mutate: F)
where
    F: FnOnce(&mut dyn ItemModel) -> ViewChange,
{
    // Set aside the selection state before the change by stable ID, then apply (a sort shifts every
    // index, so the set-aside must always come before `mutate`). If `mutate` is `Unchanged`
    // (anything other than the flat model / the order did not change), **it ends here** — no
    // cleanup is done at all.
    let Some((change, mut sel_sids, mut chk_sids, cur_sid, anc_sid, hidden_sel, hidden_chk)) = ({
        let Some(state) = (unsafe { state_mut(handle) }) else {
            return;
        };
        let model_ref = state.model.as_deref();
        let to_sids = |idxs: Vec<usize>, m: Option<&dyn ItemModel>| -> Vec<usize> {
            idxs.into_iter()
                .filter_map(|i| m.and_then(|m| m.stable_id(i)))
                .collect()
        };
        let sel_sids = to_sids(state.selection.selected_indices(), model_ref);
        let chk_sids = to_sids(state.selection.checked_indices(), model_ref);
        let cur_sid = state
            .selection
            .current()
            .and_then(|i| model_ref.and_then(|m| m.stable_id(i)));
        let anc_sid = state
            .selection
            .anchor()
            .and_then(|i| model_ref.and_then(|m| m.stable_id(i)));
        let hidden_of = |sids: Option<&Vec<usize>>| -> Vec<usize> {
            sids.map_or_else(Vec::new, |v| {
                v.iter()
                    .copied()
                    .filter(|&s| model_ref.is_none_or(|m| m.visible_index_of(s).is_none()))
                    .collect()
            })
        };
        let hidden_sel = hidden_of(state.filter_sel_backup.as_ref().map(|b| &b.selected));
        let hidden_chk = hidden_of(state.filter_sel_backup.as_ref().map(|b| &b.checked));
        let change = match state.model.as_deref_mut() {
            Some(model) => mutate(model),
            None => ViewChange::Unchanged,
        };
        (change != ViewChange::Unchanged).then_some((
            change, sel_sids, chk_sids, cur_sid, anc_sid, hidden_sel, hidden_chk,
        ))
    }) else {
        return;
    };

    // A sort shifts every index, so collapse an in-progress inline rename (#899).
    //
    // **Collapse only when rows actually moved** (#1426). Collapsing unconditionally before
    // `mutate` would silently throw away a rename being typed even in calls that changed no order
    // at all — where applying a computed folder size did not change positions, where the
    // natural-order setting had the same value, or where only the headings changed (#2570). Call it
    // after releasing the borrow of `state` (`inline_edit::finish` re-takes it itself). Canceling
    // does not look at the display index, so calling it after the sort gives the same result.
    if change == ViewChange::Rows {
        inline_edit::cancel(handle);
    }

    let Some(state) = (unsafe { state_mut(handle) }) else {
        return;
    };
    // Remap the set-aside stable IDs to the new display indexes. Items that vanished from the
    // visible indexes by collapsing a group get `None` from `visible_index_of` and drop out of the
    // selection naturally (#880).
    for (dst, extra) in [(&mut sel_sids, hidden_sel), (&mut chk_sids, hidden_chk)] {
        for s in extra {
            if !dst.contains(&s) {
                dst.push(s);
            }
        }
    }
    let count = state.model.as_deref().map_or(0, |m| m.count());
    let m2 = state.model.as_deref();
    let to_idx = |sids: &[usize]| -> Vec<usize> {
        sids.iter()
            .filter_map(|&s| m2.and_then(|m| m.visible_index_of(s)))
            .collect()
    };
    let selected = to_idx(&sel_sids);
    let checked = to_idx(&chk_sids);
    let current = cur_sid.and_then(|s| m2.and_then(|m| m.visible_index_of(s)));
    let anchor = anc_sid.and_then(|s| m2.and_then(|m| m.visible_index_of(s)));

    state
        .selection
        .remap(count, selected, checked, current, anchor);

    // Synchronize the item count and the group row layout, and update the scroll bar and drawing
    // while keeping the offset.
    sync_model_layout(state);
    update_scrollbar(handle, state);
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(handle), None, false);
    }
    if change == ViewChange::Layout {
        // Adding or removing headings can move the vertical position of the row being edited. The
        // borrow of `state` has ended by here.
        inline_edit::reposition(handle);
    }
}

/// Toggles collapse/expand with a click on a group heading row (#880). If it is not a heading row,
/// returns `false` and the caller proceeds to the normal row click handling.
///
/// Collapsing changes the visible index space itself, so selection following is shared with
/// [`reorder_with_selection`].
pub(super) fn toggle_group_header_at(handle: HWND, x: i32, y: i32) -> bool {
    let Some(g) =
        (unsafe { state_mut(handle) }).and_then(|state| state.layouter.hit_test_group_header(x, y))
    else {
        return false;
    };
    reorder_with_selection(handle, |model| model.toggle_group_collapsed(g));
    true
}
