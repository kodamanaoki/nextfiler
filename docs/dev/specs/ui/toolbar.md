# Toolbar (Command Bar) Specification

## 1. Overview

`Toolbar` is a band equivalent to the Windows 11 Explorer command bar (#677). **The band itself is a single self-drawn window**, and it has no child window per button. Frequently used commands are lined up directly in the band as primary buttons, and low-frequency commands are put into the "…" overflow menu at the end. It incorporates the `DriveBar` at the left end and manages the header band as a whole.

It used to line up 6 plain `BS_PUSHBUTTON`s, which #677 replaced with self-drawing. Having no child windows is not only for the look. To extend Mica over the header band (#822), it is a prerequisite that no GDI child controls cover the band. Only the `DriveBar` is left as a child, to keep its function and position (it too has been made self-drawn in #832. See [drive_bar.md](drive_bar.md)).

The substance of a command is an `IDM_*` of [`menu`](../../../../src/presentation/components/menu.rs), and on click it merely sends `WM_COMMAND(IDM_*)` to the parent. Because it merges into the same dispatch as the menu bar and the command palette (#42), **it has neither an ID space nor an execution route dedicated to the command bar**.

- **Window class:** the self-registered `NextFilerCommandBar` (`WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | WS_CLIPSIBLINGS | WS_TABSTOP`)
- **Implementation files:** `src/presentation/components/toolbar.rs` + `toolbar/{commands,state,renderer,event_handler,accessible}.rs` (`accessible.rs` is the exposure to assistive technology, #1222. [Accessibility](../../development/accessibility.md))

### 1.1 Show / hide (#1505)

The band can be hidden from "Toolbar" in the "View > Layout" menu, from the command palette (`toggle-toolbar`), and from
"View › Layout" in the settings dialog. The state is held by `LayoutState::show_toolbar`, and persisted to `window.show_toolbar`
(default `true`). No default key is assigned (it can be assigned in `[keybindings]`).

Hiding it causes the following 4 things at once. The entry for switching always passes through
`LayoutController::apply_bar_visibility`, which looks after these 4 in one place.

| | Content |
| --- | --- |
| Window | `MainWindowLayout::layout_header` calls `ShowWindow(SW_HIDE)` on **both** the band and the `DriveBar`. While hidden it does not even call `resize` |
| Band height | `header_band_height(dpi, false, show_folder_bar)` (3 arguments since #1431) = the command bar row **and the row gap** drop out ([layout specification 2.3](layout.md#23-header-band-address-bar-row--command-bar-row--folder-bar-row)) |
| Mica | The frame extension amount is set again with the new band height (`apply_header_backdrop`) |
| `Tab` cycling | It is removed from the stops of `TabCycle` (#827). If the band has focus at the time of hiding, focus returns to the active pane |

**The `DriveBar` (#832) is a sibling of the band, not a child.** To let Mica through the band, GDI children
cannot be placed inside the band (#822), so `Toolbar::new` creates `DriveBar::new(parent, ..)` = as **a child of the main window**
and overlays it on the band. Therefore even if only the band is hidden, the DriveBar remains — only the drive combo
would be left behind on top of the shrunken band, overlapping the address bar row (this actually appeared in the in-app verification of #1505).
This is why `layout_header` hides the 2 handles side by side. The reason the delegation is not put into
a default method of `ToolbarOperation` is the same as for `apply_accessible_name`: if the delegation itself were copied into the implementations
(both production and the mock), the caller could no longer drop it.

The address bar row is not folded — the Omnibar is built on the premise that either the breadcrumb or the COMBOBOX
is always shown, and has no opening for hiding it.

---

## 2. Structure

```rust
pub struct Toolbar {
    handle: HWND,
    state: Box<CommandBarState>,
    drive_bar: Option<DriveBar>,
    tooltip: Option<Tooltip>,
}
```

| Field | Type | Description |
| --- | --- | --- |
| `handle` | `HWND` | The handle of the self-defined window class `NextFilerCommandBar` |
| `state` | `Box<CommandBarState>` | Mutable state shared with `wnd_proc` via `GWLP_USERDATA` |
| `drive_bar` | `Option<DriveBar>` | The `DriveBar` placed at the left end of the band (a child window of the parent) |
| `tooltip` | `Option<Tooltip>` | Per-rectangle tooltips (there are no child HWNDs, so they are registered "per rectangle" rather than "per HWND") |

`CommandBarState` (`toolbar/state.rs`) holds the button entities (`Vec<ButtonItem>` and the "…" `overflow`), the placement (`Vec<ButtonLayout>` and `primary_shown` / `separators`), hover (`WindowHoverFade<usize>`. It even holds the intensity of the fade, #682) / pressed / focused, the context for whether commands are executable (`CommandContext`), the color scheme (`CommandBarColors`), the DPI, and whether Mica is available (`mica_active`).

| Type | Role |
| --- | --- |
| `ButtonItem` | `id` (`IDM_*`), `enabled`, and 2 `HICON`s for the enabled / disabled state |
| `ButtonLayout` | The `rect` in the bar's client coordinates (hit test, back plate) and the `icon_rect` (glyph) |

---

## 3. Listed commands

The id, display name, glyph, shortcut notation and enabling condition are held as the single source by the [`command_registry`](../../../../src/presentation/command_registry.rs) (#876). `toolbar/commands.rs` holds only **which commands are placed where and in what order** (the layout), and its effective configuration is **the default configuration overlaid with `[command_bar]` of `config.toml` (#2604, [configuration.md §1.38](../operations/configuration.md#138-command-bar-command_bar))**.

### Effective configuration

`commands::resolve_layout(config, resolve)` is a pure function that makes a `CommandBarLayout { primary, overflow }` (each column is a sequence of `CommandBarEntry::Command(id)` / `Separator`) by overlaying `[command_bar]` on the default. The old `PRIMARY` / `PRIMARY_GROUP_BREAKS` / `OVERFLOW` constants are **non-public materials of the default configuration** (assembled by `default_layout()`), and the band and "…" do not look at them directly.

- Independently for each column (`primary` / `overflow`), if nothing is written it is the default column, and if `[]` it is empty.
- Each element is a command name (the same name and aliases as the palette and `[keybindings]`. The separators `-` / `_` and case are ignored), an alias of `[[user_commands]]` ([user command specification §4.3](../operations/user_commands.md#43-bindings-follow-reordering)), or `"separator"` (a separator line).
- Unknown names, commands that do not appear in the command palette (not wired to `WM_COMMAND` = `in_palette == false`) and duplicates (the first wins in the order primary → overflow, across both columns) are ignored with a warning log. Separator lines are, after the acceptance is decided, merged so that consecutive ones become one, and those at the head and the end are removed.
- The setting is kept as the written string, and is not normalized and written back on save (unknown names do not disappear either).

The primary button column is split by `split_primary` into "the column of button ids (`state.buttons`)" and "the positions of the buttons to be preceded by a separator line (`state.group_breaks`)". The boundaries of groups are derived from the separator lines of the setting.

### Default configuration

The primary buttons (the 7 lined up directly in the band), modeled on Explorer's command bar, place the navigation group (#1038) at the head, followed by the frequent operations on the selection. Expressed in `[command_bar]`, it is `primary = ["go-back", "go-forward", "go-up", "separator", "copy", "move", "rename", "delete"]`.

| Group | Constant | Glyph |
| --- | --- | --- |
| Navigation | `menu::IDM_NAV_BACK` | `glyph::BACK` |
| Navigation | `menu::IDM_NAV_FORWARD` | `glyph::FORWARD` |
| Navigation | `menu::IDM_NAV_UP` | `glyph::UP` |
| File operations | `menu::IDM_EDIT_COPY` | `glyph::COPY` |
| File operations | `menu::IDM_EDIT_MOVE` | `glyph::MOVE` |
| File operations | `menu::IDM_EDIT_RENAME` | `glyph::RENAME` |
| File operations | `menu::IDM_EDIT_DELETE` | `glyph::DELETE` |

The substance of Back / Forward is the history navigation commands newly added in #900, the same `IDM_*` as the mouse side buttons and `Alt+←` / `Alt+→` (#1037). Graying out is decided by `can_go_back` / `can_go_forward` of `CommandContext`, so the button side has no dedicated decision. Right after opening a new tab (`Ctrl+Insert` / the + of the tab bar / IPC) the history has just 1 entry, so both Back and Forward are grayed out (#2013. The first enumeration is `NavKind::Settle`, which replaces the 1 entry that `Tab::new` provisionally placed with the normalized path, and does not push).

The default of the "…" menu is `overflow = ["new-folder", "toggle-grid", "toggle-hidden", "select-all", "attributes"]` (`IDM_DIR_NEW` / `IDM_VIEW_GRID` / `IDM_VIEW_SHOW_HIDDEN` / `IDM_EDIT_SELECT_ALL` / `IDM_FILE_PROPERTIES`).

### Glyphs and display names

The glyph is decided by `commands::glyph_for(id)`. If the registry has a `glyph`, that; a built-in command without one gets a **provisional glyph** (lightning `LightningBolt`, 0xE945), and a user-defined command (the named band) gets the terminal (`glyph::TERMINAL`). The display name (tooltip, screen reader reading, "…" menu) is returned by `commands::label` / `display_name`; for built-in commands it is the registry's `name_key`, and for user-defined commands it is the alias.

The ids of user-defined commands share the same named band as `[keybindings]` / mouse gestures (slots from `USER_ALIAS_CMD_FIRST`). A click on the band is a synchronous `SendMessageW`, while the "…" menu resolves to the alias at the moment it is opened and posts with `RunUserCommandAlias` (§8).

In principle icons are drawn with the **Fluent glyph font** (`glyph_icon::render_hicon`). The text color can be applied as is, so it follows theme switching and DPI scaling (`"Segoe Fluent Icons"` is preferred, and on Windows 10 it falls back to `"Segoe MDL2 Assets"`). The color differs between the enabled and disabled states, so each button holds 2 `HICON`s.

Commands that cannot be expressed with a Fluent glyph have a **custom icon** (#2607). The original is an SVG (`assets/icons/commands/`), and a reserved range of code points that the font lacks (U+E500 to E57F) is used as the name tag and flows as the same `u16` as a font glyph, so the coloring of `render_hicon`, the disabled color, the high contrast color and the DPI following all work as they are. For the originals, how to draw them, the provenance and license, and how to add one, see [Custom icons for commands](../../development/command_icons.md).

### Glyph assignment (#2606 / #2607)

To make it possible to place any command on the bar (#2604), all commands of the registry are classified. The registry test (`command_bar_glyph_inventory_is_complete`) watches that each falls into exactly one of "has a glyph" and "out of scope", and adding a command that falls into neither makes the test fail.

| Classification | `glyph` | Examples |
| --- | --- | --- |
| Can be expressed with a Fluent glyph | `Some(glyph::*)` (a code point of the font) | open, run, compress, Undo, the sort menu, settings |
| Cannot be expressed with an existing glyph | `Some(glyph::*)` (the name tag of a custom icon, #2607. For the list see [Custom icons for commands](../../development/command_icons.md)) | split, merge, single-pane view, open the Recycle Bin, invert marks |
| Little point in placing on the bar | `None` (`NOT_FOR_COMMAND_BAR` in the test, or `in_palette = false`) | cursor movement, individual sort keys, preview-only, sign in |

The policy of assignment is as follows.

- **For a command to which the right-click menu already assigns a picture, match that picture** (change attributes = `glyph::PROPERTIES`, open in Explorer = `glyph::FOLDER`, empty the Recycle Bin = `glyph::DELETE`). The right-click menu writes the picture directly into `add_icon_item` and does not consult the registry, so if a different picture were chosen here, the same command would have different pictures in the menu and on the bar.
- **Variants of the same verb get the same glyph.** The varieties of copy (including copying to the clipboard and copying the path) are `glyph::COPY`, folder size and occupied size are `glyph::SIZE`, the tab lock and the tree lock are `glyph::LOCK`, presets, saved filters and the tree filter are `glyph::FILTER`, and delete and empty the Recycle Bin are `glyph::DELETE`.
- **The same picture is not assigned to commands of different verbs.** The exceptions are "Undo" and "restore from the Recycle Bin" (both `Undo`), for which the right-click menu already uses this picture for restore. Those whose pictures overlap, like open in the other pane (`glyph::DUAL_PANE`) and the 2-pane view, and those whose picture would be read as another meaning (the details pane = a person, etc.) are routed to the custom icon side.
- Font glyphs use **only code points that exist in Segoe MDL2 Assets as well** (custom icons do not go through the font, so they are out of scope). On Windows 10 it falls back to MDL2, so a glyph that exists only in Fluent becomes blank there. `registry_glyphs_exist_in_both_icon_fonts` looks at both fonts, but what it can confirm is only the MDL2 installed on the machine running the test (the development machine has the version bundled with Windows 11), and the older version bundled with Windows 10 has not been measured.
- A command with `in_palette = false` has no `WM_COMMAND` wired, so pressing it from the bar does nothing. It is not given a glyph either.

---

## 4. Public methods

### The `ToolbarOperation` trait

#677 made the band a single window, so `get_buttons`, which returned an `HWND` per button, was abolished. `UIComponents` holds it as `Option<Box<dyn ToolbarOperation>>`, and tests plug in `MockToolbar`.

| Method | Description |
| --- | --- |
| `get_handle()` | Returns the `HWND` of the bar |
| `get_drive_bar()` | Returns `Option<&dyn DriveBarOperation>` |
| `resize(x, y, w, h)` | Places the bar and the `DriveBar` and recalculates the layout of the buttons |
| `set_focus()` | Moves the focus to the band itself (the entry of the `Tab` cycling of #827. The destination is always the band, not a button, and which button it points to is held by the band itself) |
| `apply_theme(colors, drive_colors, menu_style, dpi, font)` | Reflects the colors, DPI and font (called from both theme switching and DPI changes). `menu_style` is for the `DriveBar` dropdown (the self-drawn popup, #853) |
| `set_command_context(context)` | Updates whether commands are executable |
| `set_layout(layout)` | Swaps the effective configuration (`CommandBarLayout`). Does nothing if the configuration is the same. On swapping, discards hover / press / focus and rebuilds the tooltips. It is called with `binding::command_bar()` passed, right after `reload_from_config`, on OK of the settings dialog (`SettingsChanged`) (no restart needed) |
| `overflow_items()` | Returns the rows to put in "…" as a sequence of `OverflowItem` (`Command { id, enabled }` / `Separator`) |
| `set_mica_active(active)` | Reflects whether the header band's Mica extension (#822) is available. The default is a no-op (for the mock) |
| `apply_accessible_name()` | Reapplies the name for assistive technology in the current locale (#1667). The default is a no-op. It applies only the band's own name, and the `DriveBar` inside is reapplied by the caller via `get_drive_bar()` |

The reason `apply_theme` receives Copy derived values (`CommandBarColors` / `DriveBarColors`) rather than `&Theme` is that the caller `LayoutController` borrows `theme_state` and `ui_components.toolbar` at the same time (the bar cannot be mutably borrowed while holding a reference to the theme). `drive_colors` is a separate color scheme for the `DriveBar`, and the derivation differs because it is drawn as an opaque island on the Mica band (#832). `menu_style` (`MenuPopupStyle`) is the theme for drawing the `DriveBar` dropdown with the self-drawn popup, and since it needs the source tokens as a whole, it is passed separately from the thin derived view `DriveBarColors`.

---

## 5. Layout

The order is `[DriveBar] navigation group │ file operation group… │ "…"`. Everything is assembled in the bar's client coordinates (`recompute_layout`).

- The `DriveBar` is placed **outside the bar** (in the parent's coordinate system), and the height of the island is matched to the buttons and vertically centered in the band. The start X of the primary buttons is `COMMAND_BAR_DRIVE_WIDTH + COMMAND_BAR_BUTTON_GAP`.
- At a group boundary (`state.group_breaks`), the gap `COMMAND_BAR_BUTTON_GAP` between buttons is replaced by "margin + rule + margin". The separator lines are pushed onto `CommandBarState::separators` from the left, and the last is always the one in front of "…".
- To the right of the primary buttons, the width of "separator line + "…"" is **reserved first**. If the width is insufficient, only the buttons that fit are placed and the rest are dropped (dropping is better than drawing them overflowing). **The commands of the dropped buttons cannot be executed from "…"** (`overflow_items()` is the `overflow` column of the effective configuration and does not include the dropped primary buttons). They can still be executed from the keyboard, menus and the palette as before.
- When dropping the button at a group boundary, its separator line is not shown either (to prevent a rule with no button from floating in the air).
- If it is so narrow that not even one primary button fits, "…" is not placed either.
- When the effective configuration has **0** primary buttons (`primary = []`), no rule is drawn and only "…" is placed at the head of the band (to the right of the `DriveBar`).
- When the effective `overflow` has no command at all, "…" is left in place but **disabled** (`overflow_enabled`). If it could be pressed, the empty menu would merely close immediately, and even the screen reader reading would say "can be pressed".
- The placement index of "…" is `primary_shown` (= **the number actually placed**), not `buttons.len()`. When buttons are dropped the two diverge, and using `buttons.len()` would shift the click on "…" to a different command (`CommandBarState::overflow_index`).

### Dimension constants (`constants::layout`, relative to 96dpi)

| Constant | Value | Use |
| --- | --- | --- |
| `COMMAND_BAR_BUTTON_SIZE` | 32 | One side of a button (a square). A 4px-grid value that fits the bar height (`TOOLBAR_HEIGHT - TOOLBAR_INNER_TRIM` = 36) |
| `COMMAND_BAR_ICON_SIZE` | 16 | Glyph canvas size inside a button |
| `COMMAND_BAR_BUTTON_GAP` | 4 | Gap between buttons |
| `COMMAND_BAR_CORNER_RADIUS` | 4 | Corner radius of the hover / pressed back plate |
| `COMMAND_BAR_SEPARATOR_MARGIN` | 4 | Margin on both sides of a separator line |
| `COMMAND_BAR_SEPARATOR_HEIGHT` | 16 | Height of a separator line (shorter than the buttons to blend into the band) |
| `COMMAND_BAR_DRIVE_WIDTH` | 200 | Width of the `DriveBar` |

---

## 6. DPI scaling

All dimensions are scaled with `Toolbar::scale` (`px * dpi / 96`). The DPI is received by `apply_theme(_, _, _, dpi, _)`, and both `WM_DPICHANGED` and theme switching pass through this single point. When the DPI changes, the glyph `HICON`s are also redrawn in the current color and size (`rebuild_icons`).

---

## 7. Whether commands are executable

`CommandContext` (`command_registry`) consists of the main ones such as `has_target` / `has_items` / `writable` / `target_writable` / `has_parent` / `clipboard_has_files` / `has_real_dest` / `local_dest` / `can_go_back` / `can_go_forward` (the `CommandContext` of `command_registry` is the authority for completeness), and `StatusUiController::command_context` builds it from the state of the active pane. The two for history are taken not from the pane but from the `Navigator` of the **active tab** (switching tabs switches the history too). "Whether there is an operation target" is counted by the same rule as `Pane::get_selected_items` (if the check set is empty, the focused row is the target. If the focus is on the tree, the tree node). If this drifts, a mismatch results: "it can be pressed but nothing happens / it cannot be pressed but can be executed from the menu".

Writability is split in two (#1328). `writable` is whether the **current location of the active pane** can be written to (whether new folder, new file and paste are possible), and `target_writable` is whether **the operation target itself** can be rewritten (whether delete, rename, duplicate, move, etc. are possible). They are split because the target's FS does not necessarily match the current FS — if the list has the focus, the target is an item of the present listing so they match, and `writable` is passed through as is. When the tree has the focus, the target can point to a place other than the active pane (for example deleting a local folder in the tree while an archive is open), so `target_writable` is passed through as true, and the decision on the FS actually written to is left to the execution side (`FileOperationController::writable_or_warn`). There is also the constraint that looking up the tree node's FS requires `Navigator::resolve_fs` (which needs `&mut` and, for an archive, goes to open the entity), which cannot be placed on this hot path that runs on every selection. The exception is the root of a synced folder (the node directly under the "Synced folders" section of the tree, and the `sync://` listing): it can be decided from the structure and the shape of the path alone without looking up the FS, so with `synced_root_target` (#2449) move, delete and cut are dimmed (the decision is the same single one as the execution side's gatekeeper `FileOperationController::synced_root_selection`. For details see [treeview.md](treeview.md)). Likewise decidable by structure alone, for the tree's pseudo nodes that cannot be renamed (section headings, drives, cloud roots, Pinned, synced folder items, etc. For the whole, see the decision table in [treeview.md](treeview.md)), `unrenamable_tree_target` (#2461) dims rename and batch rename (the decision is the same `FileOperationController::unrenamable_tree_selection` as the refusal of the rename merge point `rename_target`). New folder and new file look not only at `writable` but also at `has_real_dest` (whether the current location is not a synthetic view without entities, such as search results or a tag list, #2256) — because `writable` alone cannot reject the case where the synthetic view's `as_writable()` delegates to the base FS and returns true (search results). Duplicate looks at `has_real_dest || in_search_view` instead of `has_real_dest` (#2261) — the duplicate destination of search results is decided not by the current location but by each item's original parent folder, so even when `has_real_dest` is false (there is no single destination with an entity), it is enabled for search results (`in_search_view`). A tag list leaves `in_search_view` false, so it remains disabled.

`..` (`ParentDir`) under the cursor is **not** counted as a target (#3049), the same as `Pane::get_selected_file_items`, which drops it from what the handlers receive (#1274). Until #3049 `has_target` stayed true there, so delete, copy and the like stayed enabled in the menu, the command bar and the palette and did nothing when run. The one command that legitimately acts on `..` is Execute (`X`), which moves up from it — its row comes not from the selection but from `NavigationController::get_focused_item`. That state is reported separately as `parent_dir_focused` (the list has the focus, nothing is checked and the cursor is on `..`), and Execute's predicate (`needs_target_or_parent_dir`) looks at `has_target || parent_dir_focused`, so it is not dimmed. `..` is never checked (the view refuses to mark it), so a non-empty check set is always a real target.

The same `CommandContext` also carries the **current state** of toggle commands (#1266). For example: `tree_visible` / `grid_view` / `show_hidden` / `preview_visible`. This is not for executability but for the menu's check marks (`Command::checked`), and is not currently used for the appearance of the command bar buttons. The only one that fills it is `StatusUiController::menu_command_context` for `WM_INITMENUPOPUP`, and **`command_context` is in principle left `false`** — this one runs every time the selected row moves, so adding the resolution of hidden files, which involves reading the config, would run file I/O on the UI thread at every arrow key press. The exceptions are `tree_visible` (#1468) and `side_pane_open` (#2611), which `command_context` also fills. These 2 are referenced by the `enabled` predicates (`is_tree_visible`, etc.), and fixing them to `false` on the hot path side would make the corresponding commands vanish from the command palette's candidates (`palette_candidates` narrows by `enabled`). The values merely read the bool of `LayoutState` and touch neither config nor FS. For details see [the "Menu bar" of the layout specification](layout.md#22-menu-bar).

The entry for updating is `StatusUiController::update_command_states`. There are 4 call routes.

| Route | Trigger |
| --- | --- |
| The end of `StatusUiController::update_status_bar` | The redraw point after the state has moved, such as the completion of navigation or file operations (in effect they converge here) |
| `listview_notify_handler` (`ILVN_COMMAND_TARGET_CHANGED`) | When the list's operation target (check set / focused row) changes. It also arrives from the inactive pane, but executability is decided only by the active pane, so recalculating as is is fine |
| `treeview_notify_handler` (`ILVN_GOT_FOCUS`) | When the tree gains focus. The target is decided by "the pane with the focus", so it is recalculated even if the selection itself did not move (on the list side, gaining focus flows to `PanelHost::url_changed` → `update_status_bar`, so it has no explicit call) |
| `WM_CLIPBOARDUPDATE` in `main_window.rs` | When the contents of the clipboard change. The executability of paste (#873) changes with the contents of the clipboard, so it is reflected immediately in the buttons (the menu fetches it again every time with `WM_INITMENUPOPUP`, so it is not needed) |

- `set_command_context` does not redraw if the context is the same.
- Hover / press / focus are removed from a button that has become disabled (to prevent a button that does nothing when pressed from keeping the focus border).
- Right after creation, **all buttons are disabled until the executability arrives** (being unable to press is less harmful than being able to press).

---

## 8. Overflow menu

Pressing "…" sends `AppMessage::ShowCommandOverflow { x, y }` (the screen coordinates of the lower left of "…") to the parent. Building the menu needs i18n wording and command executability, and since those are the responsibility of the `WindowState` side, the bar merely passes the coordinates.

The parent side (`StatusUiController::show_command_overflow`) assembles, inside `popup_host::with_state` (#1725), the self-drawn popup (#853) of `MenuBuilder::with_style` from the sequence of `overflow_items()`, and resends the chosen command as `WM_COMMAND` to the main window with `popup_host::forward_as_command` (separator rows use `add_separator`). The rows of user-defined commands are resolved to aliases in the effective table at the time of opening and carried over, and on selection are posted with `RunUserCommandAlias`. With this it merges into the same dispatch as the menu bar and the command palette. For the division of opening, closing and borrowing sections, see [popup_menu.md §1.1](popup_menu.md#11-only-popup_host-opens-it-1725).

Each command row carries **the same glyph as its bar button** (`commands::glyph_for(id)`, §3 "Glyphs and display names": the registry glyph or custom icon, the terminal for a user-defined command, the provisional lightning for a built-in without one) (#3001). Enabled rows use `add_icon_item` and disabled rows `add_disabled_icon_item`, so a disabled row keeps its picture in the disabled color, as the bar's disabled button does. The icon style is given with `with_icon_style(MenuIconStyle::from_tokens(..))` like the right-click menus: the self-drawn popup always draws the glyph (including high contrast), and only the standard-menu fallback drops the bitmap in high contrast (#1110).

---

## 9. Drawing

Modeled on WinUI's `AppBarButton`, in the normal state neither a border nor a fill of the button is drawn and it is integrated with the band. Only on hover / pressed is a rounded back plate laid, and the glyph is placed on top. The rounded corners are drawn anti-aliased with `AaCanvas` (GDI+) introduced in #675 (GDI's `RoundRect` makes the corners muddy and stair-stepped). If GDI+ cannot be used, it falls back to a rectangle without rounded corners.

The hover back plate does not appear instantly but enters and leaves with a short fade (#682. Enter 167ms / leave 83ms). On the Mica band (#822) no background is painted and the glass shows through, so there is no background color to serve as the starting point of the interpolation, and only here is it overlaid with an ARGB fill by `AaCanvas::fill_round_rect_alpha`. The press (pressed) does not fade, because it is a tactile response. For details see [Theme 5.5](theme.md).

- **When Mica is enabled (#822):** draws into a 32bpp DIB (`GlassBuffer`), paints no background and lets Mica show through. Icons (`DrawIconEx`) and the rounded back plate (GDI+) have alpha, so they sit as they are on the glass. The separator lines too are drawn with alpha-capable GDI+ (GDI's `FillRect` vanishes at alpha 0).
- **When Mica is disabled:** falls back as before to a DDB + opaque background (`bar_bg`). `bar_bg` is the same color as the parent's `WM_PAINT`, so it blends in without a visible seam.

A disabled button does not get the hover / pressed back plate (the look shows that it cannot be touched). Only the keyboard focus border is drawn regardless of hover / pressed and enabled / disabled (to prevent losing track of where the focus is).

In high contrast (#905), the rounded corners are set to 0, and hover / pressed are shown **not painted but with a 1px border of `hover_stroke`**. The icons are `HICON`s with the color baked in at the time of `apply_theme`, and if the surface were painted with `COLOR_HIGHLIGHT`, only the glyph would be left behind and the contrast would collapse. This border is the hover representation itself, so even when GDI+ cannot be used it is always drawn with `FrameRect` (unlike a fill, it is not a decoration that "can be understood without it").

The color scheme `CommandBarColors` is derived from the color tokens in `theme.rs` (`bar_bg` / `button_hover_bg` / `button_pressed_bg` / `icon` / `icon_disabled` / `separator` / `focus_stroke` / `hover_stroke` / `high_contrast`). `hover_stroke` is the color of the 1px border that shows hover / pressed in high contrast (#905), and `high_contrast` is the flag for whether to drop the rounded corners and draw with a border instead of a fill.

---

## 10. Input

### Mouse

The command is executed only when released over the button that was pressed (the capture is taken at `WM_LBUTTONDOWN`, and at `WM_LBUTTONUP` it is checked that it matches the press position). The hit test targets **only enabled buttons**, so a disabled button neither hovers nor presses.

### Keyboard

`WM_GETDLGCODE` returns `DLGC_WANTARROWS | DLGC_WANTCHARS`, ←→ move the focus, and Space / Enter execute. The movement follows **only enabled buttons** and stops at the ends (it does not cycle). Even when all primary buttons are disabled (nothing selected), "…" (always enabled unless the configuration has an empty `overflow`) can be reached.

It takes focus wherever in the band it is pressed. If it focused only on a button, the only means of entering keyboard operation would be "first execute one command".

It is included in the Tab cycling as the app's own order (#827). The main window does not go through `IsDialogMessage`, so `WS_TABSTOP` has no effect, and the cycling is defined solely by `TabCycle` in `keyboard/navigation.rs`. The order follows the screen layout: **command bar → folder bar (only while shown. #1431) → tree → each pane → (wrap around to the head)**, and entering with `Tab` makes `WM_SETFOCUS` start from the first enabled button. For details see [commands.md § Switch Pane](../operations/commands.md#switch-pane).

#### Discarding `WM_CHAR`

Just before execution by Space / Enter, one `WM_CHAR` queued is discarded with `PeekMessageW(PM_REMOVE)`. The message loop's `TranslateMessage` generates `WM_CHAR` from `WM_KEYDOWN(VK_SPACE / VK_RETURN)`, but this side enters a menu (the self-drawn popup, #853) or a dialog, that is, a **nested modal loop**, during the handling of that `WM_KEYDOWN`, so the remaining `WM_CHAR` flows into it. The symptoms confirmed on the real machine (both vanish with this one line):

- Opening "…" with Space / Enter makes the menu regard `WM_CHAR` as a mnemonic mismatch and sound a warning beep
- Executing copy, etc. with Space puts a space into the input field of the opened dialog

---

## 11. Tooltips

The tools for the primary buttons + "…" are registered in advance with `Tooltip` (`TTF_SUBCLASS`), and the rectangles and wording are reattached at every `resize` / `apply_theme`.

- The tools are tied to the bar itself, so the rectangles are passed in **the bar's client coordinates** (they must not be converted to the parent's coordinates).
- For the tool of a button dropped for lack of width, the rectangle is made empty so that it cannot be hit (if the previous rectangle remained, the tooltip of a button that is not there would appear).
- The wording resolves the `name_key` of `command_registry` with `tr()`, and commands that have a shortcut show it together in the form `name (key)`. The key notation is derived from the effective binding table (`binding::effective()`) (`shortcut_label`, #2372), so reassigning and unassigning in `[keybindings]` also reach the notation. The wording changes with language switching too, and a change of `[keybindings]` also arrives via `apply_theme` after `SettingsChanged` rebuilds the effective binding table, so both are reattached from `apply_theme`.
- The items of the "…" menu also show the shortcut together, separated by `\t` (`display_name`. The self-drawn popup draws what follows `\t` in the right-hand column, [popup_menu.md](popup_menu.md)).

---

## 12. Win32 messages

| Message | Use |
| --- | --- |
| `WM_PAINT` / `WM_ERASEBKGND` | Self-drawing of the whole band (background erasing is suppressed) |
| `WM_MOUSEMOVE` / `WM_MOUSELEAVE` | Hover tracking (`TrackMouseEvent(TME_LEAVE)`) |
| `WM_TIMER` (ID 1) | Frame advance of the hover fade (#682). Set only while in progress |
| `WM_LBUTTONDOWN` / `WM_LBUTTONUP` | Press and execution (`SetCapture` / `ReleaseCapture`) |
| `WM_GETDLGCODE` | Declares that ←→ and Space / Enter are handled by itself |
| `WM_GETOBJECT` | Exposure to assistive technology (MSAA) (#1222). Only for `OBJID_CLIENT` does `accessible::on_get_object` answer. After processing, `wnd_proc` calls `accessible::notify_changes` to notify changes. For details see [Accessibility](../../development/accessibility.md) |
| `WM_KEYDOWN` | Focus movement and execution |
| `WM_SETFOCUS` / `WM_KILLFOCUS` | Showing the focus border |
| `WM_COMMAND` (sent to the parent) | Command execution (`code` = 0, the same form as a menu selection) |

---

## 13. Dependencies

| Dependency | Use |
| --- | --- |
| `window_state/ui_components.rs` | Held in `UIComponents` as `Option<Box<dyn ToolbarOperation>>` |
| `components/drive_bar.rs` | Incorporates the `DriveBar` and propagates the placement, colors and whether Mica is available |
| `components/menu.rs` | The authority for command ids (`IDM_*`) |
| `command_registry.rs` | Display name, glyph, shortcut notation and enabling condition (#876) |
| `glyph_icon.rs` | Draws Fluent glyphs into `HICON`s |
| `gdiplus::AaCanvas` | Rounded back plate and focus border |
| `glass_buffer::GlassBuffer` | 32bpp DIB drawing onto the Mica surface (#822) |
| `components/tooltip.rs` | Per-rectangle tooltips |
| `main_window/app_message.rs` | Asks the parent to show the menu with `ShowCommandOverflow` |
| `window_state/status_ui_controller.rs` | Supplying `CommandContext` and building the overflow menu |

---

## 14. Resource management

- `state` is registered into `GWLP_USERDATA` as a raw pointer, and `Drop` **detaches it first** and then calls `DestroyWindow` (so that `wnd_proc` does not touch a dangling pointer after destruction).
- All the glyph `HICON`s for the enabled / disabled state of the primary buttons and "…" are `DestroyIcon`ed in `Drop`. Each time they are redrawn (`rebuild_icons`) the old icons are also destroyed.
- `handle` is destroyed in `Drop` as the self-defined window.
