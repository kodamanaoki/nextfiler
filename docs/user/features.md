# Feature Guide

This page explains what each feature does, how to call it, and what is good to know before you use
it. For the list of keys see [Keyboard Shortcuts](keyboard.md), and for the items you can change see
[Settings](configuration.md).

Every command named on this page can be run by name from the **command palette**: press `:` and
type part of the name (for example `batch-rename`). Commands that have a default key say so; the
rest are run from a menu, a right-click menu or the palette, or from a key you assign yourself. The
features that are set up rather than run (resident mode and mouse gestures) say how to turn them on.
The aliases given with a command name are examples; some commands accept more.

- [Finding things](#finding-things)
  - [Command palette](#command-palette)
  - [Instant filter](#instant-filter)
  - [Search](#search)
  - [Go to place](#go-to-place)
- [Organizing files](#organizing-files)
  - [Basic file operations](#basic-file-operations)
  - [Special copy and move](#special-copy-and-move)
  - [Marking helpers](#marking-helpers)
  - [Batch rename](#batch-rename)
  - [Comparing folders and synchronizing them](#comparing-folders-and-synchronizing-them)
  - [Finding duplicate files](#finding-duplicate-files)
  - [Splitting and joining files](#splitting-and-joining-files)
  - [Verifying files and checksum files](#verifying-files-and-checksum-files)
- [Other tools](#other-tools)
- [Panes, tabs and drives](#panes-tabs-and-drives)
  - [Tabs](#tabs)
  - [Navigation sync](#navigation-sync)
  - [Grouping the list](#grouping-the-list)
  - [Preview](#preview)
  - [Drives](#drives)
- [Tags](#tags)
  - [Tagging files](#tagging-files)
- [History and safety nets](#history-and-safety-nets)
  - [Undo and the Undo history](#undo-and-the-undo-history)
  - [Operation log](#operation-log)
  - [Notification history and the Job List](#notification-history-and-the-job-list)
  - [Clipboard history](#clipboard-history)
  - [Virtual Trash](#virtual-trash)
- [Ways to call NextFiler](#ways-to-call-nextfiler)
  - [Resident mode (tray and global hotkey)](#resident-mode-tray-and-global-hotkey)
  - [Mouse gestures](#mouse-gestures)
  - [Command bar](#command-bar)
  - [User commands](#user-commands)

## Finding things

Four features help you reach a file, a folder or a command quickly. Their keys are listed under
[Searching](keyboard.md#searching) and [Moving](keyboard.md#moving) in the keyboard page; this
section says what each one is for.

### Command palette

**What it does.** Finds an operation by name and runs it. You do not have to remember where a
command lives in the menus or which key it has. Each row shows the feature name together with the
command name (such as `batch-rename`), so you can type the command name without an input method.
[User commands](#user-commands) you registered with an `alias` appear in the same list.

**How to call it.** Press `:`. Type part of a name or an alias, move with `↑` / `↓`, and press
`Enter` to run the chosen row (the first row if none is chosen).

**Good to know.**

- A built-in command that cannot run in the current situation (for example, nothing is selected)
  is not listed. User commands with an `alias` are always listed; when one cannot run here,
  choosing it shows a message that says why.
- When you type a command name or alias in full, that command always comes first.
- The operations that have no default key are collected under
  [Operations with no default key](keyboard.md#operations-with-no-default-key). You can give any of
  them a key, as described in [Changing key bindings](keyboard.md#changing-key-bindings).
- `Esc` leaves the palette without running anything.

### Instant filter

**What it does.** Narrows the list you are looking at to the names that match what you type, one
character at a time. Nothing on disk changes; clearing the filter brings every item back.

**How to call it.** Press `/`. `Enter` keeps the filter and returns to the list, and `Esc` clears
it. `Shift+Enter` holds the filter word so that the same filter keeps applying when you move to
other folders (press it with the input empty to release the hold). The *View > Filter* submenu
also has *Filter by Preset...* (palette name `filter-preset`). Its built-in entries (such as modified today
or 1 MB or larger) add a condition to the input; the saved filters listed below them replace the
input with their own condition.

**Good to know.**

- Besides plain text, you can write a wildcard mask such as `*.jpg` (several masks separated by
  `;`) or a regular expression enclosed in `m/` and `/`. A regular expression that cannot be read
  is treated as the text you typed, so a typing mistake never shows every item.
- You can add conditions separated by spaces: `type:`, `after:`, `before:`, `size:` and `attr:`.
  They are all required at once. The way to write them is the same as in search; see the table in
  [Attaching automatically to what matches a condition](configuration.md#attaching-automatically-to-what-matches-a-condition).
  Conditions that need to read file contents or tags (`content:`, `tag:`) do not work in the
  filter.
- The filter belongs to the pane and tab where you started it. It ends when that pane moves to
  another folder or switches tabs, unless you held it with `Shift+Enter`. A refresh of the same
  folder keeps it.
- With the folder tree focused, `/` narrows the tree instead. Only folders that have already been
  loaded are searched.
- A setting can make "up to the parent folder" release the filter first; see
  ["Up" during a filter](configuration.md#up-during-a-filter). Another setting decides whether a
  held filter also applies to copy and move; see
  [Apply the held filter to copy / move too](configuration.md#apply-the-held-filter-to-copy--move-too).

### Search

**What it does.** Looks for names (and, if you ask, file contents) under the current folder and
shows the hits as a list that opens like a folder. You can select items in the results and copy,
move or delete them as usual.

**How to call it.** Press `S` or `Ctrl+F`, type the condition, and press `Enter`. The palette name
is `search`. The palette also has `search-saved-filter`, which lets you pick a saved condition from
a popup and search with it.

**Good to know.**

- The search starts from the folder shown in the pane where you pressed the key, and the results
  open in that same pane.
- A condition can combine a name with words such as `type:image` and `after:2026-01-01`, for
  example `report type:image after:2026-01-01`. A name containing `*` or `?` is a wildcard that
  must match the whole name, `m/.../` is a regular expression, and anything else is a partial
  match. `content:` searches inside files and is much slower than a name search, because the files
  have to be read.
- Besides local folders, you can search from cloud folders (Google Drive, OneDrive, SharePoint,
  Dropbox, Box, pCloud), from connected places (SFTP, FTP, WebDAV, S3, Seafile, MEGA, and phones
  and cameras connected over USB) and from the Recycle Bin. Cloud
  services use their own search where they have one. In a connected place, NextFiler walks the
  folders one by one, so a big tree takes time. In the Recycle Bin only the items directly in it
  are searched.
- Google Drive cannot restrict a search to one folder's subtree, so NextFiler walks the folders
  itself there and `content:` is not available. Content search on Dropbox works only on plans that
  index file contents.
- If [voidtools Everything](https://www.voidtools.com/) is running, searches in local folders are
  answered from its index; see
  [Using Everything for search](configuration.md#using-everything-for-search).
- In cloud and server places the results arrive page by page, and moving to another place while
  the search is still running cuts it off.

### Go to place

**What it does.** Gathers your bookmarks, Pinned folders, drives, standard folders (Home, Desktop,
Documents, Downloads, Music, Pictures, Videos) and recently visited places into one list. You
narrow it by typing and move the active pane to the one you choose.

**How to call it.** Run `go-to-place` from the command palette (aliases `places` and `jump`). It
has no default key; assign one as described in
[Changing key bindings](keyboard.md#changing-key-bindings) if you use it often. It is not in the
menu bar.

**Good to know.**

- The rows come in this order: Bookmarks, Pinned, Drive, Folder, History. Each row shows its group,
  its name and its path.
- Type to narrow. Standard folders can also be found by their English names, and a bookmark by its
  alias. `↑` / `↓` choose, `Enter` or a click moves there, and `Esc` closes the list.
- A folder that appears in more than one group is listed once, in the earlier group. Drive rows
  are always listed, because choosing a drive goes to the place you last visited on it.
- It always moves the pane you are operating, even when the folder tree has the focus.
- It is a different feature from the neighbouring keys: `L` asks for a place you specify,
  `Ctrl+L` goes to the address bar for typing a path, and `Ctrl+B` opens the bookmark list, which
  is also where bookmarks are managed.

## Organizing files

### Basic file operations

**What it does.** Besides copy, move, delete and rename, three everyday operations have a key of
their own: **duplicate** makes copies in the same folder, **change dates and times** sets the
created, modified and accessed times, and **compress** / **extract** make and unpack archives.

**How to call it.** `B` (`duplicate`), `T` (`timestamp`), `P` (`compress`) and `U` (`extract`),
or the same names in the palette. They are not in the menu bar. In the folder tree, `T` changes the
dates of the folder that has the focus.

**Good to know.**

- Duplicating one item asks for the new name and for the number of copies (1 to 999). Duplicating
  several items makes one copy of each under a free name without asking for names; see
  [Confirm before an operation](configuration.md#confirm-before-an-operation-and-what-happens-when-nothing-is-marked)
  for the confirmation.
- In the date dialog, tick the times to change, then either **Set to** a date and time or **Shift
  by** an amount written as `Y:M:D H:M:S` (for example `-0:0:1 -1:0:0` is one day and one hour
  earlier). Items whose time cannot be shifted are skipped and counted. A place that cannot change
  dates says so before the dialog opens.
- Compress creates ZIP, 7z, TAR or TAR with gzip, bzip2, xz or zstd, with a compression level, an
  optional password (ZIP and 7z) and an option to make one archive per selected item. The archive
  is made next to the items, so items from different folders cannot be compressed together.
- Extract asks where to put the contents, and can skip the top folder when the archive holds only
  one. Both compress and extract work on local folders and network shares, not in the cloud or on
  servers.
- Duplicate and the date change can be undone; compress and extract are recorded but cannot be
  undone (see [Undo and the Undo history](#undo-and-the-undo-history)).

### Special copy and move

**What it does.** Variations of copy, move, delete and paste for cases the ordinary commands do
not cover. The copies and moves send to the other pane's folder like an ordinary copy or move (in
single-pane view they ask for the destination), except Copy As / Move As, which always ask.

| Command | What it does |
| :--- | :--- |
| `copy-keep-folders` / `move-keep-folders` (*Copy / Move Keeping Folders*) | Recreates, at the destination, the subfolders that items in search results were found in. In an ordinary folder the result is the same as a plain copy or move |
| `copy-flatten` / `move-flatten` (*Copy / Move Flattening Folders*) | Puts every file directly into the destination and adds its original folders to the front of its name, such as `2024_01_IMG_001.jpg`. A selected folder is descended into. See [Separator when carrying with folders flattened](configuration.md#separator-when-carrying-with-folders-flattened) for the details and for when it can be undone |
| `copy-as` / `move-as` (*Copy As / Move As*) | Copies or moves one item under a new name. The destination dialog always opens, with a *Name* row filled in with the current name |
| `copy-filtered` / `move-filtered` (*Copy / Move Filtered*) | Asks for one of your saved filters and carries only the files that match it. Inside a selected folder the matching files keep their subfolders |
| `copy-excluding` / `move-excluding` (*Copy / Move excluding patterns*) | Asks for patterns to leave out, separated by `;`, such as `*.tmp;node_modules/` (a pattern ending in `/` matches folders only), and carries everything else. The patterns you typed are offered again next time |
| `delete-filtered` (*Delete with Saved Filter*) | Asks for one of your saved filters, counts the matching files inside the selection, and always asks before deleting only those files, the same way as a normal delete (the Recycle Bin, or the Virtual Trash where there is none). Folders themselves are never deleted |
| `paste-into-folder` (*Edit > Paste into Selected Folder*) | Pastes the clipboard into the one folder selected in the list instead of into the current folder. Also in the list's right-click menu when exactly one folder is selected |
| `new-folder-with-selection` (*Directory > Move Selection to New Folder*) | Opens the new folder dialog with *Move the selected items into it* ticked, so the selection ends up inside the new folder. The same check box is in the ordinary new folder dialog (`K`) |

**Good to know.**

- None of these has a default key or a menu-bar entry except the last two; run them from the
  palette or assign keys. Keys for the keep-folders and flatten commands work only while the list
  has the focus.
- Saved filters are registered under *Filter > Presets* in the Settings dialog. A saved filter is
  refused before anything is sent when it uses `content:`, `empty:`, `tag:`, `in:` or `exclude:`,
  when part of it cannot be read, or when it has no condition left.
- The copies and moves go through the same confirmation, conflict handling and Undo as an ordinary
  copy or move. `delete-filtered` always asks, whatever the delete confirmation setting says, and
  can be undone like an ordinary delete.
- **Smart paste.** When the clipboard holds no files but text or an image, *Paste* (`Ctrl+V`)
  creates a new file from it in the current folder: text becomes a UTF-8 `.txt` and an image a
  `.png` (text wins when both are present). It works only in local folders, and it can be undone.
  The file name is set in
  [Name of the file created by pasting](configuration.md#name-of-the-file-created-by-pasting-smart-paste).

### Marking helpers

**What it does.** The *Edit > Select and Mark* submenu collects ways to mark many items at once
without picking them one by one.

| Command | What it marks |
| :--- | :--- |
| `mark-pattern` (`G`) | The items whose names match a pattern you type |
| `mark-pattern-preset` (*Mark by Preset...*) | The items that match a pattern you registered under *Marks > Presets* in the Settings dialog |
| `mark-invert` (`Shift+Home`) | Everything that is not marked, and unmarks what was |
| `mark-restore` (*Restore Marks*) | The marks you had before the last file operation, when you are still in the same place |
| `mark-to-end` / `mark-to-start` | From the cursor to the end, or from the start to the cursor |
| `mark-range-from-last` | From the item you marked last to the cursor |
| `mark-same-extension` / `mark-same-basename` | The items with the same extension, or the same name without the extension, as the cursor item |
| `mark-copy-to-other` / `mark-copy-from-other` | In the other pane (or in this one), the items with the same names as the marked items of the opposite pane |

**Good to know.**

- The submenu also has *Select All* and *Toggle Last Pattern Mark*; see
  [Selecting and marking](keyboard.md#selecting-and-marking).
- The commands from `mark-to-end` down add to the marks you already have. A pattern can also
  unmark or invert instead of adding.
- `mark-restore` keeps one set of marks per window, and only until that window is closed.
- `mark-copy-to-other` and `mark-copy-from-other` need the dual-pane view and real folders on both
  sides. Rows hidden by a filter are left alone.
- Marking is not a file operation, so it is not in the Undo history.
- [Mark by folder comparison](#comparing-folders-and-synchronizing-them) is in the same submenu.

### Batch rename

**What it does.** Renames the selected items all at once by rules, and shows a live preview of
"Current Name / New Name / Status" before anything is changed. All the rule stages work together,
in this order, and a later stage sees the result of the earlier one:

1. **Name** - a name template. The default `{name}` keeps the original name. You can mix
   characters with tokens such as `{counter}` (a number that counts up), `{modified:%Y%m%d}` (the
   date modified), `{parent}` (the name of the containing folder) or `{name:..3}` (the first three
   characters of the original name).
2. **Replace** - replaces a search string by plain text, by a wildcard, or by a regular
   expression, with or without matching case.
3. **Pad** - zero-pads the numbers in names so that they have the same number of digits.
4. **Convert** - Unchanged, UPPERCASE, lowercase or Title Case.

**How to call it.** *File > Batch Rename...*, or `batch-rename` in the command palette (aliases
`bulk-rename` and `bulk`). It has no key of its own, but `R` (and `F2`) with several items selected
opens the same dialog. From the menu or the palette it opens even for a single item.

**Good to know.**

- A stage you did not touch does nothing, so you only set what you need.
- By default the rules apply to the name without the extension, and the extension is put back
  afterwards. A check box lets the rules reach the extension as well.
- The "Macros..." button next to a field inserts tokens at the cursor. Dates and file properties
  (date taken, width and height, title, artist and so on) are read in the background the first
  time a token needs them; until then the rows show "Loading..." and the run button waits. An item
  that has no value for a token (a text file has no width, for instance) is skipped and shown as
  such.
- Rows that would collide with another new name or an existing file, or have an invalid name, turn
  red, and the run button stays disabled until they are resolved. An invalid regular expression or
  a token whose format cannot be read (such as `{name:..x}` or a bad date format) also blocks it.
  A name in braces that is not a token, such as `{bogus}`, is kept as plain text.
- A whole set of settings can be saved under a name as a **preset** and called back from the
  "Preset" list at the top of the dialog. Saved presets stay even if you cancel the rename.
- In a local folder the whole batch is **one Undo step** (`Ctrl+Z`). If it stopped partway, only
  the items that were actually renamed are recorded, so you can undo exactly that part. In cloud
  and server places a batch rename runs too, but it cannot be undone.
- It does not run in a read-only place. In a local folder, if an item cannot be renamed (it is in
  use, for example), Windows asks whether to skip it, and the rest continues. In other places the
  batch stops at the first item that fails.

### Comparing folders and synchronizing them

**What it does.** Two features use the folder in the other pane as a partner.

- **Mark by folder comparison** marks, in the active pane, the items that meet a condition when
  compared with the other pane. You then copy, move or delete the marked items with the ordinary
  commands, which is a way to do a differential copy.
- **Synchronize folders** takes the active pane's folder as the source and the other pane's folder
  as the destination, shows the differences as a list, and carries them over when you press *Run*.

**How to call it.**

- *Edit > Select and Mark > Mark by Folder Comparison...*, or `compare-mark` in the palette (aliases `diff` and
  `compare-folders`). It has no default key, and a key you assign to it works only while the list
  has the focus.
- *Tools > Synchronize Folders...*, or `sync-folders` in the palette (alias `mirror`). It has no
  default key.

**Good to know.**

- Both need the **dual-pane view**. In single-pane view they only show a message. Both also refuse
  a pane that is not a real folder, such as search results, a tag list, a section heading like
  Pinned, a cloud's top level, the Recycle Bin or a Windows shell location like This PC.
- The condition dialog of the comparison has six check boxes: items missing in the other pane,
  items newer than the other pane, items with a different size, items that also exist in the other
  pane, files with the same name and size, and files with identical contents (this one reads the
  files, so it runs as a job you can cancel). An item is marked when it meets any of the ticked
  conditions. The first two are ticked at first, and your last choice is kept until you close
  the window. Canceling the dialog leaves the marks as they were, and the new marks are added to
  the existing ones.
- When comparing, the active pane's items are limited to the rows its filter shows, while the other
  pane is compared in full, so an item hidden only by a filter there is not mistaken for a missing
  one.
- A folder is compared by its existence only. A modified time counts as "newer" only when it
  differs by more than a tolerance, so that file systems with coarse clocks do not look different
  forever; see [Tolerance for modified times](configuration.md#tolerance-for-modified-times).
- The synchronization goes through three stages: scan, preview, run. The preview has two modes:
  **Update** (the default) sends what is missing at the destination, what is newer at the source,
  and files that differ in size or contents, but never replaces a destination file that is newer
  than the source. **Mirror** makes the destination identical to the source, overwriting newer files and
  deleting what exists only at the destination.
- In the preview you can override single rows ("To right", "To left", "Exclude", "Default"; changed
  rows are marked with `*`), ignore dates, and compare file contents (which rescans). Files that
  differ only in contents are found only with that last option. With dates ignored, Update also
  replaces a newer destination file when its size or contents differ.
- Junctions and symbolic links are not entered and not synchronized; the preview counts them. The
  source and destination cannot be the same folder or one inside the other.
- A synchronization is **not recorded for Undo**, because it mixes copies and deletions.
  Deletions in Mirror mode go to the Recycle Bin on a local fixed drive, and to the Virtual Trash
  on a network share, a removable drive or a connected server, the same as a normal delete. If the
  Virtual Trash is turned off, deletions there are **permanent**. A destination file that Mirror
  replaces is first **copied** into the Virtual Trash, on every drive, and you can restore it from
  the Virtual Trash; the file itself is then overwritten in place. With the Virtual Trash turned
  off it is replaced as before, and the preview's summary says how many files will be overwritten
  without a copy. A file that cannot be set aside (a path of 260 characters or more, or a name
  Windows cannot handle, such as one ending in a period) is not deleted or replaced at all: the
  preview shows it as "Keep (no Recycle Bin)" and counts it in the summary. When such an
  item is a folder that a file of the same name would replace, that file is kept from being copied
  too. If the replaced files would exceed the Virtual Trash limit, the whole synchronization stops
  before anything changes. Update mode, and rows copied to the left, replace files in place
  without making a copy.

### Finding duplicate files

**What it does.** Searches below the chosen folders for files whose **contents are identical**,
and lists them in sets. You pick the files to delete from the result.

**How to call it.** *Tools > Folder Analysis > Find Duplicate Files...*, or `find-duplicates` in the palette (aliases
`duplicates`, `dupes`, `dedupe` and `identical`). It has no default key. An options dialog opens
first; cancel it and nothing is scanned.

**Good to know.**

- There are two ways to search. **Find all duplicates** scans the marked folders (or the folder
  under the cursor), or the current folder if none is selected. **Find copies of the selected
  files** takes the selected files in the active pane as references and looks for copies below the
  folder shown in the other pane; this one needs the dual-pane view, and the references and the
  search place may be on different drives or services.
- The optional filter in the dialog narrows which files are examined, using the same notation as
  search (for example `*.jpg;*.png size:>1MB after:2024-01-01`). Conditions that need to read
  contents or tags are rejected when you press OK.
- Files are compared by size first, then by a hash of the beginning, and finally by a hash of the
  whole file, so a file whose size is unique is never read. Name and date are not used. Empty files
  count as duplicates of each other.
- Links (symbolic links and junctions) are left out. Folders or files that could not be read are
  counted in the result, and a search that found nothing but could not read something does not
  claim that there are no duplicates.
- Canceling the scan shows no result, so you cannot delete from a half-finished list.
- In the result, *Select All But First in Each Set* marks every file except one per set, and it
  never leaves a state in which a whole set is selected. In reference mode the reference file
  cannot be selected, and the button becomes *Select All But Reference Files*.
- *Delete* uses the ordinary delete, so the confirmation, the Recycle Bin and Undo apply.
- Hashes are remembered while the NextFiler window stays open, so a second scan of the same folders
  is faster. A file is trusted again only if its size and modified time are unchanged, so if you
  rewrote a file's contents without changing either, restart NextFiler before scanning.

### Splitting and joining files

**What it does.** **Split** cuts one file into numbered parts of a size you choose, and **join**
puts the numbered parts back together into one file. It is meant for fitting a big file onto a
small medium or an e-mail limit.

**How to call it.** *Tools > Modify Files > Split File...* (`split`, alias `divide`) and *Tools > Modify Files > Join Files...*
(`join`, aliases `merge` and `concat`). They have no default key, and a key you assign to them
works only while the list has the focus.

**Good to know.**

- Split works on **one file** at a time. The parts are named after the original with `.001`,
  `.002` and so on (`report.pdf.001`), made in the current folder. The original stays as it is.
- The part size can be picked from the list (1440 KB, 10 MB, 100 MB, 700 MB, 2 GB, 4095 MB) or
  typed, such as `10M`, `1.5G` or `1048576` (bytes). Units are powers of 1024. A size that would
  make more than 99,999 parts is refused, which catches a mix-up of units.
- If files with the part names already exist, split stops without writing anything, so an old
  sequence is never mixed with a new one. If split fails or is canceled, the parts made so far are
  deleted.
- For join, select any one part. The output name is suggested by removing `.NNN`. Joining always
  starts at `.001`, and if a part is missing it stops before writing anything and tells you which
  one is missing.
- Join refuses an output name that already exists, so move the original away or pick another name.
- Both work in local folders, in cloud or server places that can be written to, and inside a ZIP
  file on disk (which NextFiler can write to). They are refused inside other archive formats (7z,
  RAR, tar and so on) and inside an archive that is itself inside another archive.
- Neither can be undone. Both are recorded in the Undo history as operations that cannot be undone,
  so `Ctrl+Z` right after them stops there; see
  [Undo and the Undo history](#undo-and-the-undo-history).

### Verifying files and checksum files

**What it does.** Three commands cover the checks that come with downloaded or distributed files.

- **Verify Files** calculates MD5, SHA-1 and SHA-256 of the selected files in one pass, and also
  checks the digital signature (Authenticode). You can paste the value the publisher gives, and it
  tells you whether it matches.
- **Create Checksum File** writes the hashes of the selected files into a checksum file
  (`.sha256`, `.sha1`, `.md5` or `.sfv`) in the current folder.
- **Verify with Checksum File** reads a checksum file you select and checks every file listed in
  it.

**How to call it.**

- *Tools > Verification > Verify Files...* - `verify-file` (aliases include `hash`, `checksum`, `sha256` and
  `md5`).
- *Tools > Verification > Create Checksum File...* - `create-checksum` (aliases `sfv` and `crc-create`).
- *Tools > Verification > Verify with Checksum File...* - `verify-checksum` (aliases `sfv-check` and
  `crc-check`).

None of them has a default key.

**Good to know.**

- The targets are files; folders are dropped. If no file is selected, you get a message and
  nothing starts. Calculation runs as a job that shows progress and can be canceled.
- Verify Files works on any place that can be read: a file in the cloud is checked without
  downloading it to disk, and a file inside a ZIP is checked without extracting it. The signature,
  however, is checked only for local files, and the dialog says so when it was skipped.
- In Verify Files, the pasted value is recognized by its length (32 digits MD5, 40 SHA-1, 64
  SHA-256). A value of any other length is reported as "Not a recognizable hash value" rather than
  as a mismatch, and the output of `sha256sum` or `certutil -hashfile` can be pasted as it is.
- The signature result is not just valid or invalid. It distinguishes, for example, not signed,
  changed after signing, untrusted root, and revocation that could not be checked. A file whose
  contents changed while it was being checked is reported as inconclusive.
- Create Checksum File asks for the format and for either one file for all the targets or one file
  per target. Lines use the same form as `sha256sum`, so Linux and macOS can verify them with
  `sha256sum -c`.
- Create Checksum File never overwrites: if a file of the same name already exists, or any target
  cannot be read, nothing is written. If it fails partway, what it created is removed. A selection
  that contains links is refused as a whole.
- Creating needs a place where a new file can be made without replacing an existing one: local
  folders and most cloud and server places work, but FTP, phones and cameras connected over USB,
  archives (a ZIP file included), search results and tag lists do not. Verify with Checksum File needs a real folder too, because it looks for the listed files
  next to the checksum file: from search results or a tag list, open the folder that holds the
  checksum file first. Verify Files works in any of these places.
- Verify with Checksum File resolves the listed paths relative to the current folder, and lines
  that point outside it or through a link are shown as "Cannot resolve location". The list shows
  problems first (Mismatch, Missing, Unreadable, Cannot resolve location) and then the files that
  are OK. A line that cannot be read is counted separately and is never called a mismatch. You can
  select several checksum files, and *Copy Results* puts the list on the clipboard.
- Verifying never changes your files. Creating a checksum file adds a new file and cannot be undone
  with `Ctrl+Z`; delete the file if you do not want it.

## Other tools

Most of these are run from a menu or the palette, and none has a default key. "Selection" means the
marked items, or the item under the cursor when nothing is marked.

| Tool | How to call it | What it does |
| :--- | :--- | :--- |
| Find empty folders | *Tools > Folder Analysis > Find Empty Folders*, `find-empty-folders` (aliases `empty`, `cleanup`) | Scans below the current folder and lists the folders that are substantially empty as search results, which you can select and delete as usual. It is meant for local folders; elsewhere it may end with an error |
| Folder size | *Tools > Folder Analysis > Calculate Folder Size*, `folder-size` (aliases `du`, `calc-size`) | Adds up the size of the selection, including everything inside folders. The total appears in the status bar and each item's size appears in the Size column, where it also counts for sorting. Folder sizes are remembered (in `folder_sizes.toml`), so after a refresh or a restart they come back dimmed with `≈` until the folder changes. No progress dialog opens, and moving to another place stops the calculation. A junction or link you selected yourself is measured, but links found inside are not entered; the total then says *partly unreadable*, as it does when a folder could not be read, and such a partial size is not remembered. When the held filter also applies to operations (see [Apply the held filter to copy / move too](configuration.md#apply-the-held-filter-to-copy--move-too)), only matching files are counted, the total appears in the status bar only, with "(mask …)", and nothing is remembered |
| Size on disk | *Tools > Folder Analysis > Calculate Usage on Disk*, `folder-size-on-disk` (alias `disk-usage`) | Like folder size, but also shows the space the files really occupy on disk (affected by compression and similar), counting a hard link once. Slower, and for local folders only |
| File type summary | *Tools > Folder Analysis > File Type Summary...*, `file-type-summary` (aliases `types`, `extensions`, `breakdown`) | Counts the visible items by extension and shows the count, total size and share of each in a read-only dialog. A check box limits it to the marked items. Folders are shown as one row without a size |
| Export file list | *Tools > Folder Analysis > Export File List...*, `export-list` (aliases `csv`, `tsv`) | Writes the list (or the marked items) to a CSV or TSV file. You choose the columns and whether to include the contents of subfolders. That option is not offered for search results (it would list the matches twice), when no folder is listed, or when a listed folder's place cannot be reached. A UTF-8 BOM is added by default so that Excel reads it correctly |
| Convert text | *Tools > Modify Files > Convert Text Encoding / Line Endings...*, `convert-text` (aliases `chgtxt`, `encoding`) | Detects the character encoding and line endings of the selected text files, and rewrites them as UTF-8, UTF-8 with BOM, Shift_JIS or UTF-16LE, with CRLF, LF or unchanged line endings. The original is kept as a `.bak` file by default. A file that cannot be converted without loss is skipped, and a selection that includes a link is refused. Local folders only; it cannot be undone, so use the `.bak` to go back |
| Rotate image files | *Tools > Modify Files > Rotate Image File Left* and *Rotate Image File Right*, `rotate-image-left` and `rotate-image-right`; also in the right-click menu of images | Turns the pixels of JPEG, PNG and BMP files by 90 degrees and saves them. JPEG is rotated without quality loss where possible, and you are asked before any file would have to be re-encoded. A selection that includes a link is refused. Local folders only. A lossless rotation can be undone. This is different from the display-only rotation in the preview |
| Sort into similar folders | *Tools > Sort into Similar Folders...*, `sort-similar` (aliases `similarcopy`, `auto-sort`) | Matches the selected items to folders with similar names in one place you pick under *Candidates:* (the current folder or the folder in the other pane), shows where each would go, and copies or moves them after you confirm. You can remove rows from the preview. Works from the list only, and not in search results, tag lists, combined lists such as Pinned, or Windows shell locations. It runs as one transfer, so it is one Undo step |
| Compare with diff tool | *Tools > Compare with Diff Tool*, `compare-files` (alias `external-diff`) | Hands two files, or two folders, to an external diff tool such as WinMerge. Two marked items in the active pane are used, or else one item from each pane: its single marked item, or the cursor item when nothing is marked (three or more marks in the active pane, or two or more in the other pane, are refused). A file cannot be compared with a folder, and folders can be compared only when both are local. Files in the cloud or in archives are fetched to a temporary read-only copy first. See [Diff tool](configuration.md#diff-tool) for the tool setting |
| Create multiple files | *File > Create Multiple Files...* (also at the end of the *New* submenu of the list's right-click menu), `bulk-create` (aliases `new-files`, `bulk-new`) | Creates numbered files in the current folder from a prefix, suffix, start number, digit count, count (1 to 1000 files) and extension, using a template or an empty file. The preview shows every name, and you can only proceed when none collides. Local folders only. One Undo step |
| Tab sets | `tab-set-save` and `tab-set-open` in the palette, or *Save Tab Set…* and *Open Tab Set…* in the right-click menu of the tab bar; `tab-set-append` and `tab-set-delete` in the palette only | Saves the tabs of both panes under a name, and later reopens them, either replacing the current tabs or adding to them. Tabs on network shares (`\\server\share`), phones and cameras, cloud services, servers, search results and shell locations are not saved, and the toast tells you how many were skipped. A tab inside an archive is saved as the folder that holds the archive. Up to 64 sets can be saved |
| Create link | *File > Create Link*, `create-link` (aliases `symlink`, `hardlink`, `junction`, `mklink`); also in the right-click menu | Creates a symbolic link, a hard link or a junction to the selected item in a folder you enter (the other pane's folder is suggested), with the same name; a folder that does not exist is created. Symbolic links need Developer Mode or an administrator, and a hard link must stay on the same volume. A symbolic link can store its target as a relative path. Local folders only. One Undo step |
| Create shortcut | *File > Create Shortcut*, `create-shortcut` (aliases `shortcut`, `lnk`); also in the right-click menu | Creates a Windows shortcut (`.lnk`) to each selected item in the current folder, named like `report.txt - Shortcut.lnk`. Local folders only. It can be undone |
| Lift folder contents | Right-click a folder in the list and choose *Lift Folder Contents*, or `lift-contents` (aliases `lift`, `unnest`) | Moves everything directly inside the selected folders up into the current folder and deletes the folders that became empty. It always asks for confirmation. A folder that still has something left in it is kept. List selection only. It also works in cloud and server places, but it can be undone only in local folders |
| Unblock | *Tools > Modify Files > Unblock*, `unblock` (aliases `zone`, `motw`); also in the right-click menu of local items | Removes the "downloaded from the Internet" mark (Mark of the Web) from the selected items, folders included, in one go. It asks for confirmation only when a folder is selected. Local files only, and it cannot be undone |

## Panes, tabs and drives

### Tabs

**What it does.** Each pane holds several tabs. Besides opening, closing and switching them with the
keys in [Tabs](keyboard.md#tabs), the right-click menu of a tab offers these helpers.

| Right-click menu item | Palette name | What it does |
| :--- | :--- | :--- |
| *Duplicate Tab* | `duplicate-tab` | Opens a second tab at the same place, with the same cursor, marks, scroll position and history |
| *Move Tab to Other Pane* / *Copy Tab to Other Pane* | `move-tab-to-other-pane` / `copy-tab-to-other-pane` | Moves or copies the tab into the other pane (dual-pane view only). The last tab of a pane cannot be moved away |
| *Lock Tab* | `toggle-tab-lock` | Protects the tab: it cannot be closed, and going to another place from it opens a new tab instead, so the locked tab keeps its place |
| *Rename Tab…* | `tab-rename` | Gives the tab's place a name of your own. Every tab showing that place, in any window, shows the name; leave it empty to show the folder name again |
| *Close Other Tabs* / *Close Tabs to the Left* / *Close Tabs to the Right* | `close-other-tabs` / `close-left-tabs` / `close-right-tabs` | Closes several tabs at once. Locked tabs stay open |

**Good to know.**

- `tab-list` (`Ctrl+↓`) lists the open tabs and recently closed ones and switches by narrowing.
- `move-tab-left` and `move-tab-right` reorder tabs; they have no menu entry or key.
- Locks are kept with the open tabs, so locked tabs are still locked when NextFiler starts again.
  Tab names and colors are saved in the configuration file (`[[tab_decorations]]`) and stay
  until you remove them.
- [Tab sets](#other-tools) save and reopen the tabs of both panes under a name.

### Navigation sync

**What it does.** Makes the other pane follow when you move in one pane. If both panes show the
same place when you turn it on, the other pane goes to exactly where you go. If they show different
places, it repeats the same steps there: going up two levels and into `src` in one pane does the
same in the other.

**How to call it.** *View > Navigation Sync*, or `toggle-nav-sync` in the palette (aliases
`nav-sync`, `sync-lock`). It has no default key. Run it again to turn it off.

**Good to know.**

- It needs the dual-pane view. While it is on, the status bar shows *Synced*.
- When the other pane cannot follow (there is no matching place, the folder does not exist, or its
  tab is locked), a message says so once, and it stays where it is until following is possible
  again.

### Grouping the list

**What it does.** Divides the list into groups with headings, such as Today / Yesterday / This
week for dates or Small / Medium / Large for sizes, instead of one long list.

**How to call it.** *View > Group By...* (`group-menu`) opens a menu of the twelve choices: No
Grouping, name, type, modified, created, size, and date taken, dimensions, title, artist, album and
page count. Each choice is also a palette command (`group-none`, `group-by-name`,
`group-by-modified` and so on). None has a default key.

**Good to know.**

- `←` and `→` collapse and expand the group under the cursor; see
  [Changing how things are displayed](keyboard.md#changing-how-things-are-displayed).
- Folders form a group of their own when you group by size.
- The choice is remembered for each folder like the other view settings, and `group_role` in
  `[view_defaults]` sets it for folders you have not changed; see
  [View defaults for every folder](configuration.md#view-defaults-for-every-folder).

### Preview

The preview pane (`F3`) and the separate preview window are described in
[Keyboard Shortcuts](keyboard.md#changing-how-things-are-displayed), with the
[operations inside the preview](keyboard.md#operations-inside-the-preview). Two commands are not
covered there: *Reopen with Encoding…* (`preview-encoding`) shows a text file again with an
encoding you choose, and *Load This File* (`preview-load-excluded`) shows a file that the
preview skips by your settings (see
[Preview advancing and the slideshow](configuration.md#preview-advancing-and-the-slideshow)).

### Drives

**What it does.** Five commands in *Tools > Drives* work on drive letters.

| Menu item | Palette name | What it does |
| :--- | :--- | :--- |
| *Safely Remove Drive* | `eject-drive` | Prepares the removable drive of the active pane's current folder for removal. If it is in use, a message says so, naming the app when Windows reports it |
| *Mount as Drive Letter...* | `mount-as-drive` | Gives the current local folder a drive letter of its own, chosen from the free letters (like `subst`). It stays after NextFiler quits |
| *Unmount Drive* | `unmount-drive` | Removes such a drive letter. Tabs that were open on it move to the same place in the real folder |
| *Map Network Drive...* | `map-network-drive` | Opens Windows' own dialog for mapping a network drive. When the current place is a network share, that share is filled in |
| *Disconnect Network Drive* | `disconnect-network-drive` | Disconnects the network drive of the active pane's current location. If files are open on it, you are asked before it is disconnected by force. Tabs that were open on it move to the same place on the share |

**Good to know.**

- *Safely Remove Drive*, *Unmount Drive* and *Disconnect Network Drive* act on **the drive of the
  place shown in the active pane**; they do not ask which drive. Run from a place that is not on a
  drive letter, they only show a message. To work on another drive, right-click it in the drive
  bar or in the *Drives* section of the folder tree: the menu there acts on the drive you
  right-clicked. *Map Network Drive...* works from any place.
- None of them has a default key, and none can be undone.
- Mapping a network drive is separate from the connections NextFiler keeps for network shares.

## Tags

### Tagging files

**What it does.** Attaches colored labels (tags) to files and folders so you can find them again
later, wherever they are kept. A tag follows the item: it stays when you move, rename or copy the
item. You can then open every item that has a given tag as one list, across folders and drives.

**How to call it.**

- Right-click an item and open the *Tags* submenu. The first nine tags get a number, and pressing
  that number key attaches or removes the tag on the spot.
- `tag-items` (alias `quick-tag`) in the command palette opens the same popup without the mouse.
- `new-temporary-tag` (aliases `temp-tag` and `work-set`) groups the selected items into a new
  temporary tag. It is also in the *Tags* submenu as *Group into New Temporary Tag*.
- `clear-tags` (aliases `untag` and `remove-tags`) removes every tag from the selected items. It is
  also in the submenu as *Remove All Tags*.
- A key you assign to any of these three works only while the list has the focus.
- To open the items of a tag, choose the tag in the *Tags* section of the folder tree.

None of these has a default key; assign one as described in
[Changing key bindings](keyboard.md#changing-key-bindings).

**Good to know.**

- Pressing a tag that every selected item already has removes it from all of them; otherwise it is
  attached to all of them. *Manage Tags...* in the submenu creates, renames, recolors and deletes
  tags.
- Tags have a **Tags** column, which is hidden by default. Show it by right-clicking a column
  heading. It lists the names in the order the tags were created and cannot be used for sorting.
- A tag listing shows the place each item is kept in a *Location* column. You can open and copy
  or move items from it. For Google Drive and Box items the location is asked of the service; it
  stays blank when that fails, for Google Drive items that are only in "Shared with me", and for
  items in the Box trash.
- A **temporary tag** is a working set that exists only until you quit NextFiler; it is named like
  `Work set 1` and is not saved. To keep one, clear *Temporary (discarded on exit)* in *Manage
  Tags...*.
- *Auto-Tagging Rules...* attaches a tag to everything that matches a name or condition, such as
  `*.bak` or `type:image`. Automatic tags are only shown, never stored, so they disappear as soon
  as you change the rule, and they do not appear in the tag listing.
- `tag:work` in a search finds items by tag; see [Search](#search).
- The commands do nothing, and say so, when tags are turned off, when the items are in the
  Recycle Bin, or when nothing is selected. Tags can be turned off in the settings without
  losing them.
- Settings, the tag file and the full rules for automatic tags are in
  [File tags](configuration.md#file-tags) and
  [Attaching automatically to what matches a condition](configuration.md#attaching-automatically-to-what-matches-a-condition).

## History and safety nets

### Undo and the Undo history

**What it does.** Takes back file operations. `Undo` reverses the most recent one, `Redo` applies
it again, and the **Undo history** shows the list so that you can take back one operation from the
middle while keeping the newer ones.

**How to call it.**

- `Ctrl+Z` for undo and `Ctrl+Y` for redo. They are also *Edit > Undo* and *Edit > Redo*
  (palette names `undo` and `redo`).
- *Edit > Undo History...*, or `undo-history` (alias `undo-list`) in the palette. It has no default
  key.

**Good to know.**

- Repeating `Ctrl+Z` goes back through the operations in order from the newest. Doing a new
  operation discards what could still be redone.
- You can take back copy, move, delete to the Recycle Bin or the [Virtual Trash](#virtual-trash),
  rename, batch rename, duplicate, new folder and new file, creating several files, shortcuts and
  links, and attribute and date changes. A copy is undone by sending the copies to the Recycle Bin,
  and a move by moving the items back.
- Not every place allows it. Rename, batch rename, duplicate and creating files, folders, shortcuts
  and links can be undone only in local folders. A copy can be undone only when it overwrote
  nothing and its destination has a Recycle Bin to send the copies to; a copy to a connected server
  (SFTP, FTP, WebDAV, S3) or to a phone or camera is recorded as one that cannot be undone.
- Some operations are recorded but cannot be undone: permanent deletion, compress and extract,
  split and join, creating checksum files, converting text encoding, and Restore All from the
  Recycle Bin. When one of them is the newest entry, `Ctrl+Z` says that it cannot be undone and
  does not skip over it to an older operation.
- The history list has the columns Time, Operation, Target, Location and Status. The status says
  *Can undo*, *Cannot undo* or *Overlaps a newer operation*. You can select several rows.
- An older operation can be undone alone only if no newer operation that you did not also select
  touched the same items. Otherwise the list tells you which newer operation to select too, and
  the selected ones are undone newest first. Two operations that both changed items outside local
  folders (in the cloud, on a server or on a phone) always count as touching the same items.
- An operation that cannot be undone blocks every older one: nothing older than it can be undone
  from the list, and selecting it too does not help.
- Undone operations can be redone with `Ctrl+Y`.
- The history is kept only while NextFiler is running. For a record that survives restarts, see
  [Operation log](#operation-log).

### Operation log

**What it does.** Keeps a permanent record of the operations that changed your files: when, what,
to where, and how it ended. It survives restarts, so you can check later what happened to a file.
The record is plain text in `operation_log.jsonl` beside NextFiler.

**How to call it.** *Tools > Operation Log...*, or `operation-log` in the palette (aliases
`file-log` and `operation-history`). It has no default key.

**Good to know.**

- The window lists Time, Operation, Origin (*Normal*, *Undo* or *Redo*), Result and Target, newest
  first. Select a row to see the destination, the full paths and the error text.
- Type in the *Search* box to narrow the rows. Several words are all required. *Export...* saves
  the rows being shown as a text file.
- Only operations that change items are recorded (copy, move, delete, rename, compress, extract,
  synchronize and so on, including Undo and Redo). Restoring, deleting and emptying in the
  Recycle Bin are recorded too. Read-only jobs such as verifying files or
  measuring folder sizes are not.
- Operations done from Windows' own right-click menu, or by other apps, are not recorded.
- For one operation, up to 1,000 items are kept in detail; the rest are only counted.
- Full paths are written in plain text, so be careful when you share the file. It is not part of a
  settings export.
- The number of entries kept (default 1000, `0` to stop recording) is set in
  [Number of operation log entries to keep](configuration.md#number-of-operation-log-entries-to-keep).

### Notification history and the Job List

**What it does.** Two windows help you look back and look ahead. The **notification history** lists
the pop-up messages (toasts) that have already disappeared. The **Job List** shows the jobs that are
running or waiting, lets you cancel one, and lists how recent jobs ended.

**How to call it.**

- *Tools > Notification History...*, or `notifications` in the palette (aliases
  `notification-history` and `toasts`).
- *Tools > Job List...*, or `jobs` in the palette (aliases `job-list`, `queue` and `tasks`).

Neither has a default key.

**Good to know.**

- The notification history has the columns Time, Kind (Info, Success, Warning, Error) and Message,
  newest first. It keeps the latest 50 and is read-only. Messages are kept in the language that was
  in use when they appeared. Errors that were shown in a dialog instead of a toast are not in it.
- The Job List stays open while you keep working, and refreshes by itself. Each main window has
  its own list.
- The upper half shows the running and queued jobs with Operation, Target, Submitted and Status
  (*Queued*, *Running* or *Canceling*). Select one and press *Cancel Job* to stop it. A job that
  is waiting behind a long one stays *Canceling* until the one ahead of it ends.
- The lower half lists the latest 100 completed jobs of this window, with Finished and Outcome
  (*Succeeded*, *Incomplete*, *Failed* or *Canceled*). Select a row to read the error and the list
  of items that were not transferred.
- Both histories are kept only until you close the window or the app. Use the
  [Operation log](#operation-log) for a permanent record.

### Clipboard history

**What it does.** Remembers the files you copied or cut with NextFiler and lets you paste an
earlier one again, not only the latest.

**How to call it.** *Edit > Paste from Clipboard History...*, the same item in the right-click menu
of the blank area of the list, or `clipboard-paste-history` in the palette (aliases
`paste-history` and `clipboard-history`). It has no default key.

**Good to know.**

- Only NextFiler's own copy and cut are recorded. Copies made in other apps are not.
- Choosing a generation puts it back on the clipboard and pastes it into the current folder, so it
  can also be pasted into Explorer afterwards.
- The newest 15 generations are kept by default. The number is set in
  [Number of clipboard history generations](configuration.md#number-of-clipboard-history-generations)
  (`0` turns the history off; the most is 100).
- Each window keeps its own history, and it is lost when that window is closed.
- The item is grayed out when there is nothing in the history, and in a place where files cannot
  be pasted (a read-only place or search results).
- A cut generation is removed from the history once its move has been completed with a paste in
  the same NextFiler window. If you pasted it in another window or in Explorer instead, it stays,
  and choosing it again fails with "not found".

### Virtual Trash

**What it does.** Gives a way back for deletions in places that have no Windows Recycle Bin. A
normal delete there would be permanent, so NextFiler first moves the items into a `virtual-trash`
folder beside the program, and you can restore them afterwards, even after a restart.

**How to call it.** *Directory > Open Virtual Trash...*, or `open-virtual-trash` in the palette
(aliases `vtrash` and `virtual-trash`). It has no default key. (*Directory > Open Recycle Bin* is a
different thing: it opens the Windows Recycle Bin.)

**Good to know.**

- It applies to a normal delete (`D` or `Delete`) in network shares, network drives, removable
  drives, phones and cameras connected over USB, SFTP and FTP connections, S3 and most WebDAV
  servers (not Nextcloud or ownCloud, which have a trash of their own). Fixed local drives use the Windows
  Recycle Bin, and permanent deletion (`Ctrl+D` or `Shift+Delete`) never goes through either.
- The quickest way back is `Ctrl+Z` right after the delete, which copies the items back from the
  Virtual Trash.
- The restore screen lists Deleted, Name, Original location and Status (*Restorable*, *Partly
  deleted*, *Location unknown*, *Record unreadable*). Select rows and press *Restore* to put them
  back (you are asked about name conflicts), *Delete* to remove them for good, *Empty all* to
  clear the list, or *Open folder* to look at the folder itself.
- *Restore* works only when every selected row is *Restorable* or *Partly deleted* (a partly deleted
  folder is merged into the folder left at the original location) and its original place can be
  reached again, for example when the connection is saved. A restore from this screen is recorded
  in the history but cannot be undone.
- Items are kept for 7 days by default, and one deletion larger than 1,024 MB is stopped before
  anything is deleted, with a hint to use `Shift+Delete`. Both limits, and turning the feature off,
  are in
  [Keeping items deleted where there is no Recycle Bin](configuration.md#keeping-items-deleted-where-there-is-no-recycle-bin-virtual-trash).

## Ways to call NextFiler

### Resident mode (tray and global hotkey)

**What it does.** Keeps NextFiler running in the background so that it is ready the moment you
need it. Three independent options are available, all off by default: starting when you sign in to
Windows, closing the window to the system tray instead of quitting, and a global hotkey that
brings NextFiler to the front from any app.

**How to call it.** Turn the options on in the Settings dialog (*Settings > Open Settings...*).
The tray and the hotkey can also be set as `tray` and `hotkey` in the `[resident]` section of the
configuration file; starting at sign-in is an entry in Windows' own startup list and is switched
only in the Settings dialog. Then use the tray icon (click it, or
right-click for *Open* and *New Window*) or your hotkey.

**Good to know.**

- With the tray option on, the window button, `Alt+F4` and minimizing put NextFiler away instead of
  closing it. To quit for real, use *File > Exit* or *Exit* in the tray menu.
- If you also start it at sign-in, it starts quietly in the tray with no window.
- The hotkey must include `Ctrl` or `Alt`, and a combination another app already uses cannot be
  registered. Pressing it while NextFiler is in front puts it away in the tray, when the tray
  option is on.
- Notifications that arrive while the window is put away are held and shown when it comes back.
- Temporary tags last as long as the process, so they survive being put away in the tray.
- All the details are in
  [Running resident](configuration.md#running-resident-startup-system-tray-global-hotkey).

### Mouse gestures

**What it does.** Runs a command when you hold the right mouse button, drag in a direction and
release. The defaults are left for Back, right for Forward and up for Up. You can add combinations
such as up then down.

**How to call it.** Hold the right button on an empty area of the list or the folder tree, move,
and release. While you move, the direction and the command are shown near the pointer. There is no
menu item or palette command; gestures are controlled by the `[mouse_gestures]` section.

**Good to know.**

- If you release without moving, the normal right-click menu opens. If you moved in a direction
  that has no command, nothing happens. To cancel, move in a direction with no command and release.
- On a file or folder row the right button keeps its drag-and-drop meaning by default. A setting
  lets gestures start on a row too, at the cost of right-button dragging from rows.
- Any command name from the palette can be assigned, and an empty value removes a default.
  A command that works only in the list does nothing over the folder tree.
- Gestures do not work on the tab strip or the breadcrumbs. Changes made in the Settings dialog
  apply as soon as you press OK or Apply; a hand edit of `config.toml` applies after a restart.
- The full list of settings is in [Mouse gestures](configuration.md#mouse-gestures).

### Command bar

**What it does.** The row of buttons at the top of the window. Common commands sit directly on it,
and the rest are in the "..." menu at the right end. You choose which commands go where.

**How to call it.** Click a button. The bar is shown or hidden with *View > Layout > Toolbar* (palette name
`toggle-toolbar`). Which commands appear is set in the `[command_bar]` section, or under
*Customize > Command bar* in the Settings dialog.

**Good to know.**

- The default buttons are Back, Forward, Up, Copy, Move, Rename and Delete. New Folder, Toggle
  Grid/Details View, Toggle Hidden Files, Select All and Change Attributes are in the "..." menu.
- A button is dimmed when its command cannot run in the current situation, for example when
  nothing is selected. The same rules apply to the menu and the palette.
- You can place any command from the palette, a command you registered yourself, or a separator
  line. Names that do not exist are ignored.
- Changes made in the Settings dialog take effect as soon as you press OK.
- You can move between the buttons with the arrow keys and press one with `Space` or `Enter`. The
  bar is one of the stops of the `Tab` cycle while it is shown.
- See [Commands on the command bar](configuration.md#commands-on-the-command-bar) for the format.

### User commands

**What it does.** Lets you register your own commands: a program to launch with arguments built from
the current item, folder or marks, or a series of NextFiler's built-in commands that run one after
another.

**How to call it.**

- `Ctrl+U`, or *Tools > User Commands...*, opens a list of your commands. The palette name is
  `user-commands` (aliases `launcher`, `external` and `tools`).
- A command that has an `alias` can be run by name from the command palette, can be given its own
  key, and can be placed on the command bar. Typing the alias in the address bar and pressing
  `Enter` also runs it.
- A command can also be added to the right-click menu of items, blank areas, the folder tree or
  tabs.

**Good to know.**

- Commands are registered in the Settings dialog under *External apps > User commands*, or as
  `[[user_commands]]` entries in the configuration file.
- In the arguments, `$F` is the item at the cursor, `$D` the open folder, `$O` the folder of the
  other pane, and `$MF` all marked items. `$I` asks you for text when the command runs.
- `per_item = true` launches the program once for each marked item, and a launch of 10 or more
  asks for confirmation first.
- A command with `patterns` or `when` appears only for items that match, such as `*.png` or
  `type:image`.
- To chain built-in commands, write `steps` (for example `select-all` and `clipboard-copy`)
  instead of a program. All names are checked first, and if one is wrong nothing runs. Each step
  waits for the previous one to finish, and the chain stops if a step fails, is canceled or opens
  a dialog that you close without doing anything. Running a chain again while one is running
  stops the running one.
- See [Registering external commands](configuration.md#registering-external-commands) and
  [Running built-in commands together](configuration.md#running-built-in-commands-together) for
  every field.
