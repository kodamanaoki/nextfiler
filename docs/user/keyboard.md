# Keyboard Shortcuts

NextFiler is built so that you can operate it with the keyboard alone. This page introduces the
**out-of-the-box state, that is, the default key bindings**.

> **You can also open the list inside the app with `F1`.** That list shows the bindings actually
> in use as they are, so after you change a key it is the accurate one (close it with `Esc`).

For an operation whose key you do not remember, open the **command palette with `:`** and type part
of its name to run it.

For what each feature does and how to call it, see the [Feature guide](features.md).

## Moving

| Key | What it does |
| :--- | :--- |
| `↑` `↓` | Moves the cursor up and down (a setting can make it wrap from one end to the other). In grid view, `←` `→` move it sideways |
| `PageUp` / `PageDown` / `End` | Moves the cursor one page up / one page down / to the last item (in the tree too). `Home` is not "to the top" in the list — it marks all ([Selecting and marking](#selecting-and-marking)); use `Ctrl+Home` |
| `Enter` | Opens (enters a folder; runs a file) |
| `Backspace` | Goes back to the parent folder (a setting can make it move to the list of drives from a place where you cannot go up any further). With the setting ["Up" during a filter](configuration.md#up-during-a-filter) turned on, the first press while a filter is applied only clears the filter |
| `←` / `→` | With the setting turned on, goes up to the parent folder with `←` in the left pane and `→` in the right pane (in details view when groups are not shown) |
| `\` | To the top of the current drive |
| `Ctrl+←` / `Ctrl+→` | Moves to the adjacent drive (in drive letter order; going past the end wraps to the other end). By default it goes to the place you last had open on that drive. A disc drive with no disc or a card reader with no card is skipped. When the drive it lands on cannot be opened (such as a disconnected network drive), a message appears and you stay where you are |
| `Alt+←` / `Alt+→` | Goes back / forward in the history of places shown (the same as the mouse back / forward buttons) |
| `Alt+↓` | Opens the history of places shown as a list and moves directly to the one you choose (decide instantly with the `1` to `9` keys; the current place has a check mark) |
| `L` | Moves to a place you specify |
| `Ctrl+L` | Moves to the address bar so you can type a path directly (you also get there by cycling with `Tab`; nothing changes when you are already in the address bar) |
| `Ctrl+B` | Chooses from the list of bookmarks and moves there |
| `F5` | Reloads the display to the latest state |
| `Ctrl+Home` / `Ctrl+End` | Moves the cursor to the very top / bottom of the list (marks do not change; in the tree, to the first / last folder) |
| `Tab` / `Shift+Tab` | Switches the place being operated in order (address bar → command bar → folder bar → tree → left → right → preview, then back to the start; the command bar, folder bar, tree and preview only while shown). While you are typing in a filter (`/`), the search bar (`S`), mark by pattern (`G`), the command palette, the tab list or "Go to place", `Tab` does not cycle: it returns to the list or tree you came from |
| `F6` | Moves to the opposite pane (when in dual pane; it does not change the place, only the side being operated. It works even while typing in the address bar) |

### While typing a path in the address bar

If you type part of a path such as `C:\Win`, candidates for the folders in that place open below (for
1 character, those that start with it; for 2 or more characters, those that contain it in the middle
of the name also appear). Only while the candidates are open, the following keys behave differently.

| Key | What it does |
| --- | --- |
| `↓` / `↑` | Chooses a candidate (choosing alone does not move there) |
| `Enter` | Moves to the place of the chosen candidate |
| `Tab` | Enters the chosen candidate (the top one if none is chosen) and then shows candidates for the folders inside it |
| `Esc` | Closes only the candidates (press again to leave the input) |

While the candidates are closed, `↑` fills in the history of places and `↓` the bookmarks, in order
(as before).

Folder candidates appear only for places where a typed name leads somewhere: drives, network shares
written with the share name (`\\server\share\`), and SFTP / FTP / WebDAV / S3 servers and the inside
of a Seafile library (a folder alias such as `~\` is expanded first). **No candidates appear** in Google Drive, Box, MEGA, OneDrive, Dropbox, pCloud
and the other cloud services, inside archives, in shell locations (such as This PC), in search
results, in the Seafile library list, or for a network path that stops at the server
(`\\server\`).

When the input is empty or is the start of a connection type's name (such as `s` or `sf`), the
candidates are connection types instead (`sftp://`, `ftp://`, `ftps://`, `webdav://`, `davs://`,
`s3://`, `s3http://`, `seafile://`, `seafilehttp://`, `mega://`): typing letters narrows them, and
`Tab` or `Enter` on a chosen one fills it in without moving.

In the input field, `Ctrl+Backspace` deletes one segment at a time back to the previous
separator (`\`, `/`, a space, a tab or `:`). When text is selected, it deletes only the selection.

### The same completion works in dialogs where you enter a destination

The same completion can be used in the "move to a place you specify" dialog (`L`) and in the dialogs
where you type the destination of a copy, move, extract (including taking items out of an archive)
or link creation. The keys behave almost the same, with only these two differences (and the
connection-type candidates appear only in the address bar).

- `Enter` confirms the dialog right away with the place of the chosen candidate (the same as pressing
  OK).
- `Esc` first closes only the candidates. Press it again to close the dialog itself.

The places where no candidates appear are the same as in the address bar.

## Searching

| Key | What it does |
| :--- | :--- |
| `/` | Narrows the current list in place (`Enter` returns to the list keeping the filter, `Esc` clears it). While you are operating the tree, it narrows the tree ([Keys used in the folder tree](#keys-used-in-the-folder-tree-on-the-left)) |
| `Shift+Enter` (while typing a filter) | Holds the current filter term (press it with the input empty to clear it). While held, the same filter keeps applying when you move to other folders. While held, folders are exempt from the filter and always shown (while typing, folders are filtered as before). The way to release the hold is a mode-less `Esc` |
| `S` / `Ctrl+F` | Searches. The results can be opened and operated like a folder |
| `:` | Command palette. Finds an operation by name and runs it |
| `F1` | Opens the list of shortcuts inside the app (close it with `Esc`. It shows the bindings actually in use) |
| `Shift` + letter | Jumps to the item that starts with the typed letter (press the same key repeatedly to go to the next item). Once the search has started, letters typed without `Shift` add to the search term. `Shift` can be changed to another modifier key ([Changing the modifier key of jump-to-item search](#changing-the-modifier-key-of-jump-to-item-search)). The keys you can use during a search are in [What you can do during jump-to-item search](#what-you-can-do-during-jump-to-item-search) |
| `Ctrl+Shift` + letter | Same as above. Goes back to the previous item |

## Selecting and marking

When you operate on several files at once, mark them first.

| Key | What it does |
| :--- | :--- |
| `Space` | Marks / unmarks the item at the cursor and moves the cursor to the next item (on the last item it stays). `..` cannot be marked, and nothing happens on it |
| `Shift+↑` / `↓` / `End` / `PageUp` / `PageDown` | Moves the cursor while marking the range it passes. Marks you had before you started pressing stay, and when you turn back, items that left the range return to their state from before you started pressing (in grid view, `Shift+←` / `→` do the same) |
| `Ctrl+Shift+Home` / `Ctrl+Shift+End` | Moves the cursor to the very top / bottom while marking the range it passes (marked the same way as the row above) |
| `Home` | Marks all / unmarks all |
| `Ctrl+A` | Selects all items in the list (list only; nothing happens in the tree) |
| `Shift+Home` | Inverts the marks |
| `G` | Marks by specifying a wildcard (such as `*.txt`) |

## Operating on files

| Key | What it does |
| :--- | :--- |
| `C` | Copy |
| `Ctrl+C` / `Ctrl+X` / `Ctrl+V` | Copy / cut / paste with the clipboard (copy and cut apply to the selected folder in the tree. The paste destination is the current place of the pane being operated) |
| `M` | Move |
| `Ctrl+K` / `Ctrl+M` | Choose a destination from the bookmarks and copy / move |
| `B` | Duplicate in the same place |
| `D` or `Delete` | Delete. Where the items go depends on the place: the Recycle Bin on a local fixed drive; the [Virtual Trash](features.md#virtual-trash) on network shares, removable drives and SFTP / FTP / WebDAV / S3 servers; the service's own trash on cloud storage. Inside a ZIP file the deletion is permanent. Whether Undo can bring the items back also depends on the place — see the table in [Deleting files on cloud storage does not go well](troubleshooting.md#deleting-files-on-cloud-storage-does-not-go-well) |
| `Ctrl+D` or `Shift+Delete` | Permanently delete (does not go through the Recycle Bin. It cannot be undone) |
| `R` | Rename (batch rename when several are selected) |
| `F2` | Rename in place inside the list |
| `K` | Create a new folder |
| `N` | Create a new file |
| `P` | Compress |
| `U` | Extract |
| `A` | Change attributes |
| `T` | Change dates and times |
| `I` | Show properties |
| `Ctrl+Z` / `Ctrl+Y` | Undo the last operation / redo what was undone (you can also run them from the Edit menu or from `undo` / `redo` in the command palette) |

While you are in the address bar, an input field or the body of the preview, `Ctrl+C` / `Ctrl+X` /
`Ctrl+V` / `Ctrl+A` act on the text in that field (they do not do what the list above says).

While the Recycle Bin is open, `D` / `Delete` also **permanently delete**. This is because an item
already in the Recycle Bin cannot be sent to the Recycle Bin, and Windows itself shows the
confirmation. Renaming is not possible inside the Recycle Bin.

### In the rename dialog

In the name input field opened with `R`, you can paste part of the original name (it goes in at the
cursor position).

| Key | What it does |
| :--- | :--- |
| `Alt+F` | Pastes the whole original name |
| `Alt+W` | Pastes the original name without the extension |
| `Alt+E` | Pastes only the extension of the original name (no `.` is added) |

From the "Assist..." button at the lower left (`Alt+A`), in addition to the three above you can do
the following.

- Insert today's date (`2026-10-17`) or the current date and time (`20261017_153000`). The format is
  the same as the date and time insertion of batch rename.
- Remove suffixes added by duplicating or a name collision, such as " - Copy" (including the
  localized form Windows adds in a Japanese, Simplified Chinese, Korean, German, Spanish, Brazilian Portuguese or French environment), " (2)" and "~1" (numbers of 4 or more digits, like `(2023)`, are kept).
- Remove the digits at the start / end of the name together with the adjacent separator (space, `_`,
  `-`, `.`).

The removing operations do not touch the extension. If you insert right after opening (with the whole
name still selected and nothing typed yet), the name is not erased and the text goes in before the
extension. Every operation can be undone with `Ctrl+Z`.

## Opening and handing off to external apps

| Key | What it does |
| :--- | :--- |
| `Enter` | Opens with the associated app |
| `E` | Opens with the app for editing |
| `V` | Opens with the viewer app registered in the settings ([Settings](configuration.md#viewing-app-viewer)) |
| `X` | Runs the item at the cursor: enters a folder, goes up on `..`, and opens a file with its associated app. Unlike `Enter`, an archive is opened with its associated app instead of being entered |
| `Ctrl+U` | Chooses and runs an external command registered in the settings ([Settings](configuration.md#registering-external-commands)) |
| `Shift+F4` | Opens a terminal in the folder you are viewing (local folders only) |

## Changing how things are displayed

| Key | What it does |
| :--- | :--- |
| `1` | Single-pane display (you can also switch from the *View* menu) |
| `2` | Dual-pane display (side by side; you can also switch from the *View* menu) |
| `3` | Shows / hides the folder tree on the left |
| `F3` | Shows / hides the preview (when the Details tab is showing, switches to the Preview tab) |
| `Ctrl` + mouse wheel | Changes the icon size in steps (details → medium → large → extra large) |
| `O` | Makes the opposite pane the same place as the one you are viewing (in dual pane) |
| `Ctrl+O` | Makes the pane you are viewing the same place as the opposite one (in dual pane) |
| `←` / `→` | Collapses / expands a group (when the list is displayed in groups; see below) |

When the list is displayed in groups, a group's heading can take the cursor:

- In details view, `←` on an item collapses its group and puts the cursor on the heading.
- In grid view, `←` / `→` on an item move sideways; `↑` / `↓` stop on the headings on the way.
- On a heading, `Enter` or `Space` collapses / expands the group, `←` collapses an expanded group,
  and `→` moves to the group's first item (expanding the group if it is collapsed). `Space` on a
  heading marks nothing.

### Details pane

With the *Details* tab at the top of the Preview Pane, or *View > Preview and Details > Details Pane*, you can keep showing
at the side the name, location, size, dates and times and attributes of the selected item, the date
taken of a photo or the artist of a piece of music, where a link points, the other names of a hard
link, the alternate data streams, and the tags attached. There is no default key
(you can assign the command `toggle-info-pane` in `[keybindings]`). Click a tag to move to the list
of items with that tag, remove it with "×", and add one with "+".

When the rows do not all fit, they scroll with the mouse wheel, the scroll bar at the right edge, or
the keys below, and the tags stay visible at the bottom of the pane (a very low pane shows the rows
only). Tags that do not fit are counted as "N more" next to the "Tags" heading; "+" is always
there.

Tags can also be operated from the keyboard. When you move focus to the details pane with `Tab`, the
selected tag gets a thick frame.

| Key | What it does |
| :--- | :--- |
| `←` / `→` | Selects the previous / next tag (the end is "+") |
| `Home` / `End` | Selects the first tag / "+" |
| `Enter` | Moves to the list of items with the selected tag. For "+", opens the menu for attaching a tag |
| `Delete` | Removes the selected tag (only for a tag showing "×") |
| `↑` / `↓` | Scrolls the rows by one line (only while the rows do not all fit) |
| `PageUp` / `PageDown` | Scrolls the rows by one page (only while the rows do not all fit) |

There is also a command `switch-side-pane-tab` that switches between the *Details* and *Preview*
tabs without closing the pane. It has no default key (run it from the command palette, or assign it
in `[keybindings]`). It works only while the pane is open: when the pane is closed, the key does
nothing and the command does not appear in the palette. `F3` and `toggle-info-pane` close the pane
when pressed on the tab currently shown.

### Showing the preview in a separate window

The side pane can also be shown in a floating separate window (*View > Preview and Details > Show Preview in Separate
Window*, the command `toggle-preview-window`; there is no default key). The Preview / Details tabs,
moving to the next file, the slideshow, search and image operations are the same contents as the
right dock, moved to the separate window as they are. The separate window is always on top by default
(switch with `toggle-preview-window-topmost`). Showing it leaves focus in the list, and the position,
the size and whether it is a separate window are saved. Running `toggle-preview-window` again
closes the separate window and puts the pane back in the right dock.

The keys while the separate window is active are as follows.

| Key | What it does |
| :--- | :--- |
| `←` / `→` | While something other than text (an image, folder information, the Details tab, and so on) is shown, moves to the previous / next file. In text it moves the cursor in the body, and when tags can be selected on the Details tab it selects tags |
| `Esc` | Closes the separate window when there is nothing to cancel, such as a search bar or a rectangular selection |
| `F3` | While the Preview tab is shown, closes the separate window (on the Details tab, switches to the Preview tab. The same as the right dock) |

### Operations inside the preview

You can use these after moving focus to the preview with `Tab`, or after clicking the preview.

| Key | What it does |
| :--- | :--- |
| `/` | Searches inside the body (when text is shown) |
| `Enter` / `Shift+Enter` | Moves to the next / previous candidate (while typing a search) |
| `Esc` / `Tab` | Stops the search and returns to the body |
| `Ctrl+C` | Copies the selected range (select it by dragging with the mouse) |
| `Alt` + drag | Selects a rectangular range (block). `Alt+Shift` + click extends the range |
| `Alt+Shift+↑` / `↓` / `←` / `→` | Selects a rectangular range with the keyboard. It starts at the cursor position and grows one line / one character at a time in the direction pressed |
| `Alt+Shift+Home` / `End` | Extends the rectangular range to the start / end of the line |
| `Esc` | Stops block selection (if you are typing a search, stops the search first) |
| `Ctrl+A` | Selects the whole body |
| `PageUp` / `PageDown` | Scrolls the body one page (the cursor moves with it) |
| `Home` / `End` | Moves the cursor to the start / end of the line (the body does not scroll) |
| `Ctrl` + mouse wheel | Zooms the image in / out (the mouse position is the center) |
| Double-click | Switches the image between "fit to screen" and "actual size" |
| `[` / `]` | Rotates the image 90 degrees to the left / right (when an image is shown) |

When you have zoomed an image so that it no longer fits the frame, you can move it by dragging.
Turning only the mouse wheel moves it up and down. When you select another file, the zoom goes back
to "fit to screen".

While an image is shown, **right-clicking the image** also lets you flip horizontally, flip
vertically, show at actual size, show the whole image and copy the image. The same operations can be
called from the command palette (`:`). They can be assigned to any key in `[keybindings]`
(`preview-flip-horizontal` and so on). **The rotation keys `[` / `]` are fixed in the program** and
cannot be written in `[keybindings]` (only 5 symbols can be written in the settings: `\` / `:` / `^`
/ `/` / `=`).
Note that rotating and flipping change **only the display**. The file itself is not rewritten, and
when you select another file it returns to its original orientation.

To copy part of a text, select it by dragging with the mouse and press `Ctrl+C`, or **right-click**
the body and choose "Copy Selection". **Dragging while holding `Alt`** selects only a **rectangular
range** (block) across lines — handy for taking out just one column of a log or one column of a
table. When you copy, the relevant part of each line is placed one per line (a line shorter than the
range becomes an empty line). When a long line is wrapped, the wrapped part is counted as a separate
line. Block selection is cleared by an ordinary click, cursor keys, a search, or showing another
file.

A large text ends with "…(truncated — right-click and choose “Load the Whole Text” to see the
rest)". To read the rest, **right-click** the body and choose "Load the Whole Text". A file too large
even for that is opened with `V` (the viewer).

## Tabs

| Key | What it does |
| :--- | :--- |
| `Ctrl+Insert` / `Ctrl+T` | Opens a new tab |
| `Ctrl+F4` / `Ctrl+W` | Closes the current tab |
| `Ctrl+PageUp` / `Ctrl+PageDown` | To the previous / next tab |
| `Ctrl+↓` | Opens the list of open tabs and switches by narrowing with a name or path (recently closed tabs can also be chosen and reopened. Press Enter without typing anything to go to the previous tab) |

`Ctrl+T` / `Ctrl+W` work while you are operating the list or the tree. While you are in the address
bar or the preview, use `Ctrl+Insert` / `Ctrl+F4`. While you are renaming in place (`F2`) or typing
in the search bar of the preview, none of these tab keys reach the app; finish or cancel the input
first.

## Registering (bookmarks and Pinned)

| Key | What it does |
| :--- | :--- |
| `Q` | Adds the current place to the bookmarks / removes it |
| `^` | Adds the current place to *Pinned* in the left tree / removes it (`=` on an English (US) layout keyboard) |

You can reorder *Pinned* by dragging pins in the left tree. Dropping on the upper half of a row puts
it before that row, and dropping on the lower half puts it after. Only the order moves; the folder a
pin points to is not moved.

## Cloud storage

| Key | What it does |
| :--- | :--- |
| (no default key) | Manages the connection targets of cloud storage ([setup steps](cloud-setup.md)). Open it from "Manage Cloud Connections..." in the Network menu or from the command palette. You can also assign a key to `cloud-manage` in `[keybindings]` |

## Quitting

Pressing `Esc` shows a quit confirmation. However, while you are typing in a filter, search, command
palette, path edit or the like, or while dragging, it only cancels that and no confirmation appears.

## Keys used in the folder tree on the left

While you are operating the tree, the following keys work for the tree.

| Key | What it does |
| :--- | :--- |
| `↑` `↓` | To the folder above / below |
| `→` | Opens / goes into the folder inside |
| `←` | Closes / goes to the parent folder |
| `/` | Narrows the tree in place. Only the folders matching the typed word, and the levels above them, remain (`Enter` returns to the tree keeping the filter, `Esc` clears it and returns to the original way of being open). It searches only within folders that have been opened once |

The file operation keys (`C` `M` `K` `D` `R` and so on) and `Ctrl+C` / `Ctrl+X` / `Ctrl+V` can be
used in the tree as they are (the target of `Ctrl+C` / `Ctrl+X` is the folder selected in the tree,
and the paste destination of `Ctrl+V` is the current place of the pane being operated).
`I` / `A` / `T` in the tree run the folder versions of properties, attributes and dates and times
(`folder-information` / `folder-attributes` / `folder-timestamp`) for the selected folder.
However, list-only operations (`E` edit, `P` compress, `U` extract, `Space` mark, `Ctrl+A` select all,
`G` mark by pattern, `Home` / `Shift+Home` toggle / invert all marks, `Ctrl+K` / `Ctrl+M` copy / move
to a bookmark, and so on) do nothing in the tree.

Unlike Explorer, there is no feature that moves to the folder starting with a letter when you press
that letter key. Letters that have no key assigned (by default `F` `H` `J` `W` `Y` `Z`) do nothing
when pressed in the tree or the list, except during an incremental search.

**Right-clicking an empty area** of the tree shows a menu of only the operations unrelated to
folders ("Expand to Current Folder", "Collapse All", "Filter Tree" and so on). Its contents differ
from the menu shown when you right-click on a folder row.

## Operations with no default key

Because the policy is to put only frequently used operations on keys, the following operations have
no default key. Run them from a menu or from the command palette (`:`), or assign them to any key
with the method described later. Some of them (batch rename, split / join, the diff tool, tags,
the Undo history, Go to place, the Job List and others) are explained in more detail in the
[Feature guide](features.md).

| Operation | Name to type in the command palette |
| --- | --- |
| Copy Full Path | `copy-path` |
| Copy Name | `copy-name` |
| Copy Quoted Full Path | `copy-path-quoted` |
| Copy with Forward Slashes | `copy-path-forward-slash` |
| Copy with Double Backslashes | `copy-path-double-backslash` |
| Copy Long Path Form (`\\?\`) | `copy-path-extended` |
| Copy 8.3 Short Form | `copy-path-short` |
| Copy Folder Structure (Relative Paths) | `copy-dir-tree` |
| Batch Rename | `batch-rename` |
| Toggle Hidden Files | `toggle-hidden` |
| Include Subfolders | `toggle-subfolders` |
| Split File / Join Files (list only) | `split` / `join` |
| Compare with diff tool (WinMerge and others. [Settings](configuration.md#diff-tool)) | `compare-files` |
| Restore from the Recycle Bin | `restore` |
| Empty Recycle Bin | `empty-recycle-bin` |
| Center Window (bring the window back to the center of the screen) | `center-window` |
| Notification History (review notices that have disappeared) | `notifications` |
| Undo history (undo only an operation chosen from the list. It is also in the Edit menu) | `undo-history` |
| Go to place (lists bookmarks, Pinned, drives, standard folders and visit history in one list, narrows it, and moves to the one you choose. There is no default key; you can assign any key with [Changing key bindings](#changing-key-bindings)) | `go-to-place` |
| Job List (see running and waiting jobs and stop them) | `jobs` |
| Tag items (a popup chosen with number keys. List only) | `tag-items` |
| Remove all tags (list only) | `clear-tags` |
| Group into new temporary tag (list only) | `new-temporary-tag` |
| Expand Tree to Current Folder (expand the tree to the folder now open) | `tree-reveal-current` |
| Collapse All Tree Nodes | `tree-collapse-all` |
| Collapse Tree Except Current Folder | `tree-collapse-others` |
| Lock / unlock the tree selection (while locked, selecting does not open the folder; Enter opens it) | `toggle-tree-lock` |
| Open the selected folder in the other pane | `open-in-other-pane` |
| Move to the left pane / move to the right pane (the absolute version of `F6`) | `focus-left-pane` / `focus-right-pane` |
| Choose Sort Order (a popup chosen with number keys) | `sort-menu` |
| Next / Previous Sort Key (cycles in the order name → size → date modified → date created → type) | `sort-next-role` / `sort-prev-role` |
| Sort by Name / Size / Date Modified / Date Created / Type | `sort-by-name` / `sort-by-size` / `sort-by-modified` / `sort-by-created` / `sort-by-type` |
| Sort by Date Taken / Dimensions / Title / Artist / Album / Page Count | `sort-by-date-taken` / `sort-by-dimensions` / `sort-by-title` / `sort-by-artist` / `sort-by-album` / `sort-by-pages` |
| Sort Ascending / Descending | `sort-ascending` / `sort-descending` |
| Then Sort by Name / Size / Date Modified / Date Created / Type (add, switch or remove the 2nd and 3rd keys) | `sort-then-by-name` / `sort-then-by-size` / `sort-then-by-modified` / `sort-then-by-created` / `sort-then-by-type` |
| Then Sort by Date Taken / Dimensions / Title / Artist / Album / Page Count | `sort-then-by-date-taken` / `sort-then-by-dimensions` / `sort-then-by-title` / `sort-then-by-artist` / `sort-then-by-album` / `sort-then-by-pages` |
| Clear Secondary Sort Keys (remove the 2nd and 3rd sort keys) | `sort-clear-secondary` |
| Reopen closed tab | `reopen-closed-tab` |
| Swap Pane Contents | `swap-panes` |
| Copy Folder Path (the folder you are viewing) | `copy-parent-path` |
| Toggle Grid/Details View | `toggle-grid` |
| Open in File Explorer | `open-in-explorer` |
| Settings | `settings` |
| Toggle last pattern mark (meaningful right after confirming with `G`) | `mark-pattern-toggle` |
| Mark by folder comparison (in dual pane) | `compare-mark` |
| Toggle Details Pane | `toggle-info-pane` |
| Switch Side Pane Tab (Details / Preview) | `switch-side-pane-tab` |
| Toggle Preview in Separate Window | `toggle-preview-window` |
| Manage Cloud Connections | `cloud-manage` |
| Preview the Next / Previous File | `preview-next` / `preview-prev` |
| Start or Stop the Slideshow | `preview-slideshow` |

> **You can open the selected folder on the opposite side.** Right-click a folder in the list or in
> the folder tree and choose "Open in Other Pane", and **the place you are viewing stays as it is**
> while only the opposite side changes to that folder. In single-pane display it switches to dual
> pane before opening, so you do not need to press `2` first.

> **You can attach tags with the number keys.** Right-click an item and open "Tags", and numbers
> appear for up to 9 tags, from the top in the order they were registered. Press that number key and
> the tag is attached or removed on the spot. If you assign `tag-items` to any key, you can bring up
> the same popup without right-clicking. See [Tagging files](features.md#tagging-files) for what
> tags do.

> **You can change the sort order with the keyboard alone.** In the popup opened with *View > Sort
> By...*, the current key and the ascending / descending check marks are listed. You can choose with
> the number keys. Changing the key leaves ascending / descending as it is, and changing ascending /
> descending leaves the key as it is. It also works in grid view, which has no column headings.
> Sorting by metadata such as date taken or title is under "Metadata" in the popup (you can choose it
> even when the column is not shown). The commands that switch to the next / previous key do not go
> through metadata. For example, if you write `"Ctrl+Shift+Down" = "sort-next-role"` in
> `[keybindings]`, one key switches to the next key. In that case the list's `Ctrl+Shift+↓` (range
> selection, the same as `Shift+↓`) can no longer be used, so do range selection with `Shift+↓`.

> **Up to 3 sort keys can be stacked.** If you click a column heading while holding `Ctrl`, that
> column is added as the "next key". For example, click "Type", then hold `Ctrl` and click "Date
> Modified", and files of the same type are arranged in order of date modified. The heading of an
> added column gets ▲/▼ and a sequence number (2, 3). `Ctrl`+click again makes it descending, and
> once more removes it. If you click another column without `Ctrl`, it goes back to sorting by that
> column only (when you click the current 1st column, only the direction changes and the added keys
> stay). From the keyboard, you can do the same with "Then Sort By" in the sort popup, or with the
> `sort-then-by-*` commands. The stacked keys are also remembered for each folder.

## Changing key bindings

In *Customize > Key bindings* in the Settings dialog, you can check the current bindings as a list
and edit them as they are. You can narrow by command name or key, press the key you want to assign
for real and have it captured with "Add...", remove with "Remove", and go back with "Reset" and
"Reset all". With "Applies in", you can choose both the list and the tree, the list only, or the tree
only (list-only and tree-only commands cannot be chosen). "OK" cannot be pressed for a key that
cannot be changed or a key that cannot be written in the settings. If you press a key already
assigned to another command, that command's name is shown, and "OK" replaces it.

When you press "OK" or "Apply", **it takes effect immediately without a restart**.

User commands that have an alias are also listed here. However, the list is built from the
registrations at the time you opened the Settings dialog, so for a registration whose alias you added
or changed in "User commands" in the same dialog, close the dialog with "OK" once and reopen it
before you assign it.

> **If you change keys in the dialog, `[keybindings]` is rewritten.** If you press "OK" without
> changing any key, the bindings stay as they are. If you change even one, it is rewritten from the
> differences from the defaults, so hand-written lines that were not taking effect to begin with (a
> command name that does not exist, a binding to a key that cannot be changed, and so on) are
> erased. Note that every save rewrites the whole `config.toml`, so comments you wrote by hand are
> not kept, and the entries may be reordered and their quoting changed (`"Delete" = ""` becomes
> `Delete = ""`).

You can also make the same bindings by writing `[keybindings]` directly in `config.toml`. The
format is `"key" = "command name"`. **Content you rewrote directly takes effect when you open the
Settings dialog and press "OK"** (changes to the file are not watched, so otherwise it takes effect
after you restart NextFiler).

```toml
[keybindings]
"F" = "copy-path"          # assign to an operation that has no default key
"Ctrl+N" = "copy-name"
"F11" = "preview"          # also open and close the preview with F11
"H" = "toggle-hidden"
"Delete" = ""              # an empty string disables that key
```

### How to write keys

- The modifier keys are `Ctrl+` (or `Control+`) / `Alt+` / `Shift+` (case and order are free).
- Key names are the letters `A` to `Z`, the digits `0` to `9`, `F1` to `F24`,
  `Space` `Delete` `Insert` `Home` `End` `PageUp` `PageDown`,
  `Enter` `Tab` `Esc` `Backspace` (these 4 are "keys that cannot be changed", so even with a modifier
  key they cannot be used as the first stroke. `Enter` `Tab` `Backspace` can be written as the second
  stroke of a two-stroke key. `Esc` is used for canceling, so it cannot be written as the second
  stroke either),
  `Left` `Right` `Up` `Down`, and the symbols `\` `:` `^` `/` `=`.
- These other spellings are accepted too: `Del` `Ins` `PgUp` `Prior` (= `PageUp`), `PgDn` `Next`
  (= `PageDown`), `Return` (= `Enter`), `Escape` (= `Esc`), and `Backslash` `Colon` `Caret` `Slash`
  `Equal` `Equals` for the symbols.
- You can assign the same operation to several keys.
- A command name is the same as the name shown next to a candidate in the command palette (`:`).
  Case and the separators `-` and `_` are not distinguished. Short aliases (`cp`, `info` and so on)
  can also be used.

### Changing only in the list or only in the tree

A key written directly in `[keybindings]` as above changes in both the file list and the folder tree.
To change only one of them, write it in `[keybindings.list]` (the list) or `[keybindings.tree]` (the
tree).

```toml
[keybindings.list]
"J" = "copy-path"          # assign J in the list only (J in the tree does not change)

[keybindings.tree]
"H" = "toggle-hidden"      # assign H in the tree only
```

- A key written in a section replaces only that side. The bindings on the opposite side do not
  change.
- They are layered in the order `list`, then `tree`, after what is written directly in
  `[keybindings]`. If you write the same key in both, the section takes priority.
- Setting the value to `""` disables it on that side only.
- A command that can be used only on the opposite side (for example, writing a list-only command in
  `[keybindings.tree]`) and a section with a name other than `list` or `tree` are ignored.

### Keys pressed in two steps (two-stroke)

If you write two keys separated by a space, it becomes a binding of "press the first, then press
the second" (up to two).

```toml
[keybindings]
"J I" = "information"      # press J, then I for properties
"J N" = "new-folder"       # press J, then N for a new folder
```

- When you press the first key, "waiting for the next key (Esc to cancel)" appears in the status
  bar. You can cancel with `Esc`. There is no timeout.
- If you press a key with no binding as the second, "… is not assigned to anything" is shown and
  it ends. The second key never acts as a binding of its own.
- The wait is also released if you operate something other than the list or tree such as the address
  bar, move focus to the list or tree, or switch windows.
- **A single-key binding that starts with the same key can no longer be used.** For example, if you write
  `"X K"`, the default `X` (run) does not work on its own.
- The first key cannot be a key listed under "Keys that cannot be changed". The second can be
  anything except `Esc` (`Enter`, `Tab`, and `Ctrl` + letter are also fine).

> **A note when you go back to an old version:** If you open a `config.toml` containing a section such
> as `[keybindings.list]` with an old version, the whole configuration cannot be read and it starts
> with the default settings (the original file is kept as `config.toml.invalid`). Before going back,
> delete the section or keep a copy of it elsewhere.

### Keys that cannot be changed

The following keys have no effect even if you assign them.

- `/` `:` `S` without `Ctrl` (including with `Shift` / `Alt`. Filter, command palette, search)
- `Shift` + letter and `Ctrl+Shift` + letter (all 26 letters are reserved because they are used for
  jump-to-item search. If you change the modifier key, what is reserved also becomes the changed
  modifier key + letter)
- `Ctrl+Alt` + letter
- `Enter` `Esc` `Tab` `Backspace`
- `Alt+F4` (close the window) and `Alt+Space` (system menu) — Windows uses them

### Free keys

The following keys have nothing assigned by default and can be used as they are.

| Kind | Keys |
| --- | --- |
| Letters | `F` `H` `J` `W` `Y` `Z` (together with `Shift` they start jump-to-item search) |
| `Ctrl` + letter | `E` `G` `H` `I` `J` `N` `P` `Q` `R` `S` (the 10 with `Ctrl`. They do not fall through to the command of the bare letter, and nothing happens when pressed. The 16 `Ctrl+A` `Ctrl+B` `Ctrl+C` `Ctrl+D` `Ctrl+F` `Ctrl+K` `Ctrl+L` `Ctrl+M` `Ctrl+O` `Ctrl+T` `Ctrl+U` `Ctrl+V` `Ctrl+W` `Ctrl+X` `Ctrl+Y` `Ctrl+Z` have default bindings) |
| Digits | `0` `4` `5` `6` `7` `8` `9` (also with `Shift`) |
| Function | `F4` `F7` `F8` `F9` `F10` `F11` `F12` (also with `Shift`. However, `Shift+F4` is used to open a terminal. `F6` is the key that moves to the opposite pane) |
| Symbols | `=` (also with `Shift`. On a Japanese (JIS) layout, the `;` key) |
| Editing keys | `Insert` (also with `Shift`). `End` has no command, but it moves to the last item and `Shift+End` marks to the end. If you assign `End`, both of these are lost, because `Shift+End` then runs the command of `End` (see the paragraph after this table) |
| Arrows | `←` `→` `↑` `↓` (alone and with `Shift`. If you assign one with `Shift`, range selection in that direction stops working. `Ctrl+←` `Ctrl+→` (cycling drives), `Ctrl+↓` (tab list), and `Alt+←` `Alt+→` `Alt+↓` (history) are in use) |
| Page | `PageUp` `PageDown` (also with `Shift`. With `Ctrl` they switch tabs) |

Among the symbol keys, apart from `=` (`\` `:` `^` `/`) there are no free ones.

**Why many `Shift` / `Ctrl` combinations are not listed as free:** when a combination has no binding
of its own, NextFiler drops the modifiers in the order `Shift`, then `Ctrl`, then both, and runs the
command of the first combination that has one. So `Shift+1` / `Shift+2` / `Shift+3`, `Shift+F1`,
`Shift+F5`, `Shift+Space` / `Ctrl+Space` and `Ctrl+Delete` run the same command as the key without
the modifier. A combination you bind yourself always wins. The exceptions:

- `Alt` is never dropped.
- `Ctrl` + letter is never dropped to the bare letter (an unassigned `Ctrl+R` does nothing).
- The arrow keys, `PageUp` / `PageDown` and `F10` work only as written
  ([below](#arrow-keys-page-keys-and-f10-work-only-as-written)).

The defaults of the symbol keys change in part depending on the keyboard layout. On first launch,
NextFiler checks whether the keyboard you use is a Japanese (JIS) or an English (US) layout, writes
`keyboard_layout = "jis"` (or `"us"`) to `config.toml`, and follows that value from then on.

- **On an English (US) layout, the key for pinning is `=`, not `^`.** It is the key in the same place
  as the `^` key on JIS. Instead, the `'` key is free (write `"^"` in the settings).
- Other keys are the same regardless of the layout. On a layout that is neither JIS nor US, the
  defaults are the same as JIS.
- Replacing the keyboard does not change it automatically. To change it, rewrite the value of
  `keyboard_layout`, or delete that line and start again. Bindings you wrote in `[keybindings]`
  always take priority over these defaults.

> **Even if you assign only a `Shift` combination, the bare press without `Shift` stays as it is.**
> For example, even if you write only `"Shift+F7"`, `F7` can still be used as before. The same goes
> for a binding with `Ctrl`. However, when you write only a `Ctrl+Shift` combination, the
> combination with `Ctrl` alone does nothing.

#### Arrow keys, page keys and F10 work only as written

For these three kinds, the keys' original roles (moving the cursor, moving pages, the menu bar) are
important, so they become a command **only when you press exactly the combination you wrote**.

- Even if you assign `"Up"`, range selection with `Shift+↑` remains.
- Even if you assign a list command to `"Left"`, `←` (collapse) in the folder tree remains.
- The original behavior of the combination you assigned is lost. For example, assigning `"Left"`
  loses sideways movement in large icon view, assigning `"F10"` loses the operation that opens the
  menu bar (you can still open it with `Alt`), and assigning `"Shift+F10"` loses the right-click
  menu.
- **In details view, `←` `→` do nothing to begin with.** That makes it a good place to put the kind
  of binding other file managers often have, such as "`←` to the parent folder, `→` to open".
- A combination with `Alt` is treated the same way. The default `Alt+←` / `Alt+→` (history back /
  forward) can still be used, but a combination you have not assigned, such as `Shift+Alt+←`, does
  not work.

### Changing the modifier key of jump-to-item search

The modifier key of `Shift` + letter (`Ctrl+Shift` + letter for the previous item) can be changed
with `[incremental_search]` in `config.toml`. After changing it, restart NextFiler, or open the
Settings dialog and press "OK", and it takes effect.

```toml
[incremental_search]
forward  = "Alt"        # to the next item (default is "Shift")
backward = "Alt+Shift"  # to the previous item (default is "Ctrl+Shift")
```

- You can write `Ctrl` / `Alt` / `Shift` and their combinations (such as `"Ctrl+Alt"`). Writing
  `"none"` stops using that direction. If you include `Ctrl+Alt`, then on layouts that type symbols
  with the AltGr key (such as the German layout), you cannot type those symbols while operating the
  list.
- You cannot write the same combination for the next item and the previous item (if you do, the
  previous item is disabled).
- **With the modifier key you changed to, all 26 letters become search.** The keys that were assigned
  there become unusable. For example, if you set `"Ctrl"`, then pressing `Ctrl+D` (permanently
  delete), `Ctrl+U` (user command), `Ctrl+K` (copy to a bookmark) and the like only starts a search
  (they can still be used from the menu or the command palette. The 6 that go back to the `Shift`
  side can be used with `Shift` only when `Shift` is no longer reserved for search. See the next
  bullet). The new default bindings such as `Ctrl+C` / `Ctrl+X` / `Ctrl+V` (clipboard), `Ctrl+A`,
  `Ctrl+Z` / `Ctrl+Y`, `Ctrl+L`, `Ctrl+T` / `Ctrl+W` and `Ctrl+F` also become unusable in the same
  way. A bare `Z` / `Y` has no Undo / Redo binding, so in this case you do Undo / Redo from the
  Edit menu or the command palette (`undo` / `redo`). The same applies if you write only
  `backward = "Shift"` without `forward`, because the next item then becomes `Ctrl`.
- **If you write `forward = "Ctrl"`, you can start a search with `Ctrl` + letter as before.** In that
  case `Shift` + letter is no longer reserved for search, and the earlier `Shift+C` / `Shift+M` (copy
  / move to a bookmark), `Shift+D` (permanently delete), `Shift+L` (bookmark list), `Shift+O`
  (reverse path sync) and `Shift+X` (user command) can be used as they were (if you do not write
  `forward`, it becomes the new default `Shift`. The fallback targets such as `Ctrl+K` are used for
  search, so they cannot be used).
- If you include `Alt`, then while you are operating the list or the folder tree you can no longer
  open a menu with `Alt` + letter (you can open it by pressing `Alt` alone or with `F10`).
- A freed modifier key (such as `Shift` + letter when you made it `Alt`) can be assigned in
  `[keybindings]`.

### Matching jump-to-item search in the middle of names

By default, jump-to-item search (`Shift` + letter) jumps to an item whose name **starts** with the
typed letters. If you write the following in `config.toml`, it also jumps to an item that contains the
typed letters in the **middle** of the name (typing `port` jumps to `report.txt`).

```toml
[incremental_search]
match_mode = "substring"  # also match in the middle (default is "prefix" = start only)
```

- You can also switch it with "Match anywhere in the file name (substring match)" under *Search >
  Incremental search* in the Settings dialog.
- It takes effect when you press OK in the Settings dialog, or when you start again.
- If you use migemo (the feature that finds Japanese names from Latin letters), Japanese names are
  likewise matched from the middle.
- While searching, the part of the names of the items visible in the list that matches the typed
  letters is colored (underlined in high contrast).
- Only while searching, `Tab` switches between start / middle (only for that search; the next search
  returns to the value in the settings).

### What you can do during jump-to-item search

While you are searching with `Shift` + letter, the following keys can be used while continuing the
search.

| Key | Action |
|---|---|
| `↓` / `↑` | Moves to the next / previous matching item |
| `Ctrl+Space` | Marks all matching items (the marks you already have stay) |
| `Tab` | Switches between matching only the start of the name and matching in the middle too |
| `Shift+Space` | Limits the search to the marked items only (press again to return) |

- When nothing matches, `Ctrl+Space` only shows "No matching items". When nothing is marked,
  `Shift+Space` only shows "No marked items" and the search is not limited. The search continues
  in both cases.
- The switch lasts only for that search. When the search ends, it goes back.
- The behavior of `Tab`, `Space` and the cursor keys when not searching does not change.

### If you make a mistake

If you write a command name that does not exist, a key that cannot be read, or a key that cannot be
assigned, only that line is ignored and NextFiler starts with the defaults. **The app never fails to
start.**

---

For the location of the configuration file and the other settings, see [Settings](configuration.md).
