# Settings

There are three ways to change settings.

| Method | Best for |
| --- | --- |
| **The Settings dialog** (*Settings > Open Settings...* in the menu) | Choosing frequently used items on screen |
| **The Settings dialog's *Advanced > All Settings*** | Finding settings that have no dedicated item by key name and changing them one at a time |
| **Editing `config.toml` directly** | Changing settings that do not appear in the list (array settings, and items the app writes automatically) |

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

After editing, restart NextFiler (the key assignments in `[keybindings]` also take effect when you
open the Settings dialog and press "OK").

> **Items you do not write become their default values.** It is enough to write only the lines you
> need, and your other settings are not lost as a side effect (as long as the file is readable as
> TOML and the value types match).

## Items in the Settings dialog

| Category | What you can change |
| --- | --- |
| General > Language | The display language (Japanese / English) |
| General > Startup | The place to open at startup (continue from last time / a fixed folder / Home), starting when you sign in to Windows, minimizing or closing to the system tray, the global hotkey that brings the window to the front |
| General > Backup | Exporting and restoring the whole set of settings ([Moving and restoring settings](configuration.md)) |
| View > Layout | Dual pane, showing the folder tree, showing the toolbar, showing the status bar, showing the folder bar |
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
| External apps > Viewer | The viewer app opened with the `V` key |
| External apps > Diff tool | The external tool that receives two files for "Compare with diff tool" (WinMerge is detected automatically if not set) |
| External apps > User commands | Registering the external commands called with `Ctrl+U` (they can be narrowed by target file name or condition), the threshold for confirmation when many are launched at once |
| Customize > Key bindings | Checking, adding, deleting and resetting key assignments ([Changing key bindings](keyboard.md#changing-key-bindings)) |
| Customize > Command bar | Adding, deleting and reordering the commands placed on the command bar, separators, reset ([Commands on the command bar](#commands-on-the-command-bar)) |
| Advanced > All Settings | Settings that have no dedicated item (keys of `config.toml`) can be narrowed by key name and checked, edited and reset one at a time. Settings that have a dedicated item are read-only, and "Open panel" takes you to that item. Array settings (`batch_rename_presets`, `tab_decorations`, `file_colors.attribute_rules` and so on) show only a count and cannot be edited here |

Pressing "OK" saves, and **many items take effect immediately without a restart** (the color scheme,
font, language, dual pane, tree display, sorting, key assignments and so on).

## Main settings

### Display language

```toml
language = "ja"   # "ja" or "en". If omitted, it is decided from the Windows language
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
  contains a separator (`\`) or a drive `:` is treated as a location (that folder itself and
  everything under it), and an element that does not is treated as a name. If not written, nothing is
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
in a single press.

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
to Operations" in the View menu (the command `toggle-held-filter-scope`).

When it is on and you select a folder and copy / move it, files under it that do not match the term
are not carried (files you selected directly at the top level are always carried). A folder with no
matching file at all is not created at the destination. This transfer is always confirmed regardless
of the confirmation dialog settings, and the mask in use is shown in the body. Folder sizes are also
calculated with the same mask, but the result is shown only in the status bar and is not written to
the size column of the list.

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
  (the very top of a network share, the very top of the cloud, and so on) moves to the list of drives.
  From the very top of a drive such as `C:\`, `Backspace` moves to the list of drives regardless of
  this setting.

### Commands for double-click by modifier key

```toml
[navigation.double_click]
"Alt" = "properties"
"Ctrl" = "open-in-new-tab"
```

When you double-click **on a row** of the list (details view, icon view) while holding `Ctrl` /
`Shift` / `Alt` (or a combination), the command assigned here is run instead of the usual "open".
A modifier key with no assignment (including when nothing is held) opens as before.

The target of the command is the row you double-clicked. When you double-click one of the checked
items, all the checked items are the target. When you double-click a row that is not checked, the
existing checks are cleared and only that row is the target. Command names are written the same way
as key assignments (`[keybindings]`), and aliases of user commands can also be used. Tree-only
operations (such as expanding the folder tree) cannot be assigned.

It has no effect on blank space in the list, the column heading band, or double-clicks in the folder
tree. The setting takes effect **from the next launch**.

### Return to the previous folder when switching drives

```toml
[navigation]
remember_drive_dirs = true
```

The last folder opened is remembered for each drive, and the next time you enter that drive, it goes
back there. **The default is on.** You can also switch it from *Navigation > Cursor* in the Settings
dialog.

The memory applies when you enter a drive by choosing a drive in the drive bar, cycling drives with
`Ctrl+←`/`Ctrl+→`, a drive card in Home, a pinned drive, or a row of the drive list (`drives://`).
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
right, then release, and the command assigned to that movement runs. The default assignments are as
follows.

| Movement | Command |
| --- | --- |
| Left once | Back |
| Right once | Forward |
| Up once | Up |

While you are moving, the direction of the movement and the name of the assigned command ("(Not
assigned)" if there is no assignment) are shown small near the mouse. If you release without moving
even once, the right-click menu opens as usual. If you moved but the movement has no assignment,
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
- With `[mouse_gestures.bindings]` you can change or add assignments. Movements in sequence, such as
  `"UD"` (up, then down), can also be assigned (in the example, "Refresh"). Setting the value to an
  empty string removes the default assignment of that movement (example: `"U" = ""`). Command names
  are written the same way as key assignments (`[keybindings]`), and the names shown in the command
  palette (`:`) can be used as they are.
- If you draw an operation that can be used only in the list over the folder tree (or the reverse),
  nothing happens (the same as key assignments). To cancel partway, move in a direction with no
  assignment and then release.
- It does not work on the tab strip or the breadcrumbs. The setting takes effect **from the next
  launch** (the same as key assignments).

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
  [Registering external commands](configuration.md) can also be written. `"separator"` is a
  separator line.
- `primary` and `overflow` are decided separately. If you do not write one, that side stays at the
  default. With `[]` (empty), nothing is placed. Even with no buttons at all, "..." appears at the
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
  `primary` / `overflow` are rewritten with canonical names, and ignored names disappear. If you
  change nothing, `config.toml` is not touched.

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

**The default is "continue from last time"**, which is the same behavior as before. Change it only if
you want to start from a fixed place. You can choose it from *General > Startup* in the Settings
dialog (`startup_folder` can be chosen with "Browse...").

- "Fixed folder" and "Home" open **the same place in both panes when in dual pane**. Dual pane itself,
  and the display of the tree and toolbar, are restored as last time under any setting.
- If the written folder cannot be found, `C:\` is opened.
- If you write an archive, its **contents** are opened (the same as when you write it in the address
  bar).
- Under any setting, the tabs at exit continue to be recorded. If you go back to "continue from last
  time", you can resume from there.
- When you start NextFiler with a folder specified (such as Explorer's "open here"), that place takes
  priority.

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
  `"adjacent"` is right of the active tab. It does not apply to restoring tabs at startup (the
  previous order is restored as it was).
- **`close_tab_focus`** … The tab to make active after the active tab is closed. `"right"` (the tab
  on the right) / `"left"` (the tab on the left) / `"first"` (the first) / `"last"` (the last) /
  `"recent"` (the tab that was active just before).

Items you do not write, and unknown spellings, are read as the default. You can also change it from
*Navigation > Tabs* in the Settings dialog.

### Folder aliases

If you give a bookmark a short name (alias), you can move to that folder just by typing `/name` in the
address bar or the move-to dialog (`L`). It can also be used as the destination of copy / move and the
like.

```toml
registered_folders = [
    { path = "D:\\Work\\docs", alias = "docs" },
    { path = "D:\\Work\\projects", cascade = true },
]
```

In *Navigation > Bookmarks* in the Settings dialog, select a row from the list and enter the name in
the "Alias:" field (it takes effect when you leave the field or press "OK"). In the list it is shown
with ` /docs` appended.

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
  cannot be used, the reason is shown in a balloon on the field.
- A bookmark's name takes priority over the built-in names above (such as `/downloads`). If you give
  the same name, you can replace the built-in destination.
- A `/foo` that matches no name is treated, as before, as `foo` directly under the current drive. If
  you want to point to a folder with the same spelling as a name (including built-in names) directly
  under the drive, start with `\`, like `\home\work` (`/home/work` points under the home folder).
- What `/$label` can look up is **drives connected to this computer** (internal, USB, optical drives
  and so on). **It cannot look up by the label of a network drive** (because asking the share can make
  the app stall for a long time). Drives assigned with `subst` are also excluded. When no drive
  matches the label, or several do, a message to that effect appears and it does not move. If there is
  an optical drive with a disc or a USB hard disk stopped for power saving, you may wait a few seconds
  until it starts spinning.
- For the alias of a cloud bookmark such as Google Drive or Box, you can use it up to `/name`, but you
  cannot follow it with `\` to specify a folder below (a message appears).
- It can be used when you type in the address bar and press `Enter`, in the move-to dialog (`L`), and
  in the destination dialogs of copy / move, extract and link creation. In all of them, if you type
  up to `/docs\`, candidates for the folder names under it also appear (candidates for `/$label` do
  not appear).
- In a destination dialog, a `/foo` that matches no name (and `~` when the home cannot be determined)
  is not treated as directly under the drive; a message appears and the copy / move and the like do
  not start. This is because a destination that does not exist is created automatically, and this
  prevents a typo from creating a folder in an unexpected place. If you want a place directly under a
  drive as the destination, start with `\`, like `\foo`. Built-in names also take priority in a
  destination, so `/home/work` points under the home folder (and is created there if it does not
  exist).

### Access permissions on copy / move

```toml
[file_operations]
copy_acl = "inherit"   # "inherit" (default) / "preserve"
move_acl = "keep"      # "keep" (default) / "reinherit"
```

**With the defaults, it is handled exactly like Windows.** The same thing happens as when you
copy / move in Explorer.

- A copied file has **only the access permissions inherited from the destination folder**. Permissions
  set individually on the original file, and the "disable inheritance" setting, are not carried over.
  So **if you copy a folder you do not want others to see into a shared folder, its contents become
  readable with the shared side's permissions at that moment**.
- A file moved within the same drive **keeps its individually set access permissions and the "disable
  inheritance" setting as they are**. So **even if you move it into a shared folder, the shared side's
  permissions do not come along**.

Either direction can be a problem, so you can override it with settings.

- `copy_acl = "preserve"`: Brings in the access permissions of the copy source. Even if you copy a
  folder you do not want others to see, its contents do not become readable.
- `move_acl = "reinherit"`: Re-inherits the access permissions of the destination folder (the same
  state as pressing "enable inheritance" in the properties after moving).

You can also choose it from *File operations > Permissions* in the Settings dialog. It applies **only
between local folders on the same drive**, and is ignored in the cloud and in network locations. What
is rewritten is the carried item itself; individual permissions are not set on each file inside it
(the files inside inherit from the carried item). When you overwrite a file with the same name, the
access permissions that were there are not rewritten.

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
carried (it does not become an error, and the copy itself succeeds). Copies and moves that complete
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
  empty the Recycle Bin.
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
- `attention_restore_minimized`: If the window is minimized, restores it to its original size.
- It is decided per window. For a chained run of built-in commands, it notifies you when the last step
  finishes.

You can also switch it from *Jobs > Attention* in the Settings dialog.

### Keeping items deleted where there is no Recycle Bin (Virtual Trash)

```toml
[file_operations]
virtual_trash_days = 7       # default 7. 0 = do not use (max 3650)
virtual_trash_max_mb = 1024  # default 1024 (1 to 1048576)
```

For network shares, removable drives such as USB sticks, SFTP / FTP, WebDAV, S3, and phones and
cameras connected over USB — places where the Windows Recycle Bin cannot be used — an item you
delete (`Delete`) is first set aside in the `virtual-trash` folder next to NextFiler. A set-aside
deletion can be put back with Undo.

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

### Number of operation log entries to keep

```toml
[file_operations]
operation_log_max_entries = 1000  # default 1000. 0 = do not record (max 100000)
```

This is the number of records of file operations (copy, move, delete, rename, compress, extract, sync
and so on, including Undo and Redo) to keep in `operation_log.jsonl` next to NextFiler. When the limit
is exceeded, the oldest records are erased first. **With `0`, nothing is recorded.**

- Full paths are recorded in plain text. Be careful if you share it.
- Operations run from the shell's right-click menu, and operations done by other apps, are not
  included.
- It is not included in the export of settings.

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

- "Newer than the opposite pane" in **Mark by folder comparison**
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
NextFiler's "Copy to Clipboard / cut", and it is cleared when you quit the app. With `0`, no history is
taken. The upper limit is 100.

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
first, the setting value of "Not asking when names are the same (unattended mode)" is selected.

It applies only to copy / move from keys and menus. It does not appear for drag and drop, paste or
transfer to a bookmark (`Ctrl+K` / `Ctrl+M`). If you want to stop before a drop, use "Confirm before
copy" and "Confirm before move" above (those also appear for drag and drop).

It is a separate setting from "Confirm before copy / move". If you set both to `true`, a confirmation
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
  (because the tree has no "marks"). However, duplicate, split, join, change attributes and change
  dates and times keep their target in the list on the right even when the tree is selected, so it
  applies to these.
- When the cursor is on `..` (the row that goes back up), no mark is placed even with `"mark"`.

### Check together at the end what was not carried

When a copy or move finishes, **if there is even one skipped item or one that could not be carried, a
list appears** (if there is none, nothing appears). Because unattended mode does not stop to ask, it
would be a problem if you could not check afterward what was not carried, so the two are prepared as a
pair. **This list also appears when not in unattended mode** — items for which you chose "Skip" on the
confirmation screen are listed in the same way.

The list shows "Name / Location / Reason". The reason is one of 3: "Skipped" (not carried, as decided),
"Failed" (tried to carry but could not; an explanation from Windows is attached), and "Unknown" (it
could not be determined whether it was carried).

Check the items you want to carry again and press "Retry", and only those are carried to the same
place again.

- **On a retry, the unattended-mode setting is not used.** With the same setting they would just be
  skipped again for the same reason, so it goes back to asking each time. Carrying again means "this
  time I want to decide one by one".
- **When only one item inside a folder was not carried, that file appears in the list.** On a retry, it
  is carried to the same hierarchy as the original (`destination\folder name\...`).
- **Not seeing the list is not a guarantee that "everything was carried".** For ways of carrying where
  the result of each item is not known, such as a copy that completes only within the cloud, the list
  does not appear. When it did not go well, you are notified with an error as before.
- **If a failure occurs while carrying files to or from the cloud or a connection target, the whole
  thing stops there.** So there is only one "Failed" in the list, and anything after it has not been
  tried yet.

### 自動更新（フォルダーの監視）

表示中のフォルダーは自動で監視され、他のアプリがファイルを作ったり消したりすると一覧に反映
されます。**既定のままで問題ありません。** うまくいかない場所があるときだけ調整してください。

```toml
[watch]
debounce_ms = 300         # 変更をまとめる時間（ミリ秒）。10〜10000。既定は 150
max_items = 200000        # この項目数以上のフォルダーでは自動更新しない。0 と省略で制限なし
excludes = ['\\unstable-server\share', 'Z:\*']   # 監視しないフォルダー
on_folder_gone = "ancestor"   # "ancestor"（既定）/ "close-tab"。表示中のフォルダーがなくなったとき
```

- **`debounce_ms`** … 変更が続いているあいだは待って、落ち着いてから 1 回だけ反映します。
  大量のファイルがまとめて作られる場所では、長くすると反映の回数が減ります。
- **`max_items`** … 項目数が非常に多いフォルダーで自動更新を止めます。止まっているあいだも
  `F5` で手動更新できます。
- **`excludes`** … 応答が不安定なファイルサーバーなど、監視したくない場所を書きます。`*` と `?`
  が使えます。**書いたフォルダーとその配下すべて**が対象外になります。サーバー全体を外すときは
  `'\\server\*'` と書いてください。パスは `' '`（シングルクォート）で囲みます——`" "` だと `\` が
  特殊な意味になり、設定ファイル全体が読めなくなります。
- **`on_folder_gone`** … タブで表示しているフォルダーがなくなったとき
  （他のアプリで削除された、など）の動きです。`"ancestor"`（既定）は最寄りの親フォルダーへ移動します。`"close-tab"` は
  そのフォルダーを表示していたタブを閉じます（通知が出ます。そのペインに残る最後のタブは閉じず、
  最寄りの親フォルダーへ移動します）。知らない綴りは `"ancestor"` として
  読みます。

設定ダイアログの「表示 › 自動更新」からも変えられます（`on_folder_gone` は「表示中のフォルダーが
なくなったら、そのタブを閉じる」のチェックです）。

**一時的に止めたいとき**（大量のファイルをコピーしている最中など）は、設定を変えずに表示メニューの
「自動更新を一時停止」を使ってください。止めているあいだはステータスバーに「自動更新 停止中」と
出ます。もう一度選ぶと、止めているあいだの変更をまとめて取り込んで再開します。この切り替えは
**保存されない**ので、次に起動したときは自動更新が効いた状態に戻ります。

### アイコンの取得方法

一覧やツリーのアイコンは、既定ではファイルの実体を見て決まります。ネットワークドライブや
ファイルサーバーでは、1 件のアイコンを取るのに数秒かかることがあります（この開発機の NAS で
実測 2.9 秒。同じファイルでも 2 回目以降は 7 ミリ秒です）。ウイルス対策ソフトやシェル拡張が
噛んでいると、ローカルでも遅くなることがあります。**既定のままで問題ありません。** 待たされる
場所があるときだけ調整してください。

```toml
[icons]
mode = "network-simple"              # "normal"（既定）/ "network-simple" / "simple"
simple_extensions = ["exe", "dll"]   # 常に簡易にする拡張子
timeout_ms = 800                     # この時間を超えたら、そのドライブ・共有は以後簡易にする
```

- **`mode`** … `"normal"` は実体を見ます（既定）。`"network-simple"` はネットワークのパスだけ
  簡易にします。`"simple"` は常に簡易です。
- **`simple_extensions`** … その拡張子だけ簡易にします。`exe` でも `.exe` でも書けます。
  フォルダーには効きません。
- **`timeout_ms`** … 1 件の取得がこの時間を超えたら、そのドライブ・共有のアイコンを以後は
  簡易に切り替えます。50〜60000 ミリ秒。`0` と省略で無効です。切り替えは**次の 1 件から**効きます
  （始まってしまった取得は途中で止められません）。この記録はアプリを終了するまでで、次に起動すると
  また通常から始まります。

**「簡易」は名前の拡張子とファイル属性だけからアイコンを決める方法です。** ファイルの中身を
読みに行かないので待たされません。そのかわり、ショートカットの矢印などの重ね表示が付かず、
実行ファイルは埋め込みのアイコンではなく共通のアイコンになります。

設定ダイアログの「表示 › アイコン」からも変えられます。変えると、その場でツリーと一覧の
アイコンを取り直します。

### つながらないファイルサーバーで待たされないようにする

ファイルサーバーや NAS の電源が切れていたりネットワークから外れていたりすると、Windows は
その共有を開こうとして 20 秒以上待つことがあります。NextFiler は共有を開く前にサーバーへ短く
問い合わせ、応答が無ければすぐに「サーバーに接続できません」と知らせます。**既定のままで
問題ありません。**

```toml
[network]
reachability_timeout_ms = 2500   # 応答を待つ時間（ミリ秒）。0 で問い合わせをしない
```

- 100〜10000 ミリ秒の範囲で指定できます。**2000 より短くしないでください。** 動いているのに
  共有を提供していないサーバーまで「接続できない」と判定されることがあります。
- `0` にすると問い合わせをせず、従来どおり Windows の判断を待ちます。
- 一度「接続できない」と判定したサーバーは 10 秒間、「接続できる」と判定したサーバーは 30 秒間、
  問い合わせを省きます。
- リモートデスクトップのドライブ（`\\tsclient`）、WSL（`\\wsl$`）、WebDAV（`\\サーバー@SSL\…` や
  `\\サーバー\DavWWWRoot\…`）は問い合わせの対象外です。
- **それ以外の綴りで、ふだんの共有（TCP 445 番）を通さずに開いている場所**——インターネット越しの
  WebDAV、SMB over QUIC、NetBIOS（139 番）だけの古い機器——が「接続できません」になるときは、
  `0` にしてください。

専用の項目は無く、「詳細設定 › 設定一覧」で編集できます。

### Google ドキュメント等をコピーするときの変換形式

Google ドキュメント・スプレッドシート・スライド・図形描画は Drive 上にしか実体が無いため、
ほかの場所へコピーするときは選んだ形式に変換して書き出します。

```toml
[google_drive]
export_document     = "docx"   # docx | odt | rtf | pdf | txt | epub | md
export_spreadsheet  = "xlsx"   # xlsx | ods | pdf | csv | tsv
export_presentation = "pptx"   # pptx | odp | pdf | txt
export_drawing      = "png"    # png | pdf | jpg | svg
```

- 値は拡張子と同じ綴りです。書かない項目と知らない綴りは、例に書いた既定
  （`docx` / `xlsx` / `pptx` / `png`）になります。
- `csv` / `tsv` は先頭のシートだけが書き出されます。
- Google ドキュメント等の書き出しは 10 MB までです。超える項目はコピーできません（ブラウザーで
  開いてダウンロードしてください）。

設定ダイアログの「ネットワーク › Google Drive」からも選べます。

### 操作していない側のペインを薄くする

2 画面で作業しているとき、どちらが操作対象か分かりやすくします。**既定はオフ**です。

```toml
[panes]
dim_inactive = true       # 薄くする
inactive_opacity = 80     # 濃さ（%）。50〜100 の範囲。100 は薄くしないのと同じ
```

薄くするかどうかは設定ダイアログの「表示 › 一覧」で切り替えられます。濃さ（`inactive_opacity`）には
専用の項目は無く、「詳細設定 › 設定一覧」で編集できます。

### 一覧の行を 1 行おきに塗り分ける

詳細表示で 2 行目・4 行目…に薄い帯を敷いて、横に長い行を目で追いやすくします。**既定はオフ**
です。設定ダイアログの「表示 › 一覧」からも切り替えられます。

```toml
[theme]
alternating_rows = true               # 1 行おきに帯を敷く
alternating_row_light = "#F0F0F0"     # 明るい配色のときの帯の色
alternating_row_dark  = "#353535"     # 暗い配色のときの帯の色
```

色を書かなければ、配色に合わせて自動で決まります（明るい配色では少し暗く、暗い配色では少し
明るく）。色の調整（`alternating_row_light` / `alternating_row_dark`）には専用の項目は無く、「詳細設定 › 設定一覧」で
編集できます。

帯が出るのは**詳細表示だけ**です。グリッド表示とツリーには出ません。ハイコントラスト表示中は、
この設定に関わらず帯を敷きません。

### 拡張子ごとの色分け

一覧の**名前**の文字色を、ファイルの種類ごとに変えます。既定で有効です。

```toml
[file_colors]
enabled = true                  # 種類ごとの色分け
dim_hidden = true               # 隠しファイルを薄く表示する
warn_suspicious_names = true    # 偽装が疑われる名前を警告色にする
suspicious_light = "#A3006E"    # 明るい配色のときの警告色
suspicious_dark  = "#FF82D1"    # 暗い配色のときの警告色

[file_colors.light]           # 明るい配色のときの色
executable = "#B3261E"
archive    = "#7A3E9D"

[file_colors.dark]            # 暗い配色のときの色
executable = "#FF8A80"
archive    = "#D9A6F2"
```

種類の名前は `executable`（実行ファイル）/ `archive`（圧縮ファイル）/ `image`（画像）/
`video`（動画）/ `audio`（音声）/ `document`（文書）の 6 つです。書いた種類だけが既定の色を
置き換えます。読めない色や知らない種類名は、その行だけが無視されます。

`enabled` / `dim_hidden` / `warn_suspicious_names` はそれぞれ別々に効きます。色分けをやめても、
隠しファイルを薄く表示する設定と、次に説明する警告色は残ります。あとで説明する日時の色分けと
属性の色分けも、これらとは別々に効きます。

### 偽装が疑われる名前の警告

拡張子を偽って見せかけたファイル名を、種類ごとの色より**優先して**警告色で表示します。既定で
有効です。ダウンロードフォルダーでの誤実行を防ぐための表示なので、上の `enabled` を切っても
残ります。

拾うのは次の 3 つです。

- **文字の並びを反転させる制御文字を含む名前**。`photo` のうしろに反転を指示する見えない文字を
  置き、続けて `gnp.exe` と書くと、一覧では画像ファイルのように見えるのに実体は `.exe` です
  （この文書に実物を載せるとこの行自体が反転してしまうため、文字そのものは省いています）。
  この種類だけは色を付けるだけでなく、**表示そのものを直します**——次の「見えない文字の
  可視化」を参照してください。
- **拡張子の直前に空白が 4 つ以上ある名前**。`document.txt          .exe` のように、本当の
  拡張子を一覧の右端の外へ押し出す手口です。全角空白でも同じように拾います。
- **無害な拡張子の後ろに、実行される拡張子が続く名前**。`invoice.pdf.exe` のほか、
  ショートカットやスクリプトも対象です（`invoice.pdf.lnk` / `請求書.pdf.js` /
  `photo.jpg.hta` など）。拡張子のあいだに空白を挟んだ `invoice.pdf .exe` も同じく拾います。

版番号を挟んだ `setup.v1.exe` や、`data.tar.gz` のような普通の二重拡張子は警告しません。
`my file .txt` のように空白が数個だけの名前も対象外です。

ソースコードを置いたフォルダーでは、`bundle.html.js` のような生成物が警告色になることが
あります。`.js` は偽装によく使われるので、取りこぼすより警告する側に倒しています。警告色が
付いても操作は一切妨げられません（名前の色が変わるだけです）。気になるときは
`warn_suspicious_names = false` で切れます。

警告色を変えたいときは `suspicious_light` / `suspicious_dark` に書きます。既定の色は、種類ごとの
6 色のどれとも見間違えないマゼンタ系です。ハイコントラスト表示中は、この設定に関わらず色を
付けません。

### 見えない文字の可視化

上の 1 つめ——**文字の並びを反転させる制御文字**——については、色を付けるだけでは足りません。
色は「この名前は怪しい」と伝えるだけで、反転そのものは画面に残ったままだからです。そこで
NextFiler は、名前に含まれるこの種の文字を `<U+202E>` のような**見える綴りへ開いて**表示します。
実体が「`photo` + 反転指示 + `gnp.exe`」のファイルは `photo<U+202E>gnp.exe` と並び、本当の
拡張子 `.exe` が末尾に見えます（開かないと `photoexe.png` と読めてしまいます）。

除去せずに綴りへ開くのは、消してしまうと**表示名と実際の名前が黙って食い違う**ためです。
見えているとおりに打ち込んでも見つからないファイルができるより、「ここに何かが埋まっている」と
見せるほうが安全です。

開いて表示するのは次の場所です。

- ファイル一覧（詳細表示・グリッド表示）とグループの見出し
- 左のフォルダーツリー
- タブの見出しとパンくず（フォルダー名）
- ホーム画面のカード（最近のファイル・ドライブ）
- マウスを重ねたときのインフォチップ、プレビューペインの見出し
- 上書きの確認・削除の確認・コピー / 移動の確認
- 画面読み上げソフトへ渡す名前（画面に見えているものと同じ綴り）

逆に、**名前を編集する場所では開きません**。F2 のリネーム欄とアドレスバーには実際の名前が
そのまま入るので、開いた綴りを間違って確定してしまうことはありません。絞り込み（フィルター）
やコピー・移動が見るのも実際の名前です。プレビューペインに映すファイルの**中身**も対象外で、
アラビア語やヘブライ語の文書はそのまま正しく表示されます。

進捗ダイアログ・プロパティのタイトル・転送レポートのように、**操作を始めたあとで名前を出す
だけの表示**は今のところ実際の名前をそのまま出します（そこで実行や削除を決めるわけではない
ため）。開くかどうかは、ファイルを開く・消す・上書きするといった**判断をする画面**を基準に
しています。

### 更新日時の新しさで色を変える

最後に更新してからの経過時間で、**「更新日時」列**の文字色を変えます。新しいものほど暖色、
古いものほど寒色になるので、最近さわったファイルがひと目で分かります。**既定ではオフ**です。

```toml
[file_colors]
age_colors = true             # 更新日時の色分けを使う

[file_colors.age_light]       # 明るい配色のときの色
day   = "#C43E00"             # 24 時間以内
week  = "#8A6A00"             # 7 日以内
month = "#1A6E5E"             # 30 日以内
older = "#5B6270"             # それ以前

[file_colors.age_dark]        # 暗い配色のときの色
day   = "#FF9E6B"
week  = "#E0C060"
month = "#66D6BC"
older = "#A8B0BE"
```

既定でオフなのは、この色分けが**すべての行に付く**からです（どのファイルにも「最後に更新して
からの時間」があります）。既定で入れると一覧の見た目が全体的に変わってしまうため、使いたい方が
自分で入れる形にしています。

区切りの時間（24 時間 / 7 日 / 30 日）は変えられません。色は帯ごとに書き換えられます。読めない
色や知らない帯の名前は、その行だけが無視されます。

名前の色（種類ごとの色分け・警告色）とは**別の列**なので、両方を同時に使えます。`age_colors` は
`enabled` とは別々に効くので、種類ごとの色分けを切ったままこちらだけ使うこともできます。

色が付くのは**詳細表示の「更新日時」列だけ**です。「作成日時」列に同じ色を出すには、次の設定を
別に入れます。グリッド表示には列そのものが無いので出ません。更新日時が分からないファイル
（列が `----` のもの）と `..` にも付きません。ハイコントラスト表示中は、この設定に関わらず色を
付けません。

なお、色が切り替わるのはその行が描き直されたときです。ウィンドウを開いたまま日付をまたいでも、
その場で勝手に色が変わることはありません。

### 作成日時の新しさで色を変える

同じ帯・同じ色を**「作成日時」列**にも出します。**既定ではオフ**です。

```toml
[file_colors]
created_age_colors = true     # 作成日時の色分けを使う
```

色は上の `[file_colors.age_light]` / `[file_colors.age_dark]` を「更新日時」列と**共有します**。
同じ「24 時間以内」が列によって違う色になると、色の意味が読めなくなるためです。

切り替えは「更新日時」列と別々です。片方だけ使うことも、両方使うこともできます（同じ行で
更新日時と作成日時の帯が違うのは普通なので、それぞれの列がそれぞれの色になります）。

「作成日時」列は既定では表示されていないので、列を出すまでは有効にしても見た目は変わりません
（列ヘッダーの右クリックから出せます）。作成日時を持たない場所（S3・Seafile・SFTP / FTP・書庫の中・
Dropbox）では、列が `----` のままで色も付きません。

### 属性で色を変える

読み取り専用やシステムといった属性を持つ項目の**名前**を、専用の色で表示します。
**既定ではオフ**です。

```toml
[file_colors]
attribute_colors = true       # 属性による色分けを使う
```

有効にすると、**読み取り専用**と**システム**の項目が同じ色（黄緑）で表示されます。種類ごとの
色分けより**優先**します（優先順位は 偽装名の警告 > 属性 > 種類ごとの色分け）。種類ごとの
色分けと違って、**フォルダーにも付きます**——システムフォルダーや隠しフォルダーは、属性そのものに
意味があるためです。

ただし、**「読み取り専用」だけはフォルダーには付きません**。Windows はフォルダーのこの印を
「読み取り専用」の意味では使っておらず、**「表示をカスタマイズしているフォルダー」の目印**に
しています（この開発機で数えたところ、ユーザーフォルダー直下の 62 個中 13 個——デスクトップ・
ドキュメント・ダウンロード・ピクチャ・OneDrive など——にこの印が付いていました）。付けてしまうと
よく開くフォルダーが軒並み色付きになり、色が何も伝えなくなります。ファイルの「読み取り専用」は
言葉どおりの意味なので、そちらには付きます。

対象の属性と色を自分で決めるには、規則を書きます。**上から順に照合して、最初に当たった規則の
色**を使います。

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

`attr` に書けるのは `readonly`（読み取り専用）/ `hidden`（隠し）/ `system`（システム）/
`archive`（アーカイブ属性）/ `compressed`（NTFS 圧縮）/ `encrypted`（NTFS 暗号化）の 6 つです。
ここの `archive` は「アーカイブ属性」で、種類ごとの色分けに書く `archive`（圧縮ファイル）とは
別のものです。

規則を**1 つでも書くと、上の 2 つ（読み取り専用・システム）の既定を丸ごと置き換えます**。
1 行だけ足すことはできません（順番に意味があるためです）。色を省いた規則は既定の色になります。
読めない色や知らない属性名は、その行だけが無視されます。

既定で読み取り専用とシステムが同じ色なのは、名前の色に使える色がもう残っていないためです。
種類ごとの 6 色と警告色ですでに色相が埋まっており、どれとも見分けが付く色は 1 つしか取れません。
属性ごとに分けたいときは、上のように規則ごとに色を書いてください。

隠しファイルが既定の規則に入っていないのは、薄く表示する設定（`dim_hidden`）が既にあるためです
（規則に書けば色も付けられます。薄い表示と色は同時に効きます）。アーカイブ属性はほとんどの
ファイルに付いているので、これも既定には入れていません。

属性を持たない場所（クラウド・書庫の中・SFTP / FTP）では色は付きません。ハイコントラスト表示中は、
この設定に関わらず色を付けません。`attribute_colors` は `enabled` とは別々に効きます。

### 状態バッジ

一覧のアイコンの隅に、そのファイルの状態を小さな丸で重ねます。いまは Git で管理している
フォルダーの状態（変更あり / 追加 / 削除 / 衝突 / 未追跡）を表示します。既定で有効です。

```toml
[overlays]
enabled = true
```

切ると、バッジが消えるだけでなく状態の調べ物自体を行わなくなります。

### ファイルタグ

ファイルやフォルダーに色付きのタグを付けられます。既定で有効です。

```toml
[tags]
enabled = true
```

タグの内容そのものは `config.toml` ではなく、隣の `tags.toml` に保存されます（設定が既定へ
戻ってしまってもタグまで失わないように分けてあります）。タグの作成・改名・色の変更・削除は、
項目を右クリック →「タグ」→「タグの管理...」から行います。

付け外しは「タグ」サブメニューから行います。**登録した順に上から 9 個までは、名前の前に番号が
出ます**。メニューを開いたままその数字キーを押せば、その場で付け外しできます（`1` を押せば
1 番目のタグ）。複数のファイルに印を付けてから開けば、まとめて付け外しできます——選んだ全部に
付いているタグを押すと外れ、そうでなければ全部に付きます。「すべてのタグを外す」で、選んだ
ファイルのタグを一度に落とせます。

マウスを使わずに同じポップアップを出したいときは、コマンドパレット（`:`）で `tag-items` と
打つか、`config.toml` の `[keybindings]` で好きなキーに割り当てます
（[キーボードショートカット](keyboard.md#operations-with-no-default-key)）。

左のツリーには「タグ」セクションが出ます。タグを選ぶと、そのタグが付いた項目がフォルダーや
ドライブを横断して 1 つの一覧に並びます（ローカルとクラウドが同じ一覧に混ざります）。それぞれの
置き場所は「場所」列で分かります。ローカルなら `C:\work\docs`、接続先やクラウドならアドレス欄と
同じ形（`sftp://alice@example.com:22/home/alice` など）で出ます。この一覧からファイルを開いたり、
反対のペインへコピー / 移動したりできます。圧縮（`P`）もできますが、選んだ項目が全部同じ
フォルダーにあるときだけで、書庫はそのフォルダーに作られます（接続先やクラウド上の項目は圧縮できません）。
書庫の行なら展開（`U`）もできます。展開先を訊く画面の初期値は、その書庫が置かれているフォルダーです
（圧縮と同じく、接続先やクラウド上の書庫は展開できません）。

いまの作業のためだけに散らばったファイルをまとめたいときは、選んでから「タグ」→「新しい一時タグに
まとめる」を使います（パレットでは `new-temporary-tag`）。`作業セット 1` のような名前の**一時タグ**が
作られ、ツリーの「タグ」セクションから 1 つの一覧として開けます。一時タグは `tags.toml` に保存されず、
**アプリを終了すると消えます**。ツリーやメニューでは名前に「（一時）」が付くので、普通のタグと
見分けられます。残しておきたくなったら「タグの管理...」で「一時タグ（終了時に破棄）」のチェックを
外して「更新」すれば、普通のタグになります。

Google ドライブと Box の項目だけは「場所」列が空欄になります。これらのサービスはファイルを
「どこにあるか」ではなく ID で識別するため、置き場所を出すには 1 件ずつ問い合わせが要るからです。

タグは実体に付いていきます。移動・リネーム・コピーをしてもタグは外れず、フォルダーごと動かせば
その中のファイルのタグもまとめて追従します。取り消しで戻せばタグも元に戻ります。
ごみ箱へ送っただけならタグは残るので、戻せばそのまま付いています（完全に削除したときは落ちます）。

アプリの外（エクスプローラー等）でファイルを消したり動かしたりした分は追従できません。溜まった
分は「タグ」→「見つからない付与を掃除...」で落とせます（件数を確認してから実行します）。接続
されていないドライブやログインしていないクラウドの項目は、確かめようがないので対象外です。

`S` の検索では `tag:作業中` のように書いて、現在のフォルダー配下をタグで絞り込めます。
カンマで並べると「どれか」（`tag:作業中,あとで読む`）、`tag:` を重ねると「すべて」
（`tag:作業中 tag:重要`）の意味になります。`type:` や `after:` と組み合わせられます。

切ってもタグは消えず、表示が止まるだけです。ツリーの「タグ」セクションも出なくなります。

#### 条件に合うものへ自動で付ける

「タグ」→「自動付与ルール...」で、名前や条件に合う項目へタグを自動で付けられます。1 つの
ルールは「付けるタグ」「条件」「場所」の組で、条件の書き方は検索と同じです。

| 書き方 | 意味 |
| --- | --- |
| `*.bak` | 名前が `.bak` で終わるもの（`*` と `?` が使えます） |
| `*.jpg;*.png` | どちらかに当てはまるもの（`;` で並べます） |
| `報告` | 名前に「報告」を含むもの（`*` `?` を使わなければ部分一致です） |
| `m/^img\d+/` | 正規表現で指定します（`m/` と `/` で囲みます。書いた場所がどこかに含まれていれば当てはまり、先頭に固定したいときは `^` を書きます） |
| `type:image` | 画像ファイル（`type:pdf` のように拡張子でも書けます） |
| `after:2026-01-01` | その日以降に更新されたもの |
| `before:2026-01-01` | その日より前に更新されたもの（`after:` と組み合わせると期間になります） |
| `size:>10MB` | 10MB を超えるもの（`>=` `<` `<=` や `1MB..100MB` のような範囲も書けます。フォルダーには当てはまりません） |
| `attr:hidden` | 隠しファイル（`readonly`＝読み取り専用、`system`＝システムファイルも指定できます。カンマで区切ると「どれか」、`attr:` を重ねると「すべて」になります） |

書き方は絞り込み（`/`）やパターンでの一括マークと同じです。写真や曲の情報で絞る
`width:>1920`（幅）・`height:`（高さ）・`taken:2024`（撮影日時）・`title:`・`artist:`・`album:`・
`pages:`（ページ数）も書けます。これらはファイルを 1 つずつ開いて読む必要があるため、ルールの
「場所」に入るフォルダーを開くと、ルールのほかの条件（`*.jpg` など）に合うファイルだけを背景で
読み込み、読み終えたところでまとめてタグが付きます（読み終わるまでは付きません）。
クラウドや SFTP など、手元にファイルの実体が無い場所では
これらの条件に合うものは 0 件になります。

これらは空白で並べると「すべてを満たすもの」になります（`*.bak type:txt`）。「場所」を書くと、
そのフォルダーの配下だけが対象になります。空欄ならどこでも対象です。チェックを外すと、条件を
消さずにそのルールだけ止められます。

自動で付いたタグは**その場で判定して表示しているだけ**で、ファイルに付いた記録としては残り
ません。そのため次の 2 点が手で付けたタグと違います。

- ルールを直したり止めたりすると、その場でぜんぶ消えます（後片付けは要りません）。
- 左のツリーの「タグ」からたどる一覧には**出ません**（どこを探せばよいかが分からないためです）。
  `S` の検索で `tag:` を使えば、そのフォルダー配下から探せます。

条件が合っているぶんは外せないので、メニューではチェックが付いたまま押せない状態になります
（押しても見た目が変わらないためです）。外したいときはルールのほうを直してください。手で付けた
ぶんだけを落としたいときは「すべてのタグを外す」が使えます。

なお、ファイルの中身で絞る `content:`、空フォルダーだけの `empty:`、タグ自身を指す `tag:` は、
自動付与ルールでは使えません。

### 編集用アプリ（エディター）

`E` キーで開くエディターを指定します。書かなければ Windows の関連付け（edit 動詞）に従います。

```toml
[editor]
command = '"C:\Program Files\Microsoft VS Code\Code.exe" -n'
multiple = "together"
confirm_threshold = 10
```

- `command` の書き方は下のビューアーとまったく同じです。**コマンドラインの前半部分**で、
  開くファイルのパスは実行時に引用符付きで末尾へ足されます。引数を付けられます。パスに
  空白を含む実行ファイルは自分で `"` で囲んでください（「参照…」で選べば自動で囲まれます）。
- `multiple` は、チェックで複数のファイルを選んでいるときに `E` を押した場合の動作です。

  | 値 | 動作 |
  | --- | --- |
  | `"focused"`（既定） | カーソル行の 1 件だけを開きます |
  | `"together"` | チェックしたすべてを 1 回で開きます（タブで並びます） |
  | `"separate"` | チェックしたすべてを 1 件ずつ別々に開きます |

  `"together"` は `command` を指定したときだけ働きます。指定していないときは `"separate"` と
  同じ動作になります（Windows の関連付けは 1 回に 1 ファイルしか受け取れないためです）。
- `confirm_threshold` は「この件数以上を開くときは確認する」件数です。既定は 10 件で、`0` を
  書くと確認しません。
- 設定ダイアログの「外部アプリ › エディター」からも指定できます。

閲覧専用アプリ（`V`）は複数選択に対応していません。1 ファイルを見るための道具だからです。

### 差分ツール

「差分ツールで比較」（メニューの「ツール」、またはコマンドパレットで `compare-files`）が、2 つのファイル
（または 2 つのフォルダー）を渡す外部ツールを指定します。

```toml
[diff]
command = '"C:\Program Files\WinMerge\WinMergeU.exe" /u /e'
```

- 書かなければ **WinMerge を自動検出**します（Program Files などにある `WinMergeU.exe`）。見つかれば
  `/u` を付けて起動します。WinMerge 以外を使うときや、別のオプションを付けたいときだけ書いてください。
- `command` の書き方はエディター・ビューアーとまったく同じで、**コマンドラインの前半部分**です。比較する
  2 つのパスは、左・右の順に引用符付きで末尾へ足されます。引数を付けられます。パスに空白を含む実行
  ファイルは自分で `"` で囲んでください（「参照…」で選べば自動で囲まれます）。
- 例（Beyond Compare）: `command = '"C:\Program Files\Beyond Compare 5\BComp.exe"'`
- 例（VS Code）: `command = '"C:\Program Files\Microsoft VS Code\Code.exe" --diff'`
- **何を比較するか**: アクティブなペインでちょうど 2 件をマークしていればその 2 件です。そうでなければ、
  左右のペインそれぞれのカーソル項目（そのペインでマークが 1 件だけあればそれ）を比較します。左は
  画面の左のペインです。ファイルとフォルダーの組み合わせは比較できず、フォルダーの比較はローカル同士だけです。
- **クラウド・SFTP・書庫の中のファイル**も比較できます。いったん一時フォルダー（`%TEMP%\nextfiler-diff`）へ
  取得してから差分ツールへ渡します（取得中は進捗が出て、途中で中止できます）。取得したファイルは
  **読み取り専用**です——差分ツールで編集して保存しても元のファイルには戻らないためです（WinMerge では保存しようとすると警告が出ます）。一時ファイルは、
  取得から 24 時間を過ぎたものを NextFiler が起動時と次の比較のときに消します。
- 既定のキーはありません。メニューかコマンドパレットから実行するか、`[keybindings]` で割り当ててください。
- 設定ダイアログの「外部アプリ › 差分ツール」からも指定できます。

### 閲覧用アプリ（ビューアー）

`V` キーで開くアプリを登録します。関連付けとは無関係に、NextFiler の中だけで決まります。

```toml
[viewer]
command = '"C:\Program Files\Notepad++\notepad++.exe" -multiInst'
```

- 値は**コマンドラインの前半部分**です。開くファイルのパスは実行時に引用符付きで末尾へ
  足されるので、ここには書きません。
- 引数を付けられます。
- **パスに空白を含む実行ファイルは自分で `"` で囲んでください。** 設定ダイアログの「参照…」で
  選んだ場合は必要に応じて自動で囲まれます。

#### 拡張子で開くアプリを変える

巨大なログは高機能なテキストビューアー、バイナリは Hex エディター、画像は画像ビューアー、と
いった振り分けを 1 つの `V` キーでできます。

```toml
[[viewer.rules]]
patterns = "*.log;*.txt"
command = '"C:\tools\largefileviewer.exe" -readonly'

[[viewer.rules]]
patterns = "*.bin;*.dat"
command = '"C:\tools\hexedit.exe"'
```

- **書いた順に上から判定し、最初に当てはまった行のアプリで開きます。** どれにも当てはまらな
  ければ、上の `[viewer] command` で開きます。
- 対象のファイル名の書き方は**即時フィルター（`/`）の名前の部分と同じ**です（`size:` のような条件は書けません）。
  - `*` や `?` を含む書き方は、ファイル名**全体**に対する指定になります（`*.log` は拡張子が
    log のものだけ）。この書き方のときだけ、`;` で区切って複数書けます。
  - 含まない書き方は名前の**一部**として、書いたとおりに探します。`log` と書くと `catalog.txt`
    にも当たるので、拡張子だけに効かせたいときは `*.log` と書いてください。
  - **`log;txt` のように `*` や `?` を使わずに `;` で並べても、区切りとしては働きません**
    （`log;txt` という並びを探すことになり、どのファイルにも当たりません）。`*.log;*.txt` と
    書いてください。
  - `m/^img\d+/` のように `m/` と `/` で囲むと、正規表現で指定できます。
- `command` の書き方は上と同じです（前半部分だけ・引数を付けられる・空白を含むパスは `"` で
  囲む）。
- **同じ行に 2 つ以上のアプリを書くと、`V` を押したときにどれで開くかを選ぶメニューが出ます。**
  2 つ目以降は `commands` に並べます（[開くアプリ](#開くアプリ拡張子ごとの割り当て)と同じ
  書き方です）。

  ```toml
  [[viewer.rules]]
  patterns = "*.bin;*.dat"
  command = '"C:\tools\hexedit.exe"'
  commands = ['"C:\tools\binviewer.exe"']
  ```

- 設定ダイアログの「外部アプリ › ビューアー」からも、追加・編集・並べ替えができます。並び順が
  そのまま判定の順番です。

`V` が働かない条件は [困ったときは](troubleshooting.md#the-viewer-does-not-open-with-the-v-key) を
参照してください。

### 開くアプリ（拡張子ごとの割り当て）

`Enter`・ダブルクリック・`X` キーでファイルを開くときのアプリを、ファイル名ごとに決められます。
**Windows の関連付けは変えません。** ここに当てはまる行があるときだけそのアプリで開き、無ければ
これまでどおり関連付けで開きます。

```toml
[[open_rules]]
patterns = "*.md;*.markdown"
command = '"C:\tools\marktext.exe"'

[[open_rules]]
patterns = "*.log;*.txt"
command = '"C:\tools\largefileviewer.exe" -readonly'
```

- **書いた順に上から判定し、最初に当てはまった行のアプリで開きます。** どれにも当てはまらな
  ければ Windows の関連付けで開きます。
- **同じ行に 2 つ以上のアプリを書くと、開くときにどれで開くかを選ぶメニューが出ます。**
  2 つ目以降は `commands` に並べます。

  ```toml
  [[open_rules]]
  patterns = "*.md;*.markdown"
  command = '"C:\tools\marktext.exe"'
  commands = ['"C:\Program Files\Microsoft VS Code\Code.exe"', 'notepad.exe']
  ```

  メニューは書いた順に並び、先頭 9 個は数字キーでも選べます。`Esc` で閉じれば何も起動しません。
  設定ダイアログからも作れます——「起動するアプリ」の欄は**1 行に 1 つ**で、2 行以上書けば
  メニューが出ます（「参照…」で選んだアプリは末尾の行に足されます）。
- **別々の行に同じパターンを書いてもメニューは出ません。** 当たるのは最初の 1 行だけです。
  選ばせたいアプリは**同じ行にまとめて**書いてください。
- 対象のファイル名の書き方は[閲覧用アプリ](#拡張子で開くアプリを変える)とまったく同じです
  （`*` や `?` を含めれば名前全体に対する指定で `;` で複数書ける、含まなければ名前の一部、
  `m/…/` で囲めば正規表現）。
- `command` は**コマンドラインの前半部分**です。開くファイルのパスは実行時に引用符付きで末尾へ
  足されるので、ここには書きません。引数を付けられます。パスに空白を含む実行ファイルは自分で
  `"` で囲んでください（「参照…」で選べば自動で囲まれます）。
- 設定ダイアログの「外部アプリ › 開くアプリ」からも、追加・編集・並べ替えができます。並び順が
  そのまま判定の順番です。
- **クラウドや書庫の中、ごみ箱の項目には効きません。** 外部のアプリへ渡せる Windows のパスが
  無いためで、これらはこれまでどおりブラウザーや Office で開きます。
- **ショートカット（`.lnk`）は、ショートカット自身の名前で判定します。** リンク先がフォルダーなら
  そのフォルダーへ移動しますが、ファイルを指すショートカットはショートカットのまま Windows へ
  渡します（そうしないと、ショートカットに設定した引数や作業フォルダーが失われるためです）。
  つまり `*.md` の行を書いても、`report.md` へのショートカットは関連付けで開きます。
  ショートカット自体を振り分けたいときは `*.lnk` と書いてください。

`V` キー（[閲覧用アプリ](#閲覧用アプリビューアー)）と `E` キー（[編集用アプリ](#編集用アプリエディター)）は
別々の設定です。同じファイルをどのキーで開くかで違うアプリを使い分けられます。

### 外部コマンドの登録

`Ctrl+U` を押すと、ここに登録した外部コマンドの一覧が出ます。書いた順にそのまま並びます。

```toml
[[user_commands]]
name = "差分を取る"
alias = "win-merge"
program = 'C:\Program Files\WinMerge\WinMergeU.exe'
args = "$D $O"

[[user_commands]]
name = "エディターで開く"
program = "notepad.exe"
args = "$MF"
working_dir = "$D"
context_menus = ["item", "tree"]

[[user_commands]]
name = "画像を開く"
program = 'C:\tools\imageviewer.exe'
args = "$F"
patterns = "*.png;*.jpg"
```

引数に書ける置き換え文字:

| 書き方 | 置き換わるもの |
| :--- | --- |
| `$F` | カーソル位置の項目のフルパス |
| `$N` | カーソル位置の項目の名前 |
| `$D` | いま開いているフォルダー |
| `$O` | 反対側のペインのフォルダー |
| `$MF` | 印を付けた項目すべて（件数ぶんの引数に広がります） |
| `$OF` | 反対側のペインのカーソル位置の項目のフルパス |
| `$OC` | 反対側のペインのカーソル位置の項目の名前 |
| `$OX` | 反対側のペインのカーソル位置の項目の名前（拡張子なし） |
| `$MO` | 反対側のペインで印を付けた項目すべて |
| `$I` | 実行するときに入力欄を出して、打った文字 |
| `$~` | NextFiler 本体（`nextfiler.exe`）があるフォルダー |
| `$$` | `$` そのもの |
| `%名前%` | 環境変数の値（例: `%USERPROFILE%`） |

- 左右のペインで選んだファイルを比べたいときは `args = "$F $OF"` のように書きます。
  反対側のペインの項目（`$OF` / `$OC` / `$OX` / `$MO`）は、2 ペインで表示しているときだけ使えます。
- `$I` を書いた登録は、実行するたびに入力欄が出ます（最初はカーソル位置の項目の名前が
  入っています）。キャンセルすると何も起動しません。何も入力せずに OK したときも起動しません。
  何か所に書いても、印を付けて 1 件ずつ起動するときも、尋ねるのは 1 回だけです。
- `$` で始まる置き換え文字は引数と作業フォルダーの欄だけで使えます（実行ファイルの欄では
  置き換えません）。
- 作業フォルダーの欄の `$MF` / `$MO` は、指す項目が 1 件のときだけ使えます。`$MF` は印が
  1 件以下のときや `per_item = true` で 1 件ずつ起動するとき、`$MO` は反対側のペインの印が
  1 件以下のときです（`$MO` は `per_item = true` でも 1 件ずつにはなりません）。2 件以上を
  指すときは起動せず、その旨を知らせます。
- `%名前%` は引数・作業フォルダー・実行ファイルの欄で使えます。置き換えた値には引用符を
  付けないので、空白を含むかもしれないときは `"%名前%"` と囲んでください。ない名前は
  `%名前%` のまま渡ります。ファイル名に含まれる `%` は置き換えません。

印を付けた項目を**1 件ずつ別々に**渡したいときは `per_item = true` を書きます。

```toml
[[user_commands]]
name = "画像を変換"
program = 'C:\tools\convert.exe'
args = "$F"
per_item = true
```

- 印を 3 件付けて実行すると、`convert.exe` が**3 回**起動します（1 回に 1 ファイル）。
  `$MF` は逆に、1 回の起動でまとめて全部を渡します。1 ファイルずつしか受け取らないツールや、
  引数が長くなりすぎるときはこちらを使ってください。
- 各回の `$F` / `$N` / `$MF` はその 1 件を指します。`$D` と `$O` はフォルダーなので変わりません。
  反対側のペインの項目（`$OF` など）・`$I`・`$~` も毎回同じです。
- **`$F` / `$N` / `$MF` のどれも使っていない登録は繰り返しません。** 渡すファイルが引数に
  出てこないので、同じものを何度も起動するだけになるためです。
- 起動する順番は一覧の並び順です。**ただし前のアプリが終わるのを待ちません**（待っている間
  NextFiler が固まってしまうため）。
- 途中の 1 件が起動できなくても残りは続けます。うまくいかなかったことは最初の 1 件だけ
  お知らせします。
- フォルダーツリーを右クリックして実行したときは対象がそのフォルダー 1 件なので、1 回だけ
  起動します。
- **起動が 10 回以上になるときは確認します。** 回数は設定ダイアログの
  「外部アプリ › ユーザーコマンド」か、`config.toml` の次の書き方で変えられます（`0` で確認しません）。

```toml
[user_command]
confirm_threshold = 10
```

- **引用符は NextFiler が付けます。** `args` に自分で `"` を書くと二重になってしまいます。
- `alias` に英単語の名前を付けると、コマンドパレット（`:`）から名前で実行したり、
  [キーに割り当てたり](keyboard.md#changing-key-bindings) できます。付けなければ `Ctrl+U`
  の一覧専用です。
- `patterns` を書くと、**その名前のファイルにカーソルがあるときだけ**一覧に出ます。
  書き方は[開くアプリ](#開くアプリ拡張子ごとの割り当て)と同じです（`*.png;*.jpg` のように
  書き、`m/…/` の正規表現も使えます）。書かなければこれまでどおり常に出ます。右クリックメ
  ニューにも同じように効き、一覧の余白（対象が決まらない場所）では `patterns` を書いた登録
  は出ません。
  - `alias` で名前を指定して実行するときは絞り込みません（名指ししているものを黙って
    動かさないほうが分かりにくいためです）。
- `when` を書くと、**その条件に当たる項目のときだけ**一覧に出ます。検索の絞り込みと同じ
  条件文字列です（`type:image`＝画像だけ、`size:<10MB`＝10MB 未満だけ、`attr:hidden`＝隠し
  ファイルだけ、など。空白で区切ると全部に合うときだけ出ます）。
  `patterns`（ファイル名）と一緒に書くと、両方に当てはまったときだけ出ます。
  - 一覧や `Ctrl+U` では、**印を付けた項目が全部当てはまったときだけ**出ます（1 件でも
    当てはまらなければ出ません。印が無ければカーソルのある項目で判断します）。フォルダーツリーやタブでは名前とフォルダーとしてだけ
    見るので、サイズや日付、属性を条件にした `when` はそこには出しません。
  - 写真や曲の情報（`width:` / `height:` / `taken:` / `title:` / `artist:` / `album:` /
    `pages:`）も書けますが、一覧が**その情報を既に読み込んでいるときだけ**判断できます
    （その情報で並べ替え・グループ化・絞り込みをしているとき、またはその情報を条件にした
    タグの自動付与ルールが効く場所にいるとき）。読み込んでいない項目では、そのコマンドは
    出ません（メニューを開くたびにファイルを読むと遅くなるため）。
  - タグや、中身を読む・配下を数える条件（`tag:` / `content:` / `empty:` / `in:` / `exclude:`）
    は使えません。それだけを書いた場合は絞り込みなしとして扱います。
  - `alias` で名前を指定して実行するときは、`patterns` と同じく絞り込みません。
- `context_menus` を書くと、右クリックしたときのメニューの末尾にも出ます。
  `"item"` は一覧の項目の上、`"background"` は一覧の余白、`"tree"` は左のフォルダーツリー、
  `"tab"` はタブです。並べて書けばその全部に出ます。設定ダイアログの
  「外部アプリ › ユーザーコマンド」からはチェックボックスで選べます。ツリーで出るのは
  **フォルダーの行の上を右クリックしたとき**、タブで出るのは**タブそのものを右クリック
  したとき**だけです——何も無いところ（余白）のメニューには対象になるフォルダーが
  無いので出ません。
- **ツリーやタブから起動したときは、対象が右クリックしたフォルダーになります。** `$F` と
  `$D` はどちらもそのフォルダー、`$MF` はその 1 件だけ、`$O` は反対側のペインのフォルダーです
  （一覧のカーソル位置は使いません）。タブの場合は**押したタブが開いているフォルダー**で、
  いま表に出ているタブではありません。ピン留めなどの見出しやクラウド上のフォルダーには
  Windows のパスが無いので、そこで選ぶと「ローカルのファイルだけです」と出ます。
- `alias` を付けた登録は、**アドレス欄にその名前を打って `Enter`** でもすぐ起動します
  （`win-merge` と打つ → WinMerge が開く）。起動するのは登録した名前とぴったり同じときだけで、
  `\` や `:` を含む文字列・大文字混じりの文字列はこれまでどおりパスとして扱われます。
- 名前が空の登録と、実行ファイルと手順（`steps`）のどちらも無い・両方ある登録は一覧に出ません。

#### 内蔵コマンドをまとめて実行する

`program` の代わりに `steps` を書くと、外部プログラムではなく **NextFiler の内蔵コマンドを順に**
実行する登録になります。コマンド名はコマンドパレット（`:`）に出てくる名前です。

```toml
[[user_commands]]
name = "全部選んでコピー"
steps = ["select-all", "clipboard-copy"]
```

- `program` と `steps` は**どちらか一方**だけ書きます（両方・どちらも無いと登録として使えません）。
- 書けるのは内蔵コマンドだけです。ほかのユーザーコマンドの `alias` は書けません。
- 実行する前に名前をすべて確かめ、**1 つでも見つからなければ何も実行しません**。
- 各ステップは、そのときのフォーカスと選択に対して実行されます。`args`・`working_dir`・
  `per_item`・マクロは使いません。
- ツリーやタブの右クリックメニューから実行しても、右クリックした場所ではなく、
  一覧のフォーカスと選択に対して実行されます。
- 前のステップが落ち着く（コピーなどの処理が終わる、開いたダイアログが閉じる、
  フォルダーの読み直しが済む）のを待ってから、次のステップを実行します。
- 次のときは、残りのステップを実行せずに止めます: 処理が失敗した・取り消された、
  次のステップがその時点では使えない状態だった、ダイアログを開いたのに何も実行せずに閉じた
  （キャンセルとみなします）。なお、OK を押しても処理が起きないダイアログの後でも止まります。
- 同時に動かせる列は 1 本です。動いている間にもう一度（どの手順の登録でも）実行すると、
  新しい列は始まらず、**動いている列が止まります**。待ちが終わらないときの止め方です。
- 設定ダイアログの「手順」欄には、内蔵コマンド名を**空白で区切って**書きます
  （例: `select-all clipboard-copy`）。「実行ファイル」欄は空にしてください。

### ローマ字で日本語ファイル名を検索する（migemo）

`Shift` + 英字（修飾キーは[変えられます](keyboard.md#changing-the-modifier-key-of-jump-to-item-search)）の検索を、ローマ字入力のまま日本語のファイル名に当てられるようになります
（`kessan` と打って「決算資料.xlsx」へ飛ぶ）。

**辞書は付属していません。** 別途入手した辞書ファイルの場所を指定したときだけ有効になります。

#### 辞書を入手する

読み込めるのは**プレーンテキスト形式**の辞書（`migemo-dict`）です。バイナリ形式の
`migemo-compact-dict` は読めません。

| 配布元 | ライセンス | 規模 |
| --- | --- | --- |
| [yet-another-migemo-dict](https://github.com/oguna/yet-another-migemo-dict) | BSD-3-Clause | 約 89,000 読み / 2.6MB |
| [migemo-dict-latest](https://github.com/oguna/migemo-dict-latest) | GPL | 約 160,000 読み / 5.0MB |
| [C/Migemo](https://github.com/koron/cmigemo) 同梱の辞書 | GPL | — |

どれもリリースの `migemo-dict.zip` を展開すると `migemo-dict` というファイルが出てきます。
好きな場所に置いて、そのパスを指定してください。

選び方の目安:

- 語彙が広いのは GPL 版です。当たりはこちらのほうが良くなります。
- BSD 版は 1 つの漢字に多くの読みが登録されているため、**関係なさそうな項目にも当たる**ことが
  あります（「決」が「しゃく」でも引けるなど）。これは辞書データの性質です。
- どちらでも「けっさん → 決算」のような基本的な変換は引けます。

#### 設定する

```toml
[migemo]
enabled = true
dict_path = 'C:\tools\migemo\migemo-dict'
```

> **パスは `'` （シングルクォート）で囲んでください。** `"` で囲むと `\t` などが特殊な文字と
> 解釈され、設定ファイル全体が壊れます。

- 辞書を指定しない間も、これまでどおり英字だけで照合します。機能が落ちることはありません。
- 辞書は起動後に裏で読み込まれます。読み終わるまでは英字だけで照合します。
- 読み込みの結果（登録件数や失敗の理由）は設定ダイアログの「検索 › インクリメンタルサーチ」に表示されます。

辞書を差し替えたときの反映のさせ方:

| 状況 | 反映のさせ方 |
| --- | --- |
| 別のパスへ置いた | 設定ダイアログでパスを変えて「OK」 |
| 前回の読み込みが失敗していた（置き忘れ・パスの間違いを直した） | 設定ダイアログで「OK」（パスは変えなくて構いません） |
| 同じパスのまま中身だけを差し替えた | NextFiler を再起動する |

### 検索に Everything を使う

[voidtools Everything](https://www.voidtools.com/) が常駐していれば、ローカルフォルダーの
検索（`S` キー / `search://`）はフォルダーを走査せず Everything の索引から答えます。大きな
ドライブほど速くなり、結果はこれまでどおりの走査と同じです。

**既定でオンです。** Everything が入っていない・起動していない環境では何も変わりません
（索引が無ければ、これまでどおりフォルダーを走査します）。Everything が索引しない場所
（ネットワークドライブ・除外フォルダー）や、索引で表せない条件（`content:` / `empty:folders` /
`;` や `[` を含むワイルドカード・`m/…/` の正規表現）も自動的に走査へ切り替わります。見つかる
結果は変わらず、速さだけが違います。`*.docx` のような単純なワイルドカードは索引から答えます。

設定ダイアログの「検索 › 索引」でオン/オフを切り替えられ、常駐している Everything の版が
表示されます。`config.toml` で切るには:

```toml
[search]
everything = false
```

### 更新の確認

```toml
[update_check]
enabled = true
```

詳しくは [インストールと起動](installation.md#checking-for-updates) を参照してください。

### タスクバーのジャンプリスト

タスクバーのアイコンを右クリックしたときに出る一覧に、「ピン留め」と「最近使った場所」を
載せます。

```toml
[jump_list]
recent_enabled = false   # 「最近使った場所」を載せない
```

「ピン留め」はこの設定の影響を受けません。

### 常駐して使う（スタートアップ・タスクトレイ・グローバルホットキー）

設定ダイアログの「全般 › 起動」から、次の 3 つを個別に有効にできます（既定はすべてオフ）。

- **Windows へのサインイン時に起動する**: チェックすると、サインインのたびに NextFiler が
  自動で起動します。「閉じる・最小化でタスクトレイに格納する」も有効なら、起動時にウィンドウを
  表示せずタスクトレイに格納された状態で静かに始まります（タスクトレイのアイコンをクリックする、
  グローバルホットキーを押す、アイコンを右クリックして「開く」を選ぶ、のいずれかで画面に出せます）。
  格納が無効なら、従来どおりウィンドウが開いた状態で起動します。
- **閉じる・最小化でタスクトレイに格納する**: チェックすると、× ボタン・`Alt+F4`・最小化・
  `Esc` の終了確認のいずれでもウィンドウは閉じず、タスクトレイへしまわれます（アプリは
  動いたままです）。タスクトレイのアイコンをクリックする、後述のグローバルホットキーを押す、
  アイコンを右クリックして「開く」を選ぶ、のいずれでも元どおり画面に戻せます。
- **前面化するグローバルホットキー**: NextFiler がどこにいても（他のアプリを使っていても）
  指定したキーの組み合わせで画面の一番手前に呼び出せます。「閉じる・最小化でタスクトレイに
  格納する」が有効なら、NextFiler が手前にあるときに同じキーを押すとタスクトレイへしまわれます
  （同じキーで呼び出しと格納を往復できます）。格納が無効なら呼び出すだけです。ホットキー欄を
  クリックして組み合わせを押すと登録され、`Backspace` で解除できます。`Ctrl` か `Alt` と組み合わせる
  必要があり（`Shift` だけでは他のアプリの文字入力を奪ってしまうため登録できません）、
  `Ctrl+Shift+英字`（インクリメンタルサーチ用に予約。修飾キーを変えた場合は変えた先 + 英字）や `Alt+F4` のような組み合わせ、テンキーや
  記号キーは使えません。他のアプリが同じ組み合わせをすでに使っていると登録できず、通知で
  知らせます。
- トレイへの格納は、トレイアイコンが表示できているときだけ働きます。サインイン直後などで
  アイコンを出せなかったときは × で普通に閉じ、通知で知らせます。

`config.toml` では `[resident]` セクションです。

```toml
[resident]
tray = true
hotkey = "Ctrl+Shift+F9"
```

タスクトレイに格納しているときにアプリを終えるには、メニューバー「ファイル」→「終了」か、
タスクトレイアイコンを右クリックして「終了」を選びます。タスクトレイのメニューには
「開く」「新しいウィンドウ」に加えて、タスクバーの「ピン留め」「最近使った場所」
（[タスクバーのジャンプリスト](#タスクバーのジャンプリスト)）と同じ場所の一覧も並びます。

Windows へのサインイン時の起動だけは `config.toml` に持ちません。有効・無効は Windows の
スタートアップ登録そのものが真実で、設定ダイアログはそれを直接読み書きします。

以前のバージョンで「Windows へのサインイン時に起動する」を登録した人も、設定ダイアログを一度
開いて OK で閉じ直せば、上で説明した新しい形（トレイ格納が有効ならウィンドウを表示せず起動する）
に更新されます。

### キーの割り当て

[キーボードショートカット](keyboard.md#changing-key-bindings) を参照してください。

## 設定を持ち出す・戻す

設定一式を 1 つの zip にまとめて書き出せます。新しいマシンへ移るとき、設定を変える前に
控えを取っておきたいとき、複数のマシンで同じ設定を使いたいときに使えます。

- 設定ダイアログの **「全般 › バックアップ」**
- メニューの **「設定」→「設定を書き出す...」/「設定を読み込む...」**（コマンドパレットからは
  `settings-export` / `settings-import`）

**入るもの**

- `config.toml`（キーの割り当て・配色・登録フォルダー・ビューアー・ユーザーコマンドなど、
  この文書に出てくる設定のすべて）
- `tags.toml`（[ファイルタグ](#ファイルタグ)）
- `tab_sets.toml`（タブセット。無い環境では入りません）

**入らないもの**

クラウドや接続（SFTP / FTP / WebDAV / SMB / S3 / Seafile / MEGA）の**認証情報**は入りません。Windows の機能で
**このマシンでしか復号できない**形に暗号化して保存されているため、持ち出しても別のマシンでは
使えないからです。SSH のホスト鍵や証明書の信頼も同じ理由で入りません。移行先では、これらは
最初の接続時に改めて入力してください。

**読み込むときに知っておくこと**

- **アーカイブに入っているファイルだけ**が置き換わります（たとえば `tab_sets.toml` が入っていない
  アーカイブを読み込んでも、今のタブセットは残ります）。置き換える前の内容は、同じフォルダーに
  `.preimport` を付けた名前で 1 世代だけ残ります（`config.toml.preimport`）。
- 配色・フォント・言語・登録フォルダー・タグ・キーの割り当てなどは、再起動しなくても**すぐ反映
  されます**。
- ウィンドウの位置や開いていたタブは、今の画面の状態が優先されます（読み込んでも今開いている
  窓は動きません）。
- 書き出されるのは**保存済みの設定**です。設定ダイアログで変更した内容も書き出したいときは、
  先に「OK」で保存してください。

## アプリが自動で書く項目

次の項目はアプリが起動・終了のたびに書き換えます。手で編集する必要はありません。

- ウィンドウの位置・大きさ・最大化の状態
- 開いていたタブとフォルダー、ペインの分割位置
- フォルダーごとの表示設定（表示モード・並び順・列の幅・隠しファイルの表示）
  - 表示を変えすぎて元に戻せなくなったフォルダーは、「表示」メニューの
    **「このフォルダーの表示設定を既定に戻す」** で戻せます（そのフォルダーぶんだけが消え、
    他のフォルダーは変わりません）。
- 登録フォルダーとピン留め
- 移動の履歴、アドレスバーの入力履歴
- 圧縮ファイル内の日本語ファイル名を読むための文字コード（初回起動時に Windows の設定から
  決まります）
- タブにつけた色や名前（`[[tab_decorations]]`）
- 一括リネームで保存したプリセット（`[[batch_rename_presets]]`。一括リネームのダイアログで
  保存・削除したときだけ更新されます）
- 表示メニューで選んだビューの既定（`[view_defaults]`）
- 圧縮・展開・フォルダー作成のダイアログで前回選んだ内容（`last_compress_format` /
  `last_compress_level` / `last_extract_skip_single_root` / `last_create_dir_enter_created`）
- 更新の確認を最後に行った時刻（`[update_check]` の `last_checked`）
- サイドペインのプレビューを別窓にしているか、別窓を最前面にするか、別窓の位置と大きさ
  （`preview_floating` / `preview_window_topmost` / `preview_window_bounds`）
- フォルダーツリーの開いているフォルダー（`expanded_tree_nodes`）と、畳んだ見出し
  （`collapsed_tree_sections`）
- 設定ファイルの版（`version`）。保存のたびに現行の版へ書き直されます
- 上の移動の履歴・入力履歴とあわせて、フォルダーごとのカーソル位置・ドライブごとの最後のフォルダー・
  除外してコピー / 移動の入力履歴（いずれも `[history]`）

## 設定ファイルが壊れたときの動き

次のどちらかの場合、NextFiler は**すべての設定を既定値にして起動**し、お知らせを表示します。

- TOML として読めない（書き方が壊れている）。
- TOML としては読めても、値の型が合っていない（たとえば `[window]` の `width = "wide"` のように、
  数値の項目に文字列を書いた）。

このとき、元のファイルは `config.toml.invalid` として同じフォルダーに残されます。**値の型が合わない
項目が 1 つあるだけでも、他の設定を含めて既定に戻ります。**

対処は [困ったときは](troubleshooting.md#a-setting-i-changed-has-no-effect) を参照してください。
