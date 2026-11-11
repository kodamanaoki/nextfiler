# Folder Bar (the permanent bookmark bar) Specification

## 1. Overview

`FolderBar` is an owner-draw control that always lays out the bookmarks ([bookmarks](../operations/registered_folders.md)) as **one button per bookmark** (#1431). It is the **third row added below the command bar row** of the header band (Mica, #822); clicking moves the active pane, and dropping files copies / moves them to that folder.

- **Window class:** its own registered `NextFilerFolderBar` (`WS_CHILD | WS_CLIPSIBLINGS`. Hidden by default; `layout_header` looks at the visibility state and makes it visible)
- **Parent:** a **direct child** of the main window. It is not made a child inside the band, because the drop target (`ExternalDropTarget`) looks up `WindowState` from the `GWLP_USERDATA` of `GetParent`
- **Implementation files:** `src/presentation/components/folder_bar.rs` + `folder_bar/{state,renderer,event_handler,accessible}.rs` (`accessible.rs` is the exposure to assistive technology. [Accessibility](../../development/accessibility.md))
- **Controller:** `src/presentation/windows/window_state/folder_bar_controller.rs` (`FolderBarController`. Synchronizes the list and handles requests from the bar)

Drawing, hover and notification to the parent follow the manner of the breadcrumb (#676) and the command bar (#677).

| Operation | Result |
| --- | --- |
| Left click | Move to that folder in the active pane |
| Middle click | Open in a new tab (`open_path_in_background_tab`. The setting `new_tab_find_existing` also applies) |
| Right click / `Shift+F10` / Application key | Popup [Open, Open in New Tab, Open in Other Pane] |
| Click on "»" | A popup list of the bookmarks that did not fit. Choosing one moves to it in the active pane |
| Drop of files | Copy / move to that folder (§7) |

---

## 2. Showing and hiding

It is **hidden** by default (`window.show_folder_bar = false`). There are 3 entry points.

| Entry point | Content |
| --- | --- |
| View > Layout menu "Folder Bar(&6)" | `IDM_VIEW_FOLDER_BAR`. With a check mark. The letter keys of the View menu were used up when it was added, so the free digit `6` is made the mnemonic |
| Command palette | `toggle-folder-bar` (aliases `folder-bar` / `bookmark-bar`). No default key is assigned (it can be assigned in `[keybindings]`. [Command specification](../operations/commands.md)) |
| Settings dialog "View › Layout" panel | The "Show folder bar" checkbox (`ID_CHECK_FOLDER_BAR`, `panel_layout.rs`) |

The state is held by `LayoutState::show_folder_bar` and persisted to `window.show_folder_bar` ([Settings and configuration](../operations/configuration.md)). The entry point of switching always goes through `LayoutController::apply_bar_visibility` (the merge point that gathers the Mica extension amount, the toast's bottom margin and the re-layout. [Layout 2.3](layout.md#23-header-band-address-bar-row--command-bar-row--folder-bar-row)).

- Hiding it also removes it from the stops of the `Tab` cycle (`TabCycle::of` looks at `show_folder_bar`). If the band has the focus at the moment of hiding, `rescue_focus_from_hidden_bar` returns it to the active pane.
- For the height of the band, the 2 terms, the row height and the row gap, are added or subtracted together. Even with the command bar hidden, only the folder bar can be shown (it is packed directly below the address bar row).

---

## 3. Structures

```rust
pub struct FolderBar {
    handle: HWND,
    state: Box<FolderBarState>,
    tooltip: Option<Tooltip>,
    tooltip_capacity: usize,
    parent: HWND,
}
```

| Field | Type | Description |
| --- | --- | --- |
| `handle` | `HWND` | The handle of its own window class `NextFilerFolderBar` |
| `state` | `Box<FolderBarState>` | Mutable state shared with `wnd_proc` via `GWLP_USERDATA` |
| `tooltip` | `Option<Tooltip>` | A tooltip that holds tools for the buttons + "»" (§9) |

`FolderBarState` holds the list of registrations (`items`) and **its generation** (`generation: Option<u64>`. `None` if it has never received one), the rectangles of the laid-out buttons (`layouts`), the rectangle of "»" (`chevron_rect`), the rectangle of the hint text for 0 items (`hint_rect`), the hover fade (`hover`), the press positions of the left / middle / right buttons (`pressed` / `middle_pressed` / `right_pressed`. Held separately), the keyboard focus (`focused`), the button that a file drag is pointing at (`drag_hover`), and the colors, font, DPI and whether Mica is usable.

`HitZone` has 2 kinds, `Button(index)` (the value is **the index of the registration**, not the subscript of the layout) and `Chevron`.

### Trait `FolderBarOperation` (`components/specs.rs`)

`WindowState` holds it as `Option<Box<dyn FolderBarOperation>>` (`UiComponents::folder_bar`), and tests replace it with `MockFolderBar`.

| Method | Description |
| --- | --- |
| `set_folders(generation, folders)` | Passes the bookmarks to lay out (`FolderBarItem { label, path }`) and their generation. Does nothing if both the generation and the content are the same. When the items are replaced, discards the press, the hover and the target of the drag |
| `generation()` | The generation of the list currently laid out |
| `hidden_indices()` | The indices of the registrations that did not fit and went to "»" |
| `resize(x, y, w, h)` / `set_visible(visible)` | Placement and visibility |
| `apply_theme(theme, font, dpi)` / `set_mica_active(active)` | Reflect the colors, font, DPI and whether Mica is usable |
| `apply_accessible_name()` | Puts the name for assistive technology on again in the current locale (`acc-name-folder-bar`) |
| `invalidate()` | Redraw |

---

## 4. Layout

The row height is `constants::layout::FOLDER_BAR_HEIGHT` (28, at 96dpi), and the gap to the row above is `HEADER_ROW_GAP`. The placement is decided by `MainWindowLayout::layout_header` (when the command bar is not shown, the row is packed up together with it). The window ID is `constants::id::FOLDER_BAR`.

The button row is rebuilt by `recompute_layout` (every time the width, the registrations, the font or the DPI changes).

| Item | Value (96dpi) |
| --- | --- |
| Left and right margin `SIDE_PADDING` | 4 |
| Between buttons `BUTTON_GAP` | 2 |
| Padding inside a button `BUTTON_PADDING` | 6 |
| Glyph `ICON_SIZE` + gap to the text `ICON_TEXT_GAP` | 16 + 4 |
| Maximum width of a button `BUTTON_MAX_WIDTH` | 200 (a label that exceeds it is cut with an ellipsis) |
| Width of "»" `CHEVRON_WIDTH` | 28 |
| Vertical inner margin `VERTICAL_INSET` / corner radius `CORNER_RADIUS` | 2 / 4 |

The width of one button is "padding + glyph + gap + measured width of the label + padding", capped at the maximum width.

### When they do not fit (`fit_count`)

The pure function `fit_count(widths, avail, gap, chevron_w)` returns "how many can be placed" and "whether to place '»'".

- If everything fits, "»" is not placed.
- If they do not fit, the width of "»" (and the gap before it) is **reserved first**, and the rest are lined up from the head as far as they fit (dropping is preferred to drawing them overflowing. The same rule as the command bar).
- Even if not even one fits, "»" is placed (it becomes the entrance to everything that did not fit).
- The registration order is a priority the user has arranged, so they **overflow from the back**.

"»" opens a popup with `FolderBarController::on_overflow_requested` and lists only the items of `hidden_indices()`.

### When there are 0 items

Neither buttons nor "»" are placed, and the pale hint text `folder-bar-empty-hint` ("No bookmarks. Bookmarked folders appear here.") is drawn left-aligned. No key name is written (`register-folder` can be reassigned in `[keybindings]`, so announcing a fixed key would be wrong guidance for a user who reassigned it).

---

## 5. Drawing

`paint` in `renderer.rs` draws with a double buffer. Normally neither the frame nor the fill of a button is drawn, so it is one with the band, and the rounded backplate is laid only on hover / pressed / when it is the target of a drag (the same rule as `draw_button` of the command bar).

- **With Mica enabled (#822):** draws into a 32bpp DIB (`GlassBuffer`), and puts the label on with alpha by `TextTheme` (`DTT_COMPOSITED` of `DrawThemeTextEx`). GDI's `DrawTextW` disappears at alpha 0. The backplate is `AaCanvas` (GDI+), and the glyph is a 32bpp `DrawIconEx`. The ground of the band is not painted, and Mica shows through (the background is **painted back to alpha 0** by the parent's `WM_PAINT`. [Layout 2.3](layout.md#23-header-band-address-bar-row--command-bar-row--folder-bar-row) and [Theme](theme.md)).
- **With Mica disabled:** falls back to a DDB + the opaque band ground `bar_bg`.
- **Glyph:** the folder glyph (`glyph::FOLDER`) is baked into an `HICON` in the current color and DPI and kept (`rebuild_icon`. Re-baked on a theme or DPI change).
- **Colors:** borrows the `CommandBarColors` of the command bar; the label color is the text color of the breadcrumb, and the hint text is the chevron color of the breadcrumb (one step weaker).
- **hover:** a fade (#682, 167ms in / 83ms out). Stepped by `WM_TIMER` (ID 1).
- **High contrast (#905):** a 1px frame without fill, corner radius 0.
- **Target of a drag:** emphasized with a backplate of the same strength as pressed (`drag_hover`). The focus frame is drawn regardless of the state.
- "»" draws `»` in the UI font (the "…" of the command bar means something different, the overflow of commands, so the shapes are kept apart).

---

## 6. Input

`event_handler.rs`. Every action is handed to the parent by **posting** (`post_app_message`). Moving and popups rewrite the parent's `WindowState`, and popups run a modal loop, so they must not run inside the `&mut FolderBarState` that `wnd_proc` is holding (the same reason as the breadcrumb's flyout, #825 / #1714).

| Input | Action |
| --- | --- |
| Left button | On press, takes the focus and captures. `activate` only when the press and the release were on **the same item** (`same_zone`) |
| Middle button | Same as above, with a new tab (`new_tab = true`). Does nothing on "»" |
| Right button | A context menu only when the press and the release were on the same **button** (`context_menu_target`. "»" has no target folder) |
| `←` `→` | Move the focus. Stops at the ends (does not cycle). The order is "the group of buttons → '»'" (`focus_order`) |
| `Space` / `Enter` | Open the focused item (discards the paired `WM_CHAR`. Prevents the warning beep for a mismatched mnemonic of a popup) |
| `Shift+F10` / Application key | The context menu of the focused button (opened from the lower left of the button) |
| `Tab` | A stop of the cycle: command bar → **folder bar** → tree (only while shown. `TabStop::FolderBar`). On arrival, `WM_SETFOCUS` shows the focus frame on the first item. `WM_KILLFOCUS` removes the frame |

The vertical hit test looks at the whole band, not the rectangle (a click on the upper or lower margin is not dropped, and a click released outside the band during capture is not treated as an item).

### Messages passed to the parent

| `AppMessage` | Sent when | Receiver |
| --- | --- | --- |
| `FolderBarActivated { index, generation, new_tab }` | Left / middle click of a button, `Space` / `Enter` | `FolderBarController::on_activated` |
| `FolderBarContextMenuRequested { index, generation, x, y }` | Right click of a button, `Shift+F10` | `FolderBarController::on_context_menu_requested` (opens a popup. Called without holding `&mut WindowState`) |
| `FolderBarOverflowRequested { generation, x, y }` | "»" | `FolderBarController::on_overflow_requested` (same as above) |

**The destination is passed as a pair of the registration's index and the generation that counted that index.** This is because, if the list changes between the posting and the handling, the same index can point at a different folder. `FolderBarController::resolve(state, index, generation)` returns the path only when the generation matches, and if it mismatches, discards the request and re-lays the bar (a single no-op does less harm than moving to a different folder).

Moving merges into `NavigationController::navigate_to_path` (the active pane), a new tab into `open_path_in_background_tab` (#1418), and the other pane into `NavigationController::open_path_in_other_pane` (#1496).

---

## 7. Drop (#1431)

Dropping files on a button copies / moves them to that folder. It is **only one surface added** to `ExternalDropTarget`, the same COM implementation as the list, the tree and the tab bar, so the permission cursor, the modifier keys, the right-drag menu, the virtual drag and the suppression of the double deletion of move are shared.

- Surface: `DropSurface::FolderBar(HWND)` (`ExternalDropTarget::for_folder_bar`). `FolderBar::new` calls `RegisterDragDrop`, and `Drop` calls `RevokeDragDrop`.
- Destination: `DropDestination::RegisteredFolder { index, generation }` ([ListView](listview.md), "How the destination is pointed at"). `folder_bar::drop_destination_at` sends `NFFB_DRAG_OVER` to the bar, receives "the index of the button being pointed at + 1", and reads the generation from the same state to build it. It does not query when it is not a file drag (no hover is shown).
- Resolution: `FileOperationController::resolve_drop_target` → `resolve_registered_folder_drop_target`. It checks the generation with `FolderBarController::resolve`, and **rejects a generation mismatch, out of range, and a synthetic view (`is_synthetic_view`. A list of search results or tags)**. The FS is resolved with the active pane's navigator, the same as for the transfer to a bookmark and the tree node (`resolve_fs`).
- "»" does not become a drop target.
- From here on, the permission (`evaluate_drop`), the modifier keys, the right-drag menu and the submission (`submit_transfer`) are common with the existing ones.
- **The manual internal D&D (`drop_view_at`) does not reach it** (the same as the tab bar).
- **There is no spring (move by dwelling).** It has no dwell timer like the tab bar. The emphasis of the button being pointed at is kept even during a menu (`cancel_dwell_before_modal` does nothing).
- **It shows a drop description ("Move to dstA" beside the cursor).** The buttons of a short bar are exactly covered by the drag image the shell draws (a large thumbnail), and the emphasis of the button being pointed at cannot be seen (confirmed in-app). So it writes `CFSTR_DROPDESCRIPTION`, the same as Explorer, into the `IDataObject` during the drag, and shows the name and the effect of the destination in text (`itemviews/drop_description.rs`. The wording is `drop-desc-move` / `drop-desc-copy` / `drop-desc-link`, and `%1` is replaced by the shell with `display_label()`). It is shown **only while a button is pointed at as permitted** (`description_target`), and is removed when it leaves, when it is dropped away, or when it is dropped. #2745 extended it to the tab bar, the list and the tree (it is the same receiving port `ExternalDropTarget`, so the rules are common. How the destination name is drawn and how the wording is chosen are below). The `IDataObject` is not passed to `DragOver`, so it is kept at `DragEnter`.
  - Writing alone does not show it (confirmed in-app). Two things are needed: (1) while a description is shown, at every `DragOver`, post `DDWM_UPDATEWINDOW` (`WM_USER + 3`) to the window of the drag image (the window handle is in the data's `DragWindow` format) to have it redrawn (`drop_description::post_update`. The window is looked up once per drag with `drag_window` and kept). Sending it just once right after rewriting is not enough, because the following `IDropTargetHelper::DragOver` rebuilds the display and drops the description, and it does not appear until the next rewrite (confirmed in-app). **Keep sending even after it leaves, if it was written even once in that drag**—only once right after it leaves would leave the previous wording when the effect stays permitted (moving from a tag node to an ordinary folder by right drag, etc.) (confirmed in-app in #2745. A leaving that changes to forbidden erases the mark together, so it is not shown). (2) The drag source sets `IDragSourceHelper2::SetFlags(DSH_ALLOWDROPDESCRIPTIONTEXT)` and has initialized the image. NextFiler's own drag (`drag_source::run_file_drag`) completes `InitializeFromWindow` with the flag, with the same window and the same data, before `SHDoDragDrop`. A drag from Explorer has it set from the start. This flag works for every drop target, so when NextFiler is dragged to the **outside** (Explorer, the desktop), the other side's description ("Move to: …") now appears too.
  - The destination name and the wording are decided by `FileOperationController::drop_label_at`. The classification goes through the same `resolve_drop_target` as the permission cursor and the submission (if they were derived separately, there would be a discrepancy such as showing "Move" but doing a tag assignment).
    - A button of the folder bar → the `display_label()` of the bookmark
    - A tab → the heading the band is currently displaying (`TabControlOperation::caption`)
    - A folder row of the list → the name of that row. A margin / a file row → the heading of the active tab of that pane
    - A node of the tree → the display string of the node
    - A tag node (#1770) → "Add tag "X"" (`drop-desc-tag`. The image is a link)
    - Reordering within the Pinned section (#1899) → "Reorder here" (`drop-desc-reorder`). It is not a transfer, so "Move" is not written
    - Every name is looked up **without querying the shell** (the display-name query of `Tab::get_name` freezes on an unreachable NAS. It is called at every `DragOver`). When there is no heading, it is built from the path alone
    - **An enumerating tab does not use its heading.** The heading is not updated until the enumeration completes, but the current location (= the destination) advances at the first batch, so showing the old folder name would disagree with the transfer destination. During enumeration: the custom name (#1437) → a name built from the path alone
  - It writes **only when the destination or the effect changes** (`description_step`. `DragOver` comes repeatedly even when the mouse is still, and the data from Explorer is a proxy across processes). It removes only what it wrote itself (it does not erase the descriptions of other surfaces or of the drag source).
  - **It is not shown during a right drag.** On release a menu chooses the effect, so the "Move" / "Copy" obtained from the modifier keys is not yet decided. Only a tag node assigns without showing a menu even on a right drag (#1770), so it is shown there.
  - **It is not shown in the virtual drag whose source is the cloud or an archive (#597).** `run_virtual_file_drag` does not make the drag image itself (it calls `DoDragDrop` without an image), and its own data object receives `SetData` and discards it. The description is drawn by the window of the drag image, so writing it does not make it appear in a drag without an image. The manual internal D&D (`drop_view_at`) does not go through OLE, so there is nowhere to write to.

---

## 8. Synchronizing the list

The bookmarks share a single `RegisteredFolderManager` across all windows (#798), and there are many routes of change. Instead of making every route remember to update the bar, **the manager advances the generation every time the content changes**, and the bar side checks the generation and re-lays only when it mismatches.

- `RegisteredFolderManager::generation()` / `snapshot()` ([Bookmarks §2](../operations/registered_folders.md)). It advances only on a change that actually changed the content, and does not advance on a call that changes nothing.
- `FolderBarController::sync(state)`: compares the bar's generation with the manager's generation, and if they differ, builds `FolderBarItem { label: display_label(), path }` from `snapshot()` and calls `set_folders`. The check is cheap, so overlapping calls do no harm.
- `FolderBarController::notify_changed()`: called by the side that made the change. It broadcasts `AppMessage::RegisteredFoldersChanged` to all windows, and each window calls `sync` (its own window receives it by posting too—the caller is often in the middle of holding `&mut WindowState`).

The routes that call `notify_changed`:

| Route | Place |
| --- | --- |
| Toggle by `Q` (`register-folder`) | `handle_toggle_registered_folder` in `file_operation_controller/folder_registration.rs` |
| Toggle by right-clicking an item | `handle_toggle_registered_folder_item` in the same file |
| Cloud connection dialog | `command_handler/network.rs` |
| Adding a SharePoint (3 places) | `directory_listing_controller.rs`, `tree_controller.rs` and `main_window/app_messages.rs` |
| Importing settings (re-reading the config) | `LayoutController::reload_from_config` (right after the bookmarks' `load_state`) |

In addition, the settings dialog rewrites the shared manager directly. `on_settings_changed`, which reaches all windows on OK, copies `show_folder_bar` and then calls `sync`. **Even on Cancel the in-memory change remains and no notification is sent**, so `WM_ACTIVATE` also posts `RegisteredFoldersChanged` to its own window to pick up what was missed (the `WM_ACTIVATE` right after a modal is closed arrives while the handler that opened that modal is holding `&mut WindowState`, so it is posted rather than synchronous).

At startup, `main_window_initializer` calls `sync` once right after creating the bar. On a locale switch, `LocaleController` calls `apply_accessible_name` again.

---

## 9. Tooltips

It uses `Tooltip` of `components/tooltip.rs` (a tool per rectangle), and shows the full path (`FolderBarItem::path`) with **one tool per button**. The tool of "»" is `folder-bar-overflow` ("More bookmarks"). The number of tools is reserved as the number of registrations + the part for "»" (at least `TOOLTIP_MIN_CAPACITY` = 16), and it is rebuilt when it runs short. Tools not in use are crushed with an empty rectangle and an empty string.

---

## 10. Accessibility

`accessible.rs` (MSAA, the common part of `accessibility/bar.rs` from #1222). For details, see [Accessibility](../../development/accessibility.md).

- The container is `TOOLBAR`, and the name is `acc-name-folder-bar` ("Bookmarks"). The items are `PUSHBUTTON` (the name is `display_label()`), with "»" at the end (`BUTTONMENU` + `HASPOPUP`). The default action is "Jump" / "Expand".
- The exposure order is "all the bookmarks → '»'". The child id derives from the index of the registration.
- **The buttons that did not fit and went to "»" are also lined up as `OFFSCREEN`, and can be executed.** Execution is sent by the registration's index (`do_default_action` → `activate`), so they can be opened even when not on screen (the same idea as the omitted ancestors of the breadcrumb). "»" is enabled only when there is an overflow.
- Changes of state are notified by WinEvent by `notify_changes` (after the processing of `wnd_proc`).

---

## 11. Win32 messages

| Message | Use |
| --- | --- |
| `WM_PAINT` / `WM_ERASEBKGND` | Own drawing (background erasure is suppressed) |
| `WM_MOUSEMOVE` / `WM_MOUSELEAVE` | hover tracking (`TrackMouseEvent`) |
| `WM_TIMER` (ID 1) | Frame stepping of the hover fade. Set only while in progress |
| `WM_LBUTTONDOWN` / `WM_LBUTTONUP` | Left click (move / popup of "»") |
| `WM_MBUTTONDOWN` / `WM_MBUTTONUP` | Middle click (new tab) |
| `WM_RBUTTONDOWN` / `WM_RBUTTONUP` | Right click (context menu) |
| `WM_GETDLGCODE` / `WM_KEYDOWN` | `←` `→` `Space` `Enter` |
| `WM_CONTEXTMENU` | Only when it comes from the keyboard (`lparam` is `(-1, -1)`), the context menu of the focused button. `Shift+F10` arrives as `WM_SYSKEYDOWN`, so it cannot be caught by `WM_KEYDOWN`, and `DefWindowProc` converts both `Shift+F10` and the Application key into this and sends it (received the same way as the drive bar). A mouse right click is handled by `WM_RBUTTONUP` and not passed to `DefWindowProc`, so it does not come here |
| `WM_SETFOCUS` / `WM_KILLFOCUS` | Show / erase the focus frame |
| `WM_GETOBJECT` | Exposure to assistive technology (MSAA). `accessible::on_get_object` answers only for `OBJID_CLIENT` |
| `NFFB_DRAG_OVER` (`WM_USER + 0x31`) | A query of the position of a file drag. `lparam` is client coordinates (`MAKELPARAM(x, y)`). The return value is "the index of the pointed-at registration + 1" (0 = not pointing anywhere). It also serves for showing hover (the same form as `NFTB_DRAG_OVER` of the tab bar) |
| `NFFB_DRAG_LEAVE` (`WM_USER + 0x32`) | The drag left the bar / ended (erases `drag_hover`) |

---

## 12. Dependencies

| Dependency | Use |
| --- | --- |
| `constants::layout` (`FOLDER_BAR_HEIGHT` / `header_band_height`) | The row height and the band height |
| `windows/main_window_layout.rs` | `layout_header` decides the placement and visibility |
| `window_state/folder_bar_controller.rs` | Synchronizing the list, checking the generation, handling the move / popup |
| `application/registered_folder_manager.rs` | The single source of the list (`generation` / `snapshot`) |
| `itemviews/external_drop_target.rs` | The receiving port of drops (`DropSurface::FolderBar`) |
| `glass_buffer::{GlassBuffer, TextTheme}` / `gdiplus::AaCanvas` | Drawing onto the Mica surface |
| `components/tooltip.rs` | The tooltip of the full path |
| `components/menu_builder.rs` / `window_state/popup_host.rs` | The context menu and the list of "»" (own popup. [popup_menu.md](popup_menu.md)) |
| `accessibility/bar.rs` | The common part of MSAA |
| `presentation/glyph_icon.rs` | The folder glyph |
| `keyboard/navigation.rs` | `TabStop::FolderBar` (the `Tab` cycle) |

---

## 13. Resource management

- `state` is registered as a raw pointer in `GWLP_USERDATA`, and `Drop` detaches it before `DestroyWindow` (so that `wnd_proc` does not touch a dangling pointer after destruction).
- `Drop` stops the hover timer, calls `RevokeDragDrop`, and then destroys. The `HICON` of the folder glyph is released with `DestroyIcon` (even on a re-bake for a theme or DPI change, the old icon is destroyed first).
- The tooltip is held by `FolderBar`. It is a separate top-level window that shares the parent, so it does not depend on the order of destruction.
