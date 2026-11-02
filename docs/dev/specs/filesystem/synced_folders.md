# Synced Folders

The specification of the "Synced folders" section (`sync://`): the folders that the desktop sync
clients of cloud services place on the PC (OneDrive, iCloud Drive, Dropbox, Google Drive for
desktop, Box Drive, pCloud, MEGA, …), which sources NextFiler reads to find them, the shape of the
value each source holds and what was measured about it, how the client's state (running or not,
signed in or not) changes what is shown, how the sources are merged, and why the synced folder
itself cannot be moved or deleted from this section.

The implementation is `src/infrastructure/synced_folders_filesystem.rs` (#1508, #2440, #2467–#2473,
#2546, #2553, #2761). It is not a file system of its own: the rows are local real paths, and the
listing below them is the [local file system](local.md). This document is the map; the details it
links to stay in their own documents:

| Topic | Document |
| --- | --- |
| How the user sees the section (no setup, what it picks up) | [Cloud setup](../../../user/cloud-setup.md), "Synced folders" |
| The cloud services reached through their APIs (`cloud://`), a different section | [Cloud Storage Providers](../../development/cloud_storage_providers.md) |
| The tree's sections, their fixed order, and the refusals on section rows | [TreeView](../ui/treeview.md) |
| Graying out move, delete and cut for a synced folder | [Command Bar](../ui/toolbar.md), [TreeView](../ui/treeview.md) |
| Drag and drop of rows whose parents differ | [ListView](../ui/listview.md) |
| Why `Path::exists()` must not run on the UI thread for a network path | [Measuring UI Thread Stalls](../../development/ui_thread_stall_measurement.md) |

---

## 1. Where the section appears

### 1.1 The pseudo root

`sync://` (`SYNCED_ROOT_PATH`) is a section pseudo root registered in the scheme registry
(`scheme_registry.rs`, `SchemeKind::Section`) and served by `SectionRootFileSystem`, the read-only
file system shared by every section heading. That file system lists only its own root, answers
`exists` only for it, keeps the order its children are given in (`preserves_listing_order`), and
has neither `as_writable` nor `as_compressible`. Listing any other path through it is an error, so
a recursive consumer that follows a child through it cannot loop.

`sync://` is a section separate from `cloud://`: a cloud there is an API connection tied to the
service's enable switch in the settings, while a synced folder is a local folder created by a client
and needs no sign-in in NextFiler. The two are independent — a service can appear in both, in
either, or in neither.

### 1.2 Who reads the sources, and when

There is one function that reads the sources, `synced_folders()`, and two callers:

| Caller | When it runs | What it builds |
| --- | --- | --- |
| `MainWindowInitializer::build_tree_roots` | At startup, and whenever the tree roots are rebuilt (`rebuild_tree_roots`: settings imported, a cloud service turned on or off, the icon-fetch tuning changed) | The heading and its children in the tree, already expanded. With no children the heading is not added at all |
| `build_synced_children`, the children closure of `SectionRootFileSystem` | Every time `sync://` is listed (opening it in a pane, refreshing it) | The rows of the listing |

So the listing is always current, while the tree keeps what it read at its last build: a client
installed or signed out after startup is reflected in the list at once but in the tree only after
the next rebuild or restart. The user documentation states the same.

The children are ordered by display name (case-insensitive) and then by path, on the enumeration
side; the tree attaches them with `set_children_ordered` so that the tree's own name sort does not
reorder them. Each row is a directory `FileItem` whose path is the local real path and whose name is
the display name (§4).

### 1.3 Rows are real folders

A row's path is a `VirtualPath::Physical` local path, so opening it leaves the pseudo root and
lands in the local file system; nothing below the row is specific to this section. In the tree the
row's first icon comes from `resolve_icon` on the real path, which follows the icon-fetch tuning
(the shell's icon fetched synchronously, or the generic folder icon when fetching is simplified);
the row is marked unresolved, so role resolution fetches it again (the same rule as the real-path
rows of Pinned).

The same folder can appear three times in the tree — in this section, in Pinned and in the real
hierarchy under its drive. When the tree looks up a node by path, it keeps the selected node if
that node matches; otherwise it prefers a node outside the Pinned and Synced sections, so that
following a path selects the real hierarchy, and among equal candidates the smallest handle
(`tree_controller.rs`).

The listing of `sync://` is a cross-file-system listing (`is_cross_fs_listing`): each row looks up
its own (local) file system, so copying from it works (§5).

---

## 2. Detection sources

Six sources are read. SyncRootManager is the primary one; the other five are auxiliary sources for
clients that do not register there. No source checks that the synced folder itself exists; that
happens once, after merging (§4.2). The installed checks of §2.3–§2.6 look only at the client's
executable.

| # | Source | Clients it covers | Where the path is |
| --- | --- | --- | --- |
| 1 | SyncRootManager | OneDrive, iCloud for Windows, Nutstore, SeaDrive, the Cloud Files build of Box Drive, any client on the Cloud Files API | `HKLM\…\Explorer\SyncRootManager\<id>\UserSyncRoots`, the value named by the user's SID |
| 2 | Dropbox `info.json` | Dropbox builds not on Cloud Files | `personal.path` / `business.path` |
| 3 | Google Drive for desktop | Mirror-mode My Drive and the folders added under "My Computer" | `roots.last_seen_absolute_path` in an SQLite DB |
| 4 | Box Drive (legacy build) | Box Drive before its Cloud Files build | `HKCU\Software\Box\Box\preferences\sync_directory_path` |
| 5 | pCloud | The local side of the "Sync" feature's pairs | `syncfolder.localpath` in an SQLite DB |
| 6 | MEGA Desktop App | Each sync and backup | `TargetFolderPath` of a navigation-pane delegate folder |

Paths read from external settings (sources 3–6) are trimmed and lose a `\\?\` prefix
(`strip_extended_prefix`; `\\?\UNC\srv\x` becomes `\\srv\x`, which §4.2 then excludes as a network
path). An empty path is dropped. The display names that include a service name are brand names and
are not localized.

### 2.1 SyncRootManager (primary)

The Cloud Files API keeps its sync root registrations machine-wide under
`HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager\<id>`. For each
registration (`sync_manager_roots`):

- The registration is skipped if it has no `UserSyncRoots` subkey.
- **The value name in `UserSyncRoots` is a SID.** Only the value named by the current user's SID
  (`current_user_sid`) is taken; registrations that only have other users' values are dropped
  (`select_user_sync_roots`). If the SID cannot be obtained, the source is empty.
- The display name is `DisplayNameResource`. A value starting with `@` (`@dll,-id`) is resolved
  with `SHLoadIndirectString`; any other value is used as it is. If that fails or is empty, the
  folder name of the path is used; a registration with neither is dropped.

What was measured for the clients that need no detector of their own:

| Client | Measured | Registration | Notes |
| --- | --- | --- | --- |
| Nutstore | 7.2.12 (#2472) | `Nutstore-mirror-root!<SID>!<account>` for the whole cloud (display name `Nutstore`, default `%USERPROFILE%\Nutstore\1`), plus `Nutstore-<name>-<identifier>!<SID>!<account>` per folder "synced locally" (display name `Nutstore-<name>`, the sync destination) | A locally synced folder is replaced by a shortcut on the whole-cloud side, so the two do not overlap where the destination was outside the whole cloud. The detection does not parse the key name; its last part encodes the account, so it is never written into tests or documents |
| SeaDrive | 3.0.26 (#2473) | `seadrive!<server URL>!<account>` (the key name contains `/`), display name the raw string `SeaDrive` | The path is the per-account folder under `seadriveRoot`. That parent (`HKCU\Software\SeaDrive\Seafile Drive Client\Settings`) and its folders remain after uninstall, so it is **not** read — reading it would show a folder that passes the existence check but belongs to nothing |
| Box Drive (Cloud Files build) | 2026-10-09 (#2468) | `Box!<SID>!User` | Seen after Box switched the machine to its Cloud Files build; the legacy detector (§2.4) still runs, and the same path merges into one row (§4.1) |

### 2.2 Dropbox `info.json`

Some Dropbox builds do not register with Cloud Files. Dropbox documents two places for `info.json`
on Windows, `%LOCALAPPDATA%\Dropbox\info.json` and `%APPDATA%\Dropbox\info.json`, and both are read
(`dropbox_info_candidates`); when both point at the same folder, merging makes it one row.

From the JSON only `personal.path` and `business.path` are taken, as `Dropbox` and
`Dropbox Business` (`parse_dropbox_info`). Broken JSON, a wrong type and an empty path are ignored
without an error.

### 2.3 Google Drive for desktop (#2467, #2546)

The folders synced in mirror mode — My Drive in mirror mode and the folders added under
"My Computer" — are not on Cloud Files, and DriveFS's registry key (`HKCU\Software\Google\DriveFS`)
holds no path for them. The only readable place with both a path and a title is the `roots` table
of `%LOCALAPPDATA%\Google\DriveFS\root_preference_sqlite.db`.

- **Installed check first.** If `GoogleDriveFS.exe` is not found in a version folder under
  `<Program Files>\Google\Drive File Stream\` (both Program Files roots, one level of version
  folders), the source is empty — the DB and the folders remain after uninstall.
- **Reading.** The DB is opened read-only with the OS's `winsqlite3.dll` (§2.7) and a busy timeout
  of 200 ms (`GOOGLE_DRIVE_BUSY_MS`), since one of its callers, the tree build, runs on the UI
thread (§4.2). It is in WAL mode and was
  measured to be readable directly while DriveFS has it open.
- **Query.** `SELECT r.title, r.last_seen_absolute_path FROM roots r LEFT JOIN media m ON
  m.media_id = r.media_id WHERE COALESCE(m.ignored, 0) = 0`. A root on media the user told DriveFS
  to ignore (`media.ignored = 1`; measured: pCloud's `P:\`, which DriveFS had picked up as a
  removable device) is not a sync destination. A root with no `media` row is kept. A DB without
  these columns gives no rows, the same as a missing table.
- **Display name.** `Google Drive - <title>`, or the folder name if the title is empty
  (`google_drive_folders_from_rows`).
- **Streaming mode needs no exclusion.** The streaming virtual drive (`G:`) is listed in the
  "Drives" section, not here. DriveFS removes My Drive's root when switching from mirror to
  streaming, and refuses to add a folder under the virtual drive to "My Computer", so `roots` holds
  nothing on `G:` (measured with DriveFS 132 on 2026-10-10). Whether older DriveFS versions placed a
  root there is not measured.
- **`media.fs_type` is not used (#2546).** It is a copy of the file system name the OS reports
  (NTFS = 4, FAT/FAT32/exFAT = 2, DriveFS = 10). For `G:` it reads 10 only right after DriveFS
  starts and is overwritten with 2 during the same session (measured). The first implementation
  filtered on `fs_type <> 10`, which excluded nothing and would have made the result depend on how
  long DriveFS had been running.

### 2.4 Box Drive, legacy build (#2468)

The legacy Box Drive is not on Cloud Files: its sync root (default `%USERPROFILE%\Box`) is a
junction to Box's own virtual volume (measured with 2.54). Box rolls its Cloud Files build out in
stages, and enterprise accounts stay on the legacy build by default, so this detector is kept even
though the measuring machine later switched (§2.1).

- **Path.** `sync_directory_path` (REG_SZ) under `HKCU\Software\Box\Box\preferences`. Box's
  `sync_root_folder.txt` is not used: it is single-byte text without a BOM, so the encoding of a
  non-ASCII path cannot be known.
- **Installed check.** `Box.exe` under `InstallPath` of `HKLM\SOFTWARE\Box\Box`, or under
  `<Program Files>\Box\Box\`. Without it the source is empty.
- **Display name.** `Box` (`box_drive_folder`).
- **The virtual volume and the existence check.** The volume reports `DRIVE_REMOTE`, but the
  junction is on `C:`, so it passes the network-path exclusion (§4.2) and the existence check does
  touch the volume. Measured: about 0.1 ms while Box runs; when Box exits the junction itself
  disappears, so the check is false at once. How long it takes when the process is alive but not
  responding is not measured.

### 2.5 pCloud (#2470)

pCloud Drive's main drive is a virtual drive (`SyncDrive` under `HKCU\SOFTWARE\pCloud`, measured
`P:\`, removable, exFAT) and is listed in the "Drives" section. What this source picks up is the
local side of the pairs made with the "Sync" feature. That path exists only in
`syncfolder.localpath` of `%LOCALAPPDATA%\pCloud\data.db` (SQLite, WAL); pCloud does not register it
with Cloud Files (measured). All sync types (one-way and two-way) are read alike.

- **Installed check.** `AppPath` under `HKCU\SOFTWARE\pCloud` must name an existing file.
- **Reading through pCloud's lock.** While pCloud runs — signed in or not — it holds the DB with an
  exclusive lock, and even a read-only open fails with "database is locked"; waiting does not help.
  The open therefore does not wait (busy 0) and falls back to an `immutable=1` URI, which ignores
  locks and the WAL (`query_pcloud_db`). The consequences:
  - A newly added pair is not visible until pCloud checkpoints the WAL (it always does on exit).
  - Reading while pCloud writes a checkpoint back may see a broken file and return nothing that
    time; the next listing recovers, and a garbled path is dropped by the existence check.
  - Copying the DB first was rejected: it is about 11 MB and holds the authentication token, which
    would then be written to a temporary location.
- **Display name.** `pCloud - <folder name>`, or the path itself for a drive root
  (`pcloud_folders`).
- **Sign-in state.** See §3; the pairs stay in the DB after sign-out, so without this check they
  would keep being shown.

### 2.6 MEGA Desktop App (#2761)

MEGA (formerly MEGAsync) is not on Cloud Files (measured with 6.7.0). For each sync and each backup
it registers a delegate folder in Explorer's navigation pane, keyed by the sync ID:

| Value | Holds |
| --- | --- |
| Default value of `HKCU\…\Explorer\Desktop\NameSpace\{id}` | `MEGA` — MEGA's own mark, also what MEGA itself looks for |
| Default value of `HKCU\Software\Classes\CLSID\{id}` | The sync's name |
| `CLSID\{id}\DefaultIcon` | The path of `MEGAsync.exe` |
| `TargetFolderPath` of `CLSID\{id}\Instance\InitPropertyBag` | The local path (may be REG_EXPAND_SZ) |

`mega_roots` reads only the NameSpace entries whose default value is `MEGA`, expands environment
variables in the icon and target values, and `mega_folders` keeps an entry only if its icon names
`MEGAsync.exe` (the file name is unchanged after the rename; quotes and an icon index are stripped)
and that file exists. The display name is `MEGA` when the sync's name is `MEGA`, otherwise
`MEGA - <name>`; without a name, the folder name (or, failing that, the path) takes the place of
`<name>`.

- A sync and a backup register in the same shape, so both are shown and cannot be told apart.
- If the user turns off "show in the navigation pane" in MEGA's settings, the registrations are
  removed and nothing can be shown.
- The encrypted sync configuration (`megaclient_syncconfig_*`) and the obfuscated `MEGAsync.cfg`
  are not read.

### 2.7 Reading SQLite: `winsqlite3.dll`

Sources 3 and 5 read SQLite through the `winsqlite` module, a thin binding to the
`winsqlite3.dll` that ships with Windows 10 and later. It loads the DLL only from System32
(`LOAD_LIBRARY_SEARCH_SYSTEM32`, so a DLL of the same name next to the executable is not picked up)
and resolves the few functions it uses at run time. It is not a static import, so that a machine
without the DLL still starts the application; there both sources are simply empty. No crate or C
build is added for it.

A query returns all rows or nothing (`query_text_rows`); a failure partway does not yield a partial
list. The `immutable=1` URI is built only for a drive-letter absolute path, with every byte other
than alphanumerics and `-._~/:` percent-encoded, so that `#`, `?` or `%` in a path cannot be read as
URI delimiters and open a different file.

---

## 3. How the client's state changes what is shown

A synced folder is shown only while the client would still sync it. Each client leaves a different
trace, so the state is decided per source. The four states are running and signed in, running and
signed out, exited while signed in, and exited after signing out. For pCloud and MEGA all four were
measured, because their traces survive sign-out; the other rows say what was measured.

| Client | How "signed out" is told | Running, signed in | Running, signed out | Exited while signed in | Exited after sign-out |
| --- | --- | --- | --- | --- | --- |
| Cloud Files clients in general (OneDrive, iCloud, …) | NextFiler does not check; the section follows the registration, which is the client's to keep or remove | Shown | Depends on the client (not measured for OneDrive) | Shown (registration and folder remain, as measured for SeaDrive and Nutstore) | Depends on the client |
| Nutstore (measured) | Nutstore unregisters everything on sign-out and deletes the whole-cloud folder | Shown | Not shown. Locally synced folders stay as ordinary folders, and only the whole cloud comes back on the next sign-in | Shown | Not shown |
| SeaDrive 3.x (measured) | There is no sign-out; deleting the account (or its automatic deletion when the token expires) removes the registration | Shown | — (account deleted: not shown) | Shown (re-registered at every start, kept after exit) | — |
| Dropbox (`info.json`) | Not checked | Shown | Not measured | Not measured | Not measured |
| Google Drive for desktop | Not checked (only installation) | Shown | Not measured | Not measured | Not measured |
| Box Drive, legacy build (measured) | `user_is_currently_logged_in` = 0 (it stays 1 when Box only exits) | Shown | Not shown | **Not shown in practice** — the junction disappears on exit, so the existence check fails | Not shown |
| pCloud | `Logged` while running; the `auth` setting in the DB after exit | Shown (`Logged` = `True`) | Not shown (`Logged` = `False`) | Shown (`Logged` is empty, `auth` remains) | Not shown (`Logged` is empty, `auth` removed) |
| MEGA | The session cache in `%LOCALAPPDATA%\Mega Limited\MEGAsync` | Shown | Not shown | Shown | Not shown |

Details of the three explicit checks:

- **Box Drive** (`box_drive_folder`): hidden only when `user_is_currently_logged_in` is exactly 0.
  When the value is absent the folder is shown, since whether it exists may differ by version.
- **pCloud** (`pcloud_signed_in`): `Logged` (REG_SZ) means something only while pCloud runs — `True`
  or `False`. **After exit it is an empty string whichever state pCloud exited from**, so the
  registry alone cannot tell "exited after sign-out" from "exited while signed in". In that case
  the DB is asked whether a non-empty `auth` row exists in `setting` (its value is not read); it is
  removed on sign-out together with `saveauth`. While pCloud runs the DB is not consulted, because
  the `immutable` read does not see the WAL. The first implementation trusted only `False` and was
  corrected after measuring all four states.
- **MEGA** (`mega_signed_in`): the NameSpace registrations remain on pause, exit and sign-out, so
  they cannot be the signal. In the data folder, `megaclient_statecache<N>_status_<session>.db`
  exists while signed in and after exiting signed in, disappears on sign-out, and comes back under a
  new session name on the next sign-in; `megaclient_statecache<N>_prefs.db` remains in every state.
  So: a `status_` file → signed in; no `status_` but a `prefs` file → signed out; neither (never
  started, or a format change) → treated as signed in, rather than hiding folders on a guess. `<N>`
  is the DB format number (16 when measured) and is not fixed in the match.

Every auxiliary source also checks that its client is still installed (§2.3–§2.6), because their
settings, databases and folders survive uninstall. Dropbox is the exception: `info.json` is read
whenever it exists.

---

## 4. Merging, existence and display names

`synced_folders()` runs the steps in this order.

### 4.1 Merge

`merge_synced_folders(primary, secondary)` puts the SyncRootManager rows first and the auxiliary
rows (Dropbox, Google Drive, Box, pCloud, MEGA, in that order) after them, and keeps the first row
for each path. Paths are compared ignoring case and a trailing separator (`path_key`). So when a
client appears in SyncRootManager and in its own source (Box's Cloud Files build, a Dropbox on
Cloud Files), the SyncRootManager row and its display name win.

### 4.2 Existence, without stalling the UI thread

A row is kept only if its path is an existing local directory (`is_local_existing_dir`). Of the two
callers (§1.2), the tree build runs on the UI thread (the listing runs in a listing job on a worker
thread), so:

- A relative path and a path over the network — UNC, or a mapped network drive — are dropped
  **without any I/O** (`is_network_path` decides from the path and the drive type). `Path::exists()`
  on SMB can block for tens of seconds.
- The check on a local path runs inside `with_fail_critical_errors` (`SEM_FAILCRITICALERRORS`), so
  a drive that is not ready does not raise a system dialog.

This step is also what hides a folder whose client has gone but whose registration remains, as long
as the folder is gone too.

### 4.3 Telling identical names apart (#2553)

Several rows can carry the same display name — for instance SeaDrive with several accounts (all
named `SeaDrive`; not measured) or two pCloud pairs whose local folders share a name. Telling them
apart is the client's job, and Explorer simply shows the duplicates, but here
`disambiguate_duplicate_names` appends, to each member of a same-name group only (case-insensitive),
the shortest trailing piece of its path that tells them apart, as ` (…)`:

1. The trailing path elements common to the whole group are dropped (one element is always kept).
   `C:\a\Photos` and `D:\b\Photos`, both `pCloud - Photos`, become `pCloud - Photos (a)` and
   `pCloud - Photos (b)`.
2. The shortest k is taken for which the last k remaining elements differ within the group **and**
   none of the resulting names collides with a name already in use — every original name, and every
   name produced for a group processed earlier. Groups are processed in name order, so the result
   does not depend on the order the sources returned the rows in.
3. If no k works, the full path is appended.

Rows whose names do not collide are not changed. The step runs after the existence check, so a
folder whose duplicate no longer exists keeps its plain name. Nothing uses the display name as an
identity — the tree keys nodes by `VirtualPath` and the list reload restores by path — so a name
that changes between reads does not lose the expansion or the selection.

---

## 5. A synced folder cannot be moved, deleted or renamed here (#1508, #2440, #2449)

The folder a row points to is the root of a sync client. Deleting or moving it there would make the
client delete or move everything on the cloud side. Users also know Pinned, where Delete only
removes the row, and would expect the same here. So **a synced folder itself cannot be deleted,
moved, cut or renamed from this section**; copying it is allowed. The same folder reached through
its drive in the real hierarchy is an ordinary folder and can be changed as usual.

There is one decision, `FileOperationController::synced_root_selection`, true when either

- the tree has focus and the selected node is a direct child of the `sync://` heading
  (`TreeController::is_synced_section_node`: a structural check — the node's parent is the heading
  and the node is still among its children; the path is not looked at), or
- the list has focus and the active pane's current location is `sync://` (`is_synced_root`).

Every gate uses it: delete and permanent delete, conditional delete, the move commands (including
move to a bookmark, and, defensively, move to a new folder, which the section never reaches), cut
to the clipboard, the drop effect of drag and drop, and the sort into similarly named folders
(#1368), which then offers copy only. Its value is also the `synced_root_target` input of the
command context, so the same commands are grayed out in the menu bar, the command bar, the palette
and the list's context menu. Rename is refused separately per row (`RenameRefusal::SyncedRow`), and in the tree by
the unrenamable-node table.

Because the `sync://` listing resolves each row's own local file system (§1.3), copying works: to
the other pane, by drag and drop (the default effect is copy, even on the same volume, and an
explicit Shift move is refused), and through the clipboard. A drag to another application offers
only copy and link (#2447).

The full table of operations and their refusal messages is in [TreeView](../ui/treeview.md); the
graying out is described in [Command Bar](../ui/toolbar.md).

---

## 6. Not measured, and known limits

- Whether an older Google Drive for desktop placed a root on its streaming virtual drive (§2.3).
- How long the existence check takes when Box Drive's process is alive but not responding (§2.4).
- SeaDrive with several accounts, where the names collide and §4.3 appends the account folder
  (§2.1).
- Which of the cloud-side name and the destination name Nutstore's `<name>` refers to: the only
  measurement used the same name for both. The detection does not depend on it.
- The tree reads the sources only when it is built (§1.2); there is no watch on the clients'
  registrations or databases.
- iCloud Drive has no public API; its folder from iCloud for Windows is listed here through
  SyncRootManager like any other Cloud Files client, and nowhere else.
