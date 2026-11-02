# Bookmarks (Registered Folders) Detailed Specification

The specification of the feature that registers frequently accessed paths and lets you jump to them quickly from the address bar or a dedicated dialog.
In addition to local paths, URL-form paths such as SharePoint / OneDrive / Dropbox / Google Drive can be registered.

---

## 1. Data model

### 1.1 RegisteredFolder

The unit of a bookmark, defined in `src/domain/config.rs`:

```rust
pub struct RegisteredFolder {
    pub path: String,           // local path or cloud URL
    pub label: Option<String>,  // display label (derived from path when None)
    pub cascade: bool,          // #1359: expand as a hierarchical submenu in the cascading destination menu (default false)
    pub alias: Option<String>,  // #1461: an alias for opening by typing `/name` in the address bar and the destination dialog (none when None)
}
```

| Field | Type | Default | Saving |
| --- | --- | --- | --- |
| `path` | `String` | (required) | Always written |
| `label` | `Option<String>` | `None` | Omitted when `None` |
| `cascade` | `bool` | `false` | Omitted when `false` (`cascade = true` only when `true`) |
| `alias` | `Option<String>` | `None` | Omitted when `None` (the key itself is not written) |

- `alias` (#1461) is an alias for opening with `/alias`. For the spelling rules, the handling of
  duplicates and the resolution order (takes precedence over built-in folder names), see
  [address bar specification §12](../ui/address_bar.md#12-folder-aliases-1461).

- An entry that lacks `path` (or has only whitespace) causes **only that entry** to be discarded at load
  time (#1289). The whole config file and the other entries are not dragged along. For the details, see
  [configuration specification](configuration.md#error-handling-policy).
- `display_label()` returns `label` if there is one, otherwise the last component of `path`. When `path`
  starts with `https://` / `file://` / `archive://`, the last component is URL-decoded into a form that
  is easy for people to read (native paths are not decoded, so that a `%` in the name of an existing
  directory is not changed).

### 1.2 Persisted field

It is held in `AppConfig` as the following field and serialized into the config file (TOML):

```rust
pub registered_folders: Option<Vec<RegisteredFolder>>,
```

TOML example:

```toml
registered_folders = [
    { path = "C:\\Users\\user\\Documents", label = "Documents" },
    { path = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents", label = "Team" },
    { path = "D:\\Archive" },  # label is omitted because it is None
    { path = "D:\\Work\\docs", alias = "docs" },  # typing /docs in the address bar moves here
]
```

So that the config file does not become verbose as the number of entries grows, the entries are written
together as an array of inline tables. `config_repository` formats it with `toml_edit` when saving (it is
not the default table array `[[registered_folders]]` of `toml::to_string`). The reading side handles both
formats without distinction through serde deserialization, so a config file in the old table-array form
can also be loaded as it is.

The save location is `config.toml` in the same directory as the executable (`nextfiler.exe`). The path is
decided by `infrastructure::app_paths::config_file()` (`data_dir()` is the parent directory of
`current_exe()`), and `src/main.rs` only calls it and passes the result to `ConfigRepository`.
For the details, see [configuration specification](configuration.md).

---

## 2. RegisteredFolderManager

`src/application/registered_folder_manager.rs`. An application-layer component that manages the state of
bookmarks in a thread-safe way.

```rust
pub struct RegisteredFolderManager {
    folders: Mutex<Vec<RegisteredFolder>>,
    registered_cursor: Mutex<usize>,  // cursor position of next_registered / prev_registered (a remnant; see the table below)
    generation: AtomicU64,            // #1431: generation of the list. Advances only on a change that actually changed the contents
}
```

| Method | Role |
| --- | --- |
| `add(path)` | Adds if the same path is not registered yet (label is `None`) |
| `add_with_label(path, label)` | Adds with a label |
| `get()` | Gets the list of all bookmarks (a copy) |
| `remove(path)` | Removes the given path (does nothing if absent) |
| `rename(path, label)` | Changes the label of the given path (`None` removes it) |
| `set_alias(index, alias)` | Sets the alias (#1461) of the given index. `None` or whitespace only clears it. Rejects a spelling that cannot be used (`AliasRejection::Invalid`) and a duplicate with another row ignoring case (`Duplicate`). The same name as a built-in folder is allowed (the user definition takes precedence = overrides). Does nothing when out of range |
| `move_up(index)` / `move_down(index)` | Swaps the order up/down by one |
| `set_cascade(index, cascade) -> bool` | Sets the "expand as a hierarchical menu" flag (#1359) of the given index. Does nothing and returns `false` when out of range, `true` on success |
| `load_state(...)` | Loads the state from the settings, replacing the existing contents |
| `to_vec()` | Returns the current state as `Vec<RegisteredFolder>` (for saving the settings) |
| `generation() -> u64` | The generation of the list (#1431). Advances only for those of `add` / `add_with_label` / `remove` / `rename` / `set_cascade` / `set_alias` / `move_up` / `move_down` / `load_state` **that actually changed the contents** (re-adding the same path, removing a nonexistent path, setting the same value and the like do not advance it. Only `load_state` takes no diff and always advances it) |
| `snapshot() -> (u64, Vec<RegisteredFolder>)` | Reads the generation and the list **under the same lock**. The generation is advanced while holding the `folders` lock, so a pair of "a new list with an old generation" is never made |
| `next_registered()` / `prev_registered()` | Advances/moves back the cursor and returns the corresponding path (wraps around at the ends). `None` when there are 0 registrations. **A remnant that the current build does not use** (the only references are the tests in this file. The address bar's stepping (stops at the ends and does not wrap) is done by `AddressBarMode::RegisteredFolder` of [§ 3.1](#31-calling-from-the-address-bar) with its own `cursor`) |

---

## 3. UI and call routes

### 3.1 Calling from the address bar

`src/presentation/keyboard/handlers/address_bar.rs`. The input mode of the address bar is managed with this enum:

```rust
enum AddressBarMode {
    Normal,
    History { cursor, saved_text },           // input history
    RegisteredFolder { cursor, saved_text },  // bookmarks
}
```

| Operation | Behavior |
| --- | --- |
| ↓ (VK_DOWN) in the `Normal` state | Moves to `RegisteredFolder` mode and shows the first bookmark (does nothing when there are 0 registrations) |
| ↓ / ↑ in `RegisteredFolder` | To the next / previous bookmark. Stops at the end (does not wrap). Pressing ↑ once more at the first one returns to `Normal` |
| Enter (VK_RETURN) | Confirms the path being shown and navigates |
| Esc (VK_ESCAPE) | Restores the original text and returns to `Normal` |

> [!NOTE]
> ↑ (VK_UP) in the address bar is assigned to recalling the input history (`History`). The registered
> folders correspond to the ↓ (VK_DOWN) side. For the details, see [keyboard.md](keyboard.md).

The move-to / destination dialog (`FileOperationDialog`. [layout.md](../ui/layout.md) §4) also has the
same ↓ cycling through `DialogMode::RegisteredFolder` as above. The user's keystroke (an `EN_CHANGE` that
is not a program rewrite) returns the cycling mode to `Normal` — otherwise the confirmation would still
point at the saved text in the middle of the cycle, and the string the user typed would be discarded
(#2317).

### 3.2 Bookmarks dialog

`src/presentation/dialogs/registered_folder_dialog.rs`. An independent dialog that lists the bookmarks.

- Made of a list box + "Go" and "Close" buttons. Only when it is opened as a transfer destination
  (`Ctrl+K` / `Ctrl+M`, `action_label` is `Some`) is [Browse Tree…] (#1359) added
- Direct selection with the `1` to `9` keys; Enter or a double-click confirms
- The return value is `(Option<RegisteredFolderPick>, bool)` = (what was picked, whether anything changed).
  `RegisteredFolderPick` is `Path(String)` (a bookmark of the list) or `Cascade` ([Browse Tree…])
- The cross-jump with filtering (bookmarks, Pinned, drives, standard folders, visit history) is
  handled by `go-to-place` ([Go to Place](commands.md#go-to-place)). This dialog is kept
  for managing registrations and choosing a transfer destination

### 3.3 Transfer to a bookmark (`Ctrl+K` / `Ctrl+M`) and the cascading destination menu (#1359)

There are 2 entry points that copy / move the selected items to a bookmark, and **only how the
destination is chosen differs**.

| Command | Default key | How the destination is chosen |
| --- | --- | --- |
| `copy-to-registered` / `move-to-registered` | `Ctrl+K` / `Ctrl+M` | The dialog of 3.2 (a list) |
| `copy-to-folder-menu` / `move-to-folder-menu` | None (by name in the palette and `[keybindings]`) | The cascading destination menu (a hierarchical popup) |

[Browse Tree…] of the dialog switches to the cascading destination menu with the same targets (it closes
the dialog and then posts `ModalDialogKind::TransferCascadeMenu` again — so that the modal loop is not
nested).

Fixing the targets (what to do when the selection is empty, there are 0 registrations, or the targets'
file system cannot be found) goes through the single place `FileOperationController::registered_transfer_sources`
for both entry points, and what comes after the destination is decided (rejecting a synthetic view,
the redundancy check, submitting) goes through the single place `finish_registered_transfer`.

The shape of the cascading destination menu (`window_state/cascade_dest_menu.rs`):

- The bookmarks are listed at the root (number keys on the first 9). A bookmark with
  `cascade = true` is a submenu; the others are items that confirm on the spot.
- The first entry of a submenu is always "To this folder". Below it, the child folders are listed as
  submenus (whether one has children is not known until it is opened, so all of them get an arrow).
- The child folders are enumerated **when opened** ([lazy submenus of the popup](../ui/popup_menu.md)).
  While enumerating, "Loading…" is shown, and "To this folder" can be chosen without waiting. The
  enumeration is the same `TreeExpansionJob` as the breadcrumb flyout (#825), and the handling of hidden
  folders, the known folder names and the limit of 100 items (the count beyond it is "{count} more not
  shown") are also the same.
- When it cannot be enumerated (a cloud that is not signed in, access denied, a lost connection), "Could
  not read subfolders" is shown. It is distinguished from "No subfolders" (a place that merely could not
  be read is not falsely presented as empty).
- The file system of the child folders is resolved with the navigator of the active pane at the time of
  opening (the same as the destination file system).
- The enumeration is issued only once per folder and is not canceled when moving to another submenu (the
  result is used as it is when coming back). It is canceled when the menu is closed. A folder that could
  not be read is also not read again until that menu is closed (opening it again reads it anew).

It does not have the "files can also be chosen" and "refer to the upper hierarchy" of the DIRECTORY command of As/R.

### 3.4 Bookmarks panel of the settings dialog

`src/presentation/dialogs/settings_dialog/category/panel_bookmark.rs`. Does CRUD and reordering of the
bookmarks inside the settings dialog.

| Button | Behavior |
| --- | --- |
| Add | Picks a path with the Win32 `IFileOpenDialog` (folder selection) and adds it |
| Delete | Deletes the selected row |
| Up / Down | Swaps the order of the selected row |
| Expand as cascading menu (check box) | Toggles `cascade` of the selected row (#1359). Disabled when nothing is selected. A row that expands gets ` ▸` at the end of the list entry |
| Alias (text field) | Edits `alias` of the selected row (#1461). Disabled when nothing is selected. While typing, it only validates with `check_alias` and notifies with a balloon, and saves with `set_alias` when focus leaves and at OK. A rejected spelling is not saved and the field is returned to the saved value. A row that has one gets ` /alias` added to the list entry (before the ` ▸`) |
| Show folder bar (check box) | Not in this panel. The check box of `window.show_folder_bar` (#1431) is in the "View › Layout" panel (`panel_layout.rs`) (moved there in #2589) |

At OK, `config.registered_folders = manager.to_vec()` is reflected in the settings and saved via the settings repository.

### 3.5 Folder bar (#1431)

A permanent bar that always lines up the bookmarks in the 3rd row of the header band, one button per entry. A click moves the active pane, and dropping files copies / moves them to that folder. For the order of the buttons and the synchronization (generation matching using `generation` / `snapshot`), the change routes that call `notify_changed`, and the drop destination `DropDestination::RegisteredFolder`, see the [folder bar specification](../ui/folder_bar.md).

### 3.6 Manage Cloud Connections dialog

`src/presentation/dialogs/cloud_connections_dialog.rs`. Lists only the bookmarks whose path is a cloud
location (SharePoint / OneDrive / Google Drive / Dropbox / Box / pCloud) and adds, edits and deletes
them; it edits a copy of the list and replaces the whole list when it closes with a change. See the
[Manage Cloud Connections dialog specification](../ui/dialogs/cloud_connections.md).

---

## 4. Related documents

- [Keyboard shortcuts](keyboard.md) — key operations of the address bar
- [Folder bar](../ui/folder_bar.md) — the permanent bar of bookmarks (#1431)
- [Manage Cloud Connections dialog](../ui/dialogs/cloud_connections.md) — the cloud rows of the bookmarks
- [Address bar UI specification](../ui/address_bar.md) — the expansion rules of folder aliases (`/alias`, `/$label`, `~`, #1461) in §12
