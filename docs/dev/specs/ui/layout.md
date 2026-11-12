# UI Specification

The specification of the window configuration, layout and design of NextFiler.

---

## 1. Window configuration

| Element | Default | Switching | Persistence |
| --- | --- | --- | --- |
| Pane | 1 pane | `1` / `2` (split into left and right) / View > Layout menu "Single Pane" "Dual Pane" / palette `single-pane` `dual-pane` | `window.is_dual_pane` (default `false`), settings dialog "View › Layout" |
| Tab | 1 per pane | `Ctrl+Insert` / `Ctrl+F4` / `Ctrl+PageUp` / `Ctrl+PageDown` | `window.left_tabs` / `window.right_tabs` (local paths only) |
| Tree view | **Shown** | `3` / View > Layout menu "Folder Tree" | `window.show_tree_view` (default `true`), `window.tree_splitter_pos`, settings dialog "View › Layout" |
| Preview pane ([Details \| Preview] tabs) | Hidden | `F3` (preview tab) / View > Preview and Details menu "Preview Pane" "Details Pane" / palette `toggle-info-pane` (details tab) | `window.preview_visible` (default `false`), `window.preview_width`, `window.side_pane_tab` (default `"preview"`) |
| Toolbar (command bar) | **Shown** | View > Layout menu "Toolbar" / palette `toggle-toolbar` | `window.show_toolbar` (default `true`), settings dialog "View › Layout" |
| Folder bar (permanent bookmark bar) | Hidden | View > Layout menu "Folder Bar" / palette `toggle-folder-bar` | `window.show_folder_bar` (default `false`), settings dialog "View › Layout" ([Folder bar](folder_bar.md)) |
| Status bar | **Shown** | View > Layout menu "Status Bar" / palette `toggle-status-bar` | `window.show_status_bar` (default `true`), settings dialog "View › Layout" |

- The pane split, the display of the tree, and the display of the toolbar / status bar can also be switched from the "View › Layout"
  category of the settings dialog (`settings_dialog/category/panel_layout.rs`).
- No default keys are assigned to the toolbar / status bar (#1505). By writing
  `toggle-toolbar` / `toggle-status-bar` in `[keybindings]` they can be assigned to any key. The folder bar (#1431) also has
  no default key, and can be assigned in the same way with `toggle-folder-bar`.
- The pane split can be switched **also from the View > Layout menu and the command palette** (#1496). In the View > Layout menu,
  "Single Pane / Dual Pane" are lined up as exclusive radios, and only the current state is checked.
  Until then, `IDM_VIEW_SINGLE_PANE` / `IDM_VIEW_DUAL_PANE` had no `menu_key` and
  `in_palette` was also false, so although the commands themselves were in `command_registry`, they appeared nowhere in the menu bar,
  the command bar or the command palette, and the only routes of execution were the `1` / `2` keys and the checkbox of
  the settings dialog.
- The operation to **open the selected folder in the other pane** (`open-in-other-pane`, #1496) creates the 2nd pane first and then opens it
  if there is only 1 pane. A pane count has a maximum of 2, so "open in a new pane" and
  "open in the opposite pane" are the same operation ([command specification](../operations/commands.md#open-in-the-other-pane)).
- With a single pane, **dragging a tab to the right 1/4 edge of the list and releasing** makes 2 panes, and that tab
  moves to the right pane (#1497. [Tab bar specification 8.4.2](tab_control.md#842-drag-to-the-right-edge-of-the-list-to-make-2-panes-1497)). The new pane always
  appears on the right, so only the right edge accepts it. It cannot be split vertically (panes are up to 2, left and right).
- Tabs are held **per pane**. With 2 panes, the left and right each have an independent row of tabs.
- At startup, the config values are poured into the `LayoutState` of `WindowState`
  (`window_state/initialization.rs`). On the first launch without a config file, `WindowConfig::default()`
  is used, so it comes up with **the tree view shown, the preview hidden and 1 pane**.

### Restoring the window position and returning from off-screen (#1419)

The window's position and size are saved at exit to `window.x` / `window.y` / `window.width` / `window.height`
and restored at the next startup. Right after restoring, it **verifies whether that rectangle is at a position that can be grabbed in the actual monitor configuration**
(`main_window/placement.rs`). This is to prevent the accident that, at a startup after an external display was removed, the
window appears in a place where it cannot be seen.

Saving uses the `rcNormalPosition` of `GetWindowPlacement`, and restoring uses `SetWindowPlacement`.
This value is in **workspace coordinates** (based on the origin of the primary monitor's work area), and in an environment with the taskbar placed at the top / left edge
it disagrees with screen coordinates, so it must not be passed directly to `CreateWindowExW` or `SetWindowPos`
(passing it makes the window drift by the origin amount at every startup).
**If it is handed over only between the same pair of APIs, no coordinate system conversion is needed.**

| Judgment | Content |
| --- | --- |
| Target | The **band at the top edge** of the window (height 32 real pixels = one title bar) |
| Condition | The band overlaps the work area of some monitor horizontally by **96 real pixels or more** |
| When not satisfied | Moves to the **center of the primary monitor's work area** keeping the size (clamped if larger than the work area) |

- A mere intersection of rectangles is not enough. A window with only 1 px of its bottom edge on screen and a window whose title bar went out beyond the top edge
  both intersect, but cannot be grabbed and moved.
- The reason for fixing the destination of the pull-back to the **primary monitor** rather than "the nearest monitor" is that if the
  destination changed with every configuration change, the user could not decide where to look.
- The verification goes through 3 entry points. **At startup** (right after restoring with `SetWindowPlacement`),
  **`WM_DISPLAYCHANGE`** (attaching / detaching a monitor or changing the resolution while running. While maximized / minimized it is left to the OS and
  nothing is done), and the **`center-window` command** (a manual means of recovery. Invoked from the palette and `[keybindings]`.
  It has no default key. While maximized / minimized it restores first and then places it at the center).
- **The judgment is made on the screen coordinates returned by `GetWindowRect`, and the `x` / `y` of the settings file are not looked at
  directly.** The saved values are workspace coordinates, so comparing them as they are with the work area (`MONITORINFO.rcWork`,
  screen coordinates) would, in an environment with a top taskbar, misjudge "a window that was placed at the top edge of the work area and closed"
  as off-screen every time.
- Even when the verification fixes the position, **the settings file is not rewritten**. Only the position of that startup is fixed, and the next save
  stores the new position.
- All coordinates are real pixels of the virtual screen (the manifest is PerMonitorV2). Pulling back to a monitor of a different DPI
  keeps the physical size, and only the apparent relative size changes. If a `WM_DPICHANGED` comes in the middle of the move, Windows swaps the size,
  so the center is taken again once with the size after the move.

> Detailed specifications: [Settings and configuration](../operations/configuration.md) / [Tab control](tab_control.md)

---

## 2. Element placement

### 2.1 Overall

Vertically it is 5 rows, "title bar → menu bar → header band → body → status bar", and
what splits left and right is **only the body row**. The placement is fixed by `MainWindowLayout::layout`
(`windows/main_window_layout.rs`) in the order `layout_header` → `layout_status_bar` → `layout_content`.

```
+--------------------------------------------------------------+
| Title bar                                                    |
+--------------------------------------------------------------+
| Menu bar                                                     |
+--------------------------------------------------------------+
| Header band (Mica)                                           |
|   Address bar row : breadcrumb <-> COMBOBOX (overlaid on the same rectangle) |
|   Command bar row : [Drive] Back Forward Up | Copy ... ...   |
|   Folder bar row : [Bookmark] [Bookmark] ... »               |
+---------------+------------------------------+---------------+
|               | Tabs                         |               |
| Tree view     +------------------------------+ Preview       |
|               | List view                    | pane          |
|               | (2 panels with 2 panes)      |               |
+---------------+------------------------------+---------------+
| Status bar (text | cloud status icon)                        |
+--------------------------------------------------------------+
```

| Row | Element | Height (96dpi basis) |
| --- | --- | --- |
| 1 | Title bar (OS standard. The frame is extended by the band's height for Mica) | — |
| 2 | Menu bar | — |
| 3 | Header band (address bar row + command bar row + folder bar row) | `header_band_height()` = 68 (default. 98 if the folder bar is also shown, 30 if both bars are hidden) |
| 4 | Body (tree view \| panes \| preview pane) | The rest |
| 5 | Status bar | `STATUS_BAR_HEIGHT` = 32 |

The dimension constants are gathered in the `layout` module of `presentation/constants.rs`.

The title bar and the menu bar are the non-client area / managed by the OS, so `MainWindowLayout` does not place them
(that module decides the coordinates of rows 3 to 5).

### 2.2 Menu bar

It has 8 items: `File` / `Directory` / `Network` / `Edit` / `View` / `Tools` / `Settings` / `Help`.
The structure has the `MENUBAR` table of `components/menu.rs` as its single source; the wording of headings is resolved by i18n from
the section's `title_key` (`menu-*`), and the wording of each menu item from the `menu_key` of
`command_registry`.

**Submenus (#3016).** A `MENUBAR` section lists `MenuNode::Item` / `Separator` / `Submenu`, so a menu can group related
commands one level down. Submenus are **one level only** (a submenu does not contain another submenu), each is non-empty,
and **every menu and submenu fits a 1366x768 screen at 150%**: 622 px between the menu bar (bottom at 74 px) and the
taskbar (72 px). The height is modeled from the real menu at 144 DPI — 35 px per item, 11 px per separator and a 6 px
frame, solved from three measured menus (`popup_height_model_matches_the_measured_menus`) — because a row count alone
misjudges it (Edit and View both had 20 rows, and only Edit, with more items, ran off). `menubar_submenus_are_one_level_and_non_empty`
and `menubar_menus_fit_a_small_screen` pin these.

To get there, two kinds of commands also left the Edit menu, which had mixed the undo history, operations on the files,
the clipboard, the selection and the Recycle Bin: **Copy / Move / Delete / Delete Permanently / Rename / Batch Rename went
to the File menu** (operations on the selected files; File held only 5 items, and Batch Rename's access key became `A`
there, as Create Multiple Files keeps `B`), and **Synchronize Folders went to Tools**, next to Compare with Diff Tool.
Edit now holds the undo history, the clipboard (with Copy Path) and the Select and Mark / Recycle Bin submenus. The
submenus are:

| Menu | Submenus |
| --- | --- |
| Edit | Copy Path (the same `COPY_PATH_SUBMENU` sequence as the list's context menu, so the 5 spelling variants and Copy Folder Structure (Relative) are reachable here too) / Select and Mark (Select All and the mark commands) / Recycle Bin (Restore / Restore All / Empty Recycle Bin) |
| View | Layout (pane split, tree and tree lock, toolbar / folder bar / status bar) / Preview and Details / Icon Size / Filter / Archive |
| Tools | Folder Analysis / Verification / Modify Files / Drives |

File / Directory / Network / Settings / Help have no submenu. Check and enabled state needs **no extra wiring** for items inside a
submenu: `WM_INITMENUPOPUP` also arrives for a submenu when it opens, and the `MF_BYCOMMAND` lookups used by `apply_menu_enable` /
`apply_menu_check` search nested submenus (`menu_state_reaches_items_inside_submenus` pins this).

The pseudo-popups stay **popups that open when chosen** rather than submenus: Sort By and Group By (shared with the keyboard commands
`sort-menu` / `group-menu`, which open the same popup), the encoding pickers, the presets and User Commands (their contents are built at run time).
Multi-column menus (`MF_MENUBARBREAK`) were **rejected**: the column break is a fixed position that does not follow the DPI, arrow-key
navigation across columns is awkward, and it does not reduce what the user has to scan, only where it is placed.

The state of the items is re-applied **every time the menu is opened** by `WM_INITMENUPOPUP` (`main_window/lifecycle.rs`).
From the single `CommandContext` built by `StatusUiController::menu_command_context`, the enabled / disabled state is reflected by
`command_registry::apply_menu_enable` (#876), and the check marks of toggle items by `apply_menu_check`
(#1266). The ones that get a check are the commands that have `Command::checked`, and all of them are in the View
menu or its submenus (`checkable_commands_are_listed_in_the_menubar` pins their listing, and
`only_view_toggles_have_check_predicates` pins the set of targets). The breakdown is as follows (as of 2026-10 the number of commands with `checked` is 58. `checked: Some` in `command_registry.rs` is the authority):

| Kind | Items | Owner of the state |
| --- | --- | --- |
| Independent toggles | `IDM_VIEW_TREE` / `IDM_VIEW_TOOLBAR` / `IDM_VIEW_FOLDER_BAR` (#1431) / `IDM_VIEW_STATUS_BAR` / `IDM_VIEW_GRID` / `IDM_VIEW_SHOW_HIDDEN` / `IDM_VIEW_FLATTEN_SUBFOLDERS` / `IDM_VIEW_PREVIEW` / `IDM_VIEW_INFO_PANE` / `IDM_VIEW_AUTO_UPDATE` / `IDM_VIEW_NAV_SYNC` (#1432) / `IDM_VIEW_SUSPEND_GLOBAL_HIDE` / `IDM_FILTER_HOLD` (#1347) / `IDM_FILTER_HOLD_SCOPE` (#2229) | The whole window (tree / the 3 kinds of bar / preview / auto update / path sync / always-hidden patterns), the active pane (display mode / flattened display = the form of the current path), the current folder (hidden files), the active tab (holding the filter), a setting value (`[filter] held_scopes_operations` = also apply the held filter to operations) |
| Radios of the pane split (#1496) | `IDM_VIEW_SINGLE_PANE` / `IDM_VIEW_DUAL_PANE` | The whole window (the number of panes of `PaneManager`) |
| Radios of the icon size steps (#883) | `IDM_VIEW_ICON_SIZE_MEDIUM` / `_LARGE` / `_EXTRA_LARGE` | The view of the active pane |
| Radios of the group display (#880 / #1500 / #2570) | `IDM_VIEW_GROUP_NONE` / `_NAME` / `_TYPE` / `_MODIFIED` / `_CREATED` / `_SIZE`, and the 6 kinds of metadata (`_DATE_TAKEN` / `_DIMENSIONS` / `_TITLE` / `_ARTIST` / `_ALBUM` / `_PAGES`) | The view of the active pane |
| Radios of the sort (#1480 / #1462 / #2571) | Criteria `IDM_VIEW_SORT_NAME` / `_SIZE` / `_MODIFIED` / `_CREATED` / `_TYPE` and the 6 kinds of metadata, ascending / descending `IDM_VIEW_SORT_ASCENDING` / `_DESCENDING`, secondary keys `IDM_VIEW_SORT_THEN_*` (the same 11 kinds as the criteria) | The view of the active pane (`SortSpec`) |

Each set of radios (the pane split, the icon size, the group display, the sort criterion, ascending / descending, and the secondary key) is derived from **one value** (`dual_pane` / `icon_size` / `group_role` / `sort`).
Making it a bool per item would let the type allow a state in which 2 are checked at the same time.

The owner differs per item, so the state is re-derived just before opening, not at command execution
(updating at execution would leave stale paint on switching of panes, tabs and folders).
`EnableMenuItem` / `CheckMenuItem` to an id not in the popup is a no-op, so only the items of the opened submenu
are actually updated.

### 2.3 Header band (address bar row + command bar row + folder bar row)

Up to 3 rows are treated together as a single "band", and Windows 11's Mica shows through (#822). The total height is
`layout::header_band_height(dpi, show_toolbar, show_folder_bar)` (= top margin 2 + address bar row 26 +
[row gap 2 + command bar row 36] + [row gap 2 + folder bar row 28] + bottom margin 2. The parts in [ ] are added only when shown.
At 96dpi, 98 with both shown, 68 with only the command bar, 60 with only the folder bar, and 30 with neither), and it shares the same formula with the amount of frame
extension by `DwmExtendFrameIntoClientArea`. While Mica is enabled, the parent window's `WM_PAINT` **paints the band's area
back to alpha 0** to leave the glass (`BackdropPlan`).

Skipping without painting is not enough (#2034). The "gaps" of the band not covered by child windows—the top and bottom margins,
the row gaps and the left and right margins, all 2 (at 96dpi)—are such that **once an opaque pixel is written there, nobody puts it back**.
When the DPI is lowered, the children shrink, and the pixels of alpha 255 that the children wrote at the previous DPI are left in the gaps,
leaving fragments of text. The reason even a full-surface `InvalidateRect` did not erase them was that the `WM_PAINT` of the invalidated area
passed straight through that rectangle. GDI's `FillRect` does not write alpha, so what can return it to transparent is only a `BitBlt` between
32bpp surfaces = the transfer of a zero-initialized `GlassBuffer` (see [Theme](theme.md)).

When the command bar is hidden (#1505), **the 2 terms, the row height and the row gap, drop together** and it becomes 30 (at 96dpi).
The folder bar row (#1431) has the same construction, and when shown, the 2 terms, the row gap and the row height (`FOLDER_BAR_HEIGHT` = 28),
are added together. This formula is read in 4 places (the band height of the layout, the band clear of the parent `WM_PAINT`, the Mica extension amount, and
the re-application of `apply_header_backdrop`), and **all of them go through `WindowState::header_band_height()`**.
If even one place forgets to pass `show_toolbar` / `show_folder_bar`, either a glass band remains for the amount of the vanished command bar row,
or conversely the band is painted opaque. The side that changes the visibility state always goes through `LayoutController::apply_bar_visibility`
(the merge point that gathers the Mica extension amount, the toast's bottom margin and the re-layout).

| Row | Content |
| --- | --- |
| Address bar row | The default is the **breadcrumb** (`BreadcrumbBar`, #676). In each of the edit / filter / tree filtering (#1447) / command / search / mark / tab list modes, a `COMBOBOX` (`AddressBar`) overlaid on the same rectangle becomes visible (#644). The COMBOBOX side has a drop-down of path history + bookmarks |
| Command bar row | The band itself is a single owner-draw window (`NextFilerCommandBar`, #677). At the left end the `DriveBar` (#832), to its right the main buttons (Back / Forward / Up \| Copy / Move / Rename / Delete), and at the end the "…" overflow menu |
| Folder bar row (#1431) | The 3rd row, present only while shown. Lines up the bookmarks, one button each, in an owner-draw window (`NextFilerFolderBar`, a direct child of the main window), and sends the tail that does not fit to "»". Placed below the command bar row (directly below the address bar row if the command bar is hidden) |

- There is no control corresponding to a "Go button". Confirming a path is done with the address bar's `Enter`.
- Which one is made visible is decided solely by `OmnibarMode::uses_edit_control()`. During the edit-type modes,
  the band's Mica is effectively turned off and made opaque (because the system COMBOBOX fades on a glass surface, #833).

> Detailed specifications: [Address bar](address_bar.md) / [Toolbar (command bar)](toolbar.md) /
> [DriveBar](drive_bar.md) / [Folder bar](folder_bar.md) / [Theme](theme.md)

### 2.4 Body (tree view | panes | preview pane)

`layout_content` allocates by subtracting widths in order from the right.

1. **Preview pane** (right end): takes width only when shown. The default width is 320 logical px, the lower limit 220 logical px,
   and the upper limit 70% of the client width. It is re-clamped against the window width every time, so even if the saved width is too wide
   the tree / list does not vanish (#796).
2. **Tree view** (left end): `tree_splitter_pos` of the remaining width (the working width) (`window.tree_splitter_pos`,
   0.25 if unset. Clamped to 0.1 to 0.5). It is saved to the config (#1420).
3. **Panes**: the remaining area. With 2 panes, it is split left and right by `pane_splitter_pos` (`window.splitter_pos`, 0.5 if unset.
   Clamped to 0.1 to 0.9). This is also saved to the config.

For every one of the split ratios, **the clamp at dragging and the restoration from the config share the same range**
(`TREE_SPLITTER_MIN/MAX` / `PANE_SPLITTER_MIN/MAX` of `constants::layout`). Even if one edits config.toml by hand and
writes an out-of-range value or a non-number, it is rounded at startup (a non-finite value returns to the default), so the tree or the
list cannot vanish and leave the splitter ungrabbable.

Inside each pane, from the top, there is the **tab row** (`TAB_CONTROL_HEIGHT` = 32), and below it the **list view**.
The tab row is always shown even with 1 tab.

The **home view** (#681, [home_view.md](home_view.md)) is overlaid on the rectangle of the list view.
There is only one per pane, and it is made visible in place of the list view only while `home://` is shown
(the position is always given to both).

The boundaries between the tree / panes / preview have no independent splitter windows; the parent window's
mouse messages hit-test within `SPLITTER_HIT_TEST_TOLERANCE` (5 logical px) of a boundary and
drag. For that reason, **at every boundary the parent window's client pixels must be exposed by `SIDE_MARGIN`
(2 logical px)**. If the left and right child windows touch with no gap, neither
`WM_MOUSEMOVE` nor `WM_LBUTTONDOWN` reaches the parent, and even though the judgment code exists it is **unreachable
from a real mouse** (the preview boundary was this: the width was persisted but could not be changed by dragging
#1747). The x of a boundary and the width of each area are decided in one place by `ContentSplit` (`main_window_layout.rs`),
and both the layout and the hit test draw from it.

- The **tree view** and the **list view** are both the same unified owner-draw view `ItemListView`
  (#480), and are merely the difference of `ViewMode::Tree` and `ViewMode::List`. The native
  `SysTreeView32` / `SysListView32` are not used.
- The list view can switch between `ViewMode::List` (details, the default) and `ViewMode::Grid` (thumbnails, #535).
  The switching is by "Grid View" of the View menu and the "…" overflow of the command bar, and the mode is saved to the config per folder
  (`folder_view_properties.view_mode` = `"details"` / `"grid"`). `Tree` is outside
  the target of the folder settings.
- The icon size of the grid has 3 steps: Medium (frame 96px) / Large (144px) / Extra Large (192px) (#883). The switching is by
  "Medium / Large / Extra Large Icons" of the View > Icon Size menu and **Ctrl+mouse wheel** (details → medium → large → extra large,
  one step at a time, clamped at both ends), and the step is also saved per folder
  (`folder_view_properties.icon_size` = `"medium"` / `"large"` / `"extra-large"`).
  For the details of the steps, see [listview.md](listview.md).
- A lone letter key does not start an incremental search. It starts with `Shift+letter` (the modifier key can be changed
  with `[incremental_search]`. [Incremental search](../operations/incremental_search.md)).
- The preview pane is a child window on the right edge that embeds `PreviewHost`, and is opened and closed with `F3`
  ([preview_pane.md §2](preview_pane.md#2-showing-and-hiding)). The preview's display destination is only this pane
  (formerly the Quick Look popup (#40) laid the same host in a separate top-level window, but #1531 unified it into this).
- At the top edge of the pane there is a [Details | Preview] tab band (#1507). It is not a separate window but a display mode
  of `PreviewHost`, so the width, the divider, the theme, the DPI, the `Tab` cycle and the focus return when hiding are common to both tabs.
  The open / close rule and the tab switching are in [preview_pane.md §2](preview_pane.md#2-showing-and-hiding), and
  what the Details tab shows in [info_pane.md](info_pane.md).
- The side pane can be moved to a floating separate window (#1443, `toggle-preview-window`. No default key). While it is
  floating the dock takes no width ([preview_pane.md §10](preview_pane.md#10-floating-window-1443)).
- The content follows the active pane's selection, and redraws only when what is shown changes, so a re-enumeration of the same
  folder (F5, file watching) does not rebuild the preview ([preview_pane.md §3](preview_pane.md#3-choosing-what-to-show)).

> Detailed specifications: [ListView](listview.md) / [TreeView](treeview.md) / [Preview Pane](preview_pane.md)

### 2.5 Status bar

It is a 2-part structure of `STATUSCLASSNAMEW`. Text goes in the left part, and the connection-status icons of cloud services
are owner-drawn in the right part.

The always-shown content of the left part is the sequence "number of items (`N / M` during the instant filter) | number of selected items and selected size | free disk
space", and while background jobs are processing their count, and during an incremental search the query,
temporarily replaces the whole part.

> Detailed specification: [Status bar](status_bar.md)

---

## 3. Tree view

- The top level consists of "Home" (`home://`, [home_view.md](home_view.md)) + section headings
  (`pinned://` / `tag://` [#1318] / `drives://` / `cloud://` / `sync://` [#1508] / `wsl://`) + stand-alone
  shell nodes (Network / Recycle Bin) (#655 to #659 / #681). `cloud://` / `sync://` /
  `wsl://` do not appear, heading and all, when they have 0 children (`pinned://` appears even with 0 pins. `tag://` also appears
  with 0 tags, and is left out, section and all, only when `[tags] enabled = false`). The content of each section is
  left to [treeview.md](treeview.md).
- It is shown by default (the default of `window.show_tree_view` is `true`). It can be toggled with `3` and the View > Layout menu,
  and can also be switched from "View › Layout" of the settings dialog.
- The top-level sections hidden from the folder tree are saved to `window.hidden_tree_sections`
  (#2999; set in "View › Layout").
- The collapsed state of the section headings is saved to `window.collapsed_tree_sections`
  (**the collapsed side** is saved, so a section not in the list becomes expanded at the next startup).
- The folder nodes that were open are written out at exit to `window.expanded_tree_nodes` and reopened at the next startup
  (#1456. [treeview.md](treeview.md#persisting-the-expansion-state-1456)).
- `/` while the tree has the focus enters an input that filters the tree's nodes (#1447.
  [treeview.md](treeview.md#tree-filtering-1447); for the mode see `TreeFilter` in [address_bar.md](address_bar.md)).

> Detailed specification: [TreeView](treeview.md)

---

## 4. Path input dialog

A dialog opened with `L` (direct path input) (`dialogs/file_operation_dialog.rs`, window class
`NextFilerFileOperationDialog`). It is in substance a common dialog for operations that involve a one-line text input, and the title and
the presence and kind of the optional rows are swapped per use. While it is used via `DialogService::show_input_dialog` for
the name input of duplicate and extract, new folder creation (`show_create_dir_dialog`), the extraction destination
(`show_extract_dialog`), and the destination input of copy / move (with 1 pane, and with 2 panes when the setting
`[confirmations] ask_transfer_destination` is enabled. #1403. `show_transfer_dest_dialog`.
#2017) are each opened from a separate entry point—this is so as to put the "Move the selected items into it" checkbox and `Shift+Enter` (#1412) on new folder creation, and
the "Conflict" combo (#2017) on the destination input, **only for that use**; adding them to the common input dialog would leave room for the `Enter` of a rename or an extraction destination to
turn into something else with a modifier key. The entry point of new folder creation also has "Open the new folder after creating it" (#1483) lined up.
Whereas the move row appears only when there is a selection, **this one is always
there as 1 row** (even with the default `K`, it adds 1 row below the input field). Only when opened from copy / move as another name (`copy-as` /
`move-as`, #1473), a "Name" row (`EDIT`. The initial value is the source's item name, and the focus at the time of opening is on this row) is added above the conflict combo of the destination input.

The elements from the top are:

1. The title bar (`WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_BORDER`. The title is swapped per use)
2. The path input text box (`EDIT` + `ES_AUTOHSCROLL`. Up on the cursor keys refers to the history,
   down on the cursor keys calls up the bookmarks). The input fields of the move-destination / destination dialogs (move destination, the destination of copy / move,
   extraction destination, the destination of link creation. Opt-in with `FileOperationDialog::with_path_completion`) show
   subfolder candidates matched to the tail segment being typed, directly below the input field (above it if it does not fit), in a candidate
   window of `WS_EX_NOACTIVATE` (a `LISTBOX` that does not take the focus, up to 10 rows) (#2317, details:
   [`specs/ui/address_bar.md`](address_bar.md) §11.7). While candidates are open, the work of the keys changes:
   ↑↓ = choose a candidate, `Tab` = confirm and go to the next level, `Esc` = close only the candidates, and `Enter` = confirm with the string as shown
3. **Optional rows (depending on the use. 0 or more)**—lined up from the top as "label + control"
   (only a checkbox row has no label; the button itself draws the text and uses the whole row width)
4. The OK / Cancel buttons (right-aligned). Only the single rename has an "Assist" button added at the left end of the band (#2676, the table below)

It has neither a command bar nor a status bar. The input field is not a `COMBOBOX` but a single `EDIT`, and
the choice of history and bookmarks is done by a mode transition with the up / down keys (`DialogMode`).

The optional rows of item 3 vary in number and kind per use, and **the button band and the dialog height go down
by exactly the number of rows**. For a use with 0 rows (rename, new creation, extraction destination, etc.) the layout is the same as before #866.
The Tab cycle follows the creation order (Z order), so it goes round in the order of name field → each row → OK → Cancel
(confirming and canceling can also be done with Enter / Esc).

`WS_TABSTOP`, which decides whether it enters the cycle, is **attached automatically by `ControlBuilder` from the class name**
(`BUTTON` / `EDIT` / `COMBOBOX` / `LISTBOX` / `SysListView32` / `SysTreeView32` /
`msctls_updown32`). It must not be written in `.style()`—the accidents of #1665 and #1682 were because a way of writing in which the style was assembled into a
variable and then passed got mixed in, so "whether it is attached" could not be told apart mechanically, and a forgotten write
passed silently. Only when removing from the cycle is `.no_tab_stop(reason)` stated explicitly (a read-only
`LBS_NOSEL` list and a spinner that follows its buddy. The 2nd and later of a radio group are covered by `.group_member(GroupMember::Radio)` below, so it is not written there). This rule
is checked by `tests/dialog_tabstop_test.rs` without naming places.

**A container that holds controls is declared with `.hosts_controls()`** (`WS_EX_CONTROLPARENT`).
`IsDialogMessageW` cycles with `GetNextDlgTabItem` in a non-dialog window, but it does not descend into **the children of** a child that
lacks this extended style. If the declaration is forgotten, the controls placed in it do not enter the cycle even if they
have `WS_TABSTOP`—in the settings dialog of #1681, the checkboxes and radios in the panel all kept
`WS_TABSTOP`, yet Tab only went back and forth between OK ↔ Cancel. Since this is **a problem of the reach route, not of a forgotten attachment**,
it cannot be noticed by looking at the styles of the controls one by one. In the same table as `WS_TABSTOP`, `tests/dialog_tabstop_test.rs` pins
"not written outside the builder".

The arrow-key cycle (`GetNextDlgGroupItem`) has different rules from Tab, and **does not look at `WS_TABSTOP`**.
The labels and description texts of STATIC are also members of a group. `WS_GROUP`, which decides the boundary of a group, is also
**attached by default by `ControlBuilder`**—1 control becomes 1 group, and the arrow keys do not
move the focus. Only when continuing the previous group is `.group_member(reason)` written.

- `GroupMember::Radio`—the 2nd and later of a radio group. In line with the Win32 convention that only the head of a group stops at Tab and the arrow keys
  move within it, **`WS_TABSTOP` is also dropped at the same time** (this single declaration is enough).
- `GroupMember::Button`—**the 2nd and later buttons in a horizontal row** (the Cancel next to OK, the
  "New / Edit / Disconnect / Delete / Close" of the connection list, the "Add / Delete / ↑ / ↓" of the bookmarks, etc.). The arrow keys can
  move to the neighboring button, but Tab stops at each one. The common helper
  (`DialogHelper::create_ok_cancel_buttons`) declares it by itself, so the caller does not write it.
  Whether a band was built can be judged mechanically by the count argument of `calc_right_aligned_buttons`, and a missing declaration is
  stopped by `a_row_of_buttons_declares_which_ones_continue_the_group` in `tests/dialog_tabstop_test.rs` (only bands that
  do not use this function and calculate x on their own—those with uneven widths like `about_dialog`—
  are out of reach of the check).

The default is set to "close" because the omissions of #1697 were all **forgotten closes**. Without `WS_GROUP`,
a group stretched beyond the container, and from the end of a settings panel the down arrow went out to OK / Cancel / the category tree
(since #1681, which attached `WS_EX_CONTROLPARENT`, the children of a panel are treated as a sequence continuous with the dialog's children).
If the closing position were decided by hand one at a time, every time a panel is added a judgment of
"which label closes it" would be required, and it would break at the next single place.

**The role of closing also exists outside the panel**—if the end of a panel is a radio group, there is no following control to close it
in the panel, so the button band's `WS_GROUP` becomes the terminator of the group (confirmed by measurement. Conversely,
**even if `WS_GROUP` is attached only to OK, nothing is closed unless the panel side has the head of a group**).
`the_arrow_key_cycle_never_leaves_a_panel` in `settings_dialog/category.rs` builds all the panels of `CATEGORIES`
with real `HWND`s and measures that "the destination of the arrow keys does not go out of the container"
(it does not name places, so a panel added later is covered as it is).

| Use | Entry point | Rows |
| --- | --- | --- |
| Compress (`P`) | `show_compress_dialog` | "Format" + `COMBOBOX` (`CBS_DROPDOWNLIST`. #866) / "Level" + `COMBOBOX` (same as above. #1454) / "Password" + `EDIT` (`ES_PASSWORD`. #1650) / a `BS_AUTOCHECKBOX` for individual compression (#1478) |
| Split | `show_split_dialog` | "Part size" + `COMBOBOX` (`CBS_DROPDOWN` = manual input allowed. #868) |
| Name input of duplicate | `show_duplicate` | "Copies" + a digits-only `EDIT` (initial value 1. #2677). If confirmed without touching it, 1 copy as before. It is returned as a string, and the handling of a value that cannot be interpreted is up to the caller |
| Single rename | `show_rename` | No optional rows. An "Assist" button is attached at the left end of the button band (insertion of a date / date and time, pasting parts of the current name, removing "Copy" and digits), and in the input field `Alt+F` / `Alt+W` / `Alt+E` (the whole / everything except the extension / the extension only of the name at the time of opening) work (#2676) |
| Destination input of copy / move | `show_transfer_dest_dialog` | "Conflict" + `COMBOBOX` (`CBS_DROPDOWNLIST`. The candidates are Ask / Overwrite / Skip / Keep both / Keep the newer one, and the initial value is `[file_operations] unattended`. #2017) |

- When the selection of the compress format combo is changed, the extension in the input field follows. On confirmation, "the entered name",
  "the combo's selection", "the compression level", "the string of the password field" and "the check state of individual compression" are returned
  —all of them **the values as they were shown on screen**, and the reconciliation with the extension of the name field and the matching of the key and format are
  done by the caller.
- **The password field is disabled (grayed out) when the selected format has no encryption,
  and its content is cleared at the same time.** Expressing it by disabling instead of putting the row in and out is because putting it in and out would move the dialog's
  height and the positions of the rows below every time the format changes. The reason for not leaving the content is that a disabled input field
  cannot be retyped in place, and switching to a tar family while holding a key would leave no way out of the refusal at confirmation.
- For the choices, defaults and handling of the password, see [the compress command](../operations/commands.md#compress).

> Related: [Bookmarks](../operations/registered_folders.md)

---

## 5. Design and theme

### Appearance

It conforms to Windows 11's Fluent Design (#670).

- UI icons are used by drawing the glyphs of `Segoe Fluent Icons` into an `HICON` (on Windows 10 it falls back to
  the code-point-compatible `Segoe MDL2 Assets`, `presentation/glyph_icon.rs`).
- Mica shows through the header band (#822). It is effective on Windows 11 build 22621 and later; on earlier
  OSes and in high contrast (#905) the attribute is not accepted and it falls back to the conventional opaque band.
  The breadcrumb, the command bar and the DriveBar are all owner-drawn and draw onto the band with alpha.
- Hover / pressed are expressed with a rounded backplate (#675).

### Theme support

- Dark mode / light mode switching (in the settings dialog "Theme", follow the system / light / dark)
- The colors have the color tokens (`ColorTokens`) as their single source. The accent color follows the OS setting
- In high contrast it switches to the system colors (#905)
- The font name and size can be changed in the settings dialog "Font"

> Detailed specification: [Theme / dark mode](theme.md)

### Background image

The feature of setting an arbitrary image as the background (opacity adjustment, etc.) is **not implemented**
(it is listed among the unimplemented features in [todo.md](../../development/todo.md)).

---

## 6. Non-functional requirements (UI/UX)

- **Platform**: Windows 10/11 (Mica on Windows 11 build 22621 and later, Fluent glyphs on environments with `Segoe Fluent Icons`. In
  unsupported environments they fall back to an opaque band and `Segoe MDL2 Assets` respectively)
- **Minimum window size**: `MIN_WINDOW_WIDTH` × `MIN_WINDOW_HEIGHT` = 640 × 480
- **Performance**: responsiveness equal to or better than Explorer
- **UI/UX**: operability that can be completed with the keyboard alone
- **DPI**: fonts, icons and layout constants are rescaled on `WM_DPICHANGED`
