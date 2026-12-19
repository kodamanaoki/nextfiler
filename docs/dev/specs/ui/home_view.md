# Home Screen (HomeView, #681)

A card-style home page shown at `home://`. It corresponds to Explorer's "Home" / Files' "Home", lays out **drives** (with a capacity bar), **Pinned** and **recent files** as cards, and moves to that place with a single click.

Implementation: `presentation/components/home_view.rs` (+ `layout` / `renderer` / `event_handler` /
`state`), the assembly of the content in `application/home_model.rs`, and the collection and wiring in
`presentation/windows/window_state/home_controller.rs`.

## 1. `home://` is a pseudo root

`home://` is a section pseudo root like `drives://` / `pinned://`, and is listed in the **single descriptor table** of `application/navigator/scheme_registry.rs`.
As a result, the address bar, tab names, history, argv (`nextfiler home://`), the jump list check and
session saving work on the existing routes as they are.

It has **no direct children** (`build_home_children` is always empty). The content is not a directory enumeration but is drawn by the card view directly from `HomeModel`, and having the list hold the same thing too would create the question of "which one is right". No expand toggle appears on the tree either.

The "Home" node at the top of the tree pointed at the UsersFiles shell folder
(`::{59031a47-…}`) in #656, but #681 moved its destination to `home://`. The user
folders (Desktop / Downloads / Documents) can still be reached from the tree as the default pins of `pinned://`.
The icon still borrows that of UsersFiles as before
(`icon_helper::section_header_icon` is the single source).

### Initial display of a new tab (#1261)

If the setting "Tabs › New tabs open at" (`window.new_tab_location`) is set to "Home", a new tab opens at
`home://`. **The default is the current folder** (as before), and the initial path at startup is
outside this setting (the destination at startup is under "Where to open at startup" below).

The branch is placed in only 1 place, `tab_ops::open_new_tab_in_pane`. `Ctrl+Insert`, the + button of the tab bar
(#679) and "New Tab" of the menu all merge here, so nothing is missed even if entry points are added.
Conversely, **the routes that open by specifying a path** (the argv of IPC, "Open in New Tab") call `open_path_in_new_tab`
directly, so they are not affected by this setting.

### Where to open at startup (#1472)

Where to open at startup is decided by a separate setting, `window.startup_location`. The values are `"restore"` (restore the previous
session, **the default**) / `"folder"` (the fixed folder of `window.startup_folder`) /
`"home"` (`STARTUP_LOCATION_HOME`, the Home screen), and the reading is held in 1 place by `AppConfig::startup_location`.
An unset or unknown value restores, and if `startup_folder` is unset / empty with `"folder"`, the whole
mode falls back to restore.

## 2. A window separate from the list view

`ItemListView` is built on the premise that "rows / cells of the same shape line up uniformly", for selection, D&D, inline editing, UIA and
column headers. The Home is a set of **cards of different dimensions** with section headings in between, and
it has no selection, no dragging and no renaming. Adding a mode to the existing view would put a branch in all of its routes, so it is made independent as an **owner-draw child window**
in the same manner as the command bar (#677) / the breadcrumb (#676) / the DriveBar (#832).

There is **one home view per pane** (not per tab. Its content is decided not by the tab but by "the current environment"), and it
overlaps the **same rectangle** as the list view. Which one to show is switched by `HomeController::sync` with
visibility, and the position is always given to both (if the hidden side is left alone, it appears
with the old rectangle at the moment it is switched to visible).

## 3. The content is collected on a background thread

Enumerating drives, resolving the display names of pins, resolving the `.lnk` of Recent, resolving icons and the disk capacity
all touch the file system and the shell, and block for
seconds on a disconnected network drive or an unresponsive network share (`Path::exists()` up to 47 seconds on SMB #1198, `GetDiskFreeSpaceExW` 5.8 seconds on a
cold NAS #881). So the collection is done entirely on a background thread, and the result is returned to the UI thread by
`AppMessage::HomeContentLoaded`. The view only draws what it received, and
does not touch the file system by itself.

**The result arrives in 2 passes.**

1. Cards without capacity (drives / Pinned / recent + icons)
2. Cards with capacity

If it were not shown until the capacities were ready, in a configuration including a NAS the Home stayed at "Loading…" even after waiting 9 seconds by measurement. If the order of the cards is the same, the view keeps the scroll position and the focus on the 2nd pass
(without that, the screen the user started reading would be rewound on its own a few seconds later).

The collection is **one at a time** per pane (`HomeLoadState`). Transitions to Home, tab switches and re-shows
happen in succession, so without throttling, workers pile up in a slow environment.

### Following changes outside the Home

The content of the Home changes by events outside the Home, so the following 2 routes call
`HomeController::request_reload`. If they did not, the cards would stay stale until the user leaves and comes back.

| Event | What the existing route did | What was added |
| --- | --- | --- |
| Hot-plug of a drive (`WM_DEVICECHANGE` #661) | Updated only the "Drives" section of the tree and the DriveBar | The drive cards of the Home are also rebuilt from the same truth (`list_drives()`) |
| Adding / removing a pin | `refresh_pinned_listings` re-enumerated only the pane showing `pinned://` | The Pinned cards of the Home follow too |

**A request that arrived during collection is not discarded, and is re-read exactly once after completion** (`HomeLoadState::pending`).
If it were discarded, the update would be lost just for the one time it happened to be loading. However many requests come, 1 reload is
enough (each time the whole at that moment is collected again). The 2nd pass is **always sent even if not even one capacity could be obtained**
—because the UI thread judges "the collection is finished" by that reception and picks up the request.

"Not read yet" and "read and there is not a single card" are distinguished by `HomeContent::loaded`, and
the former shows "Loading…" and the latter "Nothing to show here" in the center.

## 4. Placement of the cards

The geometry is entirely pure functions in `home_view/layout.rs`, and does not touch Win32. Coordinates are returned in **content coordinates**
(the head is y=0, and the scroll amount is not subtracted), and the scroll is only subtracted at drawing time.

| Item | Value (logical px at 96 DPI) |
| --- | --- |
| Page margin | left and right 20 / top 16 / bottom 20 |
| Section heading | height 32, 16 between sections |
| Card gap | 10 |
| Card corner radius | 4 (Fluent's `ControlCornerRadius`) |
| Drive card | 210 × 84 (icon + name / capacity bar / free space) |
| Pinned card | 168 × 52 |
| Recent file card | 210 × 52 (name + location) |

The number per row is `(content width + gap) / (card width + gap)`, with a **minimum of 1**. The card width was decided by measurement with the lower limit that "2 fit in 1 pane"—in a single pane at 150% DPI in a window 1024px wide, subtracting the **vertical scroll bar (26px by measurement)** and the page margins from the view's
client width of 749px gives a content width of
442px logical.

The serial number of a card is a flat order across all sections, and the hit test, hover and focus
share this number.

## 5. Operations

| Operation | Action |
| --- | --- |
| Click a card | **Opens with a single click** (intentionally different from launching by double click in the list. A card of the Home is not a target of selection but a destination button) |
| ←→ | To the adjacent card by serial number |
| ↑↓ | To the card **closest directly above / below** (with serial number ±1, wrapping makes it jump diagonally) |
| Home / End | To the first / last card |
| Enter / Space | Open the focused card |
| PageUp / PageDown | Scroll by one screen |
| Wheel | Scroll by the Windows "lines to scroll" setting (`wheel::notch_distance`, #3417): a line is 20 px at 96 DPI (scaled), at most one page (the client height); 0 turns it off; Ctrl+wheel keeps the fixed 3 lines (60 px at 96 DPI) whatever the setting. A notch sent in small parts scrolls as far as a whole one (`wheel_pixels`, #3385) |

It activates only when the press and the release happen **on the same card** (the usual manner of a button: if pressed by mistake, it can be
canceled by sliding out of the card).

### Focus

The Home rides on the same focus tracking as the list (`layout_state.last_focused_pane` / `ui.last_focused_hwnd`). `FocusedPane` stays the same 2-way choice of "the tree, or the content of a pane", and **which window to
return to is decided by the current location** (`LayoutController::focus_content_view`).

The list and the Home overlap the same rectangle, and while at `home://` the list is hidden. If it always returned to the list, then after clicking the Home, closing a dialog, a layout change, closing a tab and the like would move the focus to the
**invisible list**, and the Home's arrows / Enter / Space would stop working. `HomeView::set_focus` does nothing when
hidden (because `SetFocus` goes through even to a hidden window).

**The initial focus when launched at the Home goes through the same route.**
`main_window_initializer` decides the content view of the left pane by `focus_content_view(state, 0)`.
If it named the list, when launched with `startup_location = "home"`, or in restoring a session that ended with the Home open last time, the hidden list would hold the focus, and the Home's arrows / Enter / Space would
stop working. `FocusedPane` stays `ListView` (the same as the handling of `HVN_GOT_FOCUS`).

**The route that opens a new tab is also the same form.** `open_path_in_new_tab` decides in 2 steps, `HomeController::sync` → `focus_content_view`, instead of making the generated list visible directly and
calling `SetFocus`.
If the focus were placed directly on the list, when opened at `home://` (the setting of #1261, or an argv of `home://`), the `sync` at the completion of the
asynchronous enumeration would merely hide the list, and the focus would remain on the hidden list.

**In the route that closes a tab, visibility is fixed by `HomeController::sync` before the focus is restored.**
If only the list were made visible and then restored, when the next tab is `home://` `set_focus` would be a no-op because it is "still hidden", and
the focus would return nowhere (the re-enumeration after closing a tab is `NavKind::Replace`, so it does not place the focus on completion either).

### Control IDs at pane promotion

When the last tab of the left pane is closed, the right pane is promoted from index 1 → 0, and the
control IDs of the TabControl and all the ListViews are reassigned to the primary ones. **The home view is also reassigned to `HOME_VIEW_1`**.
`home_view_notify_handler` looks up the pane number from the ID, so if it stayed `HOME_VIEW_2`, the card operations after the promotion
would be sent to a pane that does not exist.

`home_load` (the collection state held by pane number) is **discarded without being carried over, and re-read after the promotion**. A worker in progress
still holds the pane number from when it was submitted, so if the left pane is closed while the right pane is collecting, the completion notification arrives addressed to pane 1 even after the
promotion. If only the state were moved 1→0, that notification would be discarded as "a nonexistent pane 1", while both the occasion to consume the `pending` of the destination it moved to and the occasion to lower `in_flight` would be lost.
A notification that lost its destination has its loading state cleaned up together on the receiving side (re-creating it with `entry().or_default()` would leave
the garbage of the vanished pane).

### How it opens

The way of opening **uses the list's existing routes as they are**. A folder (drive / Pinned) goes through `open_pinned_listing_item`, the same as launching an item of the `pinned://`
list (the sign-in confirmation for a cloud service not signed in is also
common), and a file (Recent) through `FileExecuteController::open_file_item`, the same as Enter / double click.
If an own branch were written on the Home side, there would be one more place where the judgments of shortcut resolution and the external open of the cloud (#857 / #1055)
are made.

## 6. Colors

`HomeColors` (`theme.rs`) derives them from the color tokens (#671). The face of a card is
`CardBackgroundFillColorDefault` and on hover `…Secondary`, values **composited not onto the page's ground but onto the
window's ground** (a card is a face placed on the page's ground).

The capacity bar overlays the used area on a groove (`SubtleFillColorTertiary`), and **turns to the warning color when the free space falls below 10%**
(`SystemFillColorCritical`). A drive whose value could not be obtained shows **neither the bar nor the number**
(drawing it as 0 would look like "zero free space").

Hover in and out are connected with a short fade (#682. 167ms in / 83ms out, interpolating `card_bg` → `card_hover_bg`). When the order of the cards is rebuilt, the serial number points at a different card, so the fade is discarded together. For details, see [Theme 5.5](theme.md).

In high contrast (#905), shades of the surface are not used. A card is shown by the same color as the ground + a border, and hover and
focus are distinguished only by the color of the border. The corner radius is dropped too.

The dimming of the inactive pane (#1429) is received by `set_inactive_dim(alpha)` as in the list, and a veil of the page's ground (`page_bg`) is laid over the finished
back buffer before `BitBlt`. **Putting it in the list only
breaks the rule by content**—if only the pane showing the Home stayed bright, the cue "the inactive side gets
dark" could no longer be relied on. Unlike the list there are no column headers, so the target is
the whole client area. It has no effect in high contrast ([Theme 2.5.1](theme.md)).

## 7. Where "Recent files" come from

It reads the `.lnk` files that the OS lines up in the shell's Recent folder (`FOLDERID_Recent`), the same as Explorer's "Recent items"
(`infrastructure/recent_files.rs`). NextFiler's own history
(`HistoryManager`) records **visited folders** and does not include files, so keeping a file "Recent" of its own
would be something different in which files opened in other apps do not appear.

- The order is newest first by the `.lnk`'s **own modification time** (= the time it was last opened). Sorting
  by the modification time of the referenced file does not give "the order last opened".
- Those whose target is a folder, those whose entity is gone (they keep remaining in Recent), and those that cannot be resolved are
  dropped.
- The upper limit is 8. Sorting is done **on all of them first**, and then truncated (sorting after truncating
  would give "the first N in directory enumeration order").

## Related

- [layout.md](layout.md) — the top-level structure of the tree
- [treeview.md](treeview.md) — section headings and fixed placement
- [drive_bar.md](drive_bar.md) — the single source of capacity retrieval (`disk_free_total` / `format_disk_free_total`)
- [../../architecture.md](../../architecture.md) — the section pseudo FS and the scheme registry
