# WPD (MTP/PTP Device) Access: Detailed Specification

The detailed specification of NextFiler's access to smartphones and digital cameras (MTP/PTP) connected over USB (#1401).
The implementation is `src/infrastructure/wpd_filesystem.rs` and `wpd_filesystem/`; the "Devices" section is
`src/infrastructure/devices_root_filesystem.rs`.

> [!IMPORTANT]
> WPD differs from the other connection file systems (SFTP / FTP) in the following ways.
>
> 1. **There is no saved connection and no credentials.** The OS enumerates a device as long as it is connected, so every resolution enumerates and looks the device up by name.
> 2. **Objects are addressed by ID, not by path.** Resolving from a name is an enumeration one level at a time, and a round trip to the device is expensive, so the results are cached ([§4](#4-resolving-a-path-to-an-object-id)).
> 3. **There is no operation that "replaces the contents of an existing object".** An overwrite renames the old object to an aside name, writes, and deletes the aside object once the write is committed ([§5](#5-writing-and-overwriting)).

The behavior of real hardware (an actual device) is outside the automated tests and is checked by hand ([§9](#9-tests)).

---

## 1. Placement

It does not go through the shell namespace (the device that appears under Explorer's "This PC"). `ShellFileSystem` has no route for reading and writing contents from a shell item,
and the MTP parsing name (`\\?\usb#…`) contains `\`, which also breaks the parent computation, so the WPD COM API is called directly.

It sits on connection file system base ③ (`ConnectionFileSystem<P>` + `ConnectionProvider`, [summary of the base](../../development/filesystem_requirements.md)).

| Type | Location | Purpose |
| --- | --- | --- |
| `WpdProvider` | `wpd_filesystem/provider.rs` | The `ConnectionProvider` implementation. One provider = one device (PnP ID). Holds the path -> ID cache (`ObjectIdCache`) |
| `WpdSession` | `wpd_filesystem/com.rs` | The COM operations for one opened device. COM types do not leave this file |
| `ObjectIdCache` / `ObjectSource` | `wpd_filesystem/object_tree.rs` | Resolution and caching of an in-device path -> object ID. Does not touch COM; enumeration goes through `ObjectSource` |
| `WpdReader` / `WpdWriter` | `wpd_filesystem/transfer.rs` | The `Read` / `Write` bridge for transfer streams |
| `WpdDevices` / `connected_devices` / `assign_names` | `wpd_filesystem/devices.rs` | Enumeration and naming of the connected devices, and resolution of `wpd://` |
| `build_devices_children` | `devices_root_filesystem.rs` | The children of the "Devices" section (`devices://`) |

---

## 2. URL and device names

```
wpd://<device name>/<storage>/<folder>/…
```

`VirtualPath::Wpd { device, path }`. `device` is the host part of the URL, and `path` is the in-device path (always starts with `/`, `/`-separated, and the root is `/`).

- There is no port and no authentication, so it does not go into the connection family `RemoteFamily` and is **not put in `REMOTE_SCHEMES`**. The parser (`parse_wpd`) treats it as a prefix of its own.
  The spelling of the scheme name is case-insensitive.
- `wpd://dev` and `wpd://dev/` are both the device root. A `wpd://` with an empty device name is left to the other branches as an invalid URL.
- The device name and each segment of the path are percent-encoded when written out and decoded when parsed (they may contain spaces, Japanese characters, and parentheses).
- Device names are matched **ignoring case** (both the equality comparison of `VirtualPath` and `WpdDevices::resolve` ignore ASCII case).
- The parent of the root (`/`) is `devices://` (the "Devices" section heading). The display name of the root `/` is the device name; for anything else it is the last segment.

### 2.1 How devices are named

The host part of the URL uses a name meant for the user (the **friendly name** the OS returns), because it is readable and typeable in the address bar and stays as it is in the history.
`assign_names` names the enumeration result.

- The order is **by PnP ID**. The PnP ID contains the device's serial number, so as long as the same two devices stay connected, the same name goes to the same one even after unplugging and replugging.
- A name is decided by **the set of devices connected at that moment**. When a device of the same name is added or removed later, the names of the existing devices change, and a `wpd://name/…` in an open tab or in the history may point to a different device. `WpdDevices::resolve` rebuilds the `ConnectionFileSystem` of a device whose name changed (reusing the FS of the old name would make every row of a listing claim the old name, that is, a location on a different device).
- `/` and `\` in a name become `_` (they would be read as path separators). Leading and trailing whitespace is dropped. A name that becomes empty is `Device`.
- When the same name (case-insensitive) repeats, the second and later devices get ` (2)`, ` (3)` … appended. If a numbered name collides with the real name of another device, the numbering moves on to the next number.

---

## 3. The "Devices" section (`devices://`)

The tree heading "Devices" (displayed right after WSL). The implementation is one section descriptor (`scheme_registry`), and `SectionRootFileSystem` uses `build_devices_children` as the supplier of its children.

- The children are the connected devices, and the destination is the canonical URL `wpd://<device name>/` (`FileItem::path` is the complete location as it is).
- **The heading exists only while a device is connected** (#3323), like WSL and synced folders, which do not appear when nothing applies. Plugging the first device in inserts it and unplugging the last one removes it (§3.1). `devices://` itself still opens with 0 devices (typed in the address bar or reached from the history); the listing is just empty.
- A section hidden in settings (#2999) never appears, but the enumeration still runs at startup as the origin of the plug/unplug diff.
- Enumeration (`connected_devices`) only reads the OS's PnP list and does not communicate with the device, so it can be called from the UI thread. A failure is logged and an empty result is returned.
- **The tree's children** start from the enumeration at startup (`build_tree_roots`) and are attached and detached by diff at every plug and unplug (§3.1). **The listing (opening `devices://`) enumerates every time.**
- The ancestor chain connects as `devices://` -> `wpd://dev/` -> … just by following `parent()`.
- **A device and the folders on it expand in the tree** (#3326). `TreeController::load_tree_children` resolves the device's FS with `WpdDevices::resolve` (the same holder as `WpdSchemeProvider`) and lists the in-device path; the children, which the FS returns as in-device paths (`/DCIM`), are registered by joining their names onto the parent (`wpd://dev/DCIM`). When the device is not connected nothing is submitted, and when the listing fails (busy, "Allow access" not yet given, unplugged midway) the failure is not applied as "no children"; either way the node stays unloaded and is read again when it is collapsed and expanded. A device root whose enumeration returns no storage at all (a device that has not made its storage available — a locked phone, for example, or a PTP camera with no card, §7) is treated the same way: `device_root_children` reports it as an error (`DeviceStorageUnavailable`, #3341) before the visibility filter, so the node stays unloaded and, once the storage is available, collapsing and expanding the device lists it again. Storages that exist but are all hidden by a pattern are an ordinary empty result and are applied. F5 in the list does not help here — it re-lists only the list, not the tree.

### 3.1 Automatic reflection of plugging and unplugging (#2758)

- Each window registers for arrival and removal of the `GUID_DEVINTERFACE_WPD` interface with `RegisterDeviceNotificationW` (registered at `WM_CREATE`, unregistered at `WM_DESTROY`).
  Of `DBT_DEVICEARRIVAL` / `DBT_DEVICEREMOVECOMPLETE` in `WM_DEVICECHANGE`, only the WPD interface notifications are picked up (`wpd_device_controller.rs`).
- On a notification, the previous enumeration and the current one are matched **by PnP ID** (`diff_device_snapshots`). The differences are of three kinds: "gone", "name shifted" (the ` (2)` is reassigned when devices of the same name are added or removed), and "added". It does not communicate with the device; it only reads the OS's PnP list.
- The children of "Devices" in the tree are attached and detached by the diff (`TreeController::refresh_devices_section`). The nodes of devices that did not change are not rebuilt, so expansion is not collapsed. The order is by PnP ID.
- **0 -> N** inserts the heading just before Network, with the devices under it; **N -> 0** removes the heading. The rest of the tree is not rebuilt (`TreeViewOperation::insert_root` / `remove_root`), so other sections keep their expansion. A selection on or under the removed heading is cleared (the nearest-visible-ancestor rule; a heading has none).
- The heading comes back in its previous collapsed state: the state is recorded when it is removed (`TreeViewState::devices_collapsed`, seeded at startup from `window.collapsed_tree_sections`), and saving while it is absent keeps the collapsed entry.
- How tabs are handled:

| Situation | Active tab | Background tab |
| --- | --- | --- |
| Showing `devices://` | Reload | Leave alone (re-enumerated when switched to) |
| Showing a device that was unplugged | Reload. `AppError::DeviceNotConnected` (a toast, handled the same as F5) | Leave alone (re-enumerated when switched to) |
| The device that was showing came back | Reload (the contents of the returned device appear) | Leave alone |
| Showing a device whose name shifted | Follows the device: rewrites the URL to the same place under the new name and navigates | Resets the URL to the new name without enumerating |

- Which device a tab is showing is decided not by the name in the URL but by **the PnP ID of the FS the tab holds** (`WpdDevices::device_id_of`). The tab of an unplugged device stays with its URL unchanged, and in the meantime another device can take over the same name.
  Even if another device connects under the same name, that tab is not reloaded (it is not the tab's device). Only a tab whose device cannot be told from its FS (one that could not be resolved when restored at startup) is matched by name.
- If the enumeration fails, nothing is done (the previous enumeration is kept too). Reading a failure as 0 devices would treat every device as "gone".
- If the active tab is in the middle of enumerating a listing, the reload is held back instead of discarded, and is run after that enumeration ends (whether it succeeded or not) (`WpdDeviceController::resume_deferred`). If a device is replugged right after being unplugged, the reload caused by its return would overlap the earlier enumeration. The enumeration in progress may be the user's own navigation, so it is not replaced.
- Out of scope: tabs of search results based at `wpd://`, discarding the connection pool of an unplugged device, and the URLs in the history (back / forward). Going back through the history after a name has shifted goes to the device that now holds that name.

---

## 4. Resolving a path to an object ID

A WPD object is addressed by an opaque ID derived from the MTP object handle. To look `/Internal shared storage/DCIM` up as an ID, the children are enumerated
one level at a time from the root (ID `DEVICE`) and matched by name. `ObjectIdCache` (`object_tree.rs`) holds this rule.

| Rule | Content |
| --- | --- |
| Directly under the root | Shows only functional objects (storages). A storage can be descended into as a folder |
| Longest prefix | Only what follows the longest prefix present in the cache is looked up by enumeration |
| Absence in an enumerated folder | A name that is not in a folder whose children were all enumerated and recorded is `PathNotFound` without enumerating again. This is so that every time a copy writes a new name, the destination (thousands of entries for DCIM) is not looked up again |
| A root with no storage | When the device root enumerates **no storage at all**, a path below it is `DeviceStorageUnavailable` (§7), not `PathNotFound`, and the empty root is never marked "enumerated" (it is enumerated again on every lookup) (#3341). A name that is absent while a storage is visible stays `PathNotFound` |
| `list_dir` | **Always enumerates again** and replaces the record (a child that existed last time and is gone now is dropped together with everything under it). Changes on the device side show up on a reload of the listing |
| Stale ID | If, partway through a resolution, a child of a cache-derived ID cannot be looked up, everything under that prefix is dropped and the lookup is redone from the root exactly once. If an ID that has been fully resolved was stale, `with_object` sees `PathNotFound` and redoes the lookup exactly once (the writes `open_write`, `create_file` and `create_dir` instead confirm every recorded level before writing, see "Renamed folders"). An operation that failed because of absence has not done anything, so it may be repeated even for writes. A folder deleted elsewhere (on the device, or through another session) answers its cached ID with `0x80042009`; mapped to `PathNotFound` it takes the same lookup again, so F5 on that folder ends in `PathNotFound` and the existence check (#1310) moves the tab to the parent; a root with no storage still ends in `DeviceStorageUnavailable` through the same lookup (#3341) |
| Reopening | `connect` (when the device is opened) **drops every record**. MTP object handles are not guaranteed to survive across sessions (Android reassigns them on every connection), and an ID from before an unplug and replug may point to a different object that does exist — in that case the operation succeeds, and the `PathNotFound` signal for redoing the lookup never comes. An unplug and replug turns the old session into a disconnection error and the pool reopens it, so it always passes through here |
| Renamed folders | An ID survives a rename, so no lookup fails when another PC-side client renames a folder and makes a new one under its name (#3350). A write (`open_write`, `create_file`, `create_dir`) therefore confirms each recorded level, the storage included (its ID can change when a card is taken out and put back), with one property read (`ObjectIdCache::resolve_current`): the name equals the path segment and the parent ID equals the recorded ID of the level above (the storage's parent, the device, is not recorded, so the storage is checked by name). From the first mismatch or `PathNotFound` that level and below are dropped and looked up again by enumeration; any other read error is returned and nothing is written. An absence answered from the record (a folder renamed away and back) is rechecked by enumerating the recorded prefix once, for an intermediate folder and for the final name of `create_dir`, but not for the final name of a file write (a copy of many names into a large folder must not enumerate it per file). A write of unknown size looks its destination up when the data is sent, not at open, and sets the object aside then; when the name was free at open (no overwrite confirmed) and that lookup finds an object under it, the write stops with `AlreadyExists` instead of replacing the object. The lookup keeps the record's answer for the final name of a file write (see above), so an object made under the name after the parent was enumerated is found only once the record knows it (the listing reloaded, or another write that enumerated the folder). Measured on A208SH: `WPD_OBJECT_PARENT_ID` gives the storage's ID for a folder right under it and the folder's ID below that; one read takes about 0.1–0.4 ms, and 40 writes of 1 KB at depth 3 took 55 ms (median) with the check against 54 ms without, overwrites 155 ms against 154 ms. A rename made on the phone itself is not visible over MTP until the cable is replugged (measured on A208SH) |
| Create, rename, delete | Right after a create or rename, one entry is recorded; a delete or the source of a rename is dropped together with everything under it |
| Separators | `/` and `\` are accepted as separators, and empty elements are discarded |

The name is the object's `WPD_OBJECT_ORIGINAL_FILE_NAME` (the real name). A storage (a functional object) has only `WPD_OBJECT_NAME`, so it falls back to that,
and if neither exists, the ID is the name. The size is only for files, and the date is `WPD_OBJECT_DATE_MODIFIED` (the device's local time converted to UTC; 0 means "no value").

`stat` of the device root `/` returns a directory without communicating with the device.

---

## 5. Writing and overwriting

`open_write` returns a `WpdWriter`.

- If there is a `size_hint`, creation starts with that length and the data is written directly to the device. Writing more than declared is `InvalidInput`, and trying to commit having written less is `UnexpectedEof` (it is not committed).
- When there is no `size_hint` (the export route), the data is **accumulated in a temporary file**, the length is fixed at the time of `flush`, and then it is sent.
- **It is committed by `flush`** (`Commit`). The common layer always calls `flush` after a transfer, so an error on the device side is returned there.
  **If it is dropped without `flush`, it is discarded instead of committed** (cancel or failure partway; no half-made object is left. This is the opposite of FTP's `FtpWriter`, which also tries to commit on drop).
- Cancellation (`cancellation_token`) aborts with `ErrorKind::Other` (it does not use `Interrupted`, which `write_all` retries).
- An overwrite **renames the old object to an aside name (`aside_name`: `<name>.nextfiler-<PID>.bak`), writes under the real name, and deletes the aside object once committed** (`Replacement::Aside`). Some devices do not let you create an object of the same name in the same folder (measured on the real device A208SH = Android's MTP: starting to create under the same name made the write get refused with `E_FAIL`, and only the original file remained), so creation must not start while the old one still exists under that name.
  - If the write fails or is canceled (including a drop without `flush`), the aside name is renamed back to the original name, and the path -> ID record is also returned to the original object (without that, the parent is still marked enumerated but the name is gone, and the original file is answered as absent). If it cannot be restored, the parent's "enumerated" mark is removed. If the aside object cannot be deleted, only a warning is logged and success is returned (the new contents are committed under the correct name; the `.bak` remains).
  - On a device that does not accept renames (`Unsupported`), it is treated as a device that allows the same name and falls back to "create under the same name and commit, then delete the old one" (`Replacement::Alongside`).
  - **On neither path is the original file deleted before the new contents are committed.** A form that writes under a temporary name and then does "delete the old, then rename" would delete the original and then fail on a device that refuses renames, so it is not adopted (pointed out in self-review).
  - If the app crashes in the middle of setting aside, a `.bak` remains (the original is recognizable from the name).
- **If the same name is a folder (or a storage), it is stopped with `AlreadyExists` before writing** (`existing_file`). Deleting the old one is a recursive delete, so letting it through would delete the folder with its contents after writing the file (SFTP and local fail at the point of opening a directory for writing and stop there).
- `create_file` creates an empty file. If the file already exists, it is replaced in the same order as an overwrite (set the old one aside -> create -> delete the aside object; restore the aside object on failure). `create_dir` and rename return `AlreadyExists` if the same name exists (on a device that allows the same name, two are created and only one can be reached by path; on a device that does not allow it, it becomes the device's error).
- Nothing can be created directly under the storages (the device root, the list of storages) (`Unsupported`).

---

## 6. Handling per operation

| Operation | Handling |
| --- | --- |
| Read | The stream of `IPortableDeviceResources::GetStream` (`WPD_RESOURCE_DEFAULT`) is wrapped in a `WpdReader`, and one session is occupied with a `SessionLease`. On a disconnection (`NotConnected`), the session is not returned to the pool |
| Rename | Rewrites `WPD_OBJECT_ORIGINAL_FILE_NAME`. Then the display name (`WPD_OBJECT_NAME`) is also aligned (ignored if refused). If the device refuses to rewrite the real name, `Unsupported`. A per-property failure is also picked up from `VT_ERROR` |
| Delete | Even if `IPortableDeviceContent::Delete` refuses per item, the call as a whole returns `S_FALSE` (`Ok` in windows-rs), so the `VT_ERROR` in the result collection is read and a failure is returned (`item_codes` / `first_item_error`). A device has no Recycle Bin. A normal delete is set aside to the Virtual Trash as the `ConnectionFileSystem` default (can be undone). The delete itself on the device is with everything under it for a folder, and on a device that does not accept a recursive delete, the contents are deleted first one by one. A storage itself is `Unsupported` |
| Delete an empty folder (`remove_empty_dir`) | Not deleted if there is even one child (`DirectoryNotEmpty`). A storage is `Unsupported` |
| Copy / move | **Does not opt in to native transfer** (`supports_native_transfer` is `false`). Few devices support `IPortableDeviceContent::Copy` / `Move`, and Android's MTP does not accept them, so even within the same device the work is left to the common layer's cross-FS streaming (copy = download + upload, move = copy + delete). Within the same device, the source is read to the end into a temporary file and the download is closed before writing (`needs_source_closed_before_write` is `true`, §10, #2796) |
| Timestamp change | Not supported (`timestamp_change_support` is the default `None`). The timestamp fields of the Properties dialog are disabled (the support table in [Properties](../ui/dialogs/properties.md)) |
| Listing order | Folders first + name ascending (case-insensitive). Same as the other connection file systems |

---

## 7. Error mapping

`map_hresult` (`com.rs`) maps a WPD HRESULT to an `AppError`.

| HRESULT | `AppError` |
| --- | --- |
| `ERROR_NOT_FOUND` / `ERROR_FILE_NOT_FOUND` / `ERROR_PATH_NOT_FOUND` / `0x80042009` (MTP response `Invalid_ObjectHandle`, which a cached ID gives after the object was deleted by another party such as the phone itself, #3345) | `PathNotFound` (this is also what happens when a cached ID was stale, and it is the signal to redo the lookup) |
| A per-property `ERROR_NOT_FOUND` (both of the two names together) | **An object whose name cannot be read** (`WpdObjectKind::Unreadable`, `is_unreadable`). It is not shown in the listing. We cannot tell a handle that really disappeared from an existing object that is merely unreadable because the screen is locked, so **it is not taken as evidence of absence** — an enumeration that contains one does not mark its parent "enumerated", and even if a name is not found, if an unreadable child remains it returns the undecidable `Io` rather than `PathNotFound` (so that `try_exists` does not answer that an existing object is absent), and `object()` also returns `Io`. Measured on the real device A208SH while the screen was locked, with 5 children of DCIM (only the ID and the kind came back, listing them showed the ID instead of the name, and opening one waited until `ERROR_DEVICE_UNREACHABLE`. After unlocking and replugging, the same 5 came back with names) |
| `E_NOTIMPL` / `ERROR_NOT_SUPPORTED` | `Unsupported` |
| `ERROR_ALREADY_EXISTS` / `ERROR_FILE_EXISTS` | `AlreadyExists` |
| `E_ACCESSDENIED` / `ERROR_ACCESS_DENIED` | `PermissionDenied` |
| Disconnection (`E_WPD_DEVICE_NOT_OPEN` / `E_WPD_DEVICE_IS_HUNG` / `ERROR_DEVICE_NOT_CONNECTED` / `ERROR_DEV_NOT_EXIST` / `ERROR_GEN_FAILURE` / `ERROR_NOT_READY` / `ERROR_SEM_TIMEOUT` / `ERROR_DEVICE_UNREACHABLE`) | `Io(ErrorKind::NotConnected)` (`ERROR_BUSY` is not a disconnection, so it is not included) — this feeds the connection pool's "reconnect exactly once" and the "abort the rest" decision (`is_connection_lost`) of search and jobs. For reads, `ERROR_DEVICE_UNREACHABLE` / `E_WPD_DEVICE_IS_HUNG` / `ERROR_SEM_TIMEOUT` are taken out first and become `DeviceUnresponsive` (below, #3331 / #3330) |
| `ERROR_DEVICE_UNREACHABLE` / `E_WPD_DEVICE_IS_HUNG` / `ERROR_SEM_TIMEOUT` in a read (listing, metadata, start of a download) | `DeviceUnresponsive` (below, #3331 / #3330) |
| `ERROR_BUSY` (for reads, when it persists after the retry in §7.1) | `DeviceBusy` (below) |
| Anything else | `Io` |

When the device is **not connected** (it cannot be looked up by name, or the PnP ID cannot be opened), it is `AppError::DeviceNotConnected` (`error-device-not-connected`).
It shows "The device {name} is not connected. Connect it with a USB cable and choose "File transfer" on the device." as a **toast** (`Recoverable`).
It is separate from `ConnectionNotRegistered` (which leads to the connection dialog) because the user's next step is different — WPD has no saved connection, and the only thing to do is reconnect the cable.
When `connect` cannot open, `PathNotFound` / `Io` is folded into `DeviceNotConnected` because with `PathNotFound` left as it is, `try_exists` would assert that "that place does not exist".

However, if the reason `connect` cannot open is **busy or not responding** (`ERROR_BUSY` (after the retry in §7.1) / `ERROR_DEVICE_UNREACHABLE` / `E_WPD_DEVICE_IS_HUNG` / `ERROR_SEM_TIMEOUT`), it is `AppError::DeviceUnresponsive` (`error-device-unresponsive`, #2760).
The cable is connected, so it does not say "connect it"; it shows "The device {name} is not responding. If another app has it open, close that app and try again. If it still cannot be opened, unlock the device and, if it has a USB use setting, switch it from "File transfer" to another option and back. If it has none or that does not help, reconnect the USB cable." as a **toast** (`Recoverable`).
The switch is conditional because the same wording reaches every WPD device, including a PTP camera that has no USB use setting; for such a device the replug is the step to take.
The last two sentences are guidance for the fact that a jammed MTP does not recover from the PC side, only from the device's own USB connection (§10), and do not mean that the lock itself is the cause (see the measurement below).
The USB-use switch comes first because it leaves the cable alone, and the replug comes after it because the switch did not always recover the device (#3334, measurements below). Only "File transfer" is named: the other option's label differs between devices (on A208SH it is the Japanese label for "Charge only"), and "File transfer" is the label the other WPD guidance already names.
Like not connected, it feeds the "abort the rest" decision (`is_connection_lost`) of search and jobs.
The mapping is done in `WpdSession::open` (`open_error`) — after going through `map_hresult`, not connected and not responding would both be `Io(NotConnected)` and could not be told apart.
This wording appears when **opening a session** (`connect`; this includes when the connection pool reopens exactly once after detecting a disconnection during a read, and when the next operation opens a replacement for a session discarded because of a disconnection) fails with a busy or not-responding HRESULT,
and when a **read** on an opened session (listing, metadata, start of a download; `WpdSession::read_error`) fails with `ERROR_DEVICE_UNREACHABLE` / `E_WPD_DEVICE_IS_HUNG` (#3331) or `ERROR_SEM_TIMEOUT` (#3330).
The read case is a jam that reopening does not clear. Measured on the real device A208SH (2026-11-29), after it jammed (a listing waited 127 s and gave `ERROR_SEM_TIMEOUT`, then every folder under the storage gave `ERROR_DEVICE_UNREACHABLE` within a few ms while the device root and the storage could still be listed):
a fresh session in a fresh process every 4 s (about 150 times over 10 minutes), unlocking the device, and `WPD_COMMAND_COMMON_RESET_DEVICE` (refused with `E_NOTIMPL`) all kept failing; Explorer listed the same folders as empty without an error; ejecting the USB device (`CM_Request_Device_Eject`) worked without admin rights, but re-enumerating it was refused (`CR_ACCESS_DENIED`); only a replug recovered it.
On the device side, switching USB use to "Charge only" (its Japanese label) and back to "File transfer" with the cable left in also recovered a later jam (A208SH, 2026-11-29, in the verification of #3331): the device left and returned within a second, and the next listing succeeded. In the verification of #3330 a jam needed a replug; what tells the two cases apart is unmeasured, so the guidance names the switch first and the replug as the fallback (#3334).
So the jam is in the driver or the device, not in the session the pool holds. As `Io(NotConnected)` it was shown as the raw HRESULT in a modal with no way out; as `DeviceUnresponsive` it is a toast that says to unlock, switch USB use and, failing that, replug.
The pool still treats it as a disconnection (`WpdProvider::is_fatal_disconnect`): it discards the session and retries once, and returns this guidance when the second round fails the same way. Reopening does not clear the jam, but a dead session kept in the pool could keep answering `ERROR_DEVICE_UNREACHABLE` after the user replugs, so the pool would never reopen (nor clear the path -> ID record).
A disconnection or this guidance on a read or a write also closes the other idle sessions (the pool keeps up to 2), because a replug or a USB-use switch kills them all at once; sessions on loan are left alone. The second round of a read always connects anew (clearing the path -> ID record), without looking at the idle list: a session on loan that a parallel listing or transfer returns in between may have died too (a `stat` of the device root succeeds without talking to the device). So after a replug or a USB-use switch the first read succeeds, and for a pulled cable it gets `DeviceNotConnected` (§3.1) at once (#3335).
The start of a transfer (`open_read`, and the lookups before `open_write`) has no second round: a session that fails there with a disconnection or this guidance is discarded instead of going back to the pool (`discard_if_fatal`), but the other idle sessions are kept — a lease is poisoned on any I/O failure, not only a disconnection. The next transfer takes its lease the same way (`acquire_lease` -> `checkout`): another idle session if there is one, and a new connection only when none is idle. So when the first operation after a replug is the start of a transfer (not a listing, which drops the idle sessions as above), it can fail once on a stale idle session, and the next one then fails on the other or reconnects (#3335). It is in `is_connection_lost`, so searches and jobs abort the rest.
`E_WPD_DEVICE_IS_HUNG` has not been seen in a read on real hardware; it is grouped with `ERROR_DEVICE_UNREACHABLE` because it is the driver's own "the device stopped responding", as in `open_error`.
`ERROR_SEM_TIMEOUT` in a read (the driver gave up waiting) is also `DeviceUnresponsive` (#3330). It is what a listing of a locked phone ends with: measured on A208SH (2026-11-29), opening a folder while locked waited 127 s and then failed with it, and the device was jammed from then on (above). As a disconnection it was the raw HRESULT in a modal after the two-minute wait. The pool treats it like a jam (discards the session and reopens once). The wait itself is not shortened: no upper limit is placed on WPD calls (§8), while it lasts, a toast says that a locked device cannot be read, and the end is announced in both the list and the tree (§10).
When a write or the middle of a transfer hits `ERROR_DEVICE_UNREACHABLE`, it is `Io(NotConnected)` as before (it appears as an I/O error; a write is returned as it is without reopening).
**A screen lock does not produce this wording** (measured on the real device A208SH, #2760). `Open` succeeded in a few ms both when connecting while unlocked and then locking, and when replugging while locked. In the former case the listing can also be read; in the latter the device root has 0 items (the storages are not visible) with no error.
When the enumeration of the device root has 0 entries, the listing placeholder `NoDeviceStorage` (`placeholder-no-device-storage`) gives the guidance (#2766). It is not made an error because if navigating failed, there would be no way to reload with F5. It was measured on the real device A208SH that unlocking (choosing "File transfer" in the USB usage selection) and pressing F5 lines up the storages after the connection pool's reconnection (no permission dialog appeared; the USB usage selection did). When replugged while locked, the active tab is reloaded by the automatic reflection of plugging and unplugging in §3.1, so this guidance appears without waiting for F5. The reload after unlocking is left to F5 (Refresh). Whether a notification of arrival comes when the usage is chosen again is unmeasured. Some roots are legitimately empty, such as a PTP camera with no card inserted, so the wording claims neither "it is empty" nor a cause. An empty folder under a storage is "empty" as before.
A path **below** a device root that shows no storage at all is `AppError::DeviceStorageUnavailable` (`error-device-storage-unavailable`, #3341), raised by `ObjectIdCache::walk` (§4).
It shows "The storage of the device {name} is not visible. Unlock the device and, if it asks what to use USB for, choose "File transfer"." in the list and as a **toast** (`Recoverable`).
It is not `PathNotFound` because the folder is not known to be gone: measured on the real device A208SH (2026-11-30), with USB use switched to "Charge only" (its Japanese label) the device left and returned within a second with the same PnP ID, its root listed 0 storages with no error, and the open folder answered `try_exists` = `false`. As `PathNotFound`, the existence check of the listing (#1310) moved the tab to the device root, and when "File transfer" came back the automatic re-read of §3.1 listed the root, so the tab stayed there. Now the existence check reads it as undecidable, the tab stays on the folder, and the re-read on the return of "File transfer" lists it again.
It is not a disconnection (the session is healthy, and switching back re-enumerates the device anyway), so it does not feed `is_connection_lost` and the pool does not reopen on it. A device whose only storage is a removed card also gets this wording instead of moving to the root; a storage that disappears while another one is still visible leaves its folders `PathNotFound` as before.
The tree's expansion of the device root itself reports an empty root with the same error (`device_root_children`, #3326; it was `DeviceUnresponsive` before #3341), so the tree and the list give the same guidance for the same state.
The path by which `Open` returns a busy or not-responding HRESULT (occupation by another app, etc.) is unmeasured on real hardware.
With NextFiler's own concurrent requests (in §10, when a first session is mid-transfer while a second one is opened), `Open` was not refused (real device A208SH, #2759. A third was opened and succeeded while a download stream was left open).

If a read (listing, metadata, start of a download) is still `ERROR_BUSY` after the retry in §7.1, it is `AppError::DeviceBusy` (`error-device-busy`, #2759).
It shows "The device {name} is busy with another transfer and cannot be read right now. Try again after the transfer finishes." as a **toast** (`Recoverable`).
The device is healthy and it will go through once the transfer finishes, so the wording is kept apart from not responding (which guides toward a USB-use switch or a replug). It is not a disconnection, so it does **not** feed the "abort the rest" decision (`is_connection_lost`) of search and jobs.
The mapping is done in `WpdSession::read_error` (it picks up `ERROR_BUSY` before `map_hresult`). `ERROR_BUSY` in write operations is `Io` as before.

### 7.1 Retrying when busy (`ERROR_BUSY`) (#2759)

MTP processes only one request to a device at a time, and when they overlap the device returns `ERROR_BUSY` (0x800700AA). With two sessions in the connection pool, a listing and a transfer can run side by side (such as refreshing the listing during a copy).
So **only calls that change nothing when retried** are retried while `ERROR_BUSY` persists, at 200ms intervals up to 5 times (1 second of waiting in total) (`retry_busy`, `com.rs`).

| Retried | Not retried |
| --- | --- |
| `Open` (opening a session), `EnumObjects` through `Next` (enumerating children; the enumeration is redone from the start, not only the `Next` in the middle), `GetValues` (metadata), `Transfer` through `GetStream` (starting a download) | Create, write, commit, rename, delete, and a `Read` in the middle of a download. As the connection file system contract has it, the caller makes a retry of a write explicit |

The resolution of an ID done before a write (whether the same name exists, the parent's ID) is a read, so it is subject to the retry.

Measured on the real device A208SH (`live_busy_is_retried_or_reported`):

- A listing issued right after a download started reading was refused once and went through after waiting 200ms (it succeeded in 209 to 427ms all 7 times).
- While a download stream was left open and not being read, the start of a download in another session kept being refused even after waiting 1 second (-> `DeviceBusy`). During the same time, metadata (`GetValues`) and `Open` went through.
- Running listings against each other in 2 sessions was not refused (over 2000 times). Even when listings were kept running during a download (5 to 32MB) that kept reading, none was refused in 15 out of 15 times.
- However, in the first measurement there was one run where listings kept being refused until the end of reading a 16MB download (1.26 seconds) (not reproduced). In this state a 1-second retry does not get through and it becomes `DeviceBusy`.

---

## 8. Threads and COM

Both the job threads and the UI thread are STA, and the connection pool's sessions are lent across threads. The device is created with **`PortableDeviceFTM`** (the implementation that aggregates the free-threaded marshaler).
An FTM object can be called directly from any apartment without a proxy, so a `WpdSession` may be handed to another thread (`unsafe impl Send`).
Creating it with `PortableDevice` (the default apartment-threaded implementation) makes a call from any apartment other than the one that created it `RPC_E_WRONG_THREAD`.

- **Even an FTM becomes unusable when the apartment that created it goes away** (measured on the real device A208SH). Initially a `ComScope` (STA) was taken and released on every call, so on a worker thread with COM uninitialized (the listing fetch) that STA was torn down right after opening, and from then on calls became `E_INVALIDARG` (0x80070057). In a process where nothing else uses COM (tests), it crashed with ACCESS_VIOLATION on release.
- So WPD objects are made to live in **the process's MTA**. The MTA is held once with `CoIncrementMTAUsage` and never released (`keep_process_mta`). The device is opened on a throwaway MTA thread and returned (`WpdSession::open`; if opened on an STA job thread, a session lent from the pool after that thread ends cannot be used). The entry of each call is `mta_scope` (`ComScope::new_mta`) — it puts only an uninitialized thread into the MTA and uses an STA thread (job, UI) as it is (it is an FTM, so it can be called directly from an STA too).
- `WpdSession`'s Drop does not initialize COM. If it were initialized and released at the end of Drop, the release of the fields would run after that, and on an uninitialized thread it would be a release after the teardown.
- The device is opened for read and write, and reopened read-only if access is denied (some devices, such as PTP cameras, refuse write access). The client's `SECURITY_QUALITY_OF_SERVICE` is `SECURITY_IMPERSONATION`
  (at the default anonymous level the driver cannot identify the caller and refuses some operations).
- **No upper limit is placed on WPD operations.** `IPortableDevice::Open` has no way to pass a timeout, and `connect` does not use the pool's `timeout`. What happens when the device stops responding, such as while its screen is locked, is left to the driver: on A208SH a listing of a locked phone ended after 127 s with `ERROR_SEM_TIMEOUT` (§7, #3330). An app-side limit (cancelling with `IPortableDevice::Cancel`) was not added: whether the MTP driver stops a pending enumeration, and whether stopping it early avoids the jam, are unmeasured, and a limit would also cut a large folder that is legitimately slow. The pool keeps 2 sessions (MTP processes requests to one device serially).
- `WpdDevices::resolve` does not open the device at this point (the pool connects lazily). A `ConnectionFileSystem` is reused for each PnP ID.

---

## 9. Tests

- The layers that do not touch COM are run with fakes: `ObjectSource` (ID resolution, caching, absence, and re-lookup of stale IDs against a fake tree, `object_tree.rs`) and
  `UploadDevice` / `UploadStream` (commit, discard, overwrite, and insufficient size against a fake device, `transfer.rs`).
- Naming (`assign_names`), parsing, writing out, and parent / child of `wpd://` (`virtual_path/tests.rs`), the children of `devices://` (`devices_root_filesystem.rs`), and the HRESULT mapping (`com.rs`) are pure unit tests.
- The retry on busy (`retry_busy_with`, which swaps out the wait to check the count, interval, and cap) and the mapping after the retry (`read_error_of`) are also unit tests in `com.rs`.
- The **wiring that passes `retry_busy` and `read_error` through each COM call site (the 5 places in §7.1) cannot be detected by unit tests** (it touches COM). A regression that removes it passes CI green, and the guidance goes back to a raw `Io`. Check it with `live_busy_is_retried_or_reported`.
- Real-device tests (`#[ignore]`; connect a device and run them by hand with `--test-threads=1`): `com::tests::live_device_round_trip_across_threads` / `com::tests::live_busy_is_retried_or_reported` / `devices::tests::live_overwrite_through_filesystem` / `devices::tests::live_copy_within_device_through_streaming` / `devices::tests::live_split_join_within_device` / `devices::tests::live_folder_deleted_elsewhere_is_not_found`.
- **The behavior of real hardware (an actual smartphone or camera) is verified by hand.** The automated tests do not depend on whether a device is present (they do not assert the number from `connected_devices`, since it depends on the environment).

---

## 10. Known constraints and out of scope

- **While a device's screen is locked, responses are throttled** (real device A208SH). Objects whose names cannot be read are mixed into the enumeration, and even existing folders could no longer be listed, failing with `ERROR_DEVICE_UNREACHABLE` (0x80070141). Explorer behaved the same, and it did not recover until the lock was released and the device replugged (a switch of the device's USB use away from "File transfer" and back recovered it once, in the verification of #3331; guidance #3334). A fresh session, unlocking alone and the WPD reset command do not recover it either, so the app cannot recover it by itself; a read shows the "not responding" guidance (`DeviceUnresponsive`, §7, #3331).
  - **A listing of a locked device waits about 2 minutes** (#3330, §7 and §8). When a move into a device folder in the list, or an expansion of a device node the user asked for in the tree (▶ / →), has not answered after 5 seconds, an information toast says once "Waiting for {name}. A locked device cannot be read. If it is locked, unlock it" (`toast-device-wait`; `WpdDeviceController::on_wait_tick`, on the main window's one-second tick). It is a toast, not text in the list, because the list keeps showing the previous folder's rows until the new listing arrives (the "Loading…" placeholder is drawn only on an empty list, so it was not visible on a real device); a large folder can also take that long, so the wording is conditional. A same-place re-listing (F5) is not watched. The wait ends with the "not responding" toast. An expansion in the tree that fails with the device guidance (`DeviceUnresponsive` / `DeviceBusy` / `DeviceNotConnected`) also shows it as a toast when the user expanded the node (▶ / →): that does not select the node, so otherwise the reason reached only the log. A load that follows the list's location is not announced, since the list announces its own failure. The synchronous WPD call cannot be interrupted; moving elsewhere leaves the screen, but the request keeps a pooled session until the driver gives up.
- **Simultaneous requests to the same device can be refused with `ERROR_BUSY` (0x800700AA)** (measured on the real device A208SH by running two transfers from separate processes in parallel). The pool lends one session to only one thread, but with two sessions a listing and a transfer can run in parallel. Reads retry after a short wait, and if they are still refused the in-transfer guidance (`DeviceBusy`) is shown (§7.1). A write that is refused is returned as a failure. The real-device tests are run serially with `--test-threads=1`.
  - **While there is a download stream that has stopped being read, the start of a download in another session keeps being refused** (§7.1; `DeviceBusy`). The combination of starting a second download in the middle of one that is still being read (when two transfers from the same device run side by side) is unmeasured.
  - **A copy or move within the same device (WPD -> WPD) reads the source to the end before writing** (#2796): starting a write (`begin_upload`) or the set-aside of an overwrite (a rename) while a download is open is refused with `ERROR_BUSY` (measured on the real device A208SH, #2759). So `WpdProvider` answers `needs_source_closed_before_write` with `true`, and the common layer reads the source to the end into a temporary file in `%TEMP%`, closes the read, and then opens the destination (the streaming in [Job design](../../architecture/file_operation_jobs.md)). It uses disk space for the temporary file (the size of one file). In the progress, the first half is the read-through and the second half is the write.
    - If the conflicting party is the source itself (returning to the same folder, or a move that folds things under it where some already sit at the destination), nothing is written and it is skipped even when overwrite is chosen (after a read-through, an overwrite onto itself would go through, and the move would then delete the same path).
    - The "same device" decision is the identity of the FS instance (`is_same_filesystem`). If replugging devices of the same name shifts the numbering and a different instance is made for the same physical device (such as between an old tab and a new tab), it may stream without reading through and hit `ERROR_BUSY`. The real-device test is `devices::tests::live_copy_within_device_through_streaming`.
  - **Split and join within the same device also write after closing the read** (#2800): a split reads the source, and a join reads all the parts (opening and closing them one at a time), to the end into a single temporary file in `%TEMP%` before opening the write (`file_split.rs`. The decision is the same `needs_source_closed_before_write`). The part count and names are re-checked with the actual length read, and each write declares the length it will actually write (if the last, fractional part declared the split size, a write that wrote less would not be committed). It uses disk space for the temporary file (the original file for a split, the size of the one output for a join). In the progress, the first half is the read-through and the second half is the write. The real-device test is `devices::tests::live_split_join_within_device`.
- **Plugging and unplugging are reflected automatically in the tree and `devices://`** (§3.1). However, an item added on the device side while it stays connected is not visible until the listing is reloaded (changes on the device are not watched).
  A search-result tab based at `wpd://` also does not follow plugging and unplugging.
- The connection management dialog (not needed, since there is no saved connection), thumbnails, native Copy/Move, and timestamp change are out of scope.
- A write declares `size_hint` (the size in the source's listing) and writes directly, so if the source returns a length different from the listing, it fails (`InvalidInput` if more; not committed if less). Within the same device (WPD -> WPD) the actual length read is declared, so this does not happen even with a device that does not return `WPD_OBJECT_SIZE` (size 0). It does happen when a different device is the source.
- A bookmark (alias) can append an in-device path to the URL (`location_alias`).
