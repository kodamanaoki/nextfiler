# Settings

There are three ways to change settings.

| Method | Best for |
| --- | --- |
| **The Settings dialog** (*Settings > Open Settings...* in the menu) | Choosing frequently used items on screen |
| **The Settings dialog's *Advanced > All Settings*** | Finding settings that have no dedicated item by key name and changing them one at a time |
| **Editing `config.toml` directly** | Changing settings that All Settings cannot edit (arrays of tables such as `[[open_rules]]` or `[[file_colors.attribute_rules]]`, and items the app writes automatically) |

## Location of the configuration file

`config.toml` is in the **same folder** as `nextfiler.exe`. It is created automatically on the first
launch.

As a sample of how to write it, the repository has
[`config.toml.example`](https://github.com/kodamanaoki/nextfiler/blob/main/config.toml.example).
It lists the main items with comments, so use it as a starting point when writing by hand. If you
have it at hand, you can copy it and use it.

```powershell
Copy-Item config.toml.example config.toml
```

After editing, restart NextFiler (the key bindings in `[keybindings]`, the double-click actions in
`[navigation.double_click]` and the mouse gestures in `[mouse_gestures]` also take effect when you
open the Settings dialog and press "OK").

> **Items you do not write become their default values.** It is enough to write only the lines you
> need, and your other settings are not lost as a side effect (as long as the file is readable as
> TOML and the value types match).

## Items in the Settings dialog

| Category | What you can change |
| --- | --- |
| General > Language | The display language (Japanese / English / Simplified Chinese / Korean / German / Spanish / Brazilian Portuguese / French) |
| General > Startup | The place to open at startup (Restore the previous session / Open a fixed folder / Open Home), starting when you sign in to Windows, minimizing or closing to the system tray, the global hotkey that brings the window to the front |
| General > Explorer integration | Add "Open with NextFiler" to the File Explorer context menu |
| General > Backup | Exporting and restoring the whole set of settings ([Moving and restoring settings](#moving-and-restoring-settings)) |
| View > Layout | Dual pane, showing the folder tree, showing the toolbar, showing the status bar, showing the folder bar, the sections shown in the folder tree |
| View > File list | Dimming the pane that is not being operated, alternating row background colors, comparing serial numbers as numbers (natural order), automatic column width adjustment, automatically hiding columns when the width is not enough |
| View > Icons | How icons are obtained, switching when it takes a long time, the extensions to use simple icons for |
| View > Preview | Whether preview advancing continues into the adjacent folder, the slideshow interval, patterns of files not loaded automatically (on the network, whole drives, extensions, and so on) |
| View > Auto Update | The time over which changes are batched, the item count above which there is no automatic update, folders not to watch, whether to close the tab when the folder being shown disappears |
| Appearance > Theme | The color scheme (follow the system / light / dark), use of the translucent background and animations |
| Appearance > Font | Font name and size |
| Filter > Always Hidden | Name patterns to leave out of the list and the tree in every folder |
| Filter > Presets | Registering, deleting and reordering saved filters (name and condition) |
| Search > Incremental search | Whether to match in the middle of names too (substring match), the dictionary for searching Japanese file names in Latin letters |
| Search > Index | Whether to use Everything's index for search |
| Navigation > Cursor | Wrapping at the ends of the list, "go up" with the left / right arrow keys and a double-click on blank space, whether Backspace in a place with no parent moves to the list of drives, whether "Up" during an instant filter first clears the filter, returning to the previous folder when you switch drives |
| Navigation > Tabs | Where a new tab opens, switching to an existing tab for the same folder, the position where a new tab is added (end / right of the active tab), which tab becomes active after a tab is closed (right / left / first / last / the previously active tab) |
| Navigation > Bookmarks | Adding, deleting and reordering bookmarks, setting aliases (short names) ([Folder aliases](#folder-aliases)), whether to expand them as a cascading menu |
| Network > Services | Which cloud services to show on the left |
| Network > Google Drive | Google Drive's connection details, the conversion format used when copying Google Docs and the like to another place |
| Network > Box | Box's connection details |
| Marks > Presets | Registering, deleting and reordering the patterns called up with "Mark by Preset" |
| Marks > When unmarked | What happens when you press an operation key with nothing marked (act on the item under the cursor / mark it / do nothing) |
| File operations > Verification | Whether to verify by SHA-256 after a copy, and before the source is deleted in a move |
| File operations > Permissions | How access permissions are handled on copy / move |
| File operations > Timestamps | Whether to keep the modified time of carried folders, the tolerance for modified times |
| File operations > Virtual Trash | The number of days to keep items deleted where there is no Recycle Bin, the upper limit on the size that can be set aside in one deletion |
| Confirmations > Before acting | Whether to ask before running each kind of operation, whether to confirm the destination before copy / move |
| Confirmations > Unattended | Whether to proceed without asking when an item with the same name is hit |
| Jobs > Parallel execution | Whether to run operations between unrelated drives at the same time |
| Jobs > Attention | Whether to notify you, with a flashing taskbar button or restoring from minimized, when an operation completes or is waiting for a response |
| External apps > Open with | Per-file-name assignment of the app opened with `Enter`, a double-click or the `X` key |
| External apps > Editor | The editing app opened with the `E` key, the behavior when several items are selected, the item count at which a confirmation appears |
| External apps > Viewer | The viewer app opened with the `V` key: a list of per-extension rules (checked from the top; added, edited, deleted and reordered here) and the app used when no rule matches |
| External apps > Diff tool | The external tool that receives two files for "Compare with diff tool" (WinMerge is detected automatically if not set) |
| External apps > User commands | Registering the external commands called with `Ctrl+U` (they can be narrowed by target file name or condition), the threshold for confirmation when many are launched at once |
| Customize > Key bindings | Checking, adding, deleting and resetting key bindings ([Changing key bindings](keyboard.md#changing-key-bindings)) |
| Customize > Command bar | Adding, deleting and reordering the commands placed on the command bar, separators, reset ([Commands on the command bar](#commands-on-the-command-bar)) |
| Advanced > All Settings | Settings that have no dedicated item (keys of `config.toml`) can be narrowed by key name and checked, edited and reset one at a time. Settings that have a dedicated item are read-only, and "Open panel" takes you to that item. Arrays of tables (`batch_rename_presets`, `tab_decorations`, `file_colors.attribute_rules` and so on) show only a count and cannot be edited here. Tables with free keys that have no dedicated item (`file_colors.light`, `navigation.double_click`, `mouse_gestures.bindings` and so on) are edited on one line as a TOML value (for example `{ image = "#136F2E" }`) |

Pressing "OK" saves, and **many items take effect immediately without a restart** (the color scheme,
font, language, dual pane, tree display, sorting, key bindings and so on).

"Apply" saves in the same way and applies the changes while the dialog stays open. It can be pressed
only while there are changes not yet applied. After "Apply", "Cancel" discards only the changes made
since then; what was applied stays saved. If the settings cannot be written, "Apply" shows the error
and keeps the dialog open.

## Main settings

### Display language

```toml
language = "ja"   # A language tag such as "ja", "en" or "zh-CN". If omitted, it is decided from the Windows language
```

### Color scheme and font

```toml
[theme]
mode = "system"          # "system" / "light" / "dark"
font_family = "Meiryo"   # If omitted, the standard font
font_size = 11           # in pt. If omitted, the standard size
```

### Translucent background and animations

```toml
[theme]
backdrop = "auto"        # "auto" (default) / "off"
animations = "auto"      # "auto" (default) / "off"
```

Setting `backdrop` to `"off"` stops the window background (Mica) and the translucency of menus
(Acrylic), and draws them opaque. Setting `animations` to `"off"` stops the color change when the
mouse is over something, and the spinning icon on a tab that is loading. **This is a way out for PCs
where the screen drawing is disturbed, and for use over Remote Desktop.**

The default `"auto"` is as before, and it is disabled automatically under high contrast or when
Windows' "Show animations" is turned off. You can also switch it from *Appearance > Theme* in the
Settings dialog, and both take effect immediately without a restart.

### Sorting

```toml
[sort]
natural = true
```

When `true` (the default), serial numbers inside file names are compared as numbers. They are
arranged in the order `img1` `img2` `img10`. With `false`, it is a simple character order (`img1`
`img10` `img2`).

In a folder with a very large number of items, you can also set it to `false` to make sorting
faster. You can also switch it from *View > File list* in the Settings dialog.

The sort keys (including the 2nd and 3rd keys stacked by clicking a column heading or
`Ctrl`+clicking) are saved automatically for each folder. They are saved in `sort_role` /
`sort_descending` / `sort_then` of `[folder_views."<folder>"]`, and `sort_then` lists "key:direction"
in priority order, as in `["modified:desc", "name:asc"]`. The spellings of the keys are `name` /
`size` / `modified` / `created` / `type`, plus `date_taken` (date taken) / `dimensions` (size) /
`title` / `artist` / `album` / `pages` (page count) for sorting by information such as photos and
songs, and the directions are `asc` (ascending) / `desc` (descending).

### View defaults for every folder

```toml
[view_defaults]
view_mode = "grid"        # "details" / "grid"
sort_role = "modified"
sort_descending = true
show_hidden = false
```

Nothing in the app writes `[view_defaults]`: write it here by hand. The view of a folder is decided key
by key: a key in that folder's `[folder_views."<folder>"]` wins, a key missing there is taken from
`[view_defaults]`, and a key missing in both uses the built-in default. Two keys are exceptions:
`column_widths` is laid over column by column, and `sort_then` is always taken from the same place as
`sort_role` — a folder that has only `sort_role` gets no secondary keys from `[view_defaults]`, and a
folder's `sort_then` is not used when its `sort_role` comes from `[view_defaults]`. An unknown word (such
as `view_mode = "list"`) is ignored and the built-in default is used, but a value of the wrong type
(such as `show_hidden = "false"`, a string instead of `true` / `false`) makes the whole file unreadable
(see [What happens when the configuration file is broken](#what-happens-when-the-configuration-file-is-broken)).

| Key | Values |
| --- | --- |
| `view_mode` | `"details"` / `"grid"` |
| `sort_role` / `sort_descending` / `sort_then` | As in [Sorting](#sorting) above |
| `show_hidden` | `true` / `false` |
| `visible_columns` | A list of column names: `"name"` / `"size"` / `"type"` / `"modified"` / `"created"` / `"status"` / `"zone"` / `"tags"` / `"date_taken"` / `"dimensions"` / `"title"` / `"artist"` / `"album"` / `"pages"` |
| `column_widths` | Column name = width, in pixels at 100% scaling, as in `{ name = 320, size = 90 }` |
| `icon_size` | The icon size of the grid: `"medium"` / `"large"` / `"extra-large"` |
| `group_role` | The key to group by (the same spellings as `sort_role`), or `"none"` for no grouping |

The app writes what you change in a folder into that folder's `[folder_views."<folder>"]`, so a key you
changed there no longer follows `[view_defaults]`. **"Apply view settings to all subfolders"** copies
the folder's settings, including the ones it takes from `[view_defaults]`, into each subfolder, so those
subfolders keep those values when you change `[view_defaults]` later. **"Reset view
settings for this folder"** in the View menu removes the folder's entry, so the folder follows
`[view_defaults]` again.

### Automatic column width adjustment in details view

```toml
[columns]
auto_fit = false    # default false. true always fits every shown column to its contents
auto_hide = true    # default true. automatically hides lower-priority columns when the width is not enough
```

When `auto_fit` is `true`, all columns in details view are always fitted to the width of their
contents. While `auto_hide` is `true` (the default), when the pane is not wide enough, columns are
hidden automatically starting from the lowest priority. Only the display is hidden; how you chose
which columns to show or hide is not rewritten. You can also switch it from *View > File list* in the
Settings dialog.

### Preview advancing and the slideshow

```toml
[preview]
advance_across_folders = false         # default false
slideshow_interval_secs = 5            # seconds. 1 to 3600. default 5
excludes = ['\\*', 'L:\*', '*.pdf']    # files not loaded automatically even when selected
```

- **`advance_across_folders`** … Whether, when you advance the preview to the end of a folder, to
  continue viewing in the adjacent folder. The default is off, and it stops at the end.
- **`slideshow_interval_secs`** … The interval (seconds) of automatic advancing in the slideshow. A
  value out of range is rounded into the range 1 to 3600. If not written, it is 5 seconds.
- **`excludes`** … Patterns of files not loaded automatically even when selected. `\\*` for
  everything on the network, `L:\*` for a whole drive, `*.pdf` for an extension. An element that
  contains a separator (`\` or `/`) or a `:` (as in a drive or a URL) is treated as a location (that
  folder itself and everything under it), so places such as `sftp://*@nas.local:*` can be written too;
  an element that contains none of them is treated as a name. If not written, nothing is
  excluded. Enclose paths in `' '` (single quotes).

You can also change it from *View > Preview* in the Settings dialog.

### "Up" during a filter

```toml
[filter]
clear_on_go_up = true
```

While you are narrowing the list with `/`, `Backspace` ("Up") is **first used to clear the
filter**. Pressing it again moves to the parent folder. **The default is off**, in which case a
single press moves to the parent folder even during a filter. You can also switch it from
*Navigation > Cursor* in the Settings dialog.

While a filter is being held (held with `Shift+Enter`), the point is that the same filter keeps
applying as you move between folders, so even with this setting on, "Up" moves to the parent folder
in a single press. The exception is while you are typing a different term after `/`: with this setting
on, the first "Up" cancels the term being typed and goes back to the held filter (the filter stays
held, and the folder does not change); the next "Up" moves to the parent folder.

If you double-click `..` in the list (or press Enter on it), it moves to the parent folder as it is,
regardless of this setting. `..` is always shown, even during a filter.

### Files that are always hidden

```toml
[filter]
hide_patterns = ['desktop.ini', 'Thumbs.db', '*.tmp']
```

Files and folders that match the names written here are **always** left out of the list and the
folder tree, **whichever folder you open**. One pattern per element, and `*` and `?` can be used.
Matching is done against the **whole name**, so writing `desktop.ini` does not leave out even
`xdesktop.ini.bak`. Case is not distinguished.

Unlike the instant filter (`/`), this is kept as a setting, not as a filter term. You can set the same
thing from *Filter > Always Hidden* in the Settings dialog. It also applies in search results, inside
archives and on the cloud, so even if you search for `*.tmp`, matching files do not appear.

To see everything temporarily, use "Suspend Always-Hidden Patterns" in the View menu. The suspension
lasts only for that session, and the original patterns return the next time you start.

### Apply the held filter to copy / move too

```toml
[filter]
held_scopes_operations = true
```

While you are holding a filter (`/`) with `Shift+Enter`, its matching term also applies to copy /
move and to folder sizes. **The default is off**, in which case copy / move carries everything you
selected regardless of the contents of the held filter. You can also switch it from "Apply Held Filter
to Operations" in the View > Filter menu (the command `toggle-held-filter-scope`).

When it is on and you select a folder and copy / move it, files under it that do not match the term
are not carried (files you selected directly at the top level are always carried). A folder with no
matching file at all is not created at the destination. This transfer is always confirmed regardless
of the confirmation dialog settings, and the mask in use is shown in the body. Folder sizes are also
calculated with the same mask, but the result is shown only in the status bar and is not written to
the size column of the list.

The mask applies to a copy / move started from the list with a menu, a key, a drag and drop inside
NextFiler, or sending to a bookmark. It does not apply, and the operation acts on everything selected,
in these cases:

- Pasting (through the clipboard), "Move to New Folder" and "Lift Folder Contents"
- Delete and link creation
- When the folder tree has the focus
- Lists that gather items from several places (pinned items, synced folders, a tag's list)
- When the held term consists only of `content:`, `empty:`, `tag:`, `in:` and `exclude:` conditions
  (the list is not narrowed by them either). Conditions on photo and song information (`width:`,
  `title:` and so on) do apply to the transfer.

### Double-click on blank space to go to the parent folder

```toml
[navigation]
blank_double_click_go_up = true
```

Double-clicking **an empty area** of the list moves to the parent folder. When you are operating with
only the mouse, you can go back without moving your hand to the "↑" on the toolbar or the path
display. **The default is off**, in which case nothing happens, as before. You can also switch it from
*Navigation > Cursor* in the Settings dialog.

"An empty area" is the same as the places where clicking clears the selection (the free space below
the list, and in details view the free space to the right of the columns). The column heading band and
group headings are not included. It has no effect on the folder tree.

How it behaves during a filter (`/`) follows the `clear_on_go_up` setting above.

### Cursor movement habits (wrapping at the ends, left / right keys to go up, drive list at the root)

```toml
[navigation]
wrap_cursor = true
side_arrow_go_up = true
root_backspace_drives = true
```

Three options for people used to dual-pane keyboard file managers. **All are off by default**, and you
can switch them one at a time from *Navigation > Cursor* in the Settings dialog. They have no effect on
the folder tree.

- `wrap_cursor` — Pressing `↑` at the very top of the list goes to the very bottom, and pressing `↓`
  at the very bottom goes to the very top. It does not wrap while holding `Shift`, or with `PageUp` /
  `PageDown`.
- `side_arrow_go_up` — **`←` in the left pane and `→` in the right pane** go back up one folder (the
  arrow that points outward becomes "Up"). In single-pane display it is `←`. It works only in details
  view when groups are not shown.
- `root_backspace_drives` — Pressing `Backspace` in the list at a place you cannot go back up from
  (the very top of the cloud, and so on) moves to the list of drives. From the very top of a drive such
  as `C:\`, `Backspace` moves to the list of drives regardless of this setting. The very top of a
  network share (`\\server\share`) does have a parent: `Backspace` goes to the list of that server's
  shares (`\\server`), and from there to Network, regardless of this setting.

### Commands for double-click by modifier key

```toml
[navigation.double_click]
"Alt" = "properties"
"Ctrl" = "open-in-new-tab"
```

When you double-click **on a row** of the list (details view, icon view) while holding `Ctrl` /
`Shift` / `Alt` (or a combination), the command assigned here is run instead of the usual "open".
A modifier key with no binding (including when nothing is held) opens as before.

The target of the command is the row you double-clicked. When you double-click one of the checked
items, all the checked items are the target. When you double-click a row that is not checked, the
existing checks are cleared and only that row is the target. Command names are written the same way
as key bindings (`[keybindings]`), and aliases of user commands can also be used. Tree-only
operations (such as expanding the folder tree) cannot be assigned.

It has no effect on blank space in the list, the column heading band, or double-clicks in the folder
tree. A change made in the Settings dialog takes effect as soon as you press "OK" or "Apply" (as key
bindings do); after editing `config.toml` by hand, restart NextFiler, or open the Settings dialog and
press "OK".

### Return to the previous folder when switching drives

```toml
[navigation]
remember_drive_dirs = true
```

The last folder opened is remembered for each drive, and the next time you enter that drive, it goes
back there. **The default is on.** You can also switch it from *Navigation > Cursor* in the Settings
dialog.

The memory applies when you enter a drive by choosing a drive in the drive bar, cycling drives with
`Ctrl+←`/`Ctrl+→`, a drive card in Home, a pinned drive, a row of the drive list (`drives://`), or a
drive row of "Go to place" (`go-to-place`).
**If you choose the same drive you are on, it moves to the root** (as before). Moving to the root
with `\`, a drive node in the folder tree, the breadcrumbs, typing an address, and opening by waiting
over a drive row while dragging (spring-loaded transition) always enter the root regardless of this
setting.

What is remembered is the folder you reached by navigating. A folder that was merely shown by
switching tabs does not update the memory.

If the remembered folder no longer exists, the memory is erased and it moves to the root (no error is
shown). For a failure where you cannot say the folder is gone, such as a disconnected network drive,
the memory is kept and the error is shown as usual. When you could not enter because of missing access
permission, the error is shown and the memory is erased (from the next time it enters the root). Even
when it is off, the memory itself continues to be taken (so that it works right away when you turn it
back on).

### Remember the cursor position for each folder

```toml
[navigation]
remember_cursor_positions = true
```

The item the cursor was last on is remembered for each folder, and when you **enter that folder from
another place** by going back, going forward, typing an address and so on, the cursor returns to that
item. The cursor positions of the tabs that were open at exit are also restored at the next launch.
**The default is on** (there is no dedicated item; you can edit it in *Advanced > All Settings*).

- If the remembered item is gone, the cursor goes to the item at the same position (the one just
  before it, if it was at the end).
- When you go back to the parent folder with "Up", the cursor is on the folder you were in, as
  before.
- It is not remembered in search results, tag lists or Home.
- Even when it is off, the memory itself continues to be taken (so that it works right away when you
  turn it back on).

### Mouse gestures

In an empty area of the list or the folder tree, hold the right button and move up, down, left or
right, then release, and the command assigned to that movement runs. The default bindings are as
follows.

| Movement | Command |
| --- | --- |
| Left once | Back |
| Right once | Forward |
| Up once | Up |

While you are moving, the direction of the movement and the name of the assigned command ("(Not
assigned)" if there is no binding) are shown small near the mouse. If you release without moving
even once, the right-click menu opens as usual. If you moved but the movement has no binding,
nothing happens (the menu does not open either).

```toml
[mouse_gestures]
enabled = true
on_items = "drag"

[mouse_gestures.bindings]
"L" = "go-back"
"R" = "go-forward"
"U" = "go-up"
"UD" = "refresh"
```

- Setting `enabled = false` disables mouse gestures entirely (the right button always stays for
  dragging and right-clicking).
- `on_items` is the behavior when you press the right button **on a row** of a file or folder. The
  default `"drag"` keeps giving priority to right-button dragging (copy / move) as before, and a
  gesture does not start on a row. With `"gesture"`, a gesture also starts on a row, but in exchange
  right-button dragging from a row is no longer possible.
- With `[mouse_gestures.bindings]` you can change or add bindings. Movements in sequence, such as
  `"UD"` (up, then down), can also be assigned (in the example, "Refresh"). Setting the value to an
  empty string removes the default binding of that movement (example: `"U" = ""`). Command names
  are written the same way as key bindings (`[keybindings]`), and the names shown in the command
  palette (`:`) can be used as they are.
- If you draw an operation that can be used only in the list over the folder tree (or the reverse),
  nothing happens (the same as key bindings). To cancel partway, move in a direction with no
  binding and then release.
- It does not work on the tab strip or the breadcrumbs. A change made in the Settings dialog takes
  effect as soon as you press "OK" or "Apply" (the same as key bindings); after editing `config.toml`
  by hand, restart NextFiler, or open the Settings dialog and press "OK".

What the feature does and how to call it: [Feature guide](features.md#mouse-gestures).

### Commands on the command bar

You can choose the commands placed on the command bar at the top of the window. `primary` are the
buttons placed directly on the band, and `overflow` are the commands tucked into the "..." menu at the
right end. The following example is the default configuration itself.

```toml
[command_bar]
primary = ["go-back", "go-forward", "go-up", "separator", "copy", "move", "rename", "delete"]
overflow = ["new-folder", "toggle-grid", "toggle-hidden", "select-all", "attributes"]
```

- Each element is a command name. The names and aliases shown in the command palette (`:`) can be
  used as they are (`-` / `_` and case are not distinguished), and aliases given in
  [Registering external commands](#registering-external-commands) can also be written. `"separator"` is a
  separator line.
- `primary` and `overflow` are decided separately. If you do not write one, that side uses the
  default, but one command is never placed twice and `primary` is decided first: an unwritten
  `overflow` is the default minus what you placed in `primary` (writing `new-folder` in `primary`
  removes it from the default "..." menu), while an unwritten `primary` stays exactly the default, and a
  command of the default `primary` written in `overflow` is ignored there. With `[]` (empty), nothing is placed. Even with no buttons at all, "..." appears at the
  start of the band. If you empty `overflow`, "..." can no longer be pressed (it is shown in gray).
- **Names that are ignored**: a name that does not exist, a command that does not appear in the
  command palette, and a command already placed (`primary` comes first, and across `primary` and
  `overflow` only the first duplicate counts) are ignored for that line only, and a warning appears
  in the log (startup is not blocked). When separators come in a row they become one, and separators
  at the start and end are removed.
- An ignored name does not disappear from the file unless you change the arrangement on screen (saving
  settings does not rewrite it either).
- A command without an icon is shown with a lightning icon, and an external command with a terminal
  icon.
- When you press **OK** in the Settings dialog, it takes effect immediately (no restart needed). You
  can also edit this setting in *Customize > Command bar* in the Settings dialog (add, delete,
  reorder, insert a separator, reset). If you change the arrangement on screen and press OK,
  `primary` / `overflow` are rewritten with canonical names, and ignored names disappear. If the
  result is the same as the default (for example after "Reset to default"), the `[command_bar]` section is
  removed instead. If you change nothing, `config.toml` is not touched.

What the feature does and how to call it: [Feature guide](features.md#command-bar).

### Sections shown in the folder tree

Each top-level section of the folder tree (Home, Pinned, Tags, Drives, Cloud Drives, Synced
folders, WSL, Devices) can be hidden one by one in *View > Layout* of the Settings dialog
("Sections shown in the folder tree"). The change applies when you press OK, without a restart.

```toml
[window]
hidden_tree_sections = ["wsl://", "devices://"]
```

- Hiding a section only removes it from the folder tree. Its folders still open from the address
  bar, bookmarks, history and the command line, and the tree does not bring the section back.
- A hidden section is not looked up either (for example the WSL distributions are not read).
- Network and Recycle Bin cannot be hidden.

### Open state of the folder tree

The folders that were open in the folder tree on the left **stay open the next time you start**.
Even if you work in a deep hierarchy, you do not have to trace your way down every time.

```toml
[window]
expanded_tree_nodes = ["C:\\work", "C:\\work\\src"]
```

There is no item in the Settings dialog. When you open and close the tree, it is recorded as it is at
exit.

- Only what was **open and visible on screen** is recorded. If you close a parent and then quit, the
  folders that were open inside it are not recorded (the next time starts in the form it had when the
  parent was opened).
- Only **folders inside this PC** are recorded. The cloud (OneDrive, Google Drive and the like),
  connection targets such as SFTP and FTP, the inside of archives, and **shares on the network
  (`\\server\share`, network drives, WSL)** are not kept open. This is to **avoid sign-in,
  connection or starting WSL just because the app was launched**.
- Up to 200 entries are recorded. Beyond that, the deeper ones are dropped first.
- If a folder that was open last time is gone, only that branch starts without being opened.
- The opening and closing of **headings** such as *Drives* and *Pinned* has been recorded separately
  from this for some time.

When you switch tabs, the tree stays open (the tree is shared by all tabs).

### Where to open at startup

```toml
[window]
startup_location = "folder"   # "restore" (default) / "folder" / "home"
startup_folder = "D:\\work"   # the destination when startup_location = "folder"
```

You can choose where to open at startup.

| Setting | Where it opens |
| --- | --- |
| `"restore"` (default) | Opens the panes and tabs as they were when you last quit |
| `"folder"` | Opens only the one folder written in `startup_folder` |
| `"home"` | Opens Home (the screen where cards for drives and Pinned are lined up) |

**The default is "Restore the previous session"**, which is the same behavior as before. Change it only if
you want to start from a fixed place. You can choose it from *General > Startup* in the Settings
dialog (`startup_folder` can be chosen with "Browse...").

- "Open a fixed folder" and "Open Home" open **the same place in both panes when in dual pane**. Dual pane itself,
  and the display of the tree and toolbar, are restored as last time under any setting.
- If `startup_folder` is not written or is blank, it opens as with `"restore"`.
- If the written folder is on this PC and cannot be found, `C:\` is opened. A folder on a network share
  or a network drive is not checked beforehand; it is opened as it is, and if it cannot be read, that is
  reported as for any folder that cannot be opened.
- If you write an archive, its **contents** are opened (the same as when you write it in the address
  bar).
- Under any setting, the tabs at exit continue to be recorded. If you go back to "Restore the
  previous session", you can resume from there.
- When you start NextFiler with a folder specified (such as Explorer's "open here"), that place takes
  priority.

### "Open with NextFiler" in File Explorer

You can add an "Open with NextFiler" entry to the File Explorer context menu, so that right-clicking a
folder, the blank area inside a folder, or a drive opens it in NextFiler.

1. Open *General > Explorer integration* in the Settings dialog.
2. Check the box and press OK. Unchecking it and pressing OK removes the entry.

- On Windows 11 the entry is not in the short menu. Choose *Show more options*, or hold Shift while
  right-clicking.
- It is registered for the current user only. No administrator rights are needed.
- Uncheck the box **before you delete NextFiler**. There is no installer, so deleting the files does
  not remove the entry.
- If you move `nextfiler.exe`, open the dialog and press OK again (with the box checked) to point the entry
  at the new location.
- This is not a value in `config.toml`, so Export / Import of settings does not carry it. Check the box
  again on the other PC.

If NextFiler is already gone and the entry remains, remove it by running these in a command prompt:

```bat
reg delete "HKCU\Software\Classes\Directory\shell\NextFiler" /f
reg delete "HKCU\Software\Classes\Directory\Background\shell\NextFiler" /f
reg delete "HKCU\Software\Classes\Drive\shell\NextFiler" /f
```

### How new tabs open and what happens after closing a tab

```toml
[window]
new_tab_location = "current"       # "current" (default) / "home". Where a new tab first opens
new_tab_find_existing = "never"    # "never" (default) / "pane"
new_tab_position = "end"           # "end" (default) / "adjacent"
close_tab_focus = "right"          # "right" (default) / "left" / "first" / "last" / "recent"
```

- **`new_tab_location`** … What is shown first when you open a new tab. `"current"` is the folder now
  open, and `"home"` is the Home screen.
- **`new_tab_find_existing`** … The behavior of "open in a new tab" when there is already a tab for
  the same place. `"never"` always creates a new tab. `"pane"` looks for a tab with the same place
  among the tabs of that pane, and switches to it if there is one.
- **`new_tab_position`** … Where a new tab is placed. `"end"` is the end of the tab strip, and
  `"adjacent"` is right of the active tab. Tabs opened one after another from the same tab line up to
  its right in the order they were opened: the second and later ones go to the right of the tab
  opened just before, not directly next to the active tab. The chain starts over when you open a tab
  from another tab, or when the tab opened just before is closed or moved to the left of its origin. It
  does not apply to restoring tabs at startup (the previous order is restored as it was).
- **`close_tab_focus`** … The tab to make active after the active tab is closed. `"right"` (the tab
  on the right) / `"left"` (the tab on the left) / `"first"` (the first) / `"last"` (the last) /
  `"recent"` (the tab that was active just before).

Items you do not write, and unknown spellings, are read as the default. You can also change it from
*Navigation > Tabs* in the Settings dialog.

### Folder aliases

If you give a bookmark a short name (alias), you can move to that folder just by typing `/name` in the
address bar or the "Go to Location" dialog (`L`). It can also be used as the destination of copy / move and the
like.

```toml
registered_folders = [
    { path = "D:\\Work\\docs", alias = "docs" },
    { path = "D:\\Work\\projects", cascade = true },
]
```

In *Navigation > Bookmarks* in the Settings dialog, select a row from the list and enter the name in
the "Alias:" field. When you leave the field, the list shows it after the label (or the path when there is no
label), separated by two spaces (`D:\Work\docs  /docs`); it is saved
and can be used once you press "OK" or "Apply", and "Cancel" discards it.

For a bookmark with `cascade = true`, the folders under it expand as submenus in the menus of the
commands `copy-to-folder-menu` / `move-to-folder-menu` (choose from the hierarchy of bookmarks to
copy / move). The default is `false` (do not expand), and you can also switch it from "Expand as
cascading menu" on the same page of the Settings dialog.

| What you type | Where it goes |
| --- | --- |
| `/docs` | The bookmark whose `alias` is `docs` |
| `/docs\2025` | The `2025` folder under it (you can separate with either `\` or `/`) |
| `/home` `/desktop` `/documents` `/downloads` `/music` `/pictures` `/videos` | Home, Desktop, Documents, Downloads, Music, Pictures, Videos |
| `~` | The home folder (you can continue it, like `~\Documents`) |
| `/$USB` | The drive whose volume label is `USB` (you can continue it, like `/$USB\photos`) |

- Case is not distinguished.
- A name can be a string of up to 64 characters that contains no space and none of `\` `/` `:` (non-English
  characters such as Japanese can also be used). It cannot start with `$` or `~`. You cannot give the
  same name as another bookmark (including a difference only in case). If you type a spelling that
  cannot be used, the reason is shown in a balloon on the field. An `alias` written in `config.toml`
  by hand is checked by the same rules when it is read: spaces before and after are removed, and a
  name that cannot be used, or that repeats a name on an earlier row, is ignored.
- A bookmark's name takes priority over the built-in names above (such as `/downloads`). If you give
  the same name, you can replace the built-in destination.
- A `/foo` that matches no name is treated, as before, as `foo` directly under the drive of the current
  folder. If you want to point to a folder with the same spelling as a name (including built-in names)
  directly under the drive, start with `\`, like `\home\work` (`/home/work` points under the home
  folder).
- What `/$label` can look up is **drives connected to this computer** (internal, USB, optical drives
  and so on). **It cannot look up by the label of a network drive** (because asking the share can make
  the app stall for a long time). Drives assigned with `subst` are also excluded. When no drive
  matches the label, or several do, a message to that effect appears and it does not move. If there is
  an optical drive with a disc or a USB hard disk stopped for power saving, you may wait a few seconds
  until it starts spinning.
- For the alias of a cloud bookmark such as Google Drive or Box, you can use it up to `/name`, but you
  cannot follow it with `\` to specify a folder below (a message appears).
- It can be used when you type in the address bar and press `Enter`, in the "Go to Location" dialog (`L`), and
  in the destination dialogs of copy / move, extract and link creation. In all of them, if you type
  up to `/docs\`, candidates for the folder names under it also appear (candidates for `/$label` do
  not appear).
- In a destination dialog, a `/foo` that matches no name (and `~` when the home cannot be determined)
  is not treated as directly under the drive; a message appears and the copy / move and the like do
  not start. This is because a destination that does not exist is created automatically, and this
  prevents a typo from creating a folder in an unexpected place. If you want a place directly under a
  drive as the destination, start with `\`, like `\foo`; this points directly under the drive of the
  place the dialog first showed: the destination pane's folder for copy / move and link creation, or
  the folder holding the archive file for extraction (directly under the share for a UNC location,
  and under the drive of the archive file when that place is inside an archive). If that place is not
  on a drive (cloud storage, a place like This PC or Network, search results or a tag view), a message
  appears and the operation does not start. Built-in names also take priority in a
  destination, so `/home/work` points under the home folder (and is created there if it does not
  exist).
- In a destination dialog, a plain name such as `foo`, `sub\foo` or `..\foo` goes under the place the
  dialog first showed (the same place as described for `\foo` above), with `.` and `..` resolved. If
  that place is not a folder on a drive or a UNC share (cloud storage, This PC or Network, search
  results, a tag view, or inside an archive), a message appears and the operation does not start. A
  destination such as `D:foo` (a drive letter with no `\` after the colon) is also refused; type
  `D:\foo`. A bare `D:` means `D:\`. Spaces typed before a `\` or a drive letter are ignored, while
  spaces typed before a name are part of the name.

### Access permissions on copy / move

```toml
[file_operations]
copy_acl = "inherit"   # "inherit" (default) / "preserve"
move_acl = "keep"      # "keep" (default) / "reinherit" / "preserve"
```

**With the defaults, it is handled exactly like Windows.** The same thing happens as when you
copy / move in Explorer.

- A copied file has **only the access permissions inherited from the destination folder**. Permissions
  set individually on the original file, and the "disable inheritance" setting, are not carried over.
  So **if you copy a folder you do not want others to see into a shared folder, its contents become
  readable with the shared side's permissions at that moment**.
- A file moved within the same drive **keeps its individually set access permissions and the "disable
  inheritance" setting as they are**. If inheritance is not disabled on it (the usual case), it also
  inherits the destination folder's permissions, so **moving it into a shared folder adds the shared
  side's permissions**. Only an item whose inheritance is disabled keeps its own permissions alone.
- A file moved to **a different drive** is treated like a copy. Its individually set permissions
  and the "disable inheritance" setting are not carried over, and it ends up with **only the
  permissions of the destination folder**. So if you move a file you do not want others to see to a
  drive that has a shared folder, it becomes readable with the shared side's permissions. **Only
  `move_acl = "preserve"` below changes this for a move.**

Either direction can be a problem, so you can override it with settings.

- `copy_acl = "preserve"`: Brings in the access permissions of the copy source (the individually set
  permissions and the "disable inheritance" setting), in the same way as a move within the same drive.
  If you copy a folder whose inheritance is disabled, its contents do not become readable with the
  destination's permissions; a folder that inherits takes the destination's inherited permissions in
  addition to its own. This works when you copy to another drive as well, and it also applies to
  Duplicate.
- `move_acl = "reinherit"`: Re-inherits the access permissions of the destination folder (the same
  state as pressing "enable inheritance" in the properties after moving). Moves to another drive end
  that way anyway, so this changes nothing there. "Keep" (the default) keeps the permissions only
  within the same drive.
- `move_acl = "preserve"`: Keeps the access permissions of the move source (the individually set
  permissions and the "disable inheritance" setting) even when you move to a different drive, with the
  same result as a move within the same drive (an item that inherits also takes the destination's
  inherited permissions). A move within the same drive keeps them in Windows anyway. It does not
  apply to NAS / SMB shares or to drives that cannot hold permissions. If the permissions cannot be carried over for some item, the
  move itself still completes and the item is named in the error message. If the move itself also
  had errors, the move's error is shown instead.

You can also choose it from *File operations > Permissions* in the Settings dialog. It applies **only
on local drives** (within one drive or between two), and is ignored in the cloud and in network
locations. What is rewritten is the carried item itself; individual permissions are not set on each
file inside it (the files inside inherit from the carried item). When you overwrite a file with the
same name, or merge into an existing folder with the same name, the access permissions that were
there are not rewritten.

When a move rewrote the access permissions, **Undo (Ctrl+Z) also restores the access permissions**.

### Modified time of copied / moved folders

```toml
[file_operations]
preserve_dir_timestamps = true   # default false
```

When you copy a folder, **the modified time of the folder created at the destination becomes "the time
its contents were written"**. This is a state where a file's modified time is carried over as it is,
but only the folder changes to the current time. It is a problem when you want to keep the folder's
date in backups or archival of generations.

With `true`, the modified time of the carried folder is set back to the same time as the copy source /
move source. Nested folders are all included.

- **When you carry into an existing folder and merge, that folder's own modified time also becomes
  the source's time.** This is why the default is `false` (off), and it rewrites only when you choose
  it.
- The created time and the access time are not changed. The same as for files.
- A move within the same drive moves the times along with it in Windows to begin with, so they are
  kept regardless of this setting.
- On the cloud and on connection targets (such as Google Drive), it is reflected **only where that
  location supports changing timestamps**. Where it is not supported, nothing happens (and it is not
  an error either).
- Even for a **copy that completes within the same cloud** (for example, carrying to another folder
  inside Google Drive), it is reflected on Google Drive. A move within the same cloud moves the folder
  as it is, so the time does not change in the first place.
- It does not apply to folder sync and duplication (copy to the same place).

You can also switch it from *File operations > Timestamps* in the Settings dialog.

Note that **this setting is not needed for a file's modified time**. A copy within the PC carries the
modified time along to begin with, and it is also carried over when you copy from the cloud, an
archive or a connection target to the PC. However, as with folders, when you carry to one of the
locations that do not support changing timestamps (Amazon S3, OneDrive, SharePoint, Dropbox, WebDAV,
Seafile, MEGA, and WPD), the modified time at the destination becomes the time of the copy. At the
locations that support changing timestamps (this PC, Google Drive, Box, pCloud, SFTP, FTP, and inside
a ZIP archive), the destination's modified time is set to the same time as the source. However, **some FTP servers do
not support the command that changes times**, and in that case the time stays as the time it was
carried (it does not become an error, and the copy itself succeeds). Even a server that changes the
time of files may refuse it for folders, with the same result for the folder. Copies and moves that complete
only within the same cloud (for example, carrying to another folder inside Google Drive) depend on
that service's behavior.

### Running operations between unrelated drives at the same time

```toml
[file_operations]
parallel_transfers = true   # default false
```

Copy, move, duplicate, compress and extract run one at a time, in order, by default. When you turn
this setting on, operations whose source and destination are on different drives (or network shares,
or cloud accounts) from each other run at the same time. Operations that touch the same drive still
run in order as before, regardless of this setting.

Only copy, move, duplicate, compress and extract run at the same time. Other operations (delete,
rename, create, applying a folder sync, restoring from the Recycle Bin and so on) still run one at a
time, waiting for every other operation, even with this setting on.

Between SSDs, or for transfers over a network, running them at the same time can make it feel faster.
On the other hand, **running operations that involve a spinning hard disk (HDD) at the same time can
increase read/write head movement and make things slower instead**. The app has no way to tell whether
a NAS or an external drive uses an HDD or an SSD inside, so **the default is off**; turn it on only if
you are in an environment you know will get faster.

You can also switch it from *Jobs > Parallel execution* in the Settings dialog.

### Verify contents after copying (verification)

```toml
[file_operations]
verify_after_copy = true   # default false
```

When turned on, after a copy finishes, the source and destination files are read again to check that
their contents are the same (compared by SHA-256). Use it when you want to check that the data "was
really written", for important data, or for copies to a USB stick, an external drive or a NAS.

- Files that did not match, and files that could not be read and so could not be checked, are listed
  with reasons in the list shown when the copy finishes. You can select from the list and copy again.
- For a copy to a drive in the PC, what was actually written to the drive is read back, not what
  Windows remembers.
- Because of the re-reading, copies take roughly twice as long. That is why the default is off.
- With "Verify after copying" in the dialog where you enter the copy destination, you can turn it on
  or off for each copy. This setting is the initial value of that check. For copies by drag and drop or
  paste, this setting applies as it is.
- Duplication, folder sync and extraction are not covered. Moves are decided by the setting in the
  next section.
- A copy that completes only within the same cloud (for example, carrying to another folder inside
  OneDrive) is duplicated inside the cloud and cannot be verified. Such items are listed as "Not
  verified (server-side copy)".

### Verify contents before deleting the source in a move (verification)

```toml
[file_operations]
verify_after_move = true   # default false
```

When turned on, in a move across drives or the cloud, before the source is deleted, the source and
destination are read again to check that their contents are the same (compared by SHA-256). **Only
the items that matched** have their source deleted, and the source is kept for items that did not
match or could not be checked.

- A move within the same drive only reattaches names and locations without rewriting the contents, so
  it is not compared.
- If even one file in a folder did not match or could not be checked, **the source of that whole
  folder is kept**. Kept items are listed in the list shown when the move finishes, as "Not verified
  (source kept)" and the like.
- A move across drives (from C: to D:, from the PC to a NAS and so on) copies, verifies, and then
  sends the source to the Recycle Bin. The free space of the source drive does not come back until you
  empty the Recycle Bin. This holds only when the source is on a drive that has a Recycle Bin (not a
  removable drive and not on the network): a source on a USB stick, a network share or a network drive
  is deleted permanently
  after it is verified, without being set aside in Virtual Trash.
- A deletion set aside in [Virtual Trash](#keeping-items-deleted-where-there-is-no-recycle-bin-virtual-trash)
  is a move too, so with this setting on it is also verified before the original is removed. Putting an
  item back from Virtual Trash is not verified.
- A move that has items whose source was kept is not made a target of Undo (because it is left in a
  half-done state with the source also remaining).
- Because of the re-reading, moves take longer. That is why the default is off.
- With "Verify before deleting the source" in the dialog where you enter the move destination, you
  can turn it on or off for each move. This setting is the initial value of that check.
- The restoring transfer of Undo is not verified.

You can also switch it from *File operations > Verification* in the Settings dialog.

### Notify the window when finished or waiting for a response

```toml
[file_operations]
attention_flash_taskbar = true       # default false
attention_restore_minimized = true   # default false
```

When all file operations have finished, or when an operation is waiting for your response partway
through, such as an overwrite confirmation or an archive password, this draws attention to the window.
Both are off by default.

- `attention_flash_taskbar`: When the window is not in front, flashes the taskbar button. It stops when
  you bring the window to the front.
- `attention_restore_minimized`: If the window is minimized, restores it to its original size. It
  does not take the focus: the window you are working in stays in front.
- A window put away in the system tray is neither flashed nor restored.
- It is decided per window. For a chained run of built-in commands, it notifies you when the last step
  finishes.

You can also switch it from *Jobs > Attention* in the Settings dialog.

### Keeping items deleted where there is no Recycle Bin (Virtual Trash)

```toml
[file_operations]
virtual_trash_days = 7       # default 7. 0 = do not use (max 3650)
virtual_trash_max_mb = 1024  # default 1024 (1 to 1048576)
```

For network shares, removable drives such as USB sticks, SFTP / FTP, WebDAV (except servers that
have their own trash bin, such as Nextcloud and ownCloud), S3 and portable devices such as phones and
cameras (MTP / PTP) — places where the Windows Recycle
Bin cannot be used — an item you delete (`Delete`) is first set aside in the `virtual-trash` folder
next to NextFiler. A set-aside deletion can be put back with Undo.

- `virtual_trash_days`: The number of days to keep set-aside items. Items past the deadline are erased
  the next time something is set aside. **With `0`, Virtual Trash is not used**, and deletion in such
  places is an irreversible deletion, as before.
- `virtual_trash_max_mb`: The total size that can be set aside in one deletion (in MB; 1 MB = 1024 ×
  1024 bytes). A deletion that exceeds it **stops without deleting anything** and points you to
  `Shift+Delete` (the irreversible deletion).
- Changes take effect from the next deletion. Items already set aside can be restored even after you
  turn Virtual Trash off.

You can also change it from *File operations > Virtual Trash* in the Settings dialog. Emptying a field
returns it to the default value.

What the feature does and how to call it: [Feature guide](features.md#virtual-trash).

### Number of operation log entries to keep

```toml
[file_operations]
operation_log_max_entries = 1000  # default 1000. 0 = do not record (max 100000)
```

This is the number of records of file operations (copy, move, delete, rename, compress, extract, sync
and so on, including Undo and Redo) to keep in `operation_log.jsonl` next to NextFiler. The oldest
records are erased in batches: once the file holds a tenth more than the limit (at least 10 more), it
is trimmed back to the limit, so with the default 1000 the file can hold up to 1100 records. **With
`0`, nothing is recorded.**

- Full paths are recorded in plain text. Be careful if you share it.
- Operations run from the shell's right-click menu, and operations done by other apps, are not
  included.
- It is not included in the export of settings.

What the feature does and how to call it: [Feature guide](features.md#operation-log).

### Separator when carrying with folders flattened

```toml
[file_operations]
flatten_separator = "_"   # if empty, "_"
```

"Copy Flattening Folders" and "Move Flattening Folders" are commands that gather **files scattered
around**, as in search results, and carry them into one folder. In doing so, the original folder names
are put at the head of the file names to tell them apart. If you carry `2024\01\IMG_001.jpg` and
`2024\02\IMG_001.jpg` from a search of `C:\Photos`, `2024_01_IMG_001.jpg` and `2024_02_IMG_001.jpg`
line up at the destination. This setting is the character used to join them.

**When you select a folder, everything inside it is descended into and gathered.** If, with an
ordinary folder open, you mark the folder `Photos2024` that holds photos and carry it, the files under
it line up one by one directly in the destination, with names like `Photos2024_01_IMG_001.jpg` (joined
in the order folder name → hierarchy inside → file name). No folders are created at the destination.
A folder whose contents are empty does not appear at the destination.

- Specify **one character that can be used in file names**. If you write `\ / : * ? " < > |` or two or
  more characters, it goes back to the default `_`.
- When you select a **file** in a list where the original folder is unknown (an ordinary folder,
  Pinned, tags), the name does not change, because there is no hierarchy to flatten (when you select a
  folder, it descends into it as above).
- **Folders that became empty are deleted** by "Move Flattening Folders". After carrying, it tidies
  the selected folder and the folders inside it in an "delete only if empty" way, so a folder where a
  file that could not be carried or was skipped remains stays as it is. On Google Drive, Dropbox,
  OneDrive, SharePoint, WebDAV, Seafile and MEGA there is no "delete only if empty" deletion, so the
  folders remain. Delete the folders you no longer need yourself.
- "Move Flattening Folders" can be undone. Files go back to their original hierarchy under their
  original names, and folders that disappeared are recreated when restoring (folders whose contents
  were empty do not come back). When you select a folder from search results or a tag list, the
  original hierarchy cannot be assembled, so it cannot be undone. "Copy Flattening Folders" can always
  be undone.
- To pull up the contents **by one level only, without changing names**, use "Lift Folder Contents"
  (`lift-contents`) in the command palette, or the folder's right-click menu. The contents move to the
  parent folder, and the folder that became empty is deleted (it remains in places where it cannot be
  deleted, such as Google Drive, Dropbox, OneDrive, SharePoint, WebDAV, Seafile and MEGA). A
  confirmation always appears before it runs. It can be undone.

### Tolerance for modified times

```toml
[file_operations]
timestamp_tolerance_secs = 2   # if empty, 2. 0 compares strictly
```

USB sticks (FAT / exFAT) and the inside of archives can hold modified times **only in 2-second steps**.
Exchanges with the cloud also round off the sub-second part. As a result, even for exactly the same
file, just going back and forth shifts the time slightly, and **even though the contents are the same,
it shows "newer" every time**.

This setting is a threshold: "if the difference is within this many seconds, treat the times as the
same". The default is 2 seconds, and writing `0` distinguishes even a difference under 1 second.

It applies in the following 3 places.

- "Items newer than the other pane" in **Mark by folder comparison**
- Whether **folder sync** regards something as a difference
- The "(newer)" mark added to the modified-time row of the **overwrite confirmation dialog**

- If you deal with places that shift by 1 hour because of daylight saving time, you can write `3600`.
  The upper limit is 86400 (1 day).
- A difference of exactly the tolerance is "the same time" (with 2 seconds, up to exactly a 2-second
  difference is the same).
- **It does not apply to "keep the newer one" of unattended mode.** Copy / move within the PC is left
  to Windows, and there Windows also compares the times, so the tolerance cannot be passed. If only the
  cloud and connection targets were loosened, the result would change with the kind of destination even
  with the same setting and the same operation, so they are all kept strict.
- **For copy / move between locations in the PC, the overwrite confirmation is the standard Windows
  dialog.** NextFiler does not make that display, so the 3rd effect (the "newer" mark) does not appear.
- What changes is **only the display and the judgment of differences**; what gets overwritten does not
  change.

You can also change it from *File operations > Timestamps* in the Settings dialog.

### Name of the file created by pasting (smart paste)

```toml
[file_operations]
paste_name_format = "clip_%Y%m%d_%H%M%S"   # default
```

When the clipboard has no files and holds only text or an image, "Paste from Clipboard" creates a new
file from it (text becomes `.txt`, an image becomes `.png`). This is the format of that file name (the
part without the extension). Date and time formats such as `%Y` `%m` `%d` `%H` `%M` `%S` can be used.

Example: `paste_name_format = "memo_%Y-%m-%d"` creates `memo_2026-10-18.txt`.

- If the same name already exists, it is kept with a number added, like `memo_2026-10-18 (2).txt`.
- When the format is invalid, when the result cannot be used as a file name (for example, it contains
  `:`), or when it is empty, the default format is used.
- The destination for pasting is limited to folders in the PC.

### Number of clipboard history generations

```toml
[file_operations]
clipboard_history_size = 15   # default
```

The number of generations you can choose from in "Paste from Clipboard History". The target is only
NextFiler's "Copy to Clipboard / cut". Each window keeps its own history, and it is cleared when that
window is closed. With `0`, no history is
taken. The upper limit is 100.

What the feature does and how to call it: [Feature guide](features.md#clipboard-history).

### Not asking when names are the same (unattended mode)

```toml
[file_operations]
unattended = "off"   # "off" (default) / "overwrite" / "skip" / "keep-both" / "newer"
```

If an item with the same name exists at the destination partway through a copy or move, by default
**you are asked each time**. In a copy with many items, you always stop at the first one. Unattended
mode **decides that behavior in advance and runs to the end without showing a confirmation**.

| Value | Behavior |
| --- | --- |
| `"off"` (default) | Asks each time, as before |
| `"overwrite"` | Overwrites without asking |
| `"skip"` | Skips without asking (the one at the destination stays) |
| `"keep-both"` | Keeps both without asking (carries it under another name) |
| `"newer"` | Keeps the one with the newer modified time (overwrites if the source is newer, otherwise skips) |

You can also choose it from *Confirmations > Unattended* in the Settings dialog.

- **When you carry a folder, the contents are merged into the same-named folder at the destination.**
  A folder is not skipped as a whole, or given another name, just because a folder of the same name
  exists. The decision works on **each file with the same name**.
- **Two items you carry together never overwrite each other.** This happens, for example, when you
  pick two files with the same name from different folders in search results. With `"overwrite"` and
  `"skip"` the first one is carried, with `"newer"` the one with the newer modified time. The other
  one stays where it was and appears in the list at the end. `"keep-both"` carries both. If one of
  them already is in the destination folder under that name, it stays there and the others are not
  carried. Folders with the same name are merged into one. If the destination already has that folder
  and the service does not add to existing folders (usually a transfer within one account, and one to
  Google Drive, Box, pCloud or MEGA), the folders are not merged: only the first one is tried, and the
  others are listed. A **move** from Google Drive, OneDrive, SharePoint, Dropbox, WebDAV or MEGA does
  not merge either, because these services cannot remove the folders that would be left empty: the
  first folder is moved whole, and the others stay and are listed.
- **In the confirmation, *Overwrite all* does not cover the items you carry together either.** With the
  cloud, a connection target or an archive, once you have chosen it, an item that would replace an
  earlier one of the same copy / move stays where it was and is listed. If you are asked about such an
  item itself, your answer is carried out. Within the PC, the confirmation is the one of Windows.
- **A file and a folder with the same name are both left as they are.** When you carry a folder to a
  place that has a file of that name, or a file to a place that has a folder of that name (copy /
  move): with `"overwrite"` and `"newer"` nothing is replaced, and the item appears in the list at the
  end as not carried, usually with the reason that an item of the other kind is at the destination.
  `"skip"` skips it, and `"keep-both"` carries it under another name. This also holds inside a folder
  that is merged, and for *Overwrite* in the confirmation. With the cloud and connection targets there
  are these differences:
  - When the files go through the PC (for example from the PC to the cloud), a folder that meets a
    file of its name is listed with the reason under every setting, also under `"keep-both"`.
  - When the service carries the items itself (usually within one account), OneDrive, SharePoint,
    MEGA and Seafile stop the whole operation at such an item with `"overwrite"`. S3 stops for a
    folder too, and puts a file beside the folder of its name. Nothing is replaced there either.
  - On WebDAV, Dropbox, Box, Google Drive and pCloud, a folder that meets a **folder** of its name is
    also left and listed in that case, because these services would delete the existing folder instead
    of merging.
- **Undo (Ctrl+Z) asks regardless of this setting.** If something is in the place being restored to,
  the operation you want to undo had overwritten it, and handling that silently would make the Undo a
  second accident. "Redo (Ctrl+Y)" is a redo of a copy / move, so it follows this setting.
- **It does not apply to folder sync, duplication or extracting archives.** Sync is a separate
  mechanism that shows "what will be overwritten" in a list before running and gets your approval.
- **With `"newer"`, an item whose modified time is unknown is skipped.** The same time is also
  skipped. Since it cannot ask, it has to decide one way or the other, and it chooses the one that
  does not destroy what is at the destination.
- **The name `"keep-both"` adds differs by location.** For copy / move between locations in the PC,
  Windows decides the name (a form like `Memo - Copy.txt`; it changes with the Windows version and
  display language, so no fixed form is written here). When the cloud or a connection target is
  involved, `~1` is added, as in `Memo~1.txt`.
- **In unattended mode, Windows' error screen is not shown either.** Previously, hitting a file that
  another app had open showed a "Folder In Use" screen and stopped there. Unattended mode goes on to
  the end without stopping, and what could not be carried can be checked together in the list below.
  With the default (`"off"`), the error screen appears on the spot as before (because being able to
  choose "Try Again" on the spot is faster).
- A mistyped value (including a difference in case, such as `"Overwrite"`) is read as `"off"`. This is
  so that overwriting does not start without your noticing.
- **To change it just once, you can choose it on the screen where you enter the destination of a copy
  / move.** In single-pane display it always appears, and in dual pane it appears when you set "Confirm
  the destination before copy / move" below to `true`; the "Conflict" choices are lined up there. At
  first the value of this setting is selected, so pressing Enter as it is behaves as before. If you
  choose something else there, **only that copy / move** behaves that way, and the setting does not
  change. The next time, and a redo, go back to the value of this setting.

### Confirm before an operation, and what happens when nothing is marked

```toml
[confirmations]
before_copy = false             # confirm before copy (default false)
before_move = false             # confirm before move (default false)
before_delete = true            # confirm before delete (send to the Recycle Bin) (default true)
before_permanent_delete = true  # confirm before permanent deletion (default true)
ask_transfer_destination = false   # confirm the destination before copy / move (default false)
unmarked_action = "operate"     # "operate" (default) / "mark" / "nothing"
```

Whereas unattended mode is the setting that "reduces confirmations", this is the side that "increases
confirmations". You can also choose it from *Confirmations > Before acting* in the Settings dialog
(only `unmarked_action` is in *Marks > When unmarked*). **All of them default to the behavior as
before.**

#### Confirm before an operation

The two for deletion **already had a confirmation**, so the default is `true`. With `false`, items are
deleted without confirmation. For copy and move the default is `false`, and with `true` it asks, before
starting the transfer, something like `Copy N item(s) to "destination"?`.

- The confirmation for copy / move appears not only for operations from keys and menus but also for
  **drag and drop, paste, transfer to a bookmark, and the operation of gathering the selected items into
  a new folder**. However, only "gather the selected items into a new folder" **asks after creating the
  folder**. If you answer "No", only the empty folder remains.
- **It does not appear for the restoring transfer of Undo (Ctrl+Z).** This is because it is the
  rewinding of an operation you already answered.
- **It does not appear for folder sync.** Sync is a separate mechanism that shows "what will be
  overwritten" in a list before running and gets confirmation. That list is more detailed than "Copy N
  item(s)", so it does not ask twice.
- **Duplication appears only "when you selected several".** When you duplicate one selected item, a
  screen asking for the name appears and you can stop there, so confirmations are not stacked. When you
  select several, the name is not asked, so if the copy confirmation is enabled it asks something like
  "Duplicate N item(s)?".
- **The confirmation when deleting an item in the Recycle Bin, and when emptying the Recycle Bin,
  cannot be turned off.** Windows itself shows it, and the app cannot stop it.
- **Compress and extract have no dedicated item.** Both always show a screen asking "where to put it"
  before running, so that is where the confirmation role is fulfilled (pressing Enter as it is behaves
  as before).

#### Confirm the destination before copy / move

In dual pane, `C` / `M` carry straight to the opposite pane, but when you set this to `true`, a screen
for entering the destination appears first. The input field already contains the opposite folder, so
pressing Enter as it is behaves as before, and rewriting it carries to another place. Esc cancels. In
single-pane display it already asks for the destination, so nothing changes.

This screen also has "Conflict" choices. You can choose, **for that time only**, the behavior when the
same name exists at the destination (ask / overwrite / skip / keep both / keep the newer one). At
first, the setting value of "Unattended mode (what to do when an item has the same name)" is selected.

It applies only to copy / move from keys and menus. It does not appear for drag and drop, paste or
transfer to a bookmark (`Ctrl+K` / `Ctrl+M`). If you want to stop before a drop, use "Ask before a copy starts"
and "Ask before a move starts" above (those also appear for drag and drop).

It is a separate setting from "Ask before a copy starts" and "Ask before a move starts". If you set this and either of those to `true`, a confirmation
also appears after you enter the destination.

You can also choose it from *Confirmations > Before acting* in the Settings dialog.

#### What happens when nothing is marked

This is the behavior when you press a copy or delete key without having checked (marked) anything.

| Value | Behavior |
| --- | --- |
| `"operate"` (default) | Operates on the item at the cursor as it is, as before |
| `"mark"` | Only marks the item at the cursor, without operating. Pressing again runs it |
| `"nothing"` | Does nothing |

You can also choose it from *Marks > When unmarked* in the Settings dialog.

- It applies to **operations performed on marked items** (copy, move, delete, compress, extract, batch
  rename, changing attributes or dates and times, and so on). **Operations that look at "the one item at
  the cursor", such as open, edit and show information, do not change.**
- **It also has no effect on operations that target the folder selected in the folder tree on the left**
  (because the tree has no "marks"). However, duplicate, split, join, change attributes, change
  dates and times, lift folder contents and unblock keep their target in the list on the right even
  when the tree is selected, so it applies to these. Extract does the same only while the list shows
  the inside of an archive.
- When the cursor is on `..` (the row that goes back up), no mark is placed even with `"mark"`.

### Check together at the end what was not carried

When a copy or move finishes, **if there is even one skipped item or one that could not be carried, a
list appears** (if there is none, nothing appears). Because unattended mode does not stop to ask, it
would be a problem if you could not check afterward what was not carried, so the two are prepared as a
pair. **This list also appears when not in unattended mode** — items for which you chose "Skip" on the
confirmation screen are listed in the same way.

The list shows "Name / Location / Reason". The reason is one of these:

| Reason | Meaning |
| --- | --- |
| "Skipped" | Not carried, as decided. If the cause is another item you carried together, an explanation is attached |
| "Failed" | Tried to carry but could not; an explanation from Windows is attached |
| "Unknown" | It could not be determined whether it was carried |
| "Not attempted" | Not tried, because the transfer stopped at an earlier failure |
| "Verification mismatch" | Carried, but the contents did not match in [verification](#verify-contents-after-copying-verification) |
| "Could not verify" | Carried, but could not be read back to verify |
| "Not verified (server-side copy)" | Copied inside the cloud, so it could not be verified |

For a move, the three verification reasons say "(source kept)" instead, as in "Verification mismatch
(source kept)", because the source of such an item is not deleted.

Check the items you want to carry again and press "Retry", and only those are carried to the same
place again. Items of any reason, "Not attempted" included, can be checked.

- **On a retry, the unattended-mode setting is not used.** With the same setting they would just be
  skipped again for the same reason, so it goes back to asking each time. Carrying again means "this
  time I want to decide one by one".
- **When only one item inside a folder was not carried, that file appears in the list.** On a retry, it
  is carried to the same hierarchy as the original (`destination\folder name\...`).
- **Not seeing the list is not a guarantee that "everything was carried".** For ways of carrying where
  the result of each item is not known, such as a copy that completes only within the cloud, the list
  does not appear. When it did not go well, you are notified with an error as before.
- **If a failure occurs while carrying files to or from the cloud or a connection target, the whole
  thing stops there.** So there is only one "Failed" in the list, and the items after it are listed as
  "Not attempted", so that you can retry them together with the failed one. When the transfer stopped
  before a group of items started, the list can hold "Not attempted" rows only.

### Automatic refresh (watching folders)

The folder being shown is watched automatically, and when another app creates or deletes a file, it is
reflected in the list. **The defaults are fine.** Adjust only if there is a place where it does not
work well.

```toml
[watch]
debounce_ms = 300         # time over which changes are batched (ms). 10 to 10000. default 150
max_items = 200000        # no automatic refresh for folders with at least this many items. 0 or omitted = no limit
excludes = ['\\unstable-server\share', 'Z:\*']   # folders not to watch
on_folder_gone = "ancestor"   # "ancestor" (default) / "close-tab". when the folder being shown disappears
```

- **`debounce_ms`** … While changes keep coming, it waits and reflects them only once after things
  settle. In a place where a large number of files are created at once, making it longer reduces the
  number of refreshes.
- **`max_items`** … Stops automatic refresh in a folder with a very large number of items. While it is
  stopped you can still refresh manually with `F5`.
- **`excludes`** … Write places you do not want to watch, such as a file server that responds
  unreliably. `*` and `?` can be used. **The written folder and everything under it** are excluded. To
  leave out a whole server, write `'\\server\*'`. Enclose paths in `' '` (single quotes) — with `" "`,
  `\` takes a special meaning and the whole configuration file becomes unreadable.
- **`on_folder_gone`** … The behavior when the folder shown in a tab disappears (for example, it was
  deleted by another app). `"ancestor"` (default) moves to the nearest parent folder. `"close-tab"`
  closes the tab that was showing that folder (a notice appears. The last tab remaining in that pane is
  not closed; it moves to the nearest parent folder instead). An unknown spelling is read as
  `"ancestor"`.

You can also change it from *View > Auto Update* in the Settings dialog (`on_folder_gone` is the check
box "Close the tab when the folder it shows is gone").

**When you want to stop it temporarily** (for example, while copying a large number of files), use
"Pause Auto Update" in the View menu without changing the settings. While it is stopped, the status bar
shows "Auto update paused". Choosing it again takes in the changes made while it was stopped all at
once and resumes. This switch is **not saved**, so the next time you start, automatic refresh is back
in effect.

### How icons are obtained

By default, the icons in the list and the tree are decided by looking at the file itself. On a network
drive or a file server, getting one icon can take several seconds (measured at 2.9 seconds on the
developer's NAS; from the second time for the same file, it is 7 milliseconds). If antivirus software
or a shell extension gets in the way, even a local drive can be slow. **The defaults are fine.** Adjust
only if there is a place that makes you wait.

```toml
[icons]
mode = "network-simple"              # "normal" (default) / "network-simple" / "simple"
simple_extensions = ["exe", "dll"]   # extensions to always use simple icons for
timeout_ms = 800                     # beyond this time, that drive or share uses simple icons from then on
```

- **`mode`** … `"normal"` looks at the file itself (the default). `"network-simple"` uses simple icons
  only for network paths. `"simple"` always uses simple icons.
- **`simple_extensions`** … Uses simple icons only for those extensions. You can write either `exe` or
  `.exe`. It has no effect on folders.
- **`timeout_ms`** … If getting one icon takes longer than this time, the icons of that drive or share
  switch to simple from then on. 50 to 60000 ms. `0` or omitted disables it. The switch takes effect
  **from the next one** (a retrieval that has already started cannot be stopped partway). This record
  lasts until you quit the app, and the next time you start it begins with normal again.

**"Simple" is a method that decides the icon only from the name's extension and the file attributes.**
It does not read the contents of the file, so it does not make you wait. In exchange, overlays such as
the shortcut arrow are not added, and an executable gets a common icon instead of its embedded icon.

You can also change it from *View > Icons* in the Settings dialog. When you change it, the icons of the
tree and the list are fetched again on the spot.

### Not being kept waiting by a file server that cannot be reached

If a file server or NAS is powered off or off the network, Windows can wait 20 seconds or more trying
to open that share. Before opening a share, NextFiler briefly queries the server, and if there is no
response it immediately reports "Cannot reach server ... (no response)". **The defaults are fine.**

```toml
[network]
reachability_timeout_ms = 2500   # time to wait for a response (ms). 0 = do not query
```

- You can specify a value in the range 100 to 10000 ms. **Do not make it shorter than 2000.** A server
  that is running but does not offer shares can be judged unreachable.
- With `0`, no query is made and it waits for Windows' decision, as before.
- For a server judged unreachable once, the query is skipped for 10 seconds, and for a server
  judged "can connect", for 30 seconds.
- Remote Desktop drives (`\\tsclient`), WSL (`\\wsl$`) and WebDAV (`\\server@SSL\...` and
  `\\server\DavWWWRoot\...`) are not subject to the query.
- **If a place that is opened with any other spelling without going through the usual share port (TCP
  445)** — WebDAV over the internet, SMB over QUIC, an old device that has only NetBIOS (port 139) —
  is judged unreachable, set it to `0`.

There is no dedicated item; you can edit it in *Advanced > All Settings*.

### Conversion format when copying Google Docs and the like

Google Docs, Sheets, Slides and Drawings exist only on Drive, so when you copy them to another place,
they are converted to the chosen format and written out.

```toml
[google_drive]
export_document     = "docx"   # docx | odt | rtf | pdf | txt | epub | md
export_spreadsheet  = "xlsx"   # xlsx | ods | pdf | csv | tsv
export_presentation = "pptx"   # pptx | odp | pdf | txt
export_drawing      = "png"    # png | pdf | jpg | svg
```

- A value is spelled the same as the extension. Items you do not write, and unknown spellings, become
  the defaults shown in the example (`docx` / `xlsx` / `pptx` / `png`).
- For `csv` / `tsv`, only the first sheet is written out.
- Export of Google Docs and the like is limited to 10 MB. Items over that cannot be copied (open them in
  a browser and download).

You can also choose it from *Network > Google Drive* in the Settings dialog.

### Dimming the pane that is not being operated

When you work in dual pane, this makes it easier to see which one is the target of operations. **The
default is off.**

```toml
[panes]
dim_inactive = true       # dim it
inactive_opacity = 80     # strength (%). range 50 to 100. 100 is the same as not dimming
```

Whether to dim can be switched in *View > File list* in the Settings dialog. The strength
(`inactive_opacity`) has no dedicated item; you can edit it in *Advanced > All Settings*.

### Painting list rows in alternating colors

In details view, this lays a light band on the 2nd, 4th ... rows so that long rows are easier to follow
with the eye. **The default is off.** You can also switch it from *View > File list* in the Settings
dialog.

```toml
[theme]
alternating_rows = true               # lay a band on every other row
alternating_row_light = "#F0F0F0"     # band color for the light color scheme
alternating_row_dark  = "#353535"     # band color for the dark color scheme
```

If you do not write colors, they are decided automatically to suit the color scheme (slightly darker for
the light scheme, slightly lighter for the dark scheme). The color adjustment (`alternating_row_light` /
`alternating_row_dark`) has no dedicated item; you can edit it in *Advanced > All Settings*.

The band appears **only in details view**. It does not appear in grid view or in the tree. Under high
contrast display, no band is laid regardless of this setting.

### Coloring by extension

This changes the text color of the **name** in the list for each kind of file. It is enabled by default.

```toml
[file_colors]
enabled = true                  # color by kind
dim_hidden = true               # show hidden files dimmed
warn_suspicious_names = true    # use the warning color for names suspected of spoofing
suspicious_light = "#A3006E"    # warning color for the light color scheme
suspicious_dark  = "#FF82D1"    # warning color for the dark color scheme

[file_colors.light]           # colors for the light color scheme
executable = "#B3261E"
archive    = "#7A3E9D"

[file_colors.dark]            # colors for the dark color scheme
executable = "#FF8A80"
archive    = "#D9A6F2"
```

There are 6 kind names: `executable` (executable files) / `archive` (archives) / `image` (images) /
`video` (videos) / `audio` (audio) / `document` (documents). Only the kinds you write replace the
default colors. A line with an unknown kind name is ignored, and a color that cannot be read leaves
that kind in its default color.

`enabled` / `dim_hidden` / `warn_suspicious_names` each work separately. Even if you stop coloring, the
setting that shows hidden files dimmed and the warning color described next remain. The date coloring
and the attribute coloring described later also work separately from these.

### Warning for names suspected of spoofing

A file name made to look as if it had a different extension is shown in the warning color, **taking
priority over** the color for its kind. It is enabled by default. Because this display is meant to
prevent running something by mistake in the Downloads folder, it remains even if you turn off `enabled`
above.

It picks up the following 3.

- **A name containing a control character that reverses the order of characters.** If you put, after
  `photo`, an invisible character that instructs reversal, and then write `gnp.exe`, the list makes it
  look like an image file while it is really an `.exe` (the character itself is omitted here, because
  putting the real thing in this document would reverse this very line). For this kind alone, it does
  not just add color but **fixes the display itself** — see "Making invisible characters visible" below.
- **A name with 4 or more spaces just before the extension.** In a name such as
  `document.txt          .exe`, it is a trick that pushes the real extension outside the right edge of
  the list. Full-width spaces are picked up in the same way.
- **A name where an executable extension follows a harmless extension.** Besides `invoice.pdf.exe`,
  shortcuts and scripts are also covered (`invoice.pdf.lnk` / `report.pdf.js` / `photo.jpg.hta` and the
  like). `invoice.pdf .exe`, with a space between the extensions, is picked up in the same way.

An ordinary double extension such as `setup.v1.exe` with a version number in it, or `data.tar.gz`, is
not warned about. A name with only a few spaces, such as `my file .txt`, is also excluded.

In a folder that holds source code, generated files such as `bundle.html.js` may show the warning color.
`.js` is often used for spoofing, so it errs on the side of warning rather than missing one. Even with
the warning color, no operation is blocked at all (only the color of the name changes). If it bothers
you, you can turn it off with `warn_suspicious_names = false`.

To change the warning color, write `suspicious_light` / `suspicious_dark`. The default color is a
magenta that cannot be mistaken for any of the 6 colors by kind. Under high contrast display, no color
is applied regardless of this setting.

### Making invisible characters visible

For the first one above — **the control character that reverses the order of characters** — adding color
is not enough. Color only says "this name is suspicious", and the reversal itself is still left on the
screen. So NextFiler **expands** this kind of character in a name into a **visible spelling** such as
`<U+202E>` when displaying it. A file whose real name is "`photo` + reversal instruction + `gnp.exe`"
is lined up as `photo<U+202E>gnp.exe`, and the real extension `.exe` can be seen at the end (without
expanding, it would read as `photoexe.png`).

The reason it is expanded into a spelling instead of being removed is that removing it would **silently
make the displayed name differ from the actual name**. Showing "something is buried here" is safer than
leaving a file that cannot be found even when you type it as it appears.

It is expanded in the following places.

- The file list (details view, grid view) and group headings
- The folder tree on the left
- Tab titles and the breadcrumbs (folder names)
- Cards on the Home screen (recent files, drives)
- Info tips shown when the mouse is over something, and the heading of the Preview Pane
- The Type column (the extension shown there)
- Overwrite confirmations, delete confirmations, and copy / move confirmations, and the confirmation of
  deleting by filter
- The operation names in the progress dialog and the targets in the job list (including the mask of a
  transfer that uses a held filter), the job history and the operation log
- The notice shown when a tab is closed because its folder disappeared
- The mask shown with a folder size in the status bar
- The name passed to screen readers (the same spelling as what is visible on screen)

Conversely, **it is not expanded where you edit a name**. The actual name goes as it is into the F2
rename field and the address bar, so there is no risk of confirming the expanded spelling by mistake.
Filtering, and copy / move, also look at the actual name. The **contents** of a file shown in the
Preview Pane are also excluded, and documents in Arabic or Hebrew are displayed correctly as they are.

For **displays that only show a name after an operation has started**, such as the name of the file
being processed in the progress dialog, the title of Properties and the list of the transfer report,
the actual name is shown as it is for now (because nothing
is decided to run or delete there). Whether to expand is based on the **screens where a decision is
made**, such as opening, deleting or overwriting a file.

### Coloring by how recent the modified time is

Based on the time elapsed since the last update, this changes the text color of the **"Modified"
column**. Newer ones are warmer and older ones are cooler, so you can see at a glance the files you
touched recently. **The default is off.**

```toml
[file_colors]
age_colors = true             # use coloring by modified time

[file_colors.age_light]       # colors for the light color scheme
day   = "#C43E00"             # within 24 hours
week  = "#8A6A00"             # within 7 days
month = "#1A6E5E"             # within 30 days
older = "#5B6270"             # older than that

[file_colors.age_dark]        # colors for the dark color scheme
day   = "#FF9E6B"
week  = "#E0C060"
month = "#66D6BC"
older = "#A8B0BE"
```

It is off by default because this coloring is applied to **every row** (every file has a "time since it
was last updated"). Turning it on by default would change the look of the whole list, so it is left for
those who want it to turn on themselves.

The boundary times (24 hours / 7 days / 30 days) cannot be changed. Colors can be rewritten band by
band. A line with an unknown band name is ignored, and a color that cannot be read leaves that band
in its default color.

It is a **separate column** from the name color (coloring by kind and the warning color), so you can use
both at once. `age_colors` works separately from `enabled`, so you can also use only this one while
leaving coloring by kind turned off.

The color appears **only in the "Modified" column of details view**. To show the same colors in the
"Created" column, turn on the next setting separately. Grid view has no such column, so nothing
appears. It is also not applied to files whose modified time is unknown (those whose column is `----`)
or to `..`. Under high contrast display, no color is applied regardless of this setting.

Note that colors switch when that row is redrawn. Even if the date changes while the window is left
open, the colors do not change on their own at that moment.

### Coloring by how recent the created time is

The same bands and the same colors are also shown in the **"Created" column**. **The default is
off.**

```toml
[file_colors]
created_age_colors = true     # use coloring by created time
```

The colors **share** `[file_colors.age_light]` / `[file_colors.age_dark]` above with the "Modified"
column. This is because if the same "within 24 hours" had a different color in each column, the meaning
of the colors could not be read.

The switch is separate from the "Modified" column. You can use just one, or both (it is normal for
the modified and created bands of the same row to differ, so each column gets its own color).

The "Created" column is not shown by default, so until you show the column, turning it on does not
change the look (you can show it from the right-click menu of the column header). In places that have no
created time (S3, Seafile, SFTP / FTP, inside archives, Dropbox), the column stays `----` and no color
is applied.

### Coloring by attribute

The **name** of an item that has an attribute such as read-only or system is shown in a dedicated color.
**The default is off.**

```toml
[file_colors]
attribute_colors = true       # use coloring by attribute
```

When enabled, **read-only** and **system** items are shown in the same color (yellow-green). It
**takes priority over** coloring by kind (the priority order is spoofed-name warning > attribute >
coloring by kind). Unlike coloring by kind, **it also applies to folders** — for a system folder or a
hidden folder, the attribute itself carries meaning.

However, **"read-only" alone is not applied to folders**. Windows does not use this mark on a folder to
mean "read-only"; it uses it as a **marker of a "folder with a customized view"** (counted on the
developer's PC, 13 of the 62 directly under the user folder — Desktop, Documents, Downloads, Pictures,
OneDrive and so on — had this mark). If it were applied, the frequently opened folders would nearly all
be colored, and the color would convey nothing. A file's "read-only" means what it says, so it is
applied to files.

To decide the attributes and colors yourself, write rules. They are matched **from the top, and the
color of the first rule that matches** is used.

```toml
[[file_colors.attribute_rules]]
attr  = "readonly"
light = "#467800"
dark  = "#A5D364"

[[file_colors.attribute_rules]]
attr  = "system"
light = "#467800"
dark  = "#A5D364"
```

`attr` can be one of 6: `readonly` (read-only) / `hidden` (hidden) / `system` (system) / `archive`
(archive attribute) / `compressed` (NTFS compression) / `encrypted` (NTFS encryption). The `archive`
here is the "archive attribute", which is different from the `archive` (archives) written in coloring by
kind.

If you **write even one rule, it replaces the default of the two above (read-only and system) as a
whole**. You cannot add just one line (because the order has meaning). A rule without colors gets the
default color, and so does a rule whose color cannot be read (the rule itself still applies). Only a
rule without an attribute, or with an unknown attribute name, is ignored.

By default read-only and system have the same color because there are no colors left that can be used
for a name. The hues are already filled by the 6 colors by kind and the warning color, and only one
color can be taken that can be told apart from all of them. If you want to separate them by attribute,
write a color for each rule, as above.

Hidden files are not in the default rules because there is already a setting that shows them dimmed
(`dim_hidden`) (if you write it in a rule, a color can be applied too. The dimmed display and the color
work at the same time). The archive attribute is not in the defaults either, because most files have it.

In places that have no attributes (the cloud, inside archives, SFTP / FTP), no color is applied. Under
high contrast display, no color is applied regardless of this setting. `attribute_colors` works
separately from `enabled`.

### Status badges

A small circle showing the file's state is overlaid on the corner of the icon in the list. For now it
shows the state of folders managed with Git (changed / added / deleted / conflicted / untracked). It is
enabled by default.

```toml
[overlays]
enabled = true
```

When turned off, not only do the badges disappear, but the state is no longer checked at all.

### File tags

You can attach colored tags to files and folders. It is enabled by default.

```toml
[tags]
enabled = true
```

The tags themselves are saved not in `config.toml` but in `tags.toml` next to it (they are kept separate
so that you do not lose the tags even if the settings go back to the defaults). You create, rename,
recolor and delete tags from right-click on an item > "Tags" > "Manage Tags...".

You attach and remove them from the "Tags" submenu. **Up to the first 9 tags, in the order they were
registered, get a number in front of their names.** While the menu is open, press that number key and
the tag is attached or removed on the spot (press `1` for the 1st tag). If you mark several files and
then open it, you can attach or remove for all of them at once — pressing a tag that all the selected
files have removes it, and otherwise it is attached to all. With "Remove All Tags" you can clear the
tags of the selected files at once.

If you want to bring up almost the same popup without the mouse (everything but "Sweep Missing
Assignments..."), type `tag-items` in the command palette (`:`),
or assign it to any key in `[keybindings]` of `config.toml`
([Keyboard shortcuts](keyboard.md#operations-with-no-default-key)).

The tree on the left shows a "Tags" section. When you select a tag, the items with that tag line up in
one list across folders and drives (local and cloud are mixed in the same list). The place where each
one is kept is shown in the "Location" column: for local ones, `C:\work\docs`, and for connection
targets and the cloud, the same form as the address bar (such as
`sftp://alice@example.com:22/home/alice`). From this list you can open files and copy / move them to the
opposite pane. You can also compress (`P`), but only when the selected items are all in the same
folder, and the archive is created in that folder (items on connection targets and the cloud cannot be
compressed). For a row that is an archive you can also extract (`U`). The initial value on the screen
that asks for the extraction destination is the folder where that archive is kept (as with compressing,
archives on connection targets and the cloud cannot be extracted).

When you want to gather files scattered about only for the work at hand, select them and use "Tags" >
"Group into New Temporary Tag" (`new-temporary-tag` in the palette). A **temporary tag** with a name
such as `Work set 1` is created and can be opened as one list from the "Tags" section of the tree. A
temporary tag is not saved in `tags.toml`, and **disappears when you quit the app**. In the tree and
menus, "(temporary)" is added to its name, so you can tell it apart from an ordinary tag. If you decide
you want to keep it, clear the check "Temporary (discarded on exit)" in "Manage Tags..." and press
"Update", and it becomes an ordinary tag.

For Google Drive and Box items, the "Location" column is filled in by asking the service. These
services identify files by ID, not by "where they are", so the location needs a query for each item.
It stays blank when that query fails, for a Google Drive item that is only in "Shared with me" (not
in any folder of yours), and for an item in the Box trash.

Tags follow the item itself. Even if you move, rename or copy it, the tag does not come off, and if you
move a folder, the tags of the files inside follow along together. If you restore with Undo, the tags are
restored too. If it was only sent to the Recycle Bin, the tag remains, so if you restore it, it is
attached as it was (when it is permanently deleted, it is dropped).

Changes made by deleting or moving files outside the app (in Explorer and so on) cannot be followed.
What has accumulated can be dropped with "Tags" > "Sweep Missing Assignments..." (it runs after you
confirm the count). Items on drives that are not connected, or on cloud services you are not signed in
to, cannot be checked, so they are excluded.

In a search with `S`, you can write something like `tag:work` to narrow by tag under the current
folder. Listing with a comma means "any" (`tag:work,read-later`), and repeating `tag:` means "all"
(`tag:work tag:important`). It can be combined with `type:` and `after:`.

Turning it off does not erase the tags; the display just stops. The "Tags" section of the tree also
stops appearing as soon as you press "OK" or "Apply" in the Settings dialog (and comes back when you
turn it on).

What the feature does and how to call it: [Feature guide](features.md#tagging-files).

#### Attaching automatically to what matches a condition

With "Tags" > "Auto-Tagging Rules...", you can automatically attach a tag to items that match a name or
a condition. One rule is a set of "Tag to apply", "Condition (e.g. ...)" and "Location (this folder and
below)", and the condition is
written the same way as in search.

| How to write | Meaning |
| --- | --- |
| `*.bak` | Names that end in `.bak` (`*` and `?` can be used) |
| `*.jpg;*.png` | Those that match either one (separate with `;`) |
| `report` | Names that contain "report" (if you do not use `*` or `?`, it is a substring match) |
| `m/^img\d+/` | Specify with a regular expression (enclose in `m/` and `/`. It matches if what you wrote is contained anywhere; write `^` if you want to anchor it to the start) |
| `type:image` | Image files (you can also write it by extension, like `type:pdf`) |
| `after:2026-01-01` | Those modified on or after that day |
| `before:2026-01-01` | Those modified before that day (combined with `after:` it becomes a period) |
| `size:>10MB` | Those over 10MB (`>=` `<` `<=` and ranges such as `1MB..100MB` can also be written. It does not match folders) |
| `attr:hidden` | Hidden files (`readonly` = read-only and `system` = system files can also be specified. Separating with a comma means "any", and repeating `attr:` means "all") |

The way of writing is the same as for filtering (`/`) and marking in bulk by pattern. You can also write
`width:>1920` (width), `height:`, `taken:2024` (date taken), `title:`, `artist:`, `album:` and `pages:`
(page count), which narrow by information about photos and songs. Because these require opening and
reading each file, when you open a folder that falls within the rule's "location", only the files that
match the rule's other conditions (such as `*.jpg`) are read in the background, and the tags are
attached all at once when reading finishes (they are not attached until the reading is done). In
places where the file itself is not at hand, such as the cloud or SFTP, nothing matches these
conditions.

Putting a name condition and conditions with a key (`type:`, `size:` and so on) side by side with
spaces means "satisfy all" (`*.bak size:>1MB`). Words without a key are not separate conditions: they
are joined, spaces included, into one name pattern (to match any of several names, write them as
patterns with `*` or `?` separated by `;`, as in `*.bak;*.tmp`; without `*` or `?`, `;` is not a
separator). If the same key is written twice, only the last one counts, except `attr:`. If you write a
"location", only what is under that folder is targeted. If it is empty, it applies everywhere. If you
clear the check, you can stop just that rule without deleting its condition.

A tag attached automatically is **only judged and shown on the spot**, and does not remain as a record
attached to the file. So it differs from a tag you attached by hand in the following 2 points.

- When you fix or stop a rule, they all disappear on the spot (no cleanup is needed).
- They **do not appear** in the list reached from "Tags" in the tree on the left (because it is unclear
  where to look). If you use `tag:` in a search with `S`, you can search for them under that folder.

What matches the condition cannot be removed, so in the menu the check stays on and cannot be pressed
(because pressing would not change the appearance). If you want to remove it, fix the rule. If you want
to drop only what you attached by hand, you can use "Remove All Tags".

Note that `content:`, which narrows by file contents, `empty:`, which matches only empty folders,
`tag:`, which refers to tags themselves, and `in:` / `exclude:`, which narrow the place (use the
rule's "Location" instead), cannot be used in auto-tagging rules. If you write them, they are removed
from the condition.

### Editing app (editor)

This specifies the editor opened with the `E` key. If not written, it follows the Windows association
(the edit verb).

```toml
[editor]
command = '"C:\Program Files\Microsoft VS Code\Code.exe" -n'
multiple = "together"
confirm_threshold = 10
```

- How `command` is written is exactly the same as for the viewer below. It is **the first part of a
  command line**, and the path of the file to open is appended to the end, in quotation marks, at run
  time. Arguments can be added. For an executable whose path contains spaces, enclose it in `"`
  yourself (if you choose it with "Browse...", it is enclosed automatically).
- `multiple` is the behavior when you press `E` while several files are selected with checks.

  | Value | Behavior |
  | --- | --- |
  | `"focused"` (default) | Opens only the one item at the cursor row |
  | `"together"` | Opens all the checked ones in one go (they line up in tabs) |
  | `"separate"` | Opens all the checked ones separately, one at a time |

  `"together"` works only when `command` is specified. When it is not specified, it behaves the same as
  `"separate"` (because a Windows association can receive only one file at a time).
- `confirm_threshold` is the number "at or above which a confirmation appears when opening that many".
  The default is 10, and writing `0` means no confirmation.
- You can also specify it from *External apps > Editor* in the Settings dialog.

The view-only app (`V`) does not support multiple selection, because it is a tool for looking at one
file.

### Diff tool

"Compare with Diff Tool" (in the *Tools* menu, or `compare-files` in the command palette) specifies the
external tool that receives 2 files (or 2 folders).

```toml
[diff]
command = '"C:\Program Files\WinMerge\WinMergeU.exe" /u /e'
```

- If not written, **WinMerge is detected automatically** (`WinMergeU.exe` in Program Files and the
  like). If found, it is started with `/u` added. Write it only when you use something other than
  WinMerge or want to add other options.
- How `command` is written is exactly the same as for the editor and the viewer, and it is **the first
  part of a command line**. The 2 paths to compare are appended to the end, in quotation marks, in the
  order left, right. Arguments can be added. For an executable whose path contains spaces, enclose it
  in `"` yourself (if you choose it with "Browse...", it is enclosed automatically).
- Example (Beyond Compare): `command = '"C:\Program Files\Beyond Compare 5\BComp.exe"'`
- Example (VS Code): `command = '"C:\Program Files\Microsoft VS Code\Code.exe" --diff'`
- **What is compared**: If exactly 2 items are marked in the active pane, those 2. Otherwise, the cursor
  items of the left and right panes (or, in a pane, the one marked item if only one is marked) are
  compared. Left is the pane on the left of the screen. A combination of a file and a folder cannot be
  compared, and comparing folders is possible only between local ones. With 3 or more items marked in
  the active pane, or 2 or more in the other pane, nothing is compared and a notice says so. In
  single-pane view, only exactly 2 marked items can be compared.
- **Files in the cloud, SFTP and inside archives** can also be compared. They are first fetched into a
  temporary folder (`%TEMP%\nextfiler-diff`) and then passed to the diff tool (progress is shown while
  fetching, and you can cancel partway). The fetched files are **read-only** — because even if you edit
  and save in the diff tool, it does not go back to the original file (WinMerge shows a warning when you
  try to save). NextFiler deletes temporary files more than 24 hours old at startup and at the next
  comparison that involves such a file (a comparison between files on this PC does not delete them).
  If fetching fails or is canceled, or the tool cannot be started, that comparison's temporary files
  are deleted at once.
- There is no default key. Run it from the menu or the command palette, or assign it in `[keybindings]`.
- You can also specify it from *External apps > Diff tool* in the Settings dialog.

### Viewing app (viewer)

This registers the app opened with the `V` key. It is decided only inside NextFiler, independent of the
association.

```toml
[viewer]
command = '"C:\Program Files\Notepad++\notepad++.exe" -multiInst'
```

- The value is **the first part of a command line**. The path of the file to open is appended to the
  end, in quotation marks, at run time, so do not write it here.
- Arguments can be added.
- **For an executable whose path contains spaces, enclose it in `"` yourself.** If you choose it with
  "Browse..." in the Settings dialog, it is enclosed automatically when necessary.

#### Changing the app by extension

You can do things like "a feature-rich text viewer for huge logs, a hex editor for binaries, an image
viewer for images" with the single `V` key.

```toml
[[viewer.rules]]
patterns = "*.log;*.txt"
command = '"C:\tools\largefileviewer.exe" -readonly'

[[viewer.rules]]
patterns = "*.bin;*.dat"
command = '"C:\tools\hexedit.exe"'
```

- **Rows are checked from the top in the order written, and the app of the first row that matches
  opens it.** If none match, it opens with `[viewer] command` above.
- The way to write the target file names is **the same as the name part of the instant filter (`/`)**
  (conditions such as `size:` cannot be written).
  - A pattern that contains `*` or `?` is a specification against the **whole** file name (`*.log`
    matches only those whose extension is log). Only in this form can you write several, separated by
    `;`.
  - A pattern without them is searched for as written, as **part** of the name. Writing `log` also
    matches `catalog.txt`, so write `*.log` if you want it to apply to the extension only.
  - **Writing items side by side with `;` without using `*` or `?`, as in `log;txt`, does not work as a
    separator** (it searches for the sequence `log;txt`, which matches no file). Write
    `*.log;*.txt`.
  - If you enclose it in `m/` and `/`, as in `m/^img\d+/`, you can specify it with a regular
    expression.
- How `command` is written is the same as above (first part only, arguments can be added, enclose a
  path with spaces in `"`).
- **If you write 2 or more apps in the same row, pressing `V` shows a menu to choose which one to open
  with.** List the 2nd and later in `commands` (the way of writing is the same as for
  [Open with](#open-with-assignment-by-extension)).

  ```toml
  [[viewer.rules]]
  patterns = "*.bin;*.dat"
  command = '"C:\tools\hexedit.exe"'
  commands = ['"C:\tools\binviewer.exe"']
  ```

- You can also add, edit and reorder from *External apps > Viewer* in the Settings dialog. The order is
  the order of matching, as it is.

For the conditions under which `V` does not work, see
[Troubleshooting](troubleshooting.md#the-viewer-does-not-open-with-the-v-key).

### Open with (assignment by extension)

You can decide, per file name, the app used when you open a file with `Enter`, a double-click or the
`X` key. **It does not change the Windows association.** Only when there is a matching row does it open
with that app, and otherwise it opens with the association as before.

```toml
[[open_rules]]
patterns = "*.md;*.markdown"
command = '"C:\tools\marktext.exe"'

[[open_rules]]
patterns = "*.log;*.txt"
command = '"C:\tools\largefileviewer.exe" -readonly'
```

- **Rows are checked from the top in the order written, and the app of the first row that matches
  opens it.** If none match, it opens with the Windows association.
- **If you write 2 or more apps in the same row, a menu to choose which one to open with appears when
  opening.** List the 2nd and later in `commands`.

  ```toml
  [[open_rules]]
  patterns = "*.md;*.markdown"
  command = '"C:\tools\marktext.exe"'
  commands = ['"C:\Program Files\Microsoft VS Code\Code.exe"', 'notepad.exe']
  ```

  The menu lines up in the order written, and the first 9 can also be chosen with number keys. If you
  close it with `Esc`, nothing is launched. You can also make it from the Settings dialog — the
  "Applications to launch" field takes **one per line**, and if you write 2 or more lines the menu
  appears (an app chosen with "Browse..." is added to the last line).
- **Writing the same pattern in separate rows does not bring up a menu.** Only the first row matches.
  Write the apps you want to choose from **together in the same row**.
- The way to write the target file names is exactly the same as for the
  [viewer](#changing-the-app-by-extension) (if it contains `*` or `?` it is a specification against the
  whole name and several can be written with `;`; if not, it is part of the name; if enclosed in `m/…/`,
  it is a regular expression).
- `command` is **the first part of a command line**. The path of the file to open is appended to the
  end, in quotation marks, at run time, so do not write it here. Arguments can be added. For an
  executable whose path contains spaces, enclose it in `"` yourself (if you choose it with "Browse...",
  it is enclosed automatically).
- You can also add, edit and reorder from *External apps > Open with* in the Settings dialog. The order
  is the order of matching, as it is.
- **An archive file (such as a zip) is opened with these rules only with `X`.** `Enter` and a
  double-click (and "Open" in the right-click menu) go inside the archive.
- **It does not apply to items that are not on this PC or a network share.** This is because there is
  no Windows path that can be handed to an external app:
  - Items in cloud storage, WebDAV and Seafile open in a browser (Office documents in Office).
  - Items inside archives and on SFTP, FTP, S3, MEGA and portable devices are fetched as a read-only
    copy into a temporary folder and opened with the Windows association.
  - Items in the Recycle Bin cannot be opened; restore them first.
- **A shortcut (`.lnk`) on this PC is matched by the shortcut's own name.** If the link target is a
  folder, it moves to that folder, but a shortcut pointing to a file is handed to Windows as the
  shortcut (if not, the arguments and working folder set on the shortcut would be lost). That means
  that even if you write a `*.md` row, a shortcut to `report.md` opens with the association. If you
  want to assign shortcuts themselves, write `*.lnk`. A shortcut stored in the cloud or on SFTP and the
  like that points to a file on this PC or a network share is different: it is matched by the name of
  the target file, and the target is opened (without the shortcut's arguments and working folder).

The `V` key ([Viewing app](#viewing-app-viewer)) and the `E` key ([Editing app](#editing-app-editor)) are
separate settings. You can use different apps depending on which key you open the same file with.

### Registering external commands

When you press `Ctrl+U`, the list of external commands registered here appears. They line up as written.

```toml
[[user_commands]]
name = "Compare"
alias = "win-merge"
program = 'C:\Program Files\WinMerge\WinMergeU.exe'
args = "$D $O"

[[user_commands]]
name = "Open in editor"
program = "notepad.exe"
args = "$MF"
working_dir = "$D"
context_menus = ["item", "tree"]

[[user_commands]]
name = "Open image"
program = 'C:\tools\imageviewer.exe'
args = "$F"
patterns = "*.png;*.jpg"
```

Replacement characters you can write in arguments:

| How to write | What it is replaced with |
| :--- | --- |
| `$F` | The full path of the item at the cursor |
| `$N` | The name of the item at the cursor |
| `$D` | The folder now open |
| `$O` | The folder of the opposite pane |
| `$MF` | All marked items (expands into as many arguments as there are items) |
| `$OF` | The full path of the item at the cursor in the opposite pane |
| `$OC` | The name of the item at the cursor in the opposite pane |
| `$OX` | The name of the item at the cursor in the opposite pane (without the extension) |
| `$MO` | All items marked in the opposite pane |
| `$I` | Shows an input field at run time, and what you type |
| `$~` | The folder where NextFiler itself (`nextfiler.exe`) is |
| `$$` | `$` itself |
| `%NAME%` | The value of an environment variable (example: `%USERPROFILE%`) |

- To compare files selected in the left and right panes, write something like `args = "$F $OF"`. Items of
  the opposite pane (`$OF` / `$OC` / `$OX` / `$MO`) can be used only when two panes are shown.
- A registration that contains `$I` shows an input field every time it runs (at first it contains the
  name of the item at the cursor). If you cancel, nothing is launched. It also does not launch if you
  press OK without entering anything. However many places you write it, and even when you mark items
  and launch them one at a time, it asks only once.
- Replacement characters starting with `$` can be used only in the arguments and working folder fields
  (they are not replaced in the executable field).
- `$MF` / `$MO` in the working folder field can be used only when they refer to a single item. `$MF` is
  when there is one mark or fewer, or when launching one at a time with `per_item = true`; `$MO` is when
  the opposite pane has one mark or fewer (`$MO` does not become one-at-a-time even with
  `per_item = true`). When it refers to 2 or more, it is not launched and you are told so.
- `%NAME%` can be used in the arguments, working folder and executable fields. The replaced value is not
  put in quotation marks, so if it might contain spaces, enclose it as `"%NAME%"`. A name that does not
  exist is passed as `%NAME%` as it is. A `%` contained in a file name is not replaced.

When you want to pass marked items **one at a time, separately**, write `per_item = true`.

```toml
[[user_commands]]
name = "Convert images"
program = 'C:\tools\convert.exe'
args = "$F"
per_item = true
```

- If you mark 3 items and run it, `convert.exe` is launched **3 times** (one file per run). `$MF`, in
  contrast, passes everything in a single launch. Use that for a tool that accepts only one file at a
  time, or when the arguments would become too long.
- In each run, `$F` / `$N` / `$MF` refer to that one item. `$D` and `$O` are folders, so they do not
  change. Items of the opposite pane (`$OF` and the like), `$I` and `$~` are also the same every time.
- **A registration that uses none of `$F` / `$N` / `$MF` does not repeat.** The file to pass does not
  appear in the arguments, so it would only launch the same thing many times.
- The order of launching is the order of the list. **However, it does not wait for the previous app to
  finish** (because NextFiler would freeze while waiting).
- Even if one launch partway through fails, the rest continue. Only the first failure is reported.
- When you run it by right-clicking the folder tree, the target is that one folder, so it launches only
  once.
- **A launch of 10 or more times is confirmed.** You can change the count in *External apps > User
  commands* in the Settings dialog, or as follows in `config.toml` (`0` means no confirmation).

```toml
[user_command]
confirm_threshold = 10
```

- **Quotation marks are added by NextFiler.** If you write `"` yourself in `args`, it ends up doubled.
- If you give `alias` a name in English words, you can run it by name from the command palette (`:`) or
  [assign it to a key](keyboard.md#changing-key-bindings). If you do not give one, it cannot be called
  by name; it appears only in the `Ctrl+U` list and, if you write `context_menus`, in the right-click
  menu.
- If you write `patterns`, it appears in the list **only when the cursor is on a file with that name**.
  The way to write it is the same as [Open with](#open-with-assignment-by-extension) (write something
  like `*.png;*.jpg`, and `m/…/` regular expressions can also be used). If you do not write it, it
  always appears, as before. It works in the same way in the right-click menu, and in a blank area of
  the list (a place where the target is not decided), registrations that have `patterns` do not appear.
  - When you run it by specifying a name with `alias`, it does not narrow (because silently not running
    something that was named explicitly is harder to understand).
- If you write `when`, it appears in the list **only for items that match that condition**. It is the
  same condition string as the search filter (`type:image` = images only, `size:<10MB` = under 10MB
  only, `attr:hidden` = hidden files only, and so on; if you separate with spaces, it appears only when
  all match). If you write it together with `patterns` (file names), it appears only when both match.
  - In the list and `Ctrl+U`, it appears **only when all the marked items match** (it does not appear
    if even one does not match. If nothing is marked, it is judged by the item at the cursor). In the
    folder tree and tabs, it looks only at the name and at being a folder, so a `when` whose condition
    is size, date or attribute does not appear there.
  - Information about photos and songs (`width:` / `height:` / `taken:` / `title:` / `artist:` /
    `album:` / `pages:`) can also be written, but it can be judged **only when the list has already
    read that information** (when you are sorting, grouping or filtering by that information, or when
    you are in a place where an auto-tagging rule whose condition is that information applies). For
    items that have not read it, the command does not appear (because reading files every time the menu
    opens would be slow).
  - Conditions that involve tags or reading contents or counting what is under a folder (`tag:` /
    `content:` / `empty:` / `in:` / `exclude:`) cannot be used. If only those are written, it is
    treated as no narrowing.
  - When you run it by specifying a name with `alias`, it does not narrow, as with `patterns`.
- If you write `context_menus`, it also appears in the right-click menu: at the end in the folder tree
  and on a tab, and in the list after the built-in items (image rotation, archive items and the
  shell's "More" submenu can still follow it). `"item"` is on an
  item of the list, `"background"` is a blank area of the list, `"tree"` is the folder tree on the left,
  and `"tab"` is a tab. If you write several side by side, it appears on all of them. In the Settings
  dialog under *External apps > User commands*, you can choose with check boxes. In the tree it appears
  **only when you right-click on a folder row**, and on a tab **only when you right-click the tab
  itself** — in the menu of a place with nothing (a blank area) there is no target folder, so it does
  not appear.
- **When launched from the tree or a tab, the target is the folder you right-clicked.** `$F` and `$D` are
  both that folder, `$MF` is just that one item, and `$O` is the folder of the opposite pane (the cursor
  position in the list is not used). For a tab, it is **the folder that the tab you pressed has open**,
  not the tab now in front. A heading such as Pinned, or a folder in the cloud, has no Windows path, so
  a registration that uses `$F` / `$N` / `$D` / `$MF` shows "Only local items can be passed to external
  commands" if you choose it there. A registration that uses none of them (or only `$I` / `$~`) starts
  as it is. The same message appears for the opposite-pane items (`$O` and the like) when the opposite
  pane is not a local folder.
- A registration with an `alias` also starts immediately when you **type that name in the address bar
  and press `Enter`** (type `win-merge` → WinMerge opens). It starts only when it matches the registered name,
  ignoring hyphens (`winmerge` also starts `win-merge`); a string containing anything other than
  lowercase letters, digits and `-` (such as `\`, `:`, `_` or capital letters) is treated as a path, as
  before.
- A registration with an empty name, and a registration that has neither an executable nor steps
  (`steps`) or has both, do not appear in the list.

What the feature does and how to call it: [Feature guide](features.md#user-commands).

#### Running built-in commands together

If you write `steps` instead of `program`, it becomes a registration that runs **NextFiler's built-in
commands in order** instead of an external program. The command names are the names that appear in the
command palette (`:`).

```toml
[[user_commands]]
name = "Select all and copy"
steps = ["select-all", "clipboard-copy"]
```

- Write **only one of** `program` and `steps` (with both, or neither, it cannot be used as a
  registration).
- Only built-in commands can be written. The `alias` of another user command cannot be written.
- Before running, all the names are checked, and **if even one is not found, nothing is run**.
- Each step is run against the focus and selection at that moment. `args`, `working_dir`, `per_item`
  and macros are not used.
- Even when run from the right-click menu of the tree or a tab, it is run against the focus and
  selection of the list, not the place you right-clicked.
- It waits until the previous step settles (processing such as a copy ends, a dialog it opened closes,
  the reload of a folder is done) before running the next step.
- In the following cases, it stops without running the remaining steps: processing failed or was
  canceled, the next step was in a state that could not be used at that time, or a dialog was opened and
  closed without running anything (treated as cancel). It also stops after a dialog where pressing OK
  causes no processing.
- Only one sequence can run at a time. If you run it again while one is running (any registration with
  steps), a new sequence does not start, and **the running sequence stops**. This is the way to stop it
  when the wait does not end.
- In the "Steps" field of the Settings dialog, write built-in command names **separated by spaces**
  (example: `select-all clipboard-copy`). Leave the "Executable" field empty.

### Searching Japanese file names in Latin letters (migemo)

This makes it possible to match Japanese file names while still typing in Latin letters, in a search
with `Shift` + letter (the modifier key
[can be changed](keyboard.md#changing-the-modifier-key-of-jump-to-item-search)) (typing `kessan` jumps
to a file whose name is the Japanese word for "financial results").

**No dictionary is bundled.** It becomes active only when you specify the location of a dictionary file
you obtained separately.

#### Getting a dictionary

What can be loaded is a dictionary in **plain text format** (`migemo-dict`). The binary-format
`migemo-compact-dict` cannot be read.

| Source | License | Size |
| --- | --- | --- |
| [yet-another-migemo-dict](https://github.com/oguna/yet-another-migemo-dict) | BSD-3-Clause | About 89,000 readings / 2.6MB |
| [migemo-dict-latest](https://github.com/oguna/migemo-dict-latest) | GPL | About 160,000 readings / 5.0MB |
| The dictionary bundled with [C/Migemo](https://github.com/koron/cmigemo) | GPL | — |

For the first two, extracting the release's `migemo-dict.zip` gives a file named `migemo-dict`. The
C/Migemo dictionary comes with C/Migemo's own distribution instead. Put the file anywhere you like and
specify its path.

A guide to choosing:

- The GPL version has the wider vocabulary. Hits are better with it.
- The BSD version has many readings registered for a single kanji, so it **may also hit items that seem
  unrelated** (for example, a kanji can be found even by an unrelated reading). This is a property of
  the dictionary data.
- With either, basic conversions such as "kessan → the word for financial results" can be looked up.

#### Setting it up

```toml
[migemo]
enabled = true
dict_path = 'C:\tools\migemo\migemo-dict'
```

> **Enclose the path in `'` (single quotes).** If you enclose it in `"`, `\t` and the like are read as
> special characters, and the whole configuration file breaks.

- While no dictionary is specified, matching uses Latin letters only, as before. No function is lost.
- The dictionary is loaded in the background after startup. Until loading finishes, matching uses Latin
  letters only.
- The result of loading (the number of entries, or the reason for a failure) is shown in *Search >
  Incremental search* in the Settings dialog.

How to have a replaced dictionary take effect:

| Situation | How to have it take effect |
| --- | --- |
| You put it at a different path | Change the path in the Settings dialog and press "OK" |
| The previous load failed (you fixed a forgotten placement or a wrong path) | Press "OK" in the Settings dialog (you do not need to change the path) |
| You replaced only the contents at the same path | Restart NextFiler |

### Using Everything for search

If [voidtools Everything](https://www.voidtools.com/) is running, search in local folders (the `S` key /
`search://`) answers from Everything's index without scanning folders. The bigger the drive, the faster
it gets, and the results are the same as with the scan as before.

**The default is on.** In an environment where Everything is not installed or not running, nothing
changes (if there is no index, it scans folders as before). Places that Everything does not index
(network drives, excluded folders) and conditions that an index cannot express (`content:` /
`empty:folders` / wildcards containing `;` or `[` / `m/…/` regular expressions) also switch to scanning
automatically. The results found do not change; only the speed differs. A simple wildcard such as
`*.docx` is answered from the index.

The index is used only with **Everything 1.4.x**. With the 1.5 alpha, search scans folders as before
(the results are the same). If the 1.5 alpha runs in the same instance as 1.4 (`alpha_instance=0`), the
Settings dialog still shows it as running, but its index is not used.

You can turn it on or off in *Search > Index* in the Settings dialog, and the version of the running
Everything is shown. To turn it off in `config.toml`:

```toml
[search]
everything = false
```

### Checking for updates

```toml
[update_check]
enabled = true
```

For details, see [Installation and launch](installation.md#checking-for-updates).

### Taskbar jump list

In the list shown when you right-click the taskbar icon, "Pinned" and "Recent" are put.

```toml
[jump_list]
recent_enabled = false   # do not put "Recent"
```

"Pinned" is not affected by this setting.

### Running resident (startup, system tray, global hotkey)

From *General > Startup* in the Settings dialog, you can enable the following 3 individually (all off by
default).

- **Start NextFiler when I sign in to Windows**: When checked, NextFiler starts automatically each time
  you sign in. If "Close and minimize to the taskbar tray (shows a tray icon)" is also enabled, it starts quietly at startup
  with the window not shown and tucked away in the system tray (you can bring it on screen by clicking
  the tray icon, pressing the global hotkey, or right-clicking the icon and choosing "Open"). If the
  tray option is disabled, it starts with the window open, as before.
- **Close and minimize to the taskbar tray (shows a tray icon)**: When checked, the window is not closed by the × button,
  `Alt+F4`, minimizing, or the quit confirmation of `Esc`; it is put away in the system tray (the app
  keeps running). You can bring it back on screen by clicking the tray icon, pressing the global hotkey
  described below, or right-clicking the icon and choosing "Open".
- **Global hotkey to bring NextFiler to the front**: Wherever NextFiler is (even while you are using
  another app), the specified key combination calls it to the very front. If "Close and minimize to the
  taskbar tray (shows a tray icon)" is enabled, pressing the same key while NextFiler is in front puts it away in the
  system tray (you can go back and forth between calling and putting away with the same key). If the
  tray option is disabled, it only calls it. When you click the hotkey field and press a combination,
  the field shows whether it can be used, and you can clear it with `Backspace`. It is registered with
  Windows when you press "OK" or "Apply"; if you save a combination that cannot be used, no hotkey is
  set. It must be combined with `Ctrl` or `Alt`
  (`Shift` alone cannot be registered, because it would take text input away from other apps), and
  combinations such as `Ctrl+Shift+letter` (reserved for incremental search; if you changed the
  modifier key, the changed modifier + letter) and `Alt+F4`, the numeric keypad and symbol keys cannot
  be used. The exceptions are `\` `:` `^` `/` `=`, which can be used (written as in `Ctrl+\`; `/` and
  `:` only together with `Ctrl`). If another app is already using the same combination, it cannot be
  registered, and you are told in a notice.
- Putting it in the tray works only while the tray icon can be shown. If the icon could not be shown,
  for example right after signing in, it closes normally with × and you are told in a notice.

In `config.toml`, it is the `[resident]` section.

```toml
[resident]
tray = true
hotkey = "Ctrl+Shift+F9"
```

To quit the app while it is in the tray, choose *File > Exit* from the menu bar, or right-click the tray
icon and choose "Exit". The tray menu also lists, in addition to "Open" and "New Window", the same
places as the taskbar's "Pinned" and "Recent" ([Taskbar jump list](#taskbar-jump-list)).

Only starting at Windows sign-in is not kept in `config.toml`. The truth of enabled / disabled is
Windows' startup registration itself, and the Settings dialog reads and writes it directly.

Someone who registered "Start NextFiler when I sign in to Windows" in an earlier version can have it
updated to the new form described above (starting without showing the window if tray storage is
enabled) by opening the Settings dialog once and closing it again with OK.

What the feature does and how to call it:
[Feature guide](features.md#resident-mode-tray-and-global-hotkey).

### Key bindings

See [Keyboard shortcuts](keyboard.md#changing-key-bindings).

## Moving and restoring settings

You can export the whole set of settings into one zip. Use it when you move to a new machine, when you
want to keep a copy before changing settings, or when you want to use the same settings on several
machines.

- *General > Backup* in the Settings dialog
- *Settings > Export Settings... / Import Settings...* in the menu (from the command palette,
  `settings-export` / `settings-import`)

**What is included**

- `config.toml` (key bindings, color schemes, bookmarks, the viewer, user commands and so on —
  everything in the settings that appear in this document)
- `tags.toml` ([File tags](#file-tags). Not included in an environment that does not have it)
- `tab_sets.toml` (tab sets. Not included in an environment that does not have it)

**What is not included**

The **credentials** of the cloud and connections (SFTP / FTP / WebDAV / SMB / S3 / Seafile / MEGA) are
not included. They are saved encrypted by a Windows feature in a form that **can be decrypted only on
this machine**, so they could not be used on another machine even if carried over. SSH host keys and
the trust in certificates are not included for the same reason. On the destination, enter these again
at the first connection.

The **registered connections themselves** (the SFTP / FTP / WebDAV / SMB / S3 / Seafile / MEGA
connection targets, kept in `%APPDATA%\nextfiler\connections\`) are not included either. On a new
machine, register the connections again, not only their passwords.

**Starting when you sign in to Windows** is kept by Windows, not in `config.toml`, so it is not
included, and importing does not change it. Turn it on again in the Settings dialog on the new machine
(the tray and hotkey settings of `[resident]` are in `config.toml` and do carry over).

**What to know when importing**

- **Only the files contained in the archive** are replaced (for example, even if you import an archive
  that does not contain `tab_sets.toml`, your current tab sets remain). The contents from before the
  replacement remain for one generation in the same folder under a name with `.preimport` added
  (`config.toml.preimport`).
- If the archive sets **programs NextFiler would run or network locations it would open on its own**
  that your current settings do not have (open-with rules, viewer / editor / diff tool, user commands,
  the Migemo dictionary, `\\server\share` folders at startup), the confirmation lists them and the
  default button becomes "No". Import such an archive only if you trust where it came from.
- If the archive changes **the app that cloud sign-in goes to** (`client_id` / `tenant_id`), the
  confirmation lists it too and the default button becomes "No". Signing in afterwards gives that app
  access to your storage. A value that only goes back to the built-in default (or, for Google Drive,
  Dropbox and Box, is left empty) is not listed, since it cannot send the sign-in to someone else's
  app. Google Drive and Box sign out as soon as the import finishes whenever their `client_id`
  changes — **including** when the archive leaves it empty and nothing is listed; sign in again after
  registering the `client_id` once more. The other services switch at the next start.
- Color schemes, fonts, language, bookmarks, tags, key bindings and the like **take effect
  immediately** without a restart.
- For the window position and the tabs that were open, the current state of the screen takes priority
  (the window that is open now does not move even if you import).
- What is exported is the **saved settings**. If you want to export changes you made in the Settings
  dialog too, save them with "OK" first.

## Items the app writes automatically

The app writes the following items itself. You do not need to edit them by hand. Most are written when
you change them, or when the app exits (including when the window is put away in the tray and when
Windows shuts down). At startup the app writes only the values decided at first launch, the time of
the update check, and the move of `client_secret` described at the end of this list.

- The window position, size and maximized state
- The tabs and folders that were open, and the split position of the panes
- The display toggles and sizes of the window (all in `[window]`): showing the folder tree, toolbar,
  folder bar and status bar (`show_tree_view` / `show_toolbar` / `show_folder_bar` /
  `show_status_bar`), the width of the folder tree (`tree_splitter_pos`), showing the preview and its
  width (`preview_visible` / `preview_width`), the tab of the side pane (`side_pane_tab`), dual pane
  (`is_dual_pane`), and locked tabs
- Per-folder view settings (view mode, sort order, column widths, showing hidden files)
  - For a folder whose display you changed so much that you cannot restore it, use
    **"Reset view settings for this folder"** in the View menu (only that folder's setting is erased;
    other folders do not change).
- Bookmarks and Pinned
- The input history of the address bar (the back / forward history of a tab is not saved: after a
  restart each tab starts with only its location)
- The character encoding for reading Japanese file names inside archives (decided from the Windows
  settings at first launch)
- The keyboard layout that decides the default key bindings (`keyboard_layout`, decided from the
  Windows settings at first launch)
- The colors and names given to tabs (`[[tab_decorations]]`)
- Presets saved in batch rename (`[[batch_rename_presets]]`. Updated only when you save or delete in the
  batch rename dialog)
- What you chose last time in the compress, extract and create folder dialogs
  (`last_compress_format` / `last_compress_level` / `last_extract_skip_single_root` /
  `last_create_dir_enter_created`)
- The time of the last update check (`last_checked` of `[update_check]`)
- Whether the side pane's preview is shown in a separate window, whether the separate window is on top,
  and the position and size of the separate window (`preview_floating` / `preview_window_topmost` /
  `preview_window_bounds`)
- The folders open in the folder tree (`expanded_tree_nodes`) and the collapsed headings
  (`collapsed_tree_sections`)
- The version of the configuration file (`version`). It is rewritten to the current version at every
  save
- Together with the input history above, the cursor position for each folder,
  the last folder for each drive, and the input history for exclude-and-copy / move (all in `[history]`)
- A `client_secret` written in plain text in `[google_drive]` or `[box]` is moved at startup into
  storage encrypted by Windows, and removed from `config.toml` once that storage holds a copy. If the
  move fails, the value stays in `config.toml` and is retried at the next startup

## What happens when the configuration file is broken

In any of the following cases, NextFiler **starts with every setting at its default** and shows a
notice.

- It cannot be read as TOML (the syntax is broken).
- It can be read as TOML but a value has the wrong type (for example, writing a string for a numeric
  item, as in `width = "wide"` of `[window]`).
- The file exists but cannot be read (there is no permission to read it, another app has locked it, a
  read error occurred, or it is not saved as UTF-8).

In that case, the original file is left in the same folder as `config.toml.invalid`. **Even a single
item whose value has the wrong type sends everything, including the other settings, back to the
defaults.** If the original file cannot even be copied (for example, because it cannot be read), no
`config.toml.invalid` is made; instead, NextFiler writes nothing to `config.toml` until it exits, so the
original file stays as it was.

For what to do, see [Troubleshooting](troubleshooting.md#a-setting-i-changed-has-no-effect).
