# Feature Specification

This document specifies NextFiler's functional requirements and execution model.

For the behavior of individual commands see the [command specification](operations/commands.md), for
key bindings see [key bindings](operations/keyboard.md), and for the screen layout see the
[UI specification](ui/components.md).

---

## 1. File system and storage support

| Kind                     | Description                                               |
| ------------------------ | --------------------------------------------------------- |
| **Local**                | The Windows file system (including UNC paths)             |
| **Shell namespace**      | Browsing shell namespaces such as This PC and the Recycle Bin |
| **Archives**             | Browsing archives (ZIP / RAR / 7z / tar variants / gz / bz2 / xz / zst / lz4 / CAB / ISO / LZH). **Only ZIP files that are physical archives are writable** (adding, deleting, renaming and so on, #1477); nested archives and every format other than ZIP are read-only. An archive inside an archive can be opened through any number of levels |
| **Cloud**                | SharePoint / OneDrive (Business and Personal) / Google Drive / Dropbox / Box / pCloud. Each service can be enabled or disabled in the settings, and all are disabled by default. iCloud Drive is out of scope because it has no public API (the synced folder of iCloud for Windows is treated as local). The synced folders of desktop clients (OneDrive / iCloud Drive / Nutstore / SeaDrive and the others that ride on the Cloud Files API, Dropbox, the mirror folder of Google Drive for desktop, Box Drive, the synced folder of pCloud, and the sync and backup of the MEGA Desktop App) are detected automatically and listed in the "Synced folders" section of the tree (#1508 / #2467 / #2468 / #2470 / #2472 / #2473 / #2761) |
| **Network**              | SMB (treated as a UNC path; in the tree you walk "Network" → server (`\\HOST`) → share, and a server's share list is enumerated with WNet, #1489) / SFTP (`sftp://`) / FTP and FTPS (`ftp://` / `ftps://`) / WebDAV (`webdav://` / `davs://`) / S3 and S3-compatible (`s3://` / `s3http://`) / Seafile (`seafile://` / `seafilehttp://`, Web API) / MEGA (`mega://`, talks to the API directly and decrypts the end-to-end encryption on the device) |
| **Portable devices**     | Browse, copy to, create folders on, rename and delete on phones and digital cameras connected by USB (MTP/PTP) as `wpd://<device name>/<storage>/…` (a device has no Recycle Bin, so a deletion sets the item aside in the Virtual Trash; changing timestamps is not supported). They appear in the "Devices" section of the tree, and plugging and unplugging is reflected automatically in the tree and in the `devices://` list (open tabs follow as well). There is no saved connection and no authentication ([WPD](filesystem/wpd.md)) |
| **Pseudo folders**       | The section headings of the tree (`pinned://` / `tag://` / `drives://` / `cloud://` / `sync://` / `wsl://` / `devices://`), the Home view (`home://`, [Home view](ui/home_view.md)), the synthetic roots of the cloud (`onedrive-root://` / `sharepoint-root://`), search results (`search://`), and the tag view that gathers across locations (`tag://{id}`) |

- Whether local, remote or virtual, paths are represented uniformly by [`VirtualPath`](../architecture/virtual_path.md).
- Resolving a path to a file system implementation is the job of the `SchemeProvider` registry, and
  adding a scheme takes "one provider + one registry line" ([architecture](../architecture.md)).
- The server certificates of FTPS and `davs://` are verified by fingerprint TOFU, so servers with a
  self-signed certificate can be connected to as well.

Detailed specifications per storage: [WPD](filesystem/wpd.md) / [SharePoint](filesystem/sharepoint.md) / [OneDrive](filesystem/onedrive.md) / [Google Drive](filesystem/google_drive.md) / [Dropbox](filesystem/dropbox.md) / [Box](filesystem/box.md) / [pCloud](filesystem/pcloud.md) / [SMB](filesystem/smb.md) / [path handling](filesystem/path_handling.md) / [archive format providers](../development/archive_providers.md) / [authentication](auth/overview.md)

Note that **browsing** an archive works for all the formats above, but creating and extracting work
for only some of them. The [Compress](operations/commands.md) command (the "Compress" section of
commands.md) can create, and the [Extract](operations/commands.md) command (the "Extract" section
of commands.md) can read, the same 7 formats: ZIP / 7z / TAR / TAR+gzip / TAR+bzip2 / TAR+xz /
TAR+zstd (when compressing you choose one from a drop-down, and the last choice is remembered).
Both are limited to the local file system.

Features around compression and extraction:

- A password-protected ZIP / 7z can be created in the Compress dialog (#1650), and extracting a
  password-protected archive is supported (ZIP / 7z, #1397). For an archive whose contents alone are
  encrypted but whose listing can be read, the command `archive-password` (enter the archive's
  password) stores the key for browsing (#2177).
- The Compress dialog lets you choose the compression level (#1454) and individual compression
  (one separate archive for each selected item, #1478).
- There is partial extraction, which takes out only the items inside an archive, and extraction that
  does not create a folder level when the contents are a single folder (#1364).
- The character encoding of an archive's entry names can be specified again for each archive (the
  command `archive-encoding`, #1502; LZH file names are handled the same way, #1633).
- An ISO can be read through its UDF namespace too (#1856).

[Split](operations/commands.md) (the "Split a file" section of commands.md) and
[Join](operations/commands.md) (the "Join files" section of commands.md) are separate from archives:
they cut a file into numbered pieces of a given size (`report.pdf.001`, `report.pdf.002`, …) and put
them back into one file. They are plain byte operations with no compression and no format, so
**they also work on cloud and connection-based storage wherever it is writable**.

---

## 2. Execution model of asynchronous file operations

### Basic policy

File operations (copy, move, delete and so on) run on a background thread separate from the UI
thread.

### Execution lanes

Jobs are sorted into 2 lanes according to the `JobLane` that `FileJob::lane()` returns.

| Lane | Execution | Use |
| --- | --- | --- |
| `Exclusive` (default) | Works through a queue in submission order. **The default is serial.** If you choose "Parallel execution" in the settings, operations that touch only different drives / shares / accounts run at the same time (#1475) | File operations in general (copy / move / delete / create / rename / attributes / compress / extract and so on) |
| `Concurrent` | Spawns a thread for each job and runs them **in parallel** | Read-type work (listing, tree expansion, role resolution, sort computation, preview generation, shortcut resolution) and scans that must not block other file operations (applying view settings to a subtree, the scan of folder sync) |

In the `Exclusive` lane the next operation can be registered without waiting for the running one to
finish, and operations run one after another in the order registered (FIFO). A name conflict is
resolved by asking the user to overwrite / skip / abort (`ConflictResolution`), and a running job
can be interrupted with the cancel token. Even with parallel execution turned on, operations that
touch the same drive / share / account stay in registration order.

**The lane never reruns a failed job.** `JobManager` calls `FileJob::execute()` only once and passes
the result as it is to the completion notification. Retries exist only in limited cases inside a
backend (resending a chunk of a chunked upload, `MAX_CHUNK_ATTEMPTS`; the single reconnect that the
connection pool performs only for idempotent **read** operations; the single resend that WebDAV
performs to add a trailing `/`, and so on); an operation such as a copy is never redone as a whole
automatically.

### Execution flow

```text
1. Request  : user action → CommandHandler → submit the job to JobManager
2. Dispatch : JobManager picks the lane with FileJob::lane(); Exclusive goes to the dispatcher's queue
              (a thread is started for each job that can run), Concurrent goes to a dedicated thread
              (both kinds of thread are STA with COM initialized)
3. Execution: FileJob::execute() delegates to the target FileSystem implementation. Local uses
              IFileOperation (Win32 API; only the creating operations create_dir / create_file use
              std::fs, #1705. Only on access denied does it recreate the item through the shell
              (NewItem) and elevate, #2344);
              cloud / SFTP / FTP / WebDAV and the like use the transfer code of each implementation
4. Progress : put the progress in AppMessage::FileOpProgress and PostMessageW it to the main window
              with WM_APP_DISPATCH
5. Update UI: the main window receives the message and updates the UI (reloads the list and so on)
```

### Progress display

- The progress of a file operation is shown in the progress dialog
- The Cancel button interrupts the operation
- Whether a progress dialog appears is decided by `op_type`, not by the lane (read-type work shows none)
- Detailed specification: [progress.md](ui/dialogs/progress.md) / [file operation jobs and JobManager](../architecture/file_operation_jobs.md)
- Finish action (#1460): the "When done" combo of the progress dialog can schedule sleep / hibernate / shutdown, which runs only once after a 60-second countdown that can be canceled, when the jobs of all windows have finished (the schedule is not saved). For details see [progress.md §12](ui/dialogs/progress.md)
- Attention (#2669): when a job completes, and when an operation stops midway waiting for an answer (an overwrite confirmation, an archive password and so on), the taskbar button flashes if the window is not in front, and the window is restored to its previous size if it is minimized. Each is enabled separately with `attention_flash_taskbar` / `attention_restore_minimized` in the `[file_operations]` settings (both are off by default). For details see [Configuration 1.18](operations/configuration.md#118-copy--move-behavior-file_operations)
- Job list and completion history (#2019 / #2020): the command `jobs` (Tools menu) lists the running and waiting jobs and cancels each one individually, and lets you look back at the results and error text of finished jobs for the length of the session. For details see [progress.md](ui/dialogs/progress.md)
- The progress dialog appears once per job, and the second and later ones are cascaded (#2021).
- Items that failed or were skipped in a transfer are listed together on completion, and you can retry from that list (#1904; a retry is submitted with unattended mode removed). For details see the [command specification](operations/commands.md)

---

## 3. Search and filtering

| Feature | Start | Description |
| --- | --- | --- |
| Incremental search | `Shift+[A-Z]` | In the list on display, jumps the cursor to the item that starts with the typed characters. The modifier key can be changed with `[incremental_search]` (#1380). If you set a migemo dictionary, romaji also matches Japanese file names (the dictionary is not bundled). The matched part is highlighted in the list (#1469), and a marker for the match positions appears beside the scroll bar (#2294). While searching, `↑` / `↓` go to the previous / next match, `Ctrl+Space` marks all the matches, and you can also switch between prefix match and partial match and restrict the target to marked items only (#2293) |
| Quick filter | `/` | Narrows the list on display in real time by the typed words (does not enumerate again) |
| Tree filter | `/` (while the tree has focus; the command `tree-filter`) | Narrows the nodes of the tree in real time by the typed words. Only the matching folders and their ancestors are shown, and only nodes that are already loaded are searched (#1447; [tree view specification](ui/treeview.md) (the "Tree filter (#1447)" section)) |
| Held filter | `Shift+Enter` (while typing a filter) | Moves the current matching words into the held state. While held, the same matching words are applied again at every rebuild even when you move to another folder (per tab; not carried over to a new tab, a duplicate, a restore or a restart, #1347). **While held, folders are exempt from matching and are always shown** (the temporary quick filter being typed narrows folders as before, #2229). A held filter works across folder moves, so if folders were not visible you could not walk down into them. It is independent of the setting that applies it to operations |
| Search mode | `S` | Enter search words and open the result as a `search://` location |
| Empty folder search | Menu | Opens only the "effectively empty folders" below as the search result |
| Include subfolders | Menu (View) | With no search words, merges every file and folder below into a single list (`search://{current folder}?q=&flatten=1`, #1424). The quick filter, sorting and the Location column work as they are, and pressing it again returns to the original folder. Folders that drop out of the view (hidden attribute, always-hidden patterns) are not expanded below (#2338) |
| Command palette | `:` | Fuzzy-filters command names and runs one |

- **A held filter also works on operations when the setting `[filter] held_scopes_operations`
  (off by default) is turned on** (#2229; the toggle is `toggle-held-filter-scope`). The targets are
  copy / move with a folder selected (menu, key, internal drag and drop, transfer to a bookmark) and
  folder size calculation. The non-targets are delete, clipboard paste, drag and drop from outside,
  moving the selection to a new folder, lift, duplicate, folder sync, and operations that start from
  the tree. Metadata conditions in the matching words (`width:` and so on, #2572) are evaluated too
  (#2577).
  - A folder is walked below and carries only the files that match the matching words. A file
    selected directly at the top level is always a target regardless of the mask. A folder with no
    matching file at all is not created at the destination.
  - A move deletes the folder it carried out only when that folder itself became empty (it is not
    removed if a non-matching file remains).
  - This transfer is **always confirmed** (regardless of the on/off of the `[confirmations]`
    settings, the same treatment as lift, #1439). The text of the confirmation carries a note about
    the mask.
  - The folder size measured with this mask is **not written to the Size column** and is shown only
    in the status bar (so that a number that comes with the premise of a mask is not mixed with the
    "total of that folder" that stays in the column).
  - Undo of a copy leaves the folders created at the destination (the containers of the matched
    files) as they are.
  - Conditions other than the name (`size:` / `after:` / `type:` and so on) are also evaluated
    against files. With a held word made only of a condition that does not match files, such as
    `type:dir`, the files below are not carried even if you select a folder.
- **Items that match the always-hidden patterns common to all folders** (the setting
  `[filter] hide_patterns`, which also has an entry in the settings dialog) are dropped from the list
  at the time of enumeration. There is also a toggle to lift them temporarily (#1457;
  [Configuration 1.13](operations/configuration.md#113-quick-filter-and-always-hidden-filter)).
- **Filtered delete** (the command `delete-filtered`, #2240): sends to the Recycle Bin only the files,
  within the selection, that match the conditions of a saved filter (`[[saved_filters]]`). The
  confirmation shows the number of target files and a list.
  [Command specification](operations/commands.md) (the "Filtered delete" section of commands.md)
- `/` `:` `S` each work as a mode of the address bar (the address bar that doubles as the input field).
- A search result becomes a single location of the form
  `search://{canonical URL of the base}?q={search words}`, so it rides on ordinary navigation such as
  tabs, history and back / forward as it is.
- **If Everything is running, a search of a local folder is answered from its index** (#651). The
  result is the same as a scan, and places that Everything does not index and conditions it cannot
  express switch to a scan automatically. A mask such as `*.docx` is also answered from the index
  (only a mask that contains `;` or `[` becomes a scan). It can be turned off in Settings > Search >
  Index.
- Besides local folders, **a cloud folder can also be the start of a search** (Google Drive /
  OneDrive / SharePoint / Dropbox / Box). Each service's own search is used as it is, so it is fast,
  and `content:` (content search) is available. The following 3 are exceptions, however.
  - **Only Google Drive walks the items below one at a time on the application side** (Google Drive's
    search has no way to limit the search to below a folder, and a search of the whole My Drive picks
    up shared items too). It takes time depending on the count and depth, and `content:` cannot be
    used either.
  - **Dropbox content search** works only on Professional / Business and higher plans (on Basic only
    file names are searched).
  - **When the search word is a mask containing `*` / `?`, the service's search is not used and the
    application walks the items below** (the same route as Google Drive. When `content:` is combined,
    the service search is done with the content word and the name is narrowed on the application
    side).
- **SFTP / FTP / WebDAV / S3 folders can also be the start of a search** (#1388). The server has no
  search mechanism, so the application walks the folders below one at a time (it takes time depending
  on the count and depth. Results are shown in the order found, and the search is cut off if you move
  to another location). `content:` (content search) is also available, but because it **downloads
  and reads the candidate files one at a time**, it is best used after narrowing by name or type
  (files over 8 MiB are not read. On S3 the requests and the transfer for the part read are billed).
  `in:` cannot be used.
- **The Recycle Bin can also be the start of a search.** From the result list you can restore as in
  the Recycle Bin list, and the search does not descend into deleted folders (because only the items
  directly in the Recycle Bin can be returned to their original location). The contents and the
  modified time of an item cannot be obtained, so `content:` `after:` `empty:folders` cannot be used.
- A search result view automatically shows a **Location column** that displays the folder where each
  item sits as a path relative to the start of the search (it appears for cloud starts too, not only
  local ones, #1303). The location is not derived by making the item's path relative; it is decided
  from the way down that the scan took (`FileItem::relative_dir`), so it also appears for the
  id-based Google Drive / Box, where the parent cannot be followed from the path.
- Detailed filters are specified with the address bar's token grammar
  (`report type:image after:2026-01-01`).

| Token | URL parameter | Description |
| --- | --- | --- |
| `type:` | `&type=` | Kind. An extension group (`executable` / `image` / `audio` / `video` / `document` / `archive` / `folder` / `file`) or a raw extension (`pdf`) |
| `after:` (`modified_since:`) | `&modified_since=` | Only items modified on or after this date (`YYYY-MM-DD`) |
| `before:` | `&modified_before=` | Only items modified **before** this date (`YYYY-MM-DD`) (combined with `after:` it becomes a range) |
| `size:` | `&size=` | File size. `>10MB` / `>=10MB` / `<1KB` / `<=1KB` / `1MB..100MB` (both ends included) / `0` (exactly that value). The units are `B` / `KB` / `MB` / `GB` / `TB` (powers of 1024, decimals allowed, no unit means bytes). Does not match folders |
| `attr:` | `&attr=` | Win32 attributes. `hidden` / `readonly` / `system` (comma-separated is OR, repeating `attr:` is AND). **Effective only in local and the shell namespace (Recycle Bin)**; at a cloud, archive or SFTP/FTP start, which have no attributes, it always gives 0 results. `attr:hidden` has meaning only while "Show hidden files" is ON (when OFF, hidden items have already dropped out at enumeration) |
| `width:` `height:` `pages:` | `&width=` `&height=` `&pages=` | The width and height of an image (in pixels) and the page count of a document (#2572). `1920` / `>1920` / `>=` / `<` / `<=` / `800..1920` (both ends included). Integers only |
| `taken:` | `&taken=` | Date taken (#2572). A period `2024` / `2024-05` / `2024-05-06` (local time), optionally preceded by `>` `>=` `<` `<=`, or `2023..2024-06` (the periods at both ends are included). Years 1900 to 9999 |
| `title:` `artist:` `album:` | `&title=` `&artist=` `&album=` | Partial match on the title, artist and album name (case-insensitive, #2572). The artist matches if it is contained in any of several values. The value is a single token with no spaces (the same restriction as `content:`) |
| `content:` | `&content=` | Only items whose file contents include the given word |
| `empty:folders` | `&empty=folders` | Only effectively empty folders |
| `in:` | `&in=` (repeated for each start) | The start folders to search (#1400). Several can be given separated by `;`, and repeating `in:` adds to them. A relative path (`in:src;docs`) is resolved from the current folder, an absolute path (`in:D:\data`) is used as it is, and `D:` is resolved as the root of that drive. When specified, the current folder itself is no longer a start. If a start is below another start, they are merged into one (no duplicates). **Usable only for local starts** (a cloud or Recycle Bin start, or a specification in a URL, is refused with "Search folders (in:) cannot be specified for this location" and the like). The Location column is relative to the current folder for a start below the current folder, and `D\data\…` for a start outside it (the drive letter loses its `:`, because it also becomes the name of the destination folder of a hierarchy-preserving copy) |
| `exclude:` | `&exclude=` | Exclusion patterns (#1400). The grammar is the same as "Copy / Move excluding patterns" (#1406): separated by `;`, matched with wildcards against one level of name, and a trailing `/` matches folders only (`exclude:node_modules/;*.tmp`). A matching file does not appear in the result, and a matching folder does not appear together with everything below it (the scan does not descend). Repeating adds to it. A value with a separator in the middle such as `a/b` is refused with a toast when the search is confirmed. A folder that contains excluded contents does not appear in the result of `empty:folders`. At a cloud start, to check the exclusion the application walks the items below instead of using the service's search (it cannot be combined with `content:`) |

Common rules of the token grammar: it is `key:value` separated by spaces, and a token with an unknown
key is left as it is in the search term. Even for a known key, if the value cannot be read the
condition is treated as absent (the token itself is still consumed), and writing the same key twice
makes the later one win (`size:` / `before:` and so on). Only `tag:` / `attr:` are exceptions: a
comma-separated list is **OR**, and repeating the token is **AND**. How the name part (a bare word
such as `report`) is read is common to search, the quick filter (`/`) and the automatic tagging rules
of tags: if you write `m/…/` it is a regular expression (#1444; partial match by default, case is
ignored, and `(?-i)` makes it case-sensitive); otherwise, if it contains `*` / `?` it is a
whole-name match of a wildcard mask (`*.docx`; separating with `;` means "any of", and a character
set such as `[0-9]` can be used too); if it is neither, it is a partial match. The input goes through
the space-separated token grammar, so a bare space inside a regular expression is folded (consecutive
spaces become 1), and a following word split off by the space can look like `key:value` and be eaten
as a known token (writing `m/^a size:1/` makes `size:1/` eaten as a `size:` token, and the remaining
`m/^a` becomes a regular expression whose closing was forgotten); write a space as `\s`. How an
unreadable regular expression is handled differs by entry point: confirming a search (`S`) shows the
reason in a toast and does not close the mode, so that you can retype, while the quick filter (`/`)
has no confirmation point and silently falls back to "a partial match of the string exactly as
written". `in:` / `exclude:` only decide the **scope** of the search, not "what to look for", so
typing only these does not start a search (to avoid a scan that matches everything). Also, since they
have meaning only in search, they cannot be used in the quick filter, the automatic tagging rules of
tags, or conditional copy / move / delete. A rule confirms that they will be removed, and a
conditional operation refuses them. **The quick filter (`/`) silently ignores them**: like `content:`
/ `tag:` they have no effect on narrowing the list, and even if you copy / move a folder with the
setting that makes a held filter work on operations too (`held_scopes_operations`), the contents
below that you thought you had excluded are carried as they are. To exclude and carry, use "Copy /
Move excluding patterns". Metadata conditions (`width:` / `height:` / `pages:` / `taken:` / `title:`
/ `artist:` / `album:`, #2572) are read one file at a time from the OS property system, so the usable
entry points are search, the quick filter, conditional copy / move / delete (#2577), pattern mass
marking, the automatic tagging rules of tags, and the `when` of user commands (#2578). Search reads
only the files that passed the cheap conditions such as name and kind (it does not send them to the
index or to the service's search, and narrows afterwards), and at a start that has no absolute path
(cloud, SFTP/FTP and so on) it gives 0 results, as `attr:` does. The quick filter causes a scan of
all the items of the folder on display (the same scan as sorting by a metadata column), hides the
not-yet-scanned items until the scan is done, and shows "Reading metadata…". A file or folder with no
value never matches (a held filter still shows folders as before). In the range of conditional copy /
move / delete and of the setting that makes a held filter work on operations too
(`held_scopes_operations`) (copy / move with a folder selected, and folder size), the job reads and
evaluates the files below one at a time (#2577). It applies the cheap conditions of name, size, date
and kind first and reads only the files that passed. What cannot be read (folders, items at a start
with no absolute path, and abnormal names that the shell cannot point at) is a mismatch, and at a
start with no local entity such as a cloud, SFTP/FTP or an archive the metadata conditions give 0
results (the same as search and the quick filter). A file selected directly in a conditional
operation is also judged, if the condition contains a metadata condition, by reading its value after
dropping it by name and the like, and if it does not match it is not carried and not deleted (with
the held scope, a directly selected file is always a target as before). Even for a held word of
metadata conditions only, "also applied to operations" appears in the status bar. Pattern mass
marking causes the same full scan if the rows on display include an unscanned file, and marks only
once after the scan is done (a row that still cannot be read at that point is a mismatch). While a
tag's automatic tagging rule with a metadata condition exists, opening a folder that falls under its
"Location" causes the same scan, and the badge and the "Tags" column are shown with the scanned
values (nothing is attached while unscanned). `tag:` in a search is evaluated by reading from the
file on the spot, so that it does not disagree with the badge. The `when` of a user command causes no
scan: it is evaluated only with values the list has already scanned (while sorting, grouping or
narrowing by metadata, or in a folder scanned for a tag rule with a metadata condition), and the
entry is not listed for an unscanned item. Because the value is split at spaces, a path containing a
space (`C:\Program Files`) cannot be written in `in:`. Negation (the `-` prefix) and phrase
specification by quotation marks are unsupported at present. The feature of saving conditions under
a name and calling them up (#1451) is realized without adding tokens, by saving to
`[[saved_filters]]` and calling from [Filter by Preset](operations/commands.md) (the "Filter by
preset" section of commands.md) / [Search with a saved filter](operations/commands.md) (the "Search
with a saved filter" section of commands.md). The exclusion patterns of the transfer itself
(separated by `;`, one level of name, a trailing `/` limits to folders) are handled by a different
entry point from the search tokens, `copy-excluding` / `move-excluding` (#1406).

Detailed specification: [Incremental search](operations/incremental_search.md) / [search backends](../development/search_backends.md)

---

## 4. Display and views

- **View modes**: you can switch between the details view and the grid (large icon) view. In the
  grid, thumbnails are generated by background jobs, resolved only for the visible range, and cached.
  Images inside archives (ZIP / 7z / RAR and so on) also become thumbnails (an archive that needs a
  key stays as an icon without asking).
- **Preview pane** (`F3`): shows the contents of the selected file in a side pane. Images are decoded
  with WIC, text is displayed after its encoding is detected, and everything else is handed to the
  OS's `IPreviewHandler` (PDF and so on). Text detection goes in the order BOM → UTF-8 validity, and
  a byte sequence that is neither is read as the **system's ANSI code page** (`GetACP`). Every value
  Windows can take as an ANSI code page is decoded with that character encoding: Shift_JIS in a
  Japanese environment, GBK for Simplified Chinese, EUC-KR/UHC for Korean, Big5 for Traditional
  Chinese, and otherwise Windows-874 / Windows-1250 to 1258. The detected encoding appears in the
  "Encoding" row of the details. If the text is still garbled, you can choose by hand from UTF-8 /
  UTF-16LE / UTF-16BE / Shift_JIS / EUC-JP / ISO-2022-JP / GBK / EUC-KR / Big5 / Windows-1251 /
  Windows-1252 through the right-click on the preview → "Reopen with Encoding" (or the same entry of
  the View menu, or the command `preview-encoding`). The choice is effective only while that file is
  displayed, and when the selection moves it returns to automatic detection (no re-reading occurs).
- **Details tab (Info Pane, #1507)**: switched with the [Details | Preview] tabs at the top of the
  preview pane (the View menu's "Details Pane" and the command `toggle-info-pane`; there is no
  default key). Besides the name, kind, location, size, created time, modified time and attributes of
  the cursor row, for a local file it reads asynchronously and lists the date taken, image size,
  title, artist, album and page count, **only those that have a value**. With 2 or more marks it
  shows the count, the total size and the **tags common to all of them**. Tags are lined up as chips;
  clicking a chip moves to the cross-location view of that tag (`tag://{id}`), "×" removes a manual
  assignment (it does not appear on a tag that only a rule hands out), and "+" opens the quick
  tagging popup for tags. No preview is generated while the Details tab is showing.
- **Floating preview (#1443)**: the side pane can be shown in a separate floating window (the View
  menu's "Show Preview in Separate Window" and the command `toggle-preview-window`; there is no
  default key). The same contents (the Preview / Details tabs, stepping, slideshow, search, image
  operations) are moved to the separate window. The separate window is always on top by default
  (switch with `toggle-preview-window-topmost`), and it is displayed without being activated, so the
  focus stays in the list. The position, the size and whether it is a separate window are saved in
  `[window]`.
- **Isolation of preview handlers** (#1363): an `IPreviewHandler` is created and operated on a
  dedicated thread for each display, and the main UI thread does not wait for it to finish. While
  waiting for creation it shows "Loading…", and if there is no response within 15 seconds it cuts off
  the display and switches to the metadata display "The program that previews this file type stopped
  responding, so the preview was abandoned". A handler that did not respond is not called even for
  files of the same format until one of the stalled calls comes back, and the same display is shown
  (so that calls are not piled up on a stalled counterpart). The deadline also applies to a load
  whose selection has moved on and is no longer displayed, so if a load exceeded 15 seconds while you
  were stepping quickly through the selection, that handler is still not called until it comes back.
  Loads by the same handler are done one at a time (#2482). If you move the selection to a file of
  the same format during a load, it keeps waiting at "Loading…", and when the previous load finishes
  it loads **the file you chose last** (files passed on the way are not loaded). If the previous load
  has exceeded 15 seconds, the display switches to the "not responding" display above without waiting.
  Even if you keep sending selections to a stalled handler, loads do not pile up, so the display after
  it comes back is not kept waiting either. The handler's process is not forcibly terminated (an
  Office-type handler may be in the same process as a document the user has open). Most handlers run
  in prevhost.exe or the process of each application, so a crash does not reach the main program
  either, but the crash of an in-proc handler that has no surrogate takes down the main program with
  it. If an in-proc handler stalls while drawing, it can be detached while on display, but since that
  window is a child of the main program's window, closing the window can sometimes make the main
  program wait.
- **Exclusion from automatic loading** (#1471): a file that matches a pattern written in the setting
  `[preview] excludes` ("Preview" in the settings dialog) does not have its body loaded when selected,
  and only the details and a guidance message are shown. `\\*` excludes everything on the network,
  `L:\*` a whole drive, and `*.pdf` a whole extension (if it contains a separator or `:` it is a
  location, otherwise a name). When you want to read it, load it with the preview's right-click "Load
  This File" (the command `preview-load-excluded`).
- **Stepping through files in the preview and the slideshow** (#1408 / #2015): the commands
  `preview-next` / `preview-prev` (no default key) step what the preview shows to the previous / next
  file in the same folder. With the setting `[preview] advance_across_folders` (off by default) you can
  keep browsing into the neighboring folder when you reach the end of a folder. The slideshow performs
  the same stepping automatically at a fixed interval (the setting `slideshow_interval_secs`, 5
  seconds by default; the command `preview-slideshow`). For details see the
  [command specification](operations/commands.md) (the "Stepping through files in the preview" section
  of commands.md) / [slideshow](operations/commands.md) (the "Slideshow in the preview" section of
  commands.md).
- **Operating the preview** (#1362): the preview pane is a stop (at the end of the order) in the `Tab`
  cycle, and clicking also gives it focus.
  - *Text*: supports range selection with the mouse and copying with `Ctrl+C`, vertical scrolling,
    `PageUp` / `PageDown` / `Home` / `End` / `Ctrl+A` (the body is a read-only EDIT and cannot be
    edited). By default the body is read up to the **first 256KiB**, and when there is more, "…
    (truncated — right-click and choose “Load the Whole Text” to see the rest)" is shown at the end.
    When you need the rest, the right-click "Load the Whole Text" (the same as the View menu entry and
    the command `preview-load-full`) rereads **up to 8MiB**. The default is not raised because the
    cost of putting the body into an EDIT is about 93 ms/MiB on the UI thread and is **paid every time
    the selection moves** (#2002). A file over 8MiB is cut at the same position even when reread, so
    the note changes to "open it in the viewer (`V`) for the whole text". A manual choice of encoding is
    kept across rereads.
    `/` opens a search bar at the bottom edge of the pane and jumps to the next candidate at every
    keystroke. `Enter` goes to the next, `Shift+Enter` to the previous, and `Esc` or `Tab` closes it and
    returns to the body. The current position and count such as `3 / 17` appear at the right end of the
    band, and when there is no match "No matches" is shown in the warning color. Matching ignores case
    and does not take overlaps. **Only the current candidate is highlighted**; all candidates are not
    highlighted at the same time. Rectangular (block) selection is available with `Alt`+drag (`Alt+Shift`
    to extend) or `Alt+Shift+↑/↓/←/→/Home/End`, and copying is done with `Ctrl+C` and the right-click
    (#2003 / #2050).
  - *Images*: `Ctrl+wheel` zooms from 25% to 800% around the cursor position, and a double-click
    toggles between fit and actual size. Once zoomed in so that it no longer fits the frame, you can
    pan by dragging, and the wheel alone pans vertically. When the file shown changes, it returns to
    the fit display. The right-click (the menu switches to one for images) offers **90-degree rotation
    left and right, flip horizontally, flip vertically, actual size, fit to window, and copying the
    image**. The same operations can be called from the command palette (`:`) and `[keybindings]`
    (the command names are `preview-rotate-left` / `preview-rotate-right` /
    `preview-flip-horizontal` / `preview-flip-vertical` / `preview-actual-size` / `preview-fit` /
    `preview-copy-image`). **They are not placed in the menu bar's "View"**. What rotation and
    flipping change is **the display only**; the contents of the file are not rewritten, and when the
    selection moves it returns to the original orientation. **Changing the orientation returns to the
    fit display** (because width and height swap, the previous zoom and pan position lose what they
    pointed at). While an image is shown, if the preview has focus, `[` / `]` rotate 90 degrees left
    and right. The copy is put on the clipboard as **`CF_DIB`, in the orientation as seen**.
    **Transparency is composited onto white and made opaque**: what the preview holds is
    premultiplied alpha, and if it were put on as it is in 32bpp, most receivers read only the 3 bytes
    of BGR, so the translucent parts would sink into black. If only `CF_DIBV5`, which can carry alpha,
    were used, nothing could be pasted in a receiver that does not read V5.
  - The wheel reaches **the pane under the cursor** (even if you turn it over the preview while the
    list has focus, the list does not scroll).
- It supports **toggling the display of hidden files** and **choosing visible columns**. The columns
  you can choose are 14: Name / Size / Type / Modified / Created / Status / Zone / Tags / 6 metadata
  columns (date taken, image size, title, artist, album, page count; derived from file contents and
  supported in display and sorting, #1385). In addition, a "Location" column that appears
  automatically only in search results and the tag view is added (the ones shown by default are Name,
  Size, Type and Modified; for details see [ListView](ui/listview.md)).
- **Coloring by extension**: the **text color of the name** changes for each of the 6 groups
  executable / archive / image / video / audio / document (the Size and Type columns stay in the
  default color; only the date columns are colored separately by the elapsed-time coloring below),
  and items with the hidden attribute are shown in a muted color (following Explorer). Colors are held
  separately for light and dark, and can be overridden per group in `[file_colors]` of `config.toml`.
  During high contrast, neither the coloring nor the muting is done, to keep the system's colors.
- **Warning color for disguised file names**: names that make an extension look false are detected and
  shown in a warning color that takes **priority over** the extension group's color. These are names
  containing a Unicode bidirectional control character that reverses the order of characters, names
  with 4 or more spaces packed just before the extension (`document.txt          .exe`), and double
  extensions where an executable extension follows a harmless one (`invoice.pdf.exe` /
  `invoice.pdf.lnk` / `invoice.pdf.js`; spaces between the extensions are ignored in the decision). It is a
  display meant to prevent wrong execution in the Downloads folder, so it remains even if the coloring
  by extension is turned off (it can be turned off separately with `warn_suspicious_names` in
  `[file_colors]`).
- **Coloring by elapsed time since modification** (off by default): divides the time since the last
  modification into 4 bands, within 24 hours / within 7 days / within 30 days / older, and changes
  the **text color of the Modified column** to warmer for newer and cooler for older. It is a
  different column from the name color (extension, disguised name), so both can appear on the same
  row. Enable it with `age_colors` in `[file_colors]` of `config.toml`; colors can be overridden per
  band. The band boundaries are fixed. It does not appear in the grid view, which has no columns. It is
  not done during high contrast.
- **Coloring by elapsed time since creation** (off by default): applies the same 4 bands and the same
  color table to the **Created column** too (`created_age_colors` in `[file_colors]`). It can be
  switched separately from the Modified column. The Created column itself is hidden by default, so
  enabling it changes nothing visible until you show the column.
- **Coloring by attribute** (off by default): shows the **name** of an item that has an attribute such
  as read-only or system in a dedicated color. It takes **priority** over the extension group's color
  (the priority order is disguised-name warning > attribute > extension), and unlike the extension
  coloring it **also applies to folders** (only "read-only", however, is not applied to folders,
  because Windows uses this bit on a folder as a mark of "the display is customized", and it is set on
  the Desktop and Documents too). When enabled with `attribute_colors` in `[file_colors]`, by default
  "read-only" and "system" get the same color. Writing `[[file_colors.attribute_rules]]` lets you
  specify the target attribute (read-only / hidden / system / archive / compressed / encrypted) and a
  color as rules in order from the top (the color of the first matching rule is used). Where there are
  no attributes (cloud, archive, SFTP / FTP) no color is applied. It is not done during high contrast.
- **Making bidirectional control characters visible**: for the **bidirectional control characters**
  among the above, not only is color applied, but the display itself is made harmless. A control
  character contained in a name is drawn opened up into a visible spelling such as `<U+202E>`, so
  `photo<RLO>gnp.exe` is lined up in the list as `photo<U+202E>gnp.exe` and **the real extension
  can be seen at the end** (without opening it up it would read as `photoexe.png`, and the deception
  would remain on screen with the warning color alone). It takes effect in the list (details / grid),
  the tree, group headings, tabs, the breadcrumbs, the cards of the Home view, info chips, the
  preview's heading, and the overwrite confirmation / delete confirmation / transfer confirmation,
  that is, on **the surfaces where you decide to open, delete or overwrite**, and **it does not apply
  to places where you edit**: the real name goes into the F2 rename field and the address bar as it
  is, so confirming does not change the file name. The body of the preview (the contents of the file)
  is also out of scope.
- **Automatic column width adjustment**: in the details view, double-clicking a column boundary fits
  that column to its contents. From the right-click on the header you can fit just the one column you
  pressed or all the displayed columns at once. The fitted widths are saved per folder just as when
  you change them by dragging.
- **Automatic hiding of columns and constant auto-fit**: when the pane is not wide enough, columns are
  hidden automatically starting from the lowest priority (enabled by default, #1422). With the setting
  `[columns] auto_fit` you can also keep all the displayed columns fitted to their contents at all
  times (off by default, #1829). For details see [Configuration 1.26](operations/configuration.md#126-columns-of-the-details-view-columns).
- **Sorting**: multi-level sorting that adds a second and third criterion with `Ctrl`+click on a column
  heading and the commands (`sort-then-by-*`, #1462); commands that change the sort criterion and the
  direction from keys and the command palette (`sort-by-*` / `sort-ascending` / `sort-descending` /
  `sort-next-role` and others, #1480); and natural-order sorting that compares serial numbers in file
  names as numbers (the setting `[sort]`, on by default, #1357).
- **Group display**: in the details view (#880) and the grid view (#1291), divides the list into groups
  with heading bands and folding by Name / Type / Modified / Size. Metadata columns (date taken,
  artist, album and so on) can also be the criterion (#2570). The commands are `group-*`
  (`group-none` and others) and `group-menu`. For details see [ListView group display](ui/listview.md) (the "Group display (#880)" section).
- **Visual aids**: alternating row colors in the details view (opt-in, the setting
  `theme.alternating_rows`, #1430), dimming of the inactive pane (opt-in, the setting `[panes]`, #1429), stepwise icon size changes (View menu and `Ctrl`+wheel; saved per folder, #883), and
  rectangular (rubber-band) selection by mouse drag (list / grid, #838).
- **Manually turning off drawing effects**: Mica / Acrylic (backdrop) and animations can be turned off
  by hand with the settings `theme.backdrop` / `theme.animations` (#1421;
  [Configuration 1.15](operations/configuration.md#115-manual-control-of-rendering-effects-themebackdrop--themeanimations)).
- **Toggling the toolbar / status bar**: they can be shown and hidden with "Toolbar" and "Status Bar"
  in the View menu (the commands `toggle-toolbar` / `toggle-status-bar`), and the state is saved
  (#1505).
- **Folder bar**: lines up the bookmarks permanently on the third row of the header band, one button
  per bookmark; click to move, middle-click for a new tab, right-click to open in a new tab / the
  other pane, and dropping files copies / moves them to that folder. The tail that does not fit goes
  to the "»" list. It is hidden by default and can be shown or hidden with "Folder Bar" in the View
  menu (the command `toggle-folder-bar`) or "View › Layout" in the settings dialog, and the state is
  saved (#1431; [specification](ui/folder_bar.md)).
- **Persisting the expansion state of the tree**: expanded folder nodes are opened again after a
  restart (local paths only, #1456).
- **Persisting view settings**: the view mode, sort, hidden files, visible columns and column widths
  are saved per folder and resolved by the hierarchical fallback "per-folder → global default →
  hard-coded default". The settings of the current folder can also be applied recursively to
  everything below it.
- **Remembering the cursor position**: remembers the last row the cursor was on for each folder, and
  returns to that row when you **enter the folder from another place** by back / forward, direct
  navigation, restoring tabs at startup and so on (#1405). If the item has gone, it falls to the row at
  the same position (the previous row if it was at the end). The row of the original folder when you
  come back with "Up", and the landing of stepping to a neighboring folder (crossing over), take
  priority over the memory. Search results, tag lists and Home are out of scope. For the next
  startup, only as many as the locations of the tabs open at exit are carried over.
- **File tags**: you can attach colored tags to files / folders. A colored dot appears at the upper
  right of the icon, and the tag name appears in the "Tags" column and the info chip. Choosing a tag in
  the tree's "Tags" section lines up the items carrying that tag, across folders, drives and clouds,
  in a single list, and the "Location" column shows where each one lives. You can also define **rules
  that attach tags automatically** by name pattern or condition (`*.bak` / `type:image` / `after:` /
  below a specific folder).
- **Window configuration**: you can switch between 1 pane / 2 split panes, tabs and the folder tree.
  The tree has the sections "Pinned", "Tags", "Drives", "Cloud Drives", "Synced folders", "WSL" and
  "Devices" (Synced folders and WSL do not appear if there is nothing to show. "Devices" is the entry
  to phones and cameras connected by USB (WPD), and the heading appears even with 0 devices. Cloud
  Drives also disappears together with its heading if all services are disabled. All services are
  disabled by default, and Tags also disappears with the setting `[tags] enabled = false`). `Ctrl+↓`
  opens a list of the open tabs (and recently closed tabs), which you can narrow and switch.
- **Tab sets**: save the tab configuration of both panes (including locks) under a name, and open it
  later by replace / append (`tab-set-save` / `tab-set-open` / `tab-set-append` / `tab-set-delete`, #1396). It is saved in `tab_sets.toml` next to the exe.
- **Tab operations**: locking a tab (prevents accidental changes and closing, `toggle-tab-lock`, #1395), tab colors and custom names (persisted per path, #1437), reopening a closed tab
  (`reopen-closed-tab`; records up to 20 entries of location, back / forward history and display
  state, #1343), moving / duplicating a tab to the opposite pane (command, right-click menu, drag;
  `move-tab-to-other-pane` and others, #1417), dragging a tab to the right edge of the list to make 2
  panes (#1497), and the setting for the insertion position of a new tab (at the end / next to the
  active tab; `new_tab_position`, #1994). For details see [Tabs](ui/tab_control.md).

Detailed specifications: [ListView](ui/listview.md) / [TreeView](ui/treeview.md) / [file tags](ui/tags.md) / [layout](ui/layout.md) / [Configuration](operations/configuration.md)

---

## 5. Navigation and history

- Manages the history of folders you moved through (back / forward). You can move with `Alt+←` /
  `Alt+→` and the mouse side buttons. `Alt+↓` opens the list of the history, and you can move directly
  to any point in it.
- **Mouse gestures** (`[mouse_gestures]`): hold the right button on the blank area of the list or tree
  and move, and the sequence of directions at release (by default left = back, right = forward, up = up
  to the parent folder) runs a command.
- Folder history is persisted
- It can be consulted from the history drop-down of the address bar
- **Bookmarks** (`Q`) and **Pinned** (`^`) let you call up frequently used places from the tree or a
  dialog. A bookmark can also be put in the cascading destination menu where you choose the
  destination of a copy / move from a hierarchy ("Expand in hierarchical menu" per bookmark, #1359).
- **Path sync of 2 panes** (`O` / `Ctrl+O`) matches the displayed path with that of the other pane.
- When **navigation sync** (`toggle-nav-sync` in the View menu / command palette) is turned on, every
  time you move in either pane from then on, the other keeps following to the corresponding place. If
  it was turned on at different places, it follows relatively, keeping that correspondence (for
  example, a working folder and its backup).
- **Swapping panes** (`swap-panes` in the command palette) swaps the left and right contents as they are.
- **Focusing the opposite pane** (`F6`) moves the operation to the other pane without going through
  the band or the tree. Absolute left / right specification (`focus-left-pane` / `focus-right-pane`)
  is from the command palette.
- **Cycling to the previous / next drive** (`Ctrl+←` / `Ctrl+→`) moves to the neighboring drive
  without opening the drive bar.
- **Last visited directory per drive** (#1350): when you enter a drive by selecting in the drive bar,
  cycling drives, the drive cards of Home and so on, you move to the folder last open on that drive (if
  it is gone, it falls back to the root; the setting `[navigation] remember_drive_dirs`, on by
  default). For details see [Configuration 1.17](operations/configuration.md#117-default-navigation-behavior-navigation).
- **Completion of subfolders**: while editing a path in the address bar, subfolder candidates are shown
  in a drop-down and confirmed with `Tab` (#1377). The same completion is in the dialogs for the
  go-to destination (`L`) and for destinations (copy / move, extract, create link) (#2317; the target is
  [address_bar.md §11.7](ui/address_bar.md)).
- **Folder aliases**: in path editing in the address bar, the go-to (`L`) dialog, and the destination
  dialogs of copy / move / extract / link (#2706), `/name` (the alias of a bookmark, or a built-in
  folder name), `/$volume label` and `~` (home) are expanded before opening (#1461;
  [address_bar.md §12](ui/address_bar.md) (the "Folder aliases (#1461)" section)).
- **Move to the start / end** (`Ctrl+Home` / `Ctrl+End`): moves the cursor to the start / end of the
  list or tree. Together with `Ctrl+Shift` it becomes range selection (#1390).
- **Per-modifier assignment of double-click** (`[navigation.double_click]`): you can assign a command
  to a double-click on a row for each combination of `Ctrl` / `Shift` / `Alt` (#1737).
- **Location opened at startup** (`[window] startup_location`): choose from restoring the previous
  session (default), a fixed folder, and the Home view (#1472).
- **Recovery from off-screen** (#1419): at startup the window position is verified, and if it is on no
  monitor it is returned to the center of the primary monitor. The same applies when the monitor
  configuration changes (`WM_DISPLAYCHANGE`), and the command `center-window` is a manual way to recover.
- **Cursor manners of a dual-pane file manager** (`[navigation]`, all off by default, #1482): wrap
  `↑` / `↓` to the opposite end at the edge of the list; `←` in the left pane / `→` in the right pane
  goes to the parent folder; `Backspace` at a place with no parent goes to the drive list.
- The **Home view** ("Home" at the top of the tree) lines up drives (with capacity bars), Pinned and
  recent files as cards. A single click moves to that place.

Detailed specifications: [bookmarks](operations/registered_folders.md) / [Home view](ui/home_view.md)

---

## 6. File transfer and clipboard

- **Drag & drop**: supports both internal D&D between panes and into the tree, and external D&D with
  Explorer and the like. Local files use the shell's `IDataObject` (`CF_HDROP`), and items of a cloud /
  archive that have no physical path are handed over through a custom `IDataObject` with delayed
  rendering. If you linger over a folder while dragging, you enter it without dropping (spring-loaded
  folders; the tree expands it, the list navigates into that folder). Likewise, lingering over a tab
  switches to that tab, and you can drop into the folder of the tab you switched to while still
  dragging. Only inside the tree's "Pinned" section, a drag that grabs a pin becomes a
  **reorder** (a pin is a registration record, so no actual folder moves; the upper / lower half of a
  row is the insertion position).
- **Clipboard**: supports copy / cut / paste. A cut item is shown dimmed, and a move is indicated to
  the pasting side (Explorer and the like) with `CFSTR_PREFERREDDROPEFFECT`. Sending out and accepting
  virtual files are also supported (cut is not). When the clipboard has no file format and only text
  or an image, paste creates a new file from it (smart paste, #1367; text becomes a UTF-8 `.txt`, an
  image becomes a `.png`; the name follows `[file_operations] paste_name_format`, the destination is
  limited to local folders, and Undo sends it to the Recycle Bin). You can also choose and paste an
  earlier generation from the clipboard history (#1433).
- **Folder sync**: compares the left and right folders of 2 panes recursively and transfers the
  differences in either mirror or update mode. The scan result does not depend on the mode, so
  switching the mode on the preview screen does not cause a rescan.
- **Handling of links (junctions / symbolic links)**: delete, permanent delete and timestamp change
  target **only the link itself** and do not touch the entity it points to (the same when you delete a
  folder that contains a link). A copy duplicates the entity the link points to, and a move within the
  same volume carries the link as a link. When carrying to a destination that does not ride on the OS
  shell transfer, such as a cloud or SFTP, it does not descend into links below (the chosen start itself
  is descended into just once). A move with a skipped link leaves the source in place without deleting
  it.
- **Handling of permissions (ACL)**: transfers between local NTFS volumes follow the Windows defaults.
  **A copy and a duplicate create a new item that has only what it inherits from the destination
  folder** (the source's explicit permissions are not carried over, and if inheritance had been cut,
  that setting is dropped too). **A move within the same volume carries the explicit permissions and the
  "inheritance is cut" state as they are** (only the inherited part changes to that of the
  destination). As a result, a private folder **copied into a shared folder becomes readable under
  the shared side's permissions, and moving it does not bring the shared side's permissions along**.
  Accidents run in both directions like this, so **the settings can cancel both**: choosing "Keep the
  source's permissions" for copy / duplicate, or "Inherit from the destination folder again" for move,
  rewrites the access permissions of the carried items after the transfer (only between local folders
  on the same drive; by default both stay the same as Windows). What a move rewrote is also restored by
  Undo. The owner is never reassigned.
- **Places that need administrator permission**: copy / move / rename / duplicate / delete / new folder
  / new file into a place such as `C:\Program Files` can be elevated through UAC after Windows'
  "administrator permission is needed [Continue]" prompt, as in Explorer (for a new creation, "Destination
  Folder Access Denied [Continue]"), once per operation (only duplicate prompts per item, so twice per
  item). Creating from a template, changing attributes, creating a link and the like cannot be elevated,
  and when access is denied it tells you that elevation is not possible. There is no administrator mode.
  Details: [UAC elevation](operations/elevation.md)
- **Batch rename**: applies a name template, replacement by fixed string / wildcard / regular
  expression, digit padding and case conversion **all at once** (#1386), and executes after you check
  the old and new names and name collisions in the preview. In a name template you can combine a part
  of the original name `{name:2..5}`, the extension `{ext}` and a serial number `{counter:10+5:3}`
  (hexadecimal also possible). In the name template and the replacement string, metadata such as the
  date taken, title and artist can be inserted with tokens like `{taken}` and `{title}` (#2573). The
  file's dates `{created}` / `{modified}` and the names of the location's parent and grandparent folders
  `{parent}` / `{grandparent}` can be inserted in the same format (#1370).
- **File verification**: computes the MD5 / SHA-1 / SHA-256 of the selected files and lists them, and
  you paste the hash published by the distributor to judge whether it matches. Every file system that
  can open a read stream is a target, so you can verify a file on a cloud without downloading it, or
  take the hash of a file inside a ZIP without extracting it. The 3 kinds are computed simultaneously
  by reading the stream just once. The algorithm used for matching is decided by the number of digits
  of the pasted value, so you do not need to choose it, and the output formats of `sha256sum` and
  `certutil` can be pasted as they are. For a local file, the digital signature (Authenticode) is also
  verified on the same screen, and besides the signer, certificate chain and timestamp it shows **the
  conclusion on whether it can be trusted** (revoked, tampered, untrusted root and so on).
- **Checksum files**: creates `.sha256` / `.sha1` / `.md5` / `.sfv` from the selected files (combined
  into one / one per file), and checks all the files written in a received checksum file at once,
  listing them as match / mismatch / not found (#1391). The format is compatible with `sha256sum`, and
  the algorithm used for matching is decided by the number of digits of each line. Lines that cannot be
  read as the format are counted separately from mismatches.
- **Compare with a diff tool**: hands 2 files (or folders) to a registered external diff tool in the
  order left, right (#1382). The targets are the 2 marks of the active pane, or if none, the cursor
  items of both panes. If none is set, WinMerge is detected automatically. It has no default key and is
  launched from the menu and the command palette.
- **Folder size calculation**: counts the total size of the selected items down through everything
  below. The result appears in the total in the status bar and in the Size column of each row
  (normally ` <dir>`). If the list is sorted by the Size column, a folder that was calculated moves on
  the spot to the position of its real size (an unmeasured folder is still treated as 0 bytes). The
  scan runs in the background and the progress appears in the status bar, so operation does not stop.
  When you move to another location, the scan is stopped and the display is erased. It does not
  descend into junctions or symbolic links, and a result with an unreadable branch is annotated with
  "partly unreadable". A cloud placeholder such as OneDrive is not a link, so it is counted down to the
  inside (#1481).
  - "Tools > Calculate Usage on Disk" adds the **size occupied on disk** to the same calculation and
    shows it side by side as "Folder size <logical> (<occupied> on disk)" (#1481). It reflects the real
    consumption of NTFS compression, sparse files, WOF compression and online-only files, and counts a
    hard link only once. Because it opens files one at a time, it is slower than the normal calculation,
    and is usable only for local folders.
  - The calculated results are remembered (`folder_sizes.toml` next to the exe, #1415), and when the
    same folder is displayed again (including back, reload and after the next startup) the Size column
    shows it in the form `≈12,345` in a **dim color**. The distinction is that it is "the value at the
    time of calculation" and not necessarily the current value. It also goes into the comparison key of
    sorting. Calculating again returns to the normal display.
  - When the watcher sees a change **directly under** the folder on display, the values of that folder,
    its ancestors and the changed child are discarded. Changes at deeper levels, and changes while it
    was not displayed, are not detected by the watcher. On local NTFS the modified time of a folder in
    the list does not move with a change of its contents, so comparing modified times between list
    values almost never works. Instead, **a direct stat is done in the background** on the rows that
    show a dim value in the Size column, and if it disagrees with the modified time kept at the time of
    calculation, the value is discarded and the `≈` is removed too (#2327; operation does not stop).
    What this detects is also only a change **directly under** the folder; a change in a grandchild or
    below does not move the folder's own modified time and cannot be seen through. Treat a dim value as
    a guide to "the value at the time of calculation".
  - Only completely counted results are remembered (a result with an unreadable branch or a link that
    was not followed, and a result measured with the mask of a held filter, are not remembered). The
    count is up to 4096 entries, newest first. Calculation, as before, happens only when explicitly
    started, and no scan is done on its own.
- **File type summary**: lists the breakdown of the current list (the selected items if there is a
  selection) by extension, with count, total size and ratio. It merely counts the rows on display, so
  there is no wait, and while narrowing it covers what is visible at that time. The groups (executable
  / image / audio / video / document / archive) are shown alongside. Folders are folded into 1 row and
  **their contents' size is not counted** (that is the job of "Folder size calculation").
- **Export of the file list**: writes the current list (only the checked items if there are any) to
  CSV / TSV. You can choose the columns (Name / Path / Extension / Size / Modified / Created /
  Attributes) and whether to include a BOM, and can include the contents of subfolders. It can be used
  from a search result list too. It assumes opening in Excel, so the default is UTF-8 with a BOM.
- **Duplicate file search**: scans the selected folder (the current folder if none) recursively and
  lists files whose **contents are identical** as sets. The decision is a staged comparison of size →
  hash of the first block → hash of the whole, and only sets that matched at the previous stage advance
  to the next, so most candidates drop out without reading a single byte. Names and modified times are
  not used for the decision. From the result you can select in bulk with "Select All But First in Each
  Set" and hand them to the ordinary delete (with confirmation, Recycle Bin and undo). Symbolic links
  / junctions are out of scope, and the counts of folders and files that could not be read are shown
  alongside the result. When you repeat a scan in the same window, files whose size and modified time
  have not changed use the previous hash and are not reread (#2565; the reference file is read every
  time. This rests on the premise that a file whose contents alone changed while keeping its size and
  time is judged by its previous contents).
- **Unblocking** (#1373): removes the `Zone.Identifier` (Mark of the Web) of the selected items in
  bulk. The "Zone" column of the details view shows which files are targets.
- **Variations of how to carry**: copy / move under another name, which carries one item under a new
  name (`copy-as` / `move-as`, adding a "Name" row to the destination input dialog, #1473);
  hierarchy-preserving copy / move, which carries a selection across multiple folders to one
  destination together with its relative hierarchy (`copy-keep-folders` / `move-keep-folders`, #1645);
  flatten copy / flatten move, which folds scattered marked items into names and gathers them flat
  (`copy-flatten` / `move-flatten`; the whole hierarchy below a marked folder is also gathered; #1479 / #1984); and copy / move excluding patterns, which leaves out the items that match patterns
  (`copy-excluding` / `move-excluding`, #1406).
- **Confirming the destination**: a quick destination confirmation dialog whose initial value is the
  opposite pane (editable on the spot, opt-in; the setting `[confirmations] ask_transfer_destination`, #1403). The "On conflict" combo of the destination input dialog lets you choose the same-name
  conflict policy for that one transfer only (#2017).
- **Confirmation and unattended running**: a confirmation policy (`[confirmations]`, #1484) that
  switches the confirmation before an operation per kind and also lets you choose the default behavior
  when an operation is started with nothing marked; and unattended mode
  (`[file_operations] unattended`, #1448), which specifies the default behavior on conflict in advance and runs in bulk
  without confirmation.
- **Verification of transfers**: a verification option that, after a copy, rereads the source and the
  destination and compares them with SHA-256 (#1387), and a verification that, in a move across file
  systems and volumes, compares by hash before deleting the source and deletes the source only for the
  items that matched (#2621). Both are off by default, and can be enabled for just that one transfer by
  a check in the destination input dialog. For details see
  [Configuration 1.18](operations/configuration.md#118-copy--move-behavior-file_operations).
- **What a transfer keeps and tolerates**: keeping the modified time of folders on copy / move
  (`preserve_dir_timestamps`, #1486), and a timestamp tolerance that absorbs sub-second error in the
  overwrite decision and the folder comparison (`timestamp_tolerance_secs`, #1485).
- **Showing the application in use**: when a delete or overwrite fails, the application using that file
  is looked up with Restart Manager and shown (#1348).
- **Editing remote files**: pressing `E` on one item of a file system that has no local entity (SFTP /
  FTP / WebDAV / S3 / Seafile / MEGA / cloud) edits it through a temporary copy and, after confirming
  the save, writes it back (#1458; [command specification](operations/commands.md) (the "Editing a
  remote file" section of commands.md)).
- **Attributes and timestamps**: attribute change adds compressed, encrypted and not-indexed, and
  actually reflects them in NTFS compression and EFS (#1464). Timestamps can be changed by a relative
  shift in order to correct clock skew (#1465).
- **Batch conversion of character and line-ending codes**: converts text files after setting them
  aside as `.bak` (the command `convert-text`, #1369).
- **Rotating image files**: rotates the pixels of selected JPEG, PNG and BMP files left or right and
  writes them back. JPEG is rotated losslessly, and one that cannot be made lossless because of its
  dimensions is re-encoded after confirmation. What was rotated losslessly can be restored with Undo
  (the commands `rotate-image-left` / `rotate-image-right`, #2016;
  [command specification](operations/commands.md) (the "Rotating image files" section of commands.md)).
- **Automatic sorting into folders with similar names**: distributes the selected items by copy / move
  into subfolders whose names are similar (the command `sort-similar`, #1368).
  - Normalization: after NFKC, lowercase and hiragana → katakana, digits and symbols are dropped and
    only letters are kept. For a file, only the stem is looked at (the extension is not used as a clue).
  - Scoring: a candidate is a folder for which the ratio of the folder name's character bigrams that are
    also contained in the item name is 0.6 or more; ties go to the one with more matches, and if still
    equal, to name order. A 1-character folder matches only exactly, and a folder whose name is only
    digits is not a candidate.
  - Scan targets: this folder / the opposite pane. Folders are taken from the rows shown in the list
    (the file system is not enumerated again).
  - Transfer: the rows confirmed in the preview are carried in one transfer and recorded as one Undo
    entry. The confirmation before the operation and tag following are the same as in an ordinary
    transfer.
- **Aids for creating**: bulk folder creation for multiple items and hierarchies, and relative-path
  copying of a folder structure (`copy-dir-tree`, #1365); duplicating with serial numbers by specifying
  the number of copies (#2677); and aids in the single rename dialog (inserting a date, removing a copy
  suffix / digits, pasting a part of the original name, #2676).
- **Extended marks**: range marking from the cursor onward / backward and from the previous mark
  position (`mark-to-end` / `mark-to-start` / `mark-range-from-last`, #1346); copying marks to the
  opposite pane, marking the same extension / the same base name, and marking by date / size conditions
  (#1459); the conditions "also in the opposite pane", "same name and same size" and "same contents" of
  folder-comparison marks (#1349); and `mark-restore`, which restores the marks from before the
  previous file operation (#1394).
- **Extensions of duplicate file search**: supports multiple starts, narrowing, and matching against a
  reference file (#1466).
- **Tag aids**: temporary tags that can be used as a throwaway working set that is not saved
  (`new-temporary-tag`, #1769), and attaching a tag by drag and drop onto a tag node in the tree
  "Tags" section (#1770).

---

## 7. Undo / Redo

- Copy / move / delete / rename / batch rename / create and duplicate (new folder and new file
  `Create`, duplicate `Duplicate`, bulk folder creation `CreateDirs`, bulk file creation `CreateFiles`)
  / create shortcut / create link / attribute change / timestamp change are recorded in the unified
  history, and Undo / Redo (Edit menu and command palette) can go back **multiple steps**.
- **Selective Undo** (#1463): the Edit menu's "Undo History" (the command `undo-history`, no default
  key) lists the history from newest to oldest, and lets you undo only the operation you choose while
  leaving newer operations. For details see
  [Undo/Redo § The undo history and arbitrary selection undo](../architecture/undo_redo.md#the-undo-history-and-arbitrary-selection-undo-1463).
- Operations that cannot be safely restored by undoing (permanent delete, deletion on a cloud and so on)
  are also kept in the history, but are treated as irreversible.

Detailed specification: [Undo / Redo](../architecture/undo_redo.md)

---

## 8. Automatic refresh and following devices

- A local folder on display is watched with `ReadDirectoryChangesW`, and external changes are reflected
  in the list automatically (only the local file system has the ability to watch; clouds and the like
  are out of scope).
- A search result (`search://`) that starts from a local folder also reflects additions, deletions,
  renames and updates below the start by matching them again against the search conditions. The empty
  folder search (`empty:folders`) and attaching / detaching tags are out of scope, and you refetch with
  `F5`.
- Automatic refresh can be **paused** (the View menu's "Pause Auto Update" / the command
  `toggle-auto-update`). While paused, an indicator appears in the status bar. This state is not saved,
  and at the next startup it returns to the state where automatic refresh is in effect.
- The time over which reflection is batched, the item count above which there is no automatic refresh,
  and the folders not to watch can be adjusted in the settings (the settings dialog's "View > Auto
  Update").
- Connecting / removing a drive is reflected as a difference into the tree's "Drives" section and the
  drive bar, triggered by `WM_DEVICECHANGE`.
- A removable drive can be **safely removed** (#1495). There are 3 entry points: the command
  `eject-drive` (the active pane's drive), the right-click in the drive bar (the selected drive), and
  the right-click in the tree's "Drives" section (the drive pressed). All of them merge into
  `EjectController::start`, which first releases NextFiler's own watch handle and then requests
  `CM_Request_Device_Eject` on a background thread (a refusal due to use is retried a few times at short
  intervals). The result is announced with a toast, and the reason for failure appears there too. A
  drive that was removed successfully disappears from the display through the existing
  `WM_DEVICECHANGE` handling.
- A folder can be **mounted as a drive letter** (#1414; equivalent to `subst`). It is a means to hand a
  short path to an external application that has a path-length limit, such as Office, and even a folder
  that exceeds 260 characters can be attached as it is. The entry points are the command
  `mount-as-drive` (the current folder; a free letter is chosen in a popup) and the "Mount as Drive
  Letter" submenu of the right-click on the list (a folder row, or the blank area). To release, use the
  command `unmount-drive` (the current drive) and the right-click in the drive bar and in the tree's
  "Drives" section. Mounting merges into the single point `DriveMountController::mount`, and releasing
  into `unmount`.
  - The assignment is made with `DefineDosDeviceW` and is the same as one attached with the `subst`
    command (it is shown by `subst` and can be removed with `subst /D`). Release can remove a `subst`
    drive **no matter who attached it**.
  - If the target to attach is on another `subst` drive (`E:\sub` and the like), **the chain is resolved
    to the real path first** and then attached. A DOS device is a link in a namespace, so if it were
    attached without resolving, the new letter would also lose its destination the moment `E:` was
    removed (if it is attached to the real path, the other letters are not affected in whatever order
    they are removed).
  - **It remains even after NextFiler exits** (so that a path handed to an external application does
    not break). It disappears at logoff. Assignments that persist across logons are not handled.
  - The assignment belongs to the logon session that created it, so it is **not visible from elevated
    processing (a copy through UAC and the like)** (the same restriction as when you use `subst` in
    Explorer).
  - On release, the tabs that had that drive open (across all windows, including background tabs) are
    re-pointed to **the same place on the real folder side** (`E:\a` → `C:\real\a`; inside an archive
    the location of the archive file is read in its place, and a search result goes to Home). Releasing
    `subst` succeeds even while in use, and the watcher keeps holding the real thing and no
    notification comes, so without re-pointing, the list of a vanished path would remain. The sweep goes
    through the same `FsInvalidationController` as disconnection and sign-out.
  - Running jobs are not stopped. Files already open continue, but items that the job is about to open
    under a path with that drive letter fail and are reported as a failure of the job.
  - The existence of the folder is not checked just before attaching (because with a network entity it
    could stall the UI thread). A letter attached to a vanished folder fails when opened, and can be
    removed by release.
  - The OS sends `WM_DEVICECHANGE` when attaching / removing, but when operations follow one another it
    can be coalesced and not arrive, so after the operation the drive displays of all windows are
    resynchronized on our own (`refresh_drive_views`).
- **Map / disconnect a network drive** is possible (#1378; equivalent to `net use`). Assigning a share
  to a drive letter makes it visible under the same letter from other applications too. The entry
  points are the commands `map-network-drive` / `disconnect-network-drive` (Tools menu) and the
  right-click (disconnect) in the drive bar and in the tree's "Drives" section. It is separate from the
  connection management of #1329 (the in-app saved connections for opening `smb://` and UNC), and they
  do not touch each other's saved contents.
  - Mapping opens the **OS-standard "Map Network Drive" dialog** (`WNetConnectionDialog1W`; the same as
    Explorer). The drive letter, "Reconnect at sign-in" and "Connect using different credentials" are
    handled by the OS, and the credentials go into the Windows Credential Manager (not into
    NextFiler's DPAPI storage). The display language and appearance are the OS's. If the current
    location is UNC (`\\srv\share\...`), that share becomes the initial value of the input field.
  - Disconnecting merges into the single point `NetworkDriveController::disconnect`. First it puts the
    same "being removed" mark as eject (#1495) on that letter and re-establishes the watches of all
    windows, releases NextFiler's own watch handles (tree, list, other windows) from that letter, and
    only then calls `WNetCancelConnection2W` on a background thread. **If the disconnection succeeds,
    the tabs that had that letter open are re-pointed in all windows to the same place on the UNC side**
    (`Z:\a` → `\\srv\share\a`; the same `FsInvalidation::UnmountedDrive` as releasing subst, passing the
    UNC as the real thing). If the disconnection fails, the tabs are not moved, the mark is removed and
    the watch is restored, and the changes made in the meantime are taken in again by re-enumeration. If
    a disconnection of the same letter is in progress, it is not run twice.
  - The disconnection carries `CONNECT_UPDATE_PROFILE`, so **a persistent mapping (one restored at the
    next sign-in) is also removed**. A persistent mapping that is not connected to the server (the red
    × in Explorer; `WNetGetConnectionW` returns 1201) is also a target of disconnection.
  - If it is refused because there are open files (`ERROR_OPEN_FILES` 2401), it asks whether to force
    the disconnection. If you accept, it disconnects by force, and unsaved changes may be lost. If it
    is refused even when forced, it reports a failure without repeating the confirmation.
  - After mapping / disconnecting, the drive displays of all windows are resynchronized on our own, as
    with subst.
- An explicit re-enumeration can be done with `F5` (Refresh).

Detailed specification: [directory watching](../architecture/directory_watcher.md)

---

## 9. Shell integration and external connections

- **Shell context menu**: right-clicking the selected items shows the same shell-extension menu as
  Explorer.
- **User commands** (`Ctrl+U`): lines up the external commands registered in the settings in a
  launcher, and launches them with argument macros built from the selection state (#867). There are
  an alias per registration (#1344), repeated execution per marked item (#1345), `steps`, which run
  built-in commands in order (#1536), extension of the argument macros (#1537), and narrowing of what
  is listed by `when` (an item condition) (#1736). For details see the
  [command specification](operations/commands.md) (the "User commands" section of commands.md).
- **Routing of the opening application**: the "opening app" per extension (file name pattern)
  (`open_rules`; when several apps are assigned to the same name, a selection menu appears at run
  time; #1358 / #1919), routing per extension of the viewer (`V`) (#1384), and explicit specification
  of the external editor opened with `E` (#1490).
- **Key bindings**: the key binding editor of the settings dialog (check, edit and conflict warnings,
  reflected without a restart, #1409), assignments per context (`[keybindings.list]` /
  `[keybindings.tree]`) and two-stroke sequences (#1351).
- **Notification history** (the command `notifications`): lets you look back at toasts that have
  disappeared, as a list (#1411).
- **Operation log** (the command `operation-log`, Tools menu): records operations that changed
  entities, such as copy, move, delete and rename, together with when, what, to where and how they
  ended, in a form that persists even after the application is closed, with search, detail display and
  export to text. The retained count is `[file_operations] operation_log_max_entries` (1000 by default;
  `0` means do not record) (#1449).
- **Exporting Google native formats**: Google Docs and the like can be exported, and the export format
  can be chosen with the setting `[google_drive]` (#1874 / #1885).
- **Dropbox shared links**: a shared link obtained by the browser's "Copy link" can be resolved to a
  path in your own Dropbox and opened (#1806).
- **SMB reachability check and credentials**: before touching a share, reachability is checked on TCP
  445 so that it does not stall for long on a server that does not respond
  (`[network] reachability_timeout_ms`, #1376). For automatic connection of a UNC, the saved (DPAPI) credentials
  are used first (#2478).
- **Copying the full path**: besides the normal format, 5 kinds, quoted, forward slashes, doubled
  backslashes, `\\?\` long path and 8.3 short form, can each be used as an independent command from the
  "Copy Path" submenu and the command palette (#1413; for a cloud or archive item, everything except
  quoted stays in the base notation; [command specification](operations/commands.md) (the "Copy with a
  specified path format" section of commands.md)).
- **"New" templates**: reads the `ShellNew` registrations in the registry and creates files from the
  same per-extension templates as Explorer.
- **Bulk file creation**: creates files in bulk with serial names from a template (or an empty file).
  You can check collisions and unusable names in the preview, and undo it as one operation.
- **Shortcuts**: supports creating `.lnk` files, and opening a `.lnk` / `.url` moves to the target. If
  the target is a folder on a cloud, it navigates within the pane as it is, and if it is a file, it
  goes through the same routing as when opened within the pane (desktop Office / browser view). The
  target is resolved **wherever the link file is placed** (even inside a cloud / WebDAV / FTP / SFTP /
  archive). When the target is not found, it tells you with the path attached.
- **Creating links**: creates a symbolic link / hard link / junction pointing at the selected items in
  the opposite pane (the destination can be changed by input) under the same name as the source. There
  are 2 choices of kind, "Symbolic" and "Hard link / junction (automatic by the kind of target)", and a
  symbolic link can also be saved with a relative path. A same-name conflict gets the same confirmation
  as a copy, and Undo sends only the created links to the Recycle Bin. Both source and destination are
  limited to local.
- **Open terminal here**: launches a terminal with the current folder as the working directory,
  falling back in the order Windows Terminal → PowerShell 7 → Windows PowerShell. It can run only on
  local (including UNC shares). It can also be opened **as administrator** (Windows shows the UAC
  consent dialog; if you do not consent, nothing happens).
- **Open in Explorer**: opens the current folder in Windows Explorer. It can run only on local
  (including UNC shares).
- **Single instance + IPC**: consolidates startup into one process with a named pipe. Paths handed over
  from the command line or Explorer's "Send to" are handled by opening them as a tab in the existing
  window / selecting them. When multiple windows are open, it opens in the window last operated.
  Adding `--new-window` (`-n`) opens in a new window. Starting with `--tray` alone (the switch that
  auto-start at sign-in attaches) starts with the first window kept hidden if putting into the tray is
  in effect, and exits doing nothing if an existing instance exists (when a path is attached, it is the
  same as without the switch; for details see
  [Configuration 1.32](operations/configuration.md#132-resident-operation-resident)).
- **Multiple windows**: the menu bar's "File > New Window" opens a new window with the current
  location as its first tab. Each window has its own tabs, navigation and job progress independently,
  and a settings change is reflected in all windows. The state of the last closed window becomes the
  default for the next startup (on a Windows sign-out / shutdown, the window last active).
  Detailed specification: [command specification 10](operations/commands.md) (section 10, "Window
  commands")
- **Resident operation**: starts automatically at sign-in to Windows, stores into the system tray
  without destroying the window on × and minimize, and brings to the front with a global hotkey (when
  storing is enabled and it is in front, it stores). While tray storing is enabled, startup at sign-in
  begins quietly in the state stored in the tray without showing a window (if disabled, the window opens
  as before). The tray right-click menu lists "Open", "New Window", "Pinned", "Recent" and "Exit", and
  the only ways to end the process are the menu bar's "Exit" and the tray menu's "Exit". All 3 are off by
  default, and are enabled individually from the settings dialog's "General > Startup".
  Detailed specification: [Configuration 1.32](operations/configuration.md#132-resident-operation-resident)
- **Taskbar jump list**: right-clicking the taskbar button lists "Pinned" and "Recent", and choosing
  one opens that folder in a new tab (starting the application if it is not running). Places inside a
  cloud or an archive are listed in the same way. `[jump_list] recent_enabled = false` turns off only
  "Recent" (enabled by default; Pinned remains).
  Detailed specification: [Configuration 1.5](operations/configuration.md#15-jump-list-jump_list)
- **Update check**: at startup (if 24 hours or more have passed since the last time) it checks the
  latest release on GitHub Releases in the background, and announces a new version with a toast.
  Clicking opens the release page in the default browser. It does no downloading or automatic update.
  Offline or under rate limiting it shows nothing, and startup does not become slower. It can be stopped
  with `[update_check] enabled = false` (enabled by default).
  Detailed specification: [Configuration 1.4](operations/configuration.md#14-update-check-update_check)
- **Exporting / importing settings**: bundles `config.toml` and the file tags (`tags.toml`) into one zip
  to take out, and import it on another machine or at recovery. Credentials are tied to this machine
  by DPAPI, so they are not included. Before replacing, the import leaves 1 generation as `.preimport`,
  and everything except key bindings is reflected without a restart.
  Detailed specification: [Configuration 3.4](operations/configuration.md#34-exporting-and-importing-settings)

---

## 10. Internationalization (i18n)

- The UI can be displayed in Japanese and English
- Translations are managed in Fluent-format resource files (`assets/i18n/`)
- The language can be switched while running, in addition to the startup setting
