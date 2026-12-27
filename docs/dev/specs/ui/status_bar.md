# StatusBar Specification

## 1. Overview

`StatusBar` is a wrapper around the common control (`STATUSCLASSNAMEW`) that shows the current state at the bottom of the window. It has two parts: the left one shows text information (item count, selection, free disk space), and the right end draws the connection-state icons of the cloud services by owner-draw.

- **Window class:** `STATUSCLASSNAMEW` (`WS_CHILD | WS_VISIBLE | CCS_NORESIZE`)
- **Control ID:** `id::STATUS_BAR`
- **Height:** `theme.scale(layout::STATUS_BAR_HEIGHT)` (32px at 96 dpi). `MainWindowLayout::layout_status_bar` places it
- **Implementation file:** `src/presentation/components/status_bar.rs`

### 1.1 Show and hide (#1505)

It can be hidden from the "Status Bar" item of the "View > Layout" menu, from the command palette (`toggle-status-bar`), and from "View › Layout" in the settings dialog. The state is held by `LayoutState::show_status_bar` and persisted to `window.show_status_bar` (default `true`). No default key is assigned.

- `MainWindowLayout::layout_status_bar` calls `ShowWindow(SW_HIDE)` and **returns an occupied height of 0**
  (`layout::status_bar_band_height`). The content grows downward by that amount.
- The cloud connection-state icons at the right end are an owner-draw part of this control, so they are hidden together with it.
- The bottom margin of the toast notifications (`ToastManager::set_bottom_offset`) also becomes 0. It is derived from the same
  decision as the occupied height (`status_bar_band_height_dip`), so the status bar is hidden without leaving only the toasts floating.
- **The query being typed in an incremental search (`status-search`) appears only here.** While the bar is hidden,
  the string being typed cannot be seen (by design; it happens only when the user hides it explicitly).
- The entry point for toggling goes through `LayoutController::apply_bar_visibility`.

---

`CCS_NORESIZE` was added in #817. Without it, the status bar repositions itself on its own `WM_SIZE` to the intrinsic height derived from the font height and ignores the height the layout specified. That difference becomes the gap at the bottom of the list / tree. `SBARS_SIZEGRIP` is not specified.

---

## 2. Structure

```rust
pub struct StatusBar {
    handle: HWND,
    colors: SharedColors, // Rc<Cell<Option<StatusBarColors>>>
}
```

| Field | Type | Description |
| --- | --- | --- |
| `handle` | `HWND` | The `STATUSCLASSNAMEW` control handle |
| `colors` | `SharedColors` | The colors of the dark theme, shared with the subclass that draws the bar. `None` (light, high contrast) = the common control draws itself ([theme.md §5.3](theme.md#53-menu-bar-and-status-bar-3504)) |

---

## 3. Part layout

`set_parts(widths)` sets the number of parts and the right-edge X coordinate of each. Passing `-1` as the last element uses all the remaining width.

```rust
// Example: 3 parts — 200px, 300px, and everything else, from the left
status_bar.set_parts(&[200, 300, -1]);
```

The actual layout has 2 parts. Right after creation (`MainWindowInitializer`) it is the 1 part of `set_parts(&[-1])`, and `MainWindowLayout::layout_status_bar` rebuilds it each time the layout runs.

```rust
// main_window_layout.rs::layout_status_bar (essentials only)
let grip = GetSystemMetricsForDpi(SM_CXVSCROLL, theme.dpi);
let icon_area = CloudStatusIcons::required_width_px(theme.dpi) + grip;
let pt0 = (width - icon_area).max(100);
sb.set_parts(&[pt0, -1]);
sb.set_part_owner_draw(1);
```

- The width of the icon area reserved at the right end is computed from the number of icons by `CloudStatusIcons::required_width_px(dpi)`.
- Even though `SBARS_SIZEGRIP` is not specified, the `right` returned by `SB_GETRECT` for the last part is inside the right end by the width of the size grip. If `SM_CXVSCROLL` is not added to the reserved area, the leftmost icon is cut off.
- Part 1 is set to owner-draw again on every layout (because `set_parts` recreates the parts).

---

## 4. Displayed content

### Part 0 (text)

`StatusUiController::update_status_info` composes it (#680). Instead of a multi-part layout with native sunken borders, it composes the segments flatly into one part, separated by 4 spaces (the #670 Fluent policy).

| Condition | Display | Message ID |
| --- | --- | --- |
| During an incremental search (#2315) | The query (with the match mode, and a note of it while the mark search is temporarily switched on. No other segments are shown) | `status-search` / `status-search-tagged` |
| Waiting for the 2nd stroke of a two-stroke key (#1351) | The notation of the 1st key and how to cancel (no other segments are shown. Next to the search in priority, above the processing display. It has no timeout, so it keeps showing while waiting) | `status-key-prefix-pending` |
| A background job is running | Processing (no other segments are shown) | `status-processing` |
| Always, otherwise | The item count (excluding `..`) | `status-items` |
| During a quick filter (#642) | Visible / total (instead of the item count) | `status-items-filtered` |
| During a held filter (#1347) | The held matching word (right after the count. Only when the active tab holds one). With the setting that also applies it to operations (#2229), a different wording is used when there is a mask that actually reaches the operation | `status-held-filter` / `status-held-filter-scoped` |
| 1 or more selected, including a file | The selection count and the total size | `status-selection` |
| 1 or more selected, folders only | The selection count only | `status-selection-simple` |
| When a folder size was calculated (#39) | While scanning, "calculating... + progress so far"; after completion, the total | `status-folder-size-computing` / `status-folder-size` / `status-folder-size-partial` |
| Likewise (with a mask, #2229) | The same split as above with "(mask …)" appended. The masked one is a dedicated wording that takes priority over the caveat, and "partly unreadable" is attached to that wording | `status-folder-size-masked` / `status-folder-size-masked-computing` / `status-folder-size-masked-partial` |
| When the disk usage was calculated (#1481) | Replaces the `{$size}` of the same wording with "logical (occupied on disk)". When duplicates by hard links were removed, the count is appended too | `folder-size-with-allocated` / `folder-size-with-allocated-dedup` |
| Under a local drive | Free / total | `status-disk` |
| While auto update is paused (#1375) | Shown only while paused (it is a state of the whole window, so it goes toward the end without splitting the location-related segments) | `status-auto-update-paused` |
| Continuous path sync is on (#1432) | Shown only while on (same as above) | `status-nav-sync` |

The segments are ordered count → held filter → selection → folder size → disk → paused → path sync (`build_status_segments` and `push_nav_sync_segment`).

The "selection" in the table is **the same set as the target of operations** (the same rule as `Pane::get_selected_file_items`, #2424). If even one item is marked (checked), the marked rows are counted; otherwise the one row at the cursor is counted, and `..` is not counted. It is not the highlight — the highlight is effectively the single row at the cursor, so counting it would show "1 selected" no matter how many rows are marked, which would disagree with the number actually operated on by copy and delete. When the cursor is on `..` and nothing is marked, the selection segment itself is not shown.

The folder size (#39) is **the result of the last calculation**, not "the total of the selection". It is not cleared when the selection moves; it stays until the user moves to another location or starts the next calculation (`FolderSizeController` drops `UIState::folder_size`).

**It is shown only while looking at the pane and tab it was submitted from** (`folder_size_segment`). All the other segments of Part 0 are about the active tab of the active pane, so mixing in a total for another location would put the left pane's folder size next to the right pane's count. On switching to the other pane and on switching tabs it is **hidden rather than discarded** — going back returns to the same location, and the per-target values remain in that tab's size column, so it would be inconsistent if only the total disappeared. A tab switch just changes `active_tab_index` and calls `refresh_pane` (`NavKind::Replace`), so it is not caught by the discard on the navigation side (`moves_elsewhere`). It is placed right after the selection segment because the total size of the selection counts only the files, whereas this one counts down into the contents, and seeing them side by side makes the difference clear. A result that had an unreadable branch or a reparse point that was not followed always carries a note to that effect through `status-folder-size-partial` — showing a small number without a caveat would look like a value that counted the unreadable branches too. An interruption (a move or a recalculation) removes the whole segment. Leaving a partial total would leave a number smaller than the real one with the face of a final value.

The disk usage calculation (#1481) uses the same segment and only re-composes the string passed to `{$size}` with `folder-size-with-allocated(-dedup)` (the split between mask, calculating and caveat stays as is. The combinations of keys are not increased). The `-partial` caveat is also shown when there is a file whose allocation could not be obtained and was replaced by the logical size (`FolderSizeTotals::alloc_unknown`). This condition is for display only and is not included in `is_partial()` (whether it can be cached).

The disk capacity query (`GetDiskFreeSpaceExW`) is issued not on every selection change but only at the junctures that go through `StatusUiController::update_status_bar` (navigation completion, file operation completion, a directory watch change notification, and so on). The state is held by `UIState::disk_space` (`DiskSpaceState` in `window_state/disk_space.rs`).

The formatting `utils::format_disk_free_total` for `status-disk` and the start of the background query `utils::spawn_disk_probe` (which runs the query, with `with_fail_critical_errors`, on a `thread::Builder` worker; the status bar sends `disk_free_total` to it through `utils::spawn_disk_free_total`) are a single source shared with the free-space display of the drive bar (#881, [drive_bar.md](drive_bar.md) §6). The status bar shows only the **current drive**, and the comparison between drives is the job of the drive bar's dropdown.

#### Background query and delayed display (#1192)

**`GetDiskFreeSpaceExW` is not necessarily fast.** On a mapped network drive it measured 5,841ms when connected and cold (1ms when warm, 0ms for a local fixed disk), and the `std::path::Prefix::Disk` that `local_disk_query_path` lets through includes mapped network drives. Calling it synchronously on the UI thread froze the app for several seconds just by moving to a cold `L:\...`.

So the query is sent to a background thread, and **the UI thread does not wait**. The result returns to the UI thread through `AppMessage::DiskSpaceProbed` ([async_message_flow.md](../../architecture/async_message_flow.md)), and `StatusUiController::handle_disk_space_probed` rebuilds Part 0. The drive bar (#881) only needs to read the cache on the next user action, but the status bar shows it on the spot right after navigation, so the returning notification is needed. The capacity is not a value that changes by the second, so there is no harm in it appearing one beat late.

- **The displayed value is discarded only when the drive changes.** If it were cleared and re-shown on every folder move within the same drive, a slow drive would repeat "the capacity disappears and comes back". Conversely, keeping it when moving to another drive would show **another drive's number**, so it is always discarded there.
- **The query target is not rounded to the drive root.** `GetDiskFreeSpaceExW` looks at the volume that contains the given path, so with a directory mount point (another volume mounted at `C:\mnt\data`), rounding would yield the capacity of the other volume.
- **Queries for the same path are limited to one at a time** (`ProbeTicket`. The mark is lowered on `Drop`, so it is not left behind even when a thread could not be started). Directory watch change notifications arrive in bursts, so without the limit threads would pile up on a slow drive.
- **If the user has moved while the query was in flight, the result is discarded** (checked against the current path at receipt). With a drive in the 5.8-second class, "by the time it returns, we are somewhere else" happens routinely. A new query is running at the destination, so the correct value comes with that one.
- **`refresh_disk_space` must not be called from the receiving handler.** A new query would start and come back again, so the queries would never stop (re-composing Part 0 is enough for the update).
- **Redrawing is fine during an incremental search too.** During a search the composition of Part 0 returns the search display, so the display of the query being typed does not disappear (see below).

#### Display during an incremental search (#2315)

**Part 0 is written in exactly one place, `update_status_info`**, and whether a search is in progress is looked at by the composition (`status_part0_text`), which returns `SearchController::search_status_text` during a search. The search side (`keyboard/search.rs`) does not write it directly either; it just calls `update_status_info` every time the query changes, and the string of the search display is built by `SearchController::search_status_text` (`search_controller.rs`). The end of the search (`end_search`) also calls `update_status_info` itself to return to the count display (it is not left to the cleanup of each caller).

It used to be that the search side wrote directly with `set_text` and made other writers hold back (`may_repaint_status_part0`). This stood on the premise that "the search writes after the selection change notification it causes itself, so it wins", but the list view sends selection changes together as `ILVN_COMMAND_TARGET_CHANGED` at **the exit of the next message (`WM_PAINT` in measurement)**, so the notification arrives **after** the search has written. In a search where the cursor moves to a matching item, the count display overwrote the query display every time (#2315). The form where each writer is made to hold back leaks whenever a writer is added, so it was replaced with a single priority in the composition. The search display takes priority over the processing display of a background job (what the user typing wants to see is the query, and the processing count returns when the search ends = 3 seconds after the last search operation, by the reset timer).

### Part 1 (owner-draw)

`CloudStatusIcons` draws the connection-state icons of the cloud services right-aligned. It manages the 6 services M365 / OneDrive (personal) / Google Drive / Dropbox / Box / pCloud, and draws only the connected ones. The tooltip shows the connected user name, and when it cannot be obtained it shows just "Connected" (`status-*-connected` / `status-*-connected-anonymous`).

The sign-in state is shared by every window, so a sign-in, a sign-out (the menu or a credentials change in the settings) and a session lost to a failed background token refresh refresh the icons of **every window**, not only the one where it happened: the window where it happened posts `AppMessage::HeldFsChanged` (`SignedIn` / `LoggedOut` / `SessionLost`) to the others, and `FsInvalidationController::apply` refreshes their status bar (#3141). A session lost to a failed **on-demand** refresh inside a file system — or to an expired token with no refresh token that a file operation found (#3162) — has no such window, so `AppMessage::OnDemandSessionLost` is posted to every window and each refreshes its own (#3151).

---

## 5. Public methods

| Method | Definition | Description |
| --- | --- | --- |
| `new(parent, id)` | Inherent | Creates the control. `id` is the control ID (`id::STATUS_BAR`) and is passed as an `HMENU` |
| `get_handle()` | Inherent / trait | Returns the `HWND`. The position and size are given by `windows/main_window_layout.rs` passing this handle to `DeferWindowPos` (the control-side `resize()` was removed in #1194) |
| `set_parts(widths)` | Inherent / trait | Sets the array of part widths |
| `set_part_text(part, text)` | Inherent / trait | Sets the text of the given part |
| `set_text(text)` | Inherent / trait | Sets the text of part 0 |
| `set_part_owner_draw(part)` | Inherent | Makes the given part owner-draw (§6) |
| `get_part_rect(part)` | Inherent | Returns the rectangle (client coordinates) of the given part |
| `apply_theme(theme)` | Inherent | Takes the colors of the dark theme (`None` in light and high contrast) and redraws |
| `background()` | Inherent | The surface color while the bar draws itself; `None` = the common control's own. Passed to `CloudStatusIcons::draw` |
| `apply_font(font)` | Trait only | Applies the font with `WM_SETFONT` |

"Trait" refers to `StatusBarOperation` in `components/specs.rs`.

The current calls have the following discrepancies.

- **The font does not go through `apply_font`.** `UIComponents::status_bar` is held as the concrete type `Option<StatusBar>`, not as a trait object, so the actual font application is done by `LayoutController::apply_theme_all` sending `WM_SETFONT` (the Caption font) directly to the `HWND`. `apply_font` has no callers.
- **`get_part_rect` has no callers either.** `cloud_status_icons.rs` has its own private helper, separate, for getting the rectangle of Part 1.
- Because this is a library crate (`src/lib.rs` exposes each module as `pub`), these are not detected as `dead_code`.

---

## 6. Owner-draw

`set_part_owner_draw(part)` sends `SB_SETTEXTW` with `SBT_OWNERDRAW` (`0x1000`) ORed into the `WPARAM`. From then on the drawing of that part is done not by the control itself but by `WM_DRAWITEM`, which reaches the parent window.

```
MainWindowLayout::layout_status_bar
  └─ sb.set_part_owner_draw(1)          Make Part 1 owner-draw
       ↓ (when the part is redrawn)
The common control, or `paint` of the subclass in the dark theme (#3504), sends WM_DRAWITEM
       ↓
MainWindow::wnd_proc  WM_DRAWITEM
  └─ Is DRAWITEMSTRUCT.hwndItem == status_bar.get_handle()?
       └─ CloudStatusIcons::draw(dis, sb.background())   Fill the background + draw the connected icons
            → returns LRESULT(1)
```

The background is `background()` in the dark theme and `COLOR_BTNFACE` otherwise.

`CtlType` is not used for the discrimination because the common-control status bar sends `CtlType = 0`, which does not match `ODT_STATUS` (5). The comparison is by `hwndItem`.

`CloudStatusIcons::update_state` computes the icon placement from right to left, based on the rectangle obtained by `SB_GETRECT` (Part 1), and prompts a redraw with `InvalidateRect`.

---

## 7. Win32 messages

| Message | Sender | Purpose |
| --- | --- | --- |
| `SB_SETPARTS` | `set_parts` | Sets the number of parts and the right-edge X of each |
| `SB_SETTEXTW` | `set_part_text` | Sets the text of the given part |
| `SB_SETTEXTW` + `SBT_OWNERDRAW` | `set_part_owner_draw` | Sets the given part to owner-draw |
| `SB_GETRECT` | `get_part_rect` (no callers) / the subclass's `paint` / the private helper in `cloud_status_icons.rs` | Gets the rectangle of the given part |
| `WM_SETFONT` | `apply_font` (no callers) / `LayoutController` | Applies the font |
| `WM_DRAWITEM` | (received by the parent window) | A request to draw an owner-draw part |
| `SB_GETPARTS` / `SB_GETTEXTLENGTHW` / `SB_GETTEXTW` / `WM_GETFONT` | the subclass's `paint` | Reads what to draw in the dark theme |
| `WM_PAINT` / `WM_ERASEBKGND` / `WM_PRINTCLIENT` | (received by the subclass) | Drawing in the dark theme ([theme.md §5.3](theme.md#53-menu-bar-and-status-bar-3504)). Without colors they go to the common control |
| `WM_NCDESTROY` | (received by the subclass) | Removes the subclass and releases its reference to the colors |

---

## 8. Dependencies

| Depends on | Purpose |
| --- | --- |
| `window_state/ui_components.rs` | Held inside `UIComponents` as `Option<StatusBar>` (the concrete type) |
| `components/specs.rs` | Implements `StatusBarOperation` |
| `windows/main_window_initializer.rs` | Creation and initial part setup |
| `windows/main_window_layout.rs` | Placement of height and width, and the rebuild into 2 parts |
| `window_state/status_ui_controller.rs` | Updating the text of Part 0 and the state of Part 1 |
| `window_state/disk_space.rs` | The acquisition state of the free disk space in Part 0 (background query and holding the displayed value, #1192) |
| `components/cloud_status_icons.rs` | Drawing of the Part 1 icons and the tooltip |
| `windows/main_window.rs` | Dispatches `WM_DRAWITEM` to `CloudStatusIcons::draw` |
| `window_state/layout_controller.rs` | Applying dark mode and applying the font |
| `keyboard/search.rs` | Calls `update_status_info` every time the query changes (Part 0 is written only in `update_status_info`. The string of the search display is `SearchController::search_status_text`. It cannot be seen while hidden, #1505) |
| `window_state/search_controller.rs` | `search_status_text`, the string of Part 0 during a search (#2315) |
| `window_state/layout_controller.rs` | Reflecting show / hide (`apply_bar_visibility`, #1505) |

---

## 9. Resource management

- `handle` is destroyed automatically along with the destruction of the parent window.
- `CloudStatusIcons`, which draws Part 1, is a separate component and releases its `HICON`s (5 of them) and the tooltip window in its own `Drop`.
