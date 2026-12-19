# TreeView Specification

## 1. Overview

The folder tree is handled not by the Win32 native `WC_TREEVIEWW` but by the **tree mode** of [`ItemListView`](../../../../src/presentation/itemviews/item_list_view.rs), the owner-draw unified view shared with the list view. Expanding and selecting nodes is linked to the pane's navigation, and dark mode is supported.

- **Implementation files:** [`src/presentation/itemviews/item_list_view.rs`](../../../../src/presentation/itemviews/item_list_view.rs) (tree mode) and the split submodules under `item_list_view/`
  - [`ports.rs`](../../../../src/presentation/itemviews/item_list_view/ports.rs) — the production implementation of `TreeViewOperation` (each method delegates to the inherent method of the same name)
  - [`node_ops.rs`](../../../../src/presentation/itemviews/item_list_view/node_ops.rs) — the body of the public API on node handles
  - [`dnd.rs`](../../../../src/presentation/itemviews/item_list_view/dnd.rs) — internal drag and drop (#587) / [`inline_edit.rs`](../../../../src/presentation/itemviews/item_list_view/inline_edit.rs) — in-place editing (#1050)
- **Public interface:** the `TreeViewOperation` trait ([`src/presentation/components/specs.rs`](../../../../src/presentation/components/specs.rs))
- **Driving side:** [`tree_controller.rs`](../../../../src/presentation/windows/window_state/tree_controller.rs) / [`treeview_notify_handler.rs`](../../../../src/presentation/windows/treeview_notify_handler.rs) / [`keyboard/handlers/tree_view.rs`](../../../../src/presentation/keyboard/handlers/tree_view.rs) / [`panels/tree_view_panel.rs`](../../../../src/presentation/panels/tree_view_panel.rs) (URL following)

---

## 2. Node identification — stable handles

In place of the native TreeView's `HTREEITEM`, nodes are identified by a **stable node handle** (`usize` = the arena index of [`TreeItemModel`](../../../../src/application/tree_item_model.rs)). The handle does not change even when the display order changes through expanding, collapsing or sorting, so the driving side (`tree_controller`) can safely keep the node→`VirtualPath` mapping and the bookkeeping for asynchronous role resolution (the same placement of responsibility as the stable IDs on the list side).

---

## 3. The `TreeViewOperation` trait (public API)

### Model and roots

| Method | Description |
| --- | --- |
| `set_model(model)` | Replaces the tree model that contains the roots (the view owns it) |
| `root_nodes()` | The handles of the root nodes (in display order). Right after `set_model`, root→`VirtualPath` is registered |
| `insert_root(slot, item)` | Inserts one root at `slot` without rebuilding the tree; the other nodes keep their expansion state (used by the Devices section, #3323) |
| `remove_root(node)` | Removes one root with its descendants without rebuilding the tree; the other nodes keep their expansion state. A selection on or under it has no landing and is cleared (used by the Devices section, #3323) |

### Lazy fetching and incremental update of children

| Method | Description |
| --- | --- |
| `set_children(node, children)` | Attaches the lazily fetched children to `node` and returns the list of child handles |
| `set_children_ordered(node, children)` | The fixed-order version of `set_children` (#656). Attaches **in the order given** and never re-sorts this node's children afterwards |
| `append_child(parent, item)` | Adds one child to the expanded `parent` and returns the handle (existing children are kept) |
| `remove_child(parent, child)` | Removes a child (for the tree diff REMOVED, #549) |
| `update_child(parent, child, item)` | Replaces the source data a child is shown from and re-sorts (for RENAMED, #549. The expansion state and the children are kept) |
| `node_children(node)` | The list of child handles directly under `node` (in display order) |
| `node_text(node)` | The display text of `node` (also holds display names that diverge from the path, such as `gdrive://{id}`) |
| `set_node_text(node, text)` | Replaces the display text of `node` (for re-applying after a locale switch, #1675). It does not recreate the node, so the expansion state, the selection and the scroll position do not move, and no re-sorting happens. Use it **only for nodes whose order does not depend on the name** (section headings = roots, and children attached in a fixed order). Renaming a sibling that is ordered by name is `update_child` |
| `node_parent(node)` | The parent handle (`None` for a root). Used to decide properties that are determined by the section a node belongs to (#1050) |
| `is_node_loaded(node)` | Whether the children have been fetched (the check for whether lazy loading is needed when an unloaded container is expanded) |
| `reset_node_children(node)` | Returns the node to "not expanded, not loaded, no children" (for refreshing a cloud root) |
| `set_natural_sort(natural)` | Applies the switch of natural-order sort (#1357) to the children of all nodes (roots are not re-sorted) |

The order of children by name follows the same rule as the list, and by default compares **runs of digits as numbers** (#1357. `img1 / img2 / img10`). For the rule and the setting, see "Natural-order sort" in [listview.md](listview.md#natural-order-sort-1357). It is deliberately not made switchable separately for the list and the tree — the same folder would look ordered differently in the left pane and in the list. The tree side has no collation key and orders by sequential comparison (`name_sort::natural_cmp`). This is because the number of siblings per parent is small and the gain from a cache is small, and because it was already calling `to_lowercase()` on every comparison (outside the scope of #540).

`set_children_ordered()` exists for the **fixed placement** directly under the section headings (#656). The top level of the tree consists of Home (`home://`. It navigates to the card-style Home view. It has no children, #681), the section headings (`pinned://` / `tag://` / `drives://` / `cloud://` / `sync://` / `wsl://`. For the details of the section pseudo file systems, see [architecture.md](../../architecture.md)) and the standalone shell nodes (Network / Recycle Bin. Expanding a server `\\HOST`, a child of Network, fetches the share list in the background with `ServerShareFileSystem`, #1489, [smb.md](../filesystem/smb.md) §9), and `main_window_initializer::build_tree_roots` attaches the children of the headings, already expanded, at startup. Of these, the 5 sections **Pinned (the registration order in the config, #657), tag (the definition order = the creation order, #1318), cloud (the fixed order SharePoint → OneDrive → Google Drive → Dropbox → Box, #656), synced folder (already fixed in ascending display-name order on the enumeration side, #1508. Rows with the same name get the shortest path fragment that tells them apart appended as ` (…)` before being ordered, #2553) and WSL (already fixed in ascending name order on the enumeration side, #658)** use `set_children_ordered()` so that name sorting does not disturb their order. The drives section uses `set_children()` as usual (ordered by the model's sort criterion = by name by default).

### Expand, select, visible

| Method | Description |
| --- | --- |
| `expand_node(node)` / `collapse_node(node)` | Programmatic expand / collapse |
| `collapse_all_nodes()` | Collapses all nodes (#1752). It has no default implementation — with a no-op default, a view whose implementer forgot to implement it would still compile and pass the tests while collapsing nothing |
| `is_node_expanded(node)` | Whether it is currently expanded (for collecting the targets of tree watching, #537) |
| `is_node_visible(node)` | Whether it exists on the visible tree (= all ancestors are expanded). **A structural check that does not change even while filtering (#1447) is active** — because tree watching and saving the expansion state use it |
| `set_tree_filter(query)` / `tree_filter_active()` | Sets the tree filter (#1447) (`None` / empty clears it) / whether filtering is active. See the "Tree filtering" section below |
| `select_node(node)` | Selects only that node, focuses it and scrolls it into view (sends neither the selection-change notification nor the visible-range-change notification) |
| `selected_node()` | The node handle currently selected by the user |
| `node_at_point(screen_x, screen_y)` | The node handle under the **screen** coordinates (#1742). `None` for the margin. Used to decide the target of the right-click menu — `WM_CONTEXTMENU` carries screen coordinates, so the conversion is gathered here. The selected node cannot stand in for it (`WM_RBUTTONDOWN` moves the selection only when the hit test hits, so a right-click in the margin would target the selected node in a distant place) |
| `navigate_to_edge(to_end, extend)` | Moves the focus to the first / last node (`Ctrl+Home` / `Ctrl+End` etc., #1390). The tree has single selection, so `extend` is ignored. **The convention is to implement it asynchronously (`PostMessage` to its own window)** — the caller's command handler may call it while `WindowState` is borrowed, and running it synchronously would make the parent notification (`ILVN_*`) re-enter the same borrow. It goes through the same route as a real key press, so the caller does not need to call `update_roles_viewport` again |
| `take_pending_expand()` | Takes out the nodes that were expanded and are waiting for their children to be fetched (when `ILVN_EXPAND_NEEDED` is received) |
| `take_pending_middle_click_node()` | Takes out the node handle that was middle-clicked (clears it once taken, #1418. When `ILVN_MIDDLE_CLICK` is received). `None` for a view that does not support it |
| `take_pending_modifier_click_node()` | Takes out the node handle that was left-clicked with a modifier key and its intent (`ModifierClickAction`) (clears it once taken, #1468. When `ILVN_TREE_MODIFIER_CLICK` is received). `None` for a view that does not support it |
| `visible_nodes()` | The list of node handles currently **inside the viewport (scroll range)** (the collection of targets for role resolution). Rows outside the window are not included even if they are on the visible tree |
| `viewport_range()` | The half-open interval of visible display-order indexes (the same form as on the list side. Role resolution for the tree uses `visible_nodes()`, which does not depend on the display order) |

### Inline rename (#1050)

| Method | Description |
| --- | --- |
| `begin_inline_rename_node(node)` | Overlays an `EDIT` on the name cell of `node` and starts in-place editing. `true` if it could start |
| `take_pending_rename_node()` | Takes out the committed `(node handle, new name)` (when `ILVN_RENAME_COMMIT` is received) |

The key point is that the commit is **returned by node handle, not by display index**. If a tree diff (#549) or lazy loading runs during editing, the display order moves, but the handle does not change, so a different node is never renamed. Operations that move the display order (expand / collapse, adding / removing / updating children) close the edit.

Whether a node may be renamed is decided not by the view but by the driving side (`tree_controller::renamable_selected_tree_node`). The tree mixes pseudo nodes with the real directories, and none of them can be renamed.

| Rejected target | Check |
| --- | --- |
| Section headings (`pinned://` / `tag://` / `drives://` / `cloud://` / `sync://` / `wsl://`) and cloud pseudo roots | The node itself is a pseudo root, or a root node |
| Drives (`C:\`), cloud service roots (`gdrive://root` etc.) and WSL distributions (`\\wsl.localhost\Ubuntu`) | `VirtualPath::parent()` is a section heading (#656 / #658) |
| Pinned items | The **parent on the tree** is `pinned://` (they hold the path of a real folder, so the path alone cannot tell them apart) |
| Synced folder items (#1508) | The **parent on the tree** is `sync://` (like pinned items, they hold the path of a real folder) |
| Tag items (`tag://{id}`, #1318) | The node itself is the location of a synthetic view (it has no entity) |
| Recycle Bin and Network (shell namespace) / inside an archive / search results | `is_shell()` / `is_in_archive()` / `is_search()` |

When rejected, it **does nothing** (not only does in-place editing not start with `F2`, but the rename dialog does not open either). The same check is also passed by the dialog route of `R` (`IDM_EDIT_RENAME`) and by batch rename (`IDM_BATCH_RENAME`, menu bar / `[keybindings]`), so the target never differs depending on the entry point. The gatekeeper is not at these entry points but at the merge point that decides the target and the FS (`FileOperationController::rename_target`) — putting it at each entry point produces "it is on `R` but not on batch rename" (#2129). In particular, a pinned item holds the path of a real folder, so unless the dialog side is blocked, the folder a pin refers to could itself be renamed.

The Rename and Batch Rename commands in the menu bar, the command bar and the palette are also grayed out for the nodes rejected by the table above (they are removed from the candidates in the palette, #2461). When the tree has focus, `target_writable` is always true (the node's FS is not looked up on the hot path), so without this they would be pressable yet do nothing. The input is `CommandContext::unrenamable_tree_target`, which is one predicate, the same as the merge point's refusal, `FileOperationController::unrenamable_tree_selection` (`renamable_selected_tree_node` is `None`). It looks only at the structure and the shape of the path, so it can be evaluated every time the selection moves. Key operations (`R` and `F2`) arrive regardless of the grayed-out state and, as before, do nothing.

**Deletion** is also out of scope for synced folder items (#1508). Deleting a pinned item is redirected to unpinning (#1755), but a synced folder item has no registration to remove, and its entity is the root of a sync client. Deleting it here would delete everything on the cloud side through the sync, so that a user who is used to "Delete = remove from the list" in the Pinned section does not reach the entity when pressing it, `handle_delete_selection` and the entry of conditional delete refuse it and show a message (the check is `TreeController::is_synced_section_node`, a structural check). The same folder appearing in the real hierarchy (drive → `C:` → …) can still be deleted as before.

A row when `sync://` is opened in the list is handled the same way (#2440). The rows form a cross-FS aggregated listing (`is_cross_fs_listing`) and **look up the local FS per row**, so copying (to the opposite pane, drag and drop, copy to the clipboard (`clipboard-copy`) → paste) works. In exchange, the "accidental refusal" that relied on the current FS being read-only no longer works, so the gatekeeper is stated explicitly. The check is one for the tree and the list (`FileOperationController::synced_root_selection`: a synced-section node of the tree, or the list has focus and the current location is `sync://`). How the synced folders are detected, and why they are protected, is in [Synced Folders](../filesystem/synced_folders.md); this section keeps the per-operation handling.

| Operation | Handling |
|---|---|
| Delete, permanently delete, conditional delete | Refused (message) |
| Move (menu, key, bookmark. It is also placed defensively in Move to New Folder, but a `sync://` listing has a read-only current location and creation itself is refused, and the tree does not offer it, so it is unreachable) | Refused (message / toast) |
| Cut to the clipboard (`clipboard-cut`) | Refused (toast) |
| Drag and drop | Without a modifier key, the default is **copy** (it does not become a move even on the same volume). An explicit move with Shift gets the not-allowed cursor |
| Rename (`R`, `F2`, batch) | Refused (toast. `RenameRefusal::SyncedRow`) |
| Drag to the outside (Explorer) | Provided (#2447). The OLE drag starts allowing only copy and link (`drag_source::file_drag_ok_effects`), so on NextFiler's own drop targets the default is copy and a Shift move gets the not-allowed cursor (the behavior on the drop-target side such as Explorer is up to each application, within what the permission allows). Even if a drop target breaks the convention and answers move, the source is not deleted. When OLE cannot carry it (synced folders with different parents were selected together, or a synced node of the tree was grabbed but the active pane is non-local such as a cloud), it cannot be carried to the outside; a left drag becomes the manual internal drag and drop (with the gatekeeper above), and a right drag starts nothing |
| The shell's "More" menu | Not provided. The shell menu has the delete and cut verbs |

In the menu bar, the command bar and the palette, the commands that hit the refusals above (the various moves, delete, permanently delete, conditional delete, cut to the clipboard, and move to a bookmark / hierarchy menu) are grayed out (removed from the candidates in the palette) — so as not to create a state that can be pressed yet is refused (#2449). The input of the decision is `CommandContext::synced_root_target`, which is the gatekeeper above, `synced_root_selection`, itself. In the tree `target_writable` is always true (the node's FS is not looked up on the hot path), so this input, a structural check that does not look at the FS, blocks them. The structural check (`is_synced_section_node`) only looks up the node's parent once, matches it against the heading, and checks whether the node is still among the children (a small number) of that heading, which is light enough to pay every time the selection moves. Key operations (Delete etc.) arrive regardless of the grayed-out state, and the gatekeeper refuses them with a message. The same folder in the real hierarchy and the nodes of the Pinned section (delete = unpin) stay enabled. Move, Cut to Clipboard, Delete and Rename in the list's right-click menu are also grayed out, looked up from the same registry (excluding `sync://` from `rows_resolve_own_fs`). The tree's right-click menu has no move or delete items to begin with.

Only when **in-place editing could not be started** for the target node (for example it is not visible because of a collapsed parent), it falls back to the same dialog route as `R`. Submitting the rename job after the commit and registering Undo are shared with the dialog route (`submit_single_rename`), and the FS is **resolved from the node's path** (because the tree can point to a place different from the active pane).

### Icons and theme

| Method | Description |
| --- | --- |
| `apply_resolved_icon_for_node(node, icon)` | Reflects the resolved real icon (`IconRef` = index + the shell's overlay index, #898) (when role resolution completes) |
| `add_custom_icon(icon)` | Adds an `HICON` to the custom image list and returns the iIcon (-1 on failure) |
| `custom_icon_from_svg(res_id, tint)` | Rasterizes an SVG resource, registers it as a custom icon and returns the iIcon (#656, -1 on failure). `tint: Option<u32>` is `0xRRGGBB`, and `None` keeps the original color (#1771. The icon color of tag nodes etc.) |
| `apply_accessible_name()` | Re-applies the name for assistive technology in the current locale (#1667). The default is a no-op |
| `apply_theme(theme, font)` | Applies the theme (dark mode support). `font` is an argument common to the trait; tree mode does not use it, and the font is derived from `Theme` |

The resolved values are held by `TreeItemModel` keyed by the node handle, and `data()` applies them to the provisional icon with priority. The shell's overlays (the shortcut arrow, junctions, etc.) are drawn through the same route as the details view (see ["Asynchronous icon resolution" in listview.md](listview.md#asynchronous-icon-resolution)). Custom (SVG) icons get no overlay.

Custom icons are held in an **image list separate from the system image list**, and `CUSTOM_ICON_BASE` is added to the returned iIcon so that at draw time it can be told which list it belongs to. This is because, if the system image list were duplicated, the index of a new file type registered with the shell after the duplication would be out of range, and the rows of that type would be drawn blank (#656 review).

`custom_icon_from_svg()` is used for the brand icons of the section headings, the cloud service roots and the pinned items that point to a service (#656 / #657). The same resource ID is cached in the view and registered only once, so redisplaying `cloud://` or rebuilding the tree does not make the image list grow without bound. Failures (-1) are cached too. SVGs are rasterized by `presentation/image_loader`.

### Internal drag and drop (#587)

| Method | Description |
| --- | --- |
| `node_at(x, y)` | The tree node handle at the client coordinates (`None` if there is no node). Used to resolve the drop target |
| `node_half_at(x, y)` | `(display index, node handle, whether it is the lower half of the row)` at the client coordinates (#1899). Used for reordering pins by dropping between rows |
| `move_child(parent, child, slot)` | Moves the child `child` of `parent` to before the `slot`-th position (#1899). It does not recreate the node, so the expansion state and the descendants remain |
| `take_pending_drop()` | Takes out the committed `PendingDrop` (the `HWND` of the destination view, the client coordinates **of that destination view**, and the operation kind decided by the modifier keys) (when `ILVN_DROP` is received) |

The view that is the drag **source** sends `ILVN_DROP` when the drop is committed, and the driving side picks up the committed information from the notifying view with `take_pending_drop()` (`treeview_notify_handler` if the tree is the source, `listview_notify_handler` if the list is the source). The destination is decided by the `target` HWND inside it, so both directions, tree→list and list→tree, are handled through the same route. When the destination is the tree, `FileOperationController::resolve_drop_target` looks up the node under the cursor with `node_at()` and resolves the destination directory and the destination FS from the `VirtualPath` in `item_map` (for the list, the folder itself if it is a folder row, and the current directory if it is a file row or the margin).

#### Reordering within the Pinned section (#1899)

A drag that grabs a **pin row directly under** the Pinned section (`pinned://`) becomes a **reorder**, not a transfer, within the same section. This is because a pin is a registration record and not the folder it refers to, the same vocabulary as `Delete` on a pin node of the tree being the removal of the pin (#1755). The upper half of a row means "before that row" and the lower half "after that row", and no "transfer to that folder" zone is made in the middle of the row — making the middle a transfer would structurally leave the accident where a drop meant as a reorder turns into a move of the real folder. Moving the entity can be done from the list pane.

The return value of `resolve_drop_target`, `ResolvedDrop`, carries this distinction (assigning to a tag node, #1770, is the third arm of the same enumeration), and the 4 places of the allowed/not-allowed cursor and the submission (`drop_effect_at` / `external_drop_effect_at` / `handle_internal_drop` / `handle_external_drop`) receive it with an exhaustive match. The form of lining up 4 leading guards is not used because, when an entry point is added, only one side gets left behind.

The destination alone is not enough for the decision. **A drag of a local pin is an OLE drag of `CF_HDROP`** (`SHDoDragDrop`), so it cannot be told apart by the data alone from a drag that brought the same folder from Explorer. So `UiState::pinned_drag_source` records at the drag start that "a pin of the tree was grabbed" (`arm_pinned_drag`), and it is **always closed at the end of the drag** (for OLE, when it returns from the modal loop; for the manual internal drag and drop, `finish_drag` / `cancel_drag`). If the closing is missed, an external drag with a pin still selected turns into a reorder. A right-button drag is not armed — it shows the copy / move / shortcut menu on drop, but those 3 choices do not exist for a reorder.

The hover target is decided not by the vpath but by the **structure** (`TreeController::is_pinned_section_node`). What the `item_map` of a pin node holds is the real vpath of the target, so if the same folder also appears in the real hierarchy, the URL alone cannot tell them apart.

The **children inside** an expanded pin (nodes of real folders) are not targets of reordering, but they are **not made transfer destinations either**. While a pin is being grabbed, `resolve_drop_target` refuses the rows for which `TreeController::is_within_pinned_section` is true — the heading, the pin rows and all descendants of an expanded pin (the cursor becomes not-allowed, and nothing happens when released). If this were let through, merely releasing the finger while carrying it up or down across an expanded pin would make **the folder the grabbed pin refers to move into that child folder**, and the convention "within the section only a reorder happens" would break only while a pin is expanded. It does not apply to drags that are not armed (files from outside), so a transfer into a child folder of a pin can be done as before.

The insertion position is the `slot` counted in the order of `PinnedFolderManager` (before the `slot`-th; the end if equal to the count), and `PinnedFolderManager::reorder` / `TreeItemModel::move_child` both accept it as the "order before removal". The drawing of the insertion line (`DropHighlight::Insertion`) also goes through the same predicate (`pinned_insertion_row`), so the position where the line appears and the position it actually goes into never differ. While the insertion line is shown, spring expansion is stopped — if the hovered pin were expanded, the rows would shift under the cursor and the intended position could not be hit.

The cleanup (saving the config immediately, the jump list, the tree diff, and following in the `pinned://` listing and Home) shares one place with adding and removing pins (`file_operation_controller::pin::reorder_pin`). The tree does not rebuild everything and moves only the order with `move_child` — a pin can be expanded and has children, so rebuilding the whole section would collapse everything below the expanded pins.

#### Dropping onto a tag node assigns the tag (#1770)

Dropping items onto a tag node (`tag://{id}`, #1318) in the "tag" section of the tree is neither a transfer nor a reorder, but the **assignment** of that tag. `resolve_drop_target` returns it as the third arm of `ResolvedDrop`, `TagAssign(TagId)`, and the same 4 places of the allowed/not-allowed cursor and the submission (`drop_effect_at` / `external_drop_effect_at` / `handle_internal_drop` / `handle_external_drop`. The body of the submission of an external drop is received by `plan_external_drop`, called from `handle_external_drop`) receive it with an exhaustive match. The allowed/not-allowed cursor is always Link (when at least one key can be derived), and the Ctrl / Shift modifier keys are not looked at.

The heading row of the section (`tag://` itself, `is_tag_root`) returns `None` because it is not decided which tag to attach to, and is not made a destination.

Even for a drag armed within the Pinned section (#1899), if the drop target is outside the section the reorder constraint (`is_within_pinned_section`) does not apply, and dropping onto a tag node is an ordinary assignment — **what gets the tag is the folder the pin refers to**, not the pin record itself.

On the route where a right-button drag shows the drop-time menu (copy / move / create shortcut), `drop_assigns_tag` decides the destination first, and if true it assigns directly without showing the menu. For the details of the assignment itself, such as deriving and confirming the identity key of the assigned target and the absence of history, see [tags.md, dropping onto the tag node in the tree](tags.md#drag-and-drop-onto-a-tag-node-in-the-tree-1770).

The wheel scrolls the tree by the same rule as the list (the Windows "lines to scroll" setting, one row per line, capped at one page; Ctrl+wheel is plain scrolling here and keeps 3 rows regardless of the setting): see [listview.md, Scrolling](listview.md#scrolling-1661).

Auto-scroll at the edge of the view during a drag, and spring loading at 700ms of dwelling on a folder (auto-expansion for the tree, #590 / screen transition for the list, #902), are closed within the view side. The tree does not send `ILVN_SPRING_NAVIGATE` and is completed by expansion alone. For details, see [spring loading in listview.md](listview.md#spring-loading-590--902).

`get_handle()` / `set_focus()` / `invalidate()` / `set_visible()` are also provided. The position and size are given by `windows/main_window_layout.rs` passing `get_handle()` to `DeferWindowPos` (the view-side `resize()` was removed in #1194).

---

## 4. Notifications from the view to the driving side

The tree sends not the native TreeView's `TVN_*` / `NM_*` but `ItemListView`'s own `WM_NOTIFY` notification codes `ILVN_*` to the parent (#480 Phase G-3). `treeview_notify_handler` receives the following 10 kinds.

| Notification | Handling on receipt |
| --- | --- |
| `ILVN_TREE_SELECTION_CHANGED` | Navigate to the selected node (for a cloud root that is not signed in, only the sign-in confirmation) |
| `ILVN_EXPAND_NEEDED` | Lazily populate the children of an unloaded node |
| `ILVN_TREE_EXPANSION_CHANGED` | Re-follow the tree watching (#537) + submit role resolution of the visible nodes (#1104) |
| `ILVN_VIEWPORT_CHANGED` | Submit role resolution of the visible nodes, and cancel in-flight work outside the range |
| `ILVN_GOT_FOCUS` | Record the last focused pane as the tree, and recompute whether the commands are enabled |
| `ILVN_DROP` | Commit of the internal drag and drop (#587) |
| `ILVN_RENAME_COMMIT` | Commit of the in-place edit (#1050) |
| `ILVN_MIDDLE_CLICK` | Open the middle-clicked node in a new background tab (#1418) |
| `ILVN_TREE_MODIFIER_CLICK` | Where a click with a modifier key goes (#1468. "Modifier-key clicks" below) |
| `ILVN_BACKSPACE` | Move to the parent of the selected node (#656. Based on the selected node, not on `current_path`) |

Programmatic `select_node()` / `expand_node()` / `collapse_node()` do not send notifications (to prevent a navigation loop). Accordingly, how to follow changes of the visible set is the responsibility of the driving side, as in the table for #1104 below.

### Modifier-key clicks (#1468)

For a tree node, **where it is opened** changes depending on how it is pressed.

| How pressed | Where it opens | Merge point |
| --- | --- | --- |
| Left click | The active pane (ordinary navigation) | `ILVN_TREE_SELECTION_CHANGED` |
| `Alt` + left click | A new background tab of the active pane | `tab_ops::open_path_in_background_tab` |
| Middle click (#1418) | Same as above | Same as above |
| `Ctrl` + left click | The other pane (if shown as a single pane, it is first made 2 panes and then opened, #1496) | `NavigationController::open_path_in_other_pane` |

**A click with a modifier key does not move the selection.** Following the same convention as the middle click, it can be sent any number of times with the highlight left in place. So the target is not the selected node but **the node that was pressed**, which the view remembers and hands over (looking it up from the selection would open a place that was not pressed).

The granularity of the decision is the **whole row**, matching the middle click. Even over the expand toggle ▶, "open" takes priority and it does not expand / collapse. Only a left click without a modifier key looks at the glyph area (`input::click_in_expander`). The middle click of #1418 already behaves the same way (a new tab opens even over the glyph), so the modifier-key side is not given a different rule.

The decision is in one place, the view-side pure function `modifier_click_action(ctrl, alt)`. **A simultaneous press of `Ctrl` and `Alt` is not intercepted** — whichever were given priority would be a misfire for one group of users, so it is taken only when the intent is settled, and an ambiguous press falls through to an ordinary click. `Shift` is not looked at (the tree has no range selection, so the meaning is not changed).

**It is inserted after the drag-and-drop decision.** `Ctrl` + drag is the shell's standard "copy" modifier, and the `DragDetect` of `WM_LBUTTONDOWN` picks up the threshold being exceeded and enters drag and drop. If the decision were moved earlier, a `Ctrl` + drag from the tree would turn into "open in the other pane" and copying could not be started. What falls down to here is only the case released below the threshold = it was a click. `Alt` is not carried in the `MK_*` of `wparam` (only `MK_CONTROL` / `MK_SHIFT` and the buttons), so it is read with `GetKeyState(VK_MENU)`.

The list and the grid have no such branch. There, `Ctrl` + click is a selection toggle (multiple selection), and the tree has none (`input::handle_click` discards `ctrl` / `shift` in the tree branch), so **the modifier keys are free only in the tree**.

**Every way of pressing has a counterpart in the right-click menu** — "Open in New Tab" (#1418) and "Open in Other Pane" (#1496). Modifier keys cannot be seen on the screen, so without a counterpart the feature itself would not be known to exist. The merge point is the same too, so only the way of pressing differs and the result is identical.

### Right-click menu

A right-click rises to the parent as `WM_CONTEXTMENU`, and `MainWindowActions::show_tree_context_menu` builds it (the branch for when it was in none of the list's panes). **The target is the node that was pressed**, and it is decided in one place, `context_menu_target` (#1742). This function is shared with the list (#1753. The rule is of the same type, so splitting it would leave room for fixing only one side).

| Origin | `lparam` | Target | Position |
| --- | --- | --- | --- |
| Mouse | The pressed point (screen coordinates) | The hit test of `node_at_point`. **If it is a margin with no node, `None` = the margin menu** (#1752) | The pressed point |
| Keyboard (`Shift+F10`) | `(-1, -1)` | The selected node (the margin menu if there is none) | The current cursor position |

**The selected node cannot stand in for it.** `WM_RBUTTONDOWN` moves the selection only when the hit test hits (`hit_test` is `None` below the last row. `hit_test_below_last_row_is_none` of `layouter` prescribes it), so right-clicking the margin opens a menu for **the selected node in a distant place**. When it was only "Open in New Tab" of #1418, a mistaken operation was minor, but once the user's external commands were placed on the same menu in #1735, it became a route where **an external process is launched on a folder that was not pressed**. It is the same decision as the list splitting item / margin by "whether there is a row under the pressed point" (#884, [listview spec](listview.md#right-click-branching)).

What is carried in `lparam` is the **pressed point**, not the release position. The route that passes through the pending right-button drag (#590) and is released below the threshold sends `WM_CONTEXTMENU` on its own, but there too it carries the press point (the coordinates remembered in `ViewState.dnd.rdrag`). If this were the release position, the selected row would be the pressed row but the contents of the menu would be those of the row at the release position, and **within the same menu the target of "user commands" and the target of "Open in New Tab" would split** (it happens when you press near a row boundary, move a few px and release; if the release position is the margin, the menu does not appear at all).

**A right press with mouse gestures (#1436) enabled goes through the same merge point.** A right press in the margin (and over a node too if `[mouse_gestures] on_items = "gesture"`) goes to tracking the direction sequence, and only when it is released without any stroke being completed, it shows the menu at the press point via `open_context_menu_at_press`, the same as the pending right drag. If it moved by one or more strokes and a command is assigned, it ends with just posting `WM_COMMAND` and no menu appears, and if nothing is assigned nothing happens. For details, see [settings spec 1.34](../operations/configuration.md#134-mouse-gestures-mouse_gestures).

**Only the keyboard origin falls back to the selected node** because the key press and the cursor position are unrelated. If this were aligned with the hit test, another hole would open: "`Shift+F10` does not work while the cursor happens to be in the margin" (`Shift+F10` arrives as `WM_SYSKEYDOWN`, and if unassigned `key_event_filter` defers to the default handling, and `DefWindowProc` produces `WM_CONTEXTMENU`).

#### On a node (item menu)

| Item | Condition for appearing |
| --- | --- |
| Open in New Tab (#1418) | Always. The tree holds a confirmed `VirtualPath` in `item_map`, so there is no kind that cannot be offered |
| Open in Other Pane (#1496) | Always. It is the second item that opens the same node in another place, so it is lined up directly under New Tab. If there is one pane, a second one is created at execution time ([command spec](../operations/commands.md#open-in-the-other-pane)) |
| Remove Pin | A node directly under the `pinned://` section (decided not by the vpath but by the **structure** — so that it can be told apart even if a cloud service root is pinned) |
| Manage Cloud Connections | The root of any cloud service — SharePoint, OneDrive, Google Drive, Dropbox, Box or pCloud (`is_cloud_root_vpath`, which asks the scheme registry, #2948); not a folder below it, and not a root pinned under `pinned://` (Remove Pin takes that place). See the [dialog specification](dialogs/cloud_connections.md) |
| Unmount Drive (#1414) | When it is a drive row directly under the `drives://` section and that letter was set up with `subst` (`dos_device::subst_target`). **It is checked before the eject decision** (even if the underlying entity is removable, no eject is offered on a subst row). When chosen, it carries the pressed node's letter with `AppMessage::UnmountDriveRequested` (the reason for not using `WM_COMMAND` is the same as for eject) |
| Safely Remove Drive (#1495) | When it is a drive row directly under the `drives://` section (decided by the **structure**. Not offered for a pinned `E:\`) and that root is removable (reading a cache decided by a background thread). When chosen, it carries the pressed node's drive with `AppMessage::EjectDriveRequested` (`WM_COMMAND` is not used because it would target the active pane's current drive) |
| User commands (#1735) | Registrations that have `context_menus = ["tree"]` in `[[user_commands]]`. After a separator, they are lined up flat at the end |

The listing convention for user commands is the same as on the list side (#1440, [listview spec](listview.md#listing-user-commands-1440)), and the only difference is the **target of the macros**. From the tree, `$F` / `$N` / `$D` / `$MF` are filled in from the pressed node. The node and the settings snapshot are carried in the `data` of `PopupRequest` until the selection is committed, and the id of the dynamic band is launched on the spot without flowing into `WM_COMMAND` — because `WM_COMMAND` can carry only the id, and if the receiving side re-read the settings, **a different external process that was reordered during the time the menu was open** would be launched. The targets of the macros from the tree are tabulated in the [user command specification §5.4](../operations/user_commands.md#54-launching-from-the-tree-or-a-tab).

#### Margin (background menu, #1752)

All 4 above take a node as their target, so none of them holds in the margin. So it is swapped for a separate menu that lines up **only items that do not depend on the location**. Explorer too shows only display options that do not depend on the selected node in the margin of the navigation pane (measured on 2026-08-17), and the way of splitting is the same.

| Item | Command name | Behavior |
| --- | --- | --- |
| Expand to Current Folder | `tree-reveal-current` | Realigns the expansion and selection of the tree to the active pane's current location. **Also opens the section headings** |
| Collapse All | `tree-collapse-all` | Collapses from the roots down to the grandchildren. The collapse of the section headings is put in `collapsed_tree_sections` when saving, and the node expansion makes `expanded_tree_nodes` empty (#659 / #1456) |
| Collapse All But Current Folder | `tree-collapse-others` | A composition of the above 2 (#1468). It collapses and then reopens down to the current location, so only the branch leading to the current location remains |

"Expand to Current Folder" is `TreeController::reveal_current_path`, and it differs from `sync_tree_with_current_path` of URL following **only in whether the section headings are opened** (the implementation is a single one, switched by `SectionExpansion`). The following side does not touch the sections so as not to overwrite the collapse setting at every navigation (#659), but this operation was pressed by the user for exactly that, so it opens them. **Without this split it would not pair with "Collapse All"** — in the real application, calling the following side right after collapsing put the expansion mark on the ancestors `C:\` / `C:\Windows`, but `drives://` stayed collapsed, and nothing happened on the screen (the `nMax` of the tree's vertical scroll stayed at 240).

"Collapse All But Current Folder" (#1468, the equivalent of Directory Opus's Collapse) is `TreeController::collapse_to_current_path`, and it **collapses everything and then reopens down to the current location**. Collapsing does not discard the children (`TreeItemModel::collapse_all` drops only the visible state), so the reopening finishes synchronously for branches that are already loaded. The "branches not to collapse" are not counted again separately because `reveal_current_path` already has the enumeration of the ancestor chain, the handling of the section headings and the retry of asynchronous loading, and holding them twice would split the same rule into 2 places. The cleanup (re-following the watching and submitting role resolution) collapses the view directly and leaves it to the end of `reveal_current_path` exactly once — `collapse_all_nodes` (on the controller side) calls `on_tree_expansion_changed` itself, so going through it would run the same cleanup twice.

The reason only the above 2 could be ported from Explorer is that **NextFiler has not a single per-section display toggle**. Looking for what corresponds to Explorer's "Show This PC" and "Show Network": drives / Network / Recycle Bin are displayed unconditionally, `cloud://`, `sync://` and `wsl://` are automatically decided as "do not show the heading itself if the children are empty", and only `tags` has a setting, but that is a switch for **the tag feature itself** (both the badge on rows and the tag column disappear) and is not a display toggle of the tree.

**Every item is registered in the command registry** (`tree-reveal-current` / `tree-collapse-all` / `tree-collapse-others`). If the origin were only this menu, it would become an item that can never be opened when the tree is filled with rows and has no margin (the same type as #1530). If registered, it can be reached from the command palette and from `[keybindings]`. No default key binding is given (the decision of #1379).

**While the tree is hidden, these commands do nothing** (#2742. `tree-filter` / `toggle-tree-lock` too). They do not appear in the menu and the palette, and if they are in `steps`, the sequence is stopped by the check just before execution and a "not available now" toast appears. When pressed through a key binding, they do nothing without notifying. The registry's `enabled: is_tree_visible` takes effect only for the **display** in the menu and palette and the check just before executing `steps`, and execution from a key binding does not look at the availability, so one gatekeeper is placed at the merge point of `WM_COMMAND` (`CommandHandler::handle`) and it blocks with the table `TREE_VISIBLE_COMMANDS`. Without blocking, the expansion state of the hidden tree would silently change and be saved to `expanded_tree_nodes`, and filtering would let keystrokes be absorbed into an invisible input field. It is not made a general-purpose gate that evaluates `enabled` at execution time because that would change the executability of all commands and drag in predicates that read fields `command_context` does not fill (#1468). A mismatch between the table and the registry is watched by `tree_visible_gate_matches_the_registry`.

**The band of `[[user_commands]]` is not lined up here.** If "tree background" were added to `context_menus`, there would be no node to be the macro target, so it could only point at the active pane (= a place different from where it was pressed), and an external process would be launched with `$F` / `$D` still pointing at a folder that was not pressed — this would open in the opposite direction the hole closed in #1742. The `background` scope of the list can be treated the same way because there the "folder being viewed" is a natural target. The convention of listing only registrations that do not use macros is not adopted either (the decision would split into 2 places from #1440's "do not look at whether it can be launched at listing time; the toast says the reason at execution time").

---

## 5. Asynchronous expansion flow

1. The user expands a container node → the view holds the node waiting for expansion and notifies `ILVN_EXPAND_NEEDED`.
2. `treeview_notify_handler` → `tree_controller` gets the target node with `take_pending_expand()`, resolves the `VirtualPath` from `item_map`, and submits an enumeration job to the **Concurrent lane** of `JobManager` (`request_tree_expansion(…, ExpansionTarget::TreeNode(node), …)`). If a preceding job remains for the same node, it is canceled, and `in_flight_expansions` is overwritten with the new `JobId`.
3. After the fetch completes, `AppMessage::TreeExpandComplete` is notified to the parent window with `post_app_message` (`PostMessageW` of `WM_APP_DISPATCH`).
4. The receiving side routes the destination by `ExpansionTarget`, and for `TreeNode`, `handle_tree_expansion_complete` matches the `JobId`, discards stale completions, and attaches the children with `set_children()`.

This job is also used by the breadcrumb chevron flyout (#825) (destination `ExpansionTarget::BreadcrumbFlyout`). The contents of the enumeration (folders only, hidden items and the always-hidden patterns (#1457) as per the settings, ordered by name) are common, and only the destination of the result differs.

When a node is selected, the node handle is taken with `selected_node()` / the selection-change notification (`ILVN_TREE_SELECTION_CHANGED`), the `VirtualPath` is looked up from `item_map`, and it is linked to the pane's navigation by `NavigationController::navigate_to_path()`. Because the values of `item_map` are used directly, display names that diverge from the path (`gdrive://{id}` etc.) are kept as they are.

A pinned connection-type folder (SFTP / FTP / WebDAV / S3 / Seafile / MEGA, #3327) — these reach the tree only as pins and their descendants — resolves its file system through the active pane's router, as the breadcrumb flyout does, and lists the server-side path. The resolution does not communicate: with saved credentials it builds the file system lazily and the listing job connects in the background. When the connection is not registered (or its credentials were not saved), nothing is submitted and **no dialog is shown**; a failed listing (server down, dropped connection, failed authentication, changed host key) likewise leaves the node unloaded. In both cases the node is collapsed back (`collapse_to_unloaded`), so the arrow points right again instead of an expanded node with no children, and the next expansion lists it again (a WPD device also stays unloaded, #3326, but is not collapsed). The reason goes only to the log, except for the device guidance (`DeviceUnresponsive` / `DeviceBusy` / `DeviceNotConnected` / `DeviceStorageUnavailable`: a locked, jammed, busy or unplugged device, or one whose storage is not visible, #3341), which is also shown as a toast when the user expanded the node with ▶ / → (#3330; a load that follows the list's location is not, since the list announces its own failure) — such an expansion does not select the node, so the list never shows it, and a locked phone otherwise ended its two-minute wait with nothing visible. Such an expansion on a device that has not answered after 5 seconds also shows the "waiting" toast ([WPD](../filesystem/wpd.md) §10). The children are built from the parent with the row's path (`sibling_from_fs_path`, the rule of a list row), which keeps the scheme and the Seafile / MEGA segments that differ from the display name, and the listing filter is the one saved for the folder's own location.

The recursive watching of the local tree (#537) detects external changes for the nodes that are "on the visible tree and expanded", and re-fetches the relevant node with `AppMessage::TreeFsChanged`.

### When to submit icon resolution (#1104)

Replacing the provisional icon (the folder icon derived from `file_type`) with the real icon is submitted by `TreeController::submit_role_resolves_for_visible_tree_nodes`, in units of the **unresolved nodes that are in the viewport**. The `ILVN_VIEWPORT_CHANGED` that the view sends to the parent is only for the user's scrolling and resizing, so **after any other operation that changes the visible set, the driving side must call it explicitly**.

| Operation that changes the visible set | Where it is submitted |
| --- | --- |
| The user's scroll / resize | The `ILVN_VIEWPORT_CHANGED` notification |
| Expand / collapse (re-expanding a loaded node, rows moving up on collapse) | The `ILVN_TREE_EXPANSION_CHANGED` notification |
| Attaching the children of a lazy populate | `handle_tree_expansion_complete` |
| Navigation following (expanding the ancestors + the scroll of `select_node`) | `sync_tree_with_current_path` |
| Insertion / removal by the watch diff, `refresh_tree_path`, adding / removing drives / pins | On completion of each operation |

If only the children that are "directly under the parent and visible at the time of the call" are submitted, rows that appear later in the same operation by scrolling, or rows that move up because other rows were added or removed, remain with the provisional icon (#1104).

---

## 6. Dependencies

| Dependency | Use |
| --- | --- |
| `application/tree_item_model.rs` | The display data model of the tree (arena) |
| `application/roles_updater.rs` | Asynchronous role (icon etc.) resolution of the visible nodes |
| `application/job_manager.rs` | Submitting and canceling lazy expansion (Concurrent lane) and role resolution jobs |
| `presentation/theme` / `presentation/dark_mode` | Colors, DPI, dark mode |
| `presentation/icon_helper` | Shell icon retrieval, and the single source of the section heading icons |
| `presentation/image_loader` | Rasterizes the section heading / cloud brand SVGs into `HICON` (#656) |

---

## 7. Resource management

- The view's `HWND` is destroyed automatically when the parent window is destroyed.
- The custom-icon image list (the self-created one used by `custom_icon_from_svg()` / `add_custom_icon()`) is destroyed with `ImageList_Destroy` on teardown. The system-shared image list is not destroyed.
- Bookkeeping such as the node→`VirtualPath` mapping is kept by the driving side (`tree_controller`) keyed by the stable handle. Before replacing children, `clear_tree_subtree_state()` cleans up the registrations of the descendants and the in-flight jobs, so that a stale "resolved" flag is not carried over to a new node.

## Hidden sections (#2999)

The top-level sections can be hidden one by one with `window.hidden_tree_sections` (the pseudo root
paths of `scheme_registry::section_specs()`; set in "View › Layout"). A hidden section gets no heading
and no node, and its enumeration is skipped (except Devices, whose PnP enumeration
stays as the origin of the plug/unplug diff that tabs follow, #2758). Network and Recycle Bin are shell nodes and cannot be
hidden. Hiding affects only the tree: navigating into a path of a hidden section does not re-create
the node, because `sync_tree_to_current` skips ancestors that have no node.

## Persisting the expansion state (#1456)

The folder nodes that were open in the tree are written to the config's `window.expanded_tree_nodes`
on exit and reopened at the next startup. It is a **separate key** from the collapse of the section
headings (`collapsed_tree_sections`, #659), and the direction is the opposite — the headings hold
the "collapsed side" and the nodes hold the "expanded side". This is because the number of headings is
fixed and the default is expanded, while the number of nodes is variable and the default is not expanded.

### What to save

The collection is `TreeController::collect_expanded_nodes`. The predicate is the same as the collection of
watch targets (`watchable_tree_nodes`): **"on the visible tree and expanded"**.
It must not be picked up with `is_node_expanded` alone — a node under a collapsed parent becomes invisible
while keeping its expanded flag, so if you collapse the parent and exit, its contents would be opened at
the next startup.

The targets are only the paths that `TreeController::is_persistable_expansion_path` let through.

| Excluded | Check | Reason |
| --- | --- | --- |
| Cloud, connection file systems, archives | `as_physical_path()` is `None` | Merely starting would run an OAuth refresh or an SFTP connection |
| Network (UNC and mapped network drives) | `is_network_path` | Touching `\\wsl.localhost\<name>` causes a 9P mount and starts the distribution (#658). Enumerating a disconnected share blocks for a long time |
| Pseudo roots of the section headings | `is_absolute()` is false | The state is held by `collapsed_tree_sections`. The same state is not managed in 2 places |

**This gate is passed through the same function on the save side and the restore side.** The config can
be written by hand, so a gate placed only on the save side cannot block it. If the rule is copied to
2 places, you cannot notice when only one of them loosens.

The order is **shallowest first** (the same depth in path order), and the upper limit is 200 entries.
What is cut off is the deeper side, so the ancestors of the branches that remain always remain with
them (a branch that lost its ancestors cannot be reopened). The same depth is made deterministic by
path order because `item_map` is a `HashMap` whose iteration order changes from run to run, and
without ordering, a diff would appear in the config at every save even when nothing was operated.

**The previous entries not yet opened (`pending_expansions`) are also written out together.** If only
the real state of the tree were looked at, branches not yet restored would disappear as "not
expanded" when exiting in the middle of a restore — restoring a deep branch needs one asynchronous
round trip per level, so every time you start and close immediately, the expansion state would
gradually thin out.

### How to restore

At startup, `MainWindowInitializer::seed_pending_tree_expansions` pushes from the config into
`TreeViewState::pending_expansions`, and `TreeController::apply_pending_expansions` consumes them in
order from the ancestors. What pushes is `initialize`, not `build_tree_roots` — the latter is also
called from `rebuild_tree_roots` on a settings change or drive attach / detach, so pushing again
there would revive "the expansion at the last exit" many times during a session.

`apply` is called from 2 places:

- `TreeController::start_pending_expansions` — the entry point at startup. Called exactly once from
  `main_window.rs` **after `notifier.set_hwnd`**
- `handle_tree_expansion_complete` — when the children have arrived and it became possible to proceed to the next level

**It is not called from URL following (`sync_tree_to_current`).** That also runs from the first
enumeration at `WM_CREATE` (`apply_initial_listing` → `apply_items_to_pane` → `PanelHost::url_changed`
→ `TreeViewPanel::on_url_changed`). If a child load is submitted from there, there is no destination
for the completion notification yet, so it is **discarded with HWND=0**, and moreover only the entry
remains in `in_flight_expansions`. Then the "do not resubmit while running" guard below blocks every
later submission forever, and the tree stops with **only the expansion mark set and 0 children**
(a defect reproduced in the real application). It is under the same constraint as role resolution,
the state badges, directory watching and re-opening of the first enumeration (#1956) being re-scattered
in `main_window.rs`, and is aligned to the same place.

The startup entry point **discards `in_flight_expansions`** before starting. The ledger at the time it
gets there contains only jobs that were submitted during `WM_CREATE` and lost their completion
notification (the message loop is not running yet). In a session restored with the current location in a
deep place, the submission of the ancestor chain has already filled the ledger first, and starting with
it left in place would block the restore of that branch entirely. Even when discarded, a completion that
arrives late is merely dropped by the JobId match in `handle_tree_expansion_complete`.

Programmatic expansion does not fire `ILVN_EXPAND_NEEDED`, so **it submits the child loads itself**
(the same situation as `sync_tree_to_current` opening the ancestor chain). Before submitting, it looks
at `in_flight_expansions` and does not resubmit a running job — `submit_tree_expansion` replaces the
preceding job with `request_cancel`, so if there are several queue entries at the same depth (a
restore where siblings had each been expanded), they would cancel each other's running enumerations.

**One pass per call.** `item_map` holds all nodes on the tree regardless of the expansion state, so the
queue entries that are "already in the tree" are all settled in that one pass, and what remains is only
what is really waiting for the load of children.

### How it stops

There is neither a timer nor an upper limit on the number of attempts. Each entry of the queue always falls into one of the following:

| Situation | Handling |
| --- | --- |
| The node was found | Open it and remove it from the queue. If there are multiple nodes with the same path, open **all** of them (because the Pinned section and the real hierarchy list the same folder, #657. If only one were chosen, the result would change depending on which appeared in the tree first at startup) |
| The parent is loaded but the child is not there | Discard it as a **vanished folder** |
| The parent is not loaded | Have the children fetched and wait (it comes back through the completion notification) |
| The parent is not in the tree either | Carry it over, and after the traversal `prune_unreachable` decides whether to keep it by "whether the parent is in the tree, or whether the parent itself still remains in the queue" |

The reachability decision must not be placed inside the traversal. The material for the decision would
become a snapshot at the start of the traversal, and **even if the parent is discarded in the same round,
the child remains**. The remaining child has nobody to submit a load, so no completion that would call
apply comes either, and it stays in the queue forever (since `collect_expanded_nodes` saves the queue
as well, it also stays in the config and eats into the 200-entry limit). `prune_unreachable` **repeats
until nothing drops** — with a single pass, a grandchild would see "the child is still in the queue"
and remain.

Nodes are matched not by exact spelling but by **Windows identity** (`path_identity::same_path`.
Ordinal, case-insensitive, #1502 / #1563). `expanded_tree_nodes` is published in a form that can be
written by hand, so `c:\work` may be written, and a case-only rename may happen after the previous
exit. With exact matching, neither the node nor its parent would be found, they would be discarded from
the queue, and the expansion of that branch would be silently lost.

A drive root (`path.parent()` is `None`) is attached **synchronously** by `build_tree_roots`, so it is
always in the tree at the first apply. If this were asynchronous, `C:\` would be discarded in the first
pass and the whole restore would break.

### What is not done

- **No separate expansion state is kept per tab.** The tree is a single view shared by the window, and
  the tree-side entry through which a tab switch passes (`TreeViewPanel::on_url_changed` →
  `sync_tree_with_current_path`) only opens ancestors and does not collapse. That is, it stays open
  after switching. A per-tab memory such as Directory Opus's "Remember expanded items for tabs" is a
  different thing and would be a design change of the shared tree.
- The expansion is not restored after `rebuild_tree_roots` (settings change, drive attach / detach).
- There is no settings toggle to disable the restore.

## Selection lock (#1898)

A feature that separates the tree's selection from the pane's navigation. It is used when you do not want merely selecting in the tree to change the current folder (for example, working in the other pane while looking at a deep hierarchy).

- **Entry point**: the command `toggle-tree-lock` (directly under Folder Tree in the View > Layout menu, the tree margin menu, and the command palette). **No default key is assigned** (#1379). It is enabled only while the tree is shown, and is checked in the margin menu.
- **Display**: while locked, the status bar shows "Tree locked", and a toast is shown when switching.
- **Session only**: it is not saved to the config. **Hiding the tree releases the lock.** While the tree is hidden, executing `toggle-tree-lock` does nothing (the same for execution from a key binding. In `steps` the sequence is stopped).
- **Released when the target vanishes**: when the locked selected node vanishes upon rebuilding the tree model (when the cloud enable / disable or the icon retrieval setting is changed in the settings), or upon reflecting the watching or re-fetching the parent after a file operation (an FS without watching such as a cloud), the lock is released and the tree is realigned to the current location. If the node remains after the re-fetch, it is reselected while keeping the lock. The rebuilt tree has loaded only shallow levels, so it does not reselect by path.
- **Behavior while locked**: the pane does not move even if the selection moves. Enter moves to the selected node. BackSpace moves **only the selection** to the parent node. Double-click is the expand toggle as before and does not navigate. To open with the mouse, middle click (new tab), `Alt` + click (new tab) and `Ctrl` + click (the other pane) can be used (all of them open the pressed node independently of the selection).
- **An explicit realignment works**: "Expand to Current Folder" and "Collapse All But Current Folder" can be executed even while locked, and move the selection to the current location (no navigation occurs, and the lock is not released).
- **Following**: following from pane to tree (updating the tree selection to match the current location) stops. When released, it realigns to the current location.
- **Target of commands**: as before, the tree's selection (`get_tree_selected_*` is not changed). Commands that take a destination (new folder, paste, terminal, etc.) use the active pane's current location.

## Tree filtering (#1447)

When `/` (or the command `tree-filter`, or the tree margin menu) is pressed with the tree focused,
the address bar changes to `OmnibarMode::TreeFilter` and the tree is narrowed down with every
keystroke. It is the same input field and the same matching rules (`ItemCondition`. Substring match,
the `*` / `?` mask, `m/…/`) as the list's [instant filter](../operations/commands.md#instant-filter).

### What appears

- **Only the matched nodes and their ancestors** are shown. The ancestors are drawn in the expanded
  form. Among the children of a matched node, those that do not match are not shown.
- It searches **only the loaded nodes**. It does not enumerate the inside of an unexpanded folder
  (because merely touching the cloud, connection file systems or WSL runs authentication or a
  connection; the same reason that the persistence of the expansion state excludes them). A subtree
  that was expanded once and collapsed still has its children in the model, so it can be searched.
- If a load of children arrives during filtering (a watch diff, following to the current location),
  new matches appear on the spot too. The display is decided in one place, `TreeItemModel::rebuild_visible`,
  because the model holds the filter state.
- If there are 0 matches, the tree shows "No items match the filter" (an override of `is_filtered`).

### The expansion state is not changed

- Filtering changes **only the display** and does not touch the node's `expanded` flag. When cleared
  with `Esc`, it returns as is to the expansion state before filtering, and then the current folder is
  shown with `sync_tree_with_current_path`.
- The exception is following the current location. If you move to another folder in the list during
  filtering, `sync_tree_to_current` opens the ancestors and loads the children as before (the display
  stays filtered). Showing the current folder on clearing goes through the same route, so the expansion
  after clearing is "before filtering + the ancestors of the current location".
- During filtering, expand toggles (click, `ItemModel::set_expanded`) are not accepted. `←` moves to the
  parent and `→` to the first child (`is_expanded` returns false). Programmatic expansion
  (`expand_node`) updates the flag as before.
- The collection of watch targets and the saving of the expansion state use `is_node_visible` (the
  structural check), so filtering does not remove watching or change what is saved.

### Input, commit, clear

- `Enter` (`Shift+Enter` is the same. There is no hold) moves the focus to the tree while keeping the
  filter. If the selection is moved, the list moves to that folder as usual.
- When filtering is applied, if the selected node remains in the display it stays, and if it does not,
  the selection is removed (it is not moved to an unrelated ancestor. No navigation notification is
  sent either). The same applies when the place moved to in the list is hidden by the filter, and
  `select_node` removes the previous selection rather than leaving it (if left, the highlight would
  disagree with the current location, and clicking that row would be treated as already selected and
  would not navigate).
- When focus enters a filtered tree with no selection, the cursor is placed on the first row, as with
  the list's quick filter (`ensure_filter_focus`. To create a starting point for the arrow keys. No
  notification is sent, so no navigation happens).
- If you erase the word in the input field to make it empty, all nodes are shown, but the removed
  selection does not come back. Showing the current location is done by clearing with `Esc`.
- It is cleared by `Esc`, when entering another input mode (`/`, `:` etc. in the list), and when the
  tree is hidden (reflecting the menu or settings. `dismiss_tree_filter_for_hidden_tree`). **It is not
  closed by switching panes, moving folders in the list, or re-enumerating the list** — because the tree
  is a single view shared by the window and is not tied to a list pane or tab (`ModeBinding::Tree`).
- While the tree is hidden, running `tree-filter` from a key binding does not enter filtering
  (in `steps` the sequence is stopped. #2742. For the gatekeeper at the entry, see [the margin menu section](#margin-background-menu-1752)).
- When `rebuild_tree_roots` rebuilds the model because of a settings change etc., the matching word of
  the input field is applied again.
