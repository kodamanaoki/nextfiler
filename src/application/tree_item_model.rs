//! `TreeItemModel`, an `ItemModel` implementation that folds a tree into a "flat visible list with
//! expansion state" (the counterpart of the expansion feature of Dolphin's `KFileItemModel`).
//!
//! Instead of the native TreeView's `HTREEITEM` tree, it holds the nodes in an arena (`Vec<Node>`)
//! and separately keeps a visible list (`visible`) in which only the expanded nodes are laid out in
//! preorder. The view (the tree mode of the presentation-side `ItemListView`) can, like other flat
//! lists, draw the tree with only `count` / `data(index)`, and reads the indentation by `level` and
//! the expansion toggle by `expandable` / `expanded` from `ItemRoles`.
//!
//! **The model itself does not do lazy populate (fetching children).** The model has no IO and only
//! shows the nodes that were expanded but are not yet loaded through
//! [`TreeItemModel::pending_load`]. The actual fetching of children is done by the driving side
//! (the demo; in the future app wiring, `tree_controller`), which returns the result through
//! [`TreeItemModel::set_children`]. A node's identity is identified by an opaque handle (the arena
//! index) that does not change when folded, so an asynchronous completion that arrives after the
//! visible list was reordered is still reflected on the right node.

use crate::application::item_condition::{ItemCondition, ItemConditionMatcher};
use crate::application::item_model::{IconRef, ItemModel, ItemRoles, SortRole, file_item_roles};
use crate::application::name_sort;
use crate::domain::file_system::FileItem;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

/// One node stored in the arena.
struct Node {
    /// The source data of the display (name, kind, size, modified time, path).
    item: FileItem,
    /// The arena index list of the child nodes (display order = after sorting).
    children: Vec<usize>,
    /// The arena index of the parent node (`None` for a root). Kept to look up the section in the
    /// tree that the node belongs to (like the pinned items directly under `pinned://` that cannot
    /// be renamed #1050, there are properties derived from the parent that **cannot be told from
    /// the path alone**). Held as a real field to avoid a reverse-lookup scan of `children`.
    parent: Option<usize>,
    /// The depth (the root is 0). Used for drawing the indentation.
    level: u16,
    /// Whether it is a node that can have children (a directory). Whether to show the expansion
    /// toggle.
    expandable: bool,
    /// Whether it is currently expanded.
    expanded: bool,
    /// Whether fetching the children has completed. When `expandable && !loaded`, expanding needs
    /// lazy loading.
    loaded: bool,
    /// Whether to keep the children in the order they were given (fixed placement of the cloud
    /// section and the like, #656). The children of a `true` node are not reordered by
    /// attach/append/update either.
    fixed_order: bool,
}

/// The answer of [`TreeItemModel::selection_landing`].
///
/// The selection itself is held by **display index**, and the record of "the node that was selected
/// just before" is held by **node handle**. If only one of them is updated, the row that was landed
/// on is treated as the next user selection change (PR #1825).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SelectionLanding {
    /// The node handle that was landed on.
    pub node: usize,
    /// The display-order index of that node.
    pub index: usize,
}

/// An `ItemModel` that supplies the tree as a flat list of visible nodes.
pub struct TreeItemModel {
    /// All nodes. The arena index matches the node handle. Nothing is deleted (folding only removes
    /// from the visible list).
    nodes: Vec<Node>,
    /// The index list of the root nodes (display order).
    roots: Vec<usize>,
    /// Display-order index -> arena index. The preorder of the expanded nodes.
    visible: Vec<usize>,
    /// The sort criterion of siblings.
    sort: SortRole,
    /// Whether to sort names in natural order (comparing digit sequences as numbers) (#1357). Read
    /// at construction from [`name_sort::natural_sort_enabled`]. Reflecting a setting change is
    /// done by [`set_natural_sort`](Self::set_natural_sort).
    ///
    /// Unlike the list (`FileItemModel`) it holds no collation key. The tree sorts per sibling
    /// group, and the count per sort is small, so the gain of a cache is small; and it matches the
    /// existing implementation (outside the scope of #540) that already calls `to_lowercase()` on
    /// every comparison.
    natural: bool,
    /// The real icon resolved asynchronously (arena index -> iIcon + the shell's overlay index,
    /// #898).
    ///
    /// In the tree the display-order index moves on expand/collapse, so it is held under a **stable
    /// node handle (arena index) key** instead of a display-index key as in the List. `data()`
    /// applies it to the placeholder with priority.
    icon_overrides: HashMap<usize, IconRef>,
    /// The filter (collation term, conditions). `None` means not filtered (#1447).
    ///
    /// #1447: filtering changes **only the display** and does not change the expansion flags. The
    /// search covers **loaded nodes only** (unloaded children are not enumerated and no load
    /// request is issued). While filtering, the expansion flags are ignored and only the nodes that
    /// "match themselves or have a matching descendant" are pushed into `visible`.
    filter: Option<(String, ItemCondition)>,
    /// The nodes that "have one or more displayed children" while filtering (precomputed in
    /// `rebuild_visible`). Empty when not filtering.
    filter_parents: HashSet<usize>,
}

impl TreeItemModel {
    /// Creates it from the given roots. Each root can be expanded and is unloaded if it is a
    /// directory. The roots **keep the given order** (they are not sorted). The display-order
    /// handles are returned by [`Self::root_nodes`].
    pub fn new(roots: Vec<FileItem>) -> Self {
        let mut model = Self {
            nodes: Vec::new(),
            roots: Vec::new(),
            visible: Vec::new(),
            sort: SortRole::default(),
            natural: name_sort::natural_sort_enabled(),
            icon_overrides: HashMap::new(),
            filter: None,
            filter_parents: HashSet::new(),
        };
        let root_indices: Vec<usize> = roots
            .into_iter()
            .map(|item| model.push_node(item, 0, None))
            .collect();
        model.roots = root_indices;
        model.sort_all();
        model.rebuild_visible();
        model
    }

    /// Pushes a new node into the arena and returns its index. Children and expansion state are
    /// initialized to empty.
    fn push_node(&mut self, item: FileItem, level: u16, parent: Option<usize>) -> usize {
        let expandable = item.file_type.is_dir();
        let idx = self.nodes.len();
        self.nodes.push(Node {
            item,
            children: Vec::new(),
            parent,
            level,
            expandable,
            expanded: false,
            loaded: false,
            fixed_order: false,
        });
        idx
    }

    /// Sorts the given list of sibling indexes by the current sort criterion (directories first ->
    /// role -> name).
    fn sort_order(&self, indices: &mut [usize]) {
        let sort = self.sort;
        let natural = self.natural;
        indices.sort_by(|&a, &b| {
            let ia = &self.nodes[a].item;
            let ib = &self.nodes[b].item;
            compare_items(ia, ib, sort, natural)
        });
    }

    /// Sorts the child list of every node by the current sort criterion.
    ///
    /// **The roots are not sorted.** The roots must keep the intentional order given by the caller
    /// (the fixed placement of the shell namespace roots and cloud roots). Only the children (the
    /// contents of folders) are sorted.
    fn sort_all(&mut self) {
        for i in 0..self.nodes.len() {
            if self.nodes[i].fixed_order {
                continue;
            }
            let mut children = std::mem::take(&mut self.nodes[i].children);
            self.sort_order(&mut children);
            self.nodes[i].children = children;
        }
    }

    /// Walks the expanded nodes in preorder and rebuilds `visible`.
    fn rebuild_visible(&mut self) {
        let mut visible = Vec::new();
        let mut parents = HashSet::new();
        if let Some((_, cond)) = &self.filter {
            let matcher = cond.matcher();
            for &root in &self.roots {
                self.push_filtered(root, &matcher, &mut visible, &mut parents);
            }
        } else {
            for &root in &self.roots {
                self.push_visible(root, &mut visible);
            }
        }
        self.visible = visible;
        self.filter_parents = parents;
    }

    /// `push_visible` for filtering (#1447). Ignores the expansion flags, walks all loaded
    /// children, and pushes a node only when it matches itself or has a matching descendant.
    /// Returns `true` if pushed. A node that pushed children is recorded in `parents`.
    fn push_filtered(
        &self,
        node: usize,
        cond: &ItemConditionMatcher<'_>,
        out: &mut Vec<usize>,
        parents: &mut HashSet<usize>,
    ) -> bool {
        let item = &self.nodes[node].item;
        let self_match = cond.matches(item, &item.name.to_lowercase());
        let pos = out.len();
        out.push(node);
        for &child in &self.nodes[node].children {
            self.push_filtered(child, cond, out, parents);
        }
        let has_shown_child = out.len() > pos + 1;
        if has_shown_child {
            parents.insert(node);
        }
        if !self_match && !has_shown_child {
            out.truncate(pos);
            return false;
        }
        true
    }

    /// Sets the filter (#1447). When `query` is `None`, only whitespace, or leaves no conditions
    /// after interpretation, it is cleared (the same judgment as `FileItemModel::set_filter`). The
    /// expansion flags are not changed.
    pub fn set_filter(&mut self, query: Option<&str>) {
        self.filter = query.and_then(|q| {
            let trimmed = q.trim();
            if trimmed.is_empty() {
                return None;
            }
            let condition = ItemCondition::parse(trimmed).condition;
            (!condition.is_empty()).then_some((trimmed.to_string(), condition))
        });
        self.rebuild_visible();
    }

    /// The current collation term (trimmed). `None` when filtering is disabled.
    pub fn filter_query(&self) -> Option<&str> {
        self.filter.as_ref().map(|(text, _)| text.as_str())
    }

    /// Whether node `node` is structurally visible (it exists and all ancestors are expanded. A
    /// root is always true). It is unrelated to filtering, and when not filtering it equals
    /// `visible_index_of(node).is_some()`.
    pub fn is_structurally_visible(&self, node: usize) -> bool {
        let Some(mut n) = self.nodes.get(node) else {
            return false;
        };
        while let Some(parent) = n.parent {
            n = &self.nodes[parent];
            if !n.expanded {
                return false;
            }
        }
        true
    }

    /// Pushes `node` into the visible list and, if expanded, recursively pushes its children too.
    fn push_visible(&self, node: usize, out: &mut Vec<usize>) {
        out.push(node);
        if self.nodes[node].expanded {
            for &child in &self.nodes[node].children {
                self.push_visible(child, out);
            }
        }
    }

    /// Returns the arena index of display-order `index`.
    fn arena_index(&self, index: usize) -> Option<usize> {
        self.visible.get(index).copied()
    }

    /// Toggles the expansion state of display-order `index`. A shortcut for `set_expanded`.
    pub fn toggle(&mut self, index: usize) {
        let expanded = self.is_expanded(index);
        self.set_expanded(index, !expanded);
    }

    /// The implementation that attaches the children `children` to `node` (an arena index). Marks
    /// it loaded, sorts the children and rebuilds the visible list. If the node is already
    /// expanded, the children appear in the visible list.
    ///
    /// The return value is the list of handles of the attached child nodes **in the same order as
    /// the input `children`** (the display is in sorted order, but the input order is kept so that
    /// the driving side can zip them with the input metadata (VirtualPath, etc.) and register
    /// them). The display-order child handles are obtained by [`Self::node_children`].
    fn attach_children(&mut self, node: usize, children: Vec<FileItem>) -> Vec<usize> {
        let Some(n) = self.nodes.get(node) else {
            return Vec::new();
        };
        let level = n.level.saturating_add(1);
        // Push into the arena in input order (the return value is in this order).
        let pushed: Vec<usize> = children
            .into_iter()
            .map(|item| self.push_node(item, level, Some(node)))
            .collect();
        // Keep the child list for display in sorted order (fixed-order nodes stay in input order,
        // #656).
        let mut sorted = pushed.clone();
        if !self.nodes[node].fixed_order {
            self.sort_order(&mut sorted);
        }
        let n = &mut self.nodes[node];
        n.children = sorted;
        n.loaded = true;
        self.rebuild_visible();
        pushed
    }

    // ========================================================
    // Public API based on node handles (for the real-app wiring of #480 Phase G-3)
    //
    // The driving side (tree_controller) operates the tree by **stable node handles (arena
    // indexes)** instead of HTREEITEM. The handle does not change even if the display-order index
    // moves on expand/collapse/sort, so the node->VirtualPath mapping and the bookkeeping of
    // asynchronous role resolution can be held safely on the controller side.
    // ========================================================

    /// The list of root node handles (display order).
    pub fn root_nodes(&self) -> Vec<usize> {
        self.roots.clone()
    }

    /// The list of child handles directly under node `node` (display order). Empty if unloaded/out
    /// of range.
    pub fn node_children(&self, node: usize) -> Vec<usize> {
        self.nodes
            .get(node)
            .map(|n| n.children.clone())
            .unwrap_or_default()
    }

    /// The display text of node `node` (`FileItem.name`). `None` if out of range.
    pub fn node_text(&self, node: usize) -> Option<String> {
        self.nodes.get(node).map(|n| n.item.name.clone())
    }

    /// The parent handle of node `node` (`None` for a root).
    ///
    /// Some properties of a node cannot be told from the path and **are decided by the section it
    /// belongs to** (the pinned items directly under `pinned://` have the path of a real folder,
    /// but we do not want them renamed #1050). This is the entry point for the driving side to
    /// judge that.
    pub fn node_parent(&self, node: usize) -> Option<usize> {
        self.nodes.get(node).and_then(|n| n.parent)
    }

    /// Whether the children of node `node` have been fetched. When `expandable && !loaded`,
    /// expanding needs lazy loading.
    pub fn is_node_loaded(&self, node: usize) -> bool {
        self.nodes.get(node).is_some_and(|n| n.loaded)
    }

    /// Whether node `node` is currently expanded.
    pub fn is_node_expanded(&self, node: usize) -> bool {
        self.nodes.get(node).is_some_and(|n| n.expanded)
    }

    /// Returns the arena index (node handle) of display-order `index`. `None` if out of range.
    pub fn node_at_visible(&self, index: usize) -> Option<usize> {
        self.arena_index(index)
    }

    /// Returns the current display-order index of node `node`. `None` if it is not visible (under
    /// an expanded ancestor).
    pub fn visible_index_of(&self, node: usize) -> Option<usize> {
        self.visible.iter().position(|&n| n == node)
    }

    /// Sets the expansion state of node `node` specified by handle. Rebuilds the visible list.
    pub fn set_node_expanded(&mut self, node: usize, expanded: bool) {
        let Some(n) = self.nodes.get_mut(node) else {
            return;
        };
        if !n.expandable || n.expanded == expanded {
            return;
        }
        n.expanded = expanded;
        self.rebuild_visible();
    }

    /// Collapses **all** nodes (#1752). Returns `true` if at least one was collapsed.
    ///
    /// It does not call [`set_node_expanded`](Self::set_node_expanded) for each node because
    /// that rebuilds the visible list each time. This walks all nodes and then runs
    /// [`rebuild_visible`](Self::rebuild_visible) just **once**.
    ///
    /// Only the expansion state is collapsed; `loaded` and the children are not dropped -- dropping
    /// them would run an enumeration at every re-expansion and mix up the meaning with
    /// `reset_node_children` (the refresh of the cloud roots).
    pub fn collapse_all(&mut self) -> bool {
        let mut changed = false;
        for node in &mut self.nodes {
            if node.expanded {
                node.expanded = false;
                changed = true;
            }
        }
        if changed {
            self.rebuild_visible();
        }
        changed
    }

    /// Where to settle the selection that was on `node` after a structural change (PR #1825 review
    /// P2).
    ///
    /// - If still visible after the change, the node itself
    /// - If it became invisible (an ancestor was collapsed, or it was removed), **the nearest
    ///   visible ancestor**
    /// - If none is visible, `None` (the caller discards the selection)
    ///
    /// **It must not be "leave it as it is if invisible".** The selection is held by display index,
    /// so leaving it leaves **another node that moved up to that index** selected. An out-of-range
    /// index is dropped by `SelectionManager::set_count`, but one in range stays, so **only when
    /// the collapsed result happens to fit does it silently move to another node** -- the target of
    /// `Shift+F10` and the arrow keys changes to that one as well.
    ///
    /// It falls to the nearest visible ancestor because the row of the node that was collapsed is
    /// there (the same landing as the native TreeView). A root is always visible, so in practice it
    /// is almost always `Some`.
    ///
    /// **It returns the node as well as the index.** The caller must update **both** the selection
    /// (display index) and the record of "the node that was selected just before" (node handle) --
    /// if the latter is left behind, the ancestor that was landed on is read as the next user
    /// selection change and extra navigation occurs.
    pub fn selection_landing(&self, node: usize) -> Option<SelectionLanding> {
        let mut candidate = Some(node);
        while let Some(current) = candidate {
            if let Some(index) = self.visible_index_of(current) {
                return Some(SelectionLanding {
                    node: current,
                    index,
                });
            }
            candidate = self.node_parent(current);
        }
        None
    }

    /// Sets the resolved real icon of node `node` (reflecting asynchronous role resolution).
    pub fn set_node_icon(&mut self, node: usize, icon: IconRef) {
        if node < self.nodes.len() {
            self.icon_overrides.insert(node, icon);
        }
    }

    /// Attaches the children `children` to node `node` and returns the list of attached child
    /// handles (the handle-returning version of [`Self::set_children`]). The driving side registers
    /// the node->VirtualPath mapping with the returned handles.
    pub fn set_node_children(&mut self, node: usize, children: Vec<FileItem>) -> Vec<usize> {
        self.attach_children(node, children)
    }

    /// Attaches the children to `node` **in the order given** and does not reorder this node's
    /// children afterwards (#656). For the fixed placement directly under a section heading (the
    /// cloud is SharePoint->OneDrive->GD->Dropbox->Box, Pinned is the registration order in config
    /// #657, WSL is the order already fixed on the enumeration side #658).
    pub fn set_node_children_ordered(
        &mut self,
        node: usize,
        children: Vec<FileItem>,
    ) -> Vec<usize> {
        if let Some(n) = self.nodes.get_mut(node) {
            n.fixed_order = true;
        }
        self.attach_children(node, children)
    }

    /// Adds one child `item` to the expanded, loaded `parent` and returns its handle. Existing
    /// children are kept, and the new one is inserted into the display order by sorting (for
    /// dynamic addition of SharePoint sites/libraries).
    pub fn append_child(&mut self, parent: usize, item: FileItem) -> Option<usize> {
        let p = self.nodes.get(parent)?;
        let level = p.level.saturating_add(1);
        let idx = self.push_node(item, level, Some(parent));
        let n = &mut self.nodes[parent];
        n.children.push(idx);
        n.loaded = true;
        // Re-sort the children to keep the display order (fixed-order nodes stay appended at the
        // end, #656).
        if !self.nodes[parent].fixed_order {
            let mut children = std::mem::take(&mut self.nodes[parent].children);
            self.sort_order(&mut children);
            self.nodes[parent].children = children;
        }
        self.rebuild_visible();
        Some(idx)
    }

    /// Removes `child` from the children of `parent` (for REMOVED of the tree differential update
    /// #549). Returns `true` if removed. The `child` node stays in the arena but is no longer
    /// referenced (the same policy as [`Self::reset_node_children`]). Rebuilds the visible list.
    /// `false` if it is not a child of `parent` or is out of range.
    pub fn remove_child(&mut self, parent: usize, child: usize) -> bool {
        let Some(p) = self.nodes.get_mut(parent) else {
            return false;
        };
        let Some(pos) = p.children.iter().position(|&c| c == child) else {
            return false;
        };
        p.children.remove(pos);
        self.rebuild_visible();
        true
    }

    /// Inserts one new root `item` at position `slot` among the roots (clamped to the end) and
    /// returns its handle. The roots are never sorted, so the position is exactly `slot`. The
    /// expansion and load state of every other node is left untouched (unlike `set_model`, which
    /// rebuilds and collapses everything). Rebuilds the visible list.
    pub fn insert_root(&mut self, slot: usize, item: FileItem) -> usize {
        let idx = self.push_node(item, 0, None);
        let pos = slot.min(self.roots.len());
        self.roots.insert(pos, idx);
        self.rebuild_visible();
        idx
    }

    /// Removes the root `node` (a section heading and, with it, everything below). Returns `true`
    /// if removed, `false` if `node` is not a root. The node stays in the arena but is no longer
    /// referenced (the same policy as [`Self::remove_child`]). Rebuilds the visible list.
    ///
    /// After removal `selection_landing(node)` returns `None` (a root has no parent), so the
    /// caller clears the selection if it was on or under the removed root.
    pub fn remove_root(&mut self, node: usize) -> bool {
        let Some(pos) = self.roots.iter().position(|&r| r == node) else {
            return false;
        };
        self.roots.remove(pos);
        self.rebuild_visible();
        true
    }

    /// Moves the child `child` of `parent` to **before** the `slot`-th child in the current order
    /// (`slot == the number of children` means the end). Returns `true` if the order changed
    /// (drag-and-drop reordering of Pinned #1899).
    ///
    /// **Nodes are not rebuilt.** Only the order of `children` is moved, so the expansion state,
    /// load state, icons and `item_map` mapping of `child` and its descendants all stay as they
    /// are. If the whole section is rebuilt (the shape of `refresh_tag_section`), everything under
    /// the expanded pins is collapsed.
    ///
    /// `slot` is counted in the order **before removal**, the same as
    /// [`PinnedFolderManager::reorder`] (the adjustment that only a forward move shifts the index
    /// by one is confined here).
    ///
    /// The callee assumes a `fixed_order` node (directly under a section heading). If used on
    /// siblings sorted by name, the order is restored by the sort of the next `append_child` /
    /// `update_child`.
    ///
    /// `false` if `parent`/`child` is out of range, `child` is not a child of `parent`, or `slot`
    /// would not move it.
    ///
    /// [`PinnedFolderManager::reorder`]:
    /// crate::application::pinned_folder_manager::PinnedFolderManager::reorder
    pub fn move_child(&mut self, parent: usize, child: usize, slot: usize) -> bool {
        let Some(p) = self.nodes.get_mut(parent) else {
            return false;
        };
        let Some(from) = p.children.iter().position(|&c| c == child) else {
            return false;
        };
        let slot = slot.min(p.children.len());
        if slot == from || slot == from + 1 {
            return false;
        }
        let node = p.children.remove(from);
        let to = if slot > from { slot - 1 } else { slot };
        p.children.insert(to, node);
        self.rebuild_visible();
        true
    }

    /// Replaces the source data of the display of the child `child` of `parent` with `item`,
    /// re-sorts the children of `parent` and relocates the display position (for RENAMED of the
    /// tree differential update #549). The expansion state, load state and child nodes of `child`
    /// are kept as they are. Rebuilds the visible list. Does nothing if `parent`/`child` is out of
    /// range or `child` is not a child of `parent`.
    pub fn update_child(&mut self, parent: usize, child: usize, item: FileItem) {
        if parent >= self.nodes.len() || child >= self.nodes.len() {
            return;
        }
        if !self.nodes[parent].children.contains(&child) {
            return;
        }
        self.nodes[child].item = item;
        // Re-sort the children of the parent to keep the display order (fixed-order nodes keep
        // their order, #656).
        if !self.nodes[parent].fixed_order {
            let mut children = std::mem::take(&mut self.nodes[parent].children);
            self.sort_order(&mut children);
            self.nodes[parent].children = children;
        }
        self.rebuild_visible();
    }

    /// Replaces only the display text of node `node` (for re-applying on a locale switch #1675).
    /// Returns `true` if it changed. `false` if out of range or the text is the same.
    ///
    /// Unlike [`update_child`](Self::update_child) it **does not re-sort**. What changes its name
    /// on a locale switch is only the section headings (roots) and the fixed-order nodes directly
    /// under them, and the order of neither depends on the name -- roots are outside
    /// [`sort_all`](Self::sort_all), and those directly under the cloud are `fixed_order`. If they
    /// were re-sorted, merely changing the language would swap the order of the headings (Home ->
    /// Pinned -> Drives...). **Do not use it for siblings sorted by name** (use `update_child` for
    /// those).
    ///
    /// It does not rebuild the visible list either (neither the display order nor the visible set
    /// changes). Redrawing is the caller's responsibility.
    pub fn set_node_text(&mut self, node: usize, text: String) -> bool {
        let Some(n) = self.nodes.get_mut(node) else {
            return false;
        };
        if n.item.name == text {
            return false;
        }
        n.item.name = text;
        true
    }

    /// Switches natural order (#1357) on/off. Returns `true` if it changed.
    ///
    /// Re-sorts the children of all nodes and rebuilds the visible list. The roots are, like
    /// [`sort_all`](Self::sort_all), not sorted (the given fixed placement is kept).
    pub fn set_natural_sort(&mut self, natural: bool) -> bool {
        if self.natural == natural {
            return false;
        }
        self.natural = natural;
        self.sort_all();
        self.rebuild_visible();
        true
    }

    /// Returns node `node` to "not expanded, not loaded, no children" (for the refresh of the cloud
    /// roots). The old child nodes stay in the arena but are no longer referenced. Rebuilds the
    /// visible list.
    pub fn reset_node_children(&mut self, node: usize) {
        let Some(n) = self.nodes.get_mut(node) else {
            return;
        };
        n.children.clear();
        n.loaded = false;
        n.expanded = false;
        self.rebuild_visible();
    }
}

/// Compares two items in the order directories first -> sort role -> name.
/// If `natural` is true the name is in natural order (comparing digit sequences as numbers, #1357).
fn compare_items(a: &FileItem, b: &FileItem, sort: SortRole, natural: bool) -> Ordering {
    if a.is_dir() != b.is_dir() {
        return b.is_dir().cmp(&a.is_dir());
    }
    let name_cmp = || {
        let (la, lb) = (a.name.to_lowercase(), b.name.to_lowercase());
        if natural {
            name_sort::natural_cmp(&la, &lb)
        } else {
            la.cmp(&lb)
        }
    };
    let by_role = match sort {
        // The tree has only folders and holds no metadata (#1385), so compare by name.
        SortRole::Name | SortRole::Metadata(_) => name_cmp(),
        SortRole::Size => a.size.cmp(&b.size),
        SortRole::ModifiedTime => a.last_modified.cmp(&b.last_modified),
        SortRole::CreatedTime => a.created.cmp(&b.created),
        SortRole::Type => {
            let ea = a.path.extension().map(|e| e.to_ascii_lowercase());
            let eb = b.path.extension().map(|e| e.to_ascii_lowercase());
            ea.cmp(&eb)
        }
    };
    by_role.then_with(name_cmp)
}

impl ItemModel for TreeItemModel {
    fn count(&self) -> usize {
        self.visible.len()
    }

    fn data(&self, index: usize) -> Option<ItemRoles> {
        let arena = self.arena_index(index)?;
        let node = &self.nodes[arena];
        // Whether to show the expansion toggle (the triangle): for a directory that is either
        // "unloaded (contents unknown)" or "loaded with children". A loaded directory with 0
        // children is a leaf, so no triangle is shown (the same as the native TreeView).
        let (has_expander, expanded) = if self.filter.is_some() {
            // While filtering (#1447): only nodes with displayed children are drawn as expanded, as
            // ancestors.
            let shown = self.filter_parents.contains(&arena);
            (shown, shown)
        } else {
            (
                node.expandable && (!node.loaded || !node.children.is_empty()),
                node.expanded,
            )
        };
        // The tree has no "Location" column (#653), so show_location is always false.
        let mut roles = file_item_roles(&node.item, node.level, has_expander, expanded, false);
        // If there is an asynchronously resolved real icon, apply it to the placeholder with
        // priority.
        if let Some(&icon) = self.icon_overrides.get(&arena) {
            roles.icon = icon;
        }
        Some(roles)
    }

    fn item_at(&self, index: usize) -> Option<&FileItem> {
        let arena = self.arena_index(index)?;
        Some(&self.nodes[arena].item)
    }

    fn sort_role(&self) -> SortRole {
        self.sort
    }

    fn set_sort_role(&mut self, role: SortRole) {
        self.sort = role;
        self.sort_all();
        self.rebuild_visible();
    }

    fn set_natural_sort(&mut self, natural: bool) -> bool {
        TreeItemModel::set_natural_sort(self, natural)
    }

    fn is_filtered(&self) -> bool {
        self.filter.is_some()
    }

    fn is_expanded(&self, index: usize) -> bool {
        // Always false while filtering (so that the left-arrow key can move to the parent, #1447).
        self.filter.is_none()
            && self
                .arena_index(index)
                .is_some_and(|arena| self.nodes[arena].expanded)
    }

    fn set_expanded(&mut self, index: usize, expanded: bool) {
        if self.filter.is_some() {
            return;
        }
        let Some(arena) = self.arena_index(index) else {
            return;
        };
        let node = &mut self.nodes[arena];
        if !node.expandable || node.expanded == expanded {
            return;
        }
        node.expanded = expanded;
        self.rebuild_visible();
    }

    fn pending_load(&self, index: usize) -> Option<usize> {
        let arena = self.arena_index(index)?;
        let node = &self.nodes[arena];
        (node.expandable && node.expanded && !node.loaded).then_some(arena)
    }

    fn node_load_path(&self, node: usize) -> Option<std::path::PathBuf> {
        self.nodes.get(node).map(|n| n.item.path.clone())
    }

    fn set_children(&mut self, node: usize, children: Vec<FileItem>) {
        self.attach_children(node, children);
    }

    fn as_tree(&self) -> Option<&TreeItemModel> {
        Some(self)
    }

    fn as_tree_mut(&mut self) -> Option<&mut TreeItemModel> {
        Some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::FileType;
    use std::path::PathBuf;

    fn dir(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(name),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    fn file(name: &str, size: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(name),
            FileType::File,
            size,
            None,
            0,
        )
    }

    fn names(model: &TreeItemModel) -> Vec<String> {
        (0..model.count())
            .map(|i| model.data(i).unwrap().name)
            .collect()
    }

    #[test]
    fn roots_only_when_collapsed() {
        let model = TreeItemModel::new(vec![dir("a"), dir("b")]);
        assert_eq!(model.count(), 2);
        assert_eq!(names(&model), vec!["a", "b"]);
        // The root can be expanded and is not expanded.
        let roles = model.data(0).unwrap();
        assert!(roles.expandable);
        assert!(!roles.expanded);
        assert_eq!(roles.level, 0);
    }

    #[test]
    fn expand_marks_pending_load_until_children_set() {
        let mut model = TreeItemModel::new(vec![dir("a")]);
        // Right after expanding, the children are unloaded -> pending_load is set. The visible
        // count does not change.
        model.set_expanded(0, true);
        assert!(model.data(0).unwrap().expanded);
        assert_eq!(model.count(), 1);
        let node = model.pending_load(0).expect("should need load");
        // Attaching the children makes them appear in the visible list, and pending is resolved.
        model.set_children(node, vec![dir("a1"), file("a2.txt", 10)]);
        assert_eq!(names(&model), vec!["a", "a1", "a2.txt"]);
        assert!(model.pending_load(0).is_none());
        // The level of a child is the parent's + 1.
        assert_eq!(model.data(1).unwrap().level, 1);
    }

    /// #1752: `collapse_all` collapses **all the way down**.
    ///
    /// An implementation that collapses only the root looks the same, but the `expanded` of the
    /// descendants remains, so the next time the root is opened the whole subtree comes back (it
    /// cannot be called "collapse all"). The tree watcher (#537) decides its targets by "visible
    /// and expanded" for the same reason, and the leftover teeth keep working unseen.
    #[test]
    fn collapse_all_collapses_descendants_too() {
        let mut model = TreeItemModel::new(vec![dir("a"), dir("b")]);
        let a = model.root_nodes()[0];
        model.set_node_expanded(a, true);
        let a_children = model.set_node_children(a, vec![dir("a1")]);
        let a1 = a_children[0];
        model.set_node_expanded(a1, true);
        model.set_node_children(a1, vec![dir("a1x")]);
        assert_eq!(names(&model), vec!["a", "a1", "a1x", "b"]);

        assert!(model.collapse_all(), "true if at least one was collapsed");
        assert_eq!(names(&model), vec!["a", "b"]);
        assert!(!model.is_node_expanded(a));
        assert!(
            !model.is_node_expanded(a1),
            "Unless collapsed down to the grandchildren, the subtree comes back the moment the parent is reopened"
        );

        // Only the expansion state is collapsed. The children are not dropped, so no re-enumeration
        // is needed after reopening.
        model.set_node_expanded(a, true);
        assert_eq!(names(&model), vec!["a", "a1", "b"]);
        assert!(model.pending_load(0).is_none());
    }

    /// PR #1825 review P2: a selection that became invisible by collapsing falls to **the nearest
    /// visible ancestor**.
    ///
    /// With "leave it as it is if invisible", the selection is held by display index, so **another
    /// node that moved up to that index** ends up selected. Here, if you select `a1x` (index 2
    /// before collapsing) and collapse everything, the visible rows are the 2 rows `a`(0) / `b`(1)
    /// -- index 2 is out of range, so `set_count` drops it, but **on a real machine with 8 sections
    /// in a row it fits in the range and silently moves to another node**. If the destination is
    /// decided from the node rather than the index, it lands on the right row regardless of the
    /// count.
    ///
    /// This also pins that **the node is returned together** (PR #1825 re-review). The caller must
    /// advance both the selection (display index) and the record of "the node that was selected
    /// just before", and with the index alone the latter cannot be updated correctly.
    #[test]
    fn selection_lands_on_the_nearest_visible_ancestor_after_collapsing() {
        let mut model = TreeItemModel::new(vec![dir("a"), dir("b")]);
        let a = model.root_nodes()[0];
        model.set_node_expanded(a, true);
        let a1 = model.set_node_children(a, vec![dir("a1")])[0];
        model.set_node_expanded(a1, true);
        let a1x = model.set_node_children(a1, vec![dir("a1x")])[0];
        assert_eq!(names(&model), vec!["a", "a1", "a1x", "b"]);
        assert_eq!(
            model.selection_landing(a1x),
            Some(SelectionLanding {
                node: a1x,
                index: 2
            }),
            "If visible, itself"
        );

        // Collapse only `a1` -> `a1x` is invisible. The landing is the nearest visible ancestor =
        // `a1` (index 1).
        model.set_node_expanded(a1, false);
        assert_eq!(
            model.selection_landing(a1x),
            Some(SelectionLanding { node: a1, index: 1 }),
            "Must land on the row of the node that was collapsed (a1). Leaving it as it is would select `b` at index 2"
        );

        // Collapse all -> `a1` is also invisible. Go further up to `a` (index 0).
        model.collapse_all();
        assert_eq!(names(&model), vec!["a", "b"]);
        assert_eq!(
            model.selection_landing(a1x),
            Some(SelectionLanding { node: a, index: 0 }),
            "Looking at the ancestor one level only is not enough (a1 is invisible too)"
        );
    }

    /// A root is always visible, so the landing of the root itself is itself (= the same as leaving
    /// it as it is).
    #[test]
    fn selection_landing_of_a_root_is_itself() {
        let mut model = TreeItemModel::new(vec![dir("a"), dir("b")]);
        model.collapse_all();
        let b = model.root_nodes()[1];
        assert_eq!(
            model.selection_landing(b),
            Some(SelectionLanding { node: b, index: 1 })
        );
    }

    /// If nothing is expanded, `collapse_all` returns `false` (so the caller can skip a relayout).
    #[test]
    fn collapse_all_reports_no_change_when_already_collapsed() {
        let mut model = TreeItemModel::new(vec![dir("a"), dir("b")]);
        assert!(!model.collapse_all());
        assert_eq!(names(&model), vec!["a", "b"]);
    }

    /// #1675: re-applying the headings replaces **only the names** and moves neither the order of
    /// the roots nor the expansion state. If they were re-sorted, merely changing the language
    /// would swap the order of the headings (Home -> Drives).
    #[test]
    fn set_node_text_replaces_only_the_name() {
        let mut model = TreeItemModel::new(vec![dir("ホーム"), dir("ドライブ")]);
        model.set_expanded(0, true);
        let home = model.root_nodes()[0];
        model.set_children(home, vec![dir("child")]);

        assert!(model.set_node_text(home, "Home".to_string()));
        assert_eq!(
            names(&model),
            vec!["Home", "child", "ドライブ"],
            "Even beyond the name (the order of the roots, the expansion state, the children) moved"
        );
        assert!(model.is_node_expanded(home));

        assert!(
            !model.set_node_text(home, "Home".to_string()),
            "The same text returns unchanged (does not trigger a needless redraw)"
        );
        assert!(
            !model.set_node_text(9999, "x".to_string()),
            "Out of range is ignored"
        );
    }

    // #656: the children of a fixed-order node keep the given order (not sorted by name).
    #[test]
    fn ordered_children_keep_insertion_order() {
        let mut model = TreeItemModel::new(vec![dir("cloud")]);
        model.set_expanded(0, true);
        let node = model.pending_load(0).unwrap();
        // Give them in a fixed order different from the ascending name order (Box < Dropbox < ... <
        // SharePoint).
        model.set_node_children_ordered(
            node,
            vec![
                dir("SharePoint"),
                dir("OneDrive"),
                dir("Google Drive"),
                dir("Dropbox"),
                dir("Box"),
            ],
        );
        assert_eq!(
            names(&model),
            vec![
                "cloud",
                "SharePoint",
                "OneDrive",
                "Google Drive",
                "Dropbox",
                "Box"
            ]
        );
        // Even if re-attached with the ordinary set_node_children (with sorting), the fixed order
        // is kept (assuming the set_children merge point of the asynchronous populate route).
        model.set_node_children(node, vec![dir("SharePoint"), dir("OneDrive"), dir("Box")]);
        assert_eq!(
            names(&model),
            vec!["cloud", "SharePoint", "OneDrive", "Box"]
        );
    }

    #[test]
    fn collapse_hides_descendants_but_keeps_them_loaded() {
        let mut model = TreeItemModel::new(vec![dir("a")]);
        model.set_expanded(0, true);
        let node = model.pending_load(0).unwrap();
        model.set_children(node, vec![dir("a1")]);
        assert_eq!(model.count(), 2);
        // Collapsing makes the descendants disappear from the visible list.
        model.set_expanded(0, false);
        assert_eq!(names(&model), vec!["a"]);
        // On re-expansion the children appear immediately because they are loaded (pending is not
        // set).
        model.set_expanded(0, true);
        assert_eq!(names(&model), vec!["a", "a1"]);
        assert!(model.pending_load(0).is_none());
    }

    #[test]
    fn nested_expansion_increments_level() {
        let mut model = TreeItemModel::new(vec![dir("a")]);
        model.set_expanded(0, true);
        let a = model.pending_load(0).unwrap();
        model.set_children(a, vec![dir("a1")]);
        model.set_expanded(1, true); // a1
        let a1 = model.pending_load(1).unwrap();
        model.set_children(a1, vec![file("a1x.txt", 1)]);
        // a/a1/a1x.txt line up vertically.
        assert_eq!(names(&model), vec!["a", "a1", "a1x.txt"]);
        assert_eq!(model.data(0).unwrap().level, 0);
        assert_eq!(model.data(1).unwrap().level, 1);
        assert_eq!(model.data(2).unwrap().level, 2);
    }

    #[test]
    fn loaded_empty_dir_is_not_expandable() {
        let mut model = TreeItemModel::new(vec![dir("a")]);
        // While unloaded it can be expanded (the contents are unknown, so show the triangle).
        assert!(model.data(0).unwrap().expandable);
        model.set_node_expanded(0, true);
        let node = model.pending_load(0).unwrap();
        // Attach empty children (loaded, 0 children).
        model.set_children(node, vec![]);
        // Loaded with no children, so it is a leaf = no expansion toggle is shown.
        assert!(!model.data(0).unwrap().expandable);
    }

    #[test]
    fn files_are_not_expandable() {
        let model = TreeItemModel::new(vec![file("x.txt", 1)]);
        let roles = model.data(0).unwrap();
        assert!(!roles.expandable);
        let mut model = model;
        model.set_expanded(0, true); // Nothing happens
        assert_eq!(model.count(), 1);
        assert!(model.pending_load(0).is_none());
    }

    #[test]
    fn node_id_is_stable_across_collapse() {
        let mut model = TreeItemModel::new(vec![dir("a"), dir("b")]);
        model.set_expanded(0, true);
        let a = model.pending_load(0).unwrap();
        // Even if b is expanded first and the children of a are put in late, they go into a
        // correctly by NodeId.
        model.set_expanded(1, true);
        let b = model.pending_load(1).unwrap();
        model.set_children(b, vec![dir("b1")]);
        // At this point the display order is a, b, b1. The fetch of a's children arrives now.
        model.set_children(a, vec![dir("a1")]);
        assert_eq!(names(&model), vec!["a", "a1", "b", "b1"]);
    }

    #[test]
    fn children_sorted_dirs_first_then_by_role() {
        let mut model = TreeItemModel::new(vec![dir("root")]);
        model.set_expanded(0, true);
        let id = model.pending_load(0).unwrap();
        model.set_children(
            id,
            vec![
                file("zfile.txt", 0),
                dir("mdir"),
                file("afile.txt", 0),
                dir("adir"),
            ],
        );
        // Directories (by name) -> files (by name).
        assert_eq!(
            names(&model),
            vec!["root", "adir", "mdir", "afile.txt", "zfile.txt"]
        );
    }

    /// A tree in which the expanded `root` has sequentially numbered children.
    fn numbered_tree() -> TreeItemModel {
        let mut model = TreeItemModel::new(vec![dir("root")]);
        model.set_expanded(0, true);
        let id = model.pending_load(0).unwrap();
        model.set_children(
            id,
            vec![
                file("img10.png", 0),
                file("img2.png", 0),
                file("img1.png", 0),
            ],
        );
        model
    }

    /// The children of the tree are also in natural order (#1357). Unless it follows the same rule
    /// as the list, the same folder would look to be in a different order in the left pane and in
    /// the list.
    #[test]
    fn natural_sort_orders_children_numerically() {
        let _guard = name_sort::NaturalSortGuard::set(true);
        let model = numbered_tree();
        assert_eq!(
            names(&model),
            vec!["root", "img1.png", "img2.png", "img10.png"]
        );
    }

    /// Natural order OFF is the plain dictionary order from before #1357.
    #[test]
    fn plain_sort_orders_children_lexicographically() {
        let _guard = name_sort::NaturalSortGuard::set(false);
        let model = numbered_tree();
        assert_eq!(
            names(&model),
            vec!["root", "img1.png", "img10.png", "img2.png"]
        );
    }

    /// `set_natural_sort` re-sorts the children. It does nothing if the value is the same.
    #[test]
    fn set_natural_sort_reorders_children_only_when_it_changes() {
        let _guard = name_sort::NaturalSortGuard::set(false);
        let mut model = numbered_tree();
        assert!(model.set_natural_sort(true));
        assert_eq!(
            names(&model),
            vec!["root", "img1.png", "img2.png", "img10.png"]
        );
        assert!(!model.set_natural_sort(true), "false if the same value");
        assert!(model.set_natural_sort(false));
        assert_eq!(
            names(&model),
            vec!["root", "img1.png", "img10.png", "img2.png"]
        );
    }

    #[test]
    fn set_sort_role_reorders_visible_tree() {
        let mut model = TreeItemModel::new(vec![dir("root")]);
        model.set_expanded(0, true);
        let id = model.pending_load(0).unwrap();
        model.set_children(
            id,
            vec![file("big", 300), file("small", 100), file("mid", 200)],
        );
        model.set_sort_role(SortRole::Size);
        assert_eq!(names(&model), vec!["root", "small", "mid", "big"]);
    }

    #[test]
    fn toggle_flips_expansion() {
        let mut model = TreeItemModel::new(vec![dir("a")]);
        model.toggle(0);
        assert!(model.is_expanded(0));
        model.toggle(0);
        assert!(!model.is_expanded(0));
    }

    #[test]
    fn roots_preserve_insertion_order_not_sorted() {
        // The roots keep the given order (they are not sorted alphabetically).
        // So as not to break the fixed placement of the shell namespace roots and cloud roots.
        let model = TreeItemModel::new(vec![dir("zebra"), dir("apple"), dir("mango")]);
        assert_eq!(names(&model), vec!["zebra", "apple", "mango"]);
        // The order of root_nodes() also matches the insertion order (the push in input order).
        let roots = model.root_nodes();
        assert_eq!(model.node_text(roots[0]).as_deref(), Some("zebra"));
        assert_eq!(model.node_text(roots[1]).as_deref(), Some("apple"));
        assert_eq!(model.node_text(roots[2]).as_deref(), Some("mango"));
    }

    #[test]
    fn children_are_sorted_even_though_roots_are_not() {
        // Even if the roots are unsorted, the children (the contents of folders) are sorted.
        let mut model = TreeItemModel::new(vec![dir("zroot"), dir("aroot")]);
        let roots = model.root_nodes();
        model.set_node_expanded(roots[0], true);
        model.set_node_children(roots[0], vec![dir("zchild"), dir("achild")]);
        // The roots stay zroot, aroot. The children of zroot are achild, zchild (sorted).
        assert_eq!(names(&model), vec!["zroot", "achild", "zchild", "aroot"]);
    }

    #[test]
    fn root_nodes_and_set_node_children_return_stable_handles() {
        let mut model = TreeItemModel::new(vec![dir("a"), dir("b")]);
        let roots = model.root_nodes();
        assert_eq!(roots.len(), 2);
        // The root is unloaded (expanding needs lazy loading).
        assert!(!model.is_node_loaded(roots[0]));
        // Expand node a and attach the children. The returned handles are stable in input order.
        model.set_node_expanded(roots[0], true);
        let children = model.set_node_children(roots[0], vec![file("a2.txt", 1), dir("a1")]);
        assert_eq!(children.len(), 2);
        assert!(model.is_node_loaded(roots[0]));
        // The return value is in input order (a2.txt, a1).
        assert_eq!(model.node_text(children[0]).as_deref(), Some("a2.txt"));
        assert_eq!(model.node_text(children[1]).as_deref(), Some("a1"));
        // node_children is in display (sorted) order: directories first, so a1 -> a2.txt.
        let display = model.node_children(roots[0]);
        assert_eq!(display.len(), 2);
        assert_eq!(model.node_text(display[0]).as_deref(), Some("a1"));
        assert_eq!(model.node_text(display[1]).as_deref(), Some("a2.txt"));
    }

    #[test]
    fn node_icon_override_applies_to_data() {
        let mut model = TreeItemModel::new(vec![dir("a")]);
        let node = model.root_nodes()[0];
        let before = model.data(0).unwrap().icon;
        let resolved = IconRef {
            index: before.index + 999,
            // The shell's overlay index is also held by node key (#898).
            overlay: 3,
        };
        model.set_node_icon(node, resolved);
        assert_eq!(model.data(0).unwrap().icon, resolved);
    }

    #[test]
    fn visible_index_of_tracks_expansion() {
        let mut model = TreeItemModel::new(vec![dir("a"), dir("b")]);
        let roots = model.root_nodes();
        // b is display order 1 when collapsed.
        assert_eq!(model.visible_index_of(roots[1]), Some(1));
        // Expanding a and putting children in moves b back, but the handle does not change.
        model.set_node_expanded(roots[0], true);
        let kids = model.set_node_children(roots[0], vec![dir("a1")]);
        assert_eq!(model.visible_index_of(roots[1]), Some(2));
        assert_eq!(model.node_at_visible(1), Some(kids[0]));
    }

    #[test]
    fn remove_child_drops_node_from_visible() {
        let mut model = TreeItemModel::new(vec![dir("root")]);
        let root = model.root_nodes()[0];
        model.set_node_expanded(root, true);
        let kids = model.set_node_children(root, vec![dir("a"), dir("b"), dir("c")]);
        // kids is in input order (a, b, c). The display is also a, b, c.
        assert_eq!(names(&model), vec!["root", "a", "b", "c"]);
        // Remove b in the middle.
        assert!(model.remove_child(root, kids[1]));
        assert_eq!(names(&model), vec!["root", "a", "c"]);
        // A handle that is not a child, or out of range, gives false.
        assert!(!model.remove_child(root, kids[1]));
        assert!(!model.remove_child(root, 999));
    }

    #[test]
    fn insert_root_keeps_order_and_expansion() {
        let mut model = TreeItemModel::new(vec![dir("a"), dir("b"), dir("c")]);
        let roots = model.root_nodes();
        model.set_node_expanded(roots[0], true);
        model.set_node_children(roots[0], vec![dir("a1"), dir("a2")]);
        let x = model.insert_root(2, dir("x"));
        let texts: Vec<String> = model
            .root_nodes()
            .iter()
            .filter_map(|&n| model.node_text(n))
            .collect();
        assert_eq!(texts, vec!["a", "b", "x", "c"]);
        assert!(model.is_node_expanded(roots[0]));
        assert_eq!(names(&model), vec!["a", "a1", "a2", "b", "x", "c"]);
        assert_eq!(
            model.visible_index_of(x),
            model.visible_index_of(roots[1]).map(|i| i + 1)
        );
    }

    #[test]
    fn remove_root_hides_it_and_its_children() {
        let mut model = TreeItemModel::new(vec![dir("a"), dir("b")]);
        let roots = model.root_nodes();
        model.set_node_expanded(roots[1], true);
        let kids = model.set_node_children(roots[1], vec![dir("b1")]);
        assert!(model.remove_root(roots[1]));
        assert_eq!(model.root_nodes(), vec![roots[0]]);
        assert_eq!(model.visible_index_of(roots[1]), None);
        assert_eq!(model.visible_index_of(kids[0]), None);
        assert!(model.selection_landing(roots[1]).is_none());
        assert!(!model.remove_root(roots[1]));
        assert!(!model.remove_root(kids[0]));
    }

    /// `move_child` moves only the order and keeps the **expansion state and descendants** of the
    /// moved node (#1899). If the section were rebuilt as a whole, everything under the expanded
    /// pins would be collapsed.
    #[test]
    fn move_child_reorders_while_keeping_expanded_subtree() {
        let mut model = TreeItemModel::new(vec![dir("root")]);
        let root = model.root_nodes()[0];
        model.set_node_expanded(root, true);
        let kids = model.set_node_children_ordered(root, vec![dir("a"), dir("b"), dir("c")]);
        // Expand c and give it children (to see that they are not lost by the reordering).
        model.set_node_expanded(kids[2], true);
        model.set_node_children(kids[2], vec![dir("c1")]);
        assert_eq!(names(&model), vec!["root", "a", "b", "c", "c1"]);

        // Backward: a to before c (slot=2). After removal c is at index 1, so passing `slot` as it
        // is to insert would give b, c, a.
        assert!(model.move_child(root, kids[0], 2));
        assert_eq!(names(&model), vec!["root", "b", "a", "c", "c1"]);

        // Forward: c to the head (slot=0). The expansion state and the child c1 come along as they
        // are.
        assert!(model.move_child(root, kids[2], 0));
        assert_eq!(names(&model), vec!["root", "c", "c1", "b", "a"]);
        assert!(model.data(1).unwrap().expanded);

        // A slot that does not move (its own position and the next one), a handle that is not a
        // child, and out of range give false.
        assert!(!model.move_child(root, kids[2], 0));
        assert!(!model.move_child(root, kids[2], 1));
        assert!(!model.move_child(root, 999, 0));
        assert!(!model.move_child(999, kids[0], 0));
        assert_eq!(names(&model), vec!["root", "c", "c1", "b", "a"]);
    }

    #[test]
    fn update_child_renames_and_reorders() {
        let mut model = TreeItemModel::new(vec![dir("root")]);
        let root = model.root_nodes()[0];
        model.set_node_expanded(root, true);
        let kids = model.set_node_children(root, vec![dir("a"), dir("c")]);
        assert_eq!(names(&model), vec!["root", "a", "c"]);
        // Rename a to z -> it is relocated after c by the sort. The handle does not change.
        model.update_child(root, kids[0], dir("z"));
        assert_eq!(names(&model), vec!["root", "c", "z"]);
        assert_eq!(model.node_text(kids[0]).as_deref(), Some("z"));
    }

    #[test]
    fn update_child_preserves_expansion_of_renamed_node() {
        let mut model = TreeItemModel::new(vec![dir("root")]);
        let root = model.root_nodes()[0];
        model.set_node_expanded(root, true);
        let kids = model.set_node_children(root, vec![dir("a"), dir("b")]);
        // Expand a and put in children.
        model.set_node_expanded(kids[0], true);
        model.set_node_children(kids[0], vec![dir("a1")]);
        assert_eq!(names(&model), vec!["root", "a", "a1", "b"]);
        // Rename a to c -> it moves after b (c < b does not hold). The expansion and children are
        // kept.
        model.update_child(root, kids[0], dir("c"));
        assert_eq!(names(&model), vec!["root", "b", "c", "a1"]);
        assert!(model.is_node_expanded(kids[0]));
        assert!(model.is_node_loaded(kids[0]));
    }

    #[test]
    fn reset_node_children_collapses_and_unloads() {
        let mut model = TreeItemModel::new(vec![dir("a")]);
        let node = model.root_nodes()[0];
        model.set_node_expanded(node, true);
        model.set_node_children(node, vec![dir("a1")]);
        assert_eq!(model.count(), 2);
        model.reset_node_children(node);
        // Back to collapsed and unloaded; the children disappear from the visible list.
        assert_eq!(model.count(), 1);
        assert!(!model.is_node_loaded(node));
        assert!(!model.is_node_expanded(node));
    }

    /// Builds root( a( a1.txt, a2.log ), b( b1.txt ), c.log ) fully expanded.
    fn filter_fixture() -> (TreeItemModel, usize, usize, usize) {
        let mut m = TreeItemModel::new(vec![dir("root")]);
        let root = m.root_nodes()[0];
        m.set_node_expanded(root, true);
        let k = m.set_node_children(root, vec![dir("a"), dir("b"), file("c.log", 1)]);
        let (a, b) = (k[0], k[1]);
        m.set_node_expanded(a, true);
        m.set_node_children(a, vec![file("a1.txt", 1), file("a2.log", 1)]);
        m.set_node_expanded(b, true);
        m.set_node_children(b, vec![file("b1.txt", 1)]);
        (m, root, a, b)
    }

    #[test]
    fn tree_filter_shows_matches_and_their_ancestors_only() {
        let (mut m, ..) = filter_fixture();
        m.set_filter(Some("a1"));
        assert_eq!(names(&m), vec!["root", "a", "a1.txt"]);
    }

    #[test]
    fn tree_filter_searches_collapsed_but_loaded_subtrees() {
        let (mut m, _root, a, _b) = filter_fixture();
        m.set_node_expanded(a, false);
        assert!(!names(&m).contains(&"a1.txt".to_string()));
        m.set_filter(Some("a1"));
        assert_eq!(names(&m), vec!["root", "a", "a1.txt"]);
        assert!(!m.is_node_expanded(a), "The expansion flag is not changed");
    }

    #[test]
    fn tree_filter_does_not_search_unloaded_children() {
        let mut m = TreeItemModel::new(vec![dir("a"), dir("zzz")]);
        m.set_filter(Some("zzz"));
        assert_eq!(names(&m), vec!["zzz"]);
        assert!(m.pending_load(0).is_none());
        m.set_filter(Some("q"));
        assert_eq!(m.count(), 0);
    }

    #[test]
    fn clearing_tree_filter_restores_the_previous_visible_list() {
        let (mut m, root, a, b) = filter_fixture();
        m.set_node_expanded(b, false);
        let before = names(&m);
        let flags: Vec<bool> = [root, a, b]
            .iter()
            .map(|&n| m.is_node_expanded(n))
            .collect();
        m.set_filter(Some("b1"));
        assert_ne!(names(&m), before);
        m.set_filter(None);
        assert_eq!(names(&m), before);
        let after: Vec<bool> = [root, a, b]
            .iter()
            .map(|&n| m.is_node_expanded(n))
            .collect();
        assert_eq!(flags, after);
    }

    #[test]
    fn set_children_while_filtered_reveals_new_matches() {
        let (mut m, _root, _a, b) = filter_fixture();
        m.set_filter(Some("new"));
        assert_eq!(m.count(), 0);
        m.set_node_children(b, vec![file("new.txt", 1)]);
        assert_eq!(names(&m), vec!["root", "b", "new.txt"]);
    }

    #[test]
    fn set_expanded_is_a_no_op_while_filtered() {
        let (mut m, _root, a, _b) = filter_fixture();
        m.set_filter(Some("a1"));
        m.set_expanded(1, false);
        m.toggle(1);
        assert!(m.is_node_expanded(a));
        assert_eq!(names(&m), vec!["root", "a", "a1.txt"]);
    }

    #[test]
    fn is_expanded_is_false_while_filtered() {
        let (mut m, ..) = filter_fixture();
        assert!(m.is_expanded(0));
        m.set_filter(Some("a1"));
        assert!(!m.is_expanded(0));
        assert!(!m.is_expanded(1));
    }

    #[test]
    fn data_reports_expander_only_for_nodes_with_shown_children_while_filtered() {
        let (mut m, ..) = filter_fixture();
        m.set_filter(Some("a1"));
        let roles: Vec<_> = (0..m.count()).map(|i| m.data(i).unwrap()).collect();
        assert!(roles[0].expandable && roles[0].expanded);
        assert!(roles[1].expandable && roles[1].expanded);
        assert!(!roles[2].expandable && !roles[2].expanded);
        // A folder that matches but has no displayed children shows no expansion mark.
        let mut m2 = TreeItemModel::new(vec![dir("x")]);
        m2.set_filter(Some("x"));
        let r = m2.data(0).unwrap();
        assert!(!r.expandable && !r.expanded);
    }

    #[test]
    fn structural_visibility_ignores_the_filter() {
        let (mut m, root, a, b) = filter_fixture();
        let a1 = m.node_children(a)[0];
        let b1 = m.node_children(b)[0];
        m.set_node_expanded(b, false);
        m.set_filter(Some("zzz"));
        assert_eq!(m.count(), 0);
        assert!(m.is_structurally_visible(root));
        assert!(
            m.is_structurally_visible(a1),
            "Structurally visible even when hidden by filtering"
        );
        assert!(m.is_structurally_visible(b));
        assert!(
            !m.is_structurally_visible(b1),
            "False for the collapsed descendants"
        );
        assert!(!m.is_structurally_visible(9999));
        m.set_filter(None);
        for n in [root, a, b, a1, b1] {
            assert_eq!(
                m.is_structurally_visible(n),
                m.visible_index_of(n).is_some()
            );
        }
    }

    #[test]
    fn empty_condition_is_unfiltered() {
        let (mut m, ..) = filter_fixture();
        let all = names(&m);
        m.set_filter(Some("content:x"));
        assert!(!m.is_filtered());
        assert_eq!(names(&m), all);
    }

    #[test]
    fn is_filtered_reflects_query() {
        let (mut m, ..) = filter_fixture();
        assert!(!m.is_filtered());
        assert_eq!(m.filter_query(), None);
        m.set_filter(Some("  a1 "));
        assert!(m.is_filtered());
        assert_eq!(m.filter_query(), Some("a1"));
        m.set_filter(Some("   "));
        assert!(!m.is_filtered());
        m.set_filter(Some("a1"));
        m.set_filter(None);
        assert!(!m.is_filtered());
    }
}
