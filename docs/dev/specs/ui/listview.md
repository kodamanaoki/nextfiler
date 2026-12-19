# ListView Specification

## 1. Overview

The file list (list display) is handled not by the Win32-native `WC_LISTVIEW` but by [`ItemListView`](../../../../src/presentation/itemviews/item_list_view.rs), **a view implemented uniformly with owner-draw**. The same view implementation covers **3 modes: Details (List) / Tree / Grid**, and the driving side (the controllers of `window_state`, `command_handler`, `keyboard`, and so on) operates it through the `ListViewOperation` trait (`TreeViewOperation` for the tree mode).

- **Implementation file:** [`src/presentation/itemviews/item_list_view.rs`](../../../../src/presentation/itemviews/item_list_view.rs) the main body, and its `item_list_view/` submodules. The geometry, selection and input conversion are cut out into `layouter.rs` / `selection_manager.rs` / `controller.rs` directly under `itemviews/` (all independent of Win32 and unit-testable).
- **Public interface:** the `ListViewOperation` trait ([`src/presentation/components/specs.rs`](../../../../src/presentation/components/specs.rs)). The production implementation is the adapter in `item_list_view/ports.rs`, which converts `i32` ↔ `usize` at the boundary.
- The window class is `NextFilerItemListView` (`CS_DBLCLKS`). The style is `WS_CHILD | WS_VISIBLE | WS_VSCROLL | WS_CLIPSIBLINGS | WS_CLIPCHILDREN | WS_BORDER`, and `WS_CLIPCHILDREN` is required to protect the `EDIT` of the inline rename (#899) from our own `BitBlt`.
- It is created by `ItemListView::new` (details) / `new_tree` (tree) / `new_with_mode`. On creation, an `IDropTarget` is registered with `RegisterDragDrop` for external D&D (#588).

Drawing is virtual scrolling that "holds only a reference to the model and, in `WM_PAINT`, pulls `ItemModel::data()` for the visible rows only"; it draws into an off-screen DC and then `BitBlt`s (double buffering). The DPI is obtained with `GetDpiForWindow`, and the layout and fonts are scaled by it.

---

## 2. Module structure

### The view body (`itemviews/item_list_view.rs` and `item_list_view/`)

| File | Role |
| --- | --- |
| `item_list_view.rs` | The `ItemListView` body. `ViewState`, the color scheme `Palette`, the layout constants, the `ILVN_*` notification codes, the window procedure, and the assembly of the column definitions (`build_metrics_for`) |
| `item_list_view/renderer.rs` | All of the drawing (header, rows, grid cells, checkboxes, expand toggles, sort indicators, drop-target highlight) |
| `item_list_view/input.rs` | The input state machine (click / double-click / key → selection and expansion state) |
| `item_list_view/selection_ops.rs` | The public API for selection, focus and check, and the selection summary (#680) |
| `item_list_view/view_ops.rs` | Column definitions, visible columns (#836), column width persistence (#834), sort (#540), quick filter (#642), and row data queries |
| `item_list_view/autofit.rs` | Autofit of column widths (#1499). Width estimation and narrowing down candidates, measurement and application, plus the mark and debounce of always-autofit (#1829) |
| `item_list_view/node_ops.rs` | The public API for tree nodes, and the reflection of asynchronously resolved icons / thumbnails / cell text, and the application of list diffs |
| `item_list_view/dnd.rs` | Internal D&D (#587), and the auto-scroll and spring-loading during a drag (#590 tree expansion / #902 list navigation) |
| `item_list_view/rubber_band.rs` | Rectangle (rubber-band) selection by dragging in the margin (#838). Start decision, capture, tracking, auto-scroll at the edges, commit / abort |
| `item_list_view/inline_edit.rs` | Inline rename (#899 list/grid, #1050 tree). Overlays an `EDIT` on the name cell |
| `item_list_view/placeholder.rs` | The in-view placeholder for 0 items (#897). `ViewPlaceholder` and the pure decision function `resolve` |
| `item_list_view/label_layout.rs` | The label layout values for one generation of the font. It closes the measured row height (#1624) and the result cache of the middle ellipsis (#1625) into `LabelLayout`, and makes `for_font` the only way to build it, so as to prevent generations from mixing |
| `item_list_view/ports.rs` | The production implementation of `ListViewOperation` / `TreeViewOperation` (an adapter delegating to the inherent API) |
| `item_list_view/accessible.rs` | The MSAA (`IAccessible`) provider (#802). Responds to `OBJID_CLIENT` of `WM_GETOBJECT` and exposes the rows as elements |
| `item_list_view/uia.rs` (+ `uia/`) | The UI Automation native provider (#1223). Coexists with MSAA and handles `UiaRootObjectId`. `uia/` holds root / row / cell / header / group / model (lazy creation that builds only the requested element on the spot). For details, see [Accessibility](../../development/accessibility.md) |
| `item_list_view/auto_hide.rs` | Automatic hiding of columns according to the pane width (#1422). A pure function decided only by its inputs (the column configuration and the client width) |
| `item_list_view/gesture.rs` | The right-button mouse gesture (#1436). It takes care only of capture, the trail chip and posting the execution; the recognition of the direction sequence and the resolution of the command are held by the side that does not depend on Win32 |
| `item_list_view/group_focus.rs` | Keyboard focus on group headings and collapse / expand with ←/→ (#1292) |
| `item_list_view/search_highlight.rs` | A pure function that maps the match range of an incremental search (a byte range on the real name) onto the range on the string actually drawn (#1469) |
| `item_list_view/scroll_markers.rs` | The pure logic of the match position markers during a search (#2294). The cache of the set of match indices and its mapping onto the band |

### Shared parts (directly under `itemviews/`)

| File | Role |
| --- | --- |
| `layouter.rs` (+ `layouter/`) | Index ↔ pixel geometry (`Layouter` / `LayoutMetrics` / `ColumnSpec` / `LayoutMode` / `GridMetrics`). Also includes hit testing and rectangle intersection (#838). Independent of Win32. `layouter/grid_groups.rs` is the vertical geometry for when group headings are inserted into the grid (#1291) |
| `selection_manager.rs` | The pure set operations on the highlight selection, focus and check set (with an `epoch`), and `SelectionSnapshot`, a copy of the whole state (#838) |
| `controller.rs` | `ItemListController`, which converts input (a hit-tested index + modifier keys) into selection operations. `NavKey` / `InputOutcome` |
| `columns.rs` | The column registry (#887). `ColumnId` / `ColumnDef` / the built-in column table |
| `file_colors.rs` | Coloring by extension and the dimmed display of hidden files (#865), and other color tables for row decoration (`RowDecorator`). It piggybacks on theme re-application to be rebuilt |
| `overlay_badges.rs` | Color resolution of the item state overlay (#479) and its reflection onto rows (`OverlayDecorator`) |
| `tag_badges.rs` | Color resolution of file tags (#1317) and its reflection onto rows (`TagDecorator`). The corner badge of the icon frame and the text of the "Tags" column |
| `thumbnail_cache.rs` | The view-side thumbnail LRU cache (#534. Default capacity 256 images) |
| `shell_binding.rs` | A shared helper that obtains shell COM objects from the selected local paths |
| `shell_context_menu.rs` | Shell context menu integration (#797) |
| `drag_source.rs` | Drag from NextFiler to the outside / another pane (#589, #590) |
| `external_drop_target.rs` | The `IDropTarget` for drops arriving via OLE (#588). **Only the surface that receives (`DropSurface`) differs, and the content is one**, and it is registered with both each view and the tab bar (#1730) |
| `virtual_data_object.rs` | Lazy-rendering drag from cloud / archive file systems to the outside (#597. `virtual_data_object/collect.rs` collects the entry list in the background, #1521; `virtual_data_object/zone.rs` resolves the zone of the first entry in the background, #3259) |
| `clipboard.rs` (+ `clipboard/`) | Clipboard integration (copy / cut #872, paste #873, accepting virtual files #874, path-name text #863, taking out text / images from a clipboard without files and smart paste #1367) |

---

## 3. Display modes (`ViewMode`)

| Mode | Use | Geometry |
| --- | --- | --- |
| `List` | The details list of the content pane | Header (24px) + multiple columns + checkboxes. Row height 20px, icon 16px |
| `Tree` | The tree of the left pane | No header, one name column. 16px of indentation per level + the expand toggle. The name column width follows the client width |
| `Grid` | Large-icon / thumbnail display of the content pane (#535) | No header, no column definitions. The cell dimensions are derived from the icon size step (below), and the label is a single line with a middle ellipsis that keeps the extension (#1554 / #1624) |

(All the numbers are logical pixels at a 96 DPI basis. The actual values are scaled by the DPI.)

- The switching of geometry is handled by `LayoutMode` of `Layouter` (`Detail` / `Grid`), and the number of columns per row of the grid is determined by `viewport_width / cell_width` (at least 1).
- What `set_view_mode()` handles is **only List ⇄ Grid**. `Tree` is dedicated to the left pane, so when the argument is `Tree`, or when the current mode is `Tree`, it does nothing. On switching, it keeps the item count, selection, checks and resolved icons / thumbnails, and returns the scroll to the top (because the geometric unit differs between modes, and saving the px position is meaningless).
- Turning the thumbnail generation gate (`thumbnails_enabled`) and the column resolution gate ON/OFF, and re-submission, are done by **the caller** (`ViewSettingsController::toggle_content_view_mode` / `set_display_ladder`). The view only switches the geometry and the drawing.
- The confirmed display mode is persisted per folder to `ViewProperties.view_mode` (the #478 route). The stable strings in the config are `"details"` / `"grid"` of `ViewMode::as_config_str`, and `Tree` is out of scope (`None`).

### Icon size steps (#883)

The size of the grid is the 3 steps of `IconSize`, and the cell dimensions are derived from one side of the thumbnail frame (only the margins around the frame are constants).

| Step | config string | Thumbnail frame | Cell width | Cell height (with the default font) |
| --- | --- | --- | --- | --- |
| `Medium` | `"medium"` | 96px | 120px | 133px |
| `Large` | `"large"` | 144px | 168px | 181px |
| `ExtraLarge` | `"extra-large"` | 192px | 216px | 229px |

The cell width matches the hard-coded value of the #535 days (120px for `Medium`). **Only the cell height has no 96 DPI basis constant** (#1624). The breakdown is "top margin 8 + thumbnail frame + gap 4 + label 1 line + bottom margin 6", and the 1 label line is the row height measured with `GetTextMetrics` (`LabelLayout::line_height`, held by `ViewState::label`). The values in the table are for the case where the type ramp's Body (`Segoe UI Variable Text` 14px, row height 19px) is used at 96 DPI; if the user changes the font (`Theme::font_family` / `font_size`), it stretches or shrinks by the row height.

The label area is 1 line regardless of the step, and only the frame becomes larger. It is 1 line because wrapping has no benefit — what `DT_WORDBREAK` wraps is **only spaces and Japanese**, and a long name delimited by `_`/`-`/`.`/camelCase does not wrap and overflows sideways (measured). By aligning to the same "1 line + middle ellipsis that keeps the extension (#1554)" as the name column (#1470), the same rule applies to any name.

> The label area used to be fixed at 34px as "the equivalent of 2 lines". That was 2 lines of the #535-era font (`Segoe UI` 12px, row height 15px); when the type ramp became Body 14px (row height 19px), 2 lines (38px) no longer fit, and for a name that wraps, the 2nd line was drawn cut off vertically at the bottom edge of the frame (resolved in #1624).

There is no step corresponding to "small icons" — the details display (`List`) takes the role of Explorer's small icons with a 16px icon + 1 line.

- `set_icon_size(size)` rebuilds the geometry, and **when one side of the frame changes, it discards the thumbnail LRU and returns the stable IDs it discarded**. If the bitmaps of the old size were left, they would be displayed enlarged and blurred until the generation of the new size arrives. The caller returns those IDs to unresolved in the resolution layer and re-submits them (in practice `seed_role_items_for_pane` rebuilds everything including the resolution state with `set_items`, so there are routes that do not use the return value).
- The scroll is returned to the top **only when the mode changes**. When only the icon size changes, the item that was visible at the top is kept at the top (Ctrl+wheel passes through here at every step, so returning to the top would lose the place being viewed at every enlargement).
- The step is persisted per folder to `ViewProperties.icon_size` (the #478 route). An unknown string makes `IconSize::from_config_str` return `None`, and it falls to the default = medium size.
- `Ladder` (`Details` → `Grid(Medium)` → `Grid(Large)` → `Grid(ExtraLarge)`) is the straight line of steps that Ctrl+wheel follows, folding the display mode and the icon size into one order. It clamps at both ends (it does not cycle). Even when lowered to the details step the icon size is kept, and raising it again returns to the original step.
- "Medium / Large / Extra Large Icons" in the View > Icon Size menu is a **radio** (exactly one is always checked), and rides on the `Command::checked` route of #1266. `CommandContext.icon_size` is one value rather than 3 bools, so the type cannot create a state in which two are checked at once. It is independent of the display mode, so the current step is checked even during the details display (= the size when it is next made a grid).
- The input branches on `MK_CONTROL` of `WM_MOUSEWHEEL`. With Ctrl, it moves the step by one **without scrolling**, and sends `ILVN_ICON_SIZE_CHANGED` to the parent only when the step actually moved (it does not send at the ends). Without Ctrl, it scrolls as before. The tree mode is out of scope because `Ladder::of` returns `None`.

---

## 4. Data model (`ItemModel`)

Row data is not added row by row with `add_item`, but handed to the view to own by passing an [`ItemModel`](../../../../src/application/item_model.rs) with `set_model()` (#480). The view generates the display rows from the model, and each row has a **stable ID (`source_id`)**. Even if the display indices shift due to diff updates or asynchronous resolution, the stable ID lets the change be reflected onto the correct row (#548).

`set_model()`, as the display of a new list, returns the scroll to the top and discards all of the resolved icons, cell texts, thumbnails, the toggle basis of the sort, the selection backup of the filter, and the hover / info tip. The selection, focus and check set are also dropped, and in List / Grid modes it creates a selection and focus on the first row (in Tree mode it does not create a default selection, to avoid an unrelated root appearing selected). **What you want to keep across a re-enumeration of the same folder is round-tripped by the caller, on the premise of this discard** (see "Keeping the cursor, marks and scroll position across updates" below).

### Streaming enumeration (#533)

The batches that arrive during the scan of a huge directory are appended to the end in arrival order with `append_streaming_batch()`, increasing only the count while keeping the scroll and selection (a no-op for anything other than a flat model).

The first batch replaces the model with the destination folder via `set_model()`, so **at the same timing `roles_updater` is also re-seeded with the new model** (#1121). `set_items` cancels the in-flight jobs of the source folder and clears `resolved`, so without this the resolution layer keeps pointing at the source until the enumeration completes (see "When to submit resolution" below). The subsequent batches add only the appended portion with `insert_role_item`.

### Diff updates (#548)

The changes in units of [`FileItem`], obtained by normalizing file watcher events, are reflected with `apply_diff(ListDiff)`. The operation kinds of `ListDiff`:

| Kind | Content |
| --- | --- |
| `Insert(FileItem)` | Insert while keeping the sort order |
| `Remove(String)` | Identify by name and delete |
| `Update { name, item }` | The name is unchanged; only the size / modified time are updated |
| `Rename { old_name, item }` | Moves `old_name` to the new name / path |

The return value `ListDiffApplied` (`old_pos` / `new_pos` / `source_id`) is used by the receiving side to update `roles_updater` incrementally.

### Keeping the cursor, marks and scroll position across updates (#1407)

**As long as the same folder continues to be displayed, an update of the list does not move the cursor, marks or scroll position.** Even if an external process creates or deletes files, and even if F5 is pressed, it is guaranteed that the operation can continue as it was.

There are two routes of update, and the way of keeping differs.

| Route | What happens | How it is kept |
| --- | --- | --- |
| Diff update (#548) | The file watcher events are applied one by one with `apply_diff` | The same model remains, so it follows by the **stable ID** |
| Full re-enumeration | The whole model is replaced with `set_model()` (F5, watch buffer overflow, re-enumeration after a file operation, tab switch, resuming auto update #1375) | `set_model()` drops everything, so it is restored by **the hint taken before the re-enumeration** |

The targets kept and the conventions are common regardless of the route.

- The **cursor** (highlight selection and focus) follows the same **file**. It goes along even when the row moves due to sorting or renaming.
- **When the item at the cursor position has disappeared, it stays at the same display row position.** It selects the next row that moved up into the deleted position, and if the end has disappeared, it moves to the previous row (following Explorer). It does not return to the top (`..`). Therefore the weeding-out work of repeating "select → `Delete` → select the next" can continue without placing the cursor again.
- The **marks** (check set) are kept for the remaining items. The marks of items that have disappeared are dropped.
- The **scroll position** does not change.

The hint on the full re-enumeration side is [`SelectionRestore`](../../../../src/presentation/windows/window_state/tab.rs); it is taken by `NavigationController::capture_selection_restore` and restored by `DirectoryListingController::apply_items_to_pane`. **It is taken only for a re-enumeration of the same folder (`NavKind::Replace`)**, so when moving to a different folder there is no hint itself, and it structurally cannot happen that marks are carried over.

| Item | Matching key |
| --- | --- |
| Cursor | Real path → name → position (`index`), in this order. The path is looked at first because a search result (`search://`) can have files of the same name from different folders lined up (#1049) |
| Marks | Real path only. The model built by a re-enumeration reassigns stable IDs, so they cannot be used. **There is no fallback to the name** — a search result (`search://`) flattens multiple folders, so restoring by name would also mark same-named files in other places, widening the target of delete / move beyond what was intended. The mark of a renamed item is dropped (erring toward the narrow side) |
| Scroll | The position (px) as is. A value that overshoots because the count has decreased is clamped by `Layouter` |

The restoration of marks and scroll takes effect **independently of where the cursor is returned**. A re-enumeration where the caller names the destination (the rename follow-up on a watch buffer overflow #546, the completion of a file operation) is also reopening the same folder, so the life and death of the marks must not change depending on how the cursor is decided.

There are 2 promises on the order. Both concern how it meshes with the quick filter (#642).

1. **The restoration of marks and scroll comes before the re-application of the filter.** `set_filter()` saves the "full selection as if there were no filter" by stable ID, so if it is restored first, the marks of rows hidden by narrowing also ride on the backup and come back when the filter is cleared.
2. **The return of the cursor comes after the re-application of the filter.** The `index` of the hint was taken from the display after filtering, so applying it to the unfiltered model would point to a different row when the cursor item has disappeared, and if that row is then hidden by the immediate re-application, the cursor is dropped altogether.

There are 2 things that cannot be fully kept.

- **Marks already hidden by the filter** at the time of capture cannot be carried over (the view's backup is held by stable ID, and there is no means to look up the path).
- **It is not finalized in the middle of a streaming enumeration (#533).** The `set_model` of the first batch also replaces the model, so at that point only the cursor is restored on a best-effort basis (if the destination row is in that batch), and the marks and scroll are finalized together when the enumeration completes. In the re-enumeration of a huge folder, the view is the intermediate one only until it is finalized.

### Asynchronous icon resolution

The real icons are resolved asynchronously by a **role resolution job** (`roles_updater`) for the visible range, and on receiving `AppMessage::RoleResolved` are reflected onto one row with `apply_resolved_icon(source_id, icon)`. The visible range is obtained with `viewport_range()`.

The resolved value is `IconRef { index, overlay }` (#898), where `index` is the icon index of the image list and `overlay` is the shell's overlay index (the shortcut arrow, junctions, and so on. 0 means no overlay). The renderer draws the icon of `index` and then overlays the overlay image fetched with `IImageList::GetOverlayImage` (in the details display, in the same frame as the icon; in the grid, at the lower left of the thumbnail / large icon).

As a constraint of the shell API, **`SHGFI_OVERLAYINDEX` does not return the overlay index unless it is used together with `SHGFI_ICON`** (`ICON_QUERY_FLAGS` in `infrastructure/system_icon.rs`). The by-product `HICON` is destroyed immediately after acquisition.

SVG resources such as cloud roots are registered into a dedicated image list with `custom_icon_from_svg(res_id, tint)`, and the returned iIcon is set on the row with `apply_resolved_icon`. When the iIcon is `CUSTOM_ICON_BASE` (`1 << 24`) or above, this dedicated list is looked up instead of the system image list. The same resource is cached within the view, and the list does not grow with each redisplay (#656). `tint: Option<u32>` specifies applying a color to the SVG as `0xRRGGBB` (#1771. The icon color of a tag, and so on), and `None` leaves the SVG's original color.

Note that this shell-derived overlay and the app's own corner badges that `RowDecorator` stacks into `ItemRoles::overlays` (the extension base of #887, on which the state overlay #479 is planned to ride) are **separate display ports** and are drawn at the same time.

### Thumbnail resolution (#534 / #535)

In the grid display, thumbnails are resolved instead of icons, and stored into the view-side LRU cache (`ThumbnailCache`, default 256 images) with `apply_resolved_thumbnail(source_id, thumb)`. The cache holds the ownership of the `HBITMAP`, which is evicted on capacity overflow, `set_model` and view destruction, and the drop of `Box<dyn ThumbBitmap>` does the `DeleteObject`.

**The persistence across sessions is delegated to the OS thumbnail cache (`%LOCALAPPDATA%\Microsoft\Windows\Explorer\thumbcache_*.db`), and there is no disk cache of our own** (#1399). This is because `IShellItemImageFactory::GetImage(SIIGBF_BIGGERSIZEOK)`, used for generation, itself looks up this cache and, if absent, generates and writes. Even if the view-side LRU is lost by `set_model` or by quitting the app, for an item the OS has written to the cache, what happens on reopening is not regeneration but re-reading from the disk cache (this does not hold under a thumbnail handler that does not cache or under a policy that disables the cache, but that is unmeasured). The result measured in #1399 for JPEG (1600×1200) from a separate process with `SIIGBF_INCACHEONLY` is as follows.

- For the 150 images generated once at 96px, 150/150 were returned as cached from a separate process (0/150 before generation). The time to re-fetch the 150 images on 1 thread was 1.5 to 1.7 seconds for uncached generation and about 0.7 seconds for cached (the breakdown of the cached case was not measured, but since fetching with `INCACHEONLY` alone also took the same 0.7 seconds, it appears to be a fixed cost of the call such as creating the shell items).
- The cache is held per size step. **The direction of lowering the step** does not cause regeneration — after generating at 256px, requesting 144px returned the 256px step thanks to `BIGGERSIZEOK`. **The direction of raising the step is regeneration** — requesting 256px for 150 images that had only the 96px step took the same 1.7 seconds as when uncached, and the 256px step was created.
- Files on a UNC path (treated as network) were also cached. However, the UNC and the local path are separate keys, and fetching the same file generated via UNC by its local path was uncached.
- When the file's modified time changed, only that file dropped out of the cache (updating the mtime of 10 images gave 140/150). The app does not need to hold an invalidation check on the persistent cache side (the processing that removes items with updated content, deleted or renamed from the in-session LRU is separate and is still needed).

Deleting the cache is left to the OS's means (the "Thumbnails" of Disk Cleanup, and so on). The app does not provide "Clear the cache" because this cache is shared with Explorer, and deleting it would also affect other apps. **When adding a flag other than `SIIGBF_BIGGERSIZEOK` to `GetImage`** (`SIIGBF_ICONONLY` does not pass through the thumbnail route, and `SIIGBF_MEMORYONLY` / `SIIGBF_INCACHEONLY` change how the cache is looked up), re-measure this premise.

**Once stored, if it is visible, that cell is partially redrawn** (#1661). The 3 routes that put a resolved value into the view (icon, thumbnail, cell text) share the same scan in one place, `invalidate_resolved`. Only for thumbnails was this missing for a long time — at the time of #534 Phase 3 there was no actual drawing (#535) and "store only" was enough, and even after #535, **scrolling invalidated the whole surface at every notch, so the next scroll always repainted it**. When #1661 narrowed it to only the exposed band, it surfaced as low-resolution placeholders remaining in visible cells.

The point of this method is that it **returns the list of stable IDs evicted by capacity overflow**. The caller removes them from `resolved` of the resolution layer so that they can be re-submitted when they become visible again. If the return value is discarded, the evicted rows stay without thumbnails and are never re-resolved. `ThumbnailCache::clear()` also returns the keys it discarded for the same reason (used in the route of the icon size change, #883).

**The requested size is not the key of the cache.** The cache always holds only "what was generated at the size of the current step", and discards everything when the step changes (`set_icon_size`). If held per size, the bitmaps of the old size would keep occupying the LRU. **It is discarded also when the DPI changes, for the same reason** (`apply_theme`) — the real pixels change, so the bitmaps of the old DPI are too small for the new frame. The re-submission is done by the caller (`LayoutController::apply_theme_all`) watching the change in DPI and re-seeding.

**The info tip's thumbnail (#1435) is a separate port from the resolution of the visible range.** Outside the grid, the thumbnail gate is closed and `ThumbnailCache` is empty, so the tip requests it itself. `RolesController::request_tip_thumbnail` builds the request with the same `build_role_item` as the list's rows (the size is the actual px of the tip's frame) and submits only one job per window (`UIState::tip_thumb_job`. Each request cancels the previous job. On navigation the tab's `view_id` does not change and the stable IDs are also reassigned, so "do not re-submit if it is the same item" would drop the job of a different item at the destination). Because it is not registered with `roles_updater`, it is neither canceled by scrolling nor does it fight over the resolved mark of the same stable ID in the grid. The completion notification is sorted at the head of `handle_role_resolved` by **the job ID only**, and passed to the view's `apply_tip_thumbnail`. Matching the job ID alone cannot reject a stale result when the list was replaced after the request or that item changed, so the view side also holds the stable ID last requested (`TipThumbRequest`), discards it on `set_model`, DPI change, and a diff of that item, and accepts only a matching result. The cache is held separately (`TipThumbCache`) because the requested size differs from the grid's, and the triggers of discard (`set_model`, DPI change, deletion / update / rename in a diff) are aligned with `ThumbnailCache`. The tip being displayed holds the image by `Rc`, so redrawing is not broken even if it is removed from the cache.

The resolver for the tip (`ThumbnailResolver::thumbnail_only`) generates with `SIIGBF_BIGGERSIZEOK | SIIGBF_THUMBNAILONLY`. With `BIGGERSIZEOK` alone, the shell returns an image of the icon drawn as a success even for items that cannot make a thumbnail (text and so on), and an enlargement of the same icon would appear in the tip (with `THUMBNAILONLY` it fails with 0x8004B200, and the fallback to the icon is read as "no picture"). The premise of the persistent cache above was re-measured in #1435. After generating an uncached 1600×1200 JPEG at 384px with `THUMBNAILONLY | BIGGERSIZEOK`, fetching it from a separate process with `INCACHEONLY | BIGGERSIZEOK` gave S_OK (0x80004005 before generation). `THUMBNAILONLY` also writes to thumbcache.

**The completion notification is matched by job ID.** `mark_resolved` accepts only a result whose `RoleResolvedPayload.job_id` matches the in-flight job. If it were decided by `(view_id, index, kind)` alone, then when a canceled job had stopped "after passing the cancel check and before sending the notification", it would eat the entry of the new job re-submitted with the same key (the old value would be applied, and the genuine result arriving later would be discarded as stale because the in-flight entry is gone). A resize re-submits the same key right after the cancel, so it is the route most likely to fall into this window.
The requested size itself is passed to the resolution layer **per item** as `RoleItem.thumb_size` (real pixels after DPI conversion). The resolver (`Arc<dyn RoleResolver>`) is shared between views, so if the size were held there, two panes with different sizes would be mixed up on the worker thread side. `0` or less means unspecified and falls to the default size of `ThumbnailResolver` (96px) (callers that have no step, such as the tree's icon resolution).

#### Images inside archives (#1445)

The path of an entry inside an archive (`VirtualPath::Archive`. Nested ones are the same) is a relative path inside the archive, so it cannot be handed to the shell (`resolves_as_virtual` is true). Instead, `build_role_item` puts the current location's FS as `RoleItem.entry_fs` **only on file rows inside an archive** (an input per item like `thumb_size`. This function is the only one that makes it `Some`). `ThumbnailResolver` handles it as follows.

- It reads only the entries whose extension is an image (`preview::classify_ext` gives `Image`). All others are the icon **without being read**.
- The read is `FileSystem::read_many_bounded` (upper limit `MAX_IMAGE_BYTES` = 48 MiB. The per-item meaning is the same as the preview's `open_read_bounded`). If the limit is exceeded, it becomes the icon. The upper limit on the number of pixels after decoding (`MAX_IMAGE_PIXELS`) is judged by the dimensions of the source image.
- Decoding is `wic_image::decode_image_to_dib(bytes, Some(thumb_size))`. It shrinks the long side to the requested size while keeping the aspect ratio, and does not enlarge. The output is 32bpp PBGRA, and the grid draws it with `AlphaBlend`.
- **It does not ask for a key.** `read_many_bounded` is an entry point that does not ask, so an encrypted archive without a key stays an icon. If a key has been deposited, for example by navigation, it silently reads with that key.
- **Reading from an archive is serialized to 1 across the whole process, and waiting requests ride along (#2636).** All the items of the visible range arrive almost simultaneously, 1 job per thread. Each registers its request with the window (`ArchiveReadCoordinator` in `thumbnail.rs`), and if no one is reading, it becomes the reader and reads **together the requests of the same FS (identity of the `Arc`) that are waiting at that moment** with one `read_many_bounded`. The result is handed over each time one item arrives, so each waiter decodes on its own thread (outside the window), and thumbnails appear in the order they arrive.
  - The cancellation of a job (out of range by scrolling, or moving) is passed to the reader's read by `RoleResolver::resolve_cancellable`. A waiter looks at its own cancellation every 100ms and leaves without reading.
  - When the reader was canceled, it does not pass on the **failure** of other requests (so as not to drop a waiter to the icon because of the failure of a read that stopped due to the cancellation). The waiter re-reads with the next reader.
  - The bulk read is a copy of the queue at that moment, so the reader also reads requests that were canceled after the copy (the result is discarded). At the time of the copy, it looks at the cancellation flag of the waiter carried on the request and excludes canceled requests, so a waiter canceled while sleeping on the condition variable does not enter the next bulk read before it wakes and removes itself (#2679). Requests with different upper limits (`limit`) are not mixed into the same bulk read.
  - When receiving the result or leaving by cancellation, the registration is also removed within the same lock. If the removal were late, the next reader would re-read a request that has already been received (this actually happened in a test). The reader's lowering of "reading" is also within the same lock as removing its own registration. With a separate lock, the next reader would include the request of the canceled reader in the bulk read in the gap (#2670).
- **The EXIF Orientation is not applied** (same as the preview). A JPEG outside an archive (the shell's thumbnail) corrects the orientation, so a portrait photo may appear sideways only inside an archive.
- **There is no disk cache.** The OS thumbcache does not handle entries inside archives, so there is only the view-side LRU. It is rebuilt when entering the archive again.

The cost of reading differs by format.

- ZIP and tar: each entry can be read independently (the provider's `read_entries_bounded` is the default implementation = repeating one at a time).
- Non-solid 7z: 1 entry is 1 block, so only the needed blocks are read with the same implementation as the solid case below. The corruption of 1 block turns only that entry into an icon.
- Solid 7z: in one bulk read the archive is opened only once, and **only the blocks containing the needed entries** are decoded once each from the beginning (`SevenZArchiveProvider::read_entries_bounded`). Unneeded blocks are not decoded. The single `read_entry_bounded` (preview) has the same implementation and no longer decodes the blocks before the target. In #1445, each item was decoded again from the beginning, so the amount of extraction became O(N²) in the number of items in the visible range, and 34 visible cells took 93 seconds (100 noise PNGs of 800×600, about 74 MB). In the measurement of #2636 (release build, 100 noise PNGs of the same dimensions, about 152 MB, a solid 7z of 1 block), it took within 1.5 seconds from starting up and opening the archive until all 27 visible cells became thumbnails (they were complete at the time of the first capture), and 0.6 seconds from scrolling to the bottom end until the 24 visible cells were complete. The CPU time in the 4.5 seconds after leaving the archive is about 0.03 seconds.
- RAR: unrar is serialized by one process-wide lock, so while thumbnails are being read, other RAR operations of the same process are also made to wait.

### Role resolution other than icons (#1105)

It is not only icons that ride on role resolution. **Column values** that need per-item I/O are resolved by the same route, and the result is stored by `apply_resolved_cell_text(source_id, column, text)` into the view-side `cell_overrides` (stable ID × column). The renderer looks at this side table **first for any column** with `effective_cell_text()`. Only when there is no value, a column whose `ColumnDef.resolved_role` is `Some` gets an empty cell, and a column with `None` is looked up from `ItemRoles`. Real examples are the "Status" column (the cloud sync state, #1105) and the result of the folder size calculation shown in the Size column (#39). In the latter, the row data is always ` <dir>`, so with the row data kept as the priority there would be nowhere to put it.

`Icon` always has, and `Thumbnail` has only for views in the grid display, a dedicated gate for submission (`thumbnails_enabled`, #534). The resolution role of a column (`ColumnDef.resolved_role`) applies only to views where that column is visible in the details display (#1105 / #1373) — which columns is decided automatically from the visible set, and the set derived by `roles_controller::column_roles_wanted` is placed into `roles_updater::set_column_roles`. The gate is made to follow on 5 routes: navigation completion, **the first batch of a streaming enumeration**, column toggle, display mode switch, and applying the display step. If the first batch is forgotten, the gate of the old folder remains until the enumeration completes.

### When to submit resolution (#1116 / #1121)

The submission range is `viewport_range()` (+ `DEFAULT_VIEWPORT_BUFFER` = 10 items before and after). This range is updated only through the following routes.

| Operation that changes the visible range | Where it is submitted |
| --- | --- |
| The user's scroll (wheel / scroll bar / D&D auto-scroll), resize, key movement within the view (arrows, PageUp/Down, End), click | `ILVN_VIEWPORT_CHANGED` that the view sends to the parent → `RolesController::update_roles_viewport_for_active_tab` |
| Enumeration completion, filter, sort, change of display settings | `RolesController::seed_roles_updater_for_pane` (re-seed. Reads `viewport_range()` after the scroll) |
| The **first** batch of a streaming enumeration (`handle_list_dir_partial`) | `RolesController::seed_role_items_for_pane` (re-seed. The display settings have already been applied on the partial side, so only the seed that does not include them is called) |
| The **subsequent** batches of a streaming enumeration | `RolesController::append_role_items_for_pane` (registers the appended portion and submits. Re-seeding everything would cancel and re-submit even the already resolved rows) |
| `ensure_visible` from a controller (programmatic scroll) | **The driving side explicitly** calls `update_roles_viewport_for_active_tab` |

`ensure_visible` does **not send** `ILVN_VIEWPORT_CHANGED` to the parent. There is a route where a controller calls it while holding `&mut WindowState`, and entering the parent handler by `SendMessage` would re-borrow `WindowState`. Therefore the routes that scroll programmatically, such as the jump of an incremental search, the cursor movement to a newly created item, and the advance of `Space`, **make the driving side responsible for submitting**. If it is not called, the rows that appeared stay as provisional icons (blank thumbnail frames in the grid) until the user scrolls by hand.

The selection restoration of the first streaming batch (#1049) exceptionally does not need an explicit call. This is because the re-seed in the table above runs **after** that `ensure_visible` and reads `viewport_range()` after the scroll.

The key point is to align the resolution layer with the model at the same time. What replaces the items / in-flight / resolved of `roles_updater` is only `set_items` (= re-seed), so if only the model is replaced and the resolution layer is left alone, then because `view_id` is tab-specific and does not change, the resolution results of the old folder pass through `mark_resolved`, and **the icons of the old folder are put on unrelated rows of the new model whose stable IDs match**. At the same time, the stable IDs that were resolved in the old folder are regarded as "resolved" and submission is suppressed, so they stay fixed as provisional icons at the destination (#1121).

---

## 5. Column definitions

The columns are not a fixed schema but are configured with the registry `columns.rs` (#887) as the single source of truth (the header is updated by `update_column_headers()`). The built-in columns:

| Column | Shown by default | Sort | Description |
| --- | --- | --- | --- |
| Name | ✅ (required) | ✅ | The file / folder name (with an icon). It cannot be removed |
| Size | ✅ | ✅ | The file size (right-aligned) |
| Type | ✅ | ✅ | The file type |
| Modified | ✅ | ✅ | The last modified date and time |
| Created | — | ✅ | The creation date and time (#1500). Hidden by default. The values are supplied by the local FS, the shell namespace, SMB, and **OneDrive / SharePoint / Google Drive / Box / WebDAV** (#1748). **In S3, SFTP/FTP, archives and Dropbox, which have no such concept, it is `----`** |
| Status | — | — | The cloud sync state (#1105). Hidden by default, and shown from the header right-click. The value is the shell's `System.StorageProviderState`; for a Cloud Files item for which it is empty (iCloud for Windows), "Available when online / Available on this device / Always available on this device" is derived from the attribute bits of the placeholder (#2092. Sync pending and exclusion do not appear on this route) |
| Zone | — | — | The `ZoneId` of `Zone.Identifier` (Mark of the Web) (#1373). Hidden by default, and shown from the header right-click. The value reads the stream directly, and items without one (non-NTFS, virtual paths, `..`) get an empty cell. When it disappears through unblocking (the command of the same Issue), it becomes empty on the re-enumeration at completion |
| Tags | — | — | File tags (#1317). Hidden by default. The value is filled in synchronously by the decorator |
| Date taken / Dimensions / Title / Artist / Album / Pages | — | ✅ | Metadata derived from the file content (#1385). Hidden by default. The values are read from the Windows property system (`System.Photo.DateTaken` / `System.Image.HorizontalSize`, `VerticalSize` / `System.Title` / `System.Music.Artist` / `System.Music.AlbumTitle` / `System.Document.PageCount`), opening the property store only once per item and distributing to all 6 columns (`RoleKind::Metadata`). Formats without a property handler (such as PDF in a standard environment), folders and virtual paths get an empty cell. See "Sorting the metadata columns" below |
| Location | — | — | A separate axis that appears automatically only in synthetic views with no real entity (search results `search://` #653 / tag aggregation `tag://{id}` #1318). It is outside the scope of the visible column setting. The value is **relative to the starting point** in a search, and **the parent's absolute location** in tag aggregation (because there is no starting point; a notation that cannot be split back by delimiters, like a URL form, is left blank) |

The columns to show are switched from the header right-click menu and persisted per folder to `ViewProperties.visible_columns` (#836). The column order is always the canonical order of the table above.
**Whether it can be toggled and whether it is shown by default are separate axes**: "Status", "Zone", "Tags", "Created" and the 6 metadata columns line up in the menu but do not appear by default ("Status", "Zone" and the metadata columns because resolving their values involves per-item I/O, "Tags" because it would be only an empty column if tags are not used, and "Created" because some FSs cannot supply the value). For the procedure to add a column, see [columns_and_roles.md](../../development/columns_and_roles.md).

That the "Name" column cannot be removed is ensured in 2 stages. `normalize_visible_columns()` on the view side always puts Name back at the head even if it is not in the set, and `ViewSettingsController::toggle_column()` also returns immediately if it is Name. In the header menu it is presented as "checked and disabled".

### Column width (#834)

Dragging within 5px of the right edge of a column changes the column width (the lower limit is `col_min_width()` — **only the name column is wider**, see below), and on commit `ILVN_COLUMN_RESIZED` is sent to the parent. The parent takes the column width map (column config key → **96 DPI logical px**) with `take_pending_column_widths()` and saves it to `ViewProperties.column_widths`.

The view holds the override values in `ColumnState.widths`, and on every route that rebuilds the columns (visible column switch, display mode switch, DPI change, theme re-application), `apply_width_overrides()` converts them to the current DPI and re-applies them. The widths are therefore kept across mode switches and DPI changes. The "Location" column is a separate axis dedicated to synthetic views, so it is neither saved nor restored.

#### Lower limit of width per column (#1911)

The lower limit varies by column (`col_min_width()`). General columns use `COL_MIN_WIDTH` (40px at a 96 DPI basis), but **only the name column uses `CELL_PADDING + fixed + NAME_MIN_TEXT_WIDTH`** (4+41+40 = 85px at 96 DPI / 4+55+60 = 119px at 144 DPI). The left edge of a name cell starts inward by the checkbox and icon (`fixed` in [Row coordinates](../../development/view_row_coordinates.md)), so applying the same lower limit as a column whose text starts at the left edge crushes the text rectangle — in the measurement at 96 DPI with a column width of 40px, `text = [41, 36)` = **width −5**, the name label was not drawn by even 1px, and the inline rename `EDIT` was created with width 0.

The lower limit is obtained from **one place, `col_min_width()`**, and the 3 routes through which a width comes in (the drag `update_column_resize` / the application of the saved value `apply_width_overrides` / autofit) take it from there. The clamp is done in **device px** (the fixed part of the name column includes `CELL_PADDING`, which is not proportional to DPI, so clamping in logical px would be off by 1px depending on the DPI).

One route remains that cannot be held down on the column width side. **The tree has `col_width = client_width`**, so if the pane is narrowed, the name cell goes below the lower limit (85px) (about 60px with the minimum window width 640 × `TREE_SPLITTER_MIN` 0.1). Whether it reaches inversion (text width < 0) from there depends on the combination of the window width and the preview width and is **not measured**. The reason the geometry side (`name_text_right()`) accepts it with `right = max(right, left)` is not reachability but the invariant that "an inverted rectangle is never returned however it is called". The crushed side becomes a rectangle of width 0, the name is not drawn, and the `EDIT` shrinks to `2 * EDIT_PAD_X` (4px at 96 DPI) — it cannot be read, but a negative width is not passed to `CreateWindowExW`.

#### Autofit (#1499)

There are 2 operations that fit the column width to the content. In both, the confirmed width is saved through the same route as a drag (`pending_widths` → `ILVN_COLUMN_RESIZED` → `ViewProperties.column_widths`), so **the explicitly fitted width remains for that folder**.

- **Double-click on a column boundary** — fits that one column. The decision uses the same 5px grip as the drag, and is looked at **before the sort decision**. The boundary is also inside the header band, so if it is placed after, hitting the boundary would end up as a sort (the actual behavior before #1499).
- **"Size This Column to Fit" / "Size All Columns to Fit" in the header right-click** — the column that was clicked is **carried in the popup's payload as a stable ID (`ColumnId`)** and executed right after the menu closes. If a sort-order index were passed through the command id, then when the visible columns change while it is open, a different column would be grabbed (#1440). That is why these 2 ids have no branch in `dispatch_commands!`, and they are listed in `UNDISPATCHED_ON_PURPOSE` with the reason.

The width is determined by taking `header label + the reserved width for the sort indicator and secondary-key number` as the lower limit and overlaying the cell widths of all rows on it. The widths of the indicator and the number are **always reckoned in regardless of whether the column is currently being sorted or is a secondary key** (if not reckoned in, a column that fitted just after fitting would be truncated as soon as it is sorted. The lower limit is `autofit::header_label_floor`). The width of the number applies only to sortable columns, and is not added to columns such as Location and Status. The upper limit is the client width, which prevents a column from stretching beyond the screen because of one extremely long name.

**It does not measure all rows.** Measuring 1 cell with the same `DrawTextW` (`DT_CALCRECT`) as drawing takes ≈24µs per item (measured in debug; Japanese goes through font linking), so for a folder of 100,000 items the UI stops for about 2 seconds. GDI-dominated processing does not shrink even in release (the measurement of #1688). So the candidates are narrowed down to the **top 2,000** (`autofit::SHORTLIST_LIMIT`) with an estimate that does not use GDI (for ASCII the real advance of `GetCharWidth32W`, for others 1em) before measuring. In a folder whose count is at or below this limit, all rows are candidates, so **the result is the same as measuring everything**, and an error of "a few px short if the estimate mistook the top" can enter only in lists exceeding the limit (what happens then is that that row is truncated as before). The narrowing of candidates is done **for all the target columns together in one pass over the list** (if it looped per column, all-column autofit would call `ItemModel::data` as many times as the number of columns, and what was saved by narrowing would come back).

#### Always-autofit (#1829)

When the setting `[columns] auto_fit` ("View › File list" in the settings dialog) is turned on, in addition to the 2 explicit operations above,
**all columns are re-fitted every time the content or the column configuration changes**. It is a setting for **the whole app**, not per folder
— the value of this feature is that "it fits every time you open somewhere", so if it were turned on folder by folder,
the explicit operations would be enough. The default is off (opt-in).

There are many points to follow (enumeration completion, each batch of streaming, quick filter #642, visible column switch #836,
display mode, DPI / theme re-application, locale switch, the landing of asynchronous role resolution #1105), and **if the entry points are counted,
some are always missed** (a hole of the same form as the gate-following of #1105). So **the mark is set not at the entry points but at the merge points**.

| Change | Merge point | Routes passing through |
| --- | --- | --- |
| Content | `sync_model_layout()` | All 16 routes that touch the model (replace, append, filter, node operations, watcher diffs) |
| Column configuration / header labels | `relabel_headers()` (via `install_metrics()`, and `update_column_headers()` of the locale switch) | The 6 routes that rebuild the columns |
| Asynchronous resolution of cells | `apply_resolved_cell_text()` | The landing of the "Status" column (#1105). The only content change that does not pass through `sync_model_layout` |
| Client width | `WM_SIZE` (only when the width changed) | Window resize, moving the splitter |

**The client width is a point to follow because it is the upper limit of the column width** (`fitted_width` → `clamp_width`).
A column stuck to the upper limit in a narrow pane has neither its content nor its column configuration changed when widened, so unless the mark is set here
it stays truncated and never fits again. Conversely, a column decided in a wide pane
stays sticking out of the screen when narrowed.

`sync_model_layout` / `relabel_headers`, which set the mark, have no `HWND`, so **the timer is armed in exactly one place,
`WM_PAINT`** (`autofit::arm_if_dirty`). A route that changed the content or columns always invalidates,
so drawing follows. It does not come while hidden, but the mark remains, so it fits when it appears.

**The execution is debounced** (`autofit::DEBOUNCE_MS` = 150ms). Re-arming `SetTimer` with the same ID
counts again from the start, so it does not run even once between the streaming batches that arrive every 256 items (`LISTING_BATCH_SIZE`),
and fits just once after the enumeration settles. However, **it is re-armed only when a new mark arrives**
(`autofit_armed`) — if it were re-armed unconditionally at every `WM_PAINT`, what is being measured would be not "quiet of the content" but
"quiet of drawing", and while the mouse is moved over the list (the hover redraw calls
`WM_PAINT` every frame) it would never clear.

If executed immediately, it would be a two-step jump of fitting to the 256 items of the first batch and re-fitting at completion, and
the cost of **one pass over the model** would pile up by the number of batches. The measurement of one pass (on this development machine, values from running `data()` and the estimate with
Japanese file names put into `FileItemModel`) is as follows.

| Count | debug | release |
| --- | --- | --- |
| 1,000 | 5.7ms | 1.1ms |
| 10,000 | 60ms | 10.6ms |
| 100,000 | 617ms | 108ms |

**While it is on, column widths are not saved.** Neither the result of autofit nor a width changed by dragging the header
is written to `ViewProperties.column_widths` (`stage_pending_widths` stops it). If written,
"the content width as last seen" would accumulate in the config for as many folders as were opened, and a user who turned it back off would be left with widths
they do not remember. The drag itself works, but only while looking at that folder, and
at the next change of content or columns it returns to the content width. The widths saved while it was off are intact, and turning the setting off
pulls them back into all tabs on the spot (`ViewSettingsController::apply_auto_fit_columns`).

There are 3 conditions under which the re-fitting is **put off**. In all of them the mark remains, so it fits at the next drawing after the condition clears.

- **While not in the details display** (there is no header). It fits when returning to details.
- **While a column is being dragged** (`ColumnState::resize`). The boundary being grabbed is written back by the next `WM_MOUSEMOVE`
  based on `resize.orig_width`, so replacing all the columns midway makes only the appearance jump. The decision is made
  **both when arming the timer and when it fires** — only suppressing the arming would let an already reserved timer fire
  in the middle of a drag if the boundary is grabbed within 150ms after arming. `finish_column_resize`, on release,
  re-arms what was put off (waiting for the next drawing would leave it unfitted as long as the cursor does not move).
- **While the client width is undetermined** (before `WM_SIZE`, or 0 while minimized). `clamp_width` reads width 0 as
  "no upper limit", so fitting as it is would settle on a width that does not fit on the screen.

After re-fitting, the `EDIT` of the open inline rename (#899) is made to follow the new name cell
(the same handling as `WM_SIZE`). Neither the resolution of the "Status" column nor the streaming batches fold up the edit, so **a route
that lands during editing really exists**.

There is one known delay. **Even if the asynchronous resolution of the "Status" column (#1105) lands on an off-screen row, it does not
re-fit on the spot** — `apply_resolved_cell_text` does not invalidate a row that is not visible, so the timer is not armed until
a `WM_PAINT` comes. The mark remains, so it fits when that list is next drawn.

### Automatic hiding of columns (#1422)

The details display has **no horizontal scroll**, and the name column also has a fixed width. Therefore, when the pane is narrow, the columns on the right
are cut off outside the pane and become invisible. While the setting `[columns] auto_hide` ("View › File list" in the settings dialog,
**default on**) is enabled, **as long as the total of the column widths exceeds the client width, columns are removed one at a time
from the lowest priority**. It is a feature for deciding which columns to keep by the user's importance.

Priority of keeping (high → low): **Name (never removed) > Location > Modified > Size > Type > Created > Tags >
Status > Zone > Date taken > Dimensions > Title > Artist > Album > Pages**

The priority is held by `ColumnDef.hide_priority` in the column registry. The Location column is the
main information in search results and tag aggregation, so it is kept next after the name. Example: at a width of 450px (96 DPI), with the default 4 columns (Name 240 / Size 100 /
Type 120 / Modified 152 = 612), Type and then Size are removed in this order, and Name and Modified remain.

- **Only the drawing is removed.** The manual visible set `visible_columns` (#836) is not rewritten, so the check marks in the header
  right-click column menu and the per-folder saved values remain as they are. If the pane is widened, the removed columns come back.
  Even if a column is newly added from the menu, it is removed immediately if it does not fit
  (the menu shows no note that it is "hidden").
- The decision (`auto_hide::effective_columns`) is a **pure function decided only by the column configuration, column widths and client width**.
  It carries over no previous result, so repeating narrowing → widening does not go back and forth. While the client width is
  0 (before `WM_SIZE`, or while minimized), it is regarded as undetermined and nothing is removed.
- The role resolution of the removed "Status" and "Zone" columns (#1105 / #1373) and the metadata columns (#1385) is not stopped. Whether resolution is needed is
  decided by the manual visible set, so the values are already in when the width comes back.

**There are 2 kinds of places where it is applied.**

| Change | Merge point | Routes passing through |
| --- | --- | --- |
| The column configuration is rebuilt | `install_metrics()` | The 6 routes that rebuild the columns (`set_columns`, visible column switch, applying saved widths, adding or removing the Location column, display mode switch, DPI / theme re-application) |
| Only the widths change with the column configuration unchanged | `refresh_auto_hide()` | `WM_SIZE` (when the width changed), right after **all-column** autofit, switching the setting (`refresh_column_layout`) |

`refresh_auto_hide` does not have the widths of removed columns at hand, so it rebuilds the columns from the visible set and the saved widths
(`ColumnState.widths`. It holds the results of drags and autofit for all columns, the Location column included) and
compares. It re-seats only when the visible columns change.

**There are 3 situations where it does not decide** (it is decided at the next resize).

- **While a column is being dragged.** `ColumnState::resize` holds the grabbed column by its sort-order index, so
  if the columns increase or decrease midway, it rewrites the width of a different column.
- **The commit of a drag.** If a low-priority column (for example Type) is widened, that column itself
  disappears the moment the hand is released.
- **Autofit of a single column.** The reason is the same as the commit of a drag.

With all-column autofit there is also the opposite direction. The hidden columns may come back
into the width freed by columns shrunk to their content. A column that came back has remained at its default width and has never been measured, so **"measure → decide again"
is repeated until there are no unmeasured columns** (a measured column is never measured again, so the number of rounds is capped by the number of columns).
The widths handed to the saving are passed together, once, for all rounds.

When used together with always-autofit (#1829), it proceeds as: re-fitting makes the total overflow → a column is removed,
and settles there. When a column is removed `install_metrics` sets the re-fit mark, but the width of each column
does not depend on the other columns, and the remaining columns already fit. Therefore `run_pending` clears the mark right after, and
a second re-fit does not occur.

### Group display (#880)

In the details (`List`) display and the grid (`Grid`) display (#1291), group headings can be inserted by name (initial letter) / type / modified date / created date (#1500) / size band / the 6 kinds of metadata (#2570, below). The criterion is switched with the popup that "Group By..." (`group-menu`) of the View menu opens (`group_menu`. A radio of 12 items including "No Grouping", built the same way as the sort popup, and the selected item merges into the existing dispatch as `group-by-*`), and is persisted per folder to `ViewProperties.group_role` (the #478 route). The 2 date roles share the same buckets and heading labels, "Today / Yesterday / This week / Last week / This month / This year / Older / Unknown date".

The design is divided into 2 stages.

- **Collapsing is done on the model side by dropping items from the visible index.** `FileItemModel` builds `view` with the projection `order` → quick filter → stable distribution into group buckets, and removes the items of collapsed groups from it. No "hidden index" appears in the visible index space, so the consumers that handle indices — selection, check, keyboard movement, rectangle selection, incremental search, the status bar's count — need **no change at all**.
- **Headings are extra rows known only to the view (`Layouter`).** `GroupLayout` holds the mapping between visible index ↔ row number, and `row_rect` / `hit_test` / `visible_range` / `indices_in_rect` / `offset_to_reveal` / `content_height` speak, as before, in **the model's visible index space**. A hit test that points at a heading row is `None` in `hit_test` and can be picked up with `hit_test_group_header`.

Only the grid geometry is separate (`layouter/grid_groups.rs`). The details display is an equal-height model of "1 row = 1 item, a heading is also 1 row", so row number → y is a linear expression, but in the grid, 1 cell row carries `number of columns` items and the height of the heading band also differs from the cell height, so a linear expression does not hold. So it precomputes a **block sequence** stacking "the leading non-group block (`..`) → for each group, 'heading band + `ceil(count / columns)` cell rows'", and gives it the top y. The `Layouter` setters that change the number of columns, the cell dimensions or the group composition always rebuild this precomputation (if the rebuild is dropped, a block with the old number of columns remains only right after a resize and the hit testing is off).

`GroupLayout` is also held in the grid, and its role there is the **reading order** (the order with headings and items lined up in one column). The shape of the tree exposed to assistive technology is the same in both modes, and what differs is only the placement on the screen.

Conventions for the order:

- **The sort body (`key_cmp` / `order`) is not touched.** Grouping is a later-stage projection that stably redistributes the already sorted display order, so the order within a group stays as the current sort. The invariant of `order`, "sorted by the current sort role", is depended on by the binary search of diff insertion (#538) and the background sort (#540).
- **`..` (`ParentDir`) belongs to no group** and remains at the head as a single row of visible index 0. This is because the convention of excluding `..` from the check targets (`controller::is_protected`) judges by "display index 0 and the name is `..`".
- The bucket order is **defined as ascending, and in a descending sort the order of the groups is reversed as a whole**. Otherwise a non-monotonic order would result, "the headings are A→Z but the contents are Z→A".
- The reference time of the date buckets is captured **only once** each time the projection is built and passed to all items. If the current time were taken for each item, the same rebuild would split into "Today" and "Yesterday" at the moment of crossing midnight.
- The group key is **locale-independent** (the number of the sort order + lowercase text), and only the display label is locale-dependent. Collapsing is identified by the key, so it stays collapsed even if the language is switched.

Implementation notes:

- The count and the group row configuration are synchronized with `sync_model_layout()` **always at the same time**. If only the count is updated and the row configuration is forgotten, the rows shift by the number of heading rows, and it surfaces as "the row clicked and the row selected are off by one".
- What `sync_model_layout()` reads is not its arguments but `state.model`. **A route that replaces the model calls it after re-seating** (#1978). In the reverse order, what goes into `Layouter` is the count and group configuration of one generation ago, and there is no route that fixes it afterwards — none of `WM_SIZE`, `update_scrollbar`, `ensure_visible` and `set_visible_columns` touches the count, so until someone next touches the model, the rows drawn, the scroll range and the hit testing remain based on the old count.
- The click handling of headings is placed **before** the start decision of the rubber band (#838). A heading row is not "a margin without a row", so if placed after, dragging from a heading starts a rectangle selection.
- The hit test of a heading **does not look at x**. A heading is drawn across the full client width, so clicking in the margin to the right of the total column width also makes the collapse work.
- The count of the 0-item placeholder (#897) is counted as **the total count including the collapsed items**. With the visible count, "This folder is empty" would appear the moment all groups are collapsed.
- The collapse state is not saved. It is kept across the watcher's diff updates, but returns to all expanded on an `F5` refresh or when the folder is reopened.

#### Keyboard and assistive technology (#1292)

While the details display is in group display, **←** collapses "the group the focused row belongs to" and **→** expands a collapsed group. When collapsed, the focus **moves to the heading** (shown with a 1px frame), and from there **→** / **Enter** / **Space** expands, and **↑** / **↓** moves out to the adjacent item row.

← / → during group display are **used by this collapse / expand**, so `[navigation] side_arrow_go_up` (#1482. ← in the left pane / → in the right pane go to the parent folder) does not take effect. In the details display without group display, ← / → are not consumed within the view, and the view only sends `ILVN_LEFT_ARROW` / `ILVN_RIGHT_ARROW` to the parent (the setting and the decision of the pane's left or right are on the parent side).

When `[navigation] wrap_cursor` (#1482. Edge looping) is enabled, where ↑ / ↓ have nowhere to go, it wraps around to the **item** at the opposite end. It does not land on a heading. It does not wrap during Shift. The route differs by display mode.

- **Details display**: a heading is not a stopping point for ↓ (one does not get onto a heading from an item with ↑ / ↓). `input::wrap_target` wraps the first ↑ / last ↓ on an item, and `group_focus::wrap_keep` wraps the case with no destination for ↑ / ↓ while a heading has the focus (↑ on the first heading, ↓ on the heading of a collapsed last group).
- **Grid**: a heading is also a stopping point, so ↑ on the first item first gets onto its own heading, and ↑ from there wraps to the end. ↓ at the last stopping point (the last item, or, if the last group is collapsed, its heading) wraps to the first item. The case with no destination on an item is `grid_group_nav`, and on a heading it is `group_focus::wrap_keep`.

**In the grid ← is horizontal movement, so it cannot be taken** (#1291). Instead, **headings become stopping points of vertical movement**. ↑ gets onto its own heading from the first cell row of the block, and ↓ gets onto the heading of the next group from the last cell row of the block. ←, →, Enter and Space after getting onto a heading are common with the details display.

**Even on a heading, up and down are solved by the grid geometry.** If it were reduced to the arithmetic of the visible index space (the rule of the details display), pressing ↓ from the heading of a collapsed group would move to the cell beyond it **skipping the next heading**, and furthermore **collapsing all groups would exhaust the visible items and make it impossible to go beyond the first heading**. ↓ on a collapsed group goes to the heading of the next group, ↓ on an expanded group goes to its own first cell, and ↑ goes to the last item of the preceding block (its heading, if that block is also collapsed).

**During range extension with Shift, headings are not stepped on** — stopping at an element that cannot be selected would give "the selection does not grow however much Shift+↓ is held". Even when Shift+↑ / Shift+↓ is pressed with a heading focused, it does not drop to a single selection but extends the range, **keeping the anchor**, to the item beyond the crossing (this handling is the same in the details display). PageUp / PageDown also cross headings for the same reason (if one is caught at a group break midway through an operation that jumps a screenful, the number of presses and the distance advanced no longer correspond).

- **The state of a heading having the focus is needed** so as to make a round trip possible. The moment it is collapsed, that row disappears from the visible index and `SelectionManager::current()` becomes `None`, so without it this would be one-way: "can be collapsed with ← but cannot be brought back with →".
- The focus on a heading is held by `ViewState::focus_group` only within the view. `SelectionManager` is unmodified, and the convention of the visible index space (the 2-stage design above) does not change either. Reading goes through `group_focus::focused`, which validates against the current number of groups and the geometry and drops out-of-range values (so as to avoid scattering clears at each entry point whenever the sort or the group criterion changes).
- **Only the keyboard can enter the heading focus.** It is always released the moment the mouse is pressed, and the mouse behavior of #880 does not change.
- **Space on a heading arrives as a command, not as a key of the view** (#3122). With the default bindings `Space` is bound to `IDM_SELECT_TOGGLE`, and the list key filter forwards it to the main window before the view's `WM_KEYDOWN`, so the `VK_SPACE` branch of `group_focus::handle_keydown` is not what the app runs; the meaning on a heading belongs to the command, whatever key it is bound to. The command first asks the view (`ListViewOperation::toggle_focused_group` → `group_focus::toggle_focused_header`, which takes its meaning from the same `action_for`) and marks the cursor row only when no heading has the focus — in the grid ↑ / ↓ onto a heading keep `current`, so a toggle that looked only at `current` marked the item behind the heading. That route does not send `ILVN_GROUP_CHANGED` (the command holds `&mut WindowState`, and the synchronous notification would re-enter the parent); the command resyncs the roles itself.
- To assistive technology (MSAA / UIA), headings are exposed as **siblings of the rows**, with the name (label and count), the expansion state, and the execution of collapse / expand. For details, see `docs/dev/development/accessibility.md`.

---

## 6. The two systems of selection

`ListViewOperation` distinguishes 2 kinds of "selection".

| System | Meaning | Main methods |
| --- | --- | --- |
| Highlight selection / focus | The cursor position, inverted display | `set_selected_item` / `get_selected_item_index(es)` / `get_focused_item_index` / `remove_selection_and_focus` / `clear_all_selection_and_focus` |
| Check set | The target of file operations | `is_selected` (check test) / `toggle_selection` / `select_all` / `has_any_checked` |

`..` (the parent folder, display order 0) is **excluded from the check targets** (`is_protected` in `controller.rs`).

### Bulk marking

The check set can be operated in bulk with patterns and comparison results.

| Method | Function |
| --- | --- |
| `mark_by_pattern(spec)` | Moves the checks of the rows matching the pattern as `spec` says (the default is adding while keeping the existing checks, #860 / #1487) |
| `toggle_mark_by_pattern(spec)` | Clears if the matching rows are all checked, otherwise adds (#860. It does not look at the action switch of `spec`, and uses only the narrowing of the target) |
| `invert_checks()` | Inverts the checks of all rows except `..` (#860) |
| `mark_by_compare(other, criteria)` | Checks the matching rows by comparing against the index of the opposite pane (#861) |

The matching rule is `NameMatcher`, common with the quick filter (#642). The order of discrimination is 3 stages: a `m/…/` regular expression
(#1444) → a wildcard mask containing `*` / `?` (#859) → substring match (#642).

Bulk pattern marking also evaluates metadata conditions (`width:`, `taken:` and so on, #2572). Only values that have been scanned can be used, so when the displayed rows include unscanned files (`mark_awaits_metadata()`), the mark is not applied on the spot; instead a wait is placed on the tab, a full scan is started, and it is applied once on completion (#2578. `OmnibarController::mark_or_defer`). A pattern mark confirmed later cancels the earlier wait.

The marks put on are not cleared by a list update as long as the same folder is being viewed ([Keeping the cursor, marks and scroll position across updates](#keeping-the-cursor-marks-and-scroll-position-across-updates-1407)).

**The marks from before the last file operation can be restored** (#1394, `mark-restore`). At the entry points of file operations and drags, `checked_paths()` is saved, paired with the location at execution time, for just one generation (`window_state/mark_memory.rs`). Restoration is done only when the same location is being displayed, through `set_checks_by_path`, so the matching rule (real path, replacement, `..` exclusion, no fallback to the name) is the same single one as the carry-over above. For the details of the specification, see the [command list](../operations/commands.md#restore-marks).

There are also **commands that additively mark from the cursor onward / backward, and a range mark from the position of the last mark** (#1346). For the details of the specification, see the [command list](../operations/commands.md#mark-from-cursor-to-end).

There is also a **command that additively marks, in bulk, the displayed rows with the same extension / the same base name as the cursor row** (#1459). For the details of the specification, see the [command list](../operations/commands.md#mark-same-extension).

There is also a **command that copies the marks of the active pane to the opposite pane by name (or the reverse)** (#1459 M3). For the details of the specification, see the [command list](../operations/commands.md#copy-marks-to-other-pane).

### Range selection with the keyboard (#1423)

`Shift+↑` / `Shift+↓` / `Shift+End` / `Shift+PageUp` / `Shift+PageDown` (also `Shift+←` / `Shift+→` in the grid), and `Ctrl+Shift+Home` / `Ctrl+Shift+End` (range selection to the beginning / the end, #1390) extend the highlight range from the anchor to the focus and at the same time make the **check (the target of file operations) follow**. Without it, the inverted display would cover multiple rows while the target of delete and copy would be just the one focus row (that was the case before #1423). This linkage is to align with the conventions of Shift / Ctrl click (#600) and the rubber band (#838).

- **The base is the check set at the time the range was started** (`SelectionManager::range_base`). The result is "base ∪ rows within the range", and marks put on earlier with `Space` or `G` remain even outside the range. A row that left the range by turning back returns to its state in the base. This differs from Shift click, which clears and replaces the marks outside the range. On the keyboard it is assumed to be used in combination with `Space`, so making it a replacement would erase the marks accumulated by a single press of `Shift+↓`.
- **The conditions for discarding the base** are when the checks are written by a route other than a range operation (`Space`, pattern marks, select all, and so on), and when the anchor is moved (movement or click without modifiers, replacement of the list, sorting, filter). The write entry is consolidated into the single `checked_mut` / `set_anchor`. Only the range-extending operations (`select_range_to` / `extend_range_to`) keep the anchor, so they do not discard the base.
- Shift click also puts the checks with a range check (it comes right after clearing everything, so the base is empty). Therefore, when a range made by Shift click is shrunk with `Shift+↑`, the checks of the rows that left are also removed. The marks put by the rubber band and Ctrl click enter the base as marks that came from outside the range, like the marks of `Space`.
- With one keystroke, only the rows corresponding to the difference from the previous range are moved. Even when held down in a list of 100,000 items, it does not rebuild everything.
- `..` is not checked even by the linkage.
- Edge looping (`[navigation] wrap_cursor`, #1482) applies to **↑ / ↓ without modifiers only**. `Shift+↑` / `Shift+↓` stop at the edge, and the range never jumps to the opposite end.
- Arrows without modifiers move only the cursor without changing the marks. Explorer's operation of "moving only the file cursor without changing the selection" (`Ctrl+arrow`) is already covered by this. Therefore no cursor-only operation is assigned to `Ctrl+arrow` (`Ctrl+←` / `Ctrl+→` are already assigned to drive cycling #1491, and `Ctrl+↓` to the tab list #1392. `Ctrl+Space` falls to the toggle of `Space` through the modifier fallback).
- The entry points merge into the 2 of the controller, `on_nav` / `on_move_to`. The route that crosses from a group heading with `Shift` (`group_focus::extend_to_item`) also passes through `on_move_to`. The `Ctrl+Home` / `Ctrl+End` family (#1390) arrives via the private message `ILVM_NAV_EDGE` from the command to the view and enters, through `input::apply_nav`, the same route as an actual key press (whether to extend the range is decided by the message's argument, not by the key state of `Shift`).

### Selection from assistive technology (#2231)

Selection requests from assistive technology such as screen readers (`accSelect` of MSAA, `SelectionItem` of UIA) also make the **check (the target of file operations) follow**, with the same convention as a click. Without it, only when multiple rows are selected with assistive technology would they be shown inverted yet not be the target of delete or copy. MSAA has no means of operating the check of an item, so without the linkage an MSAA client could not make multiple items the operation target.

| Request | Equivalent user operation | Check |
|---|---|---|
| Replace (`SELFLAG_TAKESELECTION` / UIA `Select`) | Click without modifiers | Unchanged |
| Range (`SELFLAG_EXTENDSELECTION`) | Shift click | Replaced by the range |
| Add (`SELFLAG_ADDSELECTION` / UIA `AddToSelection`) | Ctrl click (add) | Checks all the highlighted rows (changes nothing if the rows are already selected) |
| Remove (`SELFLAG_REMOVESELECTION` / UIA `RemoveFromSelection`) | Ctrl click (remove) | Unchecks that row |
| Add / remove a range (a combination of `EXTENDSELECTION` with `ADDSELECTION` / `REMOVESELECTION`) | (no counterpart) | When adding, checks all the highlighted rows as with "Add"; when removing, unchecks the span from the anchor |

- For adding / removing a range, the highlight is of the accumulating type (the rows added earlier remain even if the range is shrunk), so the checks too are added and removed directly without holding a range base. If the base method of the keyboard range selection (#1423) were used, shrinking would leave the highlight but remove only the checks.
- `..` is not checked even by the linkage. The tree has no checks, so it does not make them follow.
- The UIA `Toggle` inverts, as before, only the check of that row without accompanying the highlight (equivalent to `Space`).
- The entry points merge into the single `on_accessible_select` of the controller.

### Rectangle (rubber-band) selection (#838)

Pressing the left button in a **margin without rows** of List / Grid and dragging stretches a selection rectangle, and the items that intersect are selected (in the details display, the margin to the right of the column width also becomes a starting point). The tree is a single-selection view, so it is out of scope.

- The separation from internal D&D is the **press position**. On a row it is D&D, in a margin it is the rubber band. Both wait for the threshold to be exceeded with `DragDetect`, so if released below the threshold, it becomes a margin click as before (clearing all selection and checks).
- Without modifiers it **replaces** with the content of the rectangle, and with `Ctrl` it is an **addition** to the selection at the time the drag started. The rectangle is rebuilt as "the start state + the current rectangle" at every movement, so a row that left by shrinking the rectangle returns to its state at the start.
- **The check (the target of file operations) also follows.** It is the same convention as Shift / Ctrl click (#600); without the linkage, the rows enclosed by the rectangle would be shown selected yet not be the target of copy / delete. `..` is not checked even by the linkage.
- The intersection test is `Layouter::indices_in_rect`. **The details display decides by the y direction only** (because the rows look like they occupy the full width), and the grid uses intersection with the cell rectangles.
- The starting point of the drag is held in **content coordinates**, so even if the content moves by the auto-scroll of edge hover (sharing the same `AUTOSCROLL_TIMER_ID` as D&D; they do not occur at the same time), the grabbed position stays fixed relative to the items. The scroll continues even when it is dragged outside the view.
- It is aborted by `Esc` and by loss of capture, and returns to the selection, checks, focus and anchor at the start (`SelectionManager::snapshot` / `restore`). What actually resolves `Esc` is **the key filter side** (`keyboard::navigation`), which, while in progress, looks at the process-global `is_rubber_band_in_progress()` and releases the capture **without showing the exit confirmation** (the same mechanism as `is_drag_in_progress()` of internal D&D). The filter runs before the view's `WM_KEYDOWN`, so the `Esc` branch within the view alone cannot stop the exit confirmation.
- **If the order of the list changes during the drag, the rectangle is cut off** (the current selection is left as it is). What the copy holds is display indices, so inserting, deleting or reordering rows (applying watcher diffs, replacing the list, sorting) would make them point at different items. The live selection is remapped by stable ID, so it is not touched. Detection is by `SelectionManager::structure_epoch` (#802), which avoids making the side that changes the structure responsible for "remembering the rubber band".
- The first rectangle is built not at the press point but at **the cursor position at the time of returning from `DragDetect`**, and the released coordinates are also reflected on commit. `DragDetect` waits until the threshold is exceeded before returning, so at the press point, a case released right after exceeding the threshold (the following `WM_MOUSEMOVE` never comes even once) would miss the rows it crossed.

### Selection summary (#680)

`selection_summary()` returns, for the status bar, "count / total size of files only / whether files are included". What it counts is **the same set as the target of operations** (the same rule as `Pane::get_selected_file_items`): the check set if even one check (mark) exists, otherwise the one focus row (`..` is not counted). The highlight is effectively the single cursor row, so counting the highlight would show "1 selected" however many rows are marked, which disagrees with the number operated on (#2424). It is called at every selection change, so when there are marks it is cached keyed on `SelectionManager::check_epoch` (a counter advanced by writes to the check set), and a notification where only the focus moved does not re-aggregate. The fallback to the focus row is O(1), so it is not cached. Aggregation is done on the model without cloning `FileItem`, and the scan amount is kept to the number of marks (it does not depend on the total count of the list).

---

## 7. Notifications to the parent (`ILVN_*`)

In place of the native ListView / TreeView `LVN_*` / `TVN_*` / `NM_*`, the view sends its own codes to the parent carried on `WM_NOTIFY`. The system's `NM_*` / `LVN_*` are `0xFFFFFE00` and above, so they do not collide with the low own values (in the `0x1B00` range). The parent branches on `NMHDR.code` and identifies the source pane by `NMHDR.idFrom`.

The "Handler that processes it" in the table below is **which receiving side has the branch**, and does not match the display mode of the sending side (described later).

| Code | Meaning | Handler that processes it |
| --- | --- | --- |
| `ILVN_SCROLL_BEGIN` | Scroll started. Stops the submission of new role resolution | list |
| `ILVN_SCROLL_END` | Scroll stopped (120ms after the last operation). Re-submits with the current visible range | list |
| `ILVN_VIEWPORT_CHANGED` | The visible range changed (during scroll, resize). Calls `update_viewport` | list / tree |
| `ILVN_EXPAND_NEEDED` | Expanded in the tree but the children are not yet loaded. Taken with `take_pending_expand` | tree |
| `ILVN_GOT_FOCUS` | This view gained the focus. Switches the active pane | list / tree |
| `ILVN_ITEM_ACTIVATED` | Activation of the focus row (double-click on a row / Enter). To enter / execute | list |
| `ILVN_BLANK_DBLCLK` | Double-click in the margin (an area without rows). If the setting is on, go to the parent folder (#1506) | list |
| `ILVN_BACKSPACE` | Backspace. During a search it trims the end of the query; otherwise it goes to the parent folder (in a place without a parent, to `drives://` if the setting is on, #1482) | list / tree |
| `ILVN_LEFT_ARROW` / `ILVN_RIGHT_ARROW` | ← / → in the details display, without group display, without modifiers. If the setting is on, ← in the left pane / → in the right pane goes to the parent folder (#1482) | list |
| `ILVN_TREE_SELECTION_CHANGED` | The selected node of the tree changed by a user operation (not sent for the programmatic `select_node`) | tree |
| `ILVN_TREE_EXPANSION_CHANGED` | The expansion / collapse of the tree changed by a user operation. Used for the watch to follow (#537) | tree |
| `ILVN_DROP` | The drop of internal D&D was confirmed. Taken with `take_pending_drop` (#587) | list / tree |
| `ILVN_HEADER_CLICK` | A sort request by a column header click. Taken with `take_pending_sort` (#540) | list |
| `ILVN_COMMAND_TARGET_CHANGED` | The target of commands changed (#677). Makes availability, status and preview follow | list |
| `ILVN_COLUMN_RESIZED` | A column width change was confirmed (drag #834 / autofit by double-clicking a boundary #1499). Taken with `take_pending_column_widths` | list |
| `ILVN_ICON_SIZE_CHANGED` | The change of the display step by Ctrl+wheel was confirmed. Taken with `take_pending_icon_size` (#883) | list |
| `ILVN_RENAME_COMMIT` | The inline rename was confirmed. Taken with `take_pending_rename(_node)` (#899 / #1050) | list / tree |
| `ILVN_SPRING_NAVIGATE` | Entering a folder by lingering during a drag. Taken with `take_pending_spring` (#902) | list |
| `ILVN_GROUP_CHANGED` | The display order within the view changed by collapsing / expanding a group heading (#880) | list |
| `ILVN_MIDDLE_CLICK` | The middle button was released on a row. Taken with `take_pending_middle_click(_node)` (#1418) | list / tree |
| `ILVN_TREE_MODIFIER_CLICK` | A tree node was left-clicked with a modifier key. `(node, destination)` is taken with `take_pending_modifier_click_node` (#1468) | tree |

The receiving side is split into `listview_notify_handler.rs` (18 codes) and `treeview_notify_handler.rs` (10 codes), and codes such as `ILVN_VIEWPORT_CHANGED` that both branch on are sorted by the sender ID.

**Sending is not split by display mode.** The view has a `wnd_proc` common to the 3 modes, and only some of the sending side has a mode guard. As a result, there are 3 codes that a tree-mode view sends but that have no branch in `treeview_notify_handler.rs` and pass straight through.

| Code | Why the tree also sends it | Why it may pass through |
| --- | --- | --- |
| `ILVN_SCROLL_BEGIN` / `ILVN_SCROLL_END` | `on_scroll_activity` of `WM_VSCROLL` / `WM_MOUSEWHEEL` has no mode guard | The tree's role resolution does not pause/resume and follows with `ILVN_VIEWPORT_CHANGED` alone |
| `ILVN_COMMAND_TARGET_CHANGED` | `wnd_proc` calls `notify_command_target_if_changed` **on every message** after `dispatch`. Even a click or arrow key in the tree changes the summary of `SelectionManager` | The availability of commands, the status and the preview are decided by the selection in the content pane |
| `ILVN_ITEM_ACTIVATED` | The `VK_RETURN` route of `WM_KEYDOWN` has no mode guard (only the `WM_LBUTTONDBLCLK` side narrows to `List` / `Grid`) | Entering in the tree is handled by node selection (`ILVN_TREE_SELECTION_CHANGED`) |

`ILVN_HEADER_CLICK` / `ILVN_COLUMN_RESIZED` are not actually sent in the tree, because the header height is 0 and the hit test cannot hold.

`ILVN_COMMAND_TARGET_CHANGED` is sent not "every time the selection changes" but only "when the summary of the operation target changes". The summary (`CommandTargetSummary`) is 6 values: whether there are checks, whether there is a focus, whether the list is empty, the focus row, the highlight selection count, and the version of the check set (`check_epoch`, #2424. It makes the status bar's count follow even for an operation such as mark inversion where neither `has_checked` nor the focus changes and only the marks change. When there are 0 marks it is a fixed value, so that enumerations and diff applications, which write to the check set at every count update, do not increase notifications), derived from `ViewState` after every message and compared with the previous one. The sending side does not remember state, so **even if the routes that change the selection within the same list increase**, no notification is missed. Even with 100,000 items selected, the comparison is O(1).

**The summary does not hold "which list" (#1569).** The focus row is a display index, so in a folder move where the cursor index is the same before and after, such as `IDM_NAV_UP`, the summary does not change and not a single notification is sent. The comparison is made in one place, at the exit of `wnd_proc`, and `set_model` (cursor to 0) → the return of the selection are both direct calls from outside the view, so no window message runs in between = **the intermediate state is not observed, and if the final states match, no notification occurs**. Therefore **a party that wants to follow the replacement of the list must update from the confirmation point of the move instead of relying on this notification** (the preview calls `PreviewController::update_for_selection` from `apply_items_to_pane` of `DirectoryListingController` and from the first streaming batch, and redraws only when what it shows changes).

There are also private messages between views (the `WM_USER` range). `ILVM_DRAG_OVER` / `ILVM_DRAG_LEAVE` are used to drive the drop-target highlight common to internal and external D&D, and `ILVM_INLINE_FINISH` is used as a buffer so as not to destroy the inline rename `EDIT` within its own message handler.

---

## 8. Operations and interaction

### Sort (#540)

The sort specification is a `SortSpec` (a primary key + secondary keys, at most `MAX_SORT_KEYS` = 3, #1462), and each key has `(SortRole, descending)`. The comparison (`key_cmp`), after `..` first and directories first, compares each key in order **in that key's direction**, and if all keys are equal, stabilizes by name. The last name tie-break follows **the direction of the primary key**, so the order of a specification without secondary keys matches exactly that before #1462.

There are 2 entry points. A click on a column header has the view confirm the `SortSpec` and send `ILVN_HEADER_CLICK`, and the sort commands (#1480, the palette, the popup of the View menu, `[keybindings]`) build a new specification from the active pane's current value. Both merge into `ViewSettingsController::request_sort`, where the route is chosen by the item count.

The way of building the specification is aligned to "**an operation that changes the primary key's criterion deletes the secondary keys, and an operation that changes only the direction keeps the secondary keys**".

| Operation | Result (method of `SortSpec`) |
| --- | --- |
| Click (primary key's column) / `Ctrl`+click (primary key's column) | Reverses the primary key's direction, keeps the secondary keys (`with_primary_descending`) |
| Click (any other column) | A single ascending sort of that column (`single`) |
| `Ctrl`+click (a secondary key's column) | Cycles ascending → descending → removed (`toggled_secondary`) |
| `Ctrl`+click (an unused column) | Appended at the end as an ascending secondary key. If full, replaces the last secondary key (`toggled_secondary`) |
| `sort-by-*` / `sort-next-role` / `sort-prev-role` | Changes the primary key's criterion (keeping the direction) and deletes the secondary keys (`with_primary_role`. Does nothing for the same criterion) |
| `sort-ascending` / `sort-descending` | Changes only the primary key's direction (`with_primary_descending`) |
| `sort-then-by-*` | Same as `Ctrl`+click (`toggled_secondary`) |
| `sort-clear-secondary` | Deletes all the secondary keys (`cleared_secondary`) |

`ItemModel::sort_role()` / `descending()` return the primary key. It is also the primary key's direction that reverses the bucket order of the group display (#880). The reflection of the calculated folder size (#1426) re-sorts also when the size is included **only in a secondary key** (`SortSpec::contains`).

- **Under 50,000 items**: synchronous sort with `set_sort()`.
- **50,000 items or more**: takes a snapshot of the keys and the display order with `sort_snapshot()`, submits it to `SortJob` (Concurrent lane), and applies `apply_sorted_order()` on the completion notification. If a snapshot cannot be taken (a non-flat model) or `JobManager` is absent, it falls back to synchronous. A job in progress is canceled by a re-request (re-clicking the header, a command).

The number of secondary keys affects neither the 50,000-item boundary nor the mechanism of the background sort. `SortKey` has the values of all roles from the start, so the same snapshot suffices, and `SortJob` and the completion notification just carry the `SortSpec` by value. The synchronous fallback upon a generation mismatch also re-applies the requested specification, secondary keys included.

The background sort does not update the model's sort state until it completes, so the ascending / descending toggle decision is based on **the last requested value held by the view, not the model** (`SortRequest.requested`). Neglecting this, a re-click before completion does not switch the direction correctly. The requested value is recorded by the view itself at the time of the press in the header, and by `request_sort` with `note_requested_sort()` in a command. The checks of the menu / palette also read the same requested value (`current_sort()`). The basis is reset by `set_model()` (a new list). When the result of a background sort is discarded because the tab was deactivated, it is also reset by `forget_requested_sort()`, and the checks and the toggle basis return to the model's actual order.

Every route **remaps the selection, checks, focus and anchor by stable ID** and keeps the scroll offset (`reorder_with_selection`). Columns that are not sort targets (Location, Status, Zone, Tags) issue no request even if their header is clicked.

The cleanup of `reorder_with_selection` runs **only when the display order actually changed**. Folding up an inline rename (#899) being edited is included there, so a call that changed not a single position (a natural-order switch where the setting had the same value, the reflection of a calculated folder size whose position does not change) never discards a rename in progress.

### Reflection of calculated folder sizes (#1426)

When the folder size calculation (#39) finishes, the result goes to both the display (the cell text of the Size column) and the **comparison key** (`apply_measured_sizes()`). If sorting by the Size column, it re-sorts on the spot, and the measured folder moves to the position of its real size. Folders not measured are still treated as 0 bytes.

- The re-sort is done inside `FileItemModel`, and the invariant that `order` is sorted is recovered at the same time as the reflection (if only the keys were rewritten, the binary search of the next watcher diff would insert at a wrong position).
- At every reflection, the tab's `sort_generation` is advanced, making a background sort in flight (sorting with the keys from before the calculation) a generation mismatch. The request itself is not discarded, and `handle_sort_done` re-applies it synchronously.
- The resolution layer is re-seeded only when the display order **actually** changed (the same cleanup as `apply_sort_sync`). Even while sorting by the Size column, it is quite normal for the measured row to stay at the same position (measuring the folder at the end in ascending order, or when there is only 1 target), so the decision is made not by the fact of re-sorting but by the difference in the result.

### Sorting the metadata columns (#1385)

The display of the metadata columns resolves only the visible range, so off-screen rows have no values. Therefore sorting
has a separate route. **Only when the sort specification (primary or secondary key) includes a metadata role (`SortRole::Metadata`)**,
it reads all the unscanned files of the displayed folder with `MetadataScanJob` (Concurrent lane) and distributes them
to both the comparison key (`SortKey.metadata`) and the cell display **once, at completion**
(`MetadataSortController`). The reason for not distributing in small portions along the way is to avoid the list continuing to be reordered during the scan.

- **Items without a value are placed at the end in both ascending and descending order** (this is intentionally different from "no value goes first" of the Created column.
  Most rows of a metadata column are empty, so putting empties first would push the target rows off the screen). The reversal of direction applies only to the comparison between rows that both have values. Rows without values are ordered
  among themselves by the name tie-break (the primary key's direction). **The presence of a value is judged per field being sorted**
  — an MP3 that has only a title is without a value when sorting by date taken (`MetadataSortValues::has`).
- Comparison of values: date taken and page count are numeric, image size is the pixel count (width if equal), and title, album and
  artist (multiple values joined with `"; "`) are **in case-insensitive code order** (the natural order and
  matching rules of the name column are not applied). The lowercased comparison string is made only once, at the time the value is put in
  (`MetadataSortValues`).
- The comparison key distinguishes "unscanned" from "scanned with no value". Non-files (folders, `..`) are
  scanned from the start. A row rebuilt by a watcher diff returns to unscanned and is not ordered by the old value.
- There are 4 entry points that start a scan: `request_sort` (all routes, including header clicks and `Ctrl`+click),
  the group setting (`set_group_role`. Menu, command), the completion of an enumeration (a folder whose saved sort specification or group criterion
  is metadata. Not started on the intermediate batches of streaming), and after a batch of watcher diffs. A second one is not thrown to a tab
  that has a scan in flight, and the remaining unscanned portion is picked up again at completion. At the same entry points, if neither sort nor grouping
  includes metadata any more, the scan in flight is canceled (so as not to keep reading a large folder on a NAS
  when going back from a mistakenly pressed date taken to name. While grouping is metadata, it is not canceled even if the sort is returned).
- The switching of natural order (#1357) rebuilds only the name-derived comparison keys and carries over the scanned metadata and the calculated
  folder sizes.
- The scan target is all items regardless of the quick filter (because the sort order is decided over the whole model independent of the filter).
- On the routes that replace the list's model (enumeration completion, the first streaming batch) and the route that closes a tab,
  the scan in flight is canceled. The stable IDs in the result belong to the model at the time of submission, and in the new model they
  point at different items. The results of items whose modified time or path changed during the scan (update, rename) are also discarded, and they are
  re-read, still unscanned. A rename keeps both the stable ID and the modified time, so it can be told apart only by the path.
- The cleanup of the reflection is the same as for the calculated folder size (#1426) (the model re-sorts itself and
  advances the tab's `sort_generation`).
- Metadata can also be a grouping criterion (#2570. `group-by-date-taken` / `-dimensions` / `-title` /
  `-artist` / `-album` / `-pages`). The buckets are as follows.
  - Date taken: the same date buckets as the modified date.
  - Artist, album: one group per value. Case-insensitive, and the heading is the smallest of the members' original spellings
    (independent of the order). Multiple artists are treated as a single value joined with `"; "`, so
    "A; B" is a separate group from "A".
  - Title: the initial letter (same as the name grouping).
  - Image size: bands of pixel count (up to VGA / up to Full HD / up to 4K / over 4K. The upper-limit pixel count is included).
  - Page count: 1 / 2–10 / 11–100 / 101 or more (0 pages is no value).
  - Folders: a dedicated group, at the **front** in both ascending and descending order (aligned with the directories-first of the sort).
  - No value: the group at the **end** in both ascending and descending order. The presence of a value is judged per field.
  The scan occurs when the sort or grouping specification has metadata, and the groups are rebuilt at completion.
  During the scan, all files are gathered in "no value".

**Do not make Cloud Files placeholders get fetched.** Property handlers read the file body,
so items whose attributes have `RECALL_ON_DATA_ACCESS` or `OFFLINE` set are opened with `GPS_FASTPROPERTIESONLY`
(`infrastructure::item_metadata::store_flags_for`). Both the resolution of the visible range and the full scan pass through this one
function.

### Restoration from the persistent cache (#1415)

The result of the folder size calculation is recorded in `FolderSizeCache` (`application/folder_size_cache.rs`, shared by all windows), and, if there is a change, written to `folder_sizes.toml` along with saving the settings (`save_config`). At the confirmation of the list (`apply_items_to_pane_with_memory` of the active tab, and `handle_list_dir_complete` of a hidden tab; both right after `set_model`), `FolderSizeController::apply_cached_sizes` looks up the cache for each folder row and applies `apply_cached_cell_text()` and `apply_measured_sizes()` to the rows that hit. It is not applied to the first streaming batch (because it is rebuilt at confirmation).

- The value of `cell_overrides` is `CellOverride { text, stale }`, and a cell derived from the cache (`stale`) is drawn faintly, with its text color brought close to the background. `≈` is also added to the string — in high contrast the color difference disappears, so it is distinguished by shape too. A value measured on the spot (`apply_resolved_cell_text()`) overwrites it with `stale: false`.
- The key is the canonical URL of `canonical_url_of`, and the matching is `location_match_key` (#2302). If both the folder's own `last_modified` at save time and the row's value exist and disagree, that entry is discarded and not displayed. However, on a local NTFS, even if something is written into a child folder, the child's modified time that appears in the parent's enumeration (`FindFirstFileW`) does not move (a new value is returned only when it is stat'ed directly. Measured), so this matching is almost ineffective.
- The local watch (`apply_fs_events`), at the time the events are taken out, invalidates **the watch target**, its ancestors, and what lies under the child the event points at (the event's name is relative to the watch target, so even on the route that falls back to a full re-enumeration because it disagrees with the displayed folder, the watch target is used as the base). The watch is non-recursive, so a write to a grandchild or below does not arrive even as a change of the child folder (measured). On the premise that there are changes that cannot be detected, the display is always distinguished as "the value at the time of calculation".

### Natural-order sort (#1357)

Name comparison is done **with serial numbers as numbers**, ordering as `img1 / img2 / img10` (default ON. It matches the fact that Explorer defaults to natural order by `StrCmpLogicalW`). The setting is `[sort] natural` (see [configuration.md](../operations/configuration.md)), switched from "View › File list" in the settings dialog. Turning it off returns to the plain lexicographic order `img1 / img10 / img2`.

The rules are held by [`application::name_sort`](../../../../src/application/name_sort.rs).

| Case | Order |
| --- | --- |
| Digit runs against each other | Compared as numbers (`2 < 10`) |
| Equal numeric values | The one with more leading zeros first (`001 < 01 < 1`) |
| A digit run against a non-digit | Compared as if digits occupy the ordinal band `'0'..='9'` (`a! < a1 < ab`) |
| Upper / lower case | Not distinguished, as before |
| Full-width digits, kanji numerals | Not treated as digits (ordinary characters) |

`StrCmpLogicalW` is not called at every comparison. Sorting 1 million items is a comparison on the order of 20 million, and it would lose the entire cost that #540 cut with precomputed keys. Instead, a **collation key whose byte-sequence lexicographic order matches the natural order** is built only once per item (`SortKey.name_natural`), and the comparison itself is kept equivalent to `memcmp`. That it matches the real API for names that differ only in digit runs is guaranteed by a test that uses `StrCmpLogicalW` as the reference implementation.

**The order of the non-digit parts does not match Explorer.** `StrCmpLogicalW` compares non-digits with Windows linguistic collation (`file1 < file-1`, full-width `U+FF11 U+FF10 < a`), whereas NextFiler's name comparison is in code point order both before and after #1357. What #1357 changes is only the treatment of digit runs, and matching this would be a separate matter, introducing all-locale collation.

The enabled / disabled state is held in **one flag per process**. If the enumeration worker's `sort_in_display_order` and the UI thread's model construction received the flag separately, then when they disagreed, the premise of the binary search of diff insertion (`order` being sorted by the current comparison function) would be silently broken. Each model keeps **the mode at the time of construction**, so the reflection of a setting change is done explicitly with `set_natural_sort()` (which affects both the list and the tree). Whether to reflect is decided not by the flag but by the difference from **the already-reflected value per window** (the settings OK is distributed to all windows, so comparing with the flag would make the 2nd and later windows not reflect after the 1st window has set it. #2384). When off, no collation key is built, so both the order and the memory amount of keys match exactly those before #1357.

### Quick filter (#642)

`set_filter(query)` hides non-matching rows. Unlike sorting, items are "hidden", so the selection cannot be kept by remapping the display index alone. During filtering, "the full selection as if there were no filter" is kept in `filter_sel_backup` by stable ID, and restored to all items on clearing. The backup is updated with the union of "the part of the previous backup that is currently invisible" + "the current visible selection", so keeping the hidden selection, a new selection during filtering, and deselecting visible items are all compatible.

**The held filter (#1347) takes folders out of the matching and always shows them** (#2229, `set_held_filter`). The hold spans folder moves, so if folders were invisible one could not descend into them, and the path for choosing them would also be lost. The quick filter being typed (`set_filter`) narrows folders too, as before.

`filter_active()` and `total_item_count()` (the total count ignoring the filter, excluding `..`) are used for the "N / M" display of the status bar. `filter_active()` is also read for deciding whether to make "Up" two-stage (#1442, the setting `[filter] clear_on_go_up`) — it is decided by **whether rows are hidden**, so the state where only `/` was pressed and the matching word is empty is out of scope. The placeholder for 0 filter results is derived on the view side from the model's `is_filtered()`, not from a notification from a controller.

`set_filter` interprets the same token grammar as search (`*.jpg size:>1MB type:file after:… before:… attr:hidden`) with `application::item_condition::ItemCondition` (#1356). The name part (the words left in the tokens) is handled by `NameMatcher` (the 3-stage discrimination of `m/…/` regular expressions, `*` / `?` masks and substring match, #1444), and `type:` / `after:` / `before:` / `size:` / `attr:` are evaluated through `SearchMatcher`. `content:` / `empty:` / `tag:` are dropped because they cannot be read in the redraw of the list (they need reading the content, recursive scanning, or reference to the assignment table). `in:` / `exclude:` (#1400) are also dropped (`parse_inner`, shared by `ItemCondition::parse_for_listing` and `parse`, empties `query.roots` and `query.exclude`). If no condition remains as a result of dropping, it is treated as unfiltered. Metadata conditions (`width:` / `taken:` / `artist:` and so on, #2572) are not dropped (`ItemCondition::parse_for_listing`) and are evaluated with the scanned values (`SortKey.metadata`) carried on the comparison key. The values are not filled outside the screen by the resolution of the visible range, so while a filter reads metadata, `MetadataSortController::ensure_metadata_scan` starts a full scan (the same scan as sort and grouping. The entry points are the 4 places of filter change in `OmnibarController`) and hides unscanned and no-value items. `set_item_metadata` at scan completion rebuilds the visible view and shows the matching items, and the 0 items during the wait is distinguished from "no match" by the placeholder "Reading metadata…" (`FilterAwaitingMetadata`). The matcher is built **only once** per rebuild (`set_filter` / a batch of `append_items`) and is not rebuilt per item.

### Where a double-click goes (#1506)

A double-click in List / Grid **splits into 2 by the result of the hit test**. The branching is in one place, `input::dblclick_action`, and the sending side does not look at other states of `ViewState`.

| Where pressed | Modifier keys | Action |
| --- | --- | --- |
| On a row | None, or a combination with no binding | Sends `ILVN_ITEM_ACTIVATED` (enter / execute the focus row) |
| On a row | A combination assigned in `[navigation.double_click]` (#1737) | `select_single` that row, then executes the assigned command (no notification is sent) |
| The margin of the list | Not looked at | Sends `ILVN_BLANK_DBLCLK` (if the setting `[navigation] blank_double_click_go_up` is on, "Up". Default off = does nothing) |
| The column header band | Not looked at | Not sent. For a sortable column, `header_click_to_pending_sort` handles it first (`ILVN_HEADER_CLICK`) |
| The group heading band | Not looked at | Not sent. Collapse / expand handles it first (`ILVN_GROUP_CHANGED`) |

- The decision of "margin" is delegated to `Layouter::hit_test`, so it is **the same extent** as the starting point of [rectangle selection](#rectangle-rubber-band-selection-838) and the selection clear by a margin click. The remainder to the right of the column width in the details display is included here too.
- **Only the column header band is explicitly excluded.** `hit_test` returns `None` for the header band as well, and `header_click_to_pending_sort` returns `false` and lets through for columns that do not support sorting (the Location column #653, the Status column #1105) and to the right of the last column, so unless excluded, merely double-clicking the empty part of the header would jump to the parent folder.
- What the parent calls is, unlike the activation of the `..` row, **`navigate_go_up`, which looks at the filter** ([commands.md](../operations/commands.md#go-to-parent-directory)). This is because a margin is not a target chosen by looking at it, and if `[filter] clear_on_go_up` is on, the 1st press during narrowing is spent on clearing.
- Before #1506, a double-click in List / Grid sent `ILVN_ITEM_ACTIVATED` regardless of the hit test. That no harm came from the margin is because the preceding `WM_LBUTTONDOWN` had cleared the focus row with `on_empty_click`, and it was just a miss on the parent side.
- **The command by modifier key on a row (#1737) is triggered only when one or more of Ctrl/Shift/Alt are held and there is an exact-match binding in `binding::double_click_command`.** With no modifiers, the table is not consulted. The target is the state in which the selection and checks that Ctrl/Shift rewrote on the 1st press's `WM_LBUTTONDOWN` (#600) have been returned to the state saved just before the press (`pre_modifier_click`), and the double-clicked row is solely highlighted. If that row was checked before the click, the target is the check set; if it was outside the checks, the checks are cleared and that one row is the target (the target always includes the row pointed at). Execution is shared with `gesture::run_command` (Posts `WM_COMMAND` to the root). For details, see [configuration spec 1.17](../operations/configuration.md#117-default-navigation-behavior-navigation).

### Inline rename (#899 / #1050)

`begin_inline_rename(index)` (for the tree, `begin_inline_rename_node(node)`) overlays an `EDIT` on the rectangle of the name cell and moves the focus with the basename excluding the extension selected. If it cannot start, it returns `false`, and the caller falls back to the conventional rename dialog. On commit it sends `ILVN_RENAME_COMMIT`, and the parent takes `(display index, new name)` with `take_pending_rename()` and passes it to the existing rename job route (including Undo registration). It does not send for no change, empty input, or `Esc`.

The tree returns not a display index but a **stable node handle** (`take_pending_rename_node()`), because the display order moves by diff application and lazy loading during editing. **Deciding whether a node may be renamed is the caller's responsibility**; the view knows neither the FS nor the section configuration.

Operations in which the display index being edited may point at a different item — `set_model` / `apply_diff` / sort / filter / display mode switch / `apply_theme` — all fold up the edit first.

### Drag & drop

| Direction | Implementation | Notes |
| --- | --- | --- |
| Between views (list ⇄ tree, between panes) | `item_list_view/dnd.rs` (#587) | Decides `DropEffectKind` by modifier keys and hands over `PendingDrop` (destination, kind of operation) with `take_pending_drop()` |
| NextFiler → outside (local) | `drag_source.rs` (#589 / #590) | Passes a shell `IDataObject` to `SHDoDragDrop`. The OS standard drag image appears |
| NextFiler → outside (cloud / archive) | `virtual_data_object.rs` (#597 / #1521) | Lazy rendering. Supplies via `open_read` at the moment the drop target requests it. **The list of items to hand over (the recursive enumeration underneath, for a folder) is also prepared on a background thread**, and the drop target's thread that requested the descriptor waits for it (the UI thread is not stopped by the start of the drag) |
| Outside → NextFiler | `external_drop_target.rs` (#588 / #1730) | Registered with `RegisterDragDrop` to each view and the **tab bar**. Merges into the same `evaluate_drop` → `submit_transfer` as internal D&D |

`DropEffectKind::Default` (no modifiers) is finalized by the parent after resolving the destination as "move if the same volume, copy if a different volume". `Ctrl+Shift` (`Link`) is limited to local destinations. During a drag, auto-scroll by hovering at the view edge (80ms interval) works (#590).

For a drop arriving by OLE (`external_drop_target.rs`), the effect decided above is narrowed by **the effects the drag source allows** (the input `*pdweffect` of `DragEnter`/`DragOver`/`Drop` = `dwOKEffects`) (#2447, `constrain_effect`). If the effect explicitly specified with a modifier key is not allowed, it is rejected; if the default with no modifiers is not allowed, it falls to the first allowed effect in the order copy → move → shortcut (not if the default itself is rejected). The right-drag menu also grays out the items that are not allowed. For "allowed", in addition to the effect's own bit, **the bit that conveys acceptance** is also needed — to avoid having the source deleted even for a move, acceptance is conveyed with `COPY` (#588), so a move is not made from a drag source that does not allow `COPY` (`MOVE` only, `MOVE|LINK`). In this way the return of a submitted drop always falls within the permission, and it never happens that "it was submitted yet `NONE` (not accepted) is returned". The same applies to a drag originating from our own instance as long as it goes through OLE, and a source that cannot be moved (the root of a synced folder) is started allowing only copy and link (`FileOperationController::drag_start_plan`).

Even for a local selection, when a shell `IDataObject` cannot be made (items with different parent folders are mixed — selecting multiple pins with separate parents in `pinned://`, selecting synced folders with different parents in `sync://`, and so on), OLE is not started and **it is routed to manual internal D&D** (before #2447, the drag simply ended with nothing happening). It is limited to left drag — right drag (#590) has no manual route, so nothing starts as before. The manual route uses the selection at drop time as the source, and the same gatekeepers as the OLE route (`drop_effect_at` / `handle_internal_drop`: the root, a synced folder being unmovable, and so on) apply.

**Right-button drag (#590) and the mouse gesture (#1436) are mutually exclusive.** If the press position is a row that is a drag candidate, the default (`[mouse_gestures] on_items = "drag"`) enters `dnd::DndState::rdrag` as before and prioritizes right drag. With `on_items = "gesture"`, a press on a row is also routed to the tracking of `item_list_view/gesture.rs`, and in exchange a right drag from on a row can no longer be done. A press in a margin has never had a drag candidate, so as long as the gesture is enabled it is always this one. The branching point is the single place `WM_RBUTTONDOWN` (`gesture::enabled()` / `gesture::on_items()`), and the merge into the normal right click when released below the threshold (`open_context_menu_at_press`) is shared by both. For details, see [configuration spec 1.34](../operations/configuration.md#134-mouse-gestures-mouse_gestures).

#### How the destination is pointed at (`DropDestination`, #1730)

The destination is one of "a point on a view", "a pane's tab", or "a bookmark of the folder bar", and `FileOperationController::resolve_drop_target` resolves it into `ResolvedDrop` (a transfer `Transfer(target_dir, dest_fs)` / a reorder within the Pinned section `PinnedReorder`, #1899 / an assignment to a tag node of the tree `TagAssign`, #1770). It is looked up from 4 places, `drop_effect_at` / `handle_internal_drop` / `external_drop_effect_at` / `handle_external_drop`, and **both the permission cursor and the submission always pass through here** (if the destination were derived separately, either the transfer would run with a prohibited cursor, or nothing would respond after permission was given). The description beside the cursor during a drag ("Move to dstA", "Add tag "X"", "Reorder here", #2745) also has the kind of wording drawn from here by `drop_label_at` (for how the destination name is drawn and the conditions under which it appears, see the drop description section of [folder_bar.md](folder_bar.md#7-drop-1431)).

- **A point on a view** … `folder_index_at(x, y)` (list) / `node_at(x, y)` (tree). Both a file row and a margin are "a drop to the current directory" = `None`
- **A tab** … the location that tab has open. A tab has neither an HWND nor coordinates (it is merely a rectangle inside the band), so the way of pointing at a destination itself has been widened. The FS is also taken from **that tab's** `navigator` — a background tab may have a different FS open, and substituting the active tab's FS (`Pane::get_current_fs`) would write to a different place
- **A bookmark** (#1431) … a button of the folder bar. `DropDestination::RegisteredFolder { index, generation }` is a pair of the bookmark's index and the generation of the bookmarks that counted it, and `resolve_registered_folder_drop_target` verifies the generation with `FolderBarController::resolve`. **A generation mismatch (the list changed during the drag), out of range, and a synthetic view (`is_synthetic_view`) are not made a destination** (to prevent the same index, shifted by a deletion, from being submitted while still pointing at a different folder). The FS is resolved with the active pane's navigator. The receiver is `DropSurface::FolderBar`. For details, see [folder_bar.md](folder_bar.md#7-drop-1431)

What the tab side explicitly rejects is **only synthetic views with no real entity (`search://` / `tag://{id}`)** (`VirtualPath::is_synthetic_view`). Read-only destinations (nested archives, and archives other than ZIP; a ZIP of a physical archive is writable) and the synthetic listings of pseudo roots (`drives://` / `cloud://` / `pinned://` / `tag://` / `onedrive-root://` / `home://` …) all have an FS without `as_writable()`, and `evaluate_drop` rejects them with `DestReadOnly`. Only for search results, `SearchFileSystem` **delegates `as_writable()` to the base FS**, so it answers "writable", and the destination path becomes a `search://…` that has no real entity (the same reason as rejecting a drop in the margin of a list). Tag aggregation has no capability, so it would also be stopped by `DestReadOnly`, but to avoid splitting the decision into 2 systems it is rejected first by the same predicate. Only the **tag node** of the tree (`tag://{id}`) becomes a destination despite having no real entity — not as a transfer, but as the assignment of that tag (`ResolvedDrop::TagAssign`, #1770). For details, see [treeview.md](treeview.md#dropping-onto-a-tag-node-assigns-the-tag-1770) and [tags.md](tags.md#drag-and-drop-onto-a-tag-node-in-the-tree-1770).

The permission decision (cursor display, `drop_effect_at`) and the actual submission (`handle_internal_drop`) look at **the same source resolution** (#1252). The derivation is unified into `selection_transfer_sources`, which lowers the selection to **`(FS boundary path, display name, source FS)` per item** (`TransferSource`). If only one of them looked at a different FS, either the move would run with a prohibited cursor, or nothing would respond after a permission cursor was shown.

- **Ordinary list and tree** … one FS for all items (for the tree, drawn from the node's path #1545). Same as before.
- **Cross-aggregating lists** (`pinned://` / `tag://{id}`) … resolved per item with `VirtualPath::from_string` → `Navigator::resolve_fs` → `fs_boundary_path()` (#1644 / #1318). Both pins and tags point at entities in different places, so one selection can span local and cloud. **If even one item's FS cannot be resolved, the whole selection is rejected** (if only the resolvable portion were carried, only part of what was chosen would be silently transferred). The decision is in the single place `is_cross_fs_listing`. The notice of rejection is also in a single place (`notify_source_resolve_failure`, #2115), and returns the number of rows that could not be resolved and the name of the first row in a modal — transfer, link creation, transfer to a bookmark, delete and compress pass through the same outlet, and for D&D alone the permission cursor shows it, so nothing is shown on submission. Note that **hierarchy-preserving copy / move (#1645) and flatten copy / flatten move (#1479) fall back to plain copy / move here** — the location in tag aggregation is absolute, and neither recreating it under the destination nor folding it into the head of the name has any meaning. The decision is the declaration that `placement_segments` / `flatten_name` drop a location that has `RelativeLocation::root`, and **it does not rely on "it drops because `C:` cannot be a folder name"** (#1772. Once a head that cannot be split back is moved into the root, the rest passes as a real name).
- **Search results** (`search://`) … a synthetic list, but it does **not** resolve per item. A search is "the result of recursively scanning one base FS", so the items' FS is always that one base — the form in which the pane's `SearchFileSystem` delegates to the base is correct. If re-derived from the item path, it **mistakes an FS that cannot be known without looking at the base point** (the row of a search based at the Recycle Bin #1586 is a local physical path `C:\$Recycle.Bin\…\$R…`, but the base is `ShellFileSystem`, and `from_string` does not interpret an archive-based `archive.zip\inner` as an archive).
- **Shell lists** (`VirtualPath::Shell` such as `shell:Desktop`. The Recycle Bin is excluded) … the pane's FS is `ShellFileSystem`, which has no read/write capability, but the row's `FileItem.path` is `SIGDN_DESKTOPABSOLUTEPARSING` = the absolute path in the real file system. So for each row the **local FS is made the source** (`shell_listing_sources`, #2408). If carried with the pane's FS as is, there is no `open_read`, so reading fails and only an empty folder is left at the destination. If even one row has a parsing name that is not a real path (`::{GUID}`), the whole selection is rejected, as with cross-aggregating lists. The notice of rejection is also from the same outlet, giving the number of rows and the first name. As a result, deletion and link creation from `shell:Desktop` also hold against the real entity. The enabled-ness decision of commands is aligned with this, making move and delete enabled even if the current FS is not writable. The material is `CommandContext::rows_resolve_own_fs`, handled the same as cross-aggregating lists. Rename, batch rename and lift are enabled as well (`CommandContext::shell_listing`, #2414), and resolve the rows to the local FS in the same way. The sources of external D&D and the OS clipboard (`drag_source_local_paths`) are also carried as `CF_HDROP` of real paths, and no virtual stream is made from `ShellFileSystem`. How each operation is routed is in [Shell Namespace](../filesystem/shell.md) §8.
- **Recycle Bin** (the Recycle Bin itself, and a search based at the Recycle Bin) … a row's `C:\$Recycle.Bin\{SID}\$R…` is the internal representation of a deleted item. It is **not** made the source of copy, move, link creation or D&D (`SourceResolveFailure::RecycleBinItems`, #2408). Re-deriving it with the local FS would copy it with an obfuscated name, and a move would leave the `$I` record behind. To take it out, use "Restore". Deletion has a dedicated route (#1600), so it does not pass here. Also when it is opened by typing `shell:RecycleBinFolder` in the address bar, the current is aligned to the Recycle Bin's parsing name on navigation (#2416, [path_handling.md](../filesystem/path_handling.md) §3.1), so it is handled as the Recycle Bin. Even if a current with another name remains on a route that does not pass through normalization (such as reloading a tab whose enumeration failed), it is refused for the same reason because the rows are the internal representation. It is also not carried to external D&D or `CF_HDROP` of the OS clipboard.

For a selection where FSs are mixed, the gatekeeper (`evaluate_drop`) also evaluates per item. `SrcReadOnly` is returned if **any one** is not writable (a move involves deleting the source, so if an item that cannot be deleted is mixed in, the selection as a whole does not hold), and self/descendant (`IntoSelfOrChild`) and redundant (`Redundant`) are looked at **only for items of the same FS as the destination**. The containment relation between a path of a different FS and the destination path is meaningless, and looking at it would reject a legitimate transfer by an accidental prefix match.

A move from a synthetic list (`pinned://` / `search://`) **has no Undo restore destination** (`selection_src_parent` is `None`). The parent differs per item, so the restore directory cannot be fixed to one, and returning the current (`pinned://`) would make a string pointing nowhere the destination of the restoring transfer. A transfer whose sources span multiple FSs is likewise recorded as irreversible (`Opaque`) — because the source FS of the reverse operation cannot be fixed — by making `PendingTransfer::src_fs` `None` so as not to carry the material itself. The record itself remains, so the `Z` right after never cancels the unrelated operation before it. The restore destination of a move from a Shell list is **the row's physical parent**, not the current's parsing name (#2408). `shell:Desktop` mixes rows of the user's desktop and the public desktop, so it has a restore destination only when the parents all match.

"Move" and "Delete / Delete Permanently" of the menu are enabled for cross-aggregating lists too (`needs_movable_target` / `needs_deletable_target`). This is because the targets can be moved and deleted even if the current FS is read-only, and it is handled the same as when the tree has the focus. Rename, batch rename, duplicate and timestamp are left grayed out, because the execution side has no route that resolves them per item.

**Deletion is also resolved by per-item FS** (#1757). The collection of targets is in the single place `selection_transfer_sources`, the same as copy / move, and `DeleteJob` regroups them by source FS and calls `delete_items` / `delete_items_permanently`. The rules at the entry are as follows.

- **`tag://{id}` deletes the entity, and `pinned://` removes the pin** (#1755). The branch is held by the merge point of deletion (`handle_delete_selection`), and since the rows of a tag list are file entities (the same as Explorer's search results), deleting the entity is the correct handling.
- **If even one root is mixed in, it is rejected** (#1759). This puts `selection_contains_root`, which was put into transfer, into deletion as well, and the order is "return silently for an empty selection → root decision → resolution of targets and FS". That it had not surfaced on the list side until now was because the current FS of a pseudo-root list was read-only = **by accident**, and the rows of cross-aggregating lists draw the real FS per item, so that accident does not work.
- **If even one is not writable, the whole selection is rejected** (the same rule as `SrcReadOnly` of a move). If it were "delete only what can be deleted", the set chosen and what actually disappears would diverge.
- **Whether permanent deletion is allowed is also folded into one for the whole selection.** If even one FS that cannot guarantee permanent deletion (cloud. It goes to the server-side bin) is mixed in, the whole selection becomes a normal deletion — the confirmation the user answers is one, so the decision is also one.
- A deletion whose source FS spans multiple FSs is recorded as **irreversible** (`Opaque`). By making `PendingDelete::fs` `None` so as not to carry the material itself — a `Delete` record is of a form that throws both Undo (`restore_items`) and Redo (re-delete) at a single FS, so putting one representative on it would throw a path of a different FS at that FS. The record itself remains, so the `Z` right after never cancels the unrelated operation before it.

**"Open" (execute, external open, link resolution) is also resolved per item for cross-aggregating lists** (#1318). `FileExecuteController::open_target` looks at the same `is_cross_fs_listing` and draws the FS and the FS boundary path as a pair from the row's location. If this were not resolved, a cloud file lined up in a tag list could not be opened by double-click — because the pane's current FS (a read-only pseudo FS) has neither the shell-execute nor the Web-open capability.

#### Spring loading (#590 / #902)

If the drag stays on a folder for 700ms, it goes into it without dropping. The target is decided exclusively by mode: the tree (#590) **expands a collapsed node**, and List / Grid (#902) **navigates to that folder**. The decision is unified into the pure function `spring_target_for(mode, armed, index, roles)` in `dnd.rs`, and there is a thin wrapper on the view side that just passes the hit-test result.

- The timer is re-armed each time the candidate changes, and `KillTimer` is called when it leaves the folder. During auto-scroll too, the candidate follows to directly under the cursor.
- In the list, `..` is also a navigation target. If it were not included, spring loading would only go deeper, and there would be no means to go back without aborting the drag (the tree has no such hole because the parent node is visible).
- Expanded nodes are not closed automatically.
- **After a navigation fires, it is not re-armed until the destination's list arrives (`set_model`).** Navigation is an enumeration job and so asynchronous, and without this guard it would fire repeatedly on the old list from before the navigation. The re-arming is also reset when leaving the view (`ILVM_DRAG_LEAVE`).
- It does not navigate for the synthetic listings of pseudo roots (`cloud://` / `pinned://` / `onedrive-root://` / `sharepoint-*`) or for search results. The former has a route that falls to a sign-in confirmation (modal) for services not signed in, and showing a modal during a drag jams the operation. The decision is `synthetic_listing()`, shared with activation (double-click / Enter).
- The length of the dwell (700ms) is placed in the single place `constants::drag::SPRING_DELAY_MS` and shared with the tab bar's auto-switch (#1498, [tab_control.md](tab_control.md) 8.8). Both are the same operation of "if you dwell while dragging, swap the destination", so if the length differed by place, the same hand movement would give different results.
- Navigation **does not switch the active pane**. This is because a drag with a selection-derived source (the virtual drag of #597, manual internal D&D) reads the active pane's selection as the source at drop time. For the same reason, right before the navigation `FileOperationController::freeze_drag_source` freezes the whole source (targets, source FS, root containment, Undo restore destination), and `drop_effect_at` / `handle_internal_drop` read that preferentially. The freeze is always discarded at the start of a drag, so it does not cross a drag boundary. A `CF_HDROP`-derived drag (local, external) has its source fixed at the start of the drag, so it does not read the freeze.

### Shell context menu (#797)

For the selected local (SMB/UNC included) items, the shell's `IContextMenu` ("Open with", "Send to", and shell extensions such as 7-Zip / Git) is obtained and composed into our own popup. The shell items' command IDs are assigned to `0x8000..=0xFFFF` so as not to collide with our own `IDM_*` (all `< 0x8000`) (the `menu_ids_stay_below_shell_band` test checks all IDs, #1015). Lazy creation of submenus such as "Send to" requires forwarding `WM_INITMENUPOPUP` / `WM_DRAWITEM` / `WM_MEASUREITEM` / `WM_MENUCHAR` to `IContextMenu2/3`, so the active menu is held in `WindowState` and forwarded from the main window's WndProc. Cloud / archive / pseudo FSs are non-local and so out of scope.

**Only this "More" submenu is opened with a standard menu (`TrackPopupMenu`)** (#853). The messages that need the forwarding above are distributed by the menu modal loop and cannot be supplied by our own popup ([popup_menu.md](popup_menu.md)). Windows 11 itself also falls to the conventional menu with "Show more options".

### Right-click branching

`WM_CONTEXTMENU` goes up to the parent, and `MainWindowActions::prepare_context_menu` decides the place. The branching has 2 stages, and **both are decided by the point that `WM_CONTEXTMENU` carried** (not the real cursor, #1753). First, if `point_in_header()` is true, the "columns to show" menu is shown and that is the end (#836). Otherwise, the presence of a row is looked at with `index_at_point()`, switching between the item menu and the folder menu (New, Paste) (#884).

| Origin | `lparam` | Column header test | Target row | Position |
| --- | --- | --- | --- | --- |
| Mouse | The pressed point (screen coordinates) | `point_in_header` | The hit test of `index_at_point`. **A margin with no row gives `None` = the folder menu** | The pressed point |
| Keyboard (`Shift+F10`) | `(-1, -1)` | **Not done** (always the list's menu) | The focus row (the folder menu if none) | The current cursor position |

**The mouse origin cannot be substituted by the focus row** — the list always has a focus row from right after enumeration, and it does not move even if a margin is right-clicked, so it would always be the item menu and "New" could not be reached.

**The keyboard origin cannot be substituted by the real cursor** (#1753). There is no pressed place, so reading the cursor position would make the kind of menu depend on **where the mouse happened to be when the key was struck** — a column menu if over the header band, a margin menu if outside the list, the menu of whatever row is under it (not necessarily the focus row) if it happens to be on a row. Taking the focus row as the target also aligns with the execution side (if the selection is empty, `Pane::get_selected_file_items` falls back to the 1 focus row, #1274).

What decides the target is `context_menu_target`, shared with the tree, and the header band decision is `context_menu_on_header`, one place each. The rules are of the same type so they are not split ([treeview spec](treeview.md#right-click-menu)).

**The item menu holds an entry back in one of 2 ways** (`item_operation_items` in `main_window_actions.rs`). What the **place** structurally cannot do is **not listed** (create shortcut outside a local folder, create link and unblock without an OS path, extract outside an archive). What depends on the **target** or on writability is **grayed out** by the same `command_registry::enabled` as the menu bar, the command bar and the palette (this menu does not go through `WM_INITMENUPOPUP`, so it asks on its own). This includes every item of the "Copy Path" submenu. Paste into Folder (#1501) and Lift Contents (#1439) are the exceptions: they depend on the target, but are situational offers that appear only when they apply, so they are not listed rather than grayed out. With only `..` under the cursor and nothing marked there is no target (#3049), so copy, move, the clipboard, Copy Path, create shortcut / link, extract, delete, rename, properties and unblock (Restore and Delete Permanently in the Recycle Bin) all gray out together. Open (which goes up) and the directory tree copy (which works on the current folder) stay enabled (#3106). With marked items they stay enabled, because the marks are the target. The tags submenu, Open in New Tab / Other Pane and user commands decide on their own and are outside this rule.

**If a mouse gesture (#1436) is enabled, it branches on the `WM_RBUTTONUP` side before falling to `WM_CONTEXTMENU`.** Only when released with not a single stroke formed does it merge here through `open_context_menu_at_press`, the same as when a right-drag hold (#590) ends below the threshold (that is why the press point is carried in `lparam`). If it moved by 1 or more strokes and there is an assigned command, it ends with only the posting of `WM_COMMAND`, and the branching of this section is not passed. If it moved by 1 or more strokes but there is no binding, nothing happens and no menu appears either. For details, see [configuration spec 1.34](../operations/configuration.md#134-mouse-gestures-mouse_gestures).

### Mounting as a drive letter (#1414)

In the item menu (when the target row is a folder and has a local entity = `local_physical_source_ok`. Search results are included; the Recycle Bin, cloud, archives and pseudo FSs do not show it) and the folder menu (the band of the same `local_ok` as "Open Terminal Here". The target is the current folder), the submenu "Mount as Drive Letter" is shown. Its content is the **free letters at the time the menu was built** (`dos_device::free_drive_letters`) lined up like `M:`, and if there are no free ones, it is only a single disabled row.

The item ids are the dynamic band `MOUNT_LETTER_CMD_FIRST` (0x7440 and up, 26 slots), but it maps **the letter itself, not the order** (`A` = the first). The target folder and the lined-up letters are carried until the selection is confirmed in `PopupRequest`'s `data` (`ListMenuData`), and when selected, `AppMessage::MountFolderRequested` is posted and merges into `DriveMountController::mount`. The band's ids are not passed to `WM_COMMAND` (because the receiving side does not know the folder; not passed even if it cannot be resolved). The free letter is checked once more right before execution by `dos_device::mount` (even if the same letter was assigned elsewhere while the menu was open, it is not stacked on top).

### Listing user commands (#1440)

If `context_menus = ["item"]` / `["background"]` is written in a `[[user_commands]]` registration, it is lined up flat at the end of that right-click menu ([configuration spec 1.7](../operations/configuration.md#17-user-defined-external-commands-user_commands)). A registration that does not write it is, as before, dedicated to the `Ctrl+U` launcher, and the appearance of an existing settings file does not change. What is listed, the narrowing by `patterns` / `when` and the macros are specified in the [user command specification](../operations/user_commands.md#2-where-a-user-command-appears).

The listing is done at **the one merge point after leaving the item / folder branching**. What decides whether to list is only "which menu it is", so writing it into the 2 branches would split the same decision (the same type as #1718). The item ids are the same dynamic band (`USER_CMD_FIRST`) as the launcher's, and **the basis is the display order after narrowing (slot)**. If the band's upper limit (64 slots) is applied before narrowing, a registration that matches the condition becomes unreachable when it is beyond the limit (#1358 / PR #1923 review P3).

**The registrations themselves that were lined up in the menu are carried until the selection is confirmed.** The band id merely maps the position in the order, so if the settings are re-read after the selection, a different registration would launch when `config.toml` was reordered with an external editor while the menu was open. Therefore only this band is not passed to `WM_COMMAND`; `MenuEntries` (the lined-up registrations themselves) is carried past closing with `PopupRequest::with_data`, and on the selection side of `popup_host::with_state` it is passed to `MenuEntries::entry_for_command_id` to launch (because `WM_COMMAND` can carry only an id, the receiving side would have no choice but to re-read the settings). It is a form in which **the caller's convention of "pass the same settings as when the menu was built" is protected by the type**. For details, see the [user command specification §2.3](../operations/user_commands.md#23-every-launch-resolves-to-one-entry-from-one-snapshot).

Whether it can be launched (non-local, missing value of a macro) is not looked at at listing time. Terminal and shortcut creation are aligned as not listed because they are items that "structurally do not hold in that place", whereas this is a registration that the user explicitly wrote to show in this menu. After showing it, the existing toast states the reason at execution time.

The folder tree also has a `"tree"` scope by the same convention (#1735), and the tabs a `"tab"` scope (#1734). The listing, ids and handling of the snapshot are the same as here, and the only difference is that **the target of macros becomes the node or tab that was pressed, not the active pane's list** ([treeview spec](treeview.md#right-click-menu), [user command specification §5.4](../operations/user_commands.md#54-launching-from-the-tree-or-a-tab)).

### Placeholders and info tips

- **Placeholder (#897)**: only when there is not a single row, a Fluent glyph + a one-line message is drawn in the center. The controller conveys `Loading` / `EmptyFolder` / `NoSearchResults` / `NoNetworkHosts` (the shell's "Network" has 0 items, #1489) / `NoDeviceStorage` (the root of a `wpd://` device has 0 items, #2766) / `Error(cause)` with `set_placeholder()` according to the lifecycle of the enumeration, and only the filter-0-items is derived by the view from the model. The priority is "if there is even one item, do not draw → `Loading` → `Error` → filter 0 items → confirmed empty". This is the order so as not to declare "no match" during enumeration, and not to explain a folder that is merely hidden by a filter as "empty".
- **Info tip (#896)**: in List / Grid mode, dwelling on a row for 500ms shows the name, type, size and modified date, and it folds automatically after 8 seconds. The tip is a topmost popup, and `WM_MOUSELEAVE` does not come unless the mouse moves, so like a native tooltip it also closes by time. The tree mode is out of scope.
  - **For image and video files, a thumbnail is added above the name** (#1435). The target is decided by extension (for images the same `IMAGE_EXTENSIONS` as the preview, for videos `info_tip::VIDEO_EXTENSIONS`), the frame is 256 logical px per side (`TIP_THUMB_PX`), and it only shrinks while keeping the ratio (small images are not enlarged). The thumbnail is drawn from the view-side `TipThumbCache` (keyed by stable ID, 16-item LRU), and if absent, the tip is shown with text only and `ILVN_TIP_THUMBNAIL_WANTED` asks the parent to generate it. If the tip for the same item is showing when it arrives, it is re-shown with the same anchor. For generation and dispatch, see "info tip" in "Thumbnail resolution" above.

---

## 9. Drawing

- **Row background** (#675 / #731): selection and hover are drawn as a rounded backplate (radius 2px) inset 2px from the left and right of the row. Fluent's `ControlCornerRadius` (4) is for the WinUI ListView with a row height of 40px and is too strong for a row height of 20px, and the 1px measured in Explorer loses the roundness, so a middle value is taken. The color scheme has independent tokens for selection (with / without focus), selection hover and non-selection hover, and the list and the tree are also separate systems. **The text color does not change on selection** (only high contrast branches to `COLOR_HIGHLIGHTTEXT`).
- **Alternating row colors** (#1430, opt-in): when `[theme] alternating_rows` is set, a faint band is laid on the **odd rows** (the 2nd, 4th row …). **It applies only to the details (List) display** — the grid has cells lined up in a lattice and so has no unit corresponding to "every other row", and the tree is a place where the hierarchy is read by indentation, so a band would only overlay stripes unrelated to the parent-child relationship (File Pilot also excludes the grid view and limits it to the list / column view). The first row is left as the base so that the top of the list matches the case when the setting is turned off.
  - **The overlap priority** is, from the bottom, "base → alternating band → hover → selection → selection hover", and on top of it ride the focus frame of the cursor row, the selection frame, the rubber band (#838) and the drop-target highlight (#587). The band is **a base that follows the row position** and not a state display, so the state backplates always come above the band. The band has neither rounded corners nor an inset (the backplate is a rounded rectangle 2px inside, so even on a selected row the band peeks out at the left, right and corners).
  - **The start point of the hover fade (#682) is that row's base.** For a row with a band laid, it interpolates from the band's color to the hover color. If the view-common `Palette.bg` were hard-coded as the start, the moment the hover begins to ride the band of that row would vanish and jump to the base color. The start point is received as an **argument** of `BackplateColors::fill`, because if left as a field, the type would not tell us about forgetting to swap it per row.
  - **The band is laid across the full client width.** If it stopped at the total column width, then when the columns do not reach the width, the stripes would be cut off midway on the screen and a vertical seam would appear (the same reason as drawing group headings at full width). **The painted width, the tested width and the invalidated width are all taken from the same outlet** (`item_extent_rect`. Unified to one in #1933) — the width of `Layouter::row_rect` is merely the total column width, so if any one of them were left as is, for the test, a row would be skipped on a frame where only the part to the right of the columns becomes the update rectangle, and for the invalidation, only a rectangle narrower than the painted width would be dirtied, and in either case the right side of the band would remain as the base. `InvalidateRect` silently accepts both a narrow rectangle and an empty rectangle, so the symptom is neither an error nor a panic but just "quietly not updated". Deciding between a row or a cell is also in the single place `item_rect`, and the gatekeeper `item_touches`, `item_invalid_rect`, the drop-target frame `draw_drop_highlight` and the reading aloud (`Element::Row` of `accessible` / `uia`) all pass through it (`draw_rows` is called only from details and tree, so it reads `row_rect` directly). If the same branch were rewritten, the appearance of the list would be right while only the frame and the bounding rect point at a different place, diverging, and CI would pass green. **It is widened only when laying the band**: with the opt-in default = off, the geometry, the test and the invalidation are as before #1430 — so that on a frame where only the part to the right of the columns becomes the update rectangle (such as when another window covering only that part has moved away), pass 1 and pass 2 of all visible rows are not run when there is nothing to draw. **Horizontal window enlargement is no longer this example** — since #1967, `WM_SIZE` invalidates the whole client area (see [Resizing](#resizing-1967) below). Grid cells are not widened (cells line up without gaps, so widening would drag all the cells of that row into the invalidation of one cell). The cost is that **only while the band is ON** the hover fade and the partial invalidation on a selection change become full-width for 1 row (the number of rows redrawn does not increase because `item_touches` already tests at full width; only the painted area increases).
  - The color is derived from the theme's background (`ColorTokens::list_alternating_fill`, which overlays one layer of `SubtleFillColorSecondary` on the content layer. Slightly darker for light, slightly lighter for dark), and can be overridden with `[theme] alternating_row_light` / `_dark`. **Weaker than hover** — if reversed, the band, which should be an aid that follows the row, would cover the state display (the measured distance from the base is, with the default accent, hover 31 / band 27, and dark 111 / 39). `the_stripe_stays_weaker_than_the_hover_fill` pins this magnitude relation and the measured values. **With an achromatic accent, the light hover is 30 and the difference is only 3** (the band `#F0F0F0` and hover `#EFEFEF` differ by 1/255 per channel = the relation is right but substantively the same value). At the time of #1430 this was 18 and reversed, a hole dating from before #1430 where `accent_wash` normalized an achromatic color to V=100% = white (resolved in #1937 by putting a lower bound of tint into the normalization). **This lower bound does not apply only to achromatic colors** — when the HSV saturation (`1 - min / max`) falls below 60%, the tint that would be crushed to white is shifted to lightness, so the actual values of selection and hover move even for an accent with tint (for `#69797E` with saturation 17%, hover goes from `#FBFEFF` to `#EFF3F4`, and even for `#8080FF` with saturation 50%, from `#F2F2FF` to `#EFEFFC`). The match with the Explorer measurement of #731 is guaranteed only for accents with saturation 60% or more. If you want the hover on top of the band to be readable too, you would weaken the band one step or lower the lower bound (lowering it would bring the selection closer to the inactive fill instead). **In high contrast it is not laid regardless of the setting** ([Theme 2.5.1](theme.md)). The decision is in the single place `Theme::alternating_row_fill`, and for details see [configuration 1.24](../operations/configuration.md#124-alternating-row-color-alternating_rows).
- **Match-range highlight of the incremental search** (#1469): during a search, among the visible rows, behind the matched part of the name of all rows that match the query is painted with `search_match_fill` (high contrast does not paint but underlines). The matcher is passed with `set_search_highlight`, and `search_highlight.rs` maps the range on the real name onto the string after the visualization of Bidi control characters and the middle ellipsis ("Truncating names" above). For details, see [incremental_search.md](../operations/incremental_search.md#highlighting-the-matched-part-1469).
- **Match markers at the scroll position** (#2294): during a search, in a band 4 DIP wide at the right edge of the list, the positions of the matching rows in the whole list are drawn as marks of `search_marker_fill`. It is not drawn on the standard scroll bar itself, and does not narrow the width of the list. The set of match indices is cached (`scroll_markers.rs`) and updated before the drawing of `WM_PAINT`. For details, see [incremental_search.md](../operations/incremental_search.md#match-markers-at-the-scroll-position-2294).
- **High contrast** (#905): when `Palette.high_contrast` is true, the backplate's rounded corners are dropped, and the hover of an unselected row is shown not by fill but by a 1px frame (`hover_stroke`). The rectangle of the rubber band (#838) also shows no fill for the same reason and becomes only a 1px frame in the accent color.
- **Hover fade** (#682): the entering and leaving of hover is connected not instantly but by interpolating between the base and the hover color (for a selected row, between the selection surface and the selection hover surface) (enter 167ms / leave 83ms). What moves is always **only the 2 items, the entering one and the leaving one**, and those 2 are partially redrawn (`invalidate_item`). It holds a large number of rows, so the whole-window **invalidation** of other controls is not used. In high contrast and under the system's animation-disabled setting, not a single frame is run and it returns to instant switching. For details, see [Theme 5.5](theme.md).
  - **The drawing is also narrowed to the same range** (#1660). `paint` aligns the drawing and the blit to the single rectangle built from `ps.rcPaint`, so what is drawn by the `InvalidateRect` for the 2 items is only around them. Scrolling frames are also put on the same route, shifting the existing pixels and invalidating only the exposed band (#1661). See [Redraw cost](#redraw-cost-1651) below.
- **Rectangle of the rubber band** (#838): drawn on top of the rows (inside the same clip as the header) with a fill of the accent color laid at `RUBBER_BAND_FILL_ALPHA` (48/255) and an opaque 1px frame. GDI's `FillRect` cannot handle translucency, so it does `AlphaBlend` of a memory DC filled with a solid color.
- **Sort indicator** (#540): draws ▲/▼ at the right end of the active column's header, and pulls the text's right end inward by that amount (12px). The column of a secondary key (#1462) adds the priority number (2, 3) in the header text color to the left of ▲/▼, and pulls the text's right end in further by the width of the number (`SORT_ORDINAL_WIDTH` = 10px). Both the primary and secondary keys are drawn from the model's actual specification (`sort_spec()`), so before the completion of a background sort the headings stay as the previous order (so that the order and the headings do not diverge).
- **Override of the name color** (#887 / #865): if `ItemRoles.text_color` is `Some`, the name is drawn in that color, and if `None`, the default palette (`sel_text` for a selected row) is used. **`text_color` takes effect only on the name**; the Size, Type and Created columns and the checkbox / expand toggle stay in the default color (coloring the whole row would make the list hard to read and would wrongly convey the state of the operation parts). In the grid display, the label is the name itself, so the color rides on it as is. **Only the Modified column and the Created column have separate roles** (`ItemRoles.modified_color`, #1416 / `ItemRoles.created_color`, #1438) and are drawn in the color for each band of elapsed time — if they were made to piggyback on the same `text_color` as the name column, either the extension color or the elapsed-time color would quietly vanish, or the name and the date would be dyed the same color, making it unreadable "which axis the color is of". The 2 date columns **share the color table of bands but have separate roles**; it is normal for the update and creation bands of the same row to differ (a file that was fixed many times after being created), and the settings can also enable only one. Which column uses which role is decided in one place by `renderer::cell_text_color` (if a `match` were added on the drawing side, a leak such as the same color appearing in the neighboring column would pass through CI still green). What puts values in is `RowDecorator`: the coloring by extension (#865), the warning for a disguised file name (#1372) and the coloring by attribute (#1438) put a color here, and hidden files and being cut (#872) set `dimmed`. **The priority for the name column's color is warning > attribute > extension group**, and since the three fight over the same `text_color`, they are resolved within one decorator (if the decorators were split and priority expressed by their order, the warning would quietly vanish the moment they were reordered). Only the coloring by attribute **is also applied to directories** (an extension represents the kind of the content so it is not applied to folders, but for system folders and hidden folders the attribute itself has meaning). However, **`readonly` is not applied to folders** — for a folder this bit is not "read-only" but the mark of "has custom display (`desktop.ini`)", and in measurement it is set on 13 of 62 folders directly under the user profile (Desktop / Documents / Downloads and others) ([configuration 1.8](../operations/configuration.md#18-file-list-coloring-file_colors)). **Hues are not split per attribute** because the name column already carries 7 hues, 6 groups + warning, and, measured, only 1 gap remains that can be taken 40° (`MIN_WARNING_HUE_DISTANCE`) away from every existing color (the largest gap is 105° between `Video` 32.6° and `Image` 137.6°). A user who wants to split can write a color per rule. `dimmed` is a state of the row, so it **applies uniformly to all columns and the glyph**, pulling the text 50% toward the background and drawing the icon / thumbnail as a translucent ghost. Decorators can be **lined up in plural, not just one** (`FileItemModel::set_decorators`), so color and dimming take effect at the same time. In high contrast no coloring is done, so the override is always `None`.
- **Visualization of bidirectional control characters** (#1987): if a name contains a Unicode Bidi_Control, `DrawTextW` reverses the order and the actual `photo\u{202E}gnp.exe` is displayed as `photoexe.png`. The warning color (#1372) only conveys "suspicious" and the deception remains on screen, so **right before drawing** `domain::suspicious_name::display_safe` opens the control characters into the spelling `<U+202E>`. The outlet for list, tree and grid is the single `item_list_view::display_name`, and the name column of the details display (`draw_name_text`), the grid label and `cell_text(NAME)` pass through it. **The sanitization is before fitting** — the cache key of `fit_name_cached` is the name string, so opening first keeps both the cache and the decision of ellipsis in one place. **The autofit of the column width (#1829) also measures the same spelling** (via `effective_cell_text`). If only one side opened it, the column width would fall short by the widened amount and **the real extension at the end would be eaten by `DT_END_ELLIPSIS`**. Group headings are also opened by `group_header_text` (the initial-letter group falls into the symbol bucket so it does not appear, but **the label of a kind group is the extension itself**, and a name like `a.tx\u{202E}t` arrives). `ItemRoles.name` is not rewritten — it doubles as the original of the inline rename, the matching target of the quick filter and the judgment material of D&D, and putting the opened spelling there would make **the file get a different name the moment it is confirmed with F2**. For the scope of application outside the view and the reason it is not uniformly built into `text_draw::draw_text`, see [configuration 1.8](../operations/configuration.md#18-file-list-coloring-file_colors).
- **Truncating names** (#1470 / #1554): for **the name column and the label of the grid display**, a file name that does not fit the width is **ellipsized in the middle on the stem side, keeping the extension** (`long-file-name….txt`). This avoids not being able to tell what file it is as soon as the width narrows, and other columns, column headers and group headings use the end ellipsis of `DT_END_ELLIPSIS` as before. Only the string is fitted and the rectangle is not moved (because the name cell and the grid's label frame are shared with the inline rename `EDIT`). The rule is in `fit_with_extension` of `presentation/text_ellipsis` (a Win32-independent pure function into which the measurement of width is injected), and it falls back to the end ellipsis in these cases: **folders** (a folder name like `v1.2` is not treated as having an extension) / there is no extension (`README` / `.gitignore` / `trailing.`) / `…extension` alone **exceeds half** of the usable width (to prevent the stem from vanishing with a long pseudo-extension such as `monthly-report.2026summary`) / not even 1 character of the stem can be left. The boundary of the extension is `domain::file_name::split_stem_ext`, the same rule as "keep the extension" of batch rename (#43). The measurement of width is the `DT_CALCRECT` of the same `DrawTextW` as drawing (`text_draw::measure_width`) — if measured with a different API, the rounding would be off, and `DT_END_ELLIPSIS` would eat the end of a string assembled to exactly fit the width = the extension that was supposed to be kept. That `DT_END_ELLIPSIS` is kept attached, so that even if it overflows in an emergency, it falls to ellipsis rather than being cut. The full text without ellipsis can be read in the info tip (#896). The grid label is also drawn as **the same single line as the name column** (#1624), and the decision is likewise "the width of a single line". The reason `DT_WORDBREAK` is not used is that it wraps only at spaces and Japanese, has no effect on long names delimited by `_`/`-`/`.`/camelCase, and the rule would just change depending on the name. The flags are in the single place `renderer::grid_label_format`, and a test measures the required height of the real font **with the same function** and pins that it "fits in the frame's 1 line" (if `DT_*` were lined up on its own, the check would stay green even if `DT_SINGLELINE` vanished from the implementation). The idea of measuring the number of lines (`DT_CALCRECT` including wrapping) is not adopted because with Japanese it comes to the 0.8ms class (font linking) once, and applying a binary search would reach several ms per cell.
- **Cache of the fitted result** (#1625): each step of the binary search is a `DrawTextW`, and Japanese goes through GDI's font linking (`Segoe UI Variable Text` has no Japanese glyphs, so it falls to `Yu Gothic UI`). One measurement of width is 6.1µs for ASCII but **85.7µs for Japanese**, and it is called around 7 times per name, so 1 Japanese name that does not fit the frame costs **324µs (96 DPI) / 390µs (144 DPI)** (measured). The visible cells of the grid reach several hundred at 96 DPI and medium size, and this accounted for 60% of the label cost. With the same font, same width and same name the result does not change, so `(width, name) → fitted result` is remembered (a hit is 0.07µs). **The cache does not change the display** — if it does, it is a bug of the cache.
  - The cache is closed into `LabelLayout` together with the row height, and `LabelLayout::for_font` is the **only way to build it**. The only road to the row height is construction, so the routes that swap the font (creation, theme application, DPI change) always make a new generation, and no string fitted with the old font remains. If it remained, it would be in the state "a string that was supposed to be fitted to fit exceeds the width with the new font", and `DT_END_ELLIPSIS` would **eat the extension that was decided to be kept**.
  - **Folders are rejected before touching the cache.** A folder is always end-ellipsized (`None`), so when a folder and a file have the same name like `report.v1.2`, the file side that drew the folder's `None` would stop being fitted. The gatekeeper is placed only in the single place `LabelLayout::fitted` (if also placed on the caller side, the test stays green even if one is removed).
  - If the capacity (2048 entries) is exceeded, everything is discarded. There is no LRU because, with a capacity well above the number of visible cells (at 96 DPI, medium size, 4K full screen, 32 columns × 16 rows = 512), re-fitting right after discarding costs at most 1 frame.
  - What remains is the cost of **the actual drawing itself**. Drawing one fitted line with `DrawTextW` takes, at 96 DPI (width 112), 161µs for a long Japanese name, **68µs even for a short name** and 71µs for mixed, and 22 to 28µs for ASCII. At 144 DPI (width 168), they are 194 to 204µs / 106 to 112µs / 108 to 113µs / 25µs respectively (measurements re-taken in #1651. It is not "a matter of long names only"). It is rasterization via font linking, and specifying `Yu Gothic UI` directly would make the measurement 8 times faster, but the glyph shapes of the Latin part of a mixed name (for example, a stem of Japanese characters followed by `_2026.txt`) would change = the display would change, so it cannot be adopted as an optimization.
  - **What this cost is multiplied by is not "the number of visible cells" but "the number of visible cells × the number of redraws"** (found in the measurement of #1651). With partial redraw, the former drops to the portion hit by the update rectangle rather than all the visible cells (#1660). For details, see [Redraw cost](#redraw-cost-1651) below.
- **Dimming of the inactive pane** (#1429, opt-in): a view that received a dimming amount with `set_inactive_dim(alpha)` lays one veil of the base color (`Palette.bg`) over the back buffer on which the content has been drawn, and then does `BitBlt`. The reason for not weaving opacity individually into text, icons, thumbnails and the selection fill is that **dimming need not be implemented per kind of drawing** (an icon is an `HICON` with the color baked in, a thumbnail is an `HBITMAP`, and neither has a port to swap the foreground color). **Column headers are out of scope** — a label is a part for reading "which column", and darkening it does not convey which pane is the operation target. By default (`alpha == 0`) `fill_translucent` returns immediately, so no drawing cost is added to a configuration that does not dim. In high contrast it does not dim ([Theme 2.5.1](theme.md)). The vertical scroll bar is drawn by the OS as a non-client area (`WS_VSCROLL`), so it is out of scope here too.
- "Whether I am active" is **not known to the view**. It cannot be substituted by the presence of focus (`GetFocus`) — when the app is deactivated both panes lose it, and the tree uses the same view implementation too — and the value is distributed by `PaneManager` from a single assignment point ([configuration 1.11](../operations/configuration.md#111-how-panes-are-shown-panes)). Only the dimming of the selection color (`sel_bg_inactive`) is switched by focus as before (the same behavior as the native ListView).
- All colors are derived from `ColorTokens` of `presentation/theme` by `Palette::from_tokens()` and rebuilt by `apply_theme()`. The fonts too are created and destroyed by the view itself from `theme`.

### Redraw cost (#1651)

`paint` builds a single rectangle (`dirty`) by intersecting `ps.rcPaint` with the client rectangle, and **aligns the drawing and the blit to it** (#1660). There are 5 places to align to:

1. The background `FillRect`
2. The clip of `mem_dc` (once, right after selecting the back-buffer bitmap)
3. Re-applying the row clip (`IntersectClipRect(mem_dc, 0, header_h, width, height)`) **after** it is released with `SelectClipRgn(None)` — releasing also removes the clip of the update rectangle
4. The dimming of the inactive pane (#1429)
5. The final `BitBlt`

**The invariant to keep is "the drawn range covers the update region"**, and `rcPaint` is its bounding rectangle so it can cover it. If 1 to 4 are narrowed below `rcPaint`, that portion goes to the screen without being drawn.

On the other hand, **narrowing 5 (`BitBlt`) is only for speed and is not needed for correctness.** The DC returned by `BeginPaint` is clipped by the update region, so even if the uninitialized part of the back buffer is transferred in full, it does not appear on the screen ("a full `BitBlt` produces garbage" in #1651 is wrong. In a build reverted to the full `BitBlt`, the 13 comparisons in the shot-by-shot table below did not differ by even 1 pixel). It is still narrowed because it saves transferring several MB per frame.

The gatekeeper that skips rows and cells is in **only one place**, `item_touches`. Drawing goes around the same range twice, with the backplate (pass 1 with GDI+) and the content (pass 2 with GDI), so if the decision were written in 2 places and only one went off, it would break as "the surface appears but the text vanishes", and moreover both checks would still pass green.

**The decision adds the overhang from the item's rectangle (`overlay_bleed`).** A corner badge (#887) is centered on **the very corner** of the icon frame, so it extends outside the frame by the radius — the details display has an icon of 16 against a row height of 20 (a margin of 2 above and below), and it really does go outside the row. If skipped without adding it, the badge vanishes on a frame where only the neighboring item was invalidated. The diameter, the overlap spacing, and the number that fit in the frame and the margin come from the same group of functions (`overlay_diameter` / `overlay_step` / `overlay_badge_rect` / `overlay_bleed`), and a test fails if only the diameter is changed and the margin is forgotten. **Cells line up without gaps, so adding the margin brings the surrounding cells into the target even for the invalidation of 1 cell** (7.4 cells in measurement). Even so, that is 1/18 of all visible cells.

Measurement (144 DPI, maximized, client 2849x1824, grid medium size, all Japanese names. A real machine with temporary instrumentation put into `paint`, debug build. Times are medians):

| Mode | Update rectangle of 1 frame | Items drawn | `paint` total |
| --- | --- | ---: | ---: |
| Grid | `180x201` (1 cell) | 7.4 | **1.9ms** |
| Grid | `1440x834` | 38 | 10.5ms |
| Grid | `2849x1824` (full) | 131 | 30.3ms |
| Details | `918x30` (1 row) | 3 | **2.0ms** |
| Details | `918x480` | 18 | 7.6ms |
| Details | `2849x1824` (full) | 60 | 33.0ms |

**The full rows are the values of every frame before the fix** — before the fix, all visible cells / all visible rows were drawn regardless of `rcPaint`, so even a frame that invalidated only 1 cell was in the 30ms class. Partial redraw gives **about 16 times**.

#### Scrolling (#1661)

Scrolling frames were invalidating **the whole client area** with `InvalidateRect(hwnd, None)`. Even with the mechanism of narrowing to the update rectangle (#1660) in, "the whole is the update rectangle", so only scrolling was left redrawing all visible cells / all visible rows.

So **the existing pixels are shifted by the amount of movement, and only the exposed band is invalidated** (`ScrollWindowEx`). Only below the header is shifted, and the exposed band rides on `ps.rcPaint` and goes through the route above as it is.

- **The shift comes before the following of hover (`apply_hot`).** Hover (#731) invalidates only the changed item, but its rectangle has already been taken in the post-scroll coordinates. If `ScrollWindowEx` were called afterward, the update region would be shifted **once more**, and the redraw of the hover would appear at a position off by one scroll.
- **What can be used is only the route where "there is nothing else to reflect"** (wheel / scroll bar / auto-scroll of edge hover). `sync_scroll_pos` is also called from routes that changed the selection or focus, and leaves their redraw **to a whole-area invalidation** (`input::apply_outcome` `return`s once it has called `sync_scroll_pos`). If all routes were tilted toward the shifting side, the selection would not be reflected with keyboard movement. The two ports used to tell them apart are `sync_scroll_pos` (whole area) and `sync_scroll_pos_scrolled` (pixel shift).
- **Frames that have drawing fixed to client coordinates fall back to the whole area**: the rubber band (#838. The start point is in content coordinates and the current position is in client coordinates, so on scrolling **the shape of the rectangle itself changes**) / internal D&D (#587. `DropHighlight::View` is the frame around the view's perimeter) / inline rename (#899. The `EDIT` is a child window and does not move together with the pixels; `inline_edit::reposition` moves it separately). All of them are auto-scroll (1 row per 80ms) or rare states, so they do not bear on the speed requirement.
- The decision is in **only one place**, `renderer::scroll_shift` (if the gatekeeper were also written on the caller side, the check would stay green even if one were removed). `SW_ERASE` is not attached — `WM_ERASEBKGND` returns `1` and does nothing, and the background is painted by `paint`. `SW_SCROLLCHILDREN` is not needed either (the only child window is the `EDIT`, and during that time it falls back to the whole area).
- **`ScrollWindowEx` also shifts the not-yet-drawn update region together.** Even if you scroll on a frame where a wait for the reflection of asynchronous icons remains, the invalidated item and the pixels move by the same amount, so the positions match.

**A rotation of less than a pixel is carried over to the next message** (`wheel_pixels`, #3385), so a notch that a high-resolution wheel sends in small parts scrolls as far as a whole one. The tree goes through the same code.

**1 notch is not 1 row.** The distance of 1 wheel notch is the Windows "lines to scroll" setting (`SPI_GETWHEELSCROLLLINES`, default 3, read at every wheel message by `wheel::wheel_lines`, #3417) times one line, capped at one page (`wheel::notch_distance`). In the list and the tree a line is one row (`metrics.row_height`); in the grid it is the scaled `ROW_HEIGHT` (#535); a page is the distance of the PageDown key (`page_rows × metrics.row_height`, a cell row in the grid). `WHEEL_PAGESCROLL` scrolls one page per notch, and 0 turns plain wheel scrolling off (nothing is carried over); Ctrl+wheel keeps changing the display step (#883), except in the tree, where Ctrl+wheel is plain scrolling and keeps the fixed 3 rows, outside the setting (`wheel::FIXED_NOTCH_LINES`). With the default 3, at 144 DPI it is `30px × 3 = 90px`. In the details display it is 3 rows, and in the grid (cell height in the 200px class) **1 to 2 cell rows** fall into the exposed band.

Measurement (144 DPI, maximized, client 2849x1824, the grid is medium size, 600 Japanese names. Medians taken by alternating "a frame of 1 notch" and "a frame redrawn in full with `RedrawWindow`" in the same build. Debug build):

| Mode | 1 notch (`2849x90`) | Full (`2849x1824`) | Ratio |
| --- | ---: | ---: | ---: |
| Grid | **4.1ms** | 30.9ms | 7.5x |
| Details | **3.9ms** | 33.4ms | 8.6x |

#### Resizing (#1967)

`WM_SIZE` invalidates **the whole client area**. Unlike scrolling (#1661), a form that shifts pixels cannot be taken — because in this frame **the content that should be visible itself changes**. `Layouter::set_viewport_height` calls `clamp_scroll()`, so the scroll position is rounded by the amount `max_scroll_offset` shrinks on enlargement, the tree's name column width = the middle ellipsis of the label changes via `sync_tree_column_width`, and the grid's number of columns changes via `sync_grid_layout`.

**If the retained pixels are left alone, they remain.** The class style is only `CS_DBLCLKS` without `CS_HREDRAW` / `CS_VREDRAW`, and the parent's layout (`DeferWindowPos` of `main_window_layout`) also invalidates only the newly exposed band, so the pixels of the pre-enlargement client rectangle remain as they are. #1967 surfaced as these **remaining on screen with "the scroll position before rounding, and the name column from when it was narrow"** (the fingerprint is that the bbox of the remaining region fits exactly inside the pre-enlargement client rectangle. The measurement was 8305px / bbox (8,8)-(84,475) when widening the tree horizontally from 900→2400, with the pre-enlargement size 85x482).

- **The form of adding `CS_HREDRAW | CS_VREDRAW` to the class is not taken.** It would interpose the OS-side erasure on every frame of a splitter drag, and the "conditions for invalidating" would be scattered over 2 places, the class registration and the handler.
- **The optimization of invalidating only the retained region is not put in either.** All other mutators in the view end with `invalidate()` (whole area), and `paint` narrows by `ps.rcPaint`, so the invalidation may be coarse. The cost is that 1 frame during live resize / splitter drag becomes a full redraw (the "Full" column of the table above = the 30ms class at 144 DPI, debug).
- **The entry point is not only window enlargement.** The same `WM_SIZE` also comes from splitter drag, toggling the tree / preview / toolbar / status bar, a change of pane configuration, and a DPI change. The arm is in the single `wnd_proc` of `NextFilerItemListView`, so all modes of details, grid and tree pass through it.
- The check is `resizing_invalidates_the_whole_client_area` (it stands up a `WS_POPUP` host off-screen, sends `WM_SIZE`, and pins that `GetUpdateRect` returns the whole client area). **It cannot be measured with a hidden window** — it does not accumulate an update region, so even calling `InvalidateRect` directly returns empty (measured).

#### Before the fix (measurements of #1651)

`paint` did not use `ps.rcPaint` for drawing; the only clip applied to `mem_dc` was the single one "below the header", the background `FillRect` was the whole client area, `draw_grid` / `draw_rows` drew all the visible cells / all the visible rows of `Layouter::visible_range()`, and the final `BitBlt` was also the whole area. The only thing that read the update rectangle was the dimming of the inactive pane (#1429).

On the other hand, the invalidate side has routes that pass **only 1 item** (`invalidate_item`) — the hover fade (#682), the reflection of asynchronous icon resolution, and the resolution of the "Status" column (#1105). That is, **it redrew all the visible cells after invalidating only 0.7% of the screen**:

| `rcPaint` of 1 frame | Labels drawn | Label total | `paint` total |
| --- | ---: | ---: | ---: |
| `180x201` (1 cell = 0.7% of the client) | 150 | 17.0ms | 32ms |
| `2849x1824` (full. 1 scroll notch) | 150 | 12–17ms | 29–35ms |

While tracing 5 cells with hover for 2 seconds, 32 frames occurred, using **about 1.0 second of UI thread time** (because `HOVER_IN_MS`=167ms is divided into `TICK_MS`=16ms steps, hovering over just 1 cell is about 10 frames).

The number of visible cells (measurement of `visible_range()`. Re-taken with the cell height of #1624):

| | Medium | Large | ExtraLarge |
| --- | ---: | ---: | ---: |
| 96 DPI 1200x800 (equivalent to a pane) | 70 | 35 | 20 |
| 96 DPI 1900x1000 (maximized) | 120 | 66 | 40 |
| 96 DPI 4K full screen | 496 | 264 | 153 |
| 144 DPI maximized | 91 | 45 | 28 |

Scrolling is `InvalidateRect(None)`, so even narrowing to the update rectangle left it as the whole area. That is handled separately, by shifting pixels and redrawing only the exposed band (#1661. [Scrolling](#scrolling-1661) above).

#### How to confirm that the display does not change

A full redraw (`dirty` == the whole client area) is **exactly the same route as before the fix**, so comparing a screen where the same state was made by partial redraw with a screen redrawn in full with `RedrawWindow` directly reveals defects peculiar to partial redraw (drawing omissions, leftover background, garbage). With details / grid / grid + groups / tree × hover enter, hover move, right after scrolling, + during inline editing, in 13 cases the difference was **0 pixels** (a control build with the gatekeeper broken was red in all 13 cases). The scrolling of #1661 is of the same form, and in 9 cases of details (no scroll, down, up, groups) / grid (down, up, groups, with hover kept on) / tree the difference was **0 pixels** (a control build that does not invalidate the exposed band was red in 6 of 8 cases). Notes on the comparison:

- **Do not shoot with `PrintWindow`** (found in #1661). Each call invalidates the whole window and **causes a full `WM_PAINT`** (with instrumentation put in, one frame whose `rcPaint` is the whole client area appears per shot), so the left-over pixels are repainted before shooting. **Both P and F become "what was fully redrawn at the moment of shooting", and defects of partial redraw cannot in principle show** — even a control build that invalidates no exposed band at all came out green in 6/6. Copying directly from the screen (`Graphics.CopyFromScreen`) turns the control red, and the red boxes match the exposed band (the bottom edge for a downward scroll, the top edge for an upward scroll). For that the app must be in the foreground (having it bring itself to the front through the single-instance IPC is reliable).
- **Wait until it is still** (in #1661, 6 consecutive identical frames + **shoot P, then take one more 1.2 seconds later and use that nothing has changed as the gate**). The asynchronous resolution of icons **arrives in chunks, and the gap between chunks can be longer than the wait**, so if lax, an intermediate state is read as "still" and the content itself changes between P and F (this actually slipped through twice, both times as "only the partial side stayed as the low-resolution placeholder").
- **Do not hard-code the display mode.** View settings are persisted per folder (#478), so which mode it opens in at startup depends on the previous run. If you "shoot the grid thinking it is details", you get all green without ever seeing one of the layouts. `IDM_VIEW_GRID` is a toggle, so confirm the actual mode with a machine-readable observation point (the measurement log, the presence of column headers, and so on) before aligning it.
- **Exclude the inline rename `EDIT` from the comparison.** It is a child window, the list does not draw it (`WS_CLIPCHILDREN`), and the caret keeps blinking and does not come to rest.
- Because it is a screen capture, **another app's notification toast may overlap** (it actually did. In #1661 too, a Claude notification was captured at the lower right of the list and became a false red of 585x140). When a difference appears, first look at the bounding rectangle and the cut-out. **Re-shoot the cases with a difference** (a toast disappears in a few seconds, so if it is about the implementation, it remains after re-shooting).
- Verification of scrolling **also includes the return direction** (#1661). With the downward direction alone, the items in the exposed band have icon resolution still to run, so **the reflection of the asynchrony repaints the left-over**, and the defect is hidden. Scrolling upward back to resolved rows has no such rescue.

**Option not taken (measured in #1651 and rejected):** replacing it with DirectWrite / Direct2D was sufficient in speed (for 150 labels at 96 DPI, against 12.78ms of the current GDI, creating an `IDWriteTextLayout` every frame is 3.13ms = 4.1 times, and holding the layout is 0.61ms = 21 times. `ID2D1DCRenderTarget::BindDC` can draw directly onto the existing back-buffer DC, so mixing with GDI is not an obstacle either). **But the display changes** — drawing the same string, same face and same px, 30.7% of the pixels by default, and 29.5% even with `DWRITE_RENDERING_MODE_GDI_CLASSIC` / `GDI_NATURAL`, do not match. The number of ink pixels matches at 485, so it is not the amount but **the position of the glyphs** that moved. It is not adopted because it falls under the policy of not changing the glyph shapes for the sake of speed (#670, #1625).

---

## 10. The `ListViewOperation` trait (public API)

Methods that have a default implementation degrade to no-op / an empty value in views that lack the corresponding feature (test mocks and so on). The tables below are the main ones (for the full list, `ListViewOperation` (`components/specs.rs`) is canonical).

### Window and display

| Method | Description |
| --- | --- |
| `get_handle()` | Returns the `HWND`. The driving side gives the position and size by passing this handle to `DeferWindowPos` (the 1-batch placement of `windows/pane_layout/{dual,single}.rs`. The view-side `resize()` was removed in #1194) |
| `set_focus()` | Moves the focus |
| `invalidate()` | Schedules a redraw |
| `set_visible(visible)` | Switches show / hide |
| `apply_theme(theme, font)` | Applies the theme. **`font` is not used** (the view creates and destroys it itself from `theme`) |
| `set_search_highlight(matcher, marked_only)` | Sets the matcher for the match-range highlight of the incremental search (#1469). `None` clears it. `marked_only` is during a mark search (#2293), and when true, unchecked rows are not painted. §9 |
| `set_inactive_dim(alpha)` | Sets the dimming amount of the inactive pane (the opacity of the base-color veil, 0 is no dimming). Redraws only when the value changes (#1429) |
| `view_mode()` / `set_view_mode(mode)` | Get the display mode / switch List ⇄ Grid (#535) |
| `icon_size()` / `set_icon_size(size)` | Get / set the grid's icon size step. Setting returns the stable IDs of the discarded thumbnails (#883) |
| `take_pending_icon_size()` | Takes the `(ViewMode, IconSize)` confirmed by Ctrl+wheel (#883) |
| `group_role()` / `set_group_role(role)` | Get / set the criterion of the group display. `None` clears it (#880) |
| `dpi()` | The DPI used for the layout. Used by callers that convert a setting value in logical px to real pixels (#883) |
| `set_placeholder(placeholder)` | Sets the reason to draw when there are 0 items (#897) |

### Model and data

| Method | Description |
| --- | --- |
| `set_model(model)` | Replaces the model to display (owned by the view) |
| `append_streaming_batch(items)` | Appends a streaming batch to the end (#533) |
| `apply_diff(diff)` | Reflects one diff and returns `Option<ListDiffApplied>` (#548) |
| `item_at(index)` | Returns a clone of the item at display order `index` (#625) |
| `for_each_item(f)` | Scans all items as `(display index, stable ID, &FileItem)` (#625) |
| `for_each_unfiltered_item(f)` | Scans ignoring the quick filter (for the comparison partner of #861) |
| `stable_id(index)` | The stable ID of display order `index` (#540) |
| `get_item_count()` | The total number of items being displayed |
| `total_item_count()` | The total count ignoring the filter and excluding `..` (#642) |

### Role resolution

| Method | Description |
| --- | --- |
| `viewport_range()` | Returns the current visible range |
| `apply_resolved_icon(source_id, icon)` | Reflects a resolved real icon (`IconRef` = index + the shell's overlay index, #898) onto 1 row |
| `apply_resolved_thumbnail(source_id, thumb)` | Stores a thumbnail in the LRU and **returns the list of evicted stable IDs** (#534) |
| `apply_resolved_cell_text(source_id, column, text)` | Reflects a cell text obtained later onto 1 row, 1 column (#1105 / #39). It takes priority over the row data in any column |
| `custom_icon_from_svg(res_id, tint)` | Registers an SVG resource as a custom icon and returns the iIcon (#656). `tint: Option<u32>` is `0xRRGGBB`, and `None` leaves the original color (#1771) |

### Columns

| Method | Description |
| --- | --- |
| `set_columns(theme)` / `update_column_headers(theme)` | Rebuild the columns / update the header labels. **`theme` is not used** (they are built from the DPI and the locale) |
| `set_visible_columns(columns)` / `visible_columns()` | Apply / get the visible columns (canonical order, Name required, #836) |
| `point_in_header(screen_x, screen_y)` | Whether the coordinates are inside the List-mode header band (#836) |
| `apply_saved_column_widths(widths)` | Applies the saved column widths (96dpi logical px) (#834) |
| `take_pending_column_widths()` | Takes out the confirmed column width map (#834) |
| `autofit_columns(column)` | Fits column widths to the content (#1499). If `column` is `Some`, that column; if `None`, all displayed columns. Returns `true` if fitted. The result is taken with `take_pending_column_widths` and saved. The real view's inherent API is split into `autofit_column(column)` / `autofit_all_columns()`, and the trait's `autofit_columns` delegates to them (`view_ops.rs`) |
| `request_auto_fit()` | Requests the re-fit of always-autofit (#1829). Called right after turning the setting on |
| `column_at_point(screen_x, screen_y)` | The stable ID of the column under the coordinates (#1499). `None` outside the header band |

### Selection, focus and check

| Method | Description |
| --- | --- |
| `get_selected_item_index()` / `get_selected_item_indices()` | The index of the highlight selection (single / multiple) |
| `get_focused_item_index()` | The index of the focused item |
| `set_selected_item(index)` | Highlight-selects an item |
| `remove_selection_and_focus(index)` / `clear_all_selection_and_focus()` | Clear highlight/focus (individual / all) |
| `ensure_visible(index)` | Scrolls an item into the view (**does not send the visible-range change notification**. #1116) |
| `scroll_offset()` / `set_scroll_offset(offset)` | Get / restore the scroll position (px) (#1407. Like `ensure_visible`, it does not send the visible-range change notification) |
| `is_selected(index)` | Returns the check state |
| `toggle_selection(index)` / `select_all(select)` / `has_any_checked()` | Toggle a check / check all or clear all / whether any exist |
| `checked_paths()` / `set_checks_by_path(paths)` | Capture the real paths of the checked rows / put only the rows specified by path into the checked state (#1407. Carrying marks across re-enumerations. The latter is replacement, not addition) |
| `mark_by_pattern` / `toggle_mark_by_pattern` / `invert_checks` | Bulk pattern marking and check inversion (#860 / #1487). The parsing of the input (switches, regular expressions) is done by the caller (the address bar), and a `MarkPatternSpec` is passed here — a format error must be conveyed to the user, and only the place that parsed it can do that |
| `mark_by_compare(other, criteria)` | Folder comparison mark (#861) |
| `mark_to_end()` / `mark_to_start()` / `mark_range_from_anchor()` / `mark_similar(kind, case)` | Mark from the cursor onward / backward (#1346), range mark from the position of the last mark (#1346), mark of the same extension / base name (#1459). All are additive and exclude `..` |
| `file_type_summaries()` | Returns the 2 file type summaries (#1467), of the displayed list and of the check set, in 1 call |
| `export_targets()` | The target of the list export (#1366). If the check set (excluding `..`) is not empty, that; if empty, all displayed rows. The 2nd value is whether it was taken from the checks |
| `selection_summary()` | The selection's count, total size and presence of files (#680) |

### Sort, filter and interaction

| Method | Description |
| --- | --- |
| `take_pending_sort()` | Takes out the sort request confirmed by a header click (#540) |
| `set_sort(spec)` | Applies a synchronous sort (#540. `spec` is a `SortSpec` including secondary keys, #1462) |
| `sort_snapshot()` / `apply_sorted_order(spec, order)` | Take the snapshot of a background sort / apply the result (#540) |
| `set_filter(query)` / `filter_active()` | Apply the quick filter / whether it is active (#642) |
| `set_held_filter(query)` | With the same matching as `set_filter`, exempts folders from matching and always shows them (held filter #1347, #2229). §8 |
| `filter_reads_metadata()` / `mark_awaits_metadata()` | Whether the quick filter includes a metadata condition (#2572) / whether the displayed rows include files with metadata not yet scanned (#2578). Default `false`. §6, §8 |
| `index_at_point(screen_x, screen_y)` | The display index of the row under the coordinates (#884. `None` for a margin) |
| `folder_index_at(x, y)` | The display index of a folder row that can be dropped on (#587) |
| `take_pending_drop()` | Takes out the confirmed drop information (#587) |
| `begin_inline_rename(index)` / `take_pending_rename()` | Start the inline rename / take out the confirmed value (#899) |

The node operations of the tree mode (`set_children` / `expand_node` / `take_pending_expand` and so on) are in the separate trait `TreeViewOperation`. For details, see [treeview.md](treeview.md).

---

## 11. Dependencies

### What the view depends on

| Depends on | Purpose |
| --- | --- |
| `application/item_model.rs` | The display data model (`ItemModel` / `ItemRoles` / `IconRef` / `SortRole`) |
| `application/roles_updater.rs` | Asynchronous role resolution of the visible range (`ViewportRange` / `ThumbBitmap`) |
| `application/folder_compare.rs` | Folder comparison mark (`FolderIndex` / `CompareCriteria`, #861 / #1349) |
| `domain/name_matcher.rs` | Matching for the quick filter and pattern marks (#642 / #860) |
| `application/item_condition.rs` | Interpretation and matching of the quick filter's token grammar (the name part + `type:` / `after:` / `before:` / `size:` / `attr:`, #1356) |
| `components/specs.rs` | Port definitions (`ListViewOperation` / `TreeViewOperation` / `ListDiff` / `PendingDrop`) |
| `components/info_tip.rs` | The info tip of hover dwell (#896) and its thumbnail (#1435) |
| `presentation/theme` | Color tokens (`ColorTokens`), typography, DPI scaling |
| `presentation/gdiplus` | Anti-aliased drawing (rounded backplates and so on) |
| `presentation/glyph_icon` | The Fluent glyph of the placeholder (#897) |
| `presentation/icon_helper` | System image list and shell icon retrieval |
| `presentation/text_ellipsis.rs` | The middle ellipsis of the name column and the grid label (`fit_with_extension`, #1470 / #1554). The cache of the result is `item_list_view/label_layout.rs` (#1625) |
| `presentation/utils.rs` | Aggregation of the selection summary (`SelectionSummary` / `summarize_selection`, #680) |

### What holds and drives the view

| Caller | Relationship |
| --- | --- |
| `window_state/tab.rs` | Held inside `Tab` as `Option<Box<dyn ListViewOperation>>` |
| `components/pane.rs` | Accesses the active tab through `Pane` |
| `windows/listview_notify_handler.rs` | The receiving side of `ILVN_*` notifications (details / grid) |
| `window_state/roles_controller.rs` | Seed / submission / pause / resume of role resolution |
| `window_state/view_settings_controller.rs` | Toggles for display mode, visible columns and showing hidden files |

---

## 12. Resource management

- The view's `HWND` is destroyed automatically along with the destruction of the parent window (`MainWindow`). An explicit call of `DestroyWindow` is not needed.
- `ViewState` is stored in `GWLP_USERDATA` as a `Box` and released in `WM_DESTROY`. At the same time it calls `KillTimer` for 7 timers (scroll stop (ID 1), auto-scroll (2), spring loading (3), the info tip's display wait (4) and auto-dismiss (5), the hover fade (`HOVER_FADE_TIMER_ID` = 6), and the debounce of always-autofit (`AUTOFIT_TIMER_ID` = 7)), releases the `IDropTarget` with `RevokeDragDrop`, and the drawing font (`HFONT`) and the custom image list with `DeleteObject`.
- The `EDIT` background brush (#899) when destroyed during editing also needs explicit release. The child window itself disappears with the destruction of the parent, but a GDI brush is not released by that.
- The system image list is **a shared handle, so it is not destroyed**. Only the list for custom icons is owned by the view (it is kept independent because, if made a copy of the system list, icon indices registered with the shell after the copy would be out of range and be drawn blank).
- The thumbnail `HBITMAP`s are owned by `ThumbnailCache` and `DeleteObject`ed through the drop of `Box<dyn ThumbBitmap>` on capacity overflow, `set_model` and view destruction.
