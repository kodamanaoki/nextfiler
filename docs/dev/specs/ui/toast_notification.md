# ToastNotification Specification

## 1. Overview

`ToastManager` shows the result of an operation (copy complete, an error, and so on) as a popup notification at the lower left of the window. Multiple toasts are displayed stacked and are removed automatically after a certain time. They can also be closed immediately by a click — a press and release on the toast itself: the release of a press made elsewhere does not close it (#3330; a toast can appear under the cursor between the press and the release, for example when expanding a tree node with ▶ fails within milliseconds). A URI can also be opened on a click (used to guide the user to the release page in the update notification of #803).

- **Window class:** the custom `NextFilerToast` (class style `CS_DROPSHADOW`, class cursor `IDC_ARROW` [#1746, §9])
- **Window style:** `WS_POPUP` / extended style `WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`
- **Implementation file:** `src/presentation/components/toast_notification.rs`

Thanks to `WS_EX_NOACTIVATE` and `SW_SHOWNA` at display time, the active window and the focus do not move even when a toast appears (a notification that gets in the middle of typing does not steal keystrokes). `WS_EX_TOOLWINDOW` is to keep it from appearing on the taskbar / in Alt+Tab, and `WS_EX_TOPMOST` is to put it frontmost so that it is not hidden behind other windows.

The colors are derived from the color tokens (#671) and follow the theme (light / dark / high contrast) (§4). `CS_DROPSHADOW` is attached because the theme-derived background and border are only a few levels away from the surface behind them, so the sense of floating is produced not by the colors but by the OS drop shadow (#1108). It is handled the same as the InfoTip (#896), an own popup of the same type.

---

## 2. Structure

```rust
pub struct ToastManager {
    parent: HWND,
    bottom_offset: i32,
    dpi: u32,
    colors: ToastColors,
    active_toasts: Vec<HWND>,
    pending: Vec<ToastOptions>,
    history: NotificationHistory,
}

pub struct ToastOptions {
    pub message: String,
    pub kind: ToastKind,
    pub duration_ms: Option<u32>,
    pub click_uri: Option<String>,
}

pub enum ToastKind { Info, Success, Warning, Error }

pub struct ToastColors {
    pub bg: COLORREF,
    pub text: COLORREF,
    pub border: COLORREF,
    pub info: COLORREF,
    pub success: COLORREF,
    pub warning: COLORREF,
    pub error: COLORREF,
    pub high_contrast: bool,
}
```

| Field | Type | Description |
| --- | --- | --- |
| `parent` | `HWND` | The parent window handle (used for position calculation) |
| `bottom_offset` | `i32` | The height of the status bar and the like (px at 96dpi) |
| `dpi` | `u32` | The current DPI. It is taken from `GetDpiForWindow(parent)` at creation, and afterwards `WM_DPICHANGED` replaces it with `update_dpi` |
| `colors` | `ToastColors` | The colors derived from the current theme. Replaced with `apply_theme` |
| `active_toasts` | `Vec<HWND>` | The list of window handles of the toasts being displayed |
| `pending` | `Vec<ToastOptions>` | Notifications that arrived while the main window was not on the screen. Both hidden (#2200) and minimized (#2206). They are shown in order of arrival when it returns to the screen. §11 |
| `history` | `NotificationHistory` | The record of the notifications shown (#1411). §10 |

---

## 3. Layout constants (at 96dpi)

| Constant | Value | Description |
| --- | --- | --- |
| `TOAST_WIDTH` | 320px | Toast width |
| `TOAST_HEIGHT` | 56px | The minimum height of a toast (if the text is up to 2 lines it is this height. It grows from the 3rd line) |
| `TOAST_MARGIN` | 16px | Margin from the left edge |
| `TOAST_SPACING` | 8px | Gap between toasts |
| `TOAST_ACCENT_WIDTH` | 6px | Width of the accent bar at the left edge |
| `TOAST_TEXT_VERTICAL_PADDING` | 12px | Top and bottom margin of the wrapped text (2 lines 32px + top and bottom 12px = minimum height 56px) |
| `TOAST_MAX_TEXT_LINES` | 8 lines | The upper limit of lines to which the window grows |
| `TOAST_TEXT_LEFT_PADDING` | 16px | From the left edge to the left edge of the text (= `TOAST_ACCENT_WIDTH` 6px + margin 10px). In high contrast it is 34px (glyph left margin 10px + glyph 16px + gap 8px) |
| `TOAST_TEXT_RIGHT_PADDING` | 10px | Margin at the right edge of the text |
| `TOAST_GLYPH_SIZE` | 16px | One side of the kind glyph in high contrast |
| `TOAST_GLYPH_LEFT_PADDING` | 10px | The left margin of the glyph in high contrast |
| `TOAST_GLYPH_TEXT_GAP` | 8px | The gap between the glyph and the text in high contrast |
| `TOAST_DEFAULT_DURATION_MS` | 3000ms | Default display time |

The left margin of the text is returned by `text_left_padding(high_contrast)` (in high contrast no accent bar is drawn and the glyph is placed at that position, so it shifts to the right).

The message is in the Caption of the type ramp (Segoe UI Variable Small 12px, #673), and is drawn wrapped within the width after subtracting the left and right margins (#2772). The format is `TOAST_TEXT_FORMAT`, and the measuring side (`measure_message`) and the drawing side (`paint_toast`) use the same one.

- `DT_WORDBREAK`: wraps by width. Japanese breaks per character even without spaces.
- `DT_EDITCONTROL`: breaks a long word without spaces (a path or URL) within the width. With `DT_WORDBREAK` alone the word does not break and sticks out to the right of the rectangle.
- `DT_NOPREFIX`: does not eat the `&` of a name as an instruction for an underline.

`DT_END_ELLIPSIS` is added only on the drawing side. If it were attached on the measuring side, `DT_CALCRECT` could return a rectangle of the elided form instead of wrapping.

The height of the window is decided from the wrapped text. Up to 2 lines it is the minimum height (`TOAST_HEIGHT` 56px), from the 3rd line it grows one line at a time, and it tops out at `TOAST_MAX_TEXT_LINES` (8 lines). `TOAST_TEXT_VERTICAL_PADDING` is taken at the top and bottom, and the band of characters is placed at the vertical center of the window. What goes beyond 8 lines has `…` at the end of the last line. The full text can be read in the notification history (#1411, §10).

---

## 4. Color specification

The colors are derived from the color tokens (#671) by `ToastColors::from_tokens(&ColorTokens)`. No hard-coded color values are held (#1108).

| `ToastColors` | Source token | Purpose |
| --- | --- | --- |
| `bg` | `solid_background_base` | Body background. It floats above the list, so the lowest-layer background is used rather than the content layer (handled the same as the InfoTip) |
| `text` | `text_primary` | The message, and the kind glyph in high contrast |
| `border` | `control_stroke_default` | The 1px border line around the outside |
| `info` | `system_fill_attention` | The accent of `ToastKind::Info` |
| `success` | `system_fill_success` | The accent of `ToastKind::Success` |
| `warning` | `system_fill_caution` | The accent of `ToastKind::Warning` |
| `error` | `system_fill_critical` | The accent of `ToastKind::Error` |
| `high_contrast` | `high_contrast` | If true, no accent bar is drawn and it switches to the kind glyph |

### Distinguishing `ToastKind`

| Theme | Means of distinction | Effective value (with the default accent) |
| --- | --- | --- |
| Light | The color of the accent bar at the left edge | Info `#005FB8` / Success `#0F7B0F` / Warning `#9D5D00` / Error `#C42B1C` |
| Dark | Same as above | Info `#60CDFF` / Success `#6CCB5F` / Warning `#FCE100` / Error `#FF99A4` |
| High contrast | The **shape of the glyph** at the left edge | Info `InfoSolid` / Success `CompletedSolid` / Warning `Warning` / Error `StatusErrorFull` |

The reason for giving up color in high contrast is that the color scheme is built on the two values "visible / invisible" and cannot be painted in 4 colors. `ColorTokens::high_contrast` collapses the 4 `SystemFillColor*` to `COLOR_HOTLIGHT` (it is tilted to the side where trying to separate by color does not separate), and the glyph takes charge of the distinction. The glyph is drawn with `text` (= `COLOR_WINDOWTEXT`).

### Reflecting a theme change

`LayoutController::apply_theme_all` distributes the new colors to `ToastManager::apply_theme`. **A toast being displayed keeps the colors frozen at its creation** and finishes its lifetime (3 seconds by default), and from the next toast shown the new colors apply. This is the same as the policy of the dialogs (#903) that "an open window freezes the mode at its creation".

---

## 5. Public API

| Method | Description |
| --- | --- |
| `ToastManager::new(parent, bottom_offset, colors)` | Creates a `ToastManager` |
| `set_bottom_offset(bottom_offset)` | Replaces the height to exclude from the bottom edge of the window (96 DPI logical px). Called from `LayoutController::apply_bar_visibility` on a status bar visibility switch (#1505). It does not move toasts being displayed, and the new position applies from the next one shown |
| `update_dpi(dpi)` | Call it on a DPI change |
| `apply_theme(colors)` | Replaces the colors on a theme change (from `LayoutController::apply_theme_all`) |
| `ToastColors::from_tokens(&ColorTokens)` | Derives the toast colors from the color tokens |
| `show(options)` | Shows a toast. If the main window is hidden or minimized, it holds the display (§11) |
| `flush_pending()` | Shows the held notifications in order of arrival. Called via `AppMessage::ToastsFlushRequested` from the main window's `WM_SHOWWINDOW` (return from hidden) and `WM_SIZE(SIZE_RESTORED\|SIZE_MAXIMIZED)` (return from minimized) (§11) |
| `has_pending()` | Whether there are held notifications. The `WM_SIZE` arm of the main window looks at it before posting (§11) |
| `history()` | Returns the history of the notifications shown (#1411). §10 |
| `ToastOptions::info(msg)` | Creates the options of an Info toast |
| `ToastOptions::success(msg)` | Creates the options of a Success toast |
| `ToastOptions::warning(msg)` | Creates the options of a Warning toast |
| `ToastOptions::error(msg)` | Creates the options of an Error toast |
| `options.with_duration(ms)` | Overrides the display time |
| `options.with_click_uri(uri)` | Sets the URI to open with the default handler on a click (if unset, a click only closes) |

---

## 6. Win32 messages (WndProc: `NextFilerToast`)

| Message | Processing |
| --- | --- |
| `WM_NCCREATE` | Saves `lpCreateParams` (the `Box<ToastState>` pointer) to `GWLP_USERDATA` |
| `WM_PAINT` | Draws the background, the accent bar (the kind glyph in high contrast), the border line and the text |
| `WM_TIMER` | `KillTimer` + `DestroyWindow` when the timer expires |
| `WM_LBUTTONUP` | If there is a `click_uri`, opens it with `external_open::open_uri` and then `KillTimer` + `DestroyWindow` (open before closing. After closing, the parent window becomes invalid). The URI is taken out of `ToastState` **before** opening (`ShellExecuteW` may process messages internally, so during that time a `WM_TIMER` or a second click may re-enter and `ToastState` may be freed) |
| `WM_DESTROY` | Resets `GWLP_USERDATA` to 0, then rebuilds the `ToastState` with `Box::from_raw` and `drop`s it |

---

## 7. Specification of the stacked display

Multiple toasts pile up from the lower left upward. At the call of `show()`, it detects destroyed windows in `active_toasts` with `IsWindow` and removes them, and calculates the Y coordinate of the new toast as the sum of the actual height (`GetWindowRect`) of each remaining toast + the spacing (the height of a toast changes with the text, so it cannot be obtained as the count × a fixed height).

```text
┌────────────────┐  ← 3rd (newest)
└────────────────┘
┌────────────────┐  ← 2nd
└────────────────┘
┌────────────────┐  ← 1st (first)
└────────────────┘
[StatusBar]
```

---

## 8. Dependencies

| Depends on | Purpose |
| --- | --- |
| `window_state/state.rs` | `UIState` holds it as `Option<ToastManager>` (because it is initialized after the parent `HWND` is fixed. While unset, `ErrorPresenter` falls back to a dialog) |
| `presentation/theme` | `ColorTokens` (the single source of colors) and `typography` (the Caption font of the message) |
| `window_state/layout_controller.rs` | `apply_theme_all` distributes the colors to `apply_theme` |
| `presentation/text_draw.rs` | Message drawing (`draw_text_wide`). Passing an empty string to `DrawTextW` takes the whole process down, so it goes through here instead of calling it directly (#1073) |
| `presentation/glyph_icon.rs` | The kind glyph in high contrast (`icon_font` + `DrawTextW`. It is a one-character array literal so it cannot be empty, and does not go through `text_draw`) |
| `infrastructure/external_open.rs` | Opens `click_uri` with the default handler (`ShellExecuteW`) |
| `components/notification_history.rs` | The record of the notifications shown (#1411). `show()` pushes onto it, and `NotificationHistory` keeps the latest 50 |
| `dialogs/notification_history_dialog.rs` | A read-only dialog that shows the record in a list (#1411) |

---

## 9. Resource management

- The `HWND` of each toast is destroyed when `DestroyWindow` is called by `WM_TIMER` or a click.
- In the `Drop` of `ToastManager` (at the end of the main window), the handles remaining in `active_toasts` are confirmed with `IsWindow` and `DestroyWindow`ed (this is the only route by which the `ToastManager` side closes them all together).
- The `Box<ToastState>` pointer stored in `GWLP_USERDATA` is rebuilt and freed by `Box::from_raw` inside `WM_DESTROY`.
- The custom window class `"NextFilerToast"` is registered only once with `std::sync::Once`.
- The class cursor is `IDC_ARROW` (#1746). A window whose `hCursor` is NULL does not get `SetCursor` called by `DefWindowProc` on `WM_SETCURSOR`, and the cursor stays in its previous shape. A toast appears at the lower left of the window, so depending on the window width its x range overlaps the tree splitter band (`IDC_SIZEWE`), and when you step down from the splitter band the left-right resize cursor is carried into the toast. Because it is a target of the real mouse that opens a URI on a click, it cannot be made transparent with `HTTRANSPARENT` as the InfoTip (#896) is.

---

## 10. Notification history (#1411)

A toast is removed automatically after 3 seconds by default, so there was no means of checking a notification that had been missed afterwards. At the same time as showing, `ToastManager` records the set of **kind, body and time of occurrence** in [`NotificationHistory`](../../../../src/presentation/components/notification_history.rs), and the [notification history dialog](../../../../src/presentation/dialogs/notification_history_dialog.rs) (the menu bar "Tools > Notification History..." / the command palette `notifications`) shows it in a list in newest-first order.

| Matter | Decision |
| --- | --- |
| Number kept | Fixed at 50 (`NOTIFICATION_HISTORY_CAPACITY`). When it overflows, the oldest is dropped first |
| Persistence | None (within the session only). It disappears when the process ends |
| Recording point | One place, the head of `ToastManager::show()` |
| Default key | None. It can be assigned freely in `[keybindings]` |
| Operations from the list | None (read-only. It also has no clearing of the history) |

### Why one recording point is enough

The only thing that creates a toast's window is the `CreateWindowExW` of the private `present()`, and the window class `NextFilerToast` is also closed inside this module. `present()` is called from only two places, `show()` (the main window is displayed) and `flush_pending()` (the held ones of §11; all were pushed to the history by `show()` and then put into `pending`), and all callers go through `show()`, so recording in the one place `show()` is enough. If records were scattered by the number of entry points, the next caller to be added would silently leak from the history. The test `a_toast_window_is_created_only_inside_present` pins this shape.

The recording is done **before whether the window can be created**. A notification whose `CreateWindowExW` failed is exactly one the user has never seen, so keeping only the ones that succeeded would be the wrong way around.

### What does not appear in the history

**What was not shown as a toast does not appear in the history either.** The history is "a record of the toasts that disappeared" and not a full record of notifications (a permanent operation log that includes operations outside the Undo target is the job of #1449). There are two kinds that do not appear.

**(a) Routes that do not use a toast at all.** Regardless of the state of `toast_manager`, they are always modal.

| Route | How it is shown | History |
| --- | --- | --- |
| `ErrorPresenter::notify_parts` (`ErrorSeverity::Blocking`) | Always a modal dialog (the severity branch of §5) | Does not appear |
| `ErrorPresenter::show_error` / `show_error_with_default_title` | Always a modal dialog | Does not appear |

**(b) Before `toast_manager` is initialized.** It is initialized after the parent `HWND` is fixed, so notifications before that do not pass through `show()`.

| Route | Behavior when `toast_manager` is unset | History |
| --- | --- | --- |
| `ErrorPresenter::notify_parts` (`Notice` / `Recoverable`) | Falls back to a modal dialog | Does not appear |
| Update notification (#803) | Leaves only `log::info!` and returns | Does not appear |
| Settings fallback notification (#1290) | Leaves only `log::warn!` and returns | Does not appear |

(b) is a very short window right after startup, and the actual 2 (#803 / #1290) both arrive as an `AppMessage` after the initialization of `ToastManager`, so normally toast = appears in the history.

### The body is frozen in the locale at recording time

What is recorded is the resolved string, and it does not hold the message key and arguments (because what `ToastOptions` receives is a `String`). It is handled the same as a toast being displayed freezing its colors at creation (§4), and even if the locale is switched, the language of rows already pushed does not change. From the next notification shown, the new locale applies.

### The click destination is not recorded

`ToastOptions::click_uri` (§5) is not recorded. The update notification (#803) opens the release page and the settings fallback notification (#1290) opens the set-aside folder on a click, but **you cannot go there from the history** — all that can be read is the body.

### Time format

`%Y/%m/%d %H:%M:%S`. The date-time display of the whole application (the modified-date column, properties, preview) is aligned to `%Y/%m/%d %H:%M`, but only here **it is shown down to the seconds**. It is common for several toasts to appear within the same minute, and with minutes only, rows of the same time would line up and their order could not be read.

---

## 11. Holding while the main window is not on the screen (#2200 / #2206)

While it is stored in the tray (`hide_to_tray` of #1441) and in the hidden start of `--tray` (#2191), the main window is not on the screen. If `show()` was called during that time, an owned popup appears on the screen even if the owner is hidden (measured: `IsWindowVisible=1`, and visible by `GetPixel` on the screen DC. The same whether it was built with `WS_VISIBLE` removed by `start_hidden`, or `SW_HIDE` was applied after display), so only the toast floated at a position based on the `GetWindowRect` of the hidden main window — to the user, a place where there is nothing. The `ResidentApplyFailed` / `ConfigLoadFailed` / `UpdateAvailable` that are queued at startup are the typical case, but the notifications of background jobs that completed while stored are the same.

| Matter | Decision |
| --- | --- |
| Judgment | `show()` looks at `IsWindowVisible(parent) && !IsIconic(parent)`. If false, it builds no window, pushes onto `pending` and returns (it does push onto the history §10 — the history dialog can be opened even while stored). `IsIconic` is added for minimization (#2206) — if tray storage is disabled (the default), `SC_MINIMIZE` falls to `DefWindowProc` and minimizes normally, and a minimized window keeps `WS_VISIBLE` while `GetWindowRect` is based on `(-32000,-32000)`. An owned popup built during that time stays visible but appears off-screen (measured: `(-31984,-32061)`) and remains there after restoring |
| Return | The main window's `WM_SHOWWINDOW(wParam != 0)` (return from hidden) and `WM_SIZE(SIZE_RESTORED \| SIZE_MAXIMIZED)` (return from minimized. Only when `has_pending()` is true — it also arrives every frame during a drag resize) **post** `AppMessage::ToastsFlushRequested`, and that arm calls `flush_pending()`. `flush_pending()` reconfirms that it is on the screen and then `present()`s `pending` in order of arrival (if it was hidden again between the post and the processing, it keeps holding). A window stored with `WM_CLOSE` while minimized (hidden and minimized) stays minimized on the `WM_SHOWWINDOW` of `SW_SHOW`, so it keeps holding, and it flows on the `WM_SIZE` of the following `SW_RESTORE` |
| Merge point | The side that brings the main window back is the 2 places `resident::bring_to_front` / `show_hidden_windows`, but whether it is brought back with `ShowWindow` / `SetWindowPlacement` / `SWP_SHOWWINDOW`, it merges synchronously into `WM_SHOWWINDOW`, so the receiving point is one (the `SW_RESTORE` of `placement::center_window_on_primary` is only for maximized / minimized, and does not pass for a hidden window — `showCmd == SW_HIDE`). Restoring from minimized does not change `WS_VISIBLE`, so `WM_SHOWWINDOW` does not arrive. The restoring side has three systems: the taskbar / system menu (`SC_RESTORE`), `ShowWindow(SW_RESTORE)` (`bring_to_front` / `center_window_on_primary`) and `SetWindowPlacement`, but all of them merge synchronously into `WM_SIZE(SIZE_RESTORED)` (the table below. `WM_SYSCOMMAND(SC_RESTORE)` reaches only the taskbar route, so receiving it there would miss a return via IPC). When `WM_SIZE` arrives, `IsIconic` is false and the rectangle has been restored |
| Why it is a post | (1) `WM_SHOWWINDOW` arrives synchronously inside `ShowWindow`, and the caller of that `ShowWindow`, `bring_to_front` (the IPC arm), holds `&mut WindowState`. Re-borrowing from `state_ptr` inside the arm makes the borrows overlap (the family of #1940). (2) This message arrives **just before** being displayed, so even if `IsWindowVisible` is looked at on the spot it is still false — posting and stepping one level out makes the visibility reconfirmation of `flush_pending()` true |
| Upper limit | Not set. The pile shown on screen disappears naturally in 3 seconds, but the held ones do not decrease by even one until the return, so the nature is not the same — if N accumulate, N toasts appear at once stacked vertically on return and disappear at once (`next_position` does not stop even when it goes past the top of the window). The present sources of toasts are user-initiated (job completion, the 3 at startup) and the number is small, and they can be traced later in the history (50), so no upper limit has been added. If a way of using it appears in which many notifications accumulate while stored, the upper limit or a summary will be decided then |
| Out of scope | A toast shown while displayed is not hidden in a chain even if the main window is `SW_HIDE`d (measured), but it disappears naturally in a few seconds, so no handling is done. Conversely, when minimized while displayed, the system hides the owned popup and shows it again on restore (measured: `IsWindowVisible=0` on minimize, back to 1 on restore). The 3-second timer advances even while hidden, so if the restore is late it disappears while hidden, and if early it is visible again for the remaining time. Neither is handled |

The messages that reach the main window on minimize → restore (measured with Python+ctypes, 2026-09-21):

| Restore route | `WM_SHOWWINDOW` | `WM_SYSCOMMAND(SC_RESTORE)` | `WM_SIZE(SIZE_RESTORED)` |
| --- | --- | --- | --- |
| Taskbar / system menu (`SC_RESTORE`) | Does not arrive | Arrives | Arrives |
| `ShowWindow(SW_RESTORE)` | Does not arrive | Does not arrive | Arrives |
| `SetWindowPlacement(SW_SHOWNORMAL)` | Does not arrive | Does not arrive | Arrives |
| `ShowWindow(SW_SHOW)` | Does not arrive | Does not arrive | Does not arrive (stays minimized) |
