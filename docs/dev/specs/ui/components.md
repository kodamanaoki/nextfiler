# UI Component Catalog

## Overview

A list of the UI components. Most of them live under `src/presentation/components/`, but the file list and the folder tree are handled by the unified owner-draw view `src/presentation/itemviews/` (`ItemListView`). For those with a dedicated specification, follow the specification column (for those with `—` in the column, this document is the only description).

The controls inside dialogs belong to `src/presentation/dialogs/` and are not covered here (the exception is `DateTimeField`: its implementation is in `components/`, but only dialogs use it).

---

## Component list

| Component | Implementation | Specification | Window class | Trait |
| --- | --- | --- | --- | --- |
| ListView | `itemviews/item_list_view.rs` | [listview.md](listview.md) | Own `NextFilerItemListView` (list mode) | `ListViewOperation` |
| TreeView | `itemviews/item_list_view.rs` | [treeview.md](treeview.md) | Own `NextFilerItemListView` (tree mode) | `TreeViewOperation` |
| TabControl | `components/tab_control.rs` | [tab_control.md](tab_control.md) | Own `NextFilerTabBar` | `TabControlOperation` |
| AddressBar (Omnibar #644) | `components/address_bar.rs` | [address_bar.md](address_bar.md) | System `COMBOBOX` (`CBS_DROPDOWN` / `WS_BORDER` / `WS_VSCROLL`) | `AddressBarOperation` |
| BreadcrumbBar (#676) | `components/breadcrumb_bar.rs` | [address_bar.md](address_bar.md) | Own `NextFilerBreadcrumbBar` | `BreadcrumbBarOperation` |
| Toolbar = command bar (#677) | `components/toolbar.rs` | [toolbar.md](toolbar.md) | Own `NextFilerCommandBar` | `ToolbarOperation` |
| DriveBar (#832) | `components/drive_bar.rs` | [drive_bar.md](drive_bar.md) | Own `NextFilerDriveBar` | `DriveBarOperation` |
| HomeView (#681) | `components/home_view.rs` | [home_view.md](home_view.md) | Own `NextFilerHomeView` (`WS_CHILD` / `WS_VSCROLL`) | None (held directly by the pane) |
| StatusBar | `components/status_bar.rs` | [status_bar.md](status_bar.md) | System `STATUSCLASSNAMEW` (`CCS_NORESIZE`) | `StatusBarOperation` |
| CloudStatusIcons | `components/cloud_status_icons.rs` | [status_bar.md](status_bar.md) | No window class of its own (draws directly into the status bar's owner-draw part) + `TOOLTIPS_CLASS` | None |
| PreviewHost (#795. The [Details \| Preview] tab, #1507, is `preview_host/info_view.rs`) | `components/preview_host.rs` | [preview_pane.md](preview_pane.md), [info_pane.md](info_pane.md) | Own `NextFilerPreviewHost` (`WS_CHILD`) | None |
| PreviewWindow (#1443) | `components/preview_window.rs` | [preview_pane.md](preview_pane.md) §10 | Own `NextFilerPreviewWindow` (an owned `WS_POPUP` with a caption and a sizing frame) | None |
| ToastNotification | `components/toast_notification.rs` | [toast_notification.md](toast_notification.md) | Own `NextFilerToast` (`WS_POPUP` ×N) | None |
| InfoTip (#896) | `components/info_tip.rs` | — | Own `NextFilerInfoTip` (`WS_POPUP`) | None |
| PopupMenu (#853) | `components/popup_menu.rs` + `components/menu_builder.rs` | [popup_menu.md](popup_menu.md) | Own `NextFilerPopupMenu` (`WS_POPUP` ×N) | None (`MenuBuilder` opens it directly) |
| Tooltip | `components/tooltip.rs` | [toolbar.md](toolbar.md) | System `TOOLTIPS_CLASS` | None |
| SplitDropOverlay (#1497) | `components/split_drop_overlay.rs` | [tab_control.md](tab_control.md) §8.4.2 | Own `NextFilerSplitDropOverlay` (an owned `WS_POPUP` + `WS_EX_LAYERED`. It does not take the mouse, thanks to `WS_EX_TRANSPARENT`) | None |
| DateTimeField (#996) | `components/date_time_field.rs` | [dialogs/properties.md](dialogs/properties.md) | Own `NextFilerDateTimeField` | `DateTimeFieldOperation` |

- The window class names are the actual strings passed at class registration, and all are aligned to the `NextFiler` prefix (#1662. The spelling is pinned mechanically by `tests/product_name_test.rs`).
- **Things that have no window are not listed in this table.** `components/notification_history.rs` (#1411. The record of notifications that `ToastManager` holds) lives under `src/presentation/components/`, but it is pure data that takes no part in drawing or input, so it appears only in the ownership diagram below. Other examples of pure data without a window are `job_history.rs` (#2020. The record of completed jobs), `job_list.rs` (#2019), `undo_history.rs` (#1463), `path_completion.rs` / `path_completion_session.rs`, `omnibar.rs` (`OmnibarMode`), `view_factory.rs` and so on (for the full list, the files in `components/` are canonical).
- **Implementing a trait does not mean it can be swapped.** Only 5 are held as `Box<dyn ...>`: ListView / TreeView / TabControl / AddressBar / Toolbar. BreadcrumbBar, StatusBar and DateTimeField are held as concrete types on the holder's side, so the trait stays a declaration of the interface and there is no room to swap in a mock for tests (DriveBar is exposed by `ToolbarOperation::get_drive_bar` as `&dyn DriveBarOperation`, so it can be reached by swapping the whole Toolbar).

---

## Dependencies between components

The following is the **Rust ownership** (the Win32 parent-child relationship is a separate thing, as described below).

```text
MainWindow (HWND / GWLP_USERDATA → WindowState)
└─ WindowState
    ├─ services: WindowServices (FileSystem / JobManager / DialogService …)
    └─ ui: UIState
        ├─ ui_components: UIComponents
        │   ├─ address_bar: Box<dyn AddressBarOperation> → AddressBar (COMBOBOX)
        │   ├─ breadcrumb_bar: BreadcrumbBar (visible exclusively with address_bar, in the same rectangle)
        │   ├─ omnibar_mode: OmnibarMode (#644. Decides the meaning of address_bar and its swap with the breadcrumbs)
        │   ├─ toolbar: Box<dyn ToolbarOperation> → Toolbar
        │   │   ├─ drive_bar: DriveBar
        │   │   └─ tooltip: Tooltip
        │   ├─ status_bar: StatusBar
        │   ├─ cloud_status_icons: CloudStatusIcons (draws into the owner-draw part of status_bar)
        │   ├─ preview_window: PreviewWindow (#1443. Exists only while the preview is floating; the host is moved into it)
        │   └─ preview_host: PreviewHost (#795. Created lazily when the preview pane is ON)
        │       ├─ text_body: TextBody (#1362. A read-only EDIT that carries the body text)
        │       ├─ find: FindBar (#1362. The band for search within the body. An EDIT with a single input field)
        │       └─ handler_sessions: SessionTable (#1363. Holds the creation deadline and the isolation for hosting IPreviewHandler outside the UI thread)
        ├─ pane_manager: PaneManager
        │   └─ panes: Vec<Pane> (1 for a single pane, 2 for the two-pane view)
        │       ├─ tab_control: Box<dyn TabControlOperation> → TabControl
        │       └─ tabs: Vec<Tab>
        │           └─ list_view: Box<dyn ListViewOperation> → ItemListView (list mode)
        │               └─ InfoTip (#896. The window is not created until the first display)
        ├─ tree_view_state: TreeViewState
        │   └─ view: Box<dyn TreeViewOperation> → ItemListView (tree mode)
        ├─ toast_manager: ToastManager → NextFilerToast ×N
        │   └─ history: NotificationHistory (#1411. The record of notifications shown. It has no window)
        ├─ job_history: JobHistory (#2020. The record of completed jobs. It has no window)
        └─ panels: Vec<Box<dyn Panel>> (#483. AddressBarPanel / TreeViewPanel)
```

- **The Win32 parent-child relationship does not match the diagram above.** `DriveBar` is owned by `Toolbar` in Rust, but as a window it is not a child of the command bar but a child of the main window (`WS_CHILD`) (it is created directly under the `parent` that `Toolbar::new` received, so it is a sibling of the band). The `PreviewHost` of the preview pane is likewise a child of the main window, not a child of the pane, while it is docked on the right. While the preview is shown in the floating window (#1443), `PreviewHost::set_parent` moves it under `PreviewWindow` (`components/preview_window.rs`, a `WS_POPUP` owned by the main window), and it returns to the main window when that window is destroyed ([preview_pane.md §10](preview_pane.md#10-floating-window-1443)).
- **A `WS_POPUP` window has an owner, not a parent.** Even with the same arguments to `CreateWindowExW`, it is interpreted as the parent for `WS_CHILD` and as the owner for `WS_POPUP`. Toasts, InfoTip, `PreviewWindow` (#1443) and `Tooltip` (two of them: one for the command bar and one for `CloudStatusIcons`) fall under this, and in every case the owner is the main window. **`Tooltip` is owned by `Toolbar` in Rust, but it is not a child window like `DriveBar`** (the tool itself is registered to the rectangle of the target window with `TTF_SUBCLASS`).
- **The children of `PreviewHost` are also Win32 child windows** (#1362). The body's `TextBody` and the search bar's `FindBar` are both `WS_CHILD` EDITs of the host, and unlike the two above (`DriveBar` / `Tooltip`), the Rust ownership and the Win32 parent-child relationship agree. The host returns the background and text colors in `WM_CTLCOLOREDIT`, and only for the scroll bar does it switch `SetWindowTheme` between light and dark (because `WM_CTLCOLOREDIT` has no effect on the non-client area).
- **The holder of `IPreviewHandler` (#1363) is also a Win32 child.** `handler_session.rs` creates a `WS_CHILD` `Static` as a child of `PreviewHost`, and the handler draws into it with `SetWindow`. The holder is **created on a worker thread**, so from the moment it is created it is tied to that thread's window, and synchronous window operations on the UI side (such as destroying the host) come to wait for that thread. The handler's initialization (opening the file with synchronous I/O) is finished before the holder is created, so that the UI does not stop as well.
- **There is only one `PreviewHost`** (`UIComponents::preview_host`). Formerly the Quick Look popup (#40) laid another one over its whole client area, and while it was open that one took away the drawing target, but #1531 abolished the popup itself and unified on the preview pane.
- `Panel` (#483) does not own components. It is a thin adapter that holds the active URL and, when it changes, makes the address bar / tree update through `PanelContext`.
- `ItemListView` is **the same implementation of the same window class** for the list and the tree, and only the mode differs. The list has one per tab, and the tree has one for the whole window. The internal state that holds the `InfoTip` is also common to both modes, but only the list shows the tip, so not a single popup is created on the tree side.

---

## Message flow

### Tab click

```
User clicks tab
  ↓
TabControl WM_LBUTTONUP → send_app_message() (SendMessageW, synchronous)
  ↓
MainWindow WM_APP_DISPATCH → app_messages::handle → AppMessage::TabSelected
  ↓
on_tab_selected() (main_window/app_messages.rs)
  ↓
Hide the old tab's ListView → update Pane::active_tab_index → show the new tab's ListView
  ↓
Re-enumerate with NavigationController::refresh_pane()
```

Notifications originating from child windows (`CloseTab` / `TabSelected` / `ShowCommandOverflow` / `BreadcrumbSegmentClicked` / `BreadcrumbEditRequested` / `TabSplitHover` during a tab drag (#1497. The return value says whether it is a drop target for splitting into two panes), and so on) are sent synchronously because the destination's parent is always valid. The exception is the breadcrumbs' `BreadcrumbFlyoutRequested` (#825), which is posted because the parent's handling rewrites the state of that bar. There are also others that are posted from the child's side (`InfoPaneAction` of the details panel (`preview_host.rs`, #1507), `PreviewHandlerSettled`, which reports the outcome of handler creation (#1363), `RunUserCommandAlias` of the mouse gesture (`gesture.rs`, #1436), and so on). For details, see [async_message_flow.md](../../architecture/async_message_flow.md).

### File double-click

```
User double-clicks file (the Enter key is the same)
  ↓
ItemListView sends WM_NOTIFY (ILVN_ITEM_ACTIVATED) to the parent
  ↓
listview_notify_handler::handle_item_activated()
  ↓
Branch on the item's FileType
  ├─ ParentDir  → NavigationController::navigate_go_up_ignoring_filter() (#1442. It is an operation of selecting a row and opening it, so it moves as is even during a quick filter)
  ├─ Directory  → listview_notify_handler::open_directory_listing_item() (the rules for the destinations of search results and ID-based clouds are held by VirtualPath::child_for_listing_item) → navigate_to_path()
  ├─ Archive    → VirtualPath::enter_archive() → navigate_to_path()
  └─ File, etc. → FileExecuteController::open_file_item() (the capability-based branching of #857)
  ↓ (directory kinds)
NavigationController::request_navigation() → JobManager::request_list_directory() (Concurrent lane)
  ↓
Worker → AppMessage::ListDirPartial / ListDirComplete (PostMessageW, asynchronous)
  ↓
DirectoryListingController::handle_list_dir_partial / handle_list_dir_complete
  ↓
Swap the ItemModel with ListViewOperation::set_model() (the only place the list is held, #625)
```

Enumeration is displayed progressively (#533), so `set_model` is called not only at completion but also on receiving the first partial batch. After that, the partials of the same job are appended to the model.

---

## Common implementation patterns

### The GWLP_USERDATA pointer pattern

The own window classes store a raw pointer to their state in `GWLP_USERDATA` (the exception is `SplitDropOverlay` (#1497), which keeps it in a `thread_local!` because there is only one window per thread, and does not use `GWLP_USERDATA`). There are **3 ways of placing and releasing it**, and which one is used changes "when it becomes null".

| Type | How the pointer is placed | Release | Where used |
| --- | --- | --- | --- |
| A: the Rust side holds the `Box` | `SetWindowLongPtrW` **after** `CreateWindowExW` (the `Box` is a field of the wrapper struct) | Just set the pointer to 0 in the wrapper's `Drop` (the `Box` is dropped as usual) | `TabControl` / `BreadcrumbBar` / `DriveBar` / the command bar / `HomeView` (`home_view.rs`) |
| B: passed via `lpCreateParams` | `Box::into_raw` into the last argument of `CreateWindowExW`, `SetWindowLongPtrW` in `WM_NCCREATE` | Set the pointer to 0 in `WM_DESTROY`, then `Box::from_raw` | `ToastNotification` / `PreviewHost` / `ItemListView` |
| C: `Box::into_raw` after creation | `SetWindowLongPtrW(..., Box::into_raw(state))` after `CreateWindowExW` | `Box::from_raw` in `WM_NCDESTROY` (`DateTimeField`) / `WM_DESTROY` (`InfoTip` / `PopupMenu`) | `DateTimeField` / `InfoTip` / `PopupMenu` (`popup_menu/window.rs`) |

```rust
// A: the wrapper holds the Box, and only a borrowed pointer is handed to the window
let mut state = Box::new(State::new());
SetWindowLongPtrW(handle, GWLP_USERDATA, state.as_mut() as *mut State as isize);
// … on the Drop side
SetWindowLongPtrW(self.handle, GWLP_USERDATA, 0);

// B: hand ownership to the window and take it back on destruction
// CreateWindowExW(..., Some(Box::into_raw(state) as *mut _))
WM_NCCREATE => {
    let create = &*(lparam.0 as *const CREATESTRUCTW);
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
}
WM_DESTROY => {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
    if !ptr.is_null() {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0); // detach first
        drop(Box::from_raw(ptr));
    }
}

// The retrieving side is common regardless of the type
let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
if state.is_null() { return DefWindowProcW(hwnd, msg, wp, lp); }
```

- **The null guard is mandatory.** For B, only the time before `WM_NCCREATE` is null, but **A and C place the pointer after returning from `CreateWindowExW`, so every message that arrives during creation (`WM_NCCREATE`, `WM_CREATE`, `WM_SIZE`, and so on) sees null**.
- On release, **always set the pointer to 0 before dropping the `Box`**. This prevents messages that arrive after destruction from touching freed memory. A is the same for the same reason: the pointer is removed before `DestroyWindow`.
- `InfoTip` rebuilds and swaps its state on every display, and frees the old state on the spot at the swap (because it holds a font).

### DPI scaling

Pixel dimensions are in principle handled at a 96 dpi basis and converted to the current DPI at draw / layout time. Named constants have a two-tier placement: **the common layout constants related to window placement** are in `layout` of `presentation/constants.rs` (`TOOLBAR_HEIGHT` / `STATUS_BAR_HEIGHT` / `header_band_height`, and so on), and **component-specific dimensions are inside each implementation's file** (`PAD_X` / `MAX_CONTENT_WIDTH` in `info_tip.rs`, `TOAST_WIDTH` in `toast_notification.rs`, `PADDING` in `preview_host.rs`, `SPIN_WIDTH` in `date_time_field/renderer.rs`, and so on).

However, **not everything is a named constant**. One-off dimensions are written as literals, such as `scale(4)` in `drive_bar/layout.rs`, `20 * dpi as i32 / 96` in `preview_host.rs`, and the character-width approximation `8 * dpi / 96` in `breadcrumb_bar.rs`. As long as the convention of writing at a 96 dpi basis and converting is kept, turning them into constants is not required.

```rust
// Theme::scale and each component's private helper both use this expression
fn scale(px: i32, dpi: u32) -> i32 {
    px * dpi as i32 / 96
}
```

A DPI change is detected by `WM_DPICHANGED` of the main window and distributed in the following order (`main_window/layout.rs`).

1. Update the `Theme`'s DPI with `ThemeState::update_dpi()`, re-attach the title bar and taskbar icons at the size of the new DPI (`icon_helper::apply_app_icon`, #2193), and recreate the fonts
2. `SetWindowPos` to the suggested rectangle that Windows passes in
3. `LayoutController::apply_theme_all()` distributes it to each component
4. `CloudStatusIcons::on_dpi_change()` / `ToastManager::update_dpi()`
5. Re-layout with `MainWindowLayout::layout()`

**The names of the receiving methods are not unified** (`BreadcrumbBar::set_dpi` / `PreviewHost::update_dpi` / the `dpi` argument of `ToolbarOperation::apply_theme` / `CloudStatusIcons::on_dpi_change`). A theme switch (`WM_SETTINGCHANGE` / `WM_THEMECHANGED`) also goes through the same `apply_theme_all`, so the self-drawn components receive colors and DPI through this single route.

Also, when stacking up several dimensions, **scale term by term and then sum** (`constants::layout::header_band_height`). If the total were scaled at once, it would be off by 1px from the per-term rounding, and a seam would appear at the boundary between the band and the body.

### Thread safety

When updating the UI from a background thread, use only `post_app_message()` (`PostMessageW`, asynchronous). `send_app_message()` (`SendMessageW`, synchronous) is dedicated to child-window → parent notifications on the UI thread. Both carry through the single `WM_APP_DISPATCH`, placing the raw pointer of a `Box<AppMessage>` in `LPARAM`, which the receiving side reclaims exactly once (#685).

---

## Related files

| File | Role |
| --- | --- |
| `src/presentation/components/specs.rs` | The component trait definitions |
| `src/presentation/constants.rs` | The common layout constants (96 dpi base values) and the header band height calculation |
| `src/presentation/theme.rs` / `src/presentation/theme/` | Theme, color tokens, typography, DPI |
| `src/presentation/glyph_icon.rs` | A helper that draws Segoe Fluent Icons glyphs and own icons (SVG, #2607) into an `HICON` (the icons of the self-drawn bars) |
| `src/presentation/text_draw.rs` | A common wrapper for `DrawTextW` (eliminates the access violation on an empty string, #1073) |
| `src/presentation/text_ellipsis.rs` | Middle ellipsis that keeps the extension. It is not in `DT_*`, so the string is built before drawing (the name column of the list and the label of the grid, #1470 / #1554) |
| `src/presentation/icon_helper.rs` | Shell icon retrieval utilities and the app icon (main window, dialogs, tray, #2193) |
| `src/presentation/dark_mode.rs` | A wrapper for the dark mode API |
| `src/presentation/panels.rs` | The `Panel` trait and `PanelHost` (#483) |
| `src/presentation/windows/main_window/app_message.rs` | The definition of the `AppMessage` enum and the carriage by `WM_APP_DISPATCH` |
| `src/presentation/windows/main_window/app_messages.rs` | The receiving dispatch of `AppMessage` |
| `src/presentation/windows/listview_notify_handler.rs` | The receiver of the list's `ILVN_*` notifications |
| `src/presentation/windows/treeview_notify_handler.rs` | The receiver of the tree's `ILVN_*` notifications |
| `src/presentation/windows/window_state/ui_components.rs` | The `UIComponents` struct |
| `src/presentation/windows/window_state/layout_controller.rs` | Distributes the theme and DPI to each component |
| `src/presentation/windows/window_state/tab.rs` | The `Tab` struct (holds the ListView) |
| `src/presentation/components/pane.rs` | The `Pane` struct (holds the TabControl and a `Vec<Tab>`) |
