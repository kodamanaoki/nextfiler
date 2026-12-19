# Details Pane

The **Details** tab of the side pane (#1507): a heading, a two-column list of label / value rows for
what the active pane has selected, and the tags of that selection as chips. It shares the window,
the width, the divider and the [Details | Preview] tab band with the
[preview pane](preview_pane.md); this document covers what the Details tab shows and how it is
operated. Code and commands call it the *info pane* (`toggle-info-pane`, `IDM_VIEW_INFO_PANE`,
`info_view.rs`); the UI and the [glossary](../../glossary.md) call it the *details pane*.

Implementation:

| Layer | Files |
| --- | --- |
| presentation (control) | `presentation/windows/window_state/preview_controller.rs` (`show_info`, `build_info`, `sync_info_metadata`, `handle_info_metadata_ready`, `sync_after_watch_diff`, `sync_info_links`, `handle_info_links_ready`, `link_rows`, `stream_rows`, `refresh_info`, `select_tab` / `apply_tab`), `tag_controller.rs` (`details_targets`, `details_tags`, `handle_unassign_tag`, `open_tag`) |
| presentation (component) | `presentation/components/preview_host/info_view.rs` (`InfoView`, tab band, `details_layout` / `split_details`, chip layout and drawing), `preview_host.rs` (`set_info`, `set_tab`, clicks, the wheel, the scroll bar, `NFPV_CHIP_*`, `NFPV_INFO_SCROLL`), `preview_host/accessible.rs` (#2612) |
| state | `InfoShown` / `InfoShape` / `InfoKey` / `InfoTargetId` and the `info_*` fields in `window_state/layout_state.rs` |
| job | `InfoMetadataJob` and `InfoLinksJob` in `application/job_manager/jobs.rs`, `JobManager::request_info_metadata` / `request_info_links` |
| link reader | `LinkInfo`, `NamedStreams` and `LinkInfoReader` in `domain/link.rs`, `NativeLinkInfoReader` in `infrastructure/link_info.rs` |
| messages | `AppMessage::InfoMetadataReady`, `AppMessage::InfoLinksReady`, `AppMessage::InfoPaneAction` (`main_window/app_message.rs`, handled in `app_messages.rs`) |
| keys | `presentation/keyboard/handlers/preview.rs` (`PreviewBodyState::chips` / `chip_removable`) |

Related documents: opening, closing, the width and the floating window in
[preview_pane.md](preview_pane.md) (§2, §10); what tags mean, rules and the quick assignment popup
in [tags.md](tags.md); the metadata resolver shared with the list columns in
[columns_and_roles.md](../../development/columns_and_roles.md); the MSAA tree in
[accessibility.md](../../development/accessibility.md); the user-facing summary in
[features.md](../features.md).

---

## 1. Structure

The Details tab owns no window. It is a display mode of `PreviewHost`: the host draws the tab band
at its top edge, and while `HostState::tab == SidePaneTab::Details` it draws the `InfoView` it was
handed into the body instead of a preview.

- `InfoView` holds only strings that are already localized (`title`, `rows: Vec<InfoRow>`, each a label, a value and an `is_path` flag)
  and an optional `InfoTagSection`. The host draws what it receives and does not depend on i18n.
- The rows are drawn by the same `draw_details` as the preview's detail strip: the title on one line
  with an end ellipsis, then a label column one third of the width wide and the value to its right.
  A value with `is_path` (the link target and the other names, §5.1) is shortened in the middle
  (`DT_PATH_ELLIPSIS`, with the end ellipsis as a fallback) so that the file name stays visible; the
  preview's strip passes `false` for every row, and the Location row keeps the end ellipsis.
- The tab band is split into two halves, [Details] on the left. The selected tab is **bold and
  underlined** (at least 2 px, scaled with DPI), not only a different shade, so it stays
  distinguishable in high contrast (#905).
- Drawing and hit testing of the band (`tab_rects`) and of the chips (`tag_chip_layout`) each come
  from one pure function, so the drawn element and the element that answers a click cannot drift
  apart.
- The body is laid out by `layout_details` (through `details_layout`): the
  heading and rows with their scroll position, the tag section and the scroll bar range. Drawing,
  clicks, the keys, the scroll bar and MSAA all use that one result, so none of them can disagree
  about where a row or a chip is (§4, §7).

## 2. Opening and switching

| Entry | Effect |
| --- | --- |
| `toggle-info-pane` / View > Preview and Details menu "Details Pane" (no default key) | Opens the pane on Details, or closes it if it is already open on Details |
| `F3` (`toggle-preview`) | Opens the pane on Preview, or closes it if it is already open on Preview |
| Click on the tab band | Switches tabs while open (`InfoPaneAction::SelectTab`) |
| `switch-side-pane-tab` (#2611, no default key) | Swaps the tab while open; does nothing while closed |

The open / close rule is `side_pane_command` (test: `side_pane_command_table`, all 8 combinations):
open on the command's tab, unless the pane is already open on that tab, in which case close it and
keep the tab. The tab is saved as `window.side_pane_tab` (`"details"` / `"preview"`, default
`"preview"`), so the pane reopens on the same tab after a restart.

Switching goes through `PreviewController::select_tab` → `apply_tab`, which first drops both shown
identities (`preview_shown`, `info_shown`) so the new tab is always rebuilt, then:

- **to Details**: stops the slideshow, cancels the preview job (and advances its generation), drops
  a request held back by an exclusion pattern, and releases what the host held (handler, EDIT,
  search band, image).
- **to Preview**: cancels the metadata read (§5), drops the metadata already read and the last
  `InfoView`, and empties the host's Details content.

Closing the pane (`hide`) also cancels the metadata read and drops `info_shown`.

## 3. Choosing the target

`update_for_selection` sends every caller (cursor move, folder navigation, re-listing) to
`show_info` while the Details tab is active, before any preview code runs (test:
`details_tab_does_not_submit_preview_job`). `show_info` reads the target with the same
`selection_target` as the Preview tab:

| Selection | Shape | Shown |
| --- | --- | --- |
| 2 or more marks | `Multi` | The marked set, counted by `selection_summary` — the same count and size as the status bar ([status_bar.md](status_bar.md)) |
| 0–1 marks, cursor on a file or folder | `Item` | The cursor row. With one mark elsewhere, the cursor row is still shown (the mark does not pin the pane) |
| Cursor on `..`, or no cursor | `Folder` | The current folder |

- **Advance landing row** (#2430): while the cursor stays on the row that `preview-next` /
  `preview-prev` / the slideshow landed on, the summary is reset, so that row is shown as `Item`
  even if 2 or more marks remain (test: `details_tab_follows_advance_landing`).
- **Search results** (`search://`): the base of "Location" and the `Folder` title come from the
  search's origin, not from the search URL (`location_base`; test:
  `search_result_details_show_the_base_not_the_search_url`).
- Everything is built from values the list already holds. `show_info` performs no I/O on the UI
  thread (`Path::exists()` and similar calls block for tens of seconds on a NAS); the only read
  that touches the file is the metadata job (§5).

## 4. Rows

`build_info` turns the target into the heading and the rows:

| Shape | Heading | Rows, in order |
| --- | --- | --- |
| `Item` | The item name (`safe_title`) | Type, Location, Size, Created, Modified, Attributes, then the link rows (§5.1), then the stream rows (§5.2), then the metadata rows |
| `Multi` | `info-title-multi` ("N items selected") | Items, Total size |
| `Folder` | The folder name (`safe_title`) | Location |

Rows of `Item`:

| Row | Value | Omitted when |
| --- | --- | --- |
| Type | `file-type-dir` for a folder, `file-type-file` with the upper-cased extension, or `file-type-file-generic` without one (the same rule as the "Type" column) | — |
| Location | See below | — |
| Size | `format_size(item.size)` | The item is a folder (the list's size of a folder is 0) |
| Created | Local time, `%Y/%m/%d %H:%M` | The FS or item has no creation time (the row is dropped rather than showing "Unknown"; test: `info_rows_omit_missing_created`) |
| Modified | Local time, `%Y/%m/%d %H:%M`; `file-date-unknown` without a value | — |
| Attributes | Read-only, Hidden, System joined with ", "; `preview-attr-none` ("—") when none is set, including the 0 that cloud and archive items carry | — |
| Link rows | See §5.1 | The item is not a link, or its link information is not read yet |
| Stream rows | See §5.2 | The item has no named stream, or its stream information is not read yet |
| Metadata | See §5 | The field has no value |

**Location.** For a plain listing, the current folder's display text, built like the address bar
(`address_bar_view`) but without the Shell display-name query, which is I/O. For an item that the
enumeration placed in a subfolder (search results, flattened listings), the item's
`relative_dir` is joined onto that base with `/` if the base contains `://` and `\` otherwise,
without doubling a trailing separator (`joined_location`). A `relative_dir` that has its own root
(lists with no origin, such as the cross-location tag view, #1772) is the whole location and is not
joined. `item.path.parent()` is never used: for flat-ID file systems (Google Drive, Box) the path
does not describe where the item is.

**Text safety.** The title goes through `safe_title`, and Location, the metadata values and the tag
names go through `display_safe`, so control characters and bidirectional overrides in them cannot
rearrange the pane. The Type value embeds the item's extension, and that extension goes through
`display_safe` as well (`PreviewController::type_text`, #2946), the same spelling as the list's
"Type" column (see
[configuration.md, visualizing bidirectional control characters](../operations/configuration.md#visualizing-bidirectional-control-characters-1987)).

**Overflow** (#3382). The heading and the rows scroll together; the tag section does not scroll.
When everything fits, the layout is the same as before: the tag section sits right under the last
row, and there is no scroll bar and no key is consumed. When the rows do not fit, the pane gets a
vertical scroll bar and the tag section is pinned to the bottom edge (§7). Where the rows can no
longer leave room for the tag section, the rows scroll over the whole pane (§7).

The wheel scrolls by the number of lines set in Windows (at most one page) per notch, through the shared `wheel::notch_distance` (#3417); `Ctrl`+wheel
does nothing on the Details tab. The position is kept when the **same target** (pane, tab, folder
and path, `InfoTargetId`) is read again, because the metadata, link and stream rows arriving or
the rows changing for a moment must not throw the user back to the top; it returns to the top for
another target and on a tab switch. If the rows shrink for a moment, the position is clamped for
drawing only, so it returns when the rows do (test:
`the_scroll_survives_a_reread_and_resets_on_another_item`). A folder listed in parts can show
another row until the cursor row arrives; the position from before the listing is set aside
(`info_scroll_parked`) and returns with that row (test:
`the_details_scroll_survives_a_listing_in_parts`).

The heading is also the title of the floating window (#1443) while the pane is floating
(`set_window_title`).

## 5. Asynchronous metadata

For a single file, the rows after Attributes come from the same metadata resolver as the list's
metadata columns (`RoleKind::Metadata`, #1385). They are read in a job, not on the UI thread.

**What is read.** `info_metadata_target` accepts only an `Item` that is not a directory and whose
`RoleItem` is not virtual. "Virtual" is the list columns' rule (`resolves_as_virtual`): URL-shaped
cloud paths, relative paths that are not shell parsing names (remote and in-archive items), WSL
distribution roots, and paths with a component the shell cannot address. A local path or a UNC path
on an SMB share is read. `Multi` and `Folder` read nothing.

**Rows.** For each field of `MetadataField::ALL` in order — Date taken, Dimensions, Title, Artist,
Album, Pages — a row is added **only if that field has a value** (decided per field, not per item;
test: `info_rows_skip_missing_fields`). The label is the column heading (`label-col-*`) and the
value is the column's cell text (`metadata_cell_text`): `%Y/%m/%d %H:%M` for the date, `W × H`,
artists joined with "; ", the page count as a number.

**Submission and staleness.** `sync_info_metadata` decides what is read, and
`submit_info_metadata` is the only place that submits:

1. The identity is `InfoKey` (current folder URL, path, size, modified time). If the metadata held
   or the read in flight is for the same key, nothing is submitted (test:
   `same_item_does_not_resubmit_info_metadata`).
2. If only the size or the modified time differs, it is the same item, changed on disk (#3384). The
   rows read before stay until the new result arrives, and a read in flight is not cancelled: one
   more read runs after it, so a file that is written continuously neither flickers nor piles up
   reads (tests: `a_changed_file_keeps_its_rows_until_they_are_read_again`,
   `repeated_writes_do_not_stack_metadata_reads`).
3. Otherwise it is another item: the held metadata is dropped, the job in flight is cancelled,
   `info_generation` is advanced, the key is recorded in `info_pending`, and
   `request_info_metadata` submits an `InfoMetadataJob` on the Concurrent lane (test: `details_tab_submits_info_metadata_for_local_file`).
4. With no target, the job in flight is cancelled and the held metadata is dropped.

The job checks its cancellation token before and after the read and then posts
`AppMessage::InfoMetadataReady { job_id, target, metadata, in_use }`. Its completion route is **Dedicated**
(test: `info_metadata_completion_route_is_dedicated`): on the generic route each completion would
re-fetch the list, reset the selection and submit again. A panic in the job is released as the same
message with `metadata: None` (`release_info_metadata`; test: `panic_releases_info_metadata`).

`handle_info_metadata_ready` adopts a result only if `target` equals the current
`info_generation` (test: `stale_info_metadata_is_discarded`). An empty result is stored as an empty
`ItemMetadata`, meaning "read, nothing found"; storing nothing would make every redraw miss the key
and submit again. Adopting calls `refresh_info`. Leaving the Details tab or closing the pane cancels
the read (test: `leaving_details_cancels_info_metadata`).

**A file in use** (#3384). While another program has the file open for writing, the property store
of some formats cannot be opened (a sharing violation, whatever the writer shares; measured on JPEG
and DOC, while DOCX can be read). `RoleResolver::read_metadata` reports only that failure as
`FileInUse`. The rows read before then stay, and the file is read again on the next watch diff or
re-listing, or when the cursor comes back to it (`info_metadata_retry`, `reread_stale_info`; test:
`a_file_in_use_keeps_the_metadata_and_is_read_again`). If the list changed while that read was
running, it runs once more right away (`info_metadata_stale`; test:
`a_change_during_a_read_that_finds_the_file_in_use_is_not_lost`). Any other failure, such as a
broken image, means "no value" and removes the rows.

Two results of a file that is being written do not count as its metadata (#3384). If a read finds
nothing and the list changed during it, that version is already gone: the rows stay and the file is
read once more (test: `an_empty_result_of_an_older_version_does_not_remove_the_rows`). If another
file took the place of the one that was read (an added or renamed file under the same name,
`note_replaced_file`), it is read even if its size and time are the same. The old rows stay only
until that read ends, and are dropped even if it finds the new file in use (tests:
`a_replaced_file_does_not_lend_its_metadata_to_the_new_one`,
`both_routes_report_a_replaced_file_to_the_details`).

Until the first result for an item arrives, the rows up to Attributes are shown without the metadata
rows.

### 5.1 Links

What the item points to and its other names (#3373), and its named streams (§5.2, #3374), are read
by a **separate job**,
`InfoLinksJob`, not by `InfoMetadataJob`: reading the metadata follows the link, so while the
target does not answer (21 s was measured for a server that does not) the link rows would be held
back with it. Two notifications come from one job (`AppMessage::InfoLinksReady`, Dedicated route,
registered as `INFO_LINKS => Dedicated`): the first carries the kind, the target and the
other names with `state: None`; the second (`finished`) adds whether the target exists.

**What is read.** `info_links_target` accepts a file or a folder (a folder can be a reparse point,
and can also carry named streams, §5.2). As for the metadata, a
virtual path (`RoleItem::is_virtual`) is out of scope, and so are `Multi` and `Folder`.
`submit_info_links` is the only place that submits, keyed by the same `InfoKey` as §5, with its own
`info_links_generation` so that a late result is discarded.

**Rows**, in this order (`link_rows`); a row is omitted when its condition does not hold:

| Row | Value | Omitted when |
| --- | --- | --- |
| Link type | "Symbolic link" or "Junction". A volume mounted on a folder has the same reparse tag and also reads "Junction", with `\\?\Volume{GUID}\` as its target | The item points nowhere |
| Link target | The target as stored (a relative symbolic link stays relative); a path row | The item points nowhere |
| Link status | "Target not found" / "Target could not be checked" | The state is not read yet, or the target exists |
| Hard links | The number of names, including the one the item was reached by, as plain text | The file has one name |
| Other names | One path row per name (at most 50); the label is on the first row only | The file system gives the count but not the names (SMB) |
| (no label) | "N more", when the count is larger than the names listed plus one | Every name is listed |

"Target not found" is for the Win32 errors 2 and 3 only; any other failure (no permission, a server
that does not answer) is "could not be checked". Every target and name goes through `display_safe`.

**Staleness.** A new name, or a target that came back, changes neither the size nor the modified
time that make up `InfoKey`. Re-listing the folder, and a file-watch diff (`mark_info_stale`),
therefore mark the held result stale, and `reread_stale_links` reads it again — **one read at a
time** for the same item, waiting for the one in flight, so repeated listings do not pile up readings
of a server that does not answer. Moving to another item cancels the read and starts the next one; a
cancelled read that already waits for a server ends by itself and its result is discarded.
A change of the size or the modified time of the same item is handled the same way (#3384).
The previous rows stay on screen until the new result arrives (a pointer that is read again keeps
the state shown so far until its target is checked). Leaving the Details tab or closing the pane
cancels the read. A panic releases the wait as "no link information" (`release_info_links`; test:
`panic_releases_info_links`).

**The item itself can be slow or absent.** A row of the drive list is read too. A drive without media
shows no rows and no "insert a disk" dialog (`with_fail_critical_errors`), and an item on a server
that does not answer waits on the job thread only, as a target does.

**SMB.** Only the number of names is available; the names are not listed (no row for them).

### 5.2 Named streams

The names and sizes of the alternate data streams (#3374) are read by the same `InfoLinksJob`
(`FindFirstStreamW`), so the cancellation, the generation check and the re-read on a listing change
of §5.1 apply unchanged; they arrive with the first notification. Rows (`stream_rows`), all plain
text rows:

| Row | Value | Omitted when |
| --- | --- | --- |
| Alternate streams | `info-stream-value`: `name (size)`, the size by `format_size`. The label is on the first row only. The name goes through `display_safe` | The item has no named stream, the file system does not support them, or they cannot be read |
| (no label) | "N more", when the count is larger than the streams listed | Every stream is listed |

- The unnamed main stream (`::$DATA`) is not a named stream and is never shown. `Zone.Identifier`
  (the mark of the web) is shown like any other, and a stream of size 0 is shown too.
- At most 50 streams are listed, with "N more" for the rest. A file can carry a thousand of them,
  so a limit stays even though the pane scrolls (#3382).
- The size of a stream is not part of the size in the list (that is the main stream).
- A link shows its own streams, not those of its target. A folder can have streams too.
- Streams can be read on an SMB share. The read opens nothing for data, so a OneDrive file that
  is not downloaded is not downloaded.
- Adding a stream changes the item's modification time and reaches the folder watcher; the
  watch diff then re-reads it (§5.1). Removing one does not (§10).

## 6. Rebuilding

`show_info` compares an `InfoShown` value with the one last shown and returns without doing
anything if they are equal (test: `info_pane_skips_rebuild_when_nothing_changed`). The key is the
pane index, the view id of its active tab, the current folder URL and the shape:

- `Item`: path, size, modified time, attributes, created time and the mark generation
  (`mark_epoch`). Attributes and created time are included because changing an attribute does not
  move the modified time. The mark generation is included because whether the tag section is shown
  depends on where the one mark is (§7).
- `Multi`: the mark generation only, so moving the cursor while several items are marked neither
  scans the marked rows nor recomputes the common tags.
- `Folder`: nothing more.

The Details tab is painted off screen and copied in one step (`paint_details_at_once`), so a rebuild
never shows the pane without its rows.

After a file-watch diff, in a folder listing and in a search result listing,
`PreviewController::sync_after_watch_diff` calls `show_info`, so the size, the modified time and the
attributes follow the list without moving the cursor (#3384; tests:
`watcher_diff_rebuilds_the_details`, `search_diff_rebuilds_the_details`). It does this only on the
Details tab: the Preview tab does not load the file again after every write (test:
`watcher_diff_leaves_the_preview_tab_alone`).

When the content changes while the selection does not, the caller goes through
`PreviewController::refresh_info`, which drops `info_shown` and rebuilds if the Details tab is
showing:

| Caller | Why |
| --- | --- |
| `handle_info_metadata_ready` | Metadata arrived (§5) |
| `handle_info_links_ready` | Link information arrived or changed (§5.1) |
| `TagController::refresh_tag_views` | A tag was assigned or removed by any route; every `persist_and_refresh` ends here (test: `tag_change_refreshes_info_pane`) |
| `LayoutController::apply_theme_all` | The tag color table was rebuilt; chip colors are baked into the `InfoView` |
| `MetadataSortController::handle_scanned` | Scanned metadata made a tag rule start to match (#2578) |
| `PreviewController::reapply_locale` | Locale switch (#1667); also re-applies the tab labels |

## 7. Tag section

Below the rows, `build_info_tags` adds a "Tags" heading and one chip per tag, followed by "+". If
there is no tag, `info-tags-none` ("No tags") is drawn in the dimmed color in front of "+".

**Where it sits** (`split_details`, #3382). When the rows fit, the section starts right under the
last row. When they do not, it is pinned to the bottom edge of the pane. Its height is at most half
of the content area, or more when the rows would leave more room than that. The number of tags that
did not fit is shown at the right end of the "Tags" heading as "N more" (`info-other-names-more`;
tests: `tag_lines_stop_at_half_of_the_area`, `tags_without_a_chip_are_counted`). "+" is always
kept. When the pane is too low for a heading, one row and one chip row (about 156 px of pane height
at 96 DPI), the tag section is not shown and the rows scroll over the whole pane (test:
`a_pane_too_low_for_the_tags_shows_the_rows_only`).

**Targets** (`TagController::details_targets`). The section is omitted entirely (`tags: None`)
when the list is empty:

| Situation | Targets |
| --- | --- |
| Tags are unavailable (`tags.is_active()` is false) or the current folder is the Recycle Bin | None |
| 2 or more marks | All marked items — unless the cursor is on the advance landing row, then none (the shown row and the operated rows would differ) |
| 0 marks, cursor on an item | The cursor row |
| 1 mark on the cursor row | That row |
| 1 mark on another row | None: the pane shows the cursor row, but "+" would operate on the marked row (test: `single_mark_away_from_the_cursor_hides_the_tag_section`) |
| Cursor on `..`, or no cursor | None |
| An item whose identity key cannot be derived (`item_identity_key` is `None`: a place that cannot be remembered) | That item is left out; with no target left, no section |

Targets are built by the same `targets_from_items` / `target_for_item` as the tag menu, so the key
and scope of each item are derived the same way.

**Which tags.** With several targets, **only the tags every target has** (test:
`multi_selection_shows_common_tags_only`). Tags from rules count, using the scanned metadata of each
row. A chip gets "×" only when the tag menu would show it checked and enabled — that is, removing
the manual assignment would change what is seen. A tag that only a rule grants has no "×" (test:
`rule_only_tag_has_no_remove_button`). The meaning of these states is in [tags.md](tags.md).

**Layout** (`tag_chip_layout`). Each chip is the color dot (not drawn in high contrast or when tag
colors are off, but its space is kept), the name and, if removable, a "×" area on its right; the whole chip has a 1 px
`border` frame. Chips wrap to the next row when the width runs out. Rows that do not fit above the
bottom edge of the tag section are dropped (not drawn, not hit, not selectable). **"+" is always
kept**: if it was cut off, it is placed after the last chip that fit, dropping chips from the end of
that row until it fits, so a tag can always be added. Nothing is laid out only when the pane is too
low for the tag section (see above).

## 8. Operations

**Mouse.** The host has no `WindowState`, so a click is turned into `AppMessage::InfoPaneAction` and
posted to the top-level window:

| Click | Action | Handled by |
| --- | --- | --- |
| The other tab | `SelectTab(tab)` | `PreviewController::select_tab` |
| Chip body | `OpenTag(id)` | `TagController::open_tag`: the active pane navigates to `tag://{id}` (test: `open_tag_navigates_to_tag_query`) |
| "×" | `RemoveTag(id)` | `TagController::handle_unassign_tag`: removes the manual assignment from **all** targets; not recorded in the undo history (test: `remove_tag_unassigns_from_all_targets`) |
| "+" | `AddTag { screen_x, screen_y }` | `TagController::open_quick_popup_at`, anchored at the bottom-left of "+" |

The wheel and the scroll bar (§4) are handled inside the host and post nothing. The chips do not
move with the rows, so a click hits the same chip at any scroll position (test:
`chips_stay_under_the_pointer_at_any_scroll`).

The quick assignment popup runs a modal loop, so the handler opens it **before** it creates a
`&mut WindowState` (#1725); the other three run with the state borrowed. Clicking a chip also moves
the keyboard selection to it.

**Keyboard** (#2611). The pane is a stop in the `Tab` cycle (see
[preview_pane.md §11](preview_pane.md#11-keyboard-focus-and-mouse)). While the host has focus on the
Details tab and chips are laid out, the unmodified keys below are consumed; otherwise they are not.
Without chips, `←` / `→` step to the previous / next file only in the floating window (#1443);
in the right dock they are not consumed (#1379). In the floating window the chips take the arrows
first (test: `chips_take_the_arrows_before_the_advance`).

| Key | Message | Effect |
| --- | --- | --- |
| `←` `→` `Home` `End` | `NFPV_CHIP_STEP` | Move the selection; stops at both ends (`step_chip_focus`) |
| `Enter` | `NFPV_CHIP_ACTIVATE` | Press the selected chip (open the tag, or open the popup on "+") |
| `Delete` | `NFPV_CHIP_REMOVE` | Press "×" of the selected chip; consumed only when it has one |
| `↑` `↓` | `NFPV_INFO_SCROLL` | Scroll the rows by one line (#3382) |
| `PageUp` `PageDown` | `NFPV_INFO_SCROLL` | Scroll the rows by one page, overlapping by one line (#3382) |

The scroll keys are consumed only while the rows do not all fit; with modifiers they are not
consumed (test: `scroll_keys_are_consumed_only_while_the_rows_overflow`).

The selectable stops (`chip_stops`) are the chip bodies and "+", in layout order; "×" is not a
separate stop. The selection index survives `set_info` (after a removal the same index is the next
chip) and returns to the first chip on a tab switch (`set_tab`). The selected chip gets a 2 px frame
in the `text` color only while the host has focus, so it differs from the 1 px `border` frame by
thickness even in high contrast. Pressing by key and by mouse both end in `post_info_pane_chip`.

## 9. Theme, DPI and accessibility

- Colors and DPI come through the host's `apply_theme` / `update_dpi`, shared with the Preview tab.
  Chip colors are resolved when the `InfoView` is built (`TagState::color_for`), which is why a
  theme change calls `refresh_info` (§6).
- MSAA (#2612): the host exposes its own tree **only on the Details tab** — the two tabs, then per
  tag the chip followed by its "×" if the tag is removable, then "+" if there is a tag section, in
  declaration order. A chip that dropped out of the layout is
  `OFFSCREEN` but can still be invoked. The pane's accessible name follows the tab
  (`acc-name-info-pane` / `acc-name-preview-pane`, #2618). Details are in
  [accessibility.md](../../development/accessibility.md). The rectangles it reports come from the
  same `layout_details` result as drawing. The rows and their scroll bar are not exposed.
- The scroll bar is a standard child scroll bar, themed like the text body's
  (`apply_scroll_bar_theme`), and it follows theme and DPI changes. It is
  shown only on the Details tab, while the rows do not fit (test: `the_preview_tab_has_no_info_scroll_bar`).

## 10. Limitations

- A pane too low for the heading, one row and one chip row shows no tag section, and chips that do
  not fit in the section are not shown (§7). Such a tag is still reached from "+" or from the
  right-click menu's [Tags] item; the "N more" counts them.
- Metadata is read only for a single local or SMB file (§5); a multiple selection shows no
  metadata and no common values other than the count, total size and tags.
- A name added or removed in **another folder** shows up only on re-listing this one or moving the
  cursor away and back; metadata is still not re-read then (§5.1).
- A program that opens the file for writing while its metadata is being read waits until the read
  ends (tens of milliseconds for a local JPEG); it does not fail. Since a write makes the pane read
  the file again, a program that writes over and over can meet this.
- If a program keeps the file open after its last write, the metadata rows can stay out of date, or
  missing if they were never read, until the next change in the folder, `F5`, or moving the cursor
  away and back (§5).
- A stream **removed** by another program changes neither the modification time nor anything the
  folder watcher reports, so its row stays until the folder is listed again (`F5`) or the cursor
  moves away and back. A stream added does reach the watcher.
- A long stream name can push its size out of the row: the end of the row is shortened with an
  ellipsis (§4), which hides the size first.
- Named streams on FAT32 and exFAT have not been checked on a real volume.
- The values are those the list holds; a change on disk shows up when the listing is refreshed
  (file watching, `F5`), not by polling.
- Tags are not shown in the Recycle Bin or for `..` / the current folder.

## 11. Tests

| Area | Where |
| --- | --- |
| Open / close rule, no preview job on Details, target shapes, rows, identity, advance landing, search base | `presentation/windows/window_state/preview_controller.rs` tests (`side_pane_command_table`, `details_tab_does_not_submit_preview_job`, `info_view_shapes_follow_the_target`, `info_rows_omit_missing_created`, `info_rows_skip_missing_fields`, `info_pane_skips_rebuild_when_nothing_changed`, `details_tab_follows_advance_landing`, `search_result_details_show_the_base_not_the_search_url`) |
| Metadata submission and staleness | `preview_controller.rs` (`details_tab_submits_info_metadata_for_local_file`, `same_item_does_not_resubmit_info_metadata`, `stale_info_metadata_is_discarded`, `leaving_details_cancels_info_metadata`), `application/job_manager_test/metadata_scan_tests.rs` (`info_metadata_job_notifies_with_generation`, `info_metadata_completion_route_is_dedicated`, `a_cancelled_info_metadata_job_notifies_nothing`), `file_operation_controller/dedicated_panic.rs` (`panic_releases_info_metadata`) |
| Link rows and staleness | `preview_controller.rs` (`link_rows_follow_the_kind_and_state`, `hard_link_rows_list_the_names_and_the_rest`, `stream_rows_show_the_name_and_the_size`, `files_and_folders_submit_info_links_but_virtual_paths_do_not`, `stale_info_links_are_discarded`, `leaving_details_cancels_info_links`, `relisting_rereads_links_and_keeps_the_shown_rows`, `relisting_does_not_stack_reads`), `application/job_manager_test/metadata_scan_tests.rs` (`info_links_job_reports_the_target_before_checking_it`, `info_links_job_without_a_target_notifies_once`, `a_cancelled_info_links_job_notifies_nothing`), `file_operation_controller/dedicated_panic.rs` (`panic_releases_info_links`), `infrastructure/link_info.rs` tests |
| The same item changed on disk (#3384) | `dir_watcher_controller.rs` (`watcher_diff_rebuilds_the_details`, `search_diff_rebuilds_the_details`, `watcher_diff_leaves_the_preview_tab_alone`), `preview_controller.rs` (`a_changed_file_keeps_its_rows_until_they_are_read_again`, `another_file_drops_the_rows`, `repeated_writes_do_not_stack_metadata_reads`, `a_file_in_use_keeps_the_metadata_and_is_read_again`, `a_change_during_a_read_that_finds_the_file_in_use_is_not_lost`, `closing_the_pane_during_a_reread_does_not_keep_the_old_metadata`), `infrastructure/item_metadata.rs` (`a_file_open_for_writing_is_reported_as_in_use`) |
| Tag targets and actions | `preview_controller.rs` (`multi_selection_shows_common_tags_only`, `rule_only_tag_has_no_remove_button`, `tag_change_refreshes_info_pane`, `tag_change_still_refreshes_info_pane`, `remove_tag_unassigns_from_all_targets`, `advance_landing_does_not_show_or_touch_the_marks_tags`, `single_mark_away_from_the_cursor_hides_the_tag_section`, `open_tag_navigates_to_tag_query`) |
| Tab band and chip layout, hit testing, key stops, focus frame | `preview_host/info_view.rs` tests |
| Scrolling and the split (#3382) | `preview_host/info_view.rs` (`rows_that_fit_keep_the_old_layout`, `overflowing_rows_keep_the_tags_at_the_bottom`, `tag_lines_stop_at_half_of_the_area`, `a_pane_too_low_for_the_tags_shows_the_rows_only`, `chips_stay_under_the_pointer_at_any_scroll`, `tags_without_a_chip_are_counted`, `the_scroll_survives_a_reread_and_resets_on_another_item`, `the_preview_tab_has_no_info_scroll_bar`), `preview_controller.rs` (`the_details_target_ignores_what_changes_on_a_reread`, `the_details_scroll_survives_a_listing_in_parts`), `preview_host.rs` (`the_details_wheel_follows_the_setting`) |
| Chip keys | `presentation/keyboard/handlers/preview.rs` (`scroll_keys_are_consumed_only_while_the_rows_overflow`, `chip_keys_are_consumed_only_while_chips_are_shown`, `delete_removes_only_a_removable_chip`, `shift_chords_are_not_taken_by_the_chips`, `chips_take_the_arrows_before_the_advance`) |
| MSAA | `preview_host/accessible.rs` |
