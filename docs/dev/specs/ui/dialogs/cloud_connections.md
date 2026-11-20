# Manage Cloud Connections Dialog: Detailed Specification

The specification of *Manage Cloud Storage Connections*, the dialog that lists, adds, edits and
deletes the cloud entries of the bookmarks, and of its *Add Connection* / *Edit Connection*
sub-dialog.

| File | Role |
| --- | --- |
| [`dialogs/cloud_connections_dialog.rs`](../../../../../src/presentation/dialogs/cloud_connections_dialog.rs) | `CloudConnectionsDialog` — the list and the Add / Edit / Delete / Close buttons |
| [`dialogs/cloud_connection_edit_dialog.rs`](../../../../../src/presentation/dialogs/cloud_connection_edit_dialog.rs) | `CloudConnectionEditDialog` — the URL and display-name form used by Add and Edit |
| [`command_handler/network.rs`](../../../../../src/presentation/command_handler/network.rs) | `NetworkHandler::open_cloud_manage` — opens the dialog and applies its result |

---

## 1. What a "cloud connection" is here

**A cloud connection in this dialog is a bookmark whose path is a cloud location**, nothing more.
The dialog has no data of its own: it edits the cloud rows of the bookmark list held by
`RegisteredFolderManager` (`registered_folders` in the config file; see
[Bookmarks](../../operations/registered_folders.md)).

A row is a cloud row when `VirtualPath::from_string(path).is_cloud()` is true, that is, when the path
parses as SharePoint, OneDrive, Google Drive, Dropbox, Box or pCloud. Local paths, archives and the
connection file systems (SFTP, FTP, WebDAV, S3, Seafile, MEGA) are bookmarks too, but the dialog
neither shows nor touches them.

What the dialog does **not** manage:

- **Sign-in state and credentials.** Signing in and out of a cloud service is done with the
  sign-in / sign-out items of the Network menu ([commands](../../operations/commands.md#6-network-connection-commands)).
  The dialog never reads or changes a token, and it works the same whether or not the service is
  signed in.
- **Open tabs.** Deleting or editing a row does not move, close or reload any tab (§5).
- **Enabling or disabling a service.** Which services appear in the cloud section of the tree is
  decided by the `enabled` key of each service's config section (`build_cloud_children` in
  `scheme_registry.rs`), not by the bookmarks. Only the children of the SharePoint node are built
  from the bookmarks ([SharePoint §2.4](../../filesystem/sharepoint.md#24-referring-to-pre-registered-sitesdrives)).

The same rows can also be deleted or reordered from the other bookmark screens — the Bookmarks
panel of the settings dialog, for example — because they all work on the one list. The folder bar
only shows the list (its context menu opens a bookmark; it does not edit one).

---

## 2. Opening the dialog

| Entry point | Where |
| --- | --- |
| *Network › Manage Cloud Connections...* | `menu.rs` (`IDM_CLOUD_MANAGE`, the last item of the Network menu) |
| Command palette, `cloud-manage` (aliases `cloud-connections`, `cloud-accounts`) | `command_registry.rs` |
| `[keybindings]` | No default key; `cloud-manage` can be bound (the hard-coded `Shift+Q` was removed in #2585) |
| Tree context menu | On the root node of every cloud service: SharePoint, OneDrive, Google Drive, Dropbox, Box and pCloud (`is_cloud_root_vpath` in `main_window_actions.rs` asks the scheme registry, `descriptor_for_vpath` with kind `Cloud`, #2948). Not on a folder below a root. A root pinned under the `pinned://` section offers *Remove Pin* instead, because the pin check comes first |

Every entry point sends `IDM_CLOUD_MANAGE`, which posts `ModalDialogKind::CloudManage`; the posted
message is the one place that calls `NetworkHandler::open_cloud_manage`, and that is the only caller
of `CloudConnectionsDialog::show`. The dialog is modal to the main window it was opened from.

---

## 3. The list

A report-style list view with full-row selection and three columns:

| Column | Content |
| --- | --- |
| Service | The service's display name from the scheme registry (`service_display_label`), the same text as the tree node: SharePoint, OneDrive, Google Drive, Dropbox, Box, pCloud. *Other* only as a fallback that cloud rows do not reach |
| Name | The bookmark's `label` if set. Otherwise, for Google Drive, the name part of the last `id:name` segment; otherwise `RegisteredFolder::display_label()` (the last path component, URL-decoded for `https://`) |
| Path / URL | The stored path as it is, for every service — the same text the Edit form is filled with, so whatever the column shows can be typed back. A Google Drive row is therefore shown as `gdrive://…`; it used to be shown as a web URL (`https://drive.google.com/drive/folders/{id}`), which the form could not take back (#2948) |

- Rows appear in bookmark order. The dialog has no sorting or reordering; the order is changed in
  the Bookmarks panel of the settings dialog.
- On opening, the first row is selected and the list has focus.
- *Edit* and *Delete* are enabled only while a row is selected (re-evaluated on every `WM_NOTIFY`
  from the list). *Add* and *Close* are always enabled.
- Double-clicking a row and the `Delete` key do nothing; the buttons are the only way to act.
- The dialog is resizable. The list takes the space above the right-aligned button row, and the
  layout follows DPI changes (`WM_DPICHANGED`).

---

## 4. Add, Edit, Delete and Close

The dialog works on a **copy** of the whole bookmark list (`manager.get()`, taken when it opens).
Add, Edit and Delete change only that copy; nothing is saved until the dialog closes (§4.4).

### 4.1 The Add / Edit form

`CloudConnectionEditDialog` has two single-line fields, *URL:* and *Display Name (optional):*, and
OK / Cancel. *Add Connection* opens it empty; *Edit Connection* fills it with the row's stored path
and label (an empty field if there is no label). The URL field has focus; `Enter` is OK.

On OK both fields are trimmed and the URL is checked **inside the form** (§4.2). A rejected URL
shows an error whose title is the form's own (*Add Connection* or *Edit Connection*); after it the
form stays open with the URL field focused and its text selected, so nothing typed is lost (#2948).

- An empty display name means "no label" (`label = None`), so the Name column falls back to the
  derived name.
- Cancel (or `Esc`, or ×) returns nothing, and the list is unchanged.

### 4.2 Validation

The list dialog hands the form a validator (`check_connection_url`) built from a snapshot of the
copy's paths; the form calls it on OK and closes only when it passes. In order:

1. **Empty** — "Please enter a URL." (the same for every service).
2. **Not a cloud location** — `VirtualPath::from_string(url)` must be a cloud path. Otherwise "The
   URL is not recognized as a cloud storage location..." names the accepted forms (SharePoint,
   OneDrive and Dropbox URLs; `gdrive://`, `box://` and `pcloud://` paths) and points to *Toggle
   Bookmark* for a folder that can be opened. Local paths, connection-file-system URLs and Google
   Drive web URLs (`https://drive.google.com/...`, which the parser does not recognise) end here.
3. **Already a bookmark** — "This location is already a bookmark." Locations are compared as
   `VirtualPath`s against **every** bookmark of the copy, not as strings: a stored path is not
   always canonical (`box://0` is stored as typed, while its canonical URL is `box://0:Box`), and
   a string comparison let the same place be added twice. For ID-based services the comparison is
   on the ID chain, so the display names in a `gdrive://{id}:{name}` path do not matter.
   *Edit* may keep its own location.

The path stored is `VirtualPath::to_canonical_url()` of what was typed (for example
`gdrive://{id}:{name}/…`, with the name percent-encoded), not necessarily the typed text. The
exception is an *Edit* whose URL differs from the row's stored path only in spelling (the same
canonical URL, such as `box://0:Box` for a stored `box://0`): it keeps the stored path unchanged, so
that confirming it does not rewrite the path. Renaming a segment of a `gdrive://{id}:{name}` path is
not a respelling, because the canonical URL keeps the names, so the new name is stored.

An *Edit* that changes neither the path nor the label is not recorded at all (§4.4).

### 4.3 What each button changes

| Button | Change to the copy |
| --- | --- |
| *Add* | Appends a new bookmark with the canonical path and the label. `cascade` and `alias` take their defaults (off / none) |
| *Edit* | Replaces `path` and `label` of that bookmark in place. Its position, `cascade` and `alias` are kept |
| *Delete* | Removes that bookmark at once. There is **no confirmation**, and the deletion cannot be cancelled inside the dialog |

### 4.4 Closing: there is no Cancel

*Close*, `Esc` (delivered as the Close button's id) and × all close the dialog the same way, and
**all of them keep the changes**. There is no way to discard the edits made in the dialog other than
reversing them by hand.

When the dialog closes, it applies the Add, Edit and Delete operations it accepted, in order, to the
manager's **current** list (`RegisteredFolderManager::apply_edits`, #2947). It does not replace the
list with the copy, so a bookmark added, removed or renamed elsewhere while the dialog was open — in
another main window, or by a SharePoint site registration — survives. Each operation names its
bookmark by path:

- *Add* appends the path unless it is already a bookmark,
- *Edit* finds the bookmark by the path it had when the dialog showed it and replaces its `path` and
  `label` in place; it is skipped if that bookmark has since been removed, or if the new path has
  since become another bookmark,
- *Delete* removes the bookmark with that path, if it is still there.

A skipped operation does not leak into the ones after it. When an *Add* is skipped because the path
was registered elsewhere, a later *Edit* or *Delete* of that row in the dialog leaves the other
registration alone; when an *Edit* is skipped because its new path was registered elsewhere, later
operations on that row act on the bookmark still at its old path, not on the other registration.

If that changed the list, `open_cloud_manage` then:

1. writes the config file (`LayoutController::save_config`),
2. broadcasts `CloudBookmarksChanged` to every main window, and each one resets the cloud roots of
   its tree (`TreeController::refresh_cloud_roots`): the SharePoint, Google Drive, Box and pCloud
   roots and the OneDrive root are collapsed back to unloaded, so their children are rebuilt on the
   next expansion,
3. broadcasts `RegisteredFoldersChanged` to every main window so that each folder bar is rebuilt
   (`FolderBarController::notify_changed`).

"Changed" is decided by comparing the list before and after the operations are applied, not by
whether any operation was accepted. An Edit confirmed with OK and nothing changed (which is not
even recorded, so it cannot put the label the dialog showed over one changed elsewhere), an Add that is
deleted again, or operations that were all skipped because the list changed elsewhere leave the
list as it was: nothing is saved and no tree or folder bar is touched. A Delete followed by an Add
of the same path is a change, because the re-added bookmark loses its `cascade` and `alias`. Focus
returns to the active pane in every case.

---

## 5. Open tabs

**The dialog never changes a tab.** A tab whose location was a deleted or edited bookmark stays where
it is and keeps working, because a bookmark is only a shortcut: removing it does not affect access to
the location. Only the SharePoint pseudo roots (`sharepoint-root://`, `sharepoint-site://…`), whose
contents are built from the bookmarks, show the change — on the next load of that tab, not at once.

This is the main difference from the two other connection dialogs (§6), and from cloud sign-out:
signing out of a service through the Network menu erases its token, so tabs on that service are moved
to Home in every window (`FsInvalidationController::invalidate_logged_out`, #3058; see
[Manage Connections](../../operations/commands.md#manage-connections)).

---

## 6. Comparison with the other connection dialogs

| | Manage Cloud Connections | [Manage Connections](../../operations/commands.md#manage-connections) | [Manage SMB connections](../../filesystem/smb.md) |
| --- | --- | --- | --- |
| Implementation | `CloudConnectionsDialog` | `ConnectionsDialog` + `ConnectFlow` (#1329) | `SmbConnectionsDialog` |
| Targets | SharePoint, OneDrive, Google Drive, Dropbox, Box, pCloud | SFTP, FTP, WebDAV, S3, Seafile, MEGA | SMB shares |
| What a row is | A bookmark with a cloud path | A saved connection profile (endpoint, user, credentials, trusted keys) | An OS network connection (WNet) |
| Credentials | Not handled (sign-in is a separate menu command per service) | Entered, verified and saved by the connect dialog | Entered in the connect dialog |
| Adding | Types a URL; no network access | Opens the protocol's connect dialog and connects | Opens the SMB connect dialog |
| Columns | Service / Name / Path or URL | Protocol / Endpoint / Status | Server / Share / Status |
| Status | None | "Connected" = the app holds a file system for the endpoint | Connected / disconnected |
| Reconnect | None | Deliberately none (lazy connection) | *Reconnect* with the saved credentials |
| Disconnect | None | *Disconnect*; keeps the profile | Only together with removal |
| Delete | Removes the bookmark only, without confirmation | *Delete*: disconnects, then erases the profile, credentials and trust records after a confirmation | *Disconnect & Remove* (`SmbConnectionService::remove`) |
| Open tabs | Untouched | Tabs of a released connection move to Home | Untouched by the dialog |
| Applied when | The dialog closes | Each operation | Each operation |

---

## 7. Known limitations

- **The list is not refreshed while the dialog is open.** It shows the bookmarks as they were when
  it opened; a change made elsewhere in the meantime appears the next time it is opened (it is kept,
  §4.4).
- **The duplicate check on close compares spellings.** The form compares locations (§4.2), but
  `apply_edits` matches paths as strings when the dialog closes. A place bookmarked elsewhere
  *while the dialog was open*, in another spelling than the one the dialog stores, can therefore end
  up twice.
- **Google Drive web URLs are not accepted.** A folder URL gives only an ID, and a bookmark made from
  it would have no name and no ancestors without a network lookup, which this dialog does not make.
  The list shows the stored `gdrive://` path instead (§3).

---

## 8. Related documents

- [Bookmarks](../../operations/registered_folders.md) — the data model and the other bookmark screens
- [SharePoint §2.4](../../filesystem/sharepoint.md#24-referring-to-pre-registered-sitesdrives) — the bookmarks that build the SharePoint node
- [Commands § Manage Cloud Connections](../../operations/commands.md#manage-cloud-connections)
- [Folder bar](../folder_bar.md)
