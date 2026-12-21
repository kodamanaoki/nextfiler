# Properties / Timestamp Change Dialogs: Detailed Specification

The specification of the dialogs for showing information about the selected items, editing their attributes, and changing their timestamps.
They are controlled by `FilePropertiesController` in `src/presentation/windows/window_state/file_ops_properties.rs`.

---

## 1. The three entry points

File information, attributes, and timestamps are each split into a separate key and processing route.

| Key | Action | Route | Implementation |
| --- | --- | --- | --- |
| **I** | Show file information | `handle_show_file_properties` → `show_path_properties` → (posted) `run_shell_launch` | The **native** property sheet of the Windows shell |
| **A** | Change attributes in bulk | `handle_show_properties` | The custom `PropertyDialog` (tri-state attribute checkboxes) |
| **T** | Change timestamps in bulk | `handle_update_timestamp` | The custom `TimestampDialog` (three date-time pickers) |

When the folder tree has focus, **the same key resolves to a different command** (`Scope::Tree`).
`I` becomes `handle_show_tree_properties`, `A` becomes `handle_show_tree_attributes` (#1620), and `T` becomes
`handle_update_tree_timestamp` (#1527); in every case the target is the one node selected in the tree.

> Each key corresponds to "File operations" in [Keyboard shortcuts](../../operations/keyboard.md).

A / T in the list both target a **multiple selection** (`get_selected_file_items`; with nothing selected, the one focused row),
and the change is applied asynchronously through the JobManager and is recorded in the **unified Undo history (#541)** (#939). For an unsupported FS,
the corresponding item is disabled, and for an FS that supports none of it, a toast is shown and the dialog is not opened.

---

## 2. Showing file information (I key)

When the file system returns `as_shell_actionable()`, `show_path_properties` posts
`ShellLaunch::Properties`, and its delivery target `FileExecuteController::run_shell_launch` calls
`ShellActionFileSystem::show_properties(path, hwnd)` and shows the **standard Windows property sheet**
(the same dialog as Explorer's).

The merge point only checks the capability (the "unsupported" toast needs the window state); the shell is
called **with no borrow of `WindowState`** (#3170). The sheet is modeless and shows nothing modal on the
calling thread, but `ShellExecuteExW` dispatches the messages posted to it during the call (measured on
2026-11-21: 1,242 to 23,179 deliveries in a 7 to 67 ms call), so a posted `WM_CLOSE` would free the state
the entry point held. A launch failure is reported from the delivery target, which needs no state.

- It works only on an FS that can perform shell operations, such as the local file system
- The content and the tab layout follow the OS property sheet (General, Security, Details, and so on)

### 2.1 Launch API (`ShellExecuteEx` + IDList)

The property sheet **cannot be opened with `ShellExecuteW`** (#1514). The `properties` verb can be launched only through a context
menu handler (`IContextMenu`), and Win32 requires the item's IDList to enter that route. In a measurement in the same environment,
`ShellExecuteW(hwnd, "properties", …)` also returned
**31 (`SE_ERR_NOASSOC`)**, while `ShellExecuteEx` + `SEE_MASK_INVOKEIDLIST` succeeded all the way to showing the property
sheet.

The implementation is the single `show_properties` in `infrastructure/local_filesystem/shell_action.rs`,
and `ShellFileSystem` (shell namespaces such as the Recycle Bin) delegates to it as well.

- `fMask = SEE_MASK_INVOKEIDLIST` / `hwnd` is the calling window / `nShow = SW_SHOW`
- The item is specified not by the string in `lpFile` but by the **PIDL resolved with `SHParseDisplayName`** (`lpIDList`).
  This function receives both local real paths and the shell **parsing names**
  (`::{CLSID}\…`) held by `ShellFileSystem`, so the specification does not depend on the form of the path and one route handles both
- The PIDL is released with `CoTaskMemFree` after the call

The ordinary `execute` (run) and `edit` (edit) remain `ShellExecuteW` as before. Only the properties verb was
replaced. Only `shell_edit_tracked` (`local_filesystem/shell_action.rs`), which tracks the exit when editing a remote file (#1458),
uses `ShellExecuteExW` (`SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI`) and
returns `hProcess` so that it can wait for the editing application to exit.

### 2.2 Which FS is used (per entry point)

The FS is decided by **where the target is located** (#1123. It used to be fixed to
`services.file_system` = `LocalFileSystem` regardless of the entry point, so even for an item on a cloud service the URL / ID was passed to the local
`ShellExecuteW` and it failed). The idea is the same as the branching of Execute `X` (#857).

| Entry point | Function | How the FS is decided | Path passed |
| --- | --- | --- | --- |
| List **I** (`IDM_FILE_INFO`) | `handle_show_file_properties` | The current FS of that pane (`Pane::get_current_fs`) | `FileItem.path` |
| Tree **I** (`IDM_TREE_INFO`) | `handle_show_tree_properties` | The selected node's `VirtualPath`, resolved with `Navigator::resolve_fs` | `VirtualPath::fs_boundary_path()` |
| IPC `ShowItemProperties` | `handle_show_arg_properties` | Resolved with `virtual_path_from_arg` (#1078) and then `resolve_fs` | Same as above |

The tree can point at a node on a different FS independently of the pane's current location, so the FS is resolved from
the node's own path rather than from the active pane's FS. `Navigator` chooses the FS by the scheme alone, so the result does not change
whichever pane's router is used.

For an FS without shell capability (cloud / connection-type / inside an archive), instead of **doing nothing**, a toast
(`toast-properties-unsupported`) reports that it is unsupported, and a failure to resolve the FS (at the entry point) or to launch the
property sheet (at the delivery target) is posted to `ErrorPresenter` (a toast or a modal, depending on the severity).

---

## 3. Attribute change dialog (A key)

`PropertyDialog` in `src/presentation/dialogs/property_dialog.rs`. A custom dialog that changes the file attributes of the selected items in bulk
with **tri-state checkboxes** (`BS_AUTO3STATE`) (#939).

- The title shows the name of the target (the actual name for a single item, "N items" for several)
- The attributes that can be edited (7 checkboxes):
  - Read-only (`FILE_ATTRIBUTE_READONLY`)
  - Hidden (`FILE_ATTRIBUTE_HIDDEN`)
  - System (`FILE_ATTRIBUTE_SYSTEM`)
  - Archive (`FILE_ATTRIBUTE_ARCHIVE`)
  - Not content indexed (`FILE_ATTRIBUTE_NOT_CONTENT_INDEXED`, #1464)
  - Compressed (`FILE_ATTRIBUTE_COMPRESSED`, #1464)
  - Encrypted (`FILE_ATTRIBUTE_ENCRYPTED`, #1464)
- **Compression and encryption are mutually exclusive.** On NTFS both cannot be set at the same time, so when one is set to "set", the display of the other
  falls to "clear", and when the set is withdrawn it returns to the state before it was knocked down (if the other were left at "clear" after merely trying one, pressing
  OK would decrypt an item that is already encrypted). The result is also aligned to the same rule with `AttributeChange::exclusive()`
  (it does not rely on the linked display).
  If it were left at "leave unchanged", the new attributes of an already-encrypted item with compression added would be `C | E`, which the FS side rejects.
- The three states of each checkbox: **indeterminate (leave unchanged) / checked (set) / unchecked (clear)**.
  To suit bulk changes of a multiple selection, the initial state is indeterminate for all of them (only the attributes that were touched are changed).
- `show(target_label, font)` returns the set / clear masks (`AttributeChange { set_mask, clear_mask }`) as an
  `Option`. If every attribute is indeterminate it is empty (`is_empty()`), and in that case nothing is done.

### 3.1 Apply flow (async job, Undo support)

```text
PropertyDialog.show() fixes the set / clear masks
  → On the UI thread, compute each target's new attributes = (current attributes | set_mask) & !clear_mask (the old attributes are captured for Undo)
  → Register OperationRecord::SetAttributes in the Undo history in the Forward context
  → JobManager::request_change_attributes(entries: Vec<(path, new attributes, mask = set_mask | clear_mask)>, fs)
  → Submit ChangeAttributesJob to the Exclusive lane (with progress notification and cancellation support)
  → On the worker thread, run fs.as_writable().set_attributes_masked(...) for each entry
```

Only the local FS has attribute bits (`supports_attribute_change()` is `true` only for the local FS,
`local_filesystem.rs`), so for an FS whose `WritableFileSystem::supports_attribute_change()` is
`false` (cloud, connection-type, S3, inside an archive), a toast is shown and the dialog is not opened. Undo writes each item back to its old attributes, and
Redo writes it back to the new attributes (it involves no deletion, so even a partial failure is idempotent and safe).

**A failed item is skipped and the rest continue** (#2668). The job collects the failures per path, and if there is even one it returns
`AppError::AttributesNotChanged` (the names of the failed items + the cause of the first failure. When the causes do not agree — when the OS
codes or the paths differ — it says "the cause of the first failed item") as a modal. If there is only one target, the original error is returned
as it is without wrapping (the user already knows which item it is, and `Unsupported` stays a toast).
The Undo record, as before, covers only the items that could be applied.
Cancellation stops immediately, but if there were failures by then, the notification of the aggregate takes priority. An access denial in removing encryption
(`DecryptFileW`) becomes `AppError::DecryptKeyUnavailable` — an item
encrypted by another user has no EFS key there, and the "administrator rights" guidance of `WriteAccessDenied` does not fix it (an ACL denial also arrives with the same
code, so the wording does not assert it. On the Home development machine EFS cannot be used and this has not been measured on a real machine). The procedure that adds compression to an already-encrypted item
also decrypts it first (`plan_steps`), so this error can occur even when only compression was requested.

**What is written back is only "the bits that the operation changed"** (#1464). The job carries `(path, value, mask)`, and
the local FS rereads the actual attributes at application time and writes `(cur & !mask) | (value & mask)`. The mask is `set_mask | clear_mask` for the forward direction, and
`old attributes ^ new attributes` for Undo / Redo. Both the new attributes and the Undo record are built from the list's `FileItem`
(the value at the time of enumeration), so writing absolute values would have **a stale value roll back an attribute that was not touched** — compression and encryption
involve actual processing, so the Undo of a "set Hidden" operation would silently remove an encryption applied externally in the meantime.

**Compression and encryption are not changed by `SetFileAttributesW`** — passing both bits returns success and does nothing
(measured, #1464). The local FS's `set_attributes` (`local_filesystem::crud`) reads the current attributes, builds the steps from
the difference (`ntfs_attributes::plan_steps`), and changes compression with `FSCTL_SET_COMPRESSION` and encryption with
`EncryptFileW` / `DecryptFileW`. For a read-only item it removes `R` first and restores it at the end, and
switching to encryption does not insert a decompression (`EncryptFileW` decompresses by itself). Compression or
encryption of a folder is an attribute of the folder itself and does not recurse into what is under it (it is inherited by children created later).

- On a volume that does not support compression (FAT / exFAT / ReFS, a share that does not report compression, and so on. It is decided by the
  file system of the share, not by whether it is over SMB — the development machine's NAS `L:` does not report `FILE_FILE_COMPRESSION`), and for encryption on
  Windows Home, which has no EFS, the operation fails with
  `ERROR_INVALID_FUNCTION`(1) / `ERROR_NOT_SUPPORTED`(50) and appears in the job's failure as `AppError::Unsupported`.
  **The dialog does not query the capability of the volume** — over SMB it can stall the UI thread for
  tens of seconds, and the encryption flag of `GetVolumeInformationW` is set even on Home (measured), so it cannot be used to judge.
- **Do not treat the success of the API alone as completion.** `EncryptFileW` returns success for a folder that contains a read-only child
  without encrypting it (official specification. `DecryptFileW` has a condition of the same shape), so after changing C / E, reread the actual attributes
  and, if they differ from the request, restore the original and make it `Unsupported` (if it were treated as success, the job would record it in the history as applied).
- An item that stopped midway is restored to its original attributes by rereading the actual attributes (best-effort). The procedure that adds
  compression to an already-encrypted item is "decrypt → compress", and on a volume that cannot compress, only the decryption completes and then it stops. The job does not count
  this item as applied and it is not put on Undo, so if it is not restored it remains in plaintext.
- **Known limitation**: both the new attributes and the Undo record are built from the list's values. If compression is added to an item that was
  encrypted externally after the list was taken, the forward direction decrypts and then compresses (by the exclusive mask), but the old value in the record has no encryption, so Undo
  only decompresses and the encryption is not restored.
- Compression and encryption of a link (reparse point) are refused (`Unsupported`). Both APIs open the entity the link points to,
  which conflicts with the policy of targeting the link itself (#1402) and would change an item other than the one shown in the list.

On cancellation midway or a partial failure, the job carries "the paths that could actually be applied" in the completion notification, and only that
subset is pushed onto the history as one operation (`ForwardBulkChange`). Items that were not applied are not
targets of Undo/Redo. See [Undo/Redo](../../../architecture/undo_redo.md) for details.

### 3.2 How the target is decided (list and tree)

Only the part that decides the target and the FS differs per entry point, and from there on (capability query, dialog, job submission, Undo
registration) everything merges into `apply_attribute_change` (#1620. The same form as the timestamp side's [§4.2](#42-how-the-target-is-decided-list-and-tree),
and `tree_target`, which rejects pseudo nodes, is shared as well).

**The merge point performs the capability query and the fixing of the target there, and posts the dialog to open it** (#1940).
`apply_attribute_change` holds `&mut WindowState`, and `run_modal_loop` would overlap that borrow.
Showing the dialog, submitting the job, and registering Undo belong to the delivery target `open_attribute_change` (which does not
take `&mut WindowState` as an argument).

| Entry point | Target | FS |
| --- | --- | --- |
| List (`IDM_FILE_PROPERTIES`) | The selected items (the focused row if nothing is selected). `..` is excluded | The current FS of the active pane |
| Tree (`IDM_TREE_ATTRIBUTES`) | The one selected node | Resolved from the node's `VirtualPath` (#1123) |

On the tree side, the target path and the FS are derived **from the same `VirtualPath`**. What is passed to the FS is `fs_boundary_path()`
(#1545 / #963 / #870). Section headings and cloud pseudo roots have no real entity, so they are dropped before the
capability query and a warning toast is shown.

**The root of a real drive (`C:\`) is also out of scope** and is returned with the same warning toast (#1620). The pseudo-root check
lets it through (it is an existing local path), so this entry point rejects it separately. There are two reasons, and
both are based on measurement:

- The old attributes cannot be obtained. The implementation of `get_item` is a single `FindFirstFileW`, and by Win32's specification a root
  directory cannot be searched (`FindFirstFileW(r"C:\")` gives `ERROR_FILE_NOT_FOUND`). The tree lists
  the nodes of real drives, so this route, on which the only supplier of old attributes drops out, is blocked at the entry.
- Even if it could be written, it is not allowed to be written. `GetFileAttributesW(r"C:\")` returns `0x16` (`HIDDEN | SYSTEM | DIRECTORY`).
  Letting this be edited would rewrite the drive's own hidden / system attributes, which goes against the policy that "a drive's
  real attributes are not passed through" (#1571).

It is returned with an unsupported toast rather than an error notification because this is not a failure but a target that is out of scope by specification.

**The tree entry rereads the old attributes from the FS.** The dialog does not take the current attributes as its initial values (the initial state of the three states is
always "leave unchanged"), so `get_item` is called only for Undo's `old_attributes`, and only the supporting FS
(= the local one) is queried. If the retrieval fails, it notifies and does not open the dialog — the tree has no
`FileItem`, and this is the only supplier of old attributes. If it went on with 0 pushed, `is_undoable` (#1621. Because the bit set has no value that means "empty"),
which does not look at the old value on the attribute side, would judge it reversible and `Z` would **write back a clearing of all attributes**. Unlike the "silent no-op"
on the timestamp side, it becomes active destruction.

---

## 4. Timestamp change dialog (T key)

`TimestampDialog` in `src/presentation/dialogs/timestamp_dialog.rs`. A custom dialog that edits the three date-times, created / modified / accessed,
**individually** (#939). There are two modes for deciding the date-time, **absolute specification** and **relative shift**,
chosen with the radio buttons at the top (#1465. [§4.4](#44-relative-shift-clock-skew-correction)).

- Three rows. Each row = a "Change" checkbox + a `DateTimeField`
  - `DateTimeField` (`components/date_time_field.rs`) is a self-drawn date-time input field (#996).
    It holds the value, the format, and the selected field by itself, and takes its colors from the palette of `dialog_theme`, so
    it follows the dark theme (Win32 `SysDateTimePick32` has no `DarkMode_*` theme class, and neither
    `WM_CTLCOLOR*` nor `NM_CUSTOMDRAW` could be used, so it could not be darkened)
  - The format is `"yyyy-MM-dd HH:mm:ss"`. ←→ move between fields, ↑↓ / the wheel / the spin button at the right end increase and decrease,
    digit keys enter directly (when the digits fill up, it advances to the next field), and Home/End give the lower / upper limit.
    TAB, ENTER, and ESC are passed to the dialog manager
  - Moving the year or month rounds the day to the end of the month (3/31 → 4/30, 2/29 in a leap year → 2/28)
  - Only the checked rows are applied. The input field is enabled only while checked (a relative shift does not
    specify the date-time itself, so while the mode is "Shift by", a row is **disabled even when checked**)
  - A date-time that cannot be set is refused when OK is pressed: a message is shown, the focus moves to that field, and
    **the dialog is not closed** (#3453). It is either earlier than 1601-01-01 00:00 UTC (the field accepts the year 1601,
    whose first hours in a time zone ahead of UTC are still 1600 in UTC) or a wall-clock time skipped by daylight saving time.
    A wall-clock time that occurs twice takes the earlier instant, as a relative shift does
- The initial values are the date-times of the focused item (the modified time is `last_modified`, and the created / accessed times are read with
  `read_timestamps` only on an FS that supports all three. If they cannot be obtained, the current time).
  A value whose local year is outside 1601 to 9999 shows the first or last instant the field can show
  (1601-01-01 00:00:00 / 9999-12-31 23:59:59) as a whole, not just a clamped year (#3462): in a time zone behind UTC the
  first hours of 1601 UTC are 1600-12-31 locally, and clamping only the year showed 1601-12-31
- `show(initial, support, font)` returns a `TimestampChangeSpec` as an `Option`. For absolute specification,
  `Absolute` (a `FileTimestamps` that is "`Some` only for the checked kinds"); for relative shift,
  `Relative` (the set of checked kinds, `TimestampKinds`, and the shift amount, `TimestampShift`)

### 4.1 Apply flow (async job, Undo support)

```text
TimestampDialog.show() fixes how to change (TimestampChangeSpec)
  → Capture the old date-times (only the kinds to be changed) with read_timestamps / last_modified (for Undo)
  → Decide the new date-times (absolute specification: that value; relative shift: "that item's old date-time + the shift amount")
  → Register OperationRecord::UpdateTimestamps in the Undo history in the Forward context
  → JobManager::request_update_timestamps(entries: Vec<(path, FileTimestamps)>, fs, hwnd)
  → Submit UpdateTimestampsJob to the Exclusive lane (with progress notification and cancellation support)
  → On the worker thread, run fs.as_writable().update_timestamps(...) for each entry
```

What comes before opening the dialog (the capability query and deciding the target) and the expansion and submission after confirmation are split into
`apply_timestamp_change` / `submit_timestamp_change`. **What the mode splits is only how the
new date-time is made**; capturing the old date-times, registering the history, and submitting the job go through the same route in both.

If all three kinds are unchecked (= no change), nothing is done and it returns early. With a relative shift, the same applies when **the shift amount is 0**.
Undo writes back each item's old date-times (only the kinds that were changed), and Redo writes back the new date-times. Even for a relative shift, what is
recorded is the old and new date-times as absolute values, so the form of Undo / Redo does not vary with the mode.

**A failed item is skipped and the rest continue** (#2672). The job collects the failures per path, and if there is even one it returns
`AppError::TimestampsNotChanged` (the names of the failed items + the cause of the first failure. When the causes do not agree, it says "the cause of the first failed
item") as a modal. If there is only one target, the original error is returned as it is without wrapping.
The Undo record covers only the items that could be applied. When canceled, it does not go on to the next item (the one being processed does not stop), but
if there were failures by then, the notification of the aggregate takes priority. If the connection itself is lost (`is_connection_lost`), the rest are not tried and
are included in the items that could not be changed (if it continued, every remaining item would try to reconnect and reauthenticate one by one).
The name is the display name that the submitting side carries (because for a cloud flat-ID path `file_name` becomes the ID).

**An operation that includes an item whose old date-times could not be captured leaves a record but cannot be undone** (#1621). Undo writes the old date-times back as absolute values,
so if the old value of a changed kind is missing, that kind stays as it is, and if all three are missing it becomes a no-op that is treated as success
(= it looks "undone" but the values do not return). Except for an FS that implements `read_timestamps` (the local one, and ZIP archives [#1477. `archive_filesystem/writable.rs`]),
`FileItem.last_modified` is the only supplier of old values, so it can be empty for an item for which Google Drive does not return `modifiedTime`.
If even one is missing, the whole operation is made impossible, and `Z` returns "The last operation cannot be undone". The tree entry, which has one target, does not start the operation at the point where the old date-times
cannot be obtained (#1527). The attribute side does not place the same judgment because the old value is always a measured value (from enumeration / the `dwFileAttributes` of `get_item`,
and even if all attributes are cleared it is `FILE_ATTRIBUTE_NORMAL`)
— it presupposes that no route is created that cannot obtain a measured value, and the tree entry also does not start if the retrieval fails ([§3.2](#32-how-the-target-is-decided-list-and-tree)). See
[Undo/Redo](../../../architecture/undo_redo.md) for details.

For a reparse point (a junction / a symbolic link), the date-times of **the link itself** are read and written.
The guard is on the `local_filesystem::crud` side (`FILE_FLAG_OPEN_REPARSE_POINT`, #1402), so it works
even when entry points increase.

### 4.2 How the target is decided (list and tree)

Only the part that decides the target and the FS differs per entry point, and from there on (capability query, dialog, job submission, Undo
registration) everything merges into `apply_timestamp_change` (#1527). As with the attribute side's [§3.2](#32-how-the-target-is-decided-list-and-tree),
**the merge point goes only as far as the capability query and the fixing of the target**, and from the dialog on it belongs to the posting target `open_timestamp_change`
(#1940).

| Entry point | Target | FS |
| --- | --- | --- |
| List (`IDM_FILE_TIMESTAMP`) | The selected items (the focused row if nothing is selected). `..` is excluded | The current FS of the active pane |
| Tree (`IDM_TREE_TIMESTAMP`) | The one selected node | Resolved from the node's `VirtualPath` (#1123) |

On the tree side, the target path and the FS are derived **from the same `VirtualPath`**. What is passed to the FS is `fs_boundary_path()`, and
passing `to_path_buf()`, which is for display and logs (the canonical URL for connection-type, `archive.zip\internal-path` for archives),
would be the mix-up of #870 (#1545 / #963). Section headings and cloud pseudo roots have no real entity, so they are dropped before the
capability query and a warning toast is shown.

### 4.3 FileSystem support (capability query)

The capability query of `WritableFileSystem` controls which fields of the dialog are active (#939):

| File system | `timestamp_change_support()` | Implementation |
| --- | --- | --- |
| Local | `All` (created / modified / accessed) | `CreateFileW` + `SetFileTime` (`local_filesystem/crud.rs`) |
| Google Drive | `ModifiedOnly` (modified time only) | `PATCH /files/{id}` `{ "modifiedTime": ... }` |
| Box | `ModifiedOnly` (modified time only) | `PUT /files\|folders/{id}` `{ "content_modified_at": ... }` (#1847. Only `web_link` is `Unsupported`) |
| pCloud | `ModifiedOnly` (modified time only) | `copyfile` onto itself (`fileid` / `tofolderid=<parent>` / `toname=<its own name>` / `mtime`. `noover` is not added. The created time from `stat` is passed again as `ctime` to keep the created time. The fileid does not change. #2534, [pCloud specification](../../filesystem/pcloud.md)) |
| SFTP | `ModifiedOnly` (modified time only) | `SSH_FXP_SETSTAT` (#1828) |
| FTP / FTPS | `ModifiedOnly` (modified time only) | `MFMT` (#1828. It is an **optional extension**, so see below) |
| inside a ZIP archive | `ModifiedOnly` (modified time only) | Rewrites the modified time of the archive's entry (the DOS date-time; the extended timestamp and NTFS times fields are dropped) (`archive_filesystem/writable.rs`, #1477. Only a ZIP that is a physical archive is writable) |
| OneDrive / SharePoint / Dropbox / WebDAV / S3 / Seafile / MEGA / WPD | `None` (not supported) | All date-time fields of the dialog are disabled |

**On the document side, this table is the only list that sets FS names against declarations** (#1862). Other sections and other
documents link here without listing the names again. Twice in a row, with #1828 (SFTP / FTP) and #1847 (Box), the
scattered copies were the ones left behind — only the sections the author touched were updated, and the distant copies went on saying the opposite of the
implementation. `tests/timestamp_support_doc_test.rs` measures from the declaration side and checks that this table agrees with the implementation.

The declaration of the connection types (SFTP / FTP) is held **per protocol** (`ConnectionProvider::timestamp_change_support()`.
The common `ConnectionFileSystem` passes it straight through). This is because the mechanisms differ and the common layer cannot decide uniformly.

- **SFTP** … `SSH_FXP_SETSTAT`. It works on both files and folders. The protocol's attributes hold only the modified time and
  the access time (there is no created time), hence `ModifiedOnly`. The `ACMODTIME` flag is specified to
  **send both as a pair**, so even when changing only the modified time, the current access time is read and packed in again
  (omitting it writes 1970-01-01). The date-time is 32-bit unsigned seconds, so anything before 1970 and
  from 2106 onward is made an **error before sending** (rounding would put in a different date-time).
  The following two are made to **fail without sending** — because the promise of changing only the modified time cannot be kept:
  - **A symbolic link, and an item whose kind cannot be determined**. v3 has no `lsetstat` and `SETSTAT` follows
    the link, so sending would change the date-times of **the entity the link points to**, not of the link
    (which goes against the convention that [a reparse point is the link itself](#4-timestamp-change-dialog-t-key)).
    The kind bits are in `permissions`, so **on a server that does not return them it cannot be
    determined whether it is a link**. What cannot be asserted to be "not a link" is not sent.
  - **An item for which the server returns no date-times**. The current access time cannot be packed in again, and sending would
    crush it to 1970-01-01. `ACMODTIME` is one bit, so when it drops, the two drop together.
- **FTP / FTPS** … `MFMT` (`YYYYMMDDHHMMSS` in UTC). It is an **extension that is optional for the server**, and a server that does not support it
  returns 500 / 502 (this is reported as `Unsupported`). Even among servers that support it, some
  refuse folders. Since it is "not known until it is sent", the capability declaration does not close it off and it is treated as a failure.
- **WebDAV** … `getlastmodified` is a protected property (RFC 4918 §15.7) and cannot be rewritten, so it is `None`.

**Dates the destination cannot hold are refused, never replaced** (#3457). A write that turns the date into another one and
reports success leaves the user believing the change was made:

- **Local** … a FILETIME holds every date from 1601-01-01 UTC, so a date before 1970 is written (the conversion used to
  refuse it, and the refused time was dropped: `SetFileTime` changed nothing and the change reported success). The very
  first instant, 1601-01-01 00:00:00.0000000 UTC, is refused: `SetFileTime` reads a FILETIME of 0 as "unchanged".
- **Google Drive / Box** … a date before 1970 is sent as that date (it used to be sent as 1970-01-01), and read back as
  that date (it used to read as 1970-01-01, which Undo then wrote back as the old value). Whether the
  servers accept it has not been measured with a real account; a refusal by the server is reported as a failure. The
  time in the response is not compared with the one sent, so a server that accepted the request and stored another
  date would still be reported as a success.
- **pCloud** … a date before 1970 is refused before sending (its `mtime` is counted in seconds from 1970).
- **Inside a ZIP archive** … the rewrite stores only the DOS date-time (it drops the extended timestamp and NTFS times fields), which
  runs from 1980 to 2107 in local time. A time outside is refused for an entry already in the archive (it used to be
  stored as 1980-01-01). A file a transfer is adding is not failed for its time and keeps the fallback date, as before.

On an FS below `All`, the unsupported date-time fields (created / accessed) are disabled, and on an FS with `None`, the T key shows a
toast and does not open the dialog. Reading the created / modified / accessed times (initial values, Undo old values) is done with
`WritableFileSystem::read_timestamps()` (for the local FS, `std::fs::symlink_metadata(resolved_item_path(path))`,
`local_filesystem/crud.rs`).

### 4.4 Relative shift (clock-skew correction)

A specification that **shifts by a fixed amount relative to the original date-time**, as for the clock skew of a digital camera (#1465). With the radio buttons at the top,
you choose "Set to" (the absolute specification as before, the default) or "Shift by". The amount to shift is
one value shared by the three kinds, and **which date-times are shifted is decided by the checkboxes as before**.

The interpretation and application of the syntax belong only to `TimestampShift` in `src/domain/timestamp_shift.rs`.

```text
[±]Y:M:D [±]H:M:S    2 groups = date part + time part
[±]H:M:S             1 group  = time part only
```

- The sign attaches **per group** and, if omitted, is `+`. Each group always has 3 elements, and an abbreviated form such as `1:30` is not read
  (whichever way it is resolved, "1 minute 30 seconds" or "1 hour 30 minutes", half of the users would silently shift by a different amount)
- A single group is read as the time part because what one wants to shift for clock-skew correction is almost always hours, minutes, and seconds, and it also matches Directory Opus's
  Time Shifting (`+1:30:00` = advance by 1 hour 30 minutes, `-0:0:1 0:0:0` = go back 1 day)
- Years, months, and days are **calendar addition**, and hours, minutes, and seconds are **absolute-time addition**. If the destination of moving the year or month has no such day,
  it is rounded to the end of the month (the same convention as the up / down keys of `DateTimeField`). "Go back 1 day" is the same time on the previous day, not 24 hours
- In regions with daylight saving time, **the wall clock is consulted only when a calendar component is actually moved**. If it lands in the hour that occurs twice,
  the earlier one is taken, and if it lands in the hour that does not exist, that item is removed. A shift whose year, month, and day are 0
  (a specification of the time part only) uses the original instant as the base as it is — if it were solved again, an instant that was in the second half of the hour that occurs twice
  would be wound back by 1 hour into the first half, and "advance by 30 minutes" would become "go back 30 minutes". On the development machine's time zone (Japan)
  there is no daylight saving time and this branch is not taken, so it is tested by injecting a verification time zone through a type
- The initial value of the input field, `0:0:0 0:0:0`, **doubles as a sample of the format**. If OK is pressed with a spelling that cannot be read, a message is
  shown and **the dialog is not closed** (if no kind is checked, pressing does nothing, so
  the spelling is not read)

**An item whose original date-time cannot be obtained is removed from the target as a whole item, and the count is reported with a toast.** There are
two conditions for removal, and both are judged by "even one of the kinds to be changed" ([§4.1](#41-apply-flow-async-job-undo-support)'s
`submit_timestamp_change`):

- There is no old date-time. Except for an FS that implements `read_timestamps` (local, ZIP archive), `FileItem.last_modified` is
  the only supplier, and it is empty for an item for which Google Drive does not return `modifiedTime`
- The result of the shift is outside the representable range (from 1601-01-01 00:00 **UTC** and the local year 1601, whichever is
  later, to the end of the year 9999; in a time zone ahead of UTC the first hours of the local 1601 are outside, and behind UTC the
  last hours of the local 1600 are, #3453). Even if it could be written, it could not be displayed or edited in the date-time picker, and
  it could not be touched until it is undone

Dropping **per item** rather than per kind is to avoid silently leaving a half-done
result such as "only the created time shifted and the modified time unchanged" (the same shape as the silent no-op that #1621 disliked). On the other hand, unlike the tree entry (#1527),
it does not "refuse to start if even one is missing" — the list entry has multiple targets, so stopping and
dragging down even the items whose old date-times could be obtained would go too far. It is the same apportioning as the reversibility judgment (#1621), which makes the whole operation impossible while leaving the record.

---

## 5. Related documents

- [Keyboard shortcuts](../../operations/keyboard.md)
- [File operation jobs](../../../architecture/file_operation_jobs.md) — the execution model of `UpdateTimestampsJob`
- [Progress dialog](progress.md)
