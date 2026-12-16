# Keyboard Shortcuts

A list of the keyboard shortcuts available in NextFiler.

**The same list can also be opened inside the app with `F1`** (#906). That list is grouped by
category, available in every UI language, and reflects keys reassigned in `[keybindings]` of
`config.toml` as they are. This document is a reading aid that explains the default bindings and
their background (the fallback rules and the breakdown of what happens in the tree).

## General / Navigation

| Key | Action |
| :--- | :--- |
| **F1** | Open the keyboard shortcuts list (close it with `Esc`). **Works even while typing in the address bar** (the only command derived from the binding table that does not depend on focus). However, **it does not work during in-place editing in the view (`F2`)**, because moving the focus to a dialog would commit the rename with the half-typed name. It can also be opened from the menu bar's "Help > Keyboard Shortcuts" and from the command palette |
| **Space** | Toggle the selection state |
| **Enter** | Open the item on the cursor row (navigate into a folder, run a file) |
| **Backspace** | Go to the parent folder. When the setting `[filter] clear_on_go_up` (default off) is on, while the list is narrowed by a quick filter the key is spent on **clearing the filter first**, and pressing it again goes to the parent folder. **A held filter (#1347) is not cleared**: the held matching term stays in effect when you change folders. When the setting `[navigation] root_backspace_drives` (default off, #1482) is on, in a place that has no parent (the root of a UNC share, the root of a cloud, `cloud://`, and so on) it goes to `drives://` (the drive list). For details see [commands.md § Go to Parent Directory](commands.md#go-to-parent-directory) |
| **↑ / ↓** | Move the cursor up and down. It stops at the ends. When the setting `[navigation] wrap_cursor` (default off, #1482) is on, pressing `↑` at the top or `↓` at the bottom wraps to the opposite end (it does not wrap with `Shift` or with `PageUp` / `PageDown`) |
| **← / →** | In the details view they do nothing by default (they collapse / expand while the groups are shown, and move horizontally in the grid). When the setting `[navigation] side_arrow_go_up` (default off, #1482) is on, in a details view that is not showing groups **`←` in the left pane and `→` in the right pane** go to the parent folder. For details see [configuration.md, 1.17](configuration.md#117-default-navigation-behavior-navigation) |
| **F5** | Refresh to the latest information (re-enumerates the active pane; the active pane is the target even when the tree has the focus) |
| **Alt+←** | Go back in the history (active pane; the same command as the mouse's back button) |
| **Alt+→** | Go forward in the history (active pane; the same command as the mouse's forward button) |
| **Alt+↓** | Open the history list in a popup and go directly to the point you pick (active pane; the digit keys `1` to `9` choose immediately). For details see [commands.md § History List](commands.md#history-list) |
| **\\ (backslash)** | Go to the root of the drive |
| **Ctrl+←** | Go to the root of the previous available drive (in drive-letter order, skipping drives with no media; pressed at the first one it wraps around to the last). For details see [commands.md § Go to Previous / Next Drive](commands.md#go-to-previous--next-drive) |
| **Ctrl+→** | Go to the root of the next available drive (skipping drives with no media; pressed at the last one it wraps around to the first) |
| **Home** | Mark all / unmark all |
| **Shift+Home** | Invert the marks (every item except `..` is inverted individually) |
| **Ctrl+Home** / **Ctrl+End** | Move the cursor to the first / last item (#1390; marks are not touched). When the tree has the focus, it moves to the first / last node. For details see [commands.md § Go to First / Last](commands.md#go-to-first--last) |
| **Ctrl+Shift+Home** / **Ctrl+Shift+End** | Move to the first / last item while extending a range selection (the checks along the way follow; existing marks outside the range are kept). In the tree it only moves, without a range selection |
| **G** | Mark by pattern. Enter a pattern in the address bar and press Enter to mark the matching items (by default this adds to the existing marks). `-D` / `-F` limit the kind, `-U` unmarks, `-!` inverts, and `m/…/` is a regular expression. The previous pattern is restored in the input field. Registered presets are called from "Mark by Preset..." (menu / command palette). For details see [the command specification](commands.md#mark-by-pattern) |
| **Tab** / **Shift+Tab** | Cycle the focus (address bar → command bar → folder bar (only while shown; #1431) → tree view → Pane 0 → Pane 1 → preview → address bar). `Shift+Tab` goes the other way round. When the tree view is hidden, the tree view is skipped (likewise the preview drops out of the order while it is closed; #1362). Stopping at the address bar puts it in path edit mode (the current path is fully selected), and leaving it returns to the breadcrumb display. Only during the filter / command palette / search / mark input modes does `Tab` return to the calling view. **While the subfolder completion candidates are open in the address bar, `Tab` confirms a candidate** (#1377; it is consumed before the focus cycle). For details see [commands.md § Switch Pane](commands.md#switch-pane) |
| **F6** | Move the focus to the opposite pane (#1404). It does not change the displayed paths, and goes back and forth between the panes only, without passing through the bar, the tree or the preview. Because the "other" pane is decided relative to the active pane, it works even while you are in the tree or the address bar. **It also works while typing in the address bar and while in the preview body** (the same focus-independent allow list as `F1` / `F3`). In single-pane display there is nowhere to go, so it does nothing but show a toast. The absolute left / right commands `focus-left-pane` / `focus-right-pane` have no default keys; use the command palette or `[keybindings]`. For details see [commands.md § Focus Other Pane](commands.md#focus-other-pane) |
| **L** | Go to a specified location (Go to Location) |
| **Ctrl+B** | Open the bookmarks dialog (moved from `Shift+L` in #2585) |
| **Escape** | Show the exit confirmation dialog, and exit on "Yes". However, while any mode (path edit / quick filter / tree filter / search / command palette / mark / tab list), incremental search (#2276), a drag and drop or a rectangle selection is in progress, it only cancels that and no confirmation appears. **While a held filter (#1347) is active, an `Escape` with no mode releases the hold first** (no exit confirmation appears). For details see [commands.md § Exit Application](commands.md#exit-application) |
| **Shift+A-Z** | Start an incremental search (the same letter moves to the next match). For details see [incremental_search.md](incremental_search.md). The modifier key can be changed in `[incremental_search]` (#1380). Only during a search, `↑`/`↓` (previous / next match), `Ctrl+Space` (mark all matches), `Tab` (prefix match / substring match) and `Shift+Space` (restrict the target to the marked items) work (#2293; [Operations during a search](incremental_search.md#operations-while-searching-2293)) |
| **Ctrl+Shift+A-Z** | Reverse incremental search (move to the previous match). The modifier key can be changed independently of the forward direction |
| **/** | Quick filter. Narrows the current list by the entered term (`Enter` returns to the list and keeps the narrowing, `Escape` clears it; depending on the setting, `Backspace` can also clear it). While typing, **Shift+Enter** moves the current matching term to the held filter (pressing it with the input empty releases the hold). While a filter is held, `/` starts the input with the held term already in it (#1347). **`/` while the tree has the focus is `tree-filter`, which narrows the tree rather than the list** (#1447. `Enter` / `Shift+Enter` move the focus to the tree while keeping the narrowing, and `Escape` clears it. For details see [commands.md § Instant Filter](commands.md#instant-filter)) |
| **S** / **Ctrl+F** | Search mode. Enter a search term and press `Enter` to go to the `search://` result list (`Ctrl+F` is from #2587) |
| **Ctrl+L** | Focus the address bar and enter path edit mode (#2587; it can also be reached by cycling with `Tab`) |
| **Ctrl+A** | Select all (#2587; list only. In the tree it is only intercepted and nothing happens) |
| **Ctrl+Z** / **Ctrl+Y** | Undo / Redo (#2587; the bare `Z` / `Y` were removed in #2586) |
| **:** | Command palette. Narrows by command name and runs it (commands that have no key bound can also be run from here) |

**Note (#2585)**: The default start modifier of incremental search moved from `Ctrl` to `Shift`. All
26 `Shift`+letter keys are reserved for starting a search, and the default bindings that were there
have been set aside to the `Ctrl` tier (`Shift+C` → `Ctrl+K`, `Shift+M` → `Ctrl+M`,
`Shift+D` → `Ctrl+D`, `Shift+L` → `Ctrl+B`, `Shift+O` → `Ctrl+O`, `Shift+X` → `Ctrl+U`. The
permanent deletion on `Shift+Delete` remains). The default key of `Shift+Q` (manage cloud
connections) has been removed: it can be run from the Network menu's "Manage Cloud Connections..."
and from the command palette, and can be reassigned as `cloud-manage` in `[keybindings]`. A
`Ctrl`+letter that is not assigned **does not fall through to the bare-letter command and does
nothing** (`Ctrl+R` does not run the rename).

**Note**: [Toggle marks for the previous pattern](commands.md#toggle-last-pattern-mark) and
[Mark by folder comparison](commands.md#mark-by-folder-comparison) used to be assigned to **End** / **W**, but they have **no
default key** (#1525). The former only has a meaning right after confirming a pattern with **G**,
and the latter only works in dual-pane display, so we judged that they were not frequent enough to
justify occupying a bare alphanumeric key. Besides running them from "Edit > Select and Mark" and the command
palette (`:`), you can assign `mark-pattern-toggle` / `compare-mark` to any key in `[keybindings]`
of `config.toml`.

[Mark by Preset](commands.md#mark-by-preset) (#1487) is treated the same way and **has no default key**
(`mark-pattern-preset` in `[keybindings]`). It is a command that can do nothing while there are 0
registrations, so it does not take a bare key from the start.

**Note**: With this removal **End** went back to the control's default **move to the end**, but
because **Home** keeps its "mark all / unmark all" binding, it **does not move to the beginning**
(the bare keys are asymmetric). This follows the decision (#1379) to keep the FD /
AFx-style marking system as the core; the cursor jumps to the first / last item are provided
symmetrically as **Ctrl+Home** / **Ctrl+End** (a range selection with `Shift`) (#1390).

## File operations

| Key | Action |
| :--- | :--- |
| **A** | Change attributes (with multiple selection, in bulk / three states: set, clear, leave unchanged) |
| **B** | Duplicate |
| **C** | Copy |
| **Ctrl+C** | Copy to the clipboard (#2587; in the tree, the node selected in the tree is the target) |
| **Ctrl+X** | Cut to the clipboard (#2587; the target is the same as **Ctrl+C**) |
| **Ctrl+V** | Paste from the clipboard (#2587; the destination is the current folder of the active pane) |
| **Ctrl+K** | Copy with a bookmark chosen as the destination (`K` is for Kopy; moved from `Shift+C` in #2585) |
| **D** / **Delete** | Delete (to the Recycle Bin; can be undone) |
| **Ctrl+D** / **Shift+Delete** | Permanent deletion (does not go through the Recycle Bin; cannot be undone) |
| **E** | Edit |
| **I** | Show file information |
| **K** | Create a new folder (pressing **Shift+Enter** in the dialog moves the selected items into that folder together) |
| **M** | Move |
| **Ctrl+M** | Move with a bookmark chosen as the destination (moved from `Shift+M` in #2585) |
| **N** | Create a new file |
| **P** | Compress |
| **R** | Rename dialog (the batch rename dialog with multiple selection) |
| **F2** | Rename (in-place editing in the view: list / grid / tree. When it cannot start, for example with multiple selection, it goes to the same dialog as **R**). **During editing, `F2` = cycle the selection through stem → extension → whole name / `Tab`, `Shift+Tab` = confirm and go to the next / previous item (list / grid only) / `Esc` = cancel and keep the original name / `Enter` = confirm**. For details see [commands.md § Rename (edit in place)](commands.md#rename-edit-in-place) |
| **T** | Change timestamps (with multiple selection, in bulk / specify the creation, modification and access times individually, and choose between absolute values and a relative shift) |
| **U** | Extract |
| **X** | Run by specifying a file name |
| **Ctrl+U** | Open the user command launcher (pick an external command registered in the settings and start it; moved from `Shift+X` in #2585) |
| **Shift+F4** | Open a terminal here (the working directory is the current folder of the active pane; local / UNC only) |
| **Q** | Toggle bookmark |
| **^** | Toggle Pinned (adds to / removes from the "Pinned" section of the folder tree). In the US layout default it is **=** ([§ Symbol keys and physical layouts](#symbol-keys-and-physical-layouts), #1529) |
| **V** | Open the focused file with the viewer app registered in the settings |

**Note**: The pseudo nodes of the tree (section headings, drives, cloud roots, Pinned items) cannot
be renamed. Both **R** and **F2** do nothing (a Pinned item holds the path of a real folder, so the
dialog side blocks it as well). The Rename and Batch Rename entries of the menu bar, the command bar
and the palette are grayed out on these nodes (#2461).

**Note**: **Shift+F4** ([Open Terminal Here](commands.md#open-terminal-here)) is a binding modeled on Dolphin's
"Tools > Open Terminal" (#1494). It is the first application of the policy decided in the #1379
inventory, "do not hand out bare alphanumeric keys; take them from the `Shift` tier and the function
tier", and **the bare `F4` stays free** ([§ Keys that are free by default](#keys-that-are-free-by-default-1381),
table 1). The target is the current folder of the active pane, so the behavior is the same even when
the tree has the focus. When there is no real path that can be handed to a terminal (cloud /
archive / pseudo file system), a toast is shown by the same decision that grays out the menu
([commands.md § Open terminal here](commands.md#open-terminal-here)).

**Note**: **V** (viewer) is a "view-only app" slot that is independent of **X** (execute), which
follows the Windows association, and of **E** (edit), which uses the edit verb. It is registered in
the settings dialog under "External apps > Viewer", or in `[viewer]` of `config.toml`. The value is
a command-line prefix, and the path of the file to open is appended to the end in quotes (arguments
can be written too). **The app to open is decided by the name of the target**: the `[[viewer.rules]]`
are checked from the top, the first matching row is started, and if none matches it falls back to
`[viewer] command` (#1384. For details see
[configuration.md § 1.6](configuration.md#16-viewer-viewer)).

The target is only **the one item under the cursor in the active pane** (the same when the tree has
the focus). In the following cases it does not start, and tells you the reason in a toast.

- No viewer is registered (neither a rule nor `command` exists)
- The target is a folder
- The target is not a real local file (cloud / archive / pseudo file system / Recycle Bin), because
  there is no OS file system path to hand to an external process
- There are rules, but no row matches the name of the target, and `[viewer] command` is not
  registered either
- The assembled command line exceeds the 32,767-character limit of `CreateProcessW`

A hit row of a search result (`search://`) does start. The current location itself has no real
entity, but what is checked is whether **the target item** has an OS path (a search whose base is a
cloud does not start).

**Note**: **Ctrl+U** (user command) lists the external commands registered in the settings in a popup
at the top left of the active pane's list and starts the chosen one with arguments that contain the
selected files. It is the counterpart of **X** (run through the association) and corresponds to "run with a registered
external tool". It is registered in the settings dialog under "External apps > User commands", or in
`[[user_commands]]` of `config.toml`. The arguments can contain `$F` (full path of the cursor item),
`$N` (name), `$D` (current folder), `$MF` (all checked items) and `$O` (opposite pane), the items of
the opposite pane (`$OF` / `$OC` / `$OX` / `$MO`), input at run time (`$I`), the NextFiler folder
(`$~`) and environment variables (`%NAME%`) (#1537), and NextFiler adds the quoting. If you give a
registration an `alias` (an English-word name), you can also run it directly by name from the command
palette (`:`), or assign it to an individual key in `[keybindings]` (#1344). For details see
the [user command specification](user_commands.md).

**Note**: In #2587 clipboard copy / cut / paste got **`Ctrl+C` / `Ctrl+X` / `Ctrl+V`** as their
defaults (the same spelling as Explorer, but a binding chosen because of how frequently they are
used; principle 3). When the tree has the focus, `Ctrl+C` / `Ctrl+X` target **the node selected in
the tree**, and the destination of `Ctrl+V` is **the current folder of the active pane** in both the
tree and the list (the same as the menu). When the address bar, the preview or an input field has the
focus, the EDIT default behavior (cutting / copying / pasting text) takes effect and these bindings
do not apply.
[Paste into Selected Folder](commands.md#paste-into-selected-folder) (`paste-into-folder`, #1501) **has no default key**: it is
not a case for spending a free key on a variant that differs only in its destination (principle 1).
The permanent entry points are the menu bar's "Edit", the context menu and the command palette
(`:`), and it can be assigned to any key from `[keybindings]`.

**Note**: Copying the full path / the name to the clipboard used to be assigned to **V** /
**Shift+V**, but because **V** was given to the viewer they have no default key. Besides running them
from the command palette (`:`) and the right-click menu, you can assign `copy-path` / `copy-name` to
any key in `[keybindings]` of `config.toml`.

**Note**: [Split / Join files](commands.md#split-file) is used rarely, so it **has no default key**. Besides
running it from "Tools > Modify Files" in the menu bar and the command palette (`:`), you can assign `split` / `join`
to any key in `[keybindings]` of `config.toml`.

**Note**: The [quick assignment](commands.md#tag-items-pick-with-number-keys) (`tag-items`) and [clear all](commands.md#remove-all-tags)
(`clear-tags`) of file tags also **have no default key** (principle 1 of
[§ Before assigning](#before-assigning)). The permanent entry points are right-clicking an item → the
"Tags" submenu and the command palette (`:`), and they can be assigned to any key from
`[keybindings]`. In both the submenu and the popup, **the first 9 registered tags can be chosen with
the digit keys `1` to `9`** (from the 10th on, by the first character of the tag name).

**Note**: Permanent deletion cannot be undone, so a confirmation dialog with wording different from
that of normal deletion is always shown. **Only a record is added** to the Undo history, and an Undo
right after it reports "The last operation cannot be undone" (operations before it are not rolled
back).

Permanent deletion is actually performed only on file systems that can guarantee permanent deletion
(`WritableFileSystem::supports_permanent_delete`).

| FS | Permanent deletion | Reason |
| --- | :---: | --- |
| Local | ○ | Deletes with `FOF_ALLOWUNDO` removed |
| WebDAV / SFTP / FTP | ○ | The protocol has no concept of a recycle bin, and deletion is always permanent |
| Google Drive | ○ | Permanent deletion is `DELETE /files/{id}` (bypasses the trash). Normal deletion goes to Drive's trash (`trashed`; #2712) |
| OneDrive / SharePoint | × | `DELETE driveItem` goes to the recycle bin |
| Box | × | `DELETE /files\|folders/{id}` goes to the trash |
| Dropbox | × | `files/delete_v2` goes to the trash |

Pressing `Shift+Delete` on a × file system runs it as a **normal deletion** (the confirmation dialog
also uses the wording of normal deletion). This is so that something that can be restored from the
server-side bin is not described as "cannot be undone".

Of these normal deletions, **files and folders on OneDrive Personal, OneDrive for Business /
SharePoint, Box and Dropbox, and MEGA** can be restored with NextFiler's Undo (#2713, #2750, #2756,
#2751. The restore key is captured and `restore_trashed` brings the item back; see the table below.
Business OneDrive / SharePoint relies on the site recycleBin of Graph **beta**, so a deletion whose
key could not be obtained cannot be restored). **A Dropbox folder whose number of round trips exceeds
100 (or whose contents failed to enumerate), and a deletion on business OneDrive / SharePoint whose
key could not be obtained,** cannot be restored. Their `delete_items` cannot capture a key and
returns empty, so the `trash_paths` of the `Delete` record added to the history is empty, which does
not satisfy the condition set in "Determining reversibility" of
[undo_redo.md](../../architecture/undo_redo.md). Restore them from the server-side bin through each
service's web UI or similar.

For normal deletion (`D` / `Delete`), locations without a Recycle Bin are received by the **Virtual
Trash** (#1434).

| Location | Normal deletion | Undo |
| --- | --- | :---: |
| Local fixed drives | The shell's Recycle Bin | ○ |
| Local shares (UNC), network drives, removable media | Set aside in the Virtual Trash (`virtual-trash\` next to the exe) | ○ |
| WebDAV (except Nextcloud / ownCloud) / SFTP / FTP / S3 | Set aside in the Virtual Trash | ○ |
| Nextcloud / ownCloud (WebDAV) | The server-side bin | × |
| Seafile | The server-side bin | × |
| A Dropbox folder whose number of round trips (files + empty folders) exceeds 100, or whose enumeration failed (a deletion that includes even one) | The server-side bin (`files/delete_v2`) | × (the contents cannot be noted before the deletion) |
| OneDrive Personal | recycle bin (`DELETE`; the item id is noted before the deletion) | ○ (`POST items/{id}/restore`; the Virtual Trash is not used) |
| OneDrive for Business / SharePoint | The site's recycleBin (`DELETE`; the beta recycleBin is listed before and after the deletion, and the id of the one item that appeared is added to the key; #2750) | ○ (`POST beta/sites/{site}/recycleBin/items/restore`; a deletion whose key could not be obtained is × = cannot be undone; the Virtual Trash is not used) |
| Box | Box's trash (`DELETE`) | ○ (`POST /{files\|folders\|web_links}/{id}`; the Virtual Trash is not used) |
| Dropbox files | Dropbox's trash (`files/delete_v2`) | ○ (`files/restore`; the Virtual Trash is not used) |
| Dropbox folders (within 100 round trips) | Dropbox's trash (the contents are noted before the deletion, then `files/delete_v2`; #2751) | ○ (the noted files are restored one at a time with `files/restore`, and empty folders with `create_folder_v2`; about 3.5 seconds per item; the Virtual Trash is not used) |
| MEGA | MEGA's trash (`m` to the Rubbish Bin; #2536) | ○ (`m` back to the original parent; #2756; the Virtual Trash is not used) |
| Google Drive | Drive's trash (`PATCH /files/{id}` `{"trashed": true}`; #2712) | ○ (restored with `{"trashed": false}`; the Virtual Trash is not used) |

For OneDrive Personal, OneDrive for Business / SharePoint, Box, Dropbox files and MEGA, if an item
with the same name exists at the original location, the restore is not performed and stops with
"Already exists" (OneDrive Personal and business rename the existing one, Dropbox silently
overwrites the existing one, and MEGA lines up items with the same name, so it is checked beforehand).
A Dropbox folder stops if the live folder of the same name at the original location contains even
one file whose id is not in the noted list, or a file whose noted id is at a relative path different
from the noted one; if it contains only files with the noted ids at the noted positions (or no
files), it merges and restores only what is missing. OneDrive Personal, business / SharePoint and
MEGA also do not restore while the original parent is still in the bin, or when the original parent
was moved after the deletion (restore the parent first / move it back to the original location).

Permanent deletion (`Shift+Delete`) does not go through the Virtual Trash and is always permanent.
The set-aside has an upper limit on the total size (`virtual_trash_max_mb`, default 1024 MiB), and
when it is exceeded nothing is deleted and `Shift+Delete` is suggested. A set-aside item older than
the retention period (`virtual_trash_days`, default 7 days; `0` disables it) is removed at the time
of the next set-aside. For details see [the deletion section of commands.md](commands.md#delete) and
[the settings](configuration.md#118-copy--move-behavior-file_operations).

**Note**: Copying a folder path has no default key binding, and is run from the "Copy Path"
submenu of the right-click menu, "Edit > Copy Path" in the menu bar and the command palette. How a virtual path such as a
cloud or archive one is represented differs by file system (implementation:
[`clipboard/path_text.rs`](../../../../src/presentation/itemviews/clipboard/path_text.rs)).

**Note**: The [5 other forms](commands.md#copy-with-a-specified-path-format) of the full path (quoted / forward slashes / double
backslashes / `\\?\` long path form / 8.3 short form) also have no default key. The entry points are
the "Copy Path" submenu of the right-click menu, "Edit > Copy Path" in the menu bar (#3016) and the command palette. In `[keybindings]` they can be assigned as `copy-path-quoted` /
`copy-path-forward-slash` / `copy-path-double-backslash` / `copy-path-extended` /
`copy-path-short`.

## View modes

| Key | Action |
| :--- | :--- |
| **1** | Single-pane display |
| **2** | Dual-pane (two-screen) display |
| **3** | Toggle the folder tree display |
| **F3** | Toggle the preview pane (modeled on `F3` = View in Total Commander / AFx / FD). **Works regardless of focus** (handled like `F1`. Since #1362 the preview itself can hold the focus, and without this it could not be closed while you are there) |
| **Ctrl+mouse wheel** | Change the icon size step by step (details → medium → large → extra large) |
| **O** | Move the opposite pane to the same path as this pane (only in dual-pane display) |
| **Ctrl+O** | Move this pane to the same path as the opposite pane (only in dual-pane display; moved from `Shift+O` in #2585) |
| **←** | Collapse the group (while the list is shown grouped) |
| **→** | Expand the group (while the list is shown grouped) |

**Note**: Focusing the address bar (`focus-address-bar`) gave up its default key `4` in #1526. It sat
in the same digit tier as `1` to `3` but means something different from the view mode switches, and
its purpose also overlaps with `L` (Go to Location). From the keyboard it can be reached by **cycling
with `Tab` / `Shift+Tab`** (stopping there enters path edit mode; #1532) and by the **command
palette** (`:` → `address`), and with the mouse you can enter it by clicking the blank part of the
breadcrumb. You can also reassign it to any key as `focus-address-bar` in `[keybindings]`.

**Note**: `←` / `→` work only when the list is **shown grouped** (#880). `←` collapses the group that
the focused row belongs to and moves the focus to its heading. While the heading has the focus, `→` /
`Enter` / `Space` expand it, and `↑` / `↓` move out to the neighboring item row. In a list that is
not shown grouped, both do nothing as before (`←` / `→` in the grid display move horizontally). For
details see [listview.md § Group display](../ui/listview.md#group-display-880).

**Note**: `Ctrl+mouse wheel` is not handled by the binding table (`BINDINGS`) but directly by the
`WM_MOUSEWHEEL` of the file list view (because it is a mouse operation, not a key). It cannot be
changed in `[keybindings]` of `config.toml`. For details see
[commands.md § Change Icon Size](commands.md#change-icon-size).

**Note**: Path synchronization moves neither the focus nor the active pane. It is added to the
history of the synchronized pane as an ordinary navigation. Run in single-pane display, it notifies
with a toast and does nothing. For details see [commands.md § Sync Panes by Path](commands.md#sync-panes-by-path).
Path synchronization happens once, on the spot; what keeps following later navigation is
[navigation synchronization](commands.md#navigation-sync) (no default key).

## Tab operations

| Key | Action |
| :--- | :--- |
| **Ctrl+Insert** / **Ctrl+T** | Open a new tab (`Ctrl+T` is from #2587. By default it duplicates the current path; it can be set to Home with the setting "Tabs > New tabs open at") |
| **Ctrl+F4** / **Ctrl+W** | Close the current tab (`Ctrl+W` is from #2587) |
| **Ctrl+PageUp** | Switch to the previous tab |
| **Ctrl+PageDown** | Switch to the next tab |
| **Ctrl+↓** | Open the tab list in the address bar, and switch to the tab you narrowed down to and picked (closed tabs can be chosen too). For details see [commands.md § Tab List](commands.md#tab-list) |

**Note**: The other tab operations (duplicate / close others, to the left, to the right / select a
tab by number / move a tab left or right (#1428) / reopen a closed tab (#1343)) **have no default
key**. They are run from the command palette and `[keybindings]` (selecting by number is not listed
in the palette, so only through `[keybindings]`). For the reason `Ctrl+1` to `Ctrl+9` cannot be made
the default see [§ `Ctrl` tier and `Alt` tier](#ctrl-tier-and-alt-tier), and for the command names see
[commands.md § 5. Tab Commands](commands.md#5-tab-commands).

## Folder tree operations

The following key operations are available when the folder tree has the focus.

| Key | Action |
| :--- | :--- |
| **↑ / ↓** | Move to the node above / below |
| **→** | Expand the folder / move to a child folder |
| **←** | Collapse the folder / move to the parent folder |

**Note**: Behavior when the folder tree has the focus.

- **↑ / ↓** move between nodes, **← / →** collapse / expand, and **PageUp / PageDown** move the
  nodes by one page; all of these are used for the tree view's own default behavior. The
  `wrap_cursor` / `side_arrow_go_up` / `root_backspace_drives` of `[navigation]` (#1482) do not
  apply to the tree (the tree's `↑` / `↓` are folder moves as they are, so wrapping at the ends would
  take you to the bottom-most folder just by pressing at the top).
  However, **Alt+← / Alt+→** (history navigation), **Alt+↓** (history list), **Ctrl+← / Ctrl+→**
  (go to the previous / next drive) and **Ctrl+↓** (tab list) are intercepted just as in the list
  (the active pane is the target in every case). What is taken away is only those 4 combinations
  themselves; the bare **← / →** (collapse / expand) and **Shift+← / Ctrl+Shift+←** still pass through
  to the tree as before.
- Command keys are **forwarded** to the main handler by the decision of
  `should_handle_in_list_view()`, but not every forwarded key does something. Only those for which a
  binding can be looked up at the destination are run; the ones that cannot are consumed as they are
  and nothing happens. The breakdown is the following 4 kinds.

| Category | Keys | Behavior in the tree |
| :--- | :--- | :--- |
| Focus-independent | **K** / **N** / **X** / **Ctrl+U** / **B** / **C** / **M** / **R** / **F2** / **D** / **Delete** / **Ctrl+D** / **Shift+Delete** / **Q** / **^** / **V** / **O** / **Ctrl+O** / **L** / **Ctrl+B** / **\\** / **1** to **3** / **F1** / **F3** / **F5** / **F6** / **Shift+F4** / **Alt+←** / **Alt+→** / **Alt+↓** / **Ctrl+←** / **Ctrl+→** / **Ctrl+↓** / **Ctrl+Home** / **Ctrl+End** / **Ctrl+Shift+Home** / **Ctrl+Shift+End** / **Ctrl+C** / **Ctrl+X** / **Ctrl+V** / **Ctrl+Z** / **Ctrl+Y** / **Ctrl+L** / **Ctrl+T** / **Ctrl+W** / **Ctrl+F** | The same command as in the list runs (the controller at the destination chooses the target according to the focus. Move to first / last targets the tree's nodes, and does not do a range selection) |
| Tree-only | **I** / **A** / **T** | A **different command** from the list's runs (the target is the node selected in the tree) |
| List-only | **E** / **P** / **U** / **Space** / **Home** / **Shift+Home** / **G** | They are forwarded but unbound, so **nothing happens** (**Home** also suppresses the tree's default move to the first node. The other keys have no default in the tree) |

- **Ctrl+A** (select all) is also list-only, and nothing happens in the tree. **Ctrl+C** / **Ctrl+X**
  target the node selected in the tree, and the destination of **Ctrl+V** is the current folder of
  the active pane (the same as the menu). When the address bar, the preview or an input field has the
  focus, the EDIT default behavior applies and these bindings do not take effect.
- **Ctrl+K** / **Ctrl+M** (forward to a bookmark) are list-only, and nothing happens in the tree.
  Because a `Ctrl`+letter does not fall back to the bare letter, they do not work as **C** / **M**
  (copy / move) (before #2585, `Shift+C` / `Shift+M` worked in the tree as **C** / **M**).
- **End** / **W** lost their default bindings in #1525, and **4** in #1526, so they are **not
  forwarded** in the first place. In the tree **End** moves to the last node (**Ctrl+End** got a
  binding in #1390 and so is forwarded, but its destination is the same last node), and **W** passes
  through to the tree but **nothing happens** (treated the same as a letter with no binding; in the
  list a letter is only consumed). **Neither the list nor the tree has a first-letter jump**: what
  the native ListView / TreeView had was lost when #480 made them owner-draw
  (`NextFilerItemListView`), and it has not been rebuilt (#2348). The difference between consuming
  and passing through a letter is only in the internal processing, and neither shows anything on
  screen. **4** is not a letter, so it **passes through** in both the list and the tree, but since
  neither view has a default for digits, nothing happens (treated the same as an unassigned chord).
- **/** / **:** / **S** (starting the address bar input) and **Escape** are handled by special stages that do not
  go through the binding table, and work in the tree just as in the list. However, **/** goes through
  the focus dispatch, and when the tree has the focus it starts the tree's narrowing (`tree-filter`,
  `OmnibarMode::TreeFilter`, #1447) rather than the list's quick filter. Tab operations with **Ctrl**
  are handled first, regardless of focus.
- **The preview pane (#1362) is an independent lane.** It consists of `ActiveControl::Preview` (the
  body) and `ActiveControl::PreviewFind` (the search input field), and neither consults
  `should_handle_in_list_view()`. It therefore **takes none of the list's keys**: the `Ctrl+C` in the
  body (the EDIT default behavior) needs no binding, and the `/` of the search stands on its own,
  separate from the list's filter start.
  What the preview shows and how each viewer behaves is specified in [preview_pane.md §11](../ui/preview_pane.md#11-keyboard-focus-and-mouse).
  - What this lane consumes in the body is `/` (only while text is displayed; opens the search), the
    `Escape` while the band is open, `Ctrl+A` (select all), and **`Ctrl+C` and `Escape` while a
    rectangle selection exists** (#2003), and, on the Details tab only while its rows do not all
    fit, `↑` / `↓` / `PageUp` / `PageDown` (scroll the rows, #3382). The rest is handed to the read-only EDIT's default
    processing (range selection, `Ctrl+C`, scrolling, `PageUp` / `PageDown` / `Home` / `End`).
  - **A rectangular (block) selection (#2003) is made by `Alt`+drag** (extended with
    `Alt+Shift`+click). From the keyboard it is **`Alt+Shift+↑/↓/←/→/Home/End`** (#2050): if there
    is no rectangle, it starts with the EDIT's caret as the anchor, and from then on only the active
    (diagonal) corner moves by one line / one column (`Home` / `End` go to the start / end of the
    active line). One horizontal column is a Unicode scalar value boundary of the active line, and
    beyond the end of the line it steps by the average character width of the monospaced font (so
    the rectangle can be widened even across short lines). If the line moved to is not visible, it
    follows with `EM_LINESCROLL`. A combination with `Alt` arrives as `WM_SYSKEYDOWN`, so the syskey
    branch of `KeyEventFilter` has an arm for `ActiveControl::Preview`, and it hands the key to
    `PreviewKeyHandler::handle_body_syskey` without consulting the binding table. What it consumes
    is only these 6 keys with `Shift` (`Alt+←` / `Alt+→` are distinguished by the presence of
    `Shift` and pass through in the preview). The EDIT selection can represent only one range, so
    the rectangle is held separately by the body EDIT's subclass (`text_body`) as "visual line × x
    pixels" and is overpainted after `WM_PAINT`. **While a rectangle exists, the EDIT's own selection
    is empty** (the EDIT draws selection changes directly without going through `WM_PAINT`, so
    holding both at once makes the fills conflict). Therefore a `Ctrl+C` while a rectangle exists
    puts nothing on the clipboard through the EDIT's default processing; this lane consumes it and
    puts the contents of the rectangle (the relevant columns of each line, joined with `\r\n`; a line
    shorter than the range is an empty line) on the clipboard. `Escape` closes the band first if it
    is open, and the next one discards the rectangle. The rectangle works in units of **visual
    lines** after wrapping, and is cleared by a click without Alt, a keyboard move without
    modifiers, a search jump, replacing the body, a font change and a resize (`WM_SYSKEYDOWN` is not
    among the clearing conditions). The right-click "Copy Selection" (`preview-copy-text`) prefers
    the rectangle, and puts the linear selection if there is none.
  - **While an image is displayed it also consumes `[` / `]`**, which rotate it 90 degrees left /
    right (#1488). It takes effect only when the preview is showing an image and the preview has
    the focus. These two cannot be written in `[keybindings]`: the only symbols `parse::key_to_vk`
    accepts as a chord are the 5 kinds `\` / `:` / `^` / `/` / `=`, so they never collide with the
    binding table and do not reduce the keys that can be assigned. No default keys are given to
    flip, actual size, fit to window and copy (principle 1 of § Before assigning). The permanent
    entry points are the preview's right-click and the command palette (`:`), and
    `preview-flip-horizontal` and so on can be assigned to any key from `[keybindings]`.
  - **Only `Ctrl+A` is handled by the lane itself.** An EDIT with `ES_READONLY` does not implement
    `Ctrl+A` (measured: it works when the same window is put back to writable), and passing it to the
    default processing would get no response.
  - **However, the global stage takes effect first.** This lane comes after `GlobalKeyHandler`, so
    the focus-independent bindings (`F1` and so on), `Tab` and `Ctrl+{Insert, F4, PageUp, PageDown}`
    work in the body as before. `Ctrl+Insert` (one of the EDIT's standard copy chords) becomes a new
    tab; use `Ctrl+C` to copy.
  - **The preview's [file stepping](commands.md#advance-preview-through-files) (`preview-next` / `preview-prev`) and
    [slideshow](commands.md#preview-slideshow) (`preview-slideshow`, #2015) are also on the focus-independent allow
    list (#1408).** However, **no default keys are given**, so they do not work until you assign
    them to function keys in `[keybindings]`. The reason they were put on the list is one-way, as
    with `F3`: while you are in the preview, neither the list's arrow keys nor the command palette
    (`:`, handled only when the list / tree has the focus) reach you, and there would be no entry
    point other than right-click. **If assigned to a character key, it does not work** (the allow
    list is limited to function keys, to avoid being unable to type `K` in the search field).

    ```toml
    [keybindings]
    F11 = "preview-next"
    "Shift+F11" = "preview-prev"
    ```

    `F11` left the preview's reservation in #1531 and is still unassigned, so it can be used as is.
  - The search input field is cut off **before the global stage**. If it were let through, `Tab` and
    the focus-independent bindings (`F1` and so on) would be taken first and not reach the input field
    (the same reason the inline rename's `EDIT` is protected with an early return). What it consumes
    here is only `Enter` / `Shift+Enter` (next / previous candidate) and `Escape` / `Tab` (close).
  - The implementation is
    [`src/presentation/keyboard/handlers/preview.rs`](../../../../src/presentation/keyboard/handlers/preview.rs).
    It is communicated to the host by private messages (`NFPV_*`), so no `WM_COMMAND` Command ID is
    added (it is an operation that only has a meaning while the preview has the focus, so it is not
    put in the command registry).
- Implementation: the forwarding decision is `should_handle_in_list_view()` in
  [`src/presentation/keyboard/key_mapping.rs`](../../../../src/presentation/keyboard/key_mapping.rs),
  the tree-side handler is
  [`src/presentation/keyboard/handlers/tree_view.rs`](../../../../src/presentation/keyboard/handlers/tree_view.rs),
  and the lookup of bindings at the destination is `BINDINGS` and `command_for()` in
  [`src/presentation/keyboard/binding.rs`](../../../../src/presentation/keyboard/binding.rs).

## Customizing key bindings (#41)

The bindings above are the defaults, and can be overridden in the `[keybindings]` section of
`config.toml`. The format is `"chord" = "command name"` (for example `"F3" = "rename"`). They can be
edited from "Customize › Key bindings" in the settings dialog ([§ GUI editor](#gui-editor-1409)),
and the effective values of `[keybindings]` are swapped in at startup and on OK in the settings
dialog without a restart (the file is not watched, so a hand edit is reflected on the next OK or
restart).

- **Chord format**: the modifiers are `Ctrl+` / `Alt+` / `Shift+` (case-insensitive, in any order).
  The key names are the letters `A`-`Z` / the digits `0`-`9` / `F1`-`F24` / `Space` `Delete` `Insert`
  `Home` `End` `PageUp` `PageDown` / `Left` `Right` `Up` `Down` / `Tab` `Enter` `Escape` `Backspace`
  (the last 4 are reserved keys, so assigning them has no effect) / the symbols `\` `:` `^` `/` `=`
  (the aliases `Del` `Ins` `PgUp` `PgDn` `Prior` `Next` `Return` `Esc`, the English names of the
  symbols `backslash` `colon` `caret` `slash` `equal` `equals`, and the modifier `Control` are also
  accepted. `NAMED_KEYS` in `parse.rs` is the authority. Symbols other than `=` assume the JIS
  layout's engraving. `=` is the US layout's engraving, and on JIS it is the `;` key.
  [§ Symbol keys and physical layouts](#symbol-keys-and-physical-layouts)). `Alt`+letter conflicts with the menu
  bar's mnemonics, so a non-letter key is recommended with `Alt`.
- **Unit of redefinition** (#1351): there are two ways, depending on where you write it. The same
  command can be assigned to multiple keys, and the value `""` disables.
  - **The flat `[keybindings]`**: writing a chord there redefines it, as before, in **every focus
    context** (list and tree) (the default binding is released and reassigned; the scope is
    derived from the command name).
  - **The per-context subtables `[keybindings.list]` / `[keybindings.tree]`**: a chord written in a
    section replaces **only that scope**. They are layered on the flat section in the order `list` →
    `tree`, and if both touch the same chord, the section wins. When you replace a default binding
    of `Any` (which works in both contexts) with a section, it is kept by moving it to the opposite
    scope (changing only one side does not lose the other). An empty value disables only that scope.
    A command specific to the opposite side (for example a list-only command in
    `[keybindings.tree]`) and a section name other than `list` / `tree` are ignored with a warning
    log.
  - **Scope of interception**: a binding written in a section (and the other half that was moved)
    intercepts the key **only in the view of the context it was written for** (the binding's
    `strict_scope`). The default table and the flat section intercept in both views as before, so in
    the tree the keys of List-only bindings are swallowed while unbound. This asymmetry is deliberate,
    so as not to change the default behavior.
- **Reserved keys** (assigning them has no effect): `/` `:` `S` without `Ctrl` (including with
  `Shift` / `Alt`), the incremental search's modifier + letter (by default `Shift`+letter and
  `Ctrl+Shift`+letter. It follows the `[incremental_search]` setting, and a direction set to no
  binding is released from the reservation; #1380), `Ctrl+Alt`+letter (AltGr; always reserved),
  `Enter` / `Esc` / `Tab` / `Backspace`, `Alt+F4` (close the window) and `Alt+Space` (system menu).
  `Enter` / `Esc` / `Tab` also have a meaning in in-place editing in the view (`F2`), but that is
  before the binding table (a stage that the overlaid `EDIT` receives directly), so it is a layer
  separate from this reservation ([commands.md § Rename (edit in place)](commands.md#rename-edit-in-place)).
  `F11` used to be the reserved key for the preview toggle, but when the preview was unified onto
  `F3` in #1531 it left the reservation and is **unassigned** by default (`Shift+F11` / `Ctrl+F11`
  had also been blocked as collateral because the decision at the time did not look at modifiers,
  and were freed along with it). If you want to use it out of the old habit, write
  `"F11" = "preview"` to bring it back.
  A bare `PageUp` / `PageDown` was also reserved until #1575, but together with the arrows and `F10`
  they can now be assigned as **keys that take effect only on an exact match**
  (table 1 and its notes in [§ Keys that are free by default](#keys-that-are-free-by-default-1381)).
- **Command names**: the same as the names the command palette (`:`) shows alongside the candidates
  (#1355). The separators `-` and `_` and letter case are not distinguished (`new-folder` and
  `new_folder` are the same). Aliases (`cp` / `info` and so on) can also be written as they are
  (#1528). The spellings from before #1355 (`nav_back` / `tab_new` / `view_tree` / `tree_info` and so
  on) are still accepted. For the naming convention and the list of all commands see
  [the command specification § Command Name System (Command Name / Alias / Feature Name)](commands.md#command-name-system-command-name--alias--feature-name).
- **User-defined commands can also be assigned** (#1344). For a registration in `[[user_commands]]`
  that has an `alias`, you can write that alias as the value as it is (`"Shift+F8" = "win-merge"`).
  Even if you reorder the registrations, the same key keeps starting the same registration. For
  details see [the user command specification § 4.3](user_commands.md#43-bindings-follow-reordering).
- **Part of the defaults changes with the keyboard layout** (#1529). At first launch (when
  `config.toml` has no `keyboard_layout`), the character that `VK_OEM_7` types in the current input
  layout is examined, and `"us"` is saved if it is `'`, and `"jis"` otherwise (the JIS `^`, a layout
  that is neither JIS nor US, a failure to obtain it). From then on the saved value is followed and
  is not rewritten even if you swap the keyboard (to change it, rewrite the value or delete the line,
  then OK in the settings dialog or restart). The only thing that changes in US is the Pinned `^` →
  `=` (1 item; [§ Symbol keys and physical layouts](#symbol-keys-and-physical-layouts)). `[keybindings]` is laid
  **over** these layout-specific defaults, so an explicit specification always wins.
- An invalid command name, an unparsable chord, and a binding to a reserved key are skipped with a
  warning log at startup and fall back to the default (startup is not prevented).

For a configuration example and the format see the `[keybindings]` section of
[`config.toml.example`](../../../../config.toml.example), and for the **complete list of command
names** that can be written as values see [the command specification](commands.md) (**they can be
assigned to every command, whether or not it has a default key**; #1530). The implementation of the
default table, the parser and the merge is in
[`src/presentation/keyboard/binding/`](../../../../src/presentation/keyboard/binding.rs).
**Which keys are free** is summarized in the next section.

### Two-stroke sequences (#1351)

If you write **two chords separated by a space**, as in `"X K" = "command name"`, it becomes an
binding that runs when the second stroke is pressed after the first (the prefix) (up to two
strokes). It can be written in the flat `[keybindings]` and in `[keybindings.list]` /
`[keybindings.tree]`.

- **Format and constraints**: the first stroke cannot be a reserved key (the same reserved predicate
  as for a single stroke). The second stroke can be anything except `Esc` (`Enter` / `Tab` / digits /
  arrows / `Ctrl`+letter / `Alt`+letter too. The second stroke is picked up before the special stages
  and the global stage, so even keys that are reserved as single strokes can be placed). Three or more
  strokes are invalid and are skipped with a warning.
- **The prefix takes precedence**: it cannot coexist with a single-stroke binding of the same first
  stroke, and **the prefix wins** (`merge` clears the single stroke). Example: the default `X`
  (execute) can no longer be used alone once you write `"X K"`.
- **Lookup**: the first stroke is an **exact match** (`Ctrl+U` does not start the two-stroke
  sequences of `U`; there is no modifier fallback). The second stroke has the same modifier fallback
  as a single stroke (`Alt` is not dropped). The lookup of a single stroke (`command_for`) does not
  look at two-stroke bindings, and a two-stroke binding never runs as a single stroke.
- **Pending state**: when the first stroke is pressed, "`X` — waiting for the next key (cancel with
  Esc)" is shown at the left end of the status bar (Part 0), and the second stroke is awaited. The
  second stroke resolves it and runs.
  - `Esc` cancels it.
  - An undefined second stroke shows the toast (information) "Nothing is assigned to `X J`" and
    **ends** (the second stroke is not run again as a single stroke).
  - A keystroke outside the list / tree (the address bar and so on), the list / tree / Home gaining
    the focus, and deactivating the window also release it.
  - **There is no timeout.** While waiting it keeps being shown in the status bar, so the state is
    visible even if you leave it.
- **Interception**: the interception lane is decided by the chord of the first stroke, so the prefix
  is also intercepted in the lane of its modifier. The exact-match lane of the keys in the pass-through
  set picks up the exact match of the prefix in addition to the exact match of the single stroke.
  While the second stroke is awaited, `KeyEventFilter` forwards every key other than modifier keys to
  `dispatch`, before the global stage, as long as you are in the list / tree.
- **F1 shortcuts list**: noted by the scope of the binding, and a two-stroke sequence is written as
  "`X K`", the two strokes joined by a space.
- **Compatibility**: opening a `config.toml` that has subtables in an older version fails to load the
  whole settings and starts with the defaults (the original is set aside to `config.toml.invalid`;
  the mechanism of #1290).
- Implementation: the binding is `Binding::then` / `is_prefix` / `sequence_command` in `binding.rs`,
  the merge is `binding/merge.rs`, and the pending state is
  `windows/window_state/key_prefix_controller.rs`.

### GUI editor (#1409)

"Customize › Key bindings" in the settings dialog (`panel_keybindings.rs`) is the editing UI for
`[keybindings]`, and "Add..." is `keybinding_edit_dialog.rs` (capturing the pressed key and the
"Applies in" combo box). The UI holds only the display and the input intake; the decisions on
conflicts, replacement and writing back are made by the Win32-independent pure model `KeymapDraft`
(`keyboard/binding/keymap_draft.rs`).

- **Editing model**: `KeymapDraft` copies the effective table (the result of
  `merge::build_effective`) as a sequence of `DraftBinding`, and applies assign, delete and
  return-to-default to that sequence. A new binding wins, and a key that was hit by a different
  command is replaced (a single-stroke conflict with the same first stroke as a two-stroke prefix is
  also replaced). "List only" / "Tree only" in the "Applies in" list correspond to
  `[keybindings.list]` / `[keybindings.tree]`, and can be chosen only when the command's own scope is
  `Any`. Reserved keys, an `Esc` as the second stroke, and keys that cannot be written in the
  settings (`,`, the numeric keypad and so on) cannot be assigned.
- **Differential encoding**: only the difference from the default table is saved. The default is
  built from `keybindings = None` with `build_effective` (the table with the `keyboard_layout`
  substitution and the incremental search reservation applied). For each (first stroke, second
  stroke), the default side's binding set D is compared with the edited E, and for a group that
  differs, **the same procedure as the merge (flat → list → tree) is simulated** and the first
  candidate that matches E is taken. The order of candidates is: flat `""` → flat name → section
  only → flat name + section → flat `""` + section. If none matches, it warns and takes the last one
  (`assign` leaves no conflicts, so this does not normally happen).
- **Do not write if unchanged**: if `is_dirty` is false, `[keybindings]` is not touched at all (so a
  handwritten section is not reformatted and broken). When something was changed, it is rebuilt from
  the difference, so **handwritten lines that had no effect to begin with** (an unknown command name,
  a binding to a reserved key and so on) do not remain. Comments do not remain either (the same
  as config saving in general).
- **Immediate reflection**: `SettingsChanged` calls `binding::reload_from_config`, which swaps in the
  effective values of `[keybindings]`, `[mouse_gestures]`, double-click and `[incremental_search]`
  without a restart. The effective values are put into a single `Runtime` (the binding table, the
  slot table that names user commands, the search modifiers, gestures, double-click and so on) in an
  `RwLock<Option<Arc<Runtime>>>` and swapped **all together**. The user-defined command's naming slot
  (`user_command_alias` in [`binding.rs`](../../../../src/presentation/keyboard/binding.rs)) is
  shared by the three tables of the binding table, gestures and double-click, so renewing only the
  binding table would make a gesture look up the new alias table with an old slot number and start a
  different command. For the same reason, gestures and double-clicks, whose execution is deferred by
  posting, carry the alias resolved at the time of posting rather than the id of the band
  (`AppMessage::RunUserCommandAlias`; PR#2370 review). When you rewrite `config.toml` by hand, opening
  the settings dialog and pressing OK reflects it (the file is not watched).

### Conclusion of the review of reserved keys (#1351)

We examined whether the "modifier + A-Z reservation" (#1379; the start modifier at the time was
`Ctrl`) could be loosened to reduce conflicts with Explorer and others, and concluded that **the
reservation is not reduced**. The reason is that the 26 modifier + letter keys are the heart of
incremental search (browsing the directory hierarchy), and principle 2 of #1379, that we do not adopt
a design that punches holes in only some of them, has not changed. The shortage of binding targets
is compensated for by two-stroke sequences, which **increase the combinations of keys that can be
assigned** (if one free letter is used as the first stroke, there are as many binding targets as
there are second strokes). Note that #2585 moved the forward default start modifier from `Ctrl` to
`Shift`, but the principle itself of "reserving the chosen modifier + all 26" has not changed (the
reserved band became `Shift`+letter, and `Ctrl`+letter became free).

## Keys that are free by default (#1381)

A list of the "keys not filled by default" that can be used in `[keybindings]`. **The two tables
below have tests that check them against a set derived mechanically from `BINDINGS`** (the
`free_keys` module of [`binding.rs`](../../../../src/presentation/keyboard/binding.rs); one test per
table, and it fails if any chord appears in only one of the two), and they always fail when the
default bindings are increased or decreased. The tables can never become older than the
implementation.

The scope is the two tiers **no modifier** and **`Shift` combined**. The `Ctrl` tier and the `Alt`
tier have different circumstances band by band, so they are explained separately in
[§ `Ctrl` tier and `Alt` tier](#ctrl-tier-and-alt-tier).

### Before assigning

There are two principles settled in the #1379 inventory.

1. **Do not hand out keys just because they are free.** Assign keys only to commands that are used
   relatively often, and run the others from the menu / popup menu / command palette (`:`). The
   commands waiting for a default key outnumber the free keys, so if the bare alphanumeric keys are
   filled first come, first served, a more important command that comes later cannot be placed.
2. **The incremental search's start modifier + `A` to `Z` is reserved.** This is the band for
   incremental search (= the heart of hierarchy browsing), and it is not given up key by key on the
   grounds that Explorer uses it. Even if #1380 made the incremental search's modifier key
   changeable, **the 26 keys of the modifier at that time + `A` to `Z` are always secured**.

> **Note (global hotkey, #1441)**: `[resident] hotkey` is registered with the OS by `RegisterHotKey`,
> so it is taken before any window of the app: even if you write the same chord in `[keybindings]`,
> that falls into its shadow. The accepted set is the same parser and reserved predicate as
> `[keybindings]` (the incremental search's modifier key + letter, by default `Shift`+letter and
> `Ctrl+Shift`+letter, `Alt+F4`, `Alt+Space` and so on are not allowed), plus it is mandatory to
> include `Ctrl` or `Alt` (`Shift` alone would take the input of capital letters and symbols from the
> whole OS), and there is no default value (principle 1). We recommend a chord made by adding `Ctrl`
> / `Alt` to the function tier or a named key of table 1 above (for example `Ctrl+Shift+F9`). Keys
> that are not in the key-name table of `[keybindings]` (the numeric keypad, OEM symbols) cannot be
> written in the config, so they do not pass. The implementation is
> `src/presentation/keyboard/global_hotkey.rs`. When tray minimization is enabled and the main window
> is in front, pressing it conversely minimizes all windows to the tray (back and forth, #2192).

**When adding a new default key, the `Shift` tier and the function tier are the first candidates**
(the `Shift+F4` approach of #1494). Only 6 bare letters remain.

### 1. Keys that are completely free

Keys that do not look up a command by default. If you assign one, it works as is.

<!-- free-keys:free -->

| Band | Key | Current behavior when not assigned |
| :--- | :--- | :--- |
| Letters | `F` / `H` / `J` / `W` / `Y` / `Z` | Only consumed in the list, passed through in the tree. **Nothing happens in either** (there is no first-letter jump; #2348. `Y` / `Z` became free when #2586 removed Undo / Redo from them) |
| `Ctrl`+letters | `Ctrl+E` / `Ctrl+G` / `Ctrl+H` / `Ctrl+I` / `Ctrl+J` / `Ctrl+N` / `Ctrl+P` / `Ctrl+Q` / `Ctrl+R` / `Ctrl+S` | Same as above. **It does not fall through to the bare-letter command** (`Ctrl+R` does not look up the rename of `R`; #2585) |
| Digits | `0` / `4` / `5` / `6` / `7` / `8` / `9` | Passed through (neither view has a default for digits, so nothing happens. `4` became free in #1526) |
| `Shift`+digits | `Shift+0` / `Shift+4` / `Shift+5` / `Shift+6` / `Shift+7` / `Shift+8` / `Shift+9` | Same as above |
| Function | `F4` / `F7` / `F8` / `F9` / `F10` / `F11` / `F12` | `F4` / `F7` to `F9` / `F11` / `F12` are passed through (no control has a default, so nothing happens. `F4` went back to pass-through in #1576. `F6` was given to moving the focus to the opposite pane in #1404). `F10` opens the menu bar |
| `Shift`+function | `Shift+F7` / `Shift+F8` / `Shift+F9` / `Shift+F10` / `Shift+F11` / `Shift+F12` | Same as above. `Shift+F10` opens the context menu |
| Symbols | `=` / `Shift+=` | Passed through to the control default. It is the `;` key in the JIS layout. **In the US layout default `=` is Pinned** (#1529. This table is derived from the JIS default table) |
| Editing keys | `Insert` / `End` | `End` moves to the end (control default). `Insert` is passed through, but there is no default so nothing happens (it was swallowed until #1576) |
| `Shift`+editing keys | `Shift+Insert` / `Shift+End` | Same as above |
| Arrows | `Left` / `Right` / `Up` / `Down` | Control default (cursor movement, horizontal movement in the grid, expanding / collapsing in the tree, collapsing a group heading). **In the details view `←` / `→` have no reaction to begin with** |
| `Shift`+arrows | `Shift+Left` / `Shift+Right` / `Shift+Up` / `Shift+Down` | Range selection (`Shift+↑` / `Shift+↓`; in the grid also `Shift+←` / `Shift+→`). Along with the highlight, the checks (operation targets) follow through the passed range (#1423. For the convention see [the list specification](../ui/listview.md#range-selection-with-the-keyboard-1423)) |
| Page | `PageUp` / `PageDown` / `Shift+PageUp` / `Shift+PageDown` | Moves the focus by one page (control default; #878) |

<!-- /free-keys:free -->

**Note (keys in the pass-through set)**: The arrows, `PageUp` / `PageDown` and `F10` are intercepted
in **a different way from the other keys** (#1575). They are intercepted only in the **exact-match
lane** of
[`intercept_exact_in_view()`](../../../../src/presentation/keyboard/binding.rs). That is:

- The command runs only when you press **exactly** the assigned chord (the combination of
  modifiers). Even if you assign `"Up"`, the range selection of `Shift+↑` **remains** (the collateral
  damage described under "When only the `Shift` tier is assigned" below does not happen in this band).
- Interception is **only on the side that has the focus**. Even if you assign `"Left"` to a list-only
  command, the tree's `←` (collapse) remains.
- The control default of the assigned tier is lost. Assigning `"Left"` makes the grid's horizontal
  movement and the collapsing of group headings unusable, and assigning `"F10"` makes launching the
  menu bar unusable (the menu bar can also be opened with `Alt`). The default `Ctrl+↓` (tab list)
  takes away only the same cursor movement as the bare key. Neither the list nor the tree looks at
  `Ctrl` for `↓` (the native TreeView's "scroll one line without moving the caret" was lost when #480
  made it owner-draw; #2348).
- **By default the only ones holding this band are 5 in the `Ctrl` tier**: the tab operations
  `Ctrl+PageUp` / `Ctrl+PageDown`, the drive cycling `Ctrl+←` / `Ctrl+→` (#1491), and the tab list
  `Ctrl+↓` (#1392). All are exact matches, so the bare arrows, `Shift+←` and `Ctrl+Shift+←` remain at
  the control default.
- **The `Alt` tier is treated the same.** Only for the keys in this band, the combination with `Alt`
  is also decided by exact match, so the default `Alt+←` / `Alt+→` (history navigation) and `Alt+↓`
  (history list) work as they are, but a "tier that is not assigned" such as `Shift+Alt+←` is not
  picked up by the modifier fallback (the `Alt` tier of the other keys is, as before, per vkey;
  [§ `Ctrl` tier and `Alt` tier](#ctrl-tier-and-alt-tier)).

**Note**: A bare press of `Insert` / `F4` (including with `Shift`) had been intercepted until #1576
not by the binding table but by a hard-coded "suppress-only reservation" in
[`should_handle_in_list_view()`](../../../../src/presentation/keyboard/key_mapping.rs). Since there
was no handling at the destination, it only produced a no-response with no control default either, so
the listing was removed and they were returned to pass-through (nothing happens when you press them,
as before, but this table can now be derived from the implementation). The only visible difference
that pass-through creates is that pressing them in group display **while a heading has the focus**
removes the focus from the heading, which is the same treatment as other unassigned keys such as `F7`
and `4`. The only interception that is not derived from the table at the moment is the display modes
`1` to `3` of [`GlobalKeyHandler`](../../../../src/presentation/keyboard/handlers/global.rs) (#1526).

**Note**: `F11` was a reserved key until #1531. When the preview was unified onto `F3` it left the
reservation, and along with `Shift+F11` / `Ctrl+F11` (collateral damage because the decision at the
time did not look at modifiers) it became free.

**Note (when only the `Shift` tier is assigned)**: **The bare press remains as in this table**
(#1494). Interception is divided into lanes by the modifier being pressed, and the `Shift` binding is
looked up by [`intercept_shift_in_view()`](../../../../src/presentation/keyboard/binding.rs)
**only when `Shift` is pressed**. Even if you assign `"Shift+F7"`, the bare `F7` stays a free key
(a different binding can be written as is), and the default `Shift+F4` (open the terminal here)
also leaves the bare `F4` free.

Before #1494 the decision was per key and did not look at `Shift`, so the moment you wrote
`"Shift+F7"` the bare `F7` also became a target of interception and, unbound, **did not respond**. A
hole of the same shape remains in the `Ctrl+Shift` tier: assigning only `"Ctrl+Shift+F7"` swallows
`Ctrl+F7` ([§ `Ctrl` tier and `Alt` tier](#ctrl-tier-and-alt-tier)).

### 2. Keys that can be assigned but currently run a different command

A key with no `Shift`-specific binding falls to the binding with `Shift` removed by the
**modifier fallback** (`Shift+1` is `1` = single-pane display. `Shift`+letter is a search start from
#2585, so it does not fall). The following keys are therefore "unassigned but not unresponsive".
Writing them in `[keybindings]` cuts that fallback and lets you assign an independent command.

<!-- free-keys:fallback -->

| Band | Key | Current action |
| :--- | :--- | :--- |
| `Shift`+digits | `Shift+1` / `Shift+2` / `Shift+3` | Switches the view mode (the same as the bare key) |
| `Shift`+function | `Shift+F1` / `Shift+F2` / `Shift+F3` / `Shift+F5` / `Shift+F6` | The same command as the bare key |
| Others | `Shift+Space` / `Shift+\` / `Shift+^` | The same command as the bare key |

<!-- /free-keys:fallback -->

All 26 `Shift`+letter keys are reserved for starting incremental search (the default
`forward = "Shift"`) and cannot be assigned (#2585; `Shift+S` too). If you change `forward`, the
reservation moves to the modifier + letter you changed it to.

When the forward direction of `[incremental_search]` becomes `Ctrl` (when you explicitly write
`forward = "Ctrl"`, and when you write `backward = "Shift"` without writing `forward`; in the latter
case the old default `Ctrl` applies through the migration of #2585), the 26 `Ctrl`+letter keys are
reserved for starting a search, so the 16 default ones (including the 10 added in #2587) **are
released without a warning**. The released keys do not return anywhere, and since the bare `Z` / `Y`
were removed in #2586, **you are left with no keys for Undo / Redo** (they can still be run from the
menu bar's "Edit" and the command palette). The 6 that were set aside (`Ctrl+K` / `Ctrl+M` /
`Ctrl+D` / `Ctrl+B` / `Ctrl+O` / `Ctrl+U`) go back to `Shift+C` / `Shift+M` / `Shift+D` / `Shift+L` /
`Shift+O` / `Shift+X` as before.

### The former table 3, "Keys that did not work when assigned" (resolved in #1575)

The arrows and `F10` were a band that is not on the reserved-key list yet did not work when assigned
(even writing the setting did not produce a warning). A bare `PageUp` / `PageDown` is the part where
that state was made explicit on the reservation side. Now all of them go through the exact-match lane
and **can be assigned normally** (table 1 and its notes).

Just a supplement on the path of `F10`: because Windows treats it as the key that launches the menu
bar, it arrives as `WM_SYSKEYDOWN` rather than `WM_KEYDOWN` (**`Shift+F10` is the same**. `Alt` is not
pressed, so `KF_ALTDOWN` is not set. By contrast `F9` / `Shift+F9` are `WM_KEYDOWN`). This band looks
up the exact-match lane on the `Alt`-not-pressed side of
[`process_keydown()`](../../../../src/presentation/key_event_filter.rs). Assigning `Shift+F10` also
stops the `WM_CONTEXTMENU` (the context menu) that `DefWindowProc` produces.

### `Ctrl` tier and `Alt` tier

- **`Ctrl`+letters are not reserved by default** (#2585. Only when `[incremental_search] forward` is
  `Ctrl` are all 26 letters reserved as incremental search starts). What can be assigned is only
  `Ctrl`-only chords, and `Ctrl+Shift`+letters remain reserved as the start of the reverse direction.
  The default bindings are the 16 of `Ctrl+A` / `Ctrl+B` / `Ctrl+C` / `Ctrl+D` / `Ctrl+F` /
  `Ctrl+K` / `Ctrl+L` / `Ctrl+M` / `Ctrl+O` / `Ctrl+T` / `Ctrl+U` / `Ctrl+V` / `Ctrl+W` / `Ctrl+X` /
  `Ctrl+Y` / `Ctrl+Z`, and the remaining 10 (`Ctrl+E` / `Ctrl+G` / `Ctrl+H` / `Ctrl+I` / `Ctrl+J` /
  `Ctrl+N` / `Ctrl+P` / `Ctrl+Q` / `Ctrl+R` / `Ctrl+S`) are free
  ([§ 1](#1-keys-that-are-completely-free)).
  **A `Ctrl`+letter that is not assigned does not fall through to the bare-letter command and does
  nothing.**
- **A binding specific to `Ctrl` works normally** (#1574). Interception is divided into lanes by
  the modifier being pressed, and for the `Ctrl` tier
  [`intercept_ctrl_in_view()`](../../../../src/presentation/keyboard/binding.rs) derives it from the
  binding table. It looks up only when `Ctrl` is pressed, so even if you assign `"Ctrl+F7"`, **the
  bare `F7` still passes through to the control default as before** (the `Shift` tier took the same
  form in #1494).
  - **Only a binding specific to `Ctrl+Shift` drags in the bare `Ctrl` tier.** This lane does not
    look at `Shift` per vkey, so writing `"Ctrl+Shift+F7"` also makes `Ctrl+F7` a target of
    interception and, unbound, it is swallowed (the same hole the `Shift` tier had before #1494). The
    `Ctrl+Shift` bindings of the default table (`Ctrl+Shift+Home` / `Ctrl+Shift+End`, #1390) also
    have bindings on the `Ctrl`-only side of the same keys, so no collateral damage occurs, and this
    hole appears **only when you write a `Ctrl+Shift`-specific binding for a key whose `Ctrl`-only
    side is unbound**.
  - **`Ctrl`+arrows, `Ctrl+PageUp` and so on work not in this lane but in the exact-match lane**
    (#1575). The reason is that the keys in the pass-through set are decided by the per-control
    handler before this lane; the fact that the binding takes effect does not change
    (`Ctrl+PageUp` / `Ctrl+PageDown` are filled by tab switching by default, and `Ctrl+←` /
    `Ctrl+→` by drive cycling).
  - Before #1574 there was no `Ctrl` lane, and a binding specific to `Ctrl` did not arrive at all
    unless that key had a separate non-`Ctrl` binding (only the 4 tab-operation keys worked, because
    `GlobalKeyHandler` picks them up separately). It is not a reserved key either, so no warning
    appeared.
- **`Ctrl+1` / `Ctrl+2` / `Ctrl+3` are not free.** Although there is no exact-match binding, the
  modifier fallback drops `Ctrl` and falls to the bare `1` / `2` / `3`, so the **display mode
  switches** (single pane / dual pane / tree display) work. `Ctrl+4` to `Ctrl+9` have no binding on
  the bare side either, so they are completely free.
  This is the reason the numbered tab selection `Ctrl+1` to `Ctrl+9` used by other file managers
  (#1428) is not the default: handing out only the free `4` to `9` would shift the numbers and the
  digits. Writing `"Ctrl+4" = "select-tab-4"` in `[keybindings]` lets the exact match take priority,
  so the binding itself is possible. What is lost when writing to `Ctrl+1` to `Ctrl+3` is **only
  the fallback route of that chord**: the override is per chord, so **the display mode switching with
  the bare `1` / `2` / `3` can be pressed as before**.
- **The `Alt` tier is derived from the table, so it works normally** (the interception with `Alt` is
  derived from the binding table by `intercept_alt_in_view()`). However, `Alt`+letters take the menu
  bar's mnemonics, so non-letter keys are recommended. `Alt+F4` (close the window) and `Alt+Space`
  (system menu) are reserved.
  - **Only the keys in the pass-through set (arrows / `PageUp` / `PageDown` / `F10`) are also
    decided by the exact-match lane in the `Alt` tier** (#1575). `intercept_alt_in_view()` looks at
    neither `Shift` nor scope per vkey, so passing them there would make a binding of
    `"Alt+PageUp"` drag in even `Shift+Alt+PageUp`, and a list-only binding would swallow the
    tree's `Alt+←`. The default history navigation (`Alt+←` / `Alt+→`, shared by all focuses) can be
    looked up by exact match, so it is unchanged.

### Symbol keys and physical layouts

The symbols that can be written in a `[keybindings]` chord are **only the 5 kinds** `\` `:` `^` `/`
`=`. In the JIS default the first 4 are filled (`\` = go to the root, `^` = toggle Pinned, `:` =
command palette, `/` = quick filter), and only `=` is free (table 1).

Symbols are held as virtual key codes (`VK_OEM_*`), and **both the engraving and the physical
position depend on the layout** (the JIS engraving is assumed. Only `=` is named by its US
engraving). Arranged by the measured scan codes:

| Virtual key | Chord name | JIS engraving (position) | US engraving (position) | JIS default | US default |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `VK_OEM_7` | `^` | `^` (top row, right of `-`) | `'` (home row, right of `;`) | Pinned | **Free** |
| `VK_OEM_PLUS` | `=` | `;` (home row, right of `L`) | `=` (top row, right of `-`) | Free | **Pinned** |
| `VK_OEM_1` | `:` | `:` (home row, right of `;`) | `;` (home row, right of `L`) | Command palette | Same as left |
| `VK_OEM_5` | `\` | `¥` (right end of the top row) | `\` (right of `]`) | Go to root | Same as left |
| `VK_OEM_2` | `/` | `/` | `/` | Quick filter | Same as left |

**Only Pinned is changed as the default in the US layout** (#1529). `VK_OEM_7` becomes the `'` of the
home row in US, which breaks the design (#657) of "a `^` that can be pressed alone with no modifier,
paired with the bookmark's `Q`", so it is moved onto `=`, which is at **the same physical position as
the JIS `^` key**. `VK_OEM_7` becomes free in US (one command does not occupy two keys). Because the
special stage does not look at `Shift`, `:` opens with either `;` or `:` (`Shift+;`) even in US, and
`/` and `\` have the same engraving in US too, so they are not changed. A layout that is neither JIS
nor US (German, French and so on) stays with the JIS defaults. For the detection and saving of the
layout see [§ Customizing key bindings](#customizing-key-bindings-41).

On the other hand, **the virtual key codes of the letters `A` to `Z`, the digits `0` to `9`, `F1` to
`F12` and the named keys do not depend on the layout**. The 3 tables above are derived from the JIS
default table, and what differs in US is only the two symbol rows: `=` / `Shift+=` become filled
(`Shift+=` is the fallback to the same Pinned as the bare key) and in exchange `^` / `Shift+^` become
free.

---
**Supplement**: Pressing **Enter** while the address bar has the focus navigates to the entered path.
**Ctrl+Backspace** deletes the previous path segment (only the selected part if there is a
selection). For details see [address_bar.md § Word deletion](../ui/address_bar.md#4-word-deletion-ctrlbackspace).

**Supplement**: While the subfolder completion candidates are open during path editing, the meaning of
the keys changes. **↑** / **↓** select a candidate (merely selecting does not navigate to that place;
**Enter** navigates), **Tab** confirms the selected candidate (the first one if none is selected), and
**Escape** closes only the candidates and continues the path editing (pressing it once more ends the
path editing itself as before). For details see
[address_bar.md § 11 Subfolder completion](../ui/address_bar.md#11-subfolder-input-completion-1377).
