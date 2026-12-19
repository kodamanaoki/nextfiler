# Popup Menu (#678 / #853)

The specification of the popups that **open synchronously and return the id of the selected item**:
context menus, drop-downs, overflow menus and the like. The implementation is
`src/presentation/components/menu_builder.rs` (assembly) and
`src/presentation/components/popup_menu/` (own drawing and operation).

## 1. The two display routes

`MenuBuilder` produces **two appearances** from a single assembly API.

| Route | What it uses | When |
| --- | --- | --- |
| Own popup (#853) | `popup_menu::track` — its own window class `NextFilerPopupMenu` | When a theme is given with `with_style` (normally this one) |
| Standard menu | `TrackPopupMenu(TPM_RETURNCMD)` | When `with_style` is not given, or when creating the popup fails |

The semantics of the return value are the same for both (**0 = nothing was selected**). It is also
the same that the caller either routes the result to `WM_COMMAND` or interprets it itself.

## 1.1. Only `popup_host` opens it (#1725)

Both routes are a **modal loop that does not return until it closes**, and they
`DispatchMessageW` the messages they do not consume themselves (the standard menu does the same
inside the OS). That is, while a menu is shown, an ordinary `AppMessage` such as `ListDirComplete`
**re-enters** the main `wnd_proc`, and a different `&mut WindowState` is created from
`GWLP_USERDATA`. **While the popup is running, not a single exclusive reference to `WindowState`
may be kept alive** (if they overlap, it is undefined behavior in Rust).

So the only place that calls `MenuBuilder::show_popup` is
`src/presentation/windows/window_state/popup_host.rs`, and the side that wants to show a menu uses
one of the following.

| Entry point | When |
| --- | --- |
| `popup_host::open(menu, owner, at)` | Routes that hold no `WindowState` at all (the drive bar's drop-down and right-click menu [Safely Remove Drive / Unmount Drive / Disconnect Network Drive] and the drop menu of a right-button drag) |
| `popup_host::with_state(window, build, act)` | Routes that touch `WindowState`. It splits the borrow into the three sections "before opening / during the menu / after closing" |

`with_state` hands `&mut WindowState` to `build` so that it assembles the menu, **closes the
borrow** and then opens the menu, and after it closes **re-acquires** WindowState from
`GWLP_USERDATA` and calls `act` (if the window was destroyed during the loop, userdata is null and
it can stop there). `act` returns "what to do later" as a closure — sending `WM_COMMAND` or
`IContextMenu::InvokeCommand` **re-enters again by itself**, so it is run after the borrow of
`act` is closed.

A menu that is opened from a command (`WM_COMMAND`) cannot be opened directly, because the dispatch
route hands `&mut WindowState` to each handler. It is **posted** with `AppMessage::ShowPopupMenu`,
and then an arm with zero borrows opens it. The selection menu of the application to open with
(#1919) is posted for the same reason, but its variant is kept separate as
`AppMessage::ShowOpenWithMenu` — that one carries **only the kind** and the opening side
reassembles the contents on the spot, whereas this one has to **carry the order of the candidates
and the target path by value** (if the receiving side looked the settings up again, the wrong
application could be launched, different from the one chosen, when the settings changed in the
meantime).

**Modal dialogs are posted for the same reason** (`AppMessage::ShowModalDialog(ModalDialogKind)`,
#1940 / #1942). `DialogHelper::run_modal_loop` also dispatches the messages it does not consume
itself, as the popup does, so it cannot be opened while holding the `&mut WindowState` of the
dispatch route. The destination does **not take** `&mut WindowState` as an argument, and splits the
borrow into the three sections "before opening / during the modal / after closing" with
`popup_host::state_of` — once it is taken as an argument, the caller keeps holding it, so it does
not close.

**What is opened through `DialogService`** (delete confirmation, rename, batch rename,
compress / extract / split / join, duplicate name, transfer destination, the results of duplicate
search and sync preview) has also been brought into the same form (#1942). Here **the return value
drives the continuation of the running operation**, so removing `&mut WindowState` is not enough —
the judgments of the gatekeeper and the approval stay before the post, and **only the dialog and
its cleanup** move to the destination. If the judgment itself were moved to the destination, "what
was checked before opening" would be scattered by route.

> **Gate**: `tests/popup_state_borrow_test.rs` pins two things by scanning: (1) `.show_popup(` does
> not appear outside `popup_host.rs`, and (2) the **transitive closure of going back through the
> calls** from a function that opens a popup contains no function that takes `WindowState` by
> reference. A check of one level is not enough, because the borrow does not close if a caller
> keeps holding it even after one function is fixed. Other members of the same family — **a form
> that sends `WM_COMMAND` / `WM_SIZE` synchronously to its own window without going through a
> popup** (#1896), and **the dialog's `DialogHelper::run_modal_loop`** (#1940 / #1942;
> `run_modal_loop` also dispatches the messages it does not consume itself, as the popup does) —
> are watched by `tests/self_send_reentrancy_test.rs` / `tests/modal_dialog_borrow_test.rs` with
> the same scanner (`tests/common/fn_scan.rs`). For details see
> [Async message flow](../../architecture/async_message_flow.md).

### Why `HMENU` is kept

Each `add_*` of `MenuBuilder` is a "double book" that does **both** `AppendMenuW` to the `HMENU` and
the addition to the item model (`PopupItem`). `HMENU` cannot be dropped, for two reasons.

1. **The shell's `IContextMenu` (#797) fills items directly into an `HMENU`.** Owner-draw items and
   lazily generated submenus depend on `WM_INITMENUPOPUP` / `WM_DRAWITEM` / `WM_MEASUREITEM`, which
   the menu modal loop distributes, and our own window cannot supply them.
2. **The menu bar** (`menu::create_menu`) passes the `HMENU` itself to `SetMenu`.

So only the "More options" submenu is marked with `MenuBuilder::mark_os_populated`, and as
`PopupItemKind::OsSubmenu` it is **left to `TrackPopupMenu` when it opens**. Windows 11 itself also
falls to the conventional menu with "Show more options", so the lineage of the appearance is
aligned too.

> **Pitfall**: if only one side is fixed, it drifts silently in the form "the appearance is correct
> but the id that is executed is different". `the_item_model_mirrors_the_hmenu_for_every_kind_of_item`
> in `menu_builder` pins, with a real `HMENU`, that from the same builder calls the `HMENU` and the
> model have the same order, the same ids and the same enabled state.

## 2. Appearance

`layout::Metrics` holds the dimension tokens matched to measurements of the Windows 11 context menu
(logical values at 96 DPI; `Metrics::for_dpi` is the only way to make it).

| Element | Value |
| --- | --- |
| Corner radius of the outline | 8px (DWM's `DWMWCP_ROUND`) |
| Backdrop material | Acrylic (`DWMSBT_TRANSIENTWINDOW` + extending the frame over the whole client area). Only when `style.backdrop` is true (see the note below) |
| Shortcut column | Draws what follows `\t` in the label in a column at the right edge (see "Shortcut column" below) |
| One item row | 32px |
| Hover / selection backplate | Corner radius 4px, 4px inset on both sides |
| Icon column | 16px glyph, 12px from the left edge of the item |
| Text start | 40px from the left edge of the item |

- **The corner radius is `DWMWCP_ROUND` (8px), not `DWMWCP_ROUNDSMALL` (4px) of the Issue body.**
  The "corner radius 8px" of the acceptance criteria was adopted. On Windows 10 and earlier the
  attribute is unknown and simply fails (the corners stay square).
- **Acrylic does not take effect just by setting the attribute.** It is a `WS_POPUP` that has no
  place where the material appears (a non-client area), so it becomes see-through only after the
  whole client area is made an extended frame with `DwmExtendFrameIntoClientArea(-1)` (sheet of
  glass). If either fails, it falls back to drawing opaque (`window::apply_acrylic`).
- **High contrast applies neither rounded corners nor Acrylic** (the convention of #905). The
  background, text and selection use the system colors.
- **Whether to apply Acrylic is decided by `style.backdrop` (`MenuPopupStyle`).** Its value is
  `Theme::backdrop_requested` (`backdrop_allowed && !high_contrast`), the same single judgment as
  the Mica of the main window. It is not applied either when `[theme] backdrop` is manually turned
  OFF (#1421) (`window.rs` judges with `style.backdrop && apply_acrylic(hwnd)`, and does not look at
  high contrast twice with `colors.high_contrast`).

### Shortcut column (#2372)

If the label of an item contains `\t`, what follows `\t` is split off as the shortcut notation with
`layout::split_shortcut` and drawn in a **column at the right edge** instead of to the right of the
name. If there is no `\t`, or nothing follows the `\t`, there is no notation. If it were drawn as a
single string without splitting, `DrawText` would squeeze the tab and it would look stuck together
like `New FolderK`. The minimum gap between the name and the notation is `SHORTCUT_GAP` (32,
scaled by DPI). The current users are the "…" menu of the command bar and the free space of the
drive bar's drop-down ([drive_bar.md](drive_bar.md) §6).

### Handling of alpha (`render.rs`)

While Acrylic is in effect, the client is a surface where **the material shows through where alpha
is 0**. The alpha wanted here does not match the value the fills write (GDI's `FillRect` does not
write alpha, and GDI+ fills write 255), so after filling, the intended value is placed with
`GlassBuffer::set_alpha_round_rect`. The colors are premultiplied in advance. The module doc of
`glass_buffer` is the authority on which drawing writes alpha.

| Part | Alpha |
| --- | --- |
| Background | `TINT_ALPHA` (lets the material show through while overlaying the background color thinly) |
| 1px outer border | 255 (the whole area is filled with 255, then the inner 1px with `TINT_ALPHA`, two fills in all, to make a ring) |
| Hover / selection backplate | 255 (an opaque island on the material) |
| Band of the scroll arrows | 255 (if left see-through it would look overlapped with the items below) |
| Text and icons | `DrawThemeTextEx(DTT_COMPOSITED)` writes them itself |

On routes where Acrylic is not in effect (an unsupported OS, high contrast, the attribute rejected)
the background is filled opaque, but **the alpha of the background must be set to 255 before drawing
the text**. `DTT_COMPOSITED` blends assuming a premultiplied surface, so skipping this darkens the
anti-aliased edges.

### Accelerator notation

The label is in the form `Open(&O)`, exactly as in the i18n catalog. Both measuring and drawing use
`LABEL_TEXT_FLAGS` (which contains `DT_HIDEPREFIX`), and the `&` is drawn **erased** (the standard
Windows 11 menu does not show the underline by default either). **Use the same flags for measuring
and drawing** — if only one side is made `DT_NOPREFIX`, the width drifts by one `&` character and
the end is cut off by an ellipsis.

**This form is a convention on the catalog side, and every locale follows it** (#1666; checked in
`i18n.rs` and `components::menu`). With the inline form (`&Network`) the `&` merely disappears and
the only clue is the presence of an underline — here `DT_HIDEPREFIX` is fixed, so **no underline
appears even when Alt is pressed**. The keystroke itself works because `layout::mnemonic` reads the
`&`, but nothing appears on the screen. Conversely, the road of showing the underline according to
the keyboard cues (`WM_UPDATEUISTATE` / `SPI_GETKEYBOARDCUES`) is not taken — with the `(&O)` form
the `(O)` and the underline would be doubled.

## 3. Operation (`session.rs`)

It owns the modal loop that `TrackPopupMenu` ran inside the OS. It holds the open popups as
`levels`, stacked from parent to child, and translates input into "which item of which level".

- **It does not take the focus** (`WS_EX_NOACTIVATE`). The same as the standard menu.
- So the destination of keyboard messages remains the caller's view, and **keys and the mouse are
  interpreted directly inside the loop and not handed to `DispatchMessage`**. If they were handed
  over, ↑↓ would be eaten as cursor movement of the list, and would also be intercepted by the
  application's key filter (#838) and accelerators.
- **However, only the keys that `on_key` did not use go through `TranslateMessage`** (#1410). This
  API is the only thing that makes `WM_CHAR`, so if `WM_KEYDOWN` is merely consumed, the "character"
  row below — the accelerator — is **never called at run time**. Until it was found in the
  in-app verification of #1410, the character keys did not work although they were listed in this
  table (↑↓ + Enter completes inside `on_key`, and `find_by_mnemonic` had unit tests, so it was
  invisible from either side).
  Narrowing the translation to "the keys that were not used" is to avoid **leaving a `WM_CHAR` in
  the queue** after Enter / Space fold the levels by executing — what is left is delivered to the
  view below after leaving the loop.
  The shape is pinned by `keys_that_navigation_did_not_consume_are_translated_to_wm_char` in
  `session.rs`.
- The mouse is collected by `SetCapture` on the root. **If the capture is taken away, it closes**
  (`WM_CAPTURECHANGED` is `SendMessage`d to the WndProc and does not appear in the loop, so
  `GetCapture` is checked on every iteration).
- **The cursor is returned to the arrow just before opening** (#1741). What does it is
  `MenuBuilder::show_popup` — the only entry that both our own and the standard `TrackPopupMenu`
  go through, so it does not have to be copied per kind of menu
  (`tests/popup_state_borrow_test.rs` pins "the merge point calls the reset" and "it is placed
  before the menu is shown").
  Without this, **the menu inherits the cursor shape from just before it opens as it is**: the drop
  menu of a right-button drag stays the "move" cursor that OLE set (OLE restores it only when
  `DoDragDrop` returns = after the menu is closed), and a column header menu opened at a column
  boundary stays the column-resize cursor.
  **The class cursor (`hCursor`) cannot substitute.** The mouse is `SetCapture`d to the root, so
  `WM_SETCURSOR` does not arrive, and `DefWindowProc` has no chance to pull the class cursor
  (measured in #1741: in a control build with only the class cursor put in, the cursor was still the
  column-resize cursor even when the real cursor was carried over the menu).
  `IDC_ARROW` is also given to the class side, but this is positioned as the place to return to when
  `WM_SETCURSOR` is received with the capture released.

| Input | Behavior |
| --- | --- |
| ↑ / ↓ | Moves the selection. Skips separators and disabled items, and wraps around at the ends |
| Home / End | The first / last selectable item |
| → | Opens the submenu and selects the first item |
| ← / Esc | Folds the submenu (at the root, Esc closes) |
| Enter / Space | Executes |
| Character | Accelerator (the character right after `&`). If there is one candidate, it executes on the spot; if there are several, it moves on to the next candidate |
| Releasing the button over an item | Executes (the same for a drag selection, pressing and moving onto an item and releasing) |
| Pressing the button outside | Closes. The press is consumed and not passed to the window below |
| Releasing the button outside | **Does nothing** (does not close). The same over the padding and the scroll arrows |
| Wheel | Scrolls a menu that does not fit on the screen, by the Windows "lines to scroll" setting per notch (one item per line, at most one page, the viewport height; 0 turns it off; Ctrl+wheel keeps the fixed 3 items; `wheel::notch_distance`, #3417; 3 items by default). A notch sent in small parts scrolls as far as a whole one (`wheel_pixels`, #3385) |
| Hover over an item that has a submenu | Sets a grace timer of 300ms (`SUBMENU_DELAY_MS`) and opens after it elapses (it does not open when merely passed over). It is not set for an item without a submenu |

**Not closing on a release outside is the same as the standard menu (`TrackPopupMenu`)** (#2556).
For a caller that opens on a press (the drive bar's drop-down), the release of the opening press
happens outside the popup — closing on the release makes it vanish right after opening (it had been
so since #1304; on a main build running on a real machine it was measured vanishing about 12ms after the release). The
standard behavior agrees across the implementations that were checked: Wine `track_menu` continues tracking
for `TPM_POPUPMENU` on a release outside the menu, the Win32 COMBOBOX only hands the mouse capture
to the list on a release, and Chromium `MenuController::OnMouseReleased` ignores a release outside
the items (WPF ComboBox ignores it until it has once entered the list). On this PC as well,
`TrackPopupMenu` opened on a press stayed open when released outside on the spot, and closed on a
press outside.

What differs from the standard is that **the press that closed is not passed down**. This is
convenient for the drive bar — pressing the bar while it is open only closes it and does not reopen
it (if passed down, the same press reopens it right after it closed. Chromium prevents this with
`closing_event_time_`). The shape is pinned by `release_outside_the_popup_does_nothing` in
`session.rs`.

### Placement and the exclusion rectangle (#2558)

The root is placed at the lower right of the anchor, and when it goes beyond the work area on the
right / bottom it is **flipped** to the opposite side (`layout::place_root`; merely pushing it
inward would hide the cursor under the menu). When it still does not fit after flipping, it is
clamped to the inside of the work area.

A drop-down shown at the bottom edge of the pressed control is given the screen rectangle of that
control as the **exclusion rectangle** (`MenuBuilder::with_exclude`; equivalent to `TPMPARAMS.rcExclude` of
`TrackPopupMenuEx`). The reference when flipping upward becomes the top edge of the
exclusion rectangle rather than the anchor, and the upper limit of the height is also narrowed to
the larger side above or below the exclusion rectangle (`layout::root_max_height`; what does not fit
scrolls) — if the upper limit were left at the height of the work area, a tall menu would still
cover the control by the clamp. The route that shows it with the standard menu also passes the same
rectangle to `TrackPopupMenuEx` (`TPM_VERTICAL`).

Without the exclusion rectangle, the bottom edge of a flipped popup lines up with and overlaps the
bottom edge of the control. In the drive bar, which opens on a press, now that a release outside is
ignored (the section above), **the release of the opening press executes the overlapped bottom-most
item** — on a main build running on a real machine, with the window moved near the bottom edge of the work area and the
island merely pressed and released on the spot, it was measured moving from `C:\` to the bottom-most
`P:\`. A menu shown at the cursor position (right-click and the like) is not given an exclusion
rectangle (it stays the conventional form that flips above the cursor). The only caller that opens
on a press is at present the drive bar; the flyout of the breadcrumbs and the "…" of the command
bar open on a release, so no item is executed even if they overlap.

A menu taller than the screen shows arrow bands at the top and bottom and scrolls (instead of the
automatic scrolling of `TrackPopupMenu`). When the selection is moved by the keyboard,
`layout::scroll_to_reveal` scrolls until it is visible, and **at both ends it scrolls an extra
amount equal to the top / bottom padding so that it snaps to the end** (stopping exactly at the
edge would make it look as if "there is still more").

### Lazy submenu (#1359)

A submenu whose contents are fetched **when it opens** (`PopupItemKind::LazySubmenu { key }`). It is
used for things like a folder hierarchy, whose contents are not decided until opened and whose
fetching is slow (tens of seconds on a NAS or cloud). The contents are fetched from the supplier
(`LazySubmenuSource`) passed with `MenuBuilder::with_lazy_source`.

- Every time it opens, it calls `request(key, notify)` (idempotent) and `snapshot(key)` and **opens
  immediately with the current contents** (while fetching, a provisional form that includes
  "Loading"). It does not wait for the fetch inside the modal loop (#1087).
- When the supplier is ready, it **posts** `WM_POPUP_LAZY_READY` (`wParam` = `key`) to `notify` (the
  root popup). If the level of that `key` is open, the session reopens it at the same place and
  keeps the selection position. If it is not open, it does nothing (it fetches the next time it
  opens).
- So that the path of the levels (the sequence of display-order indexes) can be followed below a
  lazy item, the session holds the contents fetched when it opened in `materialized`. What is
  replaced when reopening is done after closing what is deeper than that level.
- When it falls to the standard `TrackPopupMenu` (no style, or the window cannot be made), on the
  `HMENU` side it becomes a command item with `fallback_id` (only selecting that item itself is
  possible). Filling in contents afterwards in a standard menu can only be done synchronously with
  `WM_INITMENUPOPUP`, and the UI stops on a slow FS.

## 4. Assistive technology (`accessible.rs`)

The standard menu had its contents exposed by the OS. Once we replaced it with our own drawing, it
looks like only an "empty window" as it is. It is put on the common provider of `accessibility::bar`
and exposed as a `ROLE_SYSTEM_MENUPOPUP` container and `ROLE_SYSTEM_MENUITEM` /
`ROLE_SYSTEM_SEPARATOR` items.

- The container name is the window title (`acc-name-menu`). It is a popup with no frame, so it does
  not appear on the screen.
- **`bar_focused` is always reported as true.** It does not take the Win32 focus, but while it is
  open it is this popup that receives the input, and if it were false the selected item could not
  claim `STATE_SYSTEM_FOCUSED` and the reading position would not be conveyed.
- An item outside the band (hidden by scrolling) has no rectangle and is `OFFSCREEN`.
- `STATE_SYSTEM_HASPOPUP` is set on an item that has a submenu.
- `STATE_SYSTEM_CHECKED` is set on a checked item (`add_check_item`, the check mark of the drawing)
  (#2255). It is independent of availability, and can be set together with `UNAVAILABLE`, as for a
  required column that cannot be removed. What is exposed is only MSAA's `accState`, and there is no
  native UIA provider. Whether it can be seen from a UIA client as a Toggle pattern / `ToggleState`
  is unverified (verification on the UIA client side does not hold in this environment, #802 /
  #1222).
- The default action is requested by **Posting the private message `WM_POPUP_INVOKE`** to the modal
  loop. This is because the state of the loop is on the stack and cannot be touched directly. The
  level is decided by the destination HWND, so even an item of a deep submenu reaches the correct
  level.

## 5. Related files

| File | Role |
| --- | --- |
| `components/menu_builder.rs` | Assembly (`HMENU` + item model) and choice of the display route |
| `components/popup_menu.rs` | The public types (`MenuPopupStyle` / `PopupItem` / `PopupItemKind`) and the colors `MenuColors` |
| `components/popup_menu/layout.rs` | Dimensions, placement and keyboard movement (pure logic in which neither an HWND nor a DC appears) |
| `components/popup_menu/window.rs` | Class registration, creation / destruction, DWM attributes and the entry of `WM_PAINT` |
| `components/popup_menu/render.rs` | The contents of one `WM_PAINT` |
| `components/popup_menu/session.rs` | The modal loop (capture, nesting, scrolling, OS submenu) |
| `components/popup_menu/accessible.rs` | MSAA exposure |
| `itemviews/shell_context_menu.rs` | Composition of the shell `IContextMenu` (#797) |

Related specifications: [theme.md](theme.md) (color tokens) / [listview.md](listview.md) (where context menus come from) /
[drive_bar.md](drive_bar.md) (drop-down)
