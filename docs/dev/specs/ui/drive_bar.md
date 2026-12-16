# DriveBar Specification

## 1. Overview

`DriveBar` is an **owner-drawn control** for choosing among the available drives (`C:\` and so on). It cannot be edited and only allows selection, and it is built into the `Toolbar` (command bar, #677).

It used to be a plain `WC_COMBOBOX` (`CBS_DROPDOWNLIST`), but as a result of extending Mica over the header band (#822), the drawing of the system COMBOBOX faded on the glass surface, so it was replaced with an own-drawn window in the same style as the command bar (#677) / the breadcrumbs (#676) (#832). On the Mica band it is drawn as an "opaque island" (a rounded-corner field).

- **Window class:** its own registered `NextFilerDriveBar` (`WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS`)
- **Implementation files:** `src/presentation/components/drive_bar.rs` + `drive_bar/{state,layout,renderer,event_handler,capacity,accessible}.rs` (`accessible.rs` exposes it to assistive technology, #1222; [Accessibility](../../development/accessibility.md))

---

## 2. Structure

```rust
pub struct DriveBar {
    handle: HWND,
    state: Box<DriveBarState>,
}
```

| Field | Type | Description |
| --- | --- | --- |
| `handle` | `HWND` | The handle of the own window class `NextFilerDriveBar` |
| `state` | `Box<DriveBarState>` | The mutable state shared with `wnd_proc` via `GWLP_USERDATA` |

`DriveBarState` holds the drive list, the selection, hover, focus, colors, DPI, whether Mica is available, the font and the free-space tooltip (#881). Because the trait methods take `&self`, `drives` / `tooltip` (`RefCell`) and `selected` and the others (`Cell`) are held with interior mutability (drawing and updating do not nest on the single UI thread, so the borrows do not conflict).

---

## 3. Public methods

### Trait `DriveBarOperation`

| Method | Description |
| --- | --- |
| `get_handle()` | Returns the `HWND` |
| `set_focus()` | Moves the focus |
| `invalidate()` | Schedules a repaint |
| `resize(x, y, w, h)` | Changes the position and size (the island is the field height. The drop-down is a separate window) |
| `add_drive(drive)` | Adds a drive string. What is passed is the return value of `FileSystem::list_drives()` as it is, which for local drives has the form `"C:\"` (with a trailing separator) |
| `clear_drives()` | Clears the whole list and releases the selection (hot-plug rebuild #661) |
| `get_selected_drive()` | Returns the selected drive string |
| `select_drive_from_path(path)` | Extracts the drive from the path and selects it (sends no notification) |
| `set_cur_sel(index)` | Sets the selection index (sends no notification) |
| `set_item_height(index, height)` | A no-op because it is own-drawn (left in place for compatibility) |
| `apply_font(font)` | Sets the drawing font |
| `apply_accessible_name()` | Reapplies the name for assistive technology in the current locale (#1667). The default is a no-op. The caller calls it through `Toolbar::get_drive_bar()` |

### Specific methods (called from `Toolbar`)

| Method | Description |
| --- | --- |
| `apply_theme(colors, menu_style, dpi, font)` | Reflects the `DriveBarColors`, the theme `MenuPopupStyle` for the drop-down's own popup (#853), the DPI and the font. `menu_style` is read every time it opens, so a theme switch is reflected the next time it is opened |
| `set_mica_active(active)` | Reflects whether the Mica band extension is available (#822) |

---

## 4. Specification of path parsing

`select_drive_from_path(path)` is delegated to the pure function `drive_index_for_path`, extracts the drive letter from `Prefix::Disk` with `std::path::Path::components()`, and matches it against the list ignoring case. For a path that is not under a disk (Home / section / cloud, UNC) or when there is no match, the selection is not changed (the same semantics as the former `CB_FINDSTRING`).

The matching is done **after dropping the trailing separator (`\` / `/`) on the item side**. The list items have the `"C:\"` form of `list_drives()`, whereas what can be made from a path is `"C:"`, so a plain exact match would never mesh (#972). Before the own-drawing change (#832), the **prefix match** of `CB_FINDSTRING` made the two mesh, and once it was replaced with an exact match this normalization became necessary.

---

## 5. Selection and navigation

When the user **presses** the field (`WM_LBUTTONDOWN`; or Down arrow / F4 / Space / Enter), the drive list opens directly below the island as an own popup (#853; `popup_host::open` → [popup_menu.md](popup_menu.md)) (the current selection is checked, and each item has its free space beside it → §6). Because it opens on a press, the release of that press happens outside the popup (over the island). The popup is not closed by a release outside (the same as the OS standard menu `TrackPopupMenu`), so it stays open, and if you move onto an item while still pressing and release, you can select that item (#2556. Before that it closed on the release and vanished right after opening). When it does not fit below, it **flips above the top edge** of the island — it is not overlapped by the flipped popup, because the screen rectangle of the island is passed as the exclusion rectangle (`MenuBuilder::with_exclude`, #2558). If it overlapped, the release of the opening press would fall onto the bottom-most item as it is, and merely pressing would move to that drive (measured in a placement with the window moved near the bottom edge of the work area. For details see [popup_menu.md](popup_menu.md) §3 "Placement and the exclusion rectangle"). When an item is selected, it updates the selection, sends the same **`WM_COMMAND(id, CBN_SELCHANGE)`** as the system COMBOBOX to the parent, and joins the existing navigation route (`command_handler/control.rs`). `select_drive_from_path` / `set_cur_sel` only synchronize the display and do not send this notification.

**It also notifies when the currently selected item is chosen** (#972). This is an intentional departure from the semantics of the system COMBOBOX (it does not send `CBN_SELCHANGE` if the selection does not change). The selection follows the drive of the current path, so while `C:\Windows` is shown, `C:` is already selected, but the intent of choosing `C:` there is "go back to the drive root", and if it were not sent this route would be unresponsive. For the same reason the last segment of the breadcrumbs (the current directory itself) is also clickable. Only the repaint is limited to when the selection actually changed.

**A right-click (`Shift+F10` / the application key), when the selected drive that the bar shows is removable,** shows a popup with the one item "Safely Remove Drive" (#1495; for a `subst` drive see the next paragraph). Whether it can be removed is only a read of the cache that a background thread examined (`removable_drives::is_ejectable_drive`), and no I/O is done on the UI thread. One that comes from the keyboard (`lparam` is `(-1, -1)`) is shown at the lower left of the island, the same as the drop-down. When it is selected, it posts `AppMessage::EjectDriveRequested { drive }` to the top-level window of `GetAncestor(GA_ROOT)` and joins `EjectController::start` (because the bar has no `WindowState`; `WM_COMMAND` can only carry an id, and the current drive of the active pane would become the target, so it is not used). When it cannot be removed or nothing is selected, nothing is shown and `WM_CONTEXTMENU` is swallowed (it used to be forwarded to the parent and show nothing, so the behavior does not change).

**If the selected drive was attached by `subst` (#1414), "Unmount Drive" is shown instead.** The judgment is `dos_device::subst_target` (`QueryDosDeviceW` does no I/O). Even if the drive on the real side is removable, removal is not shown on a subst row (the same as the tree). When it is selected, it posts `AppMessage::UnmountDriveRequested { letter }` and joins `DriveMountController::unmount`. The items to show are decided by the pure function `context_actions`.

**If the selected drive is a network drive (#1378), "Disconnect Network Drive" is shown.** The judgment is `network_drive::drive_connection` (`WNetGetConnectionW` only looks up the redirector's connection information. In a measurement on the development machine, even for the drive of a connected NAS it was 2.9ms the first time and under 0.1ms afterwards), and besides a connected drive, a persistent assignment that is not connected to the server (1201) is also a target. The `subst` judgment comes first. When it is selected, it posts `AppMessage::DisconnectNetworkDriveRequested { letter, force: false }` and joins `NetworkDriveController::disconnect`.

---

## 6. Display of free space (#881) and the file system name (#3378)

`drive_bar/capacity.rs` is in charge, and there are two display destinations.

| Display destination | Content | When it queries | Wait of the UI thread |
| --- | --- | --- | --- |
| Drop-down item | `C:\` + `\t` + "Free 120.5 GB / 465.8 GB" | Every time the drop-down is opened | At most `PROBE_BUDGET` (400ms) |
| Tooltip of the island (field) | Local drive: `drive-bar-tooltip-fs` (`{$drive} — {$fs} — {$capacity}`). Network drive, or no name: `drive-bar-tooltip` (`{$drive} — {$capacity}`) | Hover start and selection change | **None** (fire and forget + display of the cache) |

- **The capacity is written beside the label of the item with `\t`.** The own popup has no per-item tooltip (there is no tooltip implementation in `popup_menu/`), and draws what follows `\t` in a column at the right edge (`split_shortcut` of `popup_menu/layout.rs`, [popup_menu.md](popup_menu.md) §2). The requirement "the capacity of each drive can be compared in a list" is satisfied here, not by the status bar (#680 can show only the current drive's share).
- **For a drive that cannot be obtained**, the drop-down shows only the drive name, and the tooltip is the **empty string = not shown** (if there is no capacity, only the same content as the label of the island would remain, and showing the same string on every hover would just be noise).
- **The file system name (`NTFS`, `exFAT`, `FAT32` and so on) appears only in the tooltip, and only for a local drive** (#3378). It explains why links, streams, permissions or large files do not work on that drive. `local_file_system_name` (`infrastructure/volume_labels.rs`) checks `GetDriveTypeW` first, which involves no I/O, and asks `GetVolumeInformationW` only for a fixed, removable, optical or RAM drive. A network drive is not asked, because the name is only what the server claims and can differ from the file system that really holds the files. When the name cannot be obtained, the tooltip shows the drive name and the capacity only.
- **The name is queried by the same worker, right after the capacity**, and is cached in the same value (`DriveInfo`). The removal of a lost drive, the generation and the one-query-at-a-time limit below therefore apply to it as they are. When the capacity cannot be obtained, the name is not asked for.
- **The capacity is reflected before the name is asked for** (`query_drive_with`), and the wait of the drop-down ends there. A slow name query therefore does not use up `PROBE_BUDGET` and does not delay the capacity. Until the new name arrives, the name of the previous query stays, so a hover at that moment does not lose it.
- **When a drive that could once be obtained can no longer be obtained, it is removed from the cache** (`finish_probe`). If it were merely not updated, the old capacity would keep being shown even after disconnection, media ejection or a temporary error, and the contract above would be broken.
- **A rebuild of the drive configuration (`clear_drives` of hot-plug #661) discards the cache and advances the generation** (`clear_cache`). This is because the same drive letter can be reassigned to a different device. A running worker carries the generation with it from its start, and reflects its result only when it matches at completion. Without this, **when a rebuild happens during a query of a slow drive, the capacity of the old device comes back after the clear**. The in-progress mark is flushed at the same time, so a new query can start without waiting for the old worker to finish (the old worker does not match the generation, so it cannot lower that new mark either).
- The capacity acquisition `disk_free_total`, the start of the background query `spawn_disk_probe` and the text formatting `format_disk_free_total` are in `presentation/utils.rs`, and are the single source shared with the status bar (#680 / #1192, [status_bar.md](status_bar.md) §4). The visual display of the capacity bar is the job of the drive cards of the Home screen (#681) and is not held here.

### Not blocking the UI thread (measured values)

**`GetDiskFreeSpaceExW` is not necessarily fast.** On a real network drive (`\\NAS\Share`), the measurement was **5,841ms when connected and cold** (1ms when warm). A local fixed disk and an optical drive with no media were both 0ms (the latter fails immediately with `ERROR_NOT_READY`).

What `with_fail_critical_errors` (`infrastructure/drives_root_filesystem.rs`) suppresses is only the "Please insert a disk" dialog and the wait for **disconnected** drives (the same NAS while disconnected returns `ERROR_NOT_READY` in 390µs; without wrapping, it does not return for tens of seconds), and **it cannot suppress the slowness of a connected drive**. `list_drives()` returns all the drives of `GetLogicalDrives()`, so if it were naively run synchronously, the application would freeze for several seconds the moment the drop-down is opened.

So the queries are **sent out to background threads, and even when waiting, a cap is put on it**. The results accumulate in the shared cache (`DriveBarState::capacities`), and the display is built from there.

- **Only the drop-down waits** (`PROBE_BUDGET` = 400ms). This is because the menu strings must be fixed on the spot. A drive that did not make it in time shows no capacity this time, and the value that returned late **appears the next time it is opened**. The capacity does not change on the scale of seconds, so being one time late is no problem.
- **The triggers of the tooltip (hover start, selection change) never wait** (budget `Duration::ZERO` = only throw the worker). Hover also happens when the mouse merely passes over the island, so waiting even a few hundred ms here would make it stutter at every pass. The display uses the cache at that moment, and the re-acquired value is reflected next time. The reason a value appears even on the first hover is that the selection confirmation at startup (`select_drive_from_path`) has already thrown the same query first.
- **`resize` does not even wake a thread.** It is sent consecutively during a drag, so it only reads the cache and re-attaches the string and the rectangle.
- A thread that was cut off / thrown without waiting may be left alone by design (because the result is read only via the cache). How a worker is woken is concentrated in `utils::spawn_disk_probe`. `with_fail_critical_errors` touches the error mode **per thread**, so it is called inside the worker (wrapping it on the caller's thread has no effect), and the thread is created with `thread::Builder` so that a failure is received as a value (`thread::spawn` panics on failure, and from a call in the UI thread's `wnd_proc` the whole process would go down).
- **Queries to the same drive are limited to one at a time** (`begin_probe` / `finish_probe`). Hover runs on every leave and re-entry of the island, so without the limit, merely moving the mouse back and forth over a remote drive of the 5.8-second class would pile up threads without bound. As a side effect, it also prevents an old result that returned late from overwriting a new result (an inversion of generations).

---

## 7. Drawing (Mica support)

`WM_PAINT` draws the island with double buffering.

- **When Mica is enabled (#822):** It draws into a 32bpp DIB (`GlassBuffer`), does not paint the outer edge of the island so that Mica shows through. After drawing, `GlassBuffer::opacify_round_rect` **sets the alpha of the rounded-corner area of the island to 255 to make it opaque** (the 4 corners of the rounded rectangle remain at alpha 0 and let Mica show through). The fills of GDI+ write alpha 255 themselves, so this call is redundant on the normal route, but the fallback for environments where GDI+ cannot be used (GDI's `FillRect`) does not write it (on an extended frame it is treated as transparent by DWM and vanishes), so it is guaranteed here that the island is opaque whichever route is taken. The drive name and the chevron are placed with alpha using `TextTheme` (`DTT_COMPOSITED` of `DrawThemeTextEx`). The module doc of `glass_buffer` is the authority on which drawing writes alpha (the measurements are pinned by tests).
- **When Mica is disabled (an unsupported OS):** It falls back to the conventional DDB + opaque background (the outer edge of the island is filled with the band background `band_bg`) and does not degrade.

### Z-order (important)

The DriveBar and the command bar are **siblings overlapping on the same parent surface**, and the command bar paints the band avoiding only "siblings **above** itself" with `WS_CLIPSIBLINGS`. Therefore, unless the DriveBar is above, the command bar's painting (including the glass commit) overwrites the island and erases it. `resize` puts the DriveBar at the front of its siblings again every time with `SetWindowPos(HWND_TOP, …)` (the same premise as the old COMBOBOX being frontmost in creation order).

The colors `DriveBarColors` are derived from color tokens in `theme.rs` (island = `input_field_fill`, island when hovered = `input_field_hover_fill`, border = `control_stroke_default`, text = `text_primary`, chevron = `text_secondary`). The face and the hover of the island use the same tokens as the breadcrumb island of the address bar and the COMBOBOX while editing (aligned with the address bar in #2609; [address_bar.md](address_bar.md)). A light / dark switch and a DPI change follow at this one point via `LayoutController::apply_theme_all` → `Toolbar::apply_theme`.

In high contrast (#905), Mica itself is disabled, so it always goes through the opaque route and the corner radius of the island is 0. Hover is shown not by the face but by the **color of the border** (`field_border` → `hover_stroke`). This is because the face of high contrast has only the two values of the system colors, and an intermediate color for hover cannot be made.

The entering and leaving of hover are connected with a short fade (#682; enter 167ms / leave 83ms). The island is painted with alpha 255 even on glass, so the background color is known, and the interpolation `field_bg` → `field_hover_bg` is enough. In high contrast it stays an immediate switch (because interpolating the border color does not make a fade). For details see [Theme 5.5](theme.md).

---

## 8. Win32 messages

| Message | Purpose |
| --- | --- |
| `WM_PAINT` / `WM_ERASEBKGND` | Own drawing of the island (background erasing is suppressed) |
| `WM_MOUSEMOVE` / `WM_MOUSELEAVE` | Hover tracking. At hover start it re-attaches the free-space tooltip (#881) |
| `WM_TIMER` (ID 1) | Frame advance of the hover fade (#682). Set only while in progress |
| `WM_LBUTTONDOWN` | Opens the drop-down |
| `WM_CONTEXTMENU` | Shows the menu "Unmount Drive" (#1414) if the selected drive is `subst`, "Disconnect Network Drive" (#1378) if it is a network drive, and "Safely Remove Drive" (#1495) if it is neither and is removable. If it is none of these, nothing is shown |
| `WM_KEYDOWN` / `WM_GETDLGCODE` | Opens the drop-down with Down arrow / F4 / Space / Enter |
| `WM_GETOBJECT` | Exposure to assistive technology (MSAA) (#1222). `accessible::on_get_object` answers only for `OBJID_CLIENT`. `wnd_proc` calls `accessible::notify_changes` after the processing. For details see [Accessibility](../../development/accessibility.md) |
| `WM_SETFOCUS` / `WM_KILLFOCUS` | Showing the focus frame |

---

## 9. Dependencies

| Depends on | Purpose |
| --- | --- |
| `components/toolbar.rs` | Held as `Option<DriveBar>` in `Toolbar`, and propagates placement, colors and Mica availability |
| `gdiplus::AaCanvas` | Opaque rounded fill and border of the island |
| `glass_buffer::{GlassBuffer, TextTheme}` | 32bpp DIB drawing onto the Mica surface and text with alpha |
| `components/menu_builder.rs` | The drop-down (own popup #853; [popup_menu.md](popup_menu.md)) |
| `window_state/popup_host.rs` | The entry `popup_host::open` that opens the drop-down and the right-click menu (#1725; it holds the sectioning of the borrow across a modal loop) |
| `components/tooltip.rs` | The free-space tooltip of the island (per rectangle, one tool #881) |
| `presentation/utils.rs` | The capacity acquisition `disk_free_total`, the start of the background query `spawn_disk_probe` and the text formatting `format_disk_free_total` (#881) |
| `infrastructure/volume_labels.rs` | The file system name of a local drive `local_file_system_name` (#3378) |
| `infrastructure/drives_root_filesystem.rs` | `with_fail_critical_errors`, which wraps the capacity query in each worker thread (#881) |

---

## 10. Resource management

- `state` is registered to `GWLP_USERDATA` as a raw pointer, and `Drop` detaches it before `DestroyWindow` (so that `wnd_proc` does not touch a dangling pointer after destruction).
- `handle` is destroyed in `Drop` as an own window.
- The tooltip is held by `state`, so it is destroyed **after** the `Drop` of the `DriveBar` (the `DestroyWindow` of the island). The tooltip is a separate top-level window that shares the parent, so it does not depend on the order.
