# Poking the Rows of an Owner-Drawn View from Outside

Both the list and the tree are not Win32 `SysListView32` / `SysTreeView32` but the unified owner-draw view
`NextFilerItemListView` ([listview.md](../specs/ui/listview.md) / [treeview.md](../specs/ui/treeview.md)).
Therefore, when an external process selects or expands a row, `LVM_*` / `TVM_*` cannot be used, and the only options are to
**compute client coordinates yourself and Post `WM_LBUTTONDOWN`**, or to **move the Win32 focus
and Post keys**.

This page summarizes the procedure for producing those coordinates without guessing (established in #1573). The script is
[`tools/probe_tree_rows.ps1`](../../../tools/probe_tree_rows.ps1).

```powershell
pwsh -NoProfile -File tools/probe_tree_rows.ps1
pwsh -NoProfile -File tools/probe_tree_rows.ps1 -Expand keys -GroundTruthCsidl 10
pwsh -NoProfile -File tools/probe_tree_rows.ps1 -AttachPid 1234 -TreeRow 0 -Expand click
```

The main parameters:

| | Default | Meaning |
| --- | --- | --- |
| `-Exe` | `target/debug/nextfiler.exe` | The executable to launch |
| `-AttachPid` | (none) | Attach to a running instance (it neither starts nor terminates it) |
| `-TreeRow` | `-1` | The target tree display row (0-based). A negative value counts from the end |
| `-TreeLevel` | `0` | The level of the target row. With `-Expand click` it must **match the target row** (described below) |
| `-Expand` | `none` | `keys` (focus + keys) / `click` (coordinate click) |
| `-GroundTruthCsidl` | (none) | Compares the OS-side count by **bracketing it before and after** the expansion (10 = Recycle Bin) |
| `-Capture` | (none) | Where to write the `PrintWindow` PNG |

Pass the instance used with `-AttachPid` **after starting it separately**. If you leave it running with `-KeepOpen`,
the app keeps inheriting the caller's standard output and **the shell does not come back
until the app ends** (starting it with `Start-Process -RedirectStandardOutput <file>` avoids this).

## 1. Do not mix the three coordinate systems

This is where mistakes are always made. **The `PrintWindow` image shows the window rect, not the client area**,
so the origin of image coordinates is **the top-left of the main window's `GetWindowRect` (screen coordinates)**.

| Coordinate system | Origin |
| --- | --- |
| Image (the output of `PrintWindow`) | The top-left of the main window's **window rect** |
| The main window's client coordinates | The top-left of the main window's **client rect** (= inside by the frame and title bar) |
| Client coordinates of a child window (tree, list) | The top-left of that child window's client rect |

That is, subtracting a value such as "the tree's origin is `(0, 102)` in the main window's client" from image coordinates
does not line up. In the measurement (144dpi, not maximized) the non-client frame is `(11, 75)`, and the vertical position is off by that much. **The correct conversion is a single road.**

```
image (ix, iy) → screen (ix + mainWindowRect.L, iy + mainWindowRect.T)
               → ScreenToClient(the target child window)
```

The reverse direction (client → image) does `ClientToScreen` and then subtracts the top-left of `mainWindowRect`.
A child window's `GetWindowRect` returns **screen coordinates**, so this conversion can be built without measurement
(the script prints each child window's screen rect and image rect side by side).

## 2. Derive row coordinates from the source's constants

Reading row positions by interpreting a capture introduces the "it looks right so it is right" kind of misreading.
The logical values are the constants of [`item_list_view.rs`](../../../src/presentation/itemviews/item_list_view.rs)
(based on 96 DPI), scaled as `v * dpi / 96` with the value of `GetDpiForWindow`.

| | 96 DPI | 144 DPI |
| --- | --- | --- |
| `ROW_HEIGHT` | 20 | 30 |
| `INDENT_PER_LEVEL` (one tree level) | 16 | 24 |
| `CHECKBOX_SIZE` (one side of the expand toggle glyph) | 13 | 19 |
| `HEADER_HEIGHT` | 24 | 36 (**0 for the tree**) |
| `CELL_PADDING` | 4 | **4** (described below) |

The rectangle of row `n`, per
[`Layouter::row_rect`](../../../src/presentation/itemviews/layouter.rs), is

```
y = header_height + n * row_height - scroll_offset
```

This formula itself is in the internal `rect_of_row` that `row_rect` calls after resolving display order → row number.
`rect_of_row` is private, so the entry point when consulting the source is `row_rect`.

The expand toggle glyph has the same rectangle as the checkbox
([`renderer::checkbox_rect`](../../../src/presentation/itemviews/item_list_view/renderer.rs)),
and since the tree's name column has `col_x = 0`,

```
left = CELL_PADDING + indent
top  = y + (row_height - glyph) / 2
```

**`CELL_PADDING` is not DPI-scaled here.** The same constant is used as `scale(CELL_PADDING)` in the grid's
`grid_label_rect`, so assuming "everything is scaled" is off by 2px at 144dpi. The toggle at 144dpi, level 0 is at `x = 4..23`.

**The indent is not simply `level * indent_per_level` but is capped (#1907).**
The right edge of the name cell stops at the name column's width (the tree has no horizontal scroll, and `sync_tree_column_width` puts
`col_width = client_width`), so without a cap the remaining width of the name text at deep levels would become 0 or less,
and `draw_name_text` would abort drawing itself at `right <= left`.

```
indent     = min(level * indent_per_level, max_indent)
max_indent = col_width - CELL_PADDING - fixed - min_text
fixed      = CELL_PADDING + glyph + CELL_PADDING + icon + CELL_PADDING   # 96dpi:41 / 144dpi:55
min_text   = NAME_MIN_TEXT_WIDTH(40) * dpi / 96
```

The constant for `min_text` is `NAME_MIN_TEXT_WIDTH` in [`renderer.rs`](../../../src/presentation/itemviews/item_list_view/renderer.rs)
(its value is 40, borrowed from `COL_MIN_WIDTH`, but `COL_MIN_WIDTH` is the
**minimum width for column dragging** and has a different purpose. If you are tracking the cap, look up the former).

From these two, **the minimum width of the name column itself** is derived (`renderer::name_col_min_width` /
`item_list_view::col_min_width`, #1911) — `CELL_PADDING + fixed + min_text` is exactly the boundary at which `max_indent` becomes
0, which is 85px at 96dpi and 119px at 144dpi. In details view, this is the lower bound for column dragging,
restoring saved values and auto-fit. **The tree cannot have this lower bound applied, because `col_width = client_width`.**
There, `name_text_right` only prevents inversion with `right = max(right, left)` — the squashed side becomes a rectangle of width 0, the name is not drawn at all by even 1px, and the inline rename's `EDIT`
shrinks to `2 * EDIT_PAD_X` (4px at 96dpi). **It is not "does not appear" but "appears at a size too small to read"**
(the only guarantee is that a negative width is not passed to `CreateWindowExW`).

At 144dpi with a tree width of 318px, `max_indent = 318 - 4 - 55 - 60 = 199`, that is, **it is capped from level 9**
(up to level 8's 192 it is the plain value). Before the fix, level 10 was only "…", from level 11 on the name was not drawn by even 1px, and at level 13 **the expand toggle itself was off the screen**
(measured under the same conditions).

`tools/probe_tree_rows.ps1` mirrors this formula and prints a `note:` when the cap applies.
**When poking a deep-level row, computing `level * indent_per_level` by hand presses to the right of the glyph.**

The hit test ([`input::click_in_expander`](../../../src/presentation/itemviews/item_list_view/input.rs)) shares the same rectangle as the drawing,
so clicking a point derived by this formula will always hit.

**`level` cannot be observed from outside, so the calling side must know it** (`-TreeLevel`).
Immediately after startup the tree also has, as already-expanded `level 1`, the contents of Pinned, Drives, Cloud and WSL.
At 144dpi the glyph at `level 0` is at `x = 4..23` and at `level 1` at `x = 28..47`, with no overlap, so
getting one level wrong presses outside the toggle = **the row body**.

**And this way of missing looks like a success if you only look at the row count.** A click on the row body becomes selection + navigation in `on_row_click`, and
**the tree follows that navigation and expands another node**, so the row count increases.
A contrast measured on the Pinned "Documents" row (`level 1`):

| `-TreeLevel` | Increase | Address bar | What actually happened |
| --- | --- | --- | --- |
| `0` (wrong) | +17 | `C:\` → `C:\Users\user\Documents` | Selected the row → navigated → following expanded what is under `C:\` |
| `1` (correct) | **+29** | Still `C:\` | The toggle worked (29 = the number of visible subfolders of Documents) |

What you use for the decision is not the increase but **that the address bar has not changed**. A click on the toggle does not
move the selection (`select = false` of `on_tree_toggle`), so if it changed, the glyph was missed.
The script detects this and warns.

Conversely, **do not read an increase of 0 as "the click missed".** The ▶ appears even for a folder with no children
(`expandable` is decided without looking at the contents), so even when the toggle worked correctly the increase is 0
(measured on the Desktop). Choose a target row **known to have children**.

## 3. Read the row count with `GetScrollInfo`

The view puts `nMax = content_height()` into the vertical scroll bar in `update_scrollbar`, and for row-based views (Detail / Tree)
`content_height() = total rows × row height`. `GetScrollInfo` carries no
pointer, so it **can be read across processes**.

```
visible rows = GetScrollInfo(hwnd, SB_VERT).nMax / row_height
scroll_offset = the same .nPos
```

This becomes **the machine-readable observation point of the expansion result**. The number of rows added when a tree node is expanded is
directly the number of children, so you need not count a capture. The expansion job runs on a worker on the Concurrent lane, so
instead of a fixed sleep, poll until "it has increased, and the change has stopped".

**Do not use `nPage` as the viewport height.** `SetScrollInfo` rounds `nPage` to the range size + 1,
so when the content is shorter than the window a value smaller than the real size is returned (measured: `nPage = 451` for
a client height of 528px). When you need the height, take it from `GetClientRect` (the tree has no header, so the client height is directly
the height of the row area).

## 4. Put the target row into the visible range before clicking

`row_rect` has the **contract that it can return an off-screen `y`** (it is a value with the scroll amount subtracted, so it
can be negative or below). If you send a click after only confirming it is within the range of the total row count, **you press outside the window and it becomes a
no-op**. A no-op moves neither the address bar nor the row count, so it is caught by no decision, and only output that looks like "any row could
be expanded" remains.

Scrolling is done with `SB_LINEUP` / `SB_LINEDOWN` of `WM_VSCROLL`. `handle_vscroll` moves by exactly one row height per message,
so the required number of steps can be computed.

```
target nPos = min(row * row_height, max(nMax - client height, 0))
steps       = |target nPos - current nPos| / row_height
```

After Posting the required number of steps together, reread with `GetScrollInfo` and repeat until `0 <= row_y` and
`row_y + row_height <= client height` hold. The script does this with
`Set-RowVisible`, and if it does not fit it **fails without sending the click** (failing rather than silently missing).

Measurement (aiming at row 400 with the Recycle Bin expanded to 485 rows): `nPos` moves to `12000` (= 400 × 30)
and row 400 comes to the top of the visible area. For the same row,

| `-TreeLevel` | Increase | Address bar | |
| --- | --- | --- | --- |
| `0` (wrong) | +15 | `C:\` → `…\$Recycle.Bin\…\$RNXM63N` | Pressed the row body (WARNING) |
| `1` (correct) | +1 | Still `C:\` | The toggle worked |

`scroll_offset` affects a row's `y`, so always reread it before computing the target row.

## 5. Choosing between the key route and the coordinate route

| | What it can do | Observation point |
| --- | --- | --- |
| Keys (`AttachThreadInput` → `SetFocus` → Post `WM_KEYDOWN`) | The selection moves, so **the pane navigates** | Row count + the address bar (ctrl id 1) and the status bar (ctrl id 3) |
| Coordinate click (`WM_LBUTTONDOWN`/`UP` on the toggle glyph) | Expansion only. **The selection does not move and it does not navigate** | Row count + "the address bar has not changed" |

That a click on the toggle glyph does not change the selection is by design
(`on_tree_toggle(..., select = false)` returns the selection to the original node). **Do not misread the address bar not changing
as "the click did not arrive".** Conversely, if the address bar changed, the toggle was not pressed even if
the row count increased.

Always confirm the result of `SetFocus` with the return value of `GetFocus()`. If the focus has not moved, not a single key
arrives.

**Do not send `ESC` to the tree.** Even a `WM_KEYDOWN` Posted from outside reaches the app's keyboard layer
if the focus is on the view. The tree's `ESC` is forwarded by [`TreeViewKeyHandler`](../../../src/presentation/keyboard/handlers/tree_view.rs) to the special stage,
so a `#32770` with the title `Confirmation` (the exit confirmation) appears (measured). If an `ENTER` follows, the app
exits. Send the cancellation of inline editing directly to the `Edit` for editing.

The key route can go in one shot to the last node with `End`. The tree's top level is assembled by
[`MainWindowInitializer::build_tree_roots`](../../../src/presentation/windows/main_window_initializer.rs)
(private), and **the last root is the Recycle Bin**
(Network is just before it).

## 6. Take the expected value from the OS side, and confirm even that it is not moving

Looking only at the app's display cannot detect the "drops everything" kind of defect. For the Recycle Bin,
`Shell.Application`'s `NameSpace(10)` becomes an independent observation point. What appears in the tree is only items with
`file_type.is_dir()` (only deleted folders; deleted files are
`FileType::ShellNamespace`), so what to match against is the count of `IsFolder`.

**Do not compare numbers taken at different times.** The contents of the Recycle Bin change by the minute
(during the verification of #1573, folders moved 440 → 443 → 446 → 470 over about 40 minutes).

Moreover, **the moment the app enumerated and the moment the OS was counted always differ.** It counts after waiting for the asynchronous expansion to complete,
so if the target increases in between, even a correct implementation mismatches, and **if it decreases, it accidentally hides a defect**.
A number taken from one side only is no basis whether it matches or not.

So the ground truth is **bracketed right before sending the input and right after the expansion completes**, and judged only when both ends match.
If it was moving, the script prints `match=INDETERMINATE` — the right response is to retake it with the target at rest, not to pretend it can be judged.

## 7. The pattern of verification (the track record of #1573)

For the defect in which a bit collision between `SFGAO_*` and `FILE_ATTRIBUTE_*` made the Recycle Bin 0 items (#1564),
the list side had been demonstrated at the time of the fix, but the tree side remained unconfirmed.
The result of checking with the above procedure is the following (144dpi, not maximized).

| Build | Route | Before expansion | After expansion | Increase | OS side (same time) |
| --- | --- | --- | --- | --- | --- |
| Fixed | Keys | 15 rows | 458 rows | **+443** | 443 |
| Fixed | Coordinate click | 15 rows | 458 rows | **+443** | 443 |
| Control | Keys | 15 rows | 15 rows | **0** | 446 |
| Control | Coordinate click | 15 rows | 15 rows | **0** | 446 |

**The control build reverts the pair "wide mask + raw SFGAO" together.** A control that merely reverts `sfgao_to_file_attributes` to
the identity comes out green — because if `SFGAO_QUERY_MASK` stays narrowed, `SFGAO_CANMOVE` (0x2) is not returned in the first place.
**If the control did not reproduce the symptom, first suspect how the control was made.** It is not evidence of "it is fixed".

On the fixed build's key route, after expansion, sending `→` once more to move to the first child makes the address bar return
`C:\$Recycle.Bin\S-1-5-21-…\$RZ1LO1X`. It is a second observation point independent of the count.
