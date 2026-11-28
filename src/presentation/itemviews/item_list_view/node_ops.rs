//! The public tree node API of `ItemListView`, plus applying asynchronously resolved icons /
//! thumbnails and applying list diffs.
//!
//! Originally the section "public node handle API for tree mode" (for the real-app wiring of #480
//! Phase G-3). The driving side (tree_controller) operates the tree with stable node handles (arena
//! indices) instead of HTREEITEM. All of them degrade to empty / no-op for anything other than a
//! tree model (List). The state accessors (`state_mut`, etc.), free functions and constants depend
//! on the main body ([`super`]) via `use super::*`.

use super::*;

/// If the item with stable ID `source_id` is visible, repaints only that one item partially
/// (O(viewport)).
///
/// Call it **right after** putting an asynchronously resolved value (icon, thumbnail, cell text)
/// into the view. If it is not visible, nothing is done — the value stays in the side table and is
/// drawn when scrolling makes it visible (the exposed band calls `WM_PAINT`, #1661).
///
/// The 3 routes that each wrote the same scan are gathered in one place. Left scattered, adding a
/// route that puts in a value would forget to write only the repaint, and **a stale picture would
/// remain until something next invalidates the whole surface** — indeed `apply_resolved_thumbnail`
/// was in that state, hidden by the full repaint at every notch (#1661).
fn invalidate_resolved(hwnd: HWND, state: &ViewState, source_id: usize) {
    let (start, end) = state.layouter.visible_range();
    let model = state.model.as_deref();
    for i in start..end {
        if model.and_then(|m| m.stable_id(i)) == Some(source_id) {
            invalidate_item(hwnd, state, i);
            break;
        }
    }
}

/// The body of `Insert` ([`ItemListView::apply_diff`]). If the same name already exists, it avoids
/// a duplicate insertion and treats it as a content update (rescue from a duplicate / race of
/// ADDED); otherwise it inserts. The return value is `(result, override discarded, content-derived
/// resolved values discarded)`. A `Rename` without an old name (a rename from a name that had been
/// dropped by the enumeration filter) also goes through the same route.
fn insert_or_update(
    flat: &mut crate::application::item_model::FileItemModel,
    item: FileItem,
) -> Option<(ListDiffApplied, bool, bool)> {
    let name = item.name.clone();
    if let Some(source_id) = flat.source_id_of(&name) {
        let old_disp = flat.visible_index_of(source_id);
        flat.update_item(&name, item)?;
        let new_disp = flat.visible_index_of(source_id);
        // Treated as a content update: keep the icon, invalidate the thumbnail.
        Some((
            ListDiffApplied {
                old_pos: old_disp,
                new_pos: new_disp,
                source_id,
            },
            false,
            true,
        ))
    } else {
        let pos = flat.insert_item(item);
        // `pos` is the position in `order`. With a filter enabled it disagrees with the display
        // index, so get the stable ID by looking at order directly rather than through the
        // display-order-dependent stable_id (#642).
        let source_id = flat.source_id_at_order(pos)?;
        let new_disp = flat.visible_index_of(source_id);
        // Newly added: no old icon or old thumbnail exists, so no invalidation is needed.
        Some((
            ListDiffApplied {
                old_pos: None,
                new_pos: new_disp,
                source_id,
            },
            false,
            false,
        ))
    }
}

/// The body of `UpsertPath` ([`ItemListView::apply_diff`]). The path version of `insert_or_update`
/// (#2250). If a row with the same `path` already exists, it is treated as a content update;
/// otherwise it is inserted.
fn insert_or_update_by_path(
    flat: &mut crate::application::item_model::FileItemModel,
    item: FileItem,
) -> Option<(ListDiffApplied, bool, bool)> {
    let path = item.path.clone();
    if let Some(source_id) = flat.source_id_of_path(&path) {
        let old_disp = flat.visible_index_of(source_id);
        flat.update_item_by_path(&path, item)?;
        let new_disp = flat.visible_index_of(source_id);
        Some((
            ListDiffApplied {
                old_pos: old_disp,
                new_pos: new_disp,
                source_id,
            },
            false,
            true,
        ))
    } else {
        let pos = flat.insert_item(item);
        let source_id = flat.source_id_at_order(pos)?;
        let new_disp = flat.visible_index_of(source_id);
        Some((
            ListDiffApplied {
                old_pos: None,
                new_pos: new_disp,
                source_id,
            },
            false,
            false,
        ))
    }
}

impl ItemListView {
    /// The sequence of root node handles (display order). Called right after `set_model` to
    /// register root→VirtualPath.
    pub fn root_nodes(&self) -> Vec<usize> {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .and_then(|m| m.as_tree())
            .map(|t| t.root_nodes())
            .unwrap_or_default()
    }

    /// The sequence of handles of the direct children of node `node` (display order).
    pub fn node_children(&self, node: usize) -> Vec<usize> {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .and_then(|m| m.as_tree())
            .map(|t| t.node_children(node))
            .unwrap_or_default()
    }

    /// The display text of node `node` (it also holds display names that diverge from the path,
    /// such as `gdrive://{id}`).
    pub fn node_text(&self, node: usize) -> Option<String> {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .and_then(|m| m.as_tree())
            .and_then(|t| t.node_text(node))
    }

    /// Replaces the display text of node `node` (for re-applying on a locale switch, #1675).
    ///
    /// The tree's strings are held by the model, not by an HWND, and are read at every paint. So it
    /// is enough to rewrite the model and repaint **only that row**; the nodes are not recreated,
    /// so the expansion state, selection and scroll position do not move at all (the same shape as
    /// `apply_resolved_icon_for_node`).
    ///
    /// No sorting happens (a constraint of [`TreeItemModel::set_node_text`]).
    ///
    /// [`TreeItemModel::set_node_text`]: crate::application::tree_item_model::TreeItemModel::set_node_text
    pub fn set_node_text(&self, node: usize, text: String) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let visible_index = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return;
            };
            if !tree.set_node_text(node, text) {
                return;
            }
            tree.visible_index_of(node)
        };
        // Partially repaint only a visible row. If not visible, the new name is held in the model
        // and drawn when it becomes visible.
        if let Some(index) = visible_index {
            invalidate_item(self.handle, state, index);
        }
    }

    /// The parent handle of node `node` (`None` for a root). The driving side uses it to judge a
    /// property decided by the section it belongs to (directly under `pinned://` cannot be renamed,
    /// #1050).
    pub fn node_parent(&self, node: usize) -> Option<usize> {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .and_then(|m| m.as_tree())
            .and_then(|t| t.node_parent(node))
    }

    /// Whether node `node` has had its children fetched. Used to decide that lazy loading is needed
    /// when expanding a container that is not loaded (a replacement for the native TreeView's
    /// "has dummy child" check).
    pub fn is_node_loaded(&self, node: usize) -> bool {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .and_then(|m| m.as_tree())
            .is_some_and(|t| t.is_node_loaded(node))
    }

    /// Whether node `node` is currently expanded (used to collect the targets of tree watching
    /// #537).
    pub fn is_node_expanded(&self, node: usize) -> bool {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .and_then(|m| m.as_tree())
            .is_some_and(|t| t.is_node_expanded(node))
    }

    /// Whether node `node` is structurally visible (all ancestors are expanded. Separate from being
    /// visible in the viewport, #537). Unrelated to the instant filter (#1447) — used by watch
    /// target collection and by the persistence of the expansion state.
    pub fn is_node_visible(&self, node: usize) -> bool {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .and_then(|m| m.as_tree())
            .is_some_and(|t| t.is_structurally_visible(node))
    }

    /// The node handle currently selected (focused) by the user. The equivalent of the native
    /// TreeView's `get_selected_item`.
    ///
    /// While a right-click menu borrows the highlight (#3044) this is the **committed** selection,
    /// not the right-clicked node: everything that notes the selection to put it back later (the
    /// watch diff, the async expansion, the "keep the current selection" rule of the path lookup)
    /// must see the place the pane is on. The menu's own target is [`Self::menu_target_node`].
    pub fn selected_node(&self) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        if let Some(borrowed) = state.tree.context_select {
            return borrowed.prev_node;
        }
        let index = state.selection.current()?;
        state
            .model
            .as_deref()
            .and_then(|m| m.as_tree())?
            .node_at_visible(index)
    }

    /// The node the selection-based items of the tree's menu act on (#3044): the right-clicked
    /// node while a mouse menu is open, otherwise the selected node (the keyboard menu and the
    /// palette).
    pub fn menu_target_node(&self) -> Option<usize> {
        let borrowed = unsafe { state_mut(self.handle) }
            .and_then(|s| s.tree.context_select)
            .map(|c| c.pressed);
        borrowed.or_else(|| self.selected_node())
    }

    /// Applies the resolved real icon of node `node` (called from the parent when role resolution
    /// completes). It is held **in the model** by the stable node handle, not by the display-order
    /// index, so it can be applied to the correct node even if rows move on expand / collapse. If
    /// visible, repaints partially.
    ///
    /// **The view-side index-keyed override (`icon_overrides`) is not used**, because in the tree
    /// the display-order index moves on expand / collapse and an index key would be wrongly applied
    /// to a different node. At paint time `data()` folds in the model's node-keyed override and
    /// returns it.
    pub fn apply_resolved_icon_for_node(&self, node: usize, icon: IconRef) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let visible_index = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return;
            };
            tree.set_node_icon(node, icon);
            tree.visible_index_of(node)
        };
        // Partially repaint only a visible row. If not visible, the icon is held in the model and
        // drawn when it becomes visible.
        if let Some(index) = visible_index {
            invalidate_item(self.handle, state, index);
        }
    }

    /// Expands node `node` (programmatic expansion. Called from `sync_tree_with_current_path` and
    /// the like). Fetching children (populate) is done separately by the driving side, so only the
    /// visible state is updated here.
    pub fn expand_node(&self, node: usize) {
        self.set_node_expanded(node, true);
    }

    /// Collapses node `node`.
    pub fn collapse_node(&self, node: usize) {
        self.set_node_expanded(node, false);
    }

    /// Collapses all nodes (#1752. The "Collapse All" of the tree's margin menu).
    ///
    /// The cleanup is the same as [`Self::collapse_node`] — the only difference is that it walks
    /// the model just once, so if there are 0 nodes to collapse, neither a re-layout nor a repaint
    /// happens.
    ///
    /// The landing of the selection is left to `restore_selection_to_node` — the handling of a node
    /// that becomes invisible as a result of collapsing is the same as when collapsing one by one,
    /// and there is no rule specific to this (it falls to the nearest visible ancestor).
    pub fn collapse_all_nodes(&self) {
        inline_edit::cancel(self.handle);
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let prev_selected = current_selected_node(state);
        let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
            return;
        };
        if !tree.collapse_all() {
            return;
        }
        let count = tree.count();
        sync_model_layout(state);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    fn set_node_expanded(&self, node: usize, expanded: bool) {
        // Expand / collapse shifts the display index. An inline rename in progress is dismissed
        // (#1050).
        inline_edit::cancel(self.handle);
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        // Keep the selection on the same node even if expand / collapse shifts the display index
        // of the children.
        let prev_selected = current_selected_node(state);
        let count = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return;
            };
            tree.set_node_expanded(node, expanded);
            tree.count()
        };
        sync_model_layout(state);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// Selects and focuses node `node` alone, and scrolls it into view (programmatic selection).
    /// `ILVN_TREE_SELECTION_CHANGED` is **not emitted** (to prevent a navigation loop). It updates
    /// `last_selected_node` so that a user operation right after, on the same node, does not
    /// notify twice.
    ///
    /// If the target is not displayed, nothing is done. However, while filtering (#1447), the
    /// selection and `last_selected_node` are cleared (the current location being hidden by the
    /// filter happens normally).
    pub fn select_node(&self, node: usize) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let tree = state.model.as_deref().and_then(|m| m.as_tree());
        let filtered = tree.is_some_and(|t| t.filter_query().is_some());
        let index = tree.and_then(|t| t.visible_index_of(node));
        // While a right-click menu borrows the highlight (#3044), a programmatic selection is the
        // committed one: it is recorded for the menu to put back when it closes, and the highlight
        // stays on the node the menu is for. Selecting the highlight here instead would either
        // retarget the open menu's items or — when the caller re-selects what `selected_node`
        // answered — be undone by the restore.
        if let Some(borrowed) = state.tree.context_select.as_mut() {
            match index {
                Some(_) => {
                    borrowed.prev_node = Some(node);
                    borrowed.prev_last = Some(node);
                    // The scroll this call would do is owed until the menu closes.
                    borrowed.reveal = true;
                }
                None if filtered => {
                    borrowed.prev_node = None;
                    borrowed.prev_last = None;
                    borrowed.reveal = false;
                }
                None => {}
            }
            return;
        }
        let Some(index) = index else {
            // If the target is out of view because of filtering (#1447), do not leave the previous
            // selection. Leaving it would make the highlight disagree with the current location,
            // and clicking that row would not navigate because it equals `last_selected_node`.
            if filtered {
                state.selection.clear_selection();
                state.tree.last_selected_node = None;
                self.invalidate();
            }
            return;
        };
        state.selection.select_single(index);
        state.tree.last_selected_node = Some(node);
        let offset = state.layouter.offset_to_reveal(index);
        if offset != state.layouter.scroll_offset() {
            state.layouter.set_scroll_offset(offset);
            sync_scroll_pos(self.handle, state);
        } else {
            self.invalidate();
        }
    }

    /// Adds one child `item` to the expanded node `parent` and returns its handle (existing
    /// children are kept). The equivalent of the native TreeView's single `insert_item` (for
    /// dynamically adding SharePoint sites / libraries).
    pub fn append_child(&self, parent: usize, item: FileItem) -> Option<usize> {
        // Insertion shifts the display index. An inline rename in progress is dismissed (#1050).
        inline_edit::cancel(self.handle);
        let state = (unsafe { state_mut(self.handle) })?;
        let prev_selected = current_selected_node(state);
        let (handle, count) = {
            let tree = state.model.as_deref_mut().and_then(|m| m.as_tree_mut())?;
            let handle = tree.append_child(parent, item)?;
            (handle, tree.count())
        };
        sync_model_layout(state);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
        Some(handle)
    }

    /// Returns node `node` to "not expanded, not loaded, no children" (for refreshing a cloud
    /// root). A replacement for the native TreeView's `delete_children` plus re-inserting the
    /// dummy.
    pub fn reset_node_children(&self, node: usize) {
        // The children disappear with it, so the row being edited could point to a different node.
        // Dismiss it (#1050).
        inline_edit::cancel(self.handle);
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let prev_selected = current_selected_node(state);
        let count = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return;
            };
            tree.reset_node_children(node);
            tree.count()
        };
        sync_model_layout(state);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// Removes the child `child` of node `parent` (for REMOVED in the tree differential update
    /// #549). `true` if it was removed. Keeps the selection on the same node even if deleting the
    /// child shifts the display index.
    pub fn remove_child(&self, parent: usize, child: usize) -> bool {
        // Removal shifts the display index. An inline rename in progress is dismissed (#1050).
        inline_edit::cancel(self.handle);
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return false;
        };
        let prev_selected = current_selected_node(state);
        let (removed, count) = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return false;
            };
            let removed = tree.remove_child(parent, child);
            (removed, tree.count())
        };
        if !removed {
            return false;
        }
        sync_model_layout(state);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
        true
    }

    /// Inserts one new root `item` at position `slot` among the roots and returns its handle
    /// (the same boilerplate as `append_child`).
    pub fn insert_root(&self, slot: usize, item: FileItem) -> Option<usize> {
        // Insertion shifts the display index. An inline rename in progress is dismissed (#1050).
        inline_edit::cancel(self.handle);
        let state = (unsafe { state_mut(self.handle) })?;
        let prev_selected = current_selected_node(state);
        let (handle, count) = {
            let tree = state.model.as_deref_mut().and_then(|m| m.as_tree_mut())?;
            let handle = tree.insert_root(slot, item);
            (handle, tree.count())
        };
        sync_model_layout(state);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
        Some(handle)
    }

    /// Removes the root `node` with everything below it. `true` if it was removed (the same
    /// boilerplate as `remove_child`).
    pub fn remove_root(&self, node: usize) -> bool {
        // Removal shifts the display index. An inline rename in progress is dismissed (#1050).
        inline_edit::cancel(self.handle);
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return false;
        };
        let prev_selected = current_selected_node(state);
        let (removed, count) = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return false;
            };
            let removed = tree.remove_root(node);
            (removed, tree.count())
        };
        if !removed {
            return false;
        }
        sync_model_layout(state);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
        true
    }

    /// Moves the child `child` of node `parent` to **before** the `slot`-th child in the current
    /// order (D&D reordering of pins #1899). `true` if the order changed. Keeps the selection on
    /// the same node even if the reordering shifts the display index (the same boilerplate as
    /// `remove_child`).
    pub fn move_child(&self, parent: usize, child: usize, slot: usize) -> bool {
        // Reordering shifts the display index. An inline rename in progress is dismissed (#1050).
        inline_edit::cancel(self.handle);
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return false;
        };
        let prev_selected = current_selected_node(state);
        let (moved, count) = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return false;
            };
            let moved = tree.move_child(parent, child, slot);
            (moved, tree.count())
        };
        if !moved {
            return false;
        }
        sync_model_layout(state);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
        true
    }

    /// The `(display index, node, whether in the lower half of the row)` at the tree's client
    /// coordinates `(x, y)` (D&D reordering of pins #1899). `true` means the lower half.
    ///
    /// The display index is also returned because it is **the row where the insertion line is
    /// drawn**. If only the node were returned, the drawing side would have to run the hit test
    /// again, and the accept/reject decision and the submission could point at a different row
    /// than the drawing.
    ///
    /// The boundary between the upper and lower halves is also taken from `row_rect`, like the
    /// frame (the insertion line is also drawn at the upper and lower edges of `row_rect`).
    pub fn node_half_at(&self, x: i32, y: i32) -> Option<(usize, usize, bool)> {
        let state = unsafe { state_mut(self.handle) }?;
        if state.mode != ViewMode::Tree {
            return None;
        }
        let index = state.layouter.hit_test(x, y)?;
        let node = state
            .model
            .as_deref()
            .and_then(|m| m.as_tree())
            .and_then(|t| t.node_at_visible(index))?;
        let rect = state.layouter.row_rect(index)?;
        Some((index, node, y >= rect.y + rect.height / 2))
    }

    /// Replaces the source data of the child `child` of node `parent` with `item` and re-sorts the
    /// display position (for RENAMED in the tree differential update #549). Keeps the selection on
    /// the same node even if the sort shifts the display index.
    pub fn update_child(&self, parent: usize, child: usize, item: FileItem) {
        // Sorting shifts the display index. An inline rename in progress is dismissed (#1050).
        // The route where the result of our own rename comes back as a diff also passes here, but
        // by then the editing has already ended.
        inline_edit::cancel(self.handle);
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let prev_selected = current_selected_node(state);
        let count = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return;
            };
            tree.update_child(parent, child, item);
            tree.count()
        };
        sync_model_layout(state);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// Adds a custom icon (the SVG of a cloud root, etc.) to a dedicated image list and returns the
    /// iIcon with [`CUSTOM_ICON_BASE`] added (-1 on failure).
    ///
    /// A copy (snapshot) of the system image list is not used. The index of a file type icon newly
    /// registered with the shell after the copy falls outside the range of the copy, and from then
    /// on the row icons of that type are drawn blank, so only the custom ones are kept in an
    /// independent list, and at paint time which list an icon belongs to is told by the offset of
    /// iIcon (#656 review).
    pub fn add_custom_icon(&self, icon: HICON) -> i32 {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return -1;
        };
        let list = match state.custom_image_list {
            Some(list) => list,
            None => {
                let created =
                    unsafe { ImageList_Create(ICON_SIZE, ICON_SIZE, ILC_COLOR32 | ILC_MASK, 8, 8) };
                if created.0 == 0 {
                    return -1;
                }
                state.custom_image_list = Some(created);
                created
            }
        };
        let idx = unsafe { ImageList_ReplaceIcon(list, -1, icon) };
        if idx < 0 { -1 } else { CUSTOM_ICON_BASE + idx }
    }

    /// Registers an SVG resource as a custom icon and returns its iIcon (#656). The same resource
    /// in the same color is rasterized and registered only once per view, and the cache is returned
    /// from then on (so that the image list does not grow without bound on re-showing cloud:// or
    /// rebuilding the tree). `tint` is `0xRRGGBB` (`None` keeps the original color of the SVG).
    ///
    /// **The cache key is the pair `(res_id, tint)`.** With res_id alone, when baking different
    /// colors the second color would pull the cache of the first and different tags would get the
    /// same picture (#1771).
    ///
    /// -1 on failure.
    pub fn custom_icon_from_svg(&self, res_id: u16, tint: Option<u32>) -> i32 {
        if let Some(state) = (unsafe { state_mut(self.handle) })
            && let Some(&idx) = state.svg_icon_cache.get(&(res_id, tint))
        {
            return idx;
        }
        let idx = match crate::presentation::image_loader::ImageLoader::load_svg_as_hicon(
            res_id, 16, 16, tint,
        ) {
            Ok(h_icon) => {
                let idx = self.add_custom_icon(h_icon);
                unsafe {
                    let _ = DestroyIcon(h_icon);
                }
                idx
            }
            Err(_) => -1,
        };
        // Cache both success (iIcon) and failure (-1). The SVG is embedded at build time and its
        // result does not change, so -1 is remembered too, so as not to re-rasterize a failing
        // resource every time.
        if let Some(state) = unsafe { state_mut(self.handle) } {
            state.svg_icon_cache.insert((res_id, tint), idx);
        }
        idx
    }

    /// The sequence of node handles currently visible (within the scroll range). Used to collect
    /// the targets of role resolution (the equivalent of the native TreeView's
    /// `viewport::get_visible_handles`).
    pub fn visible_nodes(&self) -> Vec<usize> {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return Vec::new();
        };
        let Some(tree) = state.model.as_deref().and_then(|m| m.as_tree()) else {
            return Vec::new();
        };
        let (start, end) = state.layouter.visible_range();
        (start..end)
            .filter_map(|i| tree.node_at_visible(i))
            .collect()
    }

    /// Applies an asynchronously resolved real icon to one row (called from the parent when
    /// resolution completes).
    ///
    /// The equivalent of the native ListView's `set_list_view_icon` (`LVM_SETITEMW`). `source_id`
    /// is the model's stable ID ([`ItemModel::stable_id`]), so it can be applied to the correct row
    /// even if a diff shifts the display index (#548). It is stored in the override, and only the
    /// visible range is scanned to repaint the matching row partially.
    pub fn apply_resolved_icon(&self, source_id: usize, icon: IconRef) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        state.icon_overrides.insert(source_id, icon);
        invalidate_resolved(self.handle, state, source_id);
    }

    /// Applies an asynchronously resolved cell text to one row and one column (the "Status" column,
    /// #1105).
    ///
    /// The text version of [`apply_resolved_icon`](Self::apply_resolved_icon). `source_id` is again
    /// the model's stable ID, so it can be applied to the correct row even if a diff shifts the
    /// display index. If `text` is empty, it is treated as "no value" and the entry is removed (a
    /// non-cloud item is left as an empty cell, so the side table is not bloated with empty
    /// strings).
    pub fn apply_resolved_cell_text(&self, source_id: usize, column: ColumnId, text: String) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        if text.is_empty() {
            state.cell_overrides.remove(&(source_id, column));
        } else {
            state.cell_overrides.insert(
                (source_id, column),
                super::CellOverride { text, stale: false },
            );
        }
        // The contents of the cell changed = the always-on autofit (#1829) needs a refit. This is
        // the only content change that does not go through `sync_model_layout`, so the mark is set
        // on the spot. **It is set even if the column is not in the current display** — the value
        // stays in the side table and affects the width at the time that column is shown.
        autofit::mark_dirty(state);
        // If the column is not in the current display, no repaint is needed (the value is kept and
        // drawn when the column is shown).
        if !state.metrics.columns.iter().any(|c| c.column == column) {
            return;
        }
        invalidate_resolved(self.handle, state, source_id);
    }

    /// Applies a value restored from the persistent cache (#1415) to one row and one column.
    ///
    /// The same entry as [`apply_resolved_cell_text`](Self::apply_resolved_cell_text), but it
    /// records the value with the mark (`stale`) set that it is not one measured on the spot but
    /// one restored from the persistent cache. Drawing (`renderer`) looks at `stale` and lightens
    /// the text color. If a measurement later (`apply_resolved_cell_text`) reaches the same cell,
    /// `stale` is updated to `false` and the dimmed display disappears.
    pub fn apply_cached_cell_text(&self, source_id: usize, column: ColumnId, text: String) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        if text.is_empty() {
            state.cell_overrides.remove(&(source_id, column));
        } else {
            state.cell_overrides.insert(
                (source_id, column),
                super::CellOverride { text, stale: true },
            );
        }
        autofit::mark_dirty(state);
        if !state.metrics.columns.iter().any(|c| c.column == column) {
            return;
        }
        invalidate_resolved(self.handle, state, source_id);
    }

    /// For rows found stale by the background stat (#2327), removes **only the cache-derived
    /// (stale) override** of the Size column, and removes the comparison key
    /// ([`FileItemModel::clear_measured_sizes`](
    /// crate::application::item_model::FileItemModel::clear_measured_sizes)) along with it.
    /// Overrides measured on the spot (not stale) and rows without an override are not touched.
    ///
    /// So that the borrow of the state and the borrow of `reorder_with_selection` do not overlap,
    /// the target ids are collected first and the overrides deleted, and the borrow is released
    /// before calling the sort. Even if the order does not change, the rows whose override was
    /// removed need a repaint (because the display changes). Nothing is done for anything other
    /// than the flat model (the tree).
    pub fn discard_cached_sizes(&self, source_ids: &[usize]) -> bool {
        let mut cleared_ids: Vec<usize> = Vec::new();
        if let Some(state) = unsafe { state_mut(self.handle) } {
            for &id in source_ids {
                let is_stale_size = state
                    .cell_overrides
                    .get(&(id, columns::SIZE))
                    .is_some_and(|o| o.stale);
                if is_stale_size {
                    state.cell_overrides.remove(&(id, columns::SIZE));
                    cleared_ids.push(id);
                }
            }
        }
        if cleared_ids.is_empty() {
            return false;
        }

        let mut reordered = false;
        view_ops::reorder_with_selection(self.handle, |model| {
            let Some(flat) = model.as_flat_mut() else {
                return false;
            };
            reordered = flat.clear_measured_sizes(cleared_ids.iter().copied());
            reordered
        });

        if let Some(state) = unsafe { state_mut(self.handle) } {
            autofit::mark_dirty(state);
            if state
                .metrics
                .columns
                .iter()
                .any(|c| c.column == columns::SIZE)
            {
                for &id in &cleared_ids {
                    invalidate_resolved(self.handle, state, id);
                }
            }
        }
        reordered
    }

    /// Stores an asynchronously generated thumbnail (an owned `HBITMAP`) into the view-side LRU
    /// cache keyed by stable ID, and **if visible in the grid (#535), redraws only that cell**. If
    /// the view is not initialized, `thumb` is dropped and the `HBITMAP` freed.
    ///
    /// The redraw did not exist at the time of #534 Phase 3 (actual drawing did not exist until
    /// #535, and the Details display does not show it, so "store only" was enough). It went
    /// unnoticed even after #535 because **scrolling invalidated the whole surface at every notch,
    /// and the next scroll always repainted it**. When #1661 narrowed that to only the exposed
    /// band, it surfaced as a low-resolution placeholder remaining in visible cells.
    ///
    /// The return value is the list of stable IDs set aside because of exceeding the capacity. The
    /// caller removes them from the resolution layer's `resolved` so that they can be resubmitted
    /// when they become visible again (to prevent a state where they can never be restored because
    /// of a cache miss, #534).
    pub fn apply_resolved_thumbnail(
        &self,
        source_id: usize,
        thumb: Box<dyn crate::application::roles_updater::ThumbBitmap>,
    ) -> Vec<usize> {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            // E.g. after the view is destroyed: thumb is dropped here and the HBITMAP is freed.
            return Vec::new();
        };
        let evicted = state.thumbnails.insert(source_id, thumb);
        // Only the grid actually draws thumbnails (the Details display does not show them).
        if state.mode == ViewMode::Grid {
            invalidate_resolved(self.handle, state, source_id);
        }
        evicted
    }

    /// Applies one file system diff to the model, selection, scroll and resolved icons (#548).
    ///
    /// Rather than replacing everything with `set_model`, it updates only the affected item and
    /// keeps the scroll offset and the selection (based on stable IDs). Returns `None` for anything
    /// other than the flat model (the tree) or when the target is absent. The receiving side
    /// updates `roles_updater` incrementally with the display position of the return value.
    pub fn apply_diff(&self, diff: ListDiff) -> Option<ListDiffApplied> {
        // Adding / deleting shifts the display index. An inline rename in progress (#899) is
        // dismissed. The route where the result of our own rename comes back as a diff also passes
        // here, and by then the editing has already ended.
        inline_edit::cancel(self.handle);
        let state = unsafe { state_mut(self.handle) }?;

        // Set aside the highlighted selection, check set, focus and anchor from before the change
        // by **stable ID**. Even if a diff shifts every index, they follow "the same item". It is
        // essential especially for the check set (the target of file operations): if it were left
        // as indices, an insertion at the head, etc. would aim the operation at files the user had
        // not selected.
        let to_sids = |idxs: Vec<usize>, m: Option<&dyn ItemModel>| -> Vec<usize> {
            idxs.into_iter()
                .filter_map(|i| m.and_then(|m| m.stable_id(i)))
                .collect()
        };
        let model_ref = state.model.as_deref();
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

        // Change the model and get `(result, whether to discard the resolved icon override)`.
        // Finish the model borrow within this block so that it does not collide with the later
        // icon_overrides / selection borrows. `old_pos`/`new_pos` are returned as the **display
        // (post-filter) index**. `PaneController` uses them as the display-list position of
        // `roles_updater`, so they are resolved with `visible_index_of` (before and after the
        // change) so as not to shift even if an item hidden by the filter lies before (`None` for a
        // non-match). With the filter disabled, display index == order position, so the value is
        // the same as before (#642 review finding). `drop_override` is the invalidation flag for
        // the icon (extension-dependent), and `drop_content_derived` for the content/path-dependent
        // resolved values = the thumbnail (#534) and the asynchronous cell text (the "Status"
        // column, #1105). A content update (size / date change) can change both even if the icon is
        // unchanged (a local edit moves the sync state to "Sync pending"), so they are kept
        // independent.
        let (applied, drop_override, drop_content_derived): (ListDiffApplied, bool, bool) = {
            let flat = state.model.as_deref_mut()?.as_flat_mut()?;
            match diff {
                ListDiff::Insert(item) => insert_or_update(flat, item)?,
                ListDiff::Remove(name) => {
                    let source_id = flat.source_id_of(&name)?;
                    let old_disp = flat.visible_index_of(source_id);
                    flat.remove_item(&name)?;
                    // Discard the resolved icon and thumbnail of the deleted item.
                    (
                        ListDiffApplied {
                            old_pos: old_disp,
                            new_pos: None,
                            source_id,
                        },
                        true,
                        true,
                    )
                }
                ListDiff::Update { name, item } => {
                    let source_id = flat.source_id_of(&name)?;
                    let old_disp = flat.visible_index_of(source_id);
                    flat.update_item(&name, item)?;
                    let new_disp = flat.visible_index_of(source_id);
                    // A content update (size / date) leaves the icon unchanged, so keep the
                    // override. However, the content-dependent thumbnail can change, so invalidate
                    // it (#534).
                    (
                        ListDiffApplied {
                            old_pos: old_disp,
                            new_pos: new_disp,
                            source_id,
                        },
                        false,
                        true,
                    )
                }
                ListDiff::Rename { old_name, item } => match flat.source_id_of(&old_name) {
                    Some(source_id) => {
                        let old_disp = flat.visible_index_of(source_id);
                        flat.rename_item(&old_name, item)?;
                        let new_disp = flat.visible_index_of(source_id);
                        // A changed extension can change the icon, so discard the override and have
                        // it resolved again. The path change also invalidates the thumbnail.
                        (
                            ListDiffApplied {
                                old_pos: old_disp,
                                new_pos: new_disp,
                                source_id,
                            },
                            true,
                            true,
                        )
                    }
                    // The old name is not in the model = a rename from a name that had been dropped
                    // by the enumeration filter (#835 / #1457) (`a.tmp` → `a.txt`). The new name
                    // has been stat'ed and exists, so treat it as an insertion. Returning `None`
                    // here would keep a file that left the filter from appearing until the next
                    // re-enumeration.
                    None => insert_or_update(flat, item)?,
                },
                ListDiff::UpsertPath(item) => insert_or_update_by_path(flat, item)?,
                ListDiff::RemovePath(path) => {
                    let source_id = flat.source_id_of_path(&path)?;
                    let old_disp = flat.visible_index_of(source_id);
                    flat.remove_item_by_path(&path)?;
                    // Discard the resolved icon and thumbnail of the deleted item.
                    (
                        ListDiffApplied {
                            old_pos: old_disp,
                            new_pos: None,
                            source_id,
                        },
                        true,
                        true,
                    )
                }
            }
        };

        if drop_override {
            state.icon_overrides.remove(&applied.source_id);
        }
        if drop_content_derived {
            // A thumbnail depends on the content/path, not the extension. Invalidate it reliably on
            // delete, content update and rename, and free the old HBITMAP. Re-resolution is done by
            // the caller's remove_role_item→resubmit, and even when it falls back to the Icon, the
            // old thumbnail does not remain (#534 PR review finding).
            state.thumbnails.remove(applied.source_id);
            // The chip's thumbnail (#1435) also depends on the content/path.
            state.tip_thumbs.remove(applied.source_id);
            // Also do not accept the result of a generation requested before the change (if it
            // arrived, a stale picture would return to the cache).
            state.tip_requested.forget_if(applied.source_id);
            // The asynchronously resolved cell text (the "Status" column, #1105) is invalidated for
            // the same reason. The cloud sync state changes even on a content update (right after
            // an edit it is "Sync pending"), so do not leave the stale value.
            state
                .cell_overrides
                .retain(|(sid, _), _| *sid != applied.source_id);
        }

        // Update the count. set_item_count only does clamp_scroll and keeps the scroll offset (px).
        let count = state.model.as_deref().map_or(0, |m| m.count());
        sync_model_layout(state);

        // Remap the stable IDs set aside to the new display indices, and make the selection, check,
        // focus and anchor follow "the same item" (a deleted item drops out naturally with
        // visible_index_of=None).
        let m2 = state.model.as_deref();
        let to_idx = |sids: &[usize]| -> Vec<usize> {
            sids.iter()
                .filter_map(|&s| m2.and_then(|m| m.visible_index_of(s)))
                .collect()
        };
        let mut selected = to_idx(&sel_sids);
        let checked = to_idx(&chk_sids);
        let mut current = cur_sid.and_then(|s| m2.and_then(|m| m.visible_index_of(s)));
        let mut anchor = anc_sid.and_then(|s| m2.and_then(|m| m.visible_index_of(s)));

        // When the focused item disappears because of a deletion, move the focus to the neighbor
        // (the item that moved up into the deleted position, or the one just before if the last was
        // deleted) without losing the selection (#546). Remove is identified by old_pos=Some /
        // new_pos=None. This matches the full re-enumeration route (SelectionStrategy::Restore of
        // refresh_pane), which keeps the selection after a deletion, so the diff application gives
        // the same feel. When surviving items remain in a multiple selection, keep them and move
        // only the focus to the neighbor.
        if let Some(old_pos) = applied.old_pos
            && applied.new_pos.is_none()
            && cur_sid == Some(applied.source_id)
            && let Some(neighbor) = removal_focus_neighbor(old_pos, count)
        {
            current = Some(neighbor);
            if selected.is_empty() {
                selected = vec![neighbor];
            }
            if anchor.is_none() {
                anchor = Some(neighbor);
            }
            // If the new selection is off screen, scroll it into the visible range (the equivalent
            // of ensure_visible expanded inline; state is already mutably borrowed, so the
            // self method cannot be called).
            let offset = state.layouter.offset_to_reveal(neighbor);
            if offset != state.layouter.scroll_offset() {
                state.layouter.set_scroll_offset(offset);
            }
        }

        state
            .selection
            .remap(count, selected, checked, current, anchor);

        update_scrollbar(self.handle, state);
        self.invalidate();
        Some(applied)
    }
}
