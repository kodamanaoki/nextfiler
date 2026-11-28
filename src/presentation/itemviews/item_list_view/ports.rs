//! The production implementation of the presentation-layer ports that the application layer
//! depends on ([`ListViewOperation`] / [`TreeViewOperation`]). Both are adapter layers that
//! delegate to the view's inherent methods, converting i32↔usize at the boundary.
//!
//! Policy for reducing the delegation wall (the result of the #888 study): turning pure
//! forwarding into a macro is not adopted because it would hurt readability. There are also many
//! legitimate adapters that carry the i32↔usize conversion or a semantic mapping (`is_selected` =
//! the check decision, and so on), so they cannot simply be eliminated. So we only separate the
//! "port adapter" concern from the body (the inherent API) into its own file, to keep the body
//! easy to survey.

use super::*;

/// The production implementation of the presentation-layer port [`ListViewOperation`] that the
/// application layer depends on.
///
/// It converts between the existing i32 index vocabulary and the view's `usize` at the boundary.
/// The semantics have two systems: `is_selected` maps to the **check decision** (the
/// file-operation target set), and `set_selected_item` and the like map to the **highlighted
/// selection / focus**.
impl crate::presentation::components::specs::ListViewOperation for ItemListView {
    fn get_handle(&self) -> HWND {
        self.get_handle()
    }
    fn set_focus(&self) {
        self.set_focus();
    }
    fn invalidate(&self) {
        self.invalidate();
    }
    fn set_visible(&self, visible: bool) {
        self.set_visible(visible);
    }
    fn set_columns(&self, _theme: &Theme) {
        // The view builds the column definitions and labels from the current DPI and locale, so the
        // theme is not used.
        self.set_columns();
    }
    fn update_column_headers(&self, _theme: &Theme) {
        self.update_column_headers();
    }
    fn apply_accessible_name(&self) {
        self.apply_accessible_name();
    }
    fn set_model(&self, model: Box<dyn ItemModel>) {
        self.set_model(model);
    }
    fn append_streaming_batch(&self, items: Vec<FileItem>) {
        self.append_streaming_batch(items);
    }
    fn apply_resolved_icon(&self, source_id: usize, icon: IconRef) {
        self.apply_resolved_icon(source_id, icon);
    }
    fn apply_resolved_thumbnail(
        &self,
        source_id: usize,
        thumb: Box<dyn crate::application::roles_updater::ThumbBitmap>,
    ) -> Vec<usize> {
        self.apply_resolved_thumbnail(source_id, thumb)
    }
    fn apply_resolved_cell_text(
        &self,
        source_id: usize,
        column: crate::presentation::itemviews::columns::ColumnId,
        text: String,
    ) {
        self.apply_resolved_cell_text(source_id, column, text);
    }
    fn apply_cached_cell_text(
        &self,
        source_id: usize,
        column: crate::presentation::itemviews::columns::ColumnId,
        text: String,
    ) {
        self.apply_cached_cell_text(source_id, column, text);
    }
    fn custom_icon_from_svg(&self, res_id: u16, tint: Option<u32>) -> i32 {
        self.custom_icon_from_svg(res_id, tint)
    }
    fn apply_diff(&self, diff: ListDiff) -> Option<ListDiffApplied> {
        self.apply_diff(diff)
    }
    fn paths_under_any(
        &self,
        prefixes: &std::collections::HashSet<std::path::PathBuf>,
    ) -> Vec<std::path::PathBuf> {
        self.paths_under_any(prefixes)
    }
    fn viewport_range(&self) -> ViewportRange {
        self.viewport_range()
    }
    fn view_mode(&self) -> Option<ViewMode> {
        self.view_mode()
    }
    fn set_view_mode(&self, mode: ViewMode) {
        self.set_view_mode(mode)
    }
    fn icon_size(&self) -> Option<super::IconSize> {
        self.icon_size()
    }
    fn set_icon_size(&self, size: super::IconSize) -> Vec<usize> {
        self.set_icon_size(size)
    }
    fn take_pending_icon_size(&self) -> Option<(ViewMode, super::IconSize)> {
        self.take_pending_icon_size()
    }
    fn group_role(&self) -> Option<crate::application::item_model::SortRole> {
        self.group_role()
    }
    fn filter_reads_metadata(&self) -> bool {
        self.filter_reads_metadata()
    }
    fn mark_awaits_metadata(&self) -> bool {
        self.mark_awaits_metadata()
    }
    fn set_group_role(&self, role: Option<crate::application::item_model::SortRole>) {
        self.set_group_role(role)
    }
    fn dpi(&self) -> Option<u32> {
        self.dpi()
    }
    fn set_visible_columns(&self, visible: Option<Vec<ColumnId>>) {
        self.set_visible_columns(visible)
    }
    fn visible_columns(&self) -> Vec<ColumnId> {
        self.visible_columns()
    }
    fn point_in_header(&self, screen_x: i32, screen_y: i32) -> bool {
        self.point_in_header(screen_x, screen_y)
    }
    fn index_at_point(&self, screen_x: i32, screen_y: i32) -> Option<usize> {
        self.index_at_point(screen_x, screen_y)
    }
    fn get_selected_item_index(&self) -> Option<i32> {
        self.selected_index().map(|i| i as i32)
    }
    fn get_selected_item_indices(&self) -> Vec<i32> {
        self.selected_indices()
            .into_iter()
            .map(|i| i as i32)
            .collect()
    }
    fn get_focused_item_index(&self) -> Option<i32> {
        self.focused_index().map(|i| i as i32)
    }
    fn selection_summary(&self) -> crate::presentation::utils::SelectionSummary {
        self.selection_summary()
    }
    fn mark_epoch(&self) -> u64 {
        unsafe { state_mut(self.handle) }.map_or(0, |state| state.selection.check_epoch())
    }
    fn file_type_summaries(
        &self,
    ) -> (
        crate::application::file_type_summary::FileTypeSummary,
        Option<crate::application::file_type_summary::FileTypeSummary>,
    ) {
        self.file_type_summaries()
    }
    fn export_targets(&self) -> (Vec<crate::domain::FileItem>, bool) {
        self.export_targets()
    }
    fn ensure_visible(&self, index: i32) {
        if index >= 0 {
            self.ensure_visible(index as usize);
        }
    }
    fn set_selected_item(&self, index: i32) {
        if index >= 0 {
            self.set_selected(index as usize);
        }
    }
    fn get_item_count(&self) -> i32 {
        self.item_count() as i32
    }
    fn is_selected(&self, index: i32) -> bool {
        // As with the native LV, `is_selected` expresses the check state.
        index >= 0 && self.is_checked(index as usize)
    }
    fn toggle_selection(&self, index: i32) {
        if index >= 0 {
            self.toggle_selection(index as usize);
        }
    }
    fn toggle_focused_group(&self) -> bool {
        self.toggle_focused_group()
    }
    fn select_all(&self, select: bool) {
        self.select_all(select);
    }
    fn remove_selection_and_focus(&self, index: i32) {
        if index >= 0 {
            self.remove_selection_and_focus(index as usize);
        }
    }
    fn has_any_checked(&self) -> bool {
        self.has_any_checked()
    }
    fn single_checked_index(&self) -> Option<usize> {
        self.single_checked_index()
    }
    fn checked_paths(&self) -> Vec<std::path::PathBuf> {
        self.checked_paths()
    }
    fn set_checks_by_path(&self, paths: &std::collections::HashSet<std::path::PathBuf>) {
        self.set_checks_by_path(paths);
    }
    fn checked_names(&self) -> Vec<String> {
        self.checked_names()
    }
    fn mark_by_names(
        &self,
        keys: &std::collections::HashSet<String>,
        case: crate::domain::file_system::NameEquivalence,
    ) -> usize {
        self.mark_by_names(keys, case)
    }
    fn mark_indices(&self, indices: &[usize]) -> usize {
        self.mark_indices(indices)
    }
    fn scroll_offset(&self) -> i32 {
        self.scroll_offset()
    }
    fn set_scroll_offset(&self, offset: i32) {
        self.set_scroll_offset(offset);
    }
    fn clear_all_selection_and_focus(&self) {
        self.clear_selection_and_focus();
    }
    fn apply_theme(&self, theme: &Theme, _font: HFONT) {
        // The view creates and destroys the font from the theme by itself, so the argument is not
        // used.
        self.apply_theme(theme);
    }
    fn set_inactive_dim(&self, alpha: u8) {
        self.set_inactive_dim(alpha);
    }
    fn set_search_highlight(
        &self,
        matcher: Option<
            std::sync::Arc<crate::application::incremental_matcher::IncrementalMatcher>,
        >,
        marked_only: bool,
    ) {
        self.set_search_highlight(matcher, marked_only);
    }
    fn folder_index_at(&self, x: i32, y: i32) -> Option<usize> {
        self.folder_index_at(x, y)
    }
    fn take_pending_drop(&self) -> Option<PendingDrop> {
        self.take_pending_drop()
    }
    fn take_pending_sort(&self) -> Option<SortSpec> {
        self.take_pending_sort()
    }
    fn current_sort(&self) -> SortSpec {
        self.current_sort()
    }
    fn note_requested_sort(&self, spec: SortSpec) {
        self.note_requested_sort(spec);
    }
    fn forget_requested_sort(&self) {
        self.forget_requested_sort();
    }
    #[cfg(test)]
    fn model_sort(&self) -> Option<SortSpec> {
        self.model_sort()
    }
    fn begin_inline_rename(&self, index: usize, initial: Option<&str>) -> bool {
        self.begin_inline_rename(index, initial)
    }
    fn take_pending_rename(&self) -> Option<(usize, String)> {
        self.take_pending_rename()
    }
    fn take_pending_advance(&self) -> Option<usize> {
        self.take_pending_advance()
    }
    fn take_pending_spring(&self) -> Option<usize> {
        self.take_pending_spring()
    }
    fn take_pending_middle_click(&self) -> Option<usize> {
        self.take_pending_middle_click()
    }
    fn take_pending_tip_thumbnail(&self) -> Option<(usize, usize)> {
        self.take_pending_tip_thumbnail()
    }
    fn apply_tip_thumbnail(
        &self,
        source_id: usize,
        thumb: Option<Box<dyn crate::application::roles_updater::ThumbBitmap>>,
    ) {
        self.apply_tip_thumbnail(source_id, thumb);
    }
    fn apply_saved_column_widths(&self, widths: &std::collections::BTreeMap<String, i32>) {
        self.apply_saved_column_widths(widths);
    }
    fn take_pending_column_widths(&self) -> Option<std::collections::BTreeMap<String, i32>> {
        self.take_pending_column_widths()
    }
    fn autofit_columns(
        &self,
        column: Option<crate::presentation::itemviews::columns::ColumnId>,
    ) -> bool {
        match column {
            Some(id) => self.autofit_column(id),
            None => self.autofit_all_columns(),
        }
    }
    fn request_auto_fit(&self) {
        self.request_auto_fit();
    }
    fn refresh_column_layout(&self) {
        self.refresh_column_layout();
    }
    fn column_at_point(
        &self,
        screen_x: i32,
        screen_y: i32,
    ) -> Option<crate::presentation::itemviews::columns::ColumnId> {
        self.column_at_point(screen_x, screen_y)
    }
    fn set_sort(&self, spec: SortSpec) {
        self.set_sort(spec);
    }
    fn set_natural_sort(&self, natural: bool) {
        self.set_natural_sort(natural);
    }
    fn apply_measured_sizes(&self, sizes: &[(usize, u64)]) -> bool {
        self.apply_measured_sizes(sizes)
    }
    fn unscanned_metadata_ids(&self) -> Vec<usize> {
        self.unscanned_metadata_ids()
    }
    fn apply_item_metadata(
        &self,
        entries: &[(
            usize,
            Option<std::sync::Arc<crate::domain::item_metadata::ItemMetadata>>,
        )],
    ) -> bool {
        self.apply_item_metadata(entries)
    }
    fn discard_cached_sizes(&self, source_ids: &[usize]) -> bool {
        self.discard_cached_sizes(source_ids)
    }
    fn sort_snapshot(&self) -> Option<crate::application::item_model::SortSnapshot> {
        self.sort_snapshot()
    }
    fn apply_sorted_order(&self, spec: SortSpec, order: Vec<usize>) {
        self.apply_sorted_order(spec, order);
    }
    fn stable_id(&self, index: usize) -> Option<usize> {
        self.stable_id(index)
    }
    fn item_at(&self, index: usize) -> Option<FileItem> {
        self.item_at(index)
    }
    fn metadata_at(&self, index: usize) -> Option<crate::application::item_model::MetadataKey> {
        self.metadata_at(index)
    }
    fn for_each_item(&self, f: &mut dyn FnMut(usize, usize, &FileItem)) {
        self.for_each_item(f);
    }
    fn for_each_unfiltered_item(&self, f: &mut dyn FnMut(&FileItem)) {
        self.for_each_unfiltered_item(f);
    }
    fn for_each_unfiltered_item_with_id(&self, f: &mut dyn FnMut(usize, &FileItem)) {
        self.for_each_unfiltered_item_with_id(f);
    }
    fn set_filter(&self, query: Option<&str>) {
        self.set_filter(query);
    }
    fn set_held_filter(&self, query: &str) {
        self.set_held_filter(query);
    }
    fn set_placeholder(&self, placeholder: ViewPlaceholder) {
        self.set_placeholder(placeholder);
    }
    fn mark_by_pattern(&self, spec: &MarkPatternSpec) {
        self.mark_by_pattern(spec);
    }
    fn toggle_mark_by_pattern(&self, spec: &MarkPatternSpec) {
        self.toggle_mark_by_pattern(spec);
    }
    fn invert_checks(&self) {
        self.invert_checks();
    }
    fn mark_to_end(&self) {
        self.mark_to_end();
    }
    fn mark_to_start(&self) {
        self.mark_to_start();
    }
    fn mark_range_from_anchor(&self) -> bool {
        self.mark_range_from_anchor()
    }
    fn mark_similar(
        &self,
        kind: crate::presentation::itemviews::controller::SimilarKind,
        case: crate::domain::file_system::NameEquivalence,
    ) -> Option<usize> {
        self.mark_similar(kind, case)
    }
    fn mark_by_compare(&self, other: &FolderIndex, criteria: CompareCriteria) {
        self.mark_by_compare(other, criteria);
    }
    fn filter_active(&self) -> bool {
        self.filter_active()
    }
    fn total_item_count(&self) -> usize {
        self.total_item_count()
    }
    fn navigate_to_edge(&self, to_end: bool, extend: bool) {
        self.post_nav_edge(to_end, extend);
    }
}

/// The production implementation of the presentation-layer port [`TreeViewOperation`] that the
/// application layer depends on (tree mode).
///
/// In place of the HTREEITEM vocabulary of the native TreeView, it drives the tree with stable
/// node handles (the arena index of `TreeItemModel`). Each method delegates to the inherent method
/// of the same name.
impl crate::presentation::components::specs::TreeViewOperation for ItemListView {
    fn get_handle(&self) -> HWND {
        self.get_handle()
    }
    fn set_natural_sort(&self, natural: bool) {
        self.set_natural_sort(natural);
    }
    fn apply_accessible_name(&self) {
        self.apply_accessible_name();
    }
    fn set_focus(&self) {
        self.set_focus();
    }
    fn invalidate(&self) {
        self.invalidate();
    }
    fn set_visible(&self, visible: bool) {
        self.set_visible(visible);
    }
    fn set_model(&self, model: Box<dyn ItemModel>) {
        self.set_model(model);
    }
    fn root_nodes(&self) -> Vec<usize> {
        self.root_nodes()
    }
    fn set_children(&self, node: usize, children: Vec<FileItem>) -> Vec<usize> {
        self.set_children(node, children)
    }
    fn set_children_ordered(&self, node: usize, children: Vec<FileItem>) -> Vec<usize> {
        self.set_children_ordered(node, children)
    }
    fn append_child(&self, parent: usize, item: FileItem) -> Option<usize> {
        self.append_child(parent, item)
    }
    fn remove_child(&self, parent: usize, child: usize) -> bool {
        self.remove_child(parent, child)
    }
    fn insert_root(&self, slot: usize, item: FileItem) -> Option<usize> {
        self.insert_root(slot, item)
    }
    fn remove_root(&self, node: usize) -> bool {
        self.remove_root(node)
    }
    fn move_child(&self, parent: usize, child: usize, slot: usize) -> bool {
        self.move_child(parent, child, slot)
    }
    fn update_child(&self, parent: usize, child: usize, item: FileItem) {
        self.update_child(parent, child, item);
    }
    fn node_children(&self, node: usize) -> Vec<usize> {
        self.node_children(node)
    }
    fn node_text(&self, node: usize) -> Option<String> {
        self.node_text(node)
    }
    fn set_node_text(&self, node: usize, text: String) {
        self.set_node_text(node, text);
    }
    fn node_parent(&self, node: usize) -> Option<usize> {
        self.node_parent(node)
    }
    fn is_node_loaded(&self, node: usize) -> bool {
        self.is_node_loaded(node)
    }
    fn is_node_expanded(&self, node: usize) -> bool {
        self.is_node_expanded(node)
    }
    fn is_node_visible(&self, node: usize) -> bool {
        self.is_node_visible(node)
    }
    fn set_tree_filter(&self, query: Option<&str>) {
        self.set_tree_filter(query);
    }
    fn tree_filter_active(&self) -> bool {
        self.tree_filter_active()
    }
    fn reset_node_children(&self, node: usize) {
        self.reset_node_children(node);
    }
    fn expand_node(&self, node: usize) {
        self.expand_node(node);
    }
    fn collapse_node(&self, node: usize) {
        self.collapse_node(node);
    }
    fn collapse_all_nodes(&self) {
        self.collapse_all_nodes();
    }
    fn select_node(&self, node: usize) {
        self.select_node(node);
    }
    fn selected_node(&self) -> Option<usize> {
        self.selected_node()
    }
    fn menu_target_node(&self) -> Option<usize> {
        self.menu_target_node()
    }
    fn apply_resolved_icon_for_node(&self, node: usize, icon: IconRef) {
        self.apply_resolved_icon_for_node(node, icon);
    }
    fn add_custom_icon(&self, icon: HICON) -> i32 {
        self.add_custom_icon(icon)
    }
    fn custom_icon_from_svg(&self, res_id: u16, tint: Option<u32>) -> i32 {
        self.custom_icon_from_svg(res_id, tint)
    }
    fn take_pending_expand(&self) -> Option<usize> {
        self.take_pending_expand()
    }
    fn take_pending_middle_click_node(&self) -> Option<usize> {
        self.take_pending_middle_click_node()
    }
    fn take_pending_modifier_click_node(&self) -> Option<(usize, ModifierClickAction)> {
        self.take_pending_modifier_click_node()
    }
    fn begin_inline_rename_node(&self, node: usize) -> bool {
        self.begin_inline_rename_node(node)
    }
    fn take_pending_rename_node(&self) -> Option<(usize, String)> {
        self.take_pending_rename_node()
    }
    fn visible_nodes(&self) -> Vec<usize> {
        self.visible_nodes()
    }
    fn viewport_range(&self) -> ViewportRange {
        self.viewport_range()
    }
    fn apply_theme(&self, theme: &Theme, _font: HFONT) {
        self.apply_theme(theme);
    }
    fn node_at(&self, x: i32, y: i32) -> Option<usize> {
        self.node_at(x, y)
    }
    fn node_half_at(&self, x: i32, y: i32) -> Option<(usize, usize, bool)> {
        self.node_half_at(x, y)
    }
    fn node_at_point(&self, screen_x: i32, screen_y: i32) -> Option<usize> {
        self.node_at_point(screen_x, screen_y)
    }
    fn take_pending_drop(&self) -> Option<PendingDrop> {
        self.take_pending_drop()
    }
    fn navigate_to_edge(&self, to_end: bool, extend: bool) {
        self.post_nav_edge(to_end, extend);
    }
}
