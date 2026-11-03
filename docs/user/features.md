# Feature Guide

This page explains what each feature does, how to call it, and what is good to know before you use
it. For the list of keys see [Keyboard Shortcuts](keyboard.md), and for the items you can change see
[Settings](configuration.md).

Every feature on this page can be run by name from the **command palette**: press `:` and type part
of the name (for example `batch-rename`). Features that have a default key say so; the rest are run
from a menu, a right-click menu or the palette, or from a key you assign yourself.

- [Finding things](#finding-things)
  - [Command palette](#command-palette)
  - [Instant filter](#instant-filter)
  - [Search](#search)
  - [Go to place](#go-to-place)
- [Organizing files](#organizing-files)
  - [Batch rename](#batch-rename)
  - [Comparing folders and synchronizing them](#comparing-folders-and-synchronizing-them)
  - [Finding duplicate files](#finding-duplicate-files)
  - [Splitting and joining files](#splitting-and-joining-files)
  - [Verifying files and checksum files](#verifying-files-and-checksum-files)
- [Other tools](#other-tools)

## Finding things

Four features help you reach a file, a folder or a command quickly. Their keys are listed under
[Searching](keyboard.md#searching) and [Moving](keyboard.md#moving) in the keyboard page; this
section says what each one is for.

### Command palette

**What it does.** Finds an operation by name and runs it. You do not have to remember where a
command lives in the menus or which key it has. Each row shows the feature name together with the
command name (such as `batch-rename`), so you can type the command name without an input method.
Commands you registered yourself in the settings appear in the same list.

**How to call it.** Press `:`. Type part of a name or an alias, move with `↑` / `↓`, and press
`Enter` to run the chosen row (the first row if none is chosen).

**Good to know.**

- A command that cannot run in the current situation (for example, nothing is selected) is not
  listed.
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
other folders (press it with the input empty to release the hold). The *View* menu also has
*Filter by Preset...* (palette name `filter-preset`), which adds a ready-made condition to the
input.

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
  Dropbox, Box), from connected servers (SFTP, FTP, WebDAV, S3) and from the Recycle Bin. Cloud
  services use their own search where they have one. On a connected server, NextFiler walks the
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
- A place that appears in more than one group is listed once, in the earlier group.
- It always moves the pane you are operating, even when the folder tree has the focus.
- It is a different feature from the neighbouring keys: `L` asks for a place you specify,
  `Ctrl+L` goes to the address bar for typing a path, and `Ctrl+B` opens the bookmark list, which
  is also where bookmarks are managed.

## Organizing files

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
4. **Case** - unchanged, UPPERCASE, lowercase or Title Case.

**How to call it.** *Edit > Batch Rename...*, or `batch-rename` in the command palette (aliases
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
  an invalid token also blocks it.
- A whole set of settings can be saved under a name as a **preset** and called back from the
  "Preset" list at the top of the dialog. Saved presets stay even if you cancel the rename.
- The whole batch is **one Undo step** (`Ctrl+Z`). If it stopped partway, only the items that were
  actually renamed are recorded, so you can undo exactly that part.
- It does not run in a read-only place. If an item cannot be renamed (it is in use, for example),
  Windows asks whether to skip it, and the rest continues.

### Comparing folders and synchronizing them

**What it does.** Two features use the folder in the other pane as a partner.

- **Mark by folder comparison** marks, in the active pane, the items that meet a condition when
  compared with the other pane. You then copy, move or delete the marked items with the ordinary
  commands, which is a way to do a differential copy.
- **Synchronize folders** takes the active pane's folder as the source and the other pane's folder
  as the destination, shows the differences as a list, and carries them over when you press *Run*.

**How to call it.**

- *Edit > Mark by Folder Comparison...*, or `compare-mark` in the palette (aliases `diff` and
  `compare-folders`). It has no default key, and it works only while the list has the focus.
- *Edit > Synchronize Folders...*, or `sync-folders` in the palette (alias `mirror`). It has no
  default key.

**Good to know.**

- Both need the **dual-pane view**. In single-pane view they only show a message. Both also refuse
  a pane that is not a real folder, such as search results, a tag list, a section heading like
  Pinned, a cloud's top level, the Recycle Bin or a Windows shell location like This PC.
- In the condition dialog of the comparison you choose one of: items missing in the other pane,
  items newer than the other pane, items with a different size, items that also exist in the other
  pane, files with the same name and size, or files with identical contents (this one reads the
  files, so it runs as a job you can cancel). Canceling the dialog leaves the marks as they were,
  and the new marks are added to the existing ones.
- When comparing, the active pane's items are limited to the rows its filter shows, while the other
  pane is compared in full, so an item hidden only by a filter there is not mistaken for a missing
  one.
- A folder is compared by its existence only. A modified time counts as "newer" only when it
  differs by more than a tolerance, so that file systems with coarse clocks do not look different
  forever; see [Tolerance for modified times](configuration.md#tolerance-for-modified-times).
- The synchronization goes through three stages: scan, preview, run. The preview has two modes:
  **Update** sends only what is missing at the destination or newer at the source (the default),
  and **Mirror** makes the destination identical to the source, overwriting newer files and
  deleting what exists only at the destination.
- In the preview you can override single rows ("To right", "To left", "Exclude", "Default"; changed
  rows are marked with `*`), ignore dates, and compare file contents (which rescans). Files that
  differ only in contents are found only with that last option.
- Junctions and symbolic links are not entered and not synchronized; the preview counts them. The
  source and destination cannot be the same folder or one inside the other.
- A synchronization is **not recorded for Undo**, because it mixes copies and deletions. Deletions
  in Mirror mode go through the Recycle Bin, so you can put them back from there.

### Finding duplicate files

**What it does.** Searches below the chosen folders for files whose **contents are identical**,
and lists them in sets. You pick the files to delete from the result.

**How to call it.** *Tools > Find Duplicate Files...*, or `find-duplicates` in the palette (aliases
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

**How to call it.** *Tools > Split File...* (`split`, alias `divide`) and *Tools > Join Files...*
(`join`, aliases `merge` and `concat`). They have no default key and work only while the list has
the focus.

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
- Both work in local folders and in cloud or server places that can be written to, but not inside
  an archive.
- Neither can be undone with `Ctrl+Z`; they are recorded in the operation log only.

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

- *Tools > Verify Files...* - `verify-file` (aliases include `hash`, `checksum`, `sha256` and
  `md5`).
- *Tools > Create Checksum File...* - `create-checksum` (aliases `sfv` and `crc-create`).
- *Tools > Verify with Checksum File...* - `verify-checksum` (aliases `sfv-check` and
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
  folders and most cloud and server places work, but FTP, archives, search results and tag lists
  do not. Verifying works in any of them.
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
| Find empty folders | *Tools > Find Empty Folders*, `find-empty-folders` (aliases `empty`, `cleanup`) | Scans below the current folder and lists the folders that are substantially empty as search results, which you can select and delete as usual. It is meant for local folders; elsewhere it may end with an error |
| Folder size | *Tools > Calculate Folder Size*, `folder-size` (aliases `du`, `calc-size`) | Adds up the size of the selection, including everything inside folders. The total appears in the status bar and each item's size appears in the Size column until the next refresh. No progress dialog opens, and moving to another place stops the calculation. Junctions and links are not entered |
| Size on disk | *Tools > Calculate Usage on Disk*, `folder-size-on-disk` (alias `disk-usage`) | Like folder size, but also shows the space the files really occupy on disk (affected by compression and similar), counting a hard link once. Slower, and for local folders only |
| File type summary | *Tools > File Type Summary...*, `file-type-summary` (aliases `types`, `extensions`, `breakdown`) | Counts the visible items by extension and shows the count, total size and share of each in a read-only dialog. A check box limits it to the marked items. Folders are shown as one row without a size |
| Export file list | *Tools > Export File List...*, `export-list` (aliases `csv`, `tsv`) | Writes the list (or the marked items) to a CSV or TSV file. You choose the columns and whether to include the contents of subfolders. A UTF-8 BOM is added by default so that Excel reads it correctly |
| Convert text | *Tools > Convert Text Encoding / Line Endings...*, `convert-text` (aliases `chgtxt`, `encoding`) | Detects the character encoding and line endings of the selected text files, and rewrites them as UTF-8, UTF-8 with BOM, Shift_JIS or UTF-16LE, with CRLF, LF or unchanged line endings. The original is kept as a `.bak` file by default. A file that cannot be converted without loss is skipped. Local folders only; it cannot be undone, so use the `.bak` to go back |
| Rotate image files | *Tools > Rotate Image File Left* and *Rotate Image File Right*, `rotate-image-left` and `rotate-image-right`; also in the right-click menu of images | Turns the pixels of JPEG, PNG and BMP files by 90 degrees and saves them. JPEG is rotated without quality loss where possible, and you are asked before any file would have to be re-encoded. Local folders only. A lossless rotation can be undone. This is different from the display-only rotation in the preview |
| Sort into similar folders | *Tools > Sort into Similar Folders...*, `sort-similar` (aliases `similarcopy`, `auto-sort`) | Matches the selected items to folders with similar names (in the current folder and in the other pane), shows where each would go, and copies or moves them after you confirm. You can remove rows from the preview. Works from the list only. It runs as one transfer, so it is one Undo step |
| Compare with diff tool | *Tools > Compare with Diff Tool*, `compare-files` (alias `external-diff`) | Hands two files, or two folders, to an external diff tool such as WinMerge. Two marked items in the active pane are used, or else the cursor item of each pane. Files in the cloud or in archives are fetched to a temporary read-only copy first. See [Diff tool](configuration.md#diff-tool) for the tool setting |
| Create multiple files | *File > Create Multiple Files...* (also at the end of the *New* submenu of the list's right-click menu), `bulk-create` (aliases `new-files`, `bulk-new`) | Creates numbered files in the current folder from a prefix, suffix, start number, digit count (1 to 1000 files) and a template or an empty file. The preview shows every name, and you can only proceed when none collides. Local folders only. One Undo step |
| Tab sets | `tab-set-save` and `tab-set-open` in the palette, or *Save Tab Set…* and *Open Tab Set…* in the right-click menu of the tab bar; `tab-set-append` and `tab-set-delete` in the palette only | Saves the tabs of both panes under a name, and later reopens them, either replacing the current tabs or adding to them. Cloud, server, search and shell-location tabs are not saved, and the toast tells you how many were skipped. Up to 64 sets can be saved |
| Create link | *File > Create Link*, `create-link` (aliases `symlink`, `hardlink`, `junction`, `mklink`); also in the right-click menu | Creates a symbolic link, a hard link or a junction to the selected item in a folder you enter (the other pane's folder is suggested), with the same name. Symbolic links need Developer Mode or an administrator, and a hard link must stay on the same volume. Local folders only. One Undo step |
| Create shortcut | *File > Create Shortcut*, `create-shortcut` (aliases `shortcut`, `lnk`); also in the right-click menu | Creates a Windows shortcut (`.lnk`) to each selected item in the current folder, named like `report.txt - Shortcut.lnk`. Local folders only. It can be undone |
| Lift folder contents | Right-click a folder in the list and choose *Lift Folder Contents*, or `lift-contents` (aliases `lift`, `unnest`) | Moves everything directly inside the selected folders up into the current folder and deletes the folders that became empty. It always asks for confirmation. A folder that still has something left in it is kept. List selection only, and it can be undone |
| Unblock | *Tools > Unblock*, `unblock` (aliases `zone`, `motw`); also in the right-click menu of local items | Removes the "downloaded from the Internet" mark (Mark of the Web) from the selected items, folders included, in one go. It asks for confirmation only when a folder is selected. Local files only, and it cannot be undone |
