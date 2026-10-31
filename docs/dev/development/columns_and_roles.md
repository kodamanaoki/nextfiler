# Columns and Roles System — Extension Guide (#887)

The foundation for making the **columns**, **display roles** and **row drawing attributes** (colors and overlays) of the item list (`ItemListView`)
data-driven extension points rather than a fixed schema. Additions such as adding one kind of column, coloring by extension, or
overlaying a status badge are completed with "one line in the registry" or "plugging in one decorator".

Downstream features this targets: tags (#641 / #1317), per-extension coloring (#865), status overlays (#479),
folder comparison marks (#861), visible columns (#836), the cloud sync "Status" column (#1105),
the `Zone.Identifier` "Zone" column (#1373), and metadata columns (#1385).

## Overview

```text
Application (the view-independent data layer)
  ItemRoles (struct)               src/application/item_model.rs
    └── The full set of display roles of one item (mainly: name/size/kind/modification time/location text, icon,
        text_color, overlays. Also created_text / tags_text / modified_color / created_color /
        dimmed / level / expandable and others. The definition of `ItemRoles` is authoritative for the full list).
        It holds **only values that can be derived synchronously from FileItem**.
  RowOverlay / OverlayKind / OverlayCorner
    └── A pure drawing descriptor of a badge overlaid on a row (independent of Win32).
  RowDecorator (trait)             src/application/item_model.rs
    └── decorate(&FileItem, &mut ItemRoles). An extension point that resolves color and overlays afterwards.
  FileItemModel                    src/application/item_model.rs
    └── Plugs in decorators with set_decorators(Vec<Arc<dyn RowDecorator>>) (multiple allowed, in the order passed).
        After data() assembles the base roles, it passes them through decorate in order.
  roles_updater                    src/application/roles_updater.rs
    └── RoleKind / RoleValue / RoleResolver and the visible-range-based submission management.
        Values that need per-item I/O (icons #898, thumbnails #534,
        cloud sync state #1105) are resolved asynchronously through here.
  icon_tuning                      src/application/icon_tuning.rs
    └── The decision of whether to fetch an icon from the real object or settle with a simple (attribute-based) one (#1374).
        Fetching is only through the single system_icon::resolve_icon, and
        get_file_icon, which passes a real path to the shell, cannot be called from outside the module (bypassing the decision is stopped by visibility).
  overlay_provider                 src/application/overlay_provider.rs
    └── OverlayProvider / OverlaySession / OverlayProviderRegistry (* the provider of status badges).
        Collects state per directory (#479). Execution is on a background thread.

Presentation (pixel geometry and Win32 drawing)
  columns (module)                 src/presentation/itemviews/columns.rs
    └── ColumnId / ColumnDef / the BUILTIN_COLUMNS registry (* add a column with one line here).
  ColumnSpec                       src/presentation/itemviews/layouter.rs
    └── One column definition for geometry (column: ColumnId + width + right alignment).
  ViewState's resolved side tables  src/presentation/itemviews/item_list_view.rs
    └── icon_overrides: HashMap<stable ID, IconRef>            (icons)
        cell_overrides: HashMap<(stable ID, ColumnId), String> (asynchronously resolved cell text)
        Both are cleared by set_model, and invalidated for the relevant items by diff application (apply_diff).
  renderer                         src/presentation/itemviews/item_list_view/renderer.rs
    └── draw_rows / draw_grid_cell respect text_color, and draw_overlays draws the badges.
        Cell text is chosen by effective_cell_text() by column kind (synchronous values from ItemRoles,
        asynchronous values from cell_overrides). It is the pair of the icon's effective_icon().
```

## Column registry (the extension axis for column kinds)

Columns are defined in the static table [`BUILTIN_COLUMNS`] of `columns::ColumnDef`. Each column holds the following in one record:

| Field | Meaning |
| --- | --- |
| `id: ColumnId` | A stable ID. Wraps a `&'static str`. Doubles as the config persistence string and the column-width map key. |
| `label_key` | The i18n message ID. It is a dynamic key, so it is resolved with `tr()` rather than `fl!`. |
| `default_width` | The default width (96dpi logical px). DPI scaling is up to the caller. |
| `right_aligned` | Right-align the text (the Size column, etc.). |
| `sort_role` | The role for click sorting. Columns that cannot be sorted (the four columns Status, Zone, Tags and Location) are `None`. |
| `value: fn(&ItemRoles) -> &str` | Looks up that column's cell text from the row data. It is not used for a column whose `resolved_role` is `Some`, so make it `\|_\| ""`. |
| `toggleable` | Whether it is a basic column that can be toggled in the header menu (#836). The Location column is an automatic axis, so `false`. |
| `default_visible` | Whether to show it from the start in a folder with no saved settings (#1105). Even if `toggleable` is true, if this is false it does not appear until the user adds it from the menu. |
| `resolved_role: Option<RoleKind>` | Whether it is a column whose value is filled by asynchronous role resolution (#1105). `None` is a conventional column whose `value` supplies synchronously. `Some(kind)` is looked up from the view-side `cell_overrides`. |
| `hide_priority: Option<u8>` | The order in which to hide when the pane's width is insufficient (#1422). **The smaller the value, the earlier it is hidden.** `None` is a column that is not hidden (the Name column only). Do not duplicate values across columns (`every_hideable_column_has_a_priority_except_name` fails on omissions and duplicates). |

`ColumnId` is a `&'static str` wrapper, so it satisfies `Copy`/`Hash`/`Eq` and can be used as is as a `HashMap` key and
config string (`as_str()`). The old `Column` enum has been abolished. For the identity, label, value supply,
sorting and width of a column, **this registry is the single source of truth for all of them**, and there are no scattered `match`es.

### Toggleability and default display are separate axes (#1105)

`toggleable` and `default_visible` are separated so that a column can be
"lined up in the menu but not shown by default" (the "Status" column opens the shell's property store for every item, so it is OFF by default).
The reference functions are also split into two:

- `columns::toggleable_columns()` — the set that lines up in the header's column selection menu
- `columns::default_columns()` — the visible set when there are no saved settings

**Note that the two branches of `normalize_visible_columns` (`item_list_view.rs`) have different source sets to scan**:
`None` (unset) returns the default set, and `Some(set)` narrows with **the whole set of toggleable columns** as the source.
If the latter were the default set, a column that is hidden by default would never appear even if the user chose it.

### Steps to add one kind of column (when the value can be looked up synchronously)

1. Add one `ColumnDef` line to [`BUILTIN_COLUMNS`] in `columns.rs` (the order is the canonical order of toggleable columns).
   Add a public constant too if needed (`pub const FOO: ColumnId = ColumnId("foo");`). For `hide_priority`, choose
   a value that does not overlap the existing columns, and also update [the priority table of the list view specification](../specs/ui/listview.md#automatic-hiding-of-columns-1422) (#1422).
2. If the value referenced by the `value` closure is not in `ItemRoles`, add one field to `ItemRoles` and fill it in
   `file_item_roles` (`item_model.rs`). **For a value that cannot be obtained by enumeration (= outside the FS),
   use the asynchronous resolution route in the next section instead of this procedure.** See also "Policy for extending FileItem metadata" below.
3. i18n: add the message for `label_key` to `assets/i18n/{en,ja}/nextfiler.ftl`.
4. To make it toggleable, add a menu ID (`menu.rs`), one arm of `columns::toggle_command_id`, and
   a command branch (`command_handler/view.rs`; `dispatch_commands!` requires a literal id). The header menu itself is assembled by walking `toggleable_columns()` (#1317),
   so there is no need to line it up by hand.
5. If it comes with a new `SortRole`, also add `as_config_str` / `from_config_str`, `SortKey` (the
   precomputed values for comparison), `group_key_of` / `group_label` in `grouping.rs`, and `compare_items` of
   `tree_item_model`. **`SortRole` is an enum without a `_ =>`, so omissions in these `match`es
   show up as compile errors.** Only the part of putting a role on the grouping popup (#2570) cannot be guarded by a
   `match`, and it is covered by `every_sort_role_has_a_group_menu_command` in `command_registry` and
   `every_sort_role_has_an_entry_in_the_group_popup` in `group_menu` (the exhaustive `match`
   `group_command_for` inside the test gives a compile error on omissions).
   The commands chosen as primary and secondary keys (`sort-by-*` #1480 / `sort-then-by-*` #1462) are the same:
   `sort_role_radios_match_the_exhaustive_mapping` and `every_sort_role_has_a_then_by_command`
   cover them (the exhaustive `match`es `sort_command_for` / `then_command_for` inside the test give a compile
   error on omissions). Listing in the sort popup (`LAYOUT` / `THEN_LAYOUT` in `sort_menu.rs`) is added by hand.

The renderer, layouter, config persistence and sort indicator need **no change** (they follow automatically via the registry).

**Real example (the #1500 "Created" column)**: the column appears with one registry line + one arm of `toggle_command_id` + a menu ID +
a command branch + one i18n key. What took effort was not the column side but **supplying the value**:
we added `created` to `FileItem` (approach A in the next section), and made only FSes that can produce the value call `with_created()`.

### Steps to add a column whose value is resolved asynchronously (#1105)

A value that needs I/O per item (shell API, network, etc.) cannot be put in `ItemRoles`.
`ItemRoles` is reassembled from `FileItem` by `data()` at every draw, so I/O cannot be inserted there, and
the assembled result is not retained either. In this case put it on **the same route as icon resolution**:

1. One `ColumnDef` line in `columns.rs` (`resolved_role: Some(RoleKind::Xxx)` / `value: |_| ""`).
   Decide whether to show it by default with `default_visible` (the default policy is OFF for a column involving I/O).
2. Add `RoleKind::Xxx` (and add it to `ALL_ROLE_KINDS` too) and `RoleValue::Xxx` to `roles_updater.rs`.
   Forgetting to add to `ALL_ROLE_KINDS` becomes a bug in the form of stale keys remaining on diff deletion.
3. Put the `RoleResolver` implementation in infrastructure, register it in `WindowServices`, and add it to the branch of
   `RoleResolvers::for_kind` in `roles_controller.rs`.
4. **Submission gate**: if you write `resolved_role: Some(kind)` on the column side, the gate is
   derived automatically from the visible columns' `resolved_role` by `roles_controller::column_roles_wanted`,
   and placed with `roles_updater::set_column_roles` (#1373). **No addition to the following places is needed** — the gate is
   a generic set, `ViewState.column_roles: Vec<RoleKind>`, and `active_kinds()` returns `Icon` always +
   (if the thumbnail gate is ON) `Thumbnail` + each element of `column_roles`. However, the **caller side** of
   `column_roles_wanted` (the route that reads the visible columns and calls `set_column_roles`) itself
   does not change even if role kinds increase. There are five routes that follow: navigation completion
   (`seed_roles_updater_for_pane`) / **the first batch of streaming enumeration** (`handle_list_dir_partial`)
   / column toggle (`toggle_column`) / display mode switch (`toggle_content_view_mode`) / application of the display ladder
   (`set_display_ladder`). **If you forget the first batch, the old folder's gate remains until enumeration completes**
   (I/O keeps running though there is no column / the cells stay empty though there is a column).
5. In `RolesController::handle_role_resolved`, call `lv.apply_resolved_cell_text(index, COLUMN, text)`.
   The key is the **stable ID** (not the display index; so that it lands on the correct row even if rows move due to sorting or diffs).
   An empty string means "no value" = no entry is created, and the cell is empty.
6. i18n (the column label + the value labels). The value labels are also dynamic key resolution, so an omission of the ftl definition
   passes the build. Add a test that directly looks at the key being in the ftl body.

The second example is the Zone column (#1373; `RoleKind::ZoneId`, `infrastructure::zone_identifier::ZoneIdResolver`).
It was the first asynchronously resolved column added after step 4 of this section was made a generic gate (the same Issue), and as step 4 above says,
**there was zero change to the places that follow the gate** — merely writing `ColumnDef.resolved_role: Some(RoleKind::ZoneId)`
made the five call sides (`seed_roles_updater_for_pane` / the streaming first batch /
`toggle_column` / `toggle_content_view_mode` / `set_display_ladder`) follow without modification.

The third example is the metadata columns (#1385; `RoleKind::Metadata`, `infrastructure::item_metadata::MetadataResolver`).
It is the first example in which **six columns share one role kind**, and to keep the cost of opening the property store (which depends on the number of times it is opened rather than the number of values)
to once per item, `roles_controller::apply_metadata_cells` distributes the `ItemMetadata` read in one resolution to
the cells of all six columns. Multiple columns request the same kind, so
`column_roles_wanted` removes duplicates (otherwise the same kind would line up as many times as there are visible columns).
It is also the first asynchronously resolved column that can be sorted, and the second example of "Distribute display and sorting to separate containers" in the next section.

The renderer is a generic implementation that `effective_cell_text()` dispatches, so it needs **no change**.
Invalidation (clearing at `set_model`, discarding the relevant items at diff application) also works commonly on the `cell_overrides` side.

### Rules for dispatching (#1105 / #39)

The priority order of `effective_cell_text()` is as follows, and **if `cell_overrides` has a value it wins in any column**.

1. There is an entry for `(stable ID, column)` in `cell_overrides` → that value
2. There is none, and the column's `resolved_role` is `Some` → an empty cell (nothing shown before resolution; a provisional string could be read as "not synced")
3. There is none, and the column's `resolved_role` is `None` → look it up synchronously from `ItemRoles`

The reason `cell_overrides` is not made dedicated to the "Status" column is that there are columns for which **a value that can be derived synchronously from row data is to be overwritten later**
(#39). Folder size calculation replaces the ` <dir>` of the Size column with the computed value. If row data
kept priority, the `size_text` of a folder row is always ` <dir>`, so there would be nowhere to put the calculation result. An overwrite is placed only when
written intentionally, and disappears at re-enumeration and diff application, so it never remains in disagreement with the row data.

### Distribute display and sorting to separate containers (#1426)

**Sorting does not look at `cell_overrides`.** What the side table holds is a formatted string (`"12,345"`), which is
not a value usable for comparison. To deliver the calculation result to sorting, the same single walk distributes it also to **the other container**
— the model side's comparison key `SortKey.measured_size` (the value `SortRole::Size` looks at in place of `FileItem::size`)
(`ItemListView::apply_measured_sizes`). With only one of them, a string cannot be sorted, and with only the number
the folder row's ` <dir>` remains.

The reason it is put on the comparison key (not made a side table) is that what background sorting (#540 route B) carries out as a `SortSnapshot` is
the `keys`. If it were put in a separate table, only the worker would return the order from before the calculation. There are two manners for the putting side:

- **The model itself does the sorting** (`FileItemModel::set_measured_sizes`). If it rewrites only the keys and leaves
  re-sorting to the caller, then on a route that forgets it the invariant that "`order` is sorted by the current role" silently breaks, and the binary search of the next
  watch diff to arrive inserts at a wrong position. The return value is **not the fact of having sorted but the difference of the result**
  (comparison with the old `order`) — returning true when nothing moved would make the view proceed to cleanup (including canceling inline rename).
- **Advance the tab's `sort_generation` at every reflection.** A background sort in flight sorts with the keys from before the calculation, and
  if left as is, the completion notification would be regarded as a generation match and an `order` that does not reflect the calculation would be laid over it (handled the same as the natural-sort switch).

Invalidation is aligned on both. `cell_overrides` is discarded at diff application, and the comparison key drops by rebuilding the `SortKey`
(`update_item` / `rename_item` rebuild with `SortKey::from_item`, which is always `None` there), so
the state "the column is empty but only the order claims the old total" never arises.

**The second example is the metadata columns (#1385).** The difference is how values are gathered: folder size measures only the targets the user pressed,
whereas metadata **reads all unscanned files when a metadata role enters the sort specification**
(resolution of only the visible range leaves rows off screen without values, so they cannot be ordered). The comparison key `SortKey.metadata`
distinguishes "not scanned" from "scanned and no value" (`MetadataKey`), and rebuilding on a diff returns it to not scanned. The scan result is distributed from the same single result with
`set_item_metadata` to the comparison key and `apply_metadata_cells` to the cell display.
The entry points, cancellation and the rule of placing items with no value at the end are in the [list view specification](../specs/ui/listview.md#sorting-the-metadata-columns-1385) (#1385).

## Row drawing attributes (the extension axis for colors and overlays)

In addition to the display text and icon, `ItemRoles` has the following drawing attributes:

- `text_color: Option<u32>` — an override of the row text color (the raw `COLORREF` value in `0x00BB_GGRR`). `None` is the
  default palette. The renderers of both List/Grid respect it.
- `modified_color: Option<u32>` — an override of the text color of **the Modified column only** (#1416). `None` is the same default color as
  other columns. It is not used in grid view, which has no columns. The reason it is a separate field from `text_color` is that the
  elapsed-time coloring **appears at the same time in the same row** as per-extension coloring and the warning for disguised names (if they shared one `text_color`,
  one of them would silently disappear). Which column uses which role is decided in one place by `renderer::cell_text_color`.
- `created_color: Option<u32>` — an override of the text color of **the Created column only** (#1438). The band color table is
  shared with `modified_color`, but the fields are separate. It is normal for the Modified and Created bands to differ in the same row, and
  if they shared one field, whichever was put in later would erase the earlier. They can also be switched separately in the settings.
- `overlays: Vec<RowOverlay>` — a list of badges overlaid on a corner of the icon frame. The default is empty.

> **`ItemRoles::name` is the real name, not "a string for display"** (#1987). This value doubles as the
> original of inline rename (`state.inline.original`), the matching target of the instant filter (`MarkPatternSpec::matches`) and
> the material for drag-and-drop decisions. If you want to process it for display reasons — the visualization of bidirectional control characters is
> exactly that — **do it right before drawing, not in a decorator** (`item_list_view::display_name`). If it were lifted
> into here, the moment you confirm a name opened with F2 as it is, the file would get a different name, and the filter would match against a spelling that is not on screen. The gate is
> `roles_keep_the_real_name_even_when_it_carries_bidi_controls` in `item_model.rs`.

By default (no decoration) it **exactly matches** the current drawing (no regression). Decoration is resolved afterwards by a `RowDecorator`:

```rust
pub trait RowDecorator: Send + Sync {
    fn decorate(&self, item: &FileItem, roles: &mut ItemRoles);
}
```

When plugged in with `FileItemModel::set_decorators(vec![Arc::new(MyDecorator)])`, each `ItemRoles` that `data()` returns passes through each decorator's `decorate`
**in the order passed**, after the base roles are assembled. A decorator's implementation may be placed in the
presentation layer and reference theme colors (the trait is in application, and the implementation may be in any layer).

> **Multiple decorators can be plugged in** (widened from `Option<Arc<_>>` to `Vec<Arc<_>>` in #865). Currently four are mounted:
> per-extension coloring and elapsed-time coloring (`FileColorDecorator` of #865 / #1416), the dimmed display of cut items (`CutDecorator` of #872),
> file tags (`TagDecorator` of #1317), and status overlays (`OverlayDecorator` of #479).
> What bundles them is `RowDecorators` in `directory_listing_controller.rs`, and **when adding a decorator, fixing only there**
> reaches all the calls of `build_list_model`.
>
> `decorate` is a synchronous call, so anything that needs I/O to obtain its value cannot be resolved here.
> Put a column's cell value on the asynchronous resolution route (`roles_updater`), and a status badge on the next section's
> `OverlayProvider`, and let `decorate` **only look up an already assembled table**.
>
> **For decorations that fight over the same field, resolve them inside a single decorator without splitting the decorator.** The
> warning color for disguised file names (#1372) and attribute-based coloring (#1438) overwrite the same `text_color` as per-extension coloring,
> so inside `FileColorDecorator` a priority (warning > attribute > extension) is set. If split out into a separate decorator,
> the invariant "the warning comes later" would be buried in the order of `RowDecorators::into_vec`, and the moment you reordered, the
> warning would silently disappear.
> Conversely, decorations whose touched fields do not overlap (only `overlays`, only `dimmed`) may be split.
> The elapsed-time coloring (#1416 / #1438) is in the same `FileColorDecorator`, but since it touches
> `modified_color` / `created_color`, it has **no relationship of priority** with the extension color, warning color and attribute color (the columns they ride on are different, and both appear in the same row).
> "Being in the same decorator" and "having a priority" are different things.
>
> **If you increase the axes that fight over the same column, the usable hues run out first** (#1438). On the Name column there are already
> seven hues riding: 6 extension groups + the warning, and the gaps that can be kept 40° (`MIN_WARNING_HUE_DISTANCE`) away from every existing color
> are **measured to be only one left**. A design that assigns a hue to each attribute gets stuck here, so
> the attribute rules are made an ordered table and **the color goes in a single slot** (the two default rules are the same color; a user who wants them separated writes a color per rule).
> When adding a new color axis to the Name column, first measure the hue gaps.

### To implement downstream features on this foundation

- **Per-extension coloring (#865)**: just implement one `RowDecorator` that looks at `item.path.extension()` in `decorate` and
  sets `roles.text_color`, and plug it in when building the model.
- **Elapsed-time coloring (#1416 / #1438)**: inside the same decorator, decide the band from `item.last_modified` /
  `item.created` and set `roles.modified_color` / `roles.created_color`.
  **Do not fold "now" into the table** — the color table is rebuilt only on theme reapplication,
  so holding the time in it would freeze in a window left open. The decision is made from the current time inside `decorate`, and when disabled
  it does not even call `SystemTime::now()` (`decorate` runs per visible row and per repaint). The two columns share the color table but **have separate gates**
  (each can be enabled on its own), so the color table is built only once by `FileColorTable::build` — rebuilding per column
  would emit the warning log for a broken override twice.
- **Attribute-based coloring (#1438)**: inside the same decorator, match `item.attributes` (Win32
  `FILE_ATTRIBUTE_*`) against an ordered rule table, and put the color of the first rule that hits into
  `roles.text_color`. The rules are an ordered table so that, when the expression evaluation foundation of #1474 comes in,
  it can be extended just by replacing `attr = "readonly"` with `when = "<expression>"`.
  **Write it in a form that does not hit `attributes == 0`** — an FS with no attributes (clouds, archives, SFTP / FTP)
  puts 0, so unless you decide by the result of `&` being non-zero, the whole list gets colored.
  **A bit being set does not always mean what the word says.** `FILE_ATTRIBUTE_READONLY` on a folder is
  the mark of "has custom display (`desktop.ini`)", and by measurement it is set on 13 of the 62 folders directly under the user profile (Desktop / Documents / Downloads and others).
  When adding a feature that uses an attribute as material, **first measure whether that attribute means the same on a directory** (the same kind of mix-up as #1571 / #1564).
- **Status overlays (#479) / folder comparison marks (#861)**: in `decorate`, push
  `RowOverlay { kind: OverlayKind::Dot { color }, corner, label_key }` onto `roles.overlays`. The renderer draws it at the corner of the icon frame in both
  List/Grid. When a new appearance is needed, add a variant to `OverlayKind` and
  add one arm to the `match` of `draw_overlays`. **Do not omit `label_key`** — conveying meaning by color alone
  leaves no cue for users who have difficulty distinguishing colors (the info chip #896 reads it).
  The side that gathers the values themselves is the next section.

  **For a badge that cannot have a `label_key`, leave the text through another entry point** (#1317). A tag's name is given by the user,
  so it cannot be expressed by a static message ID, and `label_key` is `None`. Instead `tags_text` is
  filled and the info chip emits one line from it. The rule of not ending with color alone is the same, and only how it is satisfied differs.

  **When multiple badges come to the same corner, the renderer overlaps them, shifting each slightly** (#1317; the same look as Finder's
  list view). However, it draws only as many as fit in the icon frame — the frame in details view is only
  16 logical px, and lining them up sideways would spill into the neighboring area. The responsibility to convey the whole lies with the column and the chip.
  Providers must not collide at a corner (Git state is lower right, tags are upper right).
- **Cloud sync state (#1105) was implemented not here but as a column.** By the measurement of #898 it is settled that Windows 11's
  OneDrive sync state is **not provided as a shell icon overlay**
  (the overlay handler's `IsMemberOf` returns S_OK, but `SHGetFileInfoW` / `IShellIconOverlay` both
  give overlay 0). Explorer itself draws it in the "Status" column. The overlay foundation of #479 is for badges
  such as VCS state for which **the app holds the value**, and shell-derived sync state does not go there.

## Providers of item state overlays (#479)

An extension point that gathers **state for one directory that cannot be obtained by FS enumeration**, such as the VCS working tree state or file locks.
It corresponds to Dolphin's `KVersionControlPlugin`.

```rust
pub trait OverlayProvider: Send + Sync {
    fn id(&self) -> &'static str;
    fn corner(&self) -> OverlayCorner;              // The default is lower right
    fn begin(&self, dir: &VirtualPath) -> Result<Option<Box<dyn OverlaySession>>, AppError>;
}
pub trait OverlaySession {
    fn state(&self, item: &FileItem) -> Option<OverlayState>;
}
```

The correspondence with Dolphin's three-method contract is `beginRetrieval`→`begin` / `itemVersion`→`OverlaySession::state`
/ `endRetrieval`→the `Drop` of `OverlaySession`. The reason the third is mapped to the type's lifetime is that a form that rewrites internal state in
`begin` while staying `&self` would need interior mutability and break when one provider is used for multiple directories
at the same time. Splitting out a session type guarantees by type that "only what begin returned can answer state", and
forgetting to call cleanup cannot happen.

### The route of execution and reflection

```text
Completion of navigation/re-enumeration (apply_items_to_pane)
  → OverlayController::refresh_for_pane      … holds back an in-progress same folder
  → On a background thread OverlayProviderRegistry::scan(dir, items)
       each provider: begin(dir) → state() for each item → Drop (= endRetrieval)
  → AppMessage::OverlayStatesScanned
  → OverlayController::handle_scanned         … discards the results of a folder that is not being displayed
  → OverlayBadgeState (directory → result)
  → OverlayDecorator fills ItemRoles.overlays → the renderer draws it at the corner
```

### Steps to add one provider

1. Put the `OverlayProvider` implementation in `src/infrastructure/overlay/` (it touches the OS, external commands and
   the network, hence infrastructure). For a directory that is out of scope, return `Ok(None)` —
   **do not make it an `Err`**. A warning log would come out every time a non-target folder is opened, and real failures would be buried.
2. Register it in `build_overlay_providers()` in `initialization.rs`. **The registration order is the priority order**, and
   a second one requesting the same corner is ignored. Choose a corner different from the existing ones.
3. If a state with a new meaning is needed, add a variant of `OverlayState` to `domain/overlay_state.rs`,
   one line to `label_key`, one line to `DEFAULT_COLORS` in `overlay_badges.rs` (light/dark), and
   one message to both en/ja of the i18n catalog. **Do not place a variant that has no producer**
   (the display entry point cannot be verified).

### Decisions

- **Do not call from the UI thread.** `begin` may launch external processes and do network I/O
  (the same reason as #1198, where a single `Path::exists()` blocked SMB for 47 seconds).
- **Once per directory.** Per-item I/O is forbidden. `state` only looks up the table `begin` assembled.
- **The scan is not interrupted.** The heavy part is confined to one call of `begin`, and since that is inside an external process
  it cannot be interrupted anyway. Results that return after navigating away are discarded by the receiving side.
- **Do not start a second scan for the same folder, but remember the request.** If the same folder is re-enumerated during a scan
  (F5, and the completion of a file operation re-enumerates all panes), the finished result is a state from before the re-enumeration, so
  **do not take it in but gather again**. If it were discarded without remembering, the finished side would see only that "this folder is still being displayed",
  and a stale badge would remain until the next update (e.g. a newly created file would not get the untracked
  badge). The same form as `pending` of the Home load (#681).
- **The unit of submission is the folder, not the pane.** Results are keyed by `dir_key` and independent of the pane, so
  however many panes display the same folder, the submission is one. In exchange, **the target items are merged across all panes
  displaying that folder** — looking at only one pane's list would, when only another pane was re-enumerated and has a new item
  (right after F5 on only one side, etc.), leave that item out of the scan target, and the badge would fail to appear only in that pane's row. The failure of the side that does not fold is symmetric too:
  a round trip in which a second submission sets `pending` every time, discards the result and reruns would never end.
- The place to put results is **two levels per directory** (`dir → path → badge`). With a single-level flat path table,
  the results of old folders would remain as you move among tabs and it would grow without bound.
- It has a **separate display entry point** from the shell-derived icon overlay (#898). That one is composited onto the base icon as `IconRef.overlay`, and this one is
  a corner badge. They do not collide even if both appear.

## Policy for extending FileItem metadata (design decision)

`FileItem` (`src/domain/file_system.rs`) has the fixed fields name / path / file_type / size / last_modified /
created / attributes / reparse_tag / relative_dir / subkind. We compare two approaches for where to put additional metadata.

### Approach A: add fields to `FileItem`

- Pros: simple access. FS enumeration can fill the values directly.
- Cons: it spreads to all FS implementations and all `FileItem` construction points. For data that cannot be obtained by enumeration (= outside the FS),
  it only gives them empty values, and `FileItem` bloats.

### Approach B: a side table (a separate map keyed by stable ID)

- Holds a `HashMap` of stable ID (the source index of `FileItemModel`, or a stable key such as the path) → metadata
  outside the model, and a `RowDecorator` references it to decorate `ItemRoles`.
- Pros: does not touch `FileItem` or any FS implementation. Items whose data source is outside the FS (the tag DB, comparison results, state watching)
  can be loaded loosely coupled. The stable ID mechanism of diff updates (#548) can be reused as is.
- Cons: one more level of lookup.

### Decision

- **Attributes naturally obtained by enumeration** (size, modification time, creation time #1500, attribute bits, etc.) use approach A
  (`FileItem` fields). **The spread to construction points can be avoided by keeping the signature of `FileItem::new` as it is and using
  add-on builders (`with_created()` / `with_relative_dir()`) that only FSes that can supply the value call**
  — `FileItem::new` is called from a very large number of places (the count changes, so recount with `grep`),
  and most of them are FSes, synthetic items and test helpers that do not have that attribute; adding it as an argument would mean writing `None` at
  every one of them. **Not calling = the default value** is correct.
  That some FSes remain that cannot supply it is not a drawback of approach A but a premise, and the column shows as `----`.
  **The same holds for values that are not shown in a column** — Box's bookmark (`FileItem::subkind` / #1873) has no column and
  is read in only one place, the URL composition of path copy, but its origin is the enumeration response, so it rides on approach A.
  The measurement at the time: struct literals `FileItem { .. }` numbered **4 places** in total (`to_file_item` of Box / Google Drive / Dropbox
  and the body of `FileItem::new`), and all the rest went through `FileItem::new` (the count changes,
  so recount with `grep`).
  The estimate that "it spreads to all construction points" does not hold if you assume add-on builders.
  **Widening an existing field later is the same form** — the location (`relative_dir` / #1303) was a list of names for the
  "Location" column, but for flat-id clouds the material for restoring ancestors was insufficient, so it came to also carry the canonical location of the location folder
  (#1947). Only the producers that can build the value are touched, and producers that cannot stay `None` — **that some FSes remain that cannot supply it is a premise**, the same judgment as above.
- **Attributes whose data source is outside the FS** (tags #641, folder comparison results #861, status overlays #479,
  cloud sync state #1105) **default to approach B (side table)**. They can be loaded without polluting `FileItem` and
  without touching any FS implementation.

**Where to put the side table of approach B comes in two kinds depending on what the value affects** (settled in #1105):

| What it affects | Where it is placed | Reflection route |
| --- | --- | --- |
| Row color / overlays | An optional map held by the decorator | `RowDecorator::decorate` decorates `ItemRoles` |
| **A column's cell value** | The view-side `ViewState.cell_overrides` (stable ID × column) | `apply_resolved_cell_text` → the renderer looks it up directly |

The reason `RowDecorator` is not used for cell values is that `decorate` is a synchronous call and cannot resolve there a value that involves I/O
(this reason does not change even after multiple decorators became pluggable with #865). The acquisition of the value
itself is put on the asynchronous resolution of `roles_updater`, and only the result is stored in the view-side side table
(the previous section, "Steps to add a column whose value is resolved asynchronously").

The same goes for the row color / overlay side: **acquisition is outside the decorator**. Per item, put it on `roles_updater`; per directory, on
`OverlayProvider` (#479), and let the decorator only look up the assembled table.

Tags (#641 / #1317) are **already implemented according to this policy**. The tag store (canonical URL → set of tags) is held in memory by
`TagManager` (application), and `TagDecorator`
(`src/presentation/itemviews/tag_badges.rs`) fills both `roles.overlays` and `roles.tags_text`. The values can be looked up synchronously from memory,
so it does not go through the asynchronous resolution route (`roles_updater`).

**The key point is that the same decorator fills the badge and the column from the same table**, so the mismatch
"the badge appears but the column is empty" does not occur.

However, **the axes of enablement are split into two** (unlike #479, where `is_active` was merged into one).
What should be stopped in high contrast is only the dots of custom colors, and if the tag names, the column, the chips and the assignment menu were also stopped,
only users who have difficulty distinguishing colors would lose their non-color cues and be unable to use the feature at all
— so `TagState::is_active` (derived from settings; it does not drop in high contrast) and whether the color table is non-empty
(it drops in high contrast) are held separately. For details, see [tags.md](../specs/ui/tags.md).

A row's key is derived by `item_canonical_url` (`src/application/navigator/item_location.rs`).
**The assigning side (the context menu) and the displaying side (the decorator) go through the same function** — if derived separately,
for flat-id clouds (Google Drive / Box) it becomes "assigned but doesn't appear" (the same trap as #774).

## Related

- Visible column switching and persistence (#836): `ViewProperties.visible_columns` is saved as a sequence of strings of `ColumnId::as_str()`.
  For details, see [ListView column definitions](../specs/ui/listview.md#5-column-definitions) and the `ViewProperties` item of
  [Settings and configuration](../specs/operations/configuration.md).
- Column width dragging / persistence (#834) and auto-fit (#1499): `ColumnState.widths` is keyed by `ColumnId`.
  The target columns of auto-fit are also carried by `ColumnId` rather than by order index (#1440).
- Sort pipeline (#540 / #1480): column header click → `columns::sort_role(id)` → `SortRole`,
  or a sort command → `SortRole`. Both are assembled into a `SortSpec` (primary key + secondary key, #1462) and
  merge into `ViewSettingsController::request_sort`. Once you add a role, a header `Ctrl`+click can
  use it as a secondary key as is (the `sort-then-by-*` command is added in step 5 above).
- Visible-range-based role resolution (#534 / #1104 / #1116 / #1121): the unit of submission of asynchronously resolved columns and the
  re-seed rule during streaming are in `src/application/roles_updater.rs` and
  the [When to submit resolution](../specs/ui/listview.md#when-to-submit-resolution-1116--1121) section of the list view specification.
- The cloud sync state "Status" column (#1105): the first example of an asynchronously resolved column (`resolved_role`) and default-hidden
  (`default_visible`). The value is `System.StorageProviderState`
  (`src/infrastructure/sync_status.rs`). For Cloud Files items whose property is empty
  (iCloud for Windows user files / folders), it falls back from the placeholder's attribute bits and
  reparse tag to three categories (online only / this device / always this device)
  (#2092; `SyncStatus::from_cloud_file_attributes`).
