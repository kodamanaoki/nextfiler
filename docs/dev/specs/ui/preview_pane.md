# Preview Pane

The side pane that shows the contents of the file under the cursor (`F3`). It decodes images with
WIC, shows text after detecting its encoding, and hands every other format to the operating
system's `IPreviewHandler` (PDF, Office documents and so on). The same pane carries the
[Details | Preview] tab band; this document covers the **Preview** tab and what both tabs share.
The Details tab is specified in [info_pane.md](info_pane.md).

Implementation:

| Layer | Files |
| --- | --- |
| application | `application/preview.rs` (request / result types, `classify_ext`, text decoding, size limits), `application/preview_exclusion.rs` (#1471) |
| job | `PreviewJob` in `application/job_manager/jobs.rs`, `JobManager::request_preview` |
| infrastructure | `infrastructure/preview_resolver.rs` (`NativePreviewResolver`), `infrastructure/wic_image.rs`, `infrastructure/temp_spill.rs` |
| presentation (control) | `presentation/windows/window_state/preview_controller.rs` (+ `preview_controller/floating.rs`), `preview_advance_controller.rs` (#1408), `slideshow_controller.rs` (#2015) |
| presentation (component) | `presentation/components/preview_host.rs` (+ `preview_host/`), `presentation/components/preview_window.rs` (#1443) |
| keys | `presentation/keyboard/handlers/preview.rs` (`PreviewKeyHandler`) |

Related documents: the placement in the main window is in [layout.md §2.4](layout.md#24-body-tree-view--panes--preview-pane),
the commands in [commands.md](../operations/commands.md), the `[preview]` settings in
[configuration.md §1.30](../operations/configuration.md#130-preview-preview), and the user-facing
summary in [features.md](../features.md).

## 1. Structure

```
WindowState
├─ ui_components.preview_host: Option<PreviewHost>    created lazily the first time the pane opens
│   ├─ TextBody      read-only EDIT child (text body, #1362; block selection #2003)
│   ├─ FindBar       EDIT child of the search band (#1362)
│   ├─ holder        WS_CHILD Static owned by a worker thread (IPreviewHandler, #1363)
│   └─ SessionTable  deadlines and quarantine of handler sessions (#1363)
├─ ui_components.preview_window: PreviewWindow        floating container (#1443), only while floating
└─ ui.layout_state   preview_visible / preview_width_px / side_pane_tab / preview_floating /
                     preview_generation / preview_in_flight / preview_shown / preview_request /
                     preview_text_source / preview_encoding_override / preview_deferred / …
```

- **There is exactly one `PreviewHost`.** The right dock and the floating window are two
  *containers* for it; the host is moved between them with `SetParent` (`PreviewHost::set_parent`)
  and never duplicated. The content it holds (an image DIB, the temporary directory of a spilled
  file, a running `IPreviewHandler`) owns resources and cannot be copied, which is why the Quick
  Look popup (#40), which had a second host, was removed in #1531.
- `PreviewHost` is self-contained and does not hold `WindowState`. It receives resolved content
  (`set_content`), the details strip (`set_details`), bounds, visibility, colors (`apply_theme`) and
  DPI (`update_dpi`) from `PreviewController`, and reports back by posting messages to the main
  window (`AppMessage::PreviewHandlerSettled`, `InfoPaneAction`, `WM_COMMAND`).
- Strings are localized by the controller; the component receives finished strings only.
- The Win32 parent-child relationship of the host and its children is described in
  [components.md](components.md).

## 2. Showing and hiding

| Item | Value |
| --- | --- |
| Toggle | `F3` (`toggle-preview`), View > Preview and Details menu "Preview Pane". `F3` works regardless of focus |
| Details tab | `toggle-info-pane` / View > Preview and Details menu "Details Pane" (no default key) |
| Switch tab only | Click on the tab band, `switch-side-pane-tab` (#2611, no default key, disabled while closed) |
| Saved state | `window.preview_visible` (default `false`), `window.preview_width` (96-DPI logical px), `window.side_pane_tab` (`"preview"` / `"details"`, default `"preview"`) |
| Width | Default 320, minimum 220 (`PREVIEW_MIN_WIDTH_PX`), maximum 70% of the client width; re-clamped on every layout (`main_window_layout.rs::preview_pane_width`) |

The open / close rule is one pure function, `side_pane_command`: **if the pane is open on the
command's tab, close it; otherwise open it on that tab.** `F3` targets the Preview tab and
`toggle-info-pane` the Details tab. Both tabs share the host, so the width, the divider, the theme,
the DPI, the `Tab` stop and the focus return on hiding are common to them.

While the Details tab is active, **no preview job is submitted**: `update_for_selection` branches
to `show_info` before anything else, and that branch is the only way to the submission code
(test: `details_tab_does_not_submit_preview_job`). The tab band click and `switch-side-pane-tab`
both go through `PreviewController::select_tab` → `apply_tab`, which on switching to Details also
cancels the job in flight (and advances the generation), stops the slideshow, drops a request held
back by an exclusion pattern, and releases what the host was holding (handler, EDIT, search band,
image). Switching back to Preview clears the shown identity, so the same file is generated again.
What the Details tab shows, and what it cancels when left, is in
[info_pane.md §2](info_pane.md#2-opening-and-switching).

On startup, `PreviewController::restore_after_init` creates the host if `preview_visible` was
saved as `true` and submits the first content.

## 3. Choosing what to show

All callers merge into `PreviewController::update_for_selection(state, pane_index)`:

| Caller | Why |
| --- | --- |
| `listview_notify_handler.rs` (`ILVN_COMMAND_TARGET_CHANGED`) | The cursor or the marks moved |
| `listview_notify_handler.rs` (`ILVN_GOT_FOCUS`) | The focus moved to the other pane, whose selection summary did not change and so sends no notification |
| `directory_listing_controller.rs` (the point where a folder move is committed, and the first streaming batch) | The list was replaced. The notification above carries only display indexes and does not fire when the index is the same before and after the move (`IDM_NAV_UP`, #1569) |
| `archive_password_controller.rs` | A password was entered for the archive being shown |
| `preview_advance_controller.rs` via `follow_cursor` | Stepping (#1408) and the slideshow (#2015) landed on a row |

Inside the controller, `show`, `select_tab`, `restore_after_init` and `apply_config` also call
it, and so does the slideshow when it switches the pane from the Details tab to the Preview tab.

The function decides one value, `PreviewShown`, and **does nothing when it equals the previous
value**. As a result, re-enumerating the same folder (`F5`, file watching) does not resubmit the
job, does not flash "Loading…", and keeps a manual encoding choice.

| Situation | `PreviewShown` | Shown |
| --- | --- | --- |
| 2 or more marked items | `Multi { count, total_size }` | Digest "N items selected · size total", same values as the status bar (`selection_summary`, `..` excluded, #2430) |
| 0–1 marks, cursor on a file | `File { folder_url, path, name, size, modified, attributes }` | File content (asynchronous) + details strip (synchronous) |
| 0–1 marks, cursor on a folder | `Folder { folder_url, path, name, modified }` | Folder icon, name, type, modified time |
| Nothing under the cursor | `CurrentFolder { url, item_count }` | The current folder's icon, name, type and item count |

- With exactly one mark, the **cursor row** is shown, not the marked row; otherwise the preview
  would stop following the cursor after one mark.
- The identity contains `folder_url` (the canonical URL of the folder being listed). An item's
  `path` alone does not identify it on connection file systems: SFTP / FTP paths are remote
  absolute paths without the host, so two hosts' `/a.txt` of the same size would be taken as the
  same file.
- **Stepping exception.** Stepping moves the cursor without touching the marks. While the cursor
  stays on the row stepping landed on (`layout_state.preview_advanced_to = (ViewId, path)`), that row
  is shown even if 2 or more marks remain. The mark is matched with the `ViewId` too, so it does not
  leak into the other pane or another tab showing the same folder.
- The details strip shows Type / Size / Modified / Attributes (and Encoding for text). It is built
  from the values the list already holds, without I/O.
- The title of the floating window, the heading of the details strip, and the headings of the
  file meta display and of the folder information pass through `safe_title`
  (`suspicious_name::display_safe` makes bidirectional control characters visible, #1987; see
  [configuration.md](../operations/configuration.md)). The folder information applies it once in
  `folder_info`, for both a subfolder under the cursor and the current folder (#2919). The body is
  not passed through it.

## 4. Choosing the kind of content

`NativePreviewResolver::resolve` classifies **by extension only** (`classify_ext`); the content is
not sniffed. The extension is taken from the display name (`logical_extension`), because cloud and
archive paths can be opaque IDs (`gdrive://<id>`).

| Category | Extensions (`IMAGE_EXTENSIONS` / `TEXT_EXTENSIONS`) | Resolution |
| --- | --- | --- |
| Image | png, jpg, jpeg, jpe, jfif, gif, bmp, dib, tif, tiff, ico, webp, heic, heif, jxr, wdp | WIC decode to a top-down 32bpp PBGRA DIB |
| Text | txt, md, markdown, rs, toml, json, yaml, yml, xml, html, htm, css, js, ts, jsx, tsx, c, h, cpp, hpp, cc, cs, java, py, rb, go, php, sh, bat, ps1, ini, cfg, conf, log, csv, tsv, sql, lua, kt, swift, gitignore, env | Read a prefix and decode (§7) |
| Other (including no extension) | — | Look up an `IPreviewHandler`; if none, meta display |

A file with an unlisted extension is **not** tried as text; it goes to the handler lookup, and
without a handler to the meta display "This format can't be previewed".

The handler CLSID is the default value of the shellex category `{8895b1c6-b41f-4c1c-a562-0d564250836f}`,
searched in this order: `HKCR\.ext\shellex\{…}` → `HKCR\<ProgID of .ext>\shellex\{…}` →
`HKCR\SystemFileAssociations\.ext\shellex\{…}`.

### 4.1 Limits

| Constant | Value | Exceeded → |
| --- | --- | --- |
| `MAX_IMAGE_BYTES` | 48 MiB of file | Meta "File too large to preview" (`TooLarge`) |
| `MAX_IMAGE_PIXELS` (`wic_image.rs`) | 40,000,000 decoded pixels | `TooLarge` (a small compressed file can expand to a huge image) |
| `TEXT_PREVIEW_LIMIT_BYTES` | 256 KiB, read on every selection change | Text truncated, with a note at the end |
| `TEXT_PREVIEW_FULL_LIMIT_BYTES` | 8 MiB, read only on "Load the Whole Text" | Truncated again; the note points to the viewer (`V`) |
| `MAX_HANDLER_SPILL_BYTES` | 64 MiB of a virtual file written to a temporary file | `TooLarge` |

Images and spills are checked against the item's size first; every kind is also bounded while
reading (one byte past the limit is read), so a file system that reports no size, or a size that
is smaller than the real data, is still bounded. Text has no size check before reading.

The 256 KiB default must not be raised (#2002): putting the body into the EDIT costs about
93 ms/MiB on the UI thread (measured: 32 ms at 256 KiB, 742 ms at 8 MiB), and that cost is paid
every time the selection moves.

### 4.2 Virtual files

Images, text and spills are read through `FileSystem::open_read_bounded` with the limit plus one
byte (`read_bounded`, #1091), so local files, cloud files and archive entries take the same path.
`open_read` must not be used here: an archive's `open_read` extracts the whole entry before
returning, so the limit has to reach the file system's entry point (test:
`text_preview_reads_through_bounded_entry_point`). An `IPreviewHandler` needs a real file: a local file is passed by its
own path; a virtual file (cloud, archive) is spilled to a temporary directory under the fixed name
`preview.<ext>` (never the item name, which could contain `..\`). The temporary directory is
dropped after the handler is unloaded.

### 4.3 Meta display

Every failure ends in a meta display (icon for local real files only, name, reason, size), never in
a crash or an empty pane:

| `MetaReason` | Message key |
| --- | --- |
| `Unsupported` | `preview-meta-unsupported` |
| `TooLarge` | `preview-meta-too-large` |
| `DecodeFailed` | `preview-meta-failed` (read / decode / spill errors, handler creation failure, a panicked job) |
| `HandlerUnresponsive` | `preview-meta-handler-unresponsive` (§6) |
| `ArchivePasswordRequired` / `ArchivePasswordIncorrect` | `preview-meta-archive-password-*`, pointing to View › Archive › "Enter Archive Password" (#2177) |

## 5. Generation and stale results

```
update_for_selection ─► show_file ─► submit_preview ─► JobManager::request_preview
                                                          │  PreviewJob (Concurrent lane, STA)
                                                          ▼
                     handle_preview_ready ◄── AppMessage::PreviewReady { job_id, target, result }
```

- `submit_preview` is the only submission point. Its three callers are `show_file` (selection),
  `load_excluded` (#1471) and `load_full_text` (#2002); they differ only in the request's
  `text_limit` and in whether a manual encoding is carried over.
- Each submission increments the generation (`PreviewTarget`, a `u64`), cancels the job in flight,
  forgets the previous text source and shows "Loading…" (the details strip stays).
- `PreviewJob` checks its cancellation token **before and after** resolving, so a long read whose
  selection has moved on is discarded on the worker.
- `handle_preview_ready` drops any result whose `target` differs from the current generation.
- Switching to a digest or to folder information calls `invalidate` (generation + cancellation)
  first, so a late result of the previous file cannot overwrite it.
- If the job dies without returning a result (a panic in the job), the controller builds
  the same `DecodeFailed` meta display from the remembered request (`dedicated_panic.rs::release_preview`,
  #2646).
- `PREVIEW` is a `Dedicated` operation type (`job_manager.rs`): its completion is delivered only
  as `AppMessage::PreviewReady` and does not go through the generic completion route, whose
  list refresh would reset the selection and resubmit the job in an endless loop.

## 6. Handler isolation (#1363 / #2482)

An `IPreviewHandler` is created and driven on **one dedicated STA thread per display**
(`handler_session.rs`); the UI thread only posts commands and never waits. Calling the handler on
the UI thread would put it in an STA modal loop that answers sent messages but does not deliver
keyboard or mouse input while a surrogate hangs.

- Creation tries `CLSCTX_LOCAL_SERVER` first and falls back to `CLSCTX_INPROC_SERVER` (many
  handlers declare `prevhost.exe` as surrogate and fail `DoPreview` in-process). Initialization tries
  `IInitializeWithFile` → `IInitializeWithItem` → `IInitializeWithStream`.
- The holder window is created by the worker **after** the handler is initialized, so file I/O on a
  slow share does not tie the UI window to the worker.
- While creation is pending the host shows "Loading…". Completion arrives as `NFPV_HANDLER_DONE`;
  the host then shows the holder or falls back to `DecodeFailed`, and posts
  `PreviewHandlerSettled` (the slideshow restarts its interval from there).
- **Deadline**: `HANDLER_TIMEOUT` = 15 s, checked every 500 ms (`HANDLER_WATCH_INTERVAL_MS`). On
  expiry the host shows `HandlerUnresponsive` and abandons the thread (it cannot be stopped). The
  deadline also runs for sessions that were replaced by a newer selection.
- **Quarantine**: the CLSID of an abandoned session is not created again until one of its hung
  sessions returns; until then a request for the same format falls back immediately.
- **One at a time per CLSID** (`MAX_LOADING_PER_CLSID` = 1, #2482). A second request for the same
  handler starts no thread; it waits in a single pending slot that later requests overwrite, so only
  the last selection is loaded when the previous one returns. If the previous one passes its
  deadline, the pending request falls back without waiting.
- The handler's process is never killed (an Office handler can share a process with a document the
  user has open).
- Most handlers run in `prevhost.exe` or in their application's own process, so their crash does
  not reach NextFiler.
- **Not isolated**: an in-process handler without a surrogate runs inside NextFiler, so its crash
  takes the program down. If it hangs while drawing, it can still be detached from the display, but
  closing the window can wait on it, because the holder is a descendant of NextFiler's window (the
  main window, or the floating window while floating).

Tests: the pure `SessionTable` in `handler_session.rs`
(`loading_session_times_out_and_quarantines_clsid`, `late_completion_after_timeout_is_disposed_and_lifts_quarantine`,
`second_load_of_same_clsid_is_deferred_until_first_returns`, `rapid_selection_on_hung_handler_abandons_at_most_cap`,
`blocking_loader_does_not_block_start`, …).

## 7. Text viewer

### 7.1 Encoding

Detection (`decode_text_from`): BOM → valid UTF-8 → otherwise the **system ANSI code page**
(`GetACP`, mapped by `TextEncoding::from_ansi_codepage` to a named encoding: Shift_JIS, GBK,
EUC-KR/UHC, Big5, Windows-874, Windows-1250 to 1258). The result appears in the Encoding row of the
details strip.

A manual choice (`preview-encoding`, the right-click "Reopen with Encoding" or the same item of
View > Preview and Details, #1361) offers Auto-detect
plus `TextEncoding::MENU_CANDIDATES`: UTF-8, UTF-16LE, UTF-16BE, Shift_JIS, EUC-JP, ISO-2022-JP,
GBK, EUC-KR, Big5, Windows-1251, Windows-1252. Re-decoding uses the raw bytes kept in
`preview_text_source`, so **no file read happens**. The choice is valid only while that file is
shown; it is cleared when the target changes, and kept across "Load the Whole Text".

### 7.2 Body

The body is a read-only `EDIT` (`text_body.rs`), so selection, `Ctrl+C`, scrolling, `PageUp` /
`PageDown` / `Home` / `End` are Win32's own. `Ctrl+A` is sent explicitly (`NFPV_SELECT_ALL`),
because a read-only EDIT does not implement it. A truncated body ends with `preview-truncated`
(more can be loaded) or `preview-truncated-full` (the 8 MiB limit was reached). "Load the Whole
Text" is reached from the right-click, the same item of View > Preview and Details, and the command
`preview-load-full`.

The EDIT sends `WM_CTLCOLORSTATIC` (not `WM_CTLCOLOREDIT`) because it is read-only, so the host
answers both. Only `DarkMode_Explorer` is applied, for the scroll bar.

### 7.3 Search bar

`/` opens a band at the bottom of the pane (above the details strip) only while text is shown.
Each keystroke jumps to the next match; `Enter` / `Shift+Enter` move forward / back; `Esc` or `Tab`
closes the band and returns to the body. The right end shows `3 / 17`, or "No matches" in the
warning color. Matching is case-insensitive with a one-character-to-one-character fold (`ß` is not
expanded) and does not take overlaps; only the current match is highlighted. Offsets are UTF-16
code units (`search.rs`), so surrogate pairs do not shift the selection. The match index table is
built once per body and only while the band is open (about 8 bytes per character).

### 7.4 Block selection (#2003 / #2050)

`Alt`+drag (`Alt+Shift`+drag to extend) or `Alt+Shift+↑/↓/←/→/Home/End` selects a rectangle of
visual lines × x pixels (`block_selection.rs`, pure). It is drawn over the EDIT by double-buffered
`WM_PRINTCLIENT`; the invariant is that **the EDIT's own selection is empty while a rectangle
exists**, so any operation that changes the EDIT selection discards the rectangle. `Esc` discards it
(after closing the search band first, if open). Copy (`Ctrl+C` while a rectangle exists, or the
right-click "Copy Selection", `preview-copy-text`) joins the rows with `\r\n`; without a rectangle,
`preview-copy-text` copies the linear selection and plain `Ctrl+C` is left to the EDIT.

## 8. Image viewer

- **Zoom and pan** (`image_view.rs`, pure): `Ctrl+wheel` zooms around the cursor from 25% to 800%
  (`MIN_SCALE` / `MAX_SCALE`, step ×1.25); double-click toggles fit / actual size; once the image is
  larger than the frame, dragging pans and the plain wheel pans vertically by the Windows "lines to scroll" setting (16 px per line at 96 DPI, scaled; at most the frame height; 0 turns it off; #3417) (a notch sent in small
  parts pans as far as a whole one, #3385). "Fit" is stored as "no
  scale" and recomputed from the frame, so it follows the pane width while dragging the divider. A
  new file returns to fit.
- **Rotation and flip** (#1488, `orientation.rs`, pure): the state is "mirrored?" + "quarter turns
  clockwise" (the 8 elements of D4). A change builds one reordered DIB, because `AlphaBlend` accepts
  neither negative widths nor transforms. Changing the orientation returns to fit. Only the display
  changes; the file is never rewritten, and a new file starts unrotated.
- **Copy** (`preview-copy-image`): `CF_DIB` in the orientation as seen, **composited onto white and
  opaque** (most receivers read only BGR from a 32bpp DIB, so translucent areas would turn black;
  `CF_DIBV5` alone, which can carry alpha, could not be pasted into receivers that do not read V5).
- Entry points: the image right-click menu (rotate left / right, flip horizontal / vertical, actual
  size, fit, copy), the commands `preview-rotate-left` / `-right`, `preview-flip-horizontal` /
  `-vertical`, `preview-actual-size`, `preview-fit`, `preview-copy-image`, and `[` / `]` while the
  preview has focus and shows an image. The key lane posts `NFPV_IMAGE_OP` and the command lane calls
  `PreviewHost::apply_image_op`; both end in the same `apply_image_op`. These image items are not in
  the menu bar's View menu (unlike the encoding choice and "Load the Whole Text", §7).
- Transparent images are drawn with `AlphaBlend` over the pane background.

## 9. Stepping, slideshow and exclusion

These are specified elsewhere; the preview side only provides the target:

- **Stepping** (`preview-next` / `preview-prev`, #1408) and the **slideshow** (`preview-slideshow`,
  #2015): rules in [commands.md](../operations/commands.md); settings `[preview] advance_across_folders`
  and `slideshow_interval_secs` in [configuration.md §1.30](../operations/configuration.md#130-preview-preview).
  The slideshow interval restarts when content has actually been put on the host
  (`content_shown`, `on_handler_settled`), and it does not advance while a handler is still loading
  (`awaiting_handler`).
- **Exclusion from automatic loading** (`[preview] excludes`, #1471): when `holds_back` matches,
  the request is kept in `preview_deferred`, the details are shown and the body is replaced by
  `preview-excluded`. "Load This File" (`preview-load-excluded`) submits the kept request. Inside an
  archive the outermost archive file is also matched; on connection file systems the decoded URL of
  the row is matched (#2435). A settings change re-renders only when the decision for the shown file
  changes. Folder icons are not fetched for excluded places, because `SHGetFileInfoW` runs on the UI
  thread.

## 10. Floating window (#1443)

`toggle-preview-window` (no default key) moves the host into `PreviewWindow`, a top-level window
owned by the main window. Whether it should exist is one expression, evaluated by
`PreviewController::sync_window`: `preview_visible && preview_floating && host created`. Every entry
point (`F3`, the Details command, `×`, `Esc`, the toggle, startup restore) changes the state and calls
it.

- While floating, the dock takes no width (`preview_pane_width` returns 0).
- Shown with `SW_SHOWNA`: the focus stays in the list. Clicking the window passes the focus to the
  host.
- Always on top by default (`toggle-preview-window-topmost`, `window.preview_window_topmost`,
  default `true`). Position and size are saved in `window.preview_window_bounds` (screen
  coordinates, physical px) and `window.preview_floating`.
- `×` does not destroy the window; it posts a **close** (not a toggle) to the owner, so a key repeat
  cannot turn into a reopen.
- On `WM_DESTROY` the host is moved back to the main window and hidden, so the host never dies
  with the floating window.
- The window follows the owner's `WM_ENABLE` (modal dialogs) and `WM_SHOWWINDOW` (tray), and drops
  topmost during a modal, so it cannot post into a `WindowState` borrowed by a modal loop.
- Keys only in the floating window: `←` / `→` step to the previous / next file (not while text is
  shown, where they move the caret), and `Esc` closes the window when there is no search band or
  block selection to cancel.

## 11. Keyboard, focus and mouse

The preview is a stop at the end of the `Tab` cycle (left out while closed); clicking also gives it
focus. Key routing (`KeyEventFilter`) has two lanes: `ActiveControl::Preview` (body) and
`ActiveControl::PreviewFind` (search input). Neither consults the binding table, so the list's keys
are never taken.

| Key | Condition | Effect |
| --- | --- | --- |
| `/` | Text shown | Open the search band |
| `Esc` | Search band open / block selection / floating | Close the band → discard the block → close the window |
| `Ctrl+A` | Text shown | Select all |
| `Ctrl+C` | Block selection exists | Copy the block (otherwise the EDIT copies) |
| `Alt+Shift+arrows/Home/End` | Text shown (`WM_SYSKEYDOWN`) | Extend the block selection |
| `[` / `]` | Image shown | Rotate left / right |
| `←` `→` `Home` `End` `Enter` `Delete` | Details tab with tag chips | Chip navigation (#2611) |
| `↑` `↓` `PageUp` `PageDown` | Details tab whose rows do not all fit | Scroll the rows (#3382) |
| `Enter` / `Shift+Enter` / `Esc` / `Tab` | Search input | Next / previous / close |

A key that would do nothing is not consumed (#1379). Keys handled earlier by `GlobalKeyHandler`
behave the same inside the preview: the focus-independent allow list (`F1`, `F3`, `F6`, and
`preview-next` / `preview-prev` / `preview-slideshow` when bound to a function key `F1`–`F24`),
`Tab`, and
`Ctrl+{Insert, F4, PageUp, PageDown}` (`Ctrl+Insert` opens a new tab, not a copy). The details are in
[keyboard.md](../operations/keyboard.md).

The mouse wheel goes to the pane under the cursor, not to the focused one. On the Details tab it
scrolls the rows when they do not all fit (`Ctrl`+wheel does nothing there).

## 12. Theme, DPI and accessibility

- Colors come through `PreviewHost::apply_theme(PreviewColors)` and DPI through `update_dpi`, both
  from the common `apply_theme_all` route. Fonts are rebuilt by assignment, so the old ones are
  released in `Drop` (test: `update_dpi_rebuilds_both_fonts_at_the_new_scale`).
- MSAA (#2612, `accessible.rs`): the host returns its own provider **only on the Details tab** (tab
  band and tag chips). On the Preview tab `WM_GETOBJECT` goes to `DefWindowProcW`, so the body EDIT,
  the search input and the handler holder stay in the accessibility tree.

## 13. Limitations

- Classification is by extension only; a text file with an unknown extension is not shown as text.
- Only the current search match is highlighted, and case folding is one character to one character.
- The text body is capped at 8 MiB even when loaded fully; larger files are left to the viewer (`V`).
- An in-process handler without a surrogate is not isolated (§6).
- Rotation does not persist and is not written to the file (rotating the file itself is a separate
  command, #2016).

## 14. Tests

| Area | Where |
| --- | --- |
| Classification, decoding, limits | `application/preview.rs`, `infrastructure/preview_resolver.rs` (`unsupported_extension_falls_back_to_meta`, `oversized_image_falls_back_to_meta_too_large`, `text_over_the_full_limit_is_still_truncated`, …) |
| Job cancellation and failure | `application/job_manager_test/refactor_unit_tests.rs` (`PreviewJob`) |
| Target choice, identity, tabs, exclusion | `presentation/windows/window_state/preview_controller.rs` tests |
| Handler deadlines and quarantine | `preview_host/handler_session.rs` |
| Zoom / pan, orientation, search, block selection | `preview_host/image_view.rs`, `orientation.rs`, `search.rs`, `find_bar.rs`, `block_selection.rs` |
| Keys | `presentation/keyboard/handlers/preview.rs` |
