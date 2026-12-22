# Configuration Detailed Specification

This document covers the application settings (`AppConfig`): the data model, the persistence
format, the layout of the settings dialog, and the route by which a settings change reaches the UI.

Settings are implemented across the three layers of the clean architecture.

| Layer | Implementation | Role |
| --- | --- | --- |
| Domain | `src/domain/config.rs` | The settings schema (`AppConfig` and its related structs), the `ConfigStore` trait, and the schema version constant |
| Infrastructure | `src/infrastructure/config_repository.rs` | Reading and writing the TOML file (the implementation of `ConfigStore`) |
| Presentation | `src/presentation/dialogs/settings_dialog/` | The settings dialog (the UI in which the user edits setting values) |

---

## 1. Config Data Model

### 1.1 AppConfig

`AppConfig` in `src/domain/config.rs` is the root struct that holds the settings of the whole
application. It is serialized to and deserialized from TOML directly.

| Field | Type | Meaning |
| --- | --- | --- |
| `version` | `u32` | The version number of the settings schema. When absent it is treated as `0` (before the version was introduced). See [2.3](#23-schema-versioning) |
| `window` | `WindowConfig` | The window position and size and the pane / tab state. It is not an `Option`, but the `[window]` section may be omitted (a missing key takes its default; see "Error handling policy" in [2.2](#22-read--write-flow)) |
| `language` | `Option<String>` | The UI language tag (`"ja"`, `"en"`, `"zh-CN"`, …). `None` means it follows the Windows display languages. A value without a catalog shows English, and one that is not a language tag at all follows the Windows display languages; either is left as it is (it is not rewritten on save) |
| `theme` | `Option<ThemeConfig>` | The theme (color mode) and font settings, the rendering effects (#1421), and the alternating row color (#1430) |
| `history` | `Option<HistoryConfig>` | The address bar input history and the other remembered places (the back / forward history is not saved) |
| `sharepoint` | `Option<SharePointConfig>` | The OAuth client information for SharePoint |
| `onedrive` | `Option<OneDriveConfig>` | The OAuth client information for OneDrive |
| `google_drive` | `Option<GoogleDriveConfig>` | The OAuth client information for Google Drive, and the export formats for native formats (#1885) |
| `dropbox` | `Option<DropboxConfig>` | The OAuth client information for Dropbox |
| `box` | `Option<BoxConfig>` | The OAuth client information for Box. Because `box` is a reserved word in Rust, the field is named `box_storage`, and `#[serde(rename = "box")]` makes the TOML section name `[box]` |
| `pcloud` | `Option<PCloudConfig>` | The pCloud settings (#2534). Only `enabled` (there are no credentials, because the public `client_id` is embedded) |
| `registered_folders` | `Option<Vec<RegisteredFolder>>` | The bookmarks. See the [bookmarks specification](registered_folders.md) |
| `tab_decorations` | `Option<Vec<TabDecorationEntry>>` | The tab colors and custom names (#1437). An array of `{path, color, label}`, where `path` is `VirtualPath::to_canonical_url()`. See [1.2](#12-sub-structs) |
| `pinned_folders` | `Option<Vec<String>>` | The list of pins in the left pane's Pinned section (canonical URL strings of `VirtualPath`). Managed separately and independently of the bookmarks. See [1.2](#12-sub-structs) |
| `folder_views` | `Option<BTreeMap<String, ViewProperties>>` | The per-folder view settings. The key is `VirtualPath::to_canonical_url()`. See [1.2](#12-sub-structs) |
| `view_defaults` | `Option<ViewProperties>` | The global default of the view settings (the fallback one level above `folder_views`). See [1.2](#12-sub-structs) |
| `keybindings` | `Option<BTreeMap<String, KeybindingEntry>>` | The customization of the key bindings. It overrides the default bindings with a map of `"chord" = "command name"` (`KeybindingEntry::Command`, redefined in every context; a space-separated `"X K"` is a two-stroke sequence) and the sub-tables `[keybindings.list]` / `[keybindings.tree]` (`KeybindingEntry::Section`, which replace only that scope; `#[serde(untagged)]`) (#1351). See the [keyboard operation specification](keyboard.md) |
| `keyboard_layout` | `Option<String>` | The layout that selects the layout differences of the default key bindings (`"jis"` / `"us"`; an unknown value is JIS). With `None` it is determined and saved on the first launch, and from then on the saved value is followed (#1529). See [keyboard.md § Customizing key bindings](keyboard.md#customizing-key-bindings-41) |
| `incremental_search` | `Option<IncrementalSearchConfig>` | The modifier keys that start incremental search (`forward` / `backward` in `[incremental_search]`; a combination of `Ctrl` / `Alt` / `Shift`, or `"none"`. When unset they are `Shift` / `Ctrl+Shift`; #2585 moved the forward default from `Ctrl`). The reserved band follows it (#1380). See [incremental_search.md § Configuring the start modifier keys](incremental_search.md#setting-the-start-modifier-keys-1380). The `match_mode` of the same section selects the match method (`"prefix"` prefix match, the default / `"substring"` substring match) (#1469, [§ Configuring the match method](incremental_search.md#setting-the-match-mode-1469)) |
| `zip_filename_encoding` | `Option<u32>` | The Windows code page number used to decode entry names of an archive (the default unless the format declares its own default). See [1.3](#13-initial-determination-of-zip_filename_encoding) |
| `last_compress_format` | `Option<String>` | The archive format chosen last in the compress command (`"zip"` / `"7z"` / `"tar"` / `"tar.gz"` / `"tar.bz2"` / `"tar.xz"` / `"tar.zst"`). Used for the next initial selection. Unset and unknown values are treated as ZIP. It is not shown in the settings dialog, and is updated each time a compression is run. See [the Compress section of commands.md](commands.md#compress) |
| `last_compress_level` | `Option<String>` | The compression level chosen last in the compress command (`"store"` / `"fastest"` / `"fast"` / `"normal"` / `"good"` / `"best"`). Used for the next initial selection. Unset and unknown values are treated as "Normal". It is not remembered separately for each format. It is not shown in the settings dialog, and is updated each time a compression is run in a format that offers a level. See [the Compress section of commands.md](commands.md#compress) |
| `last_create_dir_enter_created` | `Option<bool>` | Whether the check box was checked last time in the new folder command ("Open this folder after creating it"). Used for the next initial value. Unset is false = stay where the folder was created, as before. It is not shown in the settings dialog, and is updated only when the value changes as a result of creating a folder. See [the "Enter the Created Folder" section of commands.md](commands.md#enter-the-created-folder) |
| `last_extract_skip_single_root` | `Option<bool>` | Whether the check box was checked last time in the extract command ("If the contents are a single folder, do not create that level"). Used for the next initial value. Unset is false = create the level, as before. It is not shown in the settings dialog, and is updated only when the value changes as a result of an extraction. **Whether an archive can be stripped is decided on the extraction side**, so what is stored here is only the user's intent. See [the Extract section of commands.md](commands.md#extract) |
| `batch_rename_presets` | `Option<Vec<BatchRenamePresetConfig>>` | The named presets of the batch rename dialog (array order = drop-down order = saved order). It is not shown in the settings dialog, and is updated only when a preset is saved or deleted in the dialog. See [1.22](#122-batch-rename-presets-batch_rename_presets) |
| `mark_pattern_presets` | `Option<Vec<MarkPatternPresetConfig>>` | The named presets of Mark by Pattern (`G`) (array order = popup order = saved order). See [1.25](#125-mark-pattern-presets-mark_pattern_presets) |
| `saved_filters` | `Option<Vec<SavedFilterConfig>>` | The named presets of the savable filter (array order = order of the list in the settings panel = saved order). See [1.33](#133-saved-filter-presets-saved_filters) |
| `update_check` | `Option<UpdateCheckConfig>` | The update check at startup (enabled / disabled and the time of the last check). See [1.4](#14-update-check-update_check) |
| `resident` | `Option<ResidentConfig>` | Resident operation (storing in the tray and the global hotkey; #1441). A settings file with no such section is treated as the default (no storing in the tray, no hotkey). See [1.32](#132-resident-operation-resident) |
| `jump_list` | `Option<JumpListConfig>` | The taskbar jump list. See [1.5](#15-jump-list-jump_list) |
| `editor` | `Option<EditorConfig>` | The explicit choice of the editor opened with `E`, and the handling of a multiple selection. See [1.21](#121-editor-editor) |
| `diff` | `Option<DiffConfig>` | The explicit choice of the external tool that "Compare with Diff Tool" launches. When unset, WinMerge is detected automatically. See [1.35](#135-diff-tool-diff) |
| `viewer` | `Option<ViewerConfig>` | The registration of the view-only app (viewer) opened with `V`, and the dispatch by extension pattern. See [1.6](#16-viewer-viewer) |
| `open_rules` | `Option<Vec<LaunchRuleConfig>>` | The dispatch, by file name pattern, of the app opened with `X` / Enter / double-click (array = evaluation order). When no row matches, the file is opened with the Windows association. A row that lists two or more apps shows a selection menu at run time (#1919). See [1.23](#123-dispatching-the-apps-to-open-with-open_rules) |
| `user_commands` | `Option<Vec<UserCommandConfig>>` | The registration of user-defined external commands listed in the `Ctrl+U` launcher (and, for registrations with `context_menus`, in the right-click menu) (array = launcher order). A registration with `patterns` is listed only when the target file name matches; one with `when` only when the target matches the condition (ItemCondition). A registration with `steps` runs built-in commands in order instead of an external program. See [1.7](#17-user-defined-external-commands-user_commands) |
| `user_command` | `Option<UserCommandOptionsConfig>` | The settings that apply to the user-defined external commands as a whole (#1345). A section separate from the registration array `user_commands`. A settings file with no such section is treated as the default. See [1.27](#127-settings-for-user-commands-as-a-whole-user_command) |
| `file_colors` | `Option<FileColorConfig>` | The coloring by extension, the dimmed display of hidden files, the warning color for disguised names, the coloring by elapsed time, and the coloring by attribute. See [1.8](#18-file-list-coloring-file_colors) |
| `overlays` | `Option<OverlayConfig>` | The item state overlays (state badges such as Git). See [1.9](#19-item-state-overlays-overlays) |
| `tags` | `Option<TagConfig>` | Whether to show file tags (#641 / #1317). The actual tag data is in `tags.toml`, not `config.toml`. See [1.37](#137-tags-tags) |
| `migemo` | `Option<MigemoConfig>` | Incremental search that finds Japanese file names from romaji (migemo). See [1.10](#110-migemo-migemo) |
| `search` | `Option<SearchConfig>` | The execution of `search://` (whether to use the Everything index). See [1.31](#131-search-search) |
| `panes` | `Option<PaneConfig>` | The dimming of the inactive pane (opt-in). See [1.11](#111-how-panes-are-shown-panes) |
| `sort` | `Option<SortConfig>` | The common sort settings (natural sort). See [1.12](#112-sort-sort) |
| `filter` | `Option<FilterConfig>` | The common settings of the quick filter (whether "Up" first clears it) and the always-hidden patterns shared by all folders. See [1.13](#113-quick-filter-and-always-hidden-filter) |
| `columns` | `Option<ColumnsConfig>` | The common settings of the columns of the details view (always auto-fit, and automatic hiding of columns). See [1.26](#126-columns-of-the-details-view-columns) |
| `navigation` | `Option<NavigationConfig>` | The default behavior of navigation by mouse and cursor ("Up" on a double-click in the blank area). See [1.17](#117-default-navigation-behavior-navigation) |
| `mouse_gestures` | `Option<MouseGestureConfig>` | The mouse gestures by right-drag in the list and the tree (enabled / disabled, the default behavior over a row, and the binding of direction sequences to commands). See [1.34](#134-mouse-gestures-mouse_gestures) |
| `command_bar` | `Option<CommandBarConfig>` | The commands listed in the command bar (the ones placed directly on the band and the ones stored under "..."). See [1.38](#138-command-bar-command_bar) |
| `preview` | `Option<PreviewConfig>` | Whether, when file stepping in the preview reaches the end of a folder, browsing continues into the adjacent folder (opt-in), the slideshow interval, and the exclude patterns for auto-loading. See [1.30](#130-preview-preview) |
| `file_operations` | `Option<FileOperationsConfig>` | The behavior of copy / move (permissions, folder modification times, unattended mode). See [1.18](#118-copy--move-behavior-file_operations) |
| `confirmations` | `Option<ConfirmationsConfig>` | Whether to show a confirmation before an operation (per kind), whether to confirm the destination of a copy / move, and the default behavior when an operation is started with no marks. See [1.19](#119-confirmation-policy-confirmations) |
| `watch` | `Option<WatchConfig>` | The tuning of directory watching (automatic refresh). See [1.14](#114-automatic-refresh-watch) |
| `icons` | `Option<IconConfig>` | The responsiveness tuning of icon retrieval (simple mode, extension list, timeout). See [1.16](#116-icons-icons) |
| `network` | `Option<NetworkConfig>` | The pre-check of the reachability of a network share (the budget for trying TCP 445). See [1.36](#136-pre-check-of-network-reachability-network) |

> It has `#[derive(Default)]`, and it works with default values even when every field is missing.
> A field that is `Option<T>` or `#[serde(default)]` can be added later without breaking an
> existing file even if it is absent from the settings file (a non-breaking change).

### 1.2 Sub-structs

#### WindowConfig

Holds the state of the window. It is used to restore the state at exit on the next launch. The
position, size and maximized state are written when the window is closed (`WM_DESTROY`), when it is
stored in the tray (#1441), and at a Windows sign-out / shutdown / restart (`WM_ENDSESSION`, #2194;
the windows are not closed, so all the windows at that moment are written, the one that was active
last being written last). The tab list, the splitter position and the display toggles are also
written by saves during a run, such as when a bookmark or a connection is confirmed.

| Field | Type | Default | Meaning |
| --- | --- | --- | --- |
| `x` / `y` | `i32` | `100` / `100` | The upper-left coordinates of the window. **Workspace coordinates** (real pixels) derived from `rcNormalPosition` of `GetWindowPlacement`, and restoring is also done with `SetWindowPlacement`. **At startup it is verified that the window is not off screen**, and if it is not on any monitor it returns to the center of the primary monitor (the settings are not rewritten; [UI specification](../ui/layout.md#restoring-the-window-position-and-returning-from-off-screen-1419)) |
| `width` / `height` | `i32` | `1024` / `768` | The window size |
| `is_maximized` | `bool` | `false` | The maximized state |
| `is_dual_pane` | `bool` | `false` | Whether the view is split into two panes |
| `show_tree_view` | `bool` | `true` | Whether the tree view is shown |
| `show_toolbar` | `bool` | `true` | Whether the toolbar (command bar) is shown (#1505). Only the lower row of the header band is hidden; the address bar row remains |
| `show_folder_bar` | `bool` | `false` | Whether the folder bar (the permanent bookmark bar, #1431) is shown. It adds one row below the command bar row of the header band. [Folder bar specification](../ui/folder_bar.md) |
| `show_status_bar` | `bool` | `true` | Whether the status bar is shown (#1505). The cloud connection icon and the incremental search query display are hidden together with it |
| `splitter_pos` | `Option<f32>` | `None` | The splitter position (ratio) between the left and right panes. `None` is 0.5. Clamped to 0.1 to 0.9 when read |
| `tree_splitter_pos` | `Option<f32>` | `None` | The width of the tree view (ratio to the working width). `None` is 0.25. Clamped to 0.1 to 0.5 when read (a non-finite value goes to the default) |
| `left_pane_path` / `right_pane_path` | `Option<String>` | `None` | The path shown in each pane |
| `left_tabs` / `right_tabs` | `Option<Vec<String>>` | `None` | The list of tabs (paths) of each pane |
| `left_active_tab_index` / `right_active_tab_index` | `Option<usize>` | `None` | The active tab of each pane |
| `left_locked_tabs` / `right_locked_tabs` | `Option<Vec<usize>>` | `None` | The locked tabs (#1395). Indexes into the order of `left_tabs` / `right_tabs`; nothing is written when no tab is locked. An out-of-range index is skipped. The elements of `left_tabs` are not made tables because an old build cannot read that and would drop the whole config to the default (an unknown field is skipped) |
| `preview_visible` | `bool` | `false` | Whether the preview / details pane is shown (toggled with F3) |
| `preview_width` | `Option<i32>` | `None` | The width of the preview pane (96 DPI logical pixels). `None` is the default width of `LayoutState` |
| `side_pane_tab` | `"preview"` / `"details"` | `"preview"` | The tab the preview pane shows (#1507). An old config without the key is `"preview"` |
| `collapsed_tree_sections` | `Option<Vec<String>>` | `None` | The pseudo root paths of the section headings that are **collapsed** in the tree (`"drives://"` / `"pinned://"` / `"cloud://"` / `"sync://"` / `"wsl://"`). A section not listed here is treated as expanded |
| `hidden_tree_sections` | `Option<Vec<String>>` | `None` | The pseudo root paths (the `root_path` of `scheme_registry::section_specs()`) of the top-level tree sections that are **hidden** (#2999): `"home://"` / `"pinned://"` / `"tag://"` / `"drives://"` / `"cloud://"` / `"sync://"` / `"wsl://"` / `"devices://"`. `None` / empty = every section is shown. Network and Recycle Bin are shell nodes and cannot be hidden. Hiding affects only the folder tree: paths inside a hidden section still open from the omnibar, argv, bookmarks and history. The enumeration of a hidden section (WSL distributions, synced folders, tags, pins, drives, cloud services) is skipped, except that connected WPD devices are still enumerated as the plug/unplug diff origin. Unknown entries are kept and ignored. Changes apply on save without a restart |
| `expanded_tree_nodes` | `Option<Vec<String>>` | `None` | The paths of the folder nodes that are **expanded** in the tree (#1456). They are reopened after a restart. The saved form is **a physical path string** (in the form `C:\work`), not a canonical URL. What is listed is an absolute path of `VirtualPath::Physical`; nodes of network locations (UNC and assigned drives; `network_path::is_network_path`), clouds, connection file systems and archives are not listed (`TreeController::is_persistable_expansion_path`; the restore side goes through the same gate). Besides the visible expanded nodes, the branches from the previous run that could not yet be opened (`pending_expansions`) are also written. The order is shallowest first, with an upper limit of 200 entries. The section headings are held by `collapsed_tree_sections`, so they are not included here |
| `new_tab_location` | `Option<String>` | `None` | The initial view of a new tab (`"current"` = the current folder / `"home"` = the Home screen `home://`). Unset and unknown values are both treated as `"current"` |
| `new_tab_find_existing` | `Option<String>` | `None` | Whether "Open in New Tab" merges into an existing tab when one for the same location already exists (`"never"` = always a new tab / `"pane"` = switch to the tab of that pane). Unset and unknown values are both treated as `"never"`. `Ctrl+Insert` and the + of the tab bar are not covered |
| `new_tab_position` | `Option<String>` | `None` | Where in the tab row a new tab is inserted (`"end"` = at the end / `"adjacent"` = right next to the active tab). Unset and unknown values are both treated as `"end"` (the previous behavior). **The tab restoration at startup is not covered**. See [1.29](#129-insertion-position-of-a-new-tab-new_tab_position) |
| `startup_location` | `Option<String>` | `None` | The location opened at startup (`"restore"` = restore the previous session / `"folder"` = `startup_folder` / `"home"` = the Home screen `home://`). Unset and unknown values are both treated as `"restore"`. See [1.20](#120-where-to-open-at-startup-startup_location--startup_folder) |
| `startup_folder` | `Option<String>` | `None` | The location to open when `startup_location = "folder"`. See [1.20](#120-where-to-open-at-startup-startup_location--startup_folder) |
| `close_tab_focus` | `Option<String>` | `None` | The tab to activate after the active tab is closed (`"right"` = the tab to the right / `"left"` = the tab to the left / `"first"` = the first / `"last"` = the last / `"recent"` = the tab that was active just before). Unset and unknown values are both treated as `"right"` (the previous behavior). See [1.28](#128-where-to-land-after-closing-a-tab-close_tab_focus) |

#### ThemeConfig

| Field | Type | Meaning |
| --- | --- | --- |
| `mode` | `String` | The color mode (`"system"` / `"light"` / `"dark"`) |
| `font_family` | `Option<String>` | The font name. With `None`, the type ramp default face (`Segoe UI Variable Text` / `Small`; an environment without it falls back to `Segoe UI`) |
| `font_size` | `Option<i32>` | The font size (pt). With `None`, the type ramp default (the px size per `TextStyle`). See the [theme specification](../ui/theme.md) |
| `backdrop` | `String` | Whether to apply the translucent backdrop (Mica + Acrylic for popup menus). `"auto"` (default) / `"off"`. #1421 |
| `animations` | `String` | Whether to run the in-app animations (hover fade / tab spinner). `"auto"` (default) / `"off"`. #1421 |
| `alternating_rows` | `bool` | Whether to lay a band on every other row in the details (List) view. Default `false` (opt-in). See [1.24](#124-alternating-row-color-alternating_rows) |
| `alternating_row_light` | `Option<String>` | Overrides the band color in the light theme (`"#RRGGBB"`). `None` is the color derived from the tokens |
| `alternating_row_dark` | `Option<String>` | Overrides the band color in the dark theme. The format is the same as `alternating_row_light` |

For `backdrop` / `animations`, **only `"off"` (case-insensitive) disables the feature**; an empty
string, `"auto"` and any unknown spelling all fall back to automatic detection (the same convention
as `mode`). Even with `"auto"`, the automatic disabling by high contrast, an unsupported OS or the
system animation setting still takes effect. For details see the
[theme specification](../ui/theme.md) (section 2.7).

#### HistoryConfig

| Field | Type | Meaning |
| --- | --- | --- |
| `input_history` | `Vec<String>` | The input history of the address bar |
| `exclude_patterns` | `Vec<String>` | The input history of copy / move with exclusion (`copy-excluding` / `move-excluding`, #1406). The newest is first, with at most 20 entries |
| `drive_last_dirs` | `BTreeMap<String, String>` | The last visited directory of each drive (#1350). The key is a one-character uppercase drive letter (for example `"C"`), and the value is a path in display form (for example `"C:\\Windows"`). `HistoryManager` holds it while running and saves it to the config at exit. See [1.17](#117-default-navigation-behavior-navigation) |
| `cursor_positions` | `BTreeMap<String, SavedCursorPosition>` | The last cursor position of each folder (#1405). The key is `VirtualPath::to_canonical_url()`, and the value is `name` (the name of the row), `index` (the row position) and `scroll_offset` (px). While running, `HistoryManager` holds it as an LRU (at most 256 entries), and **only the entries for the locations of the tabs open at save time are written** (a tab inside an archive is excluded, because its saved path changes to the parent folder). Nothing is output when it is empty. See [1.17](#117-default-navigation-behavior-navigation) |

#### Cloud storage settings

`SharePointConfig` / `OneDriveConfig` / `GoogleDriveConfig` / `DropboxConfig` / `BoxConfig` / `PCloudConfig` hold
the OAuth client information of each service (for pCloud, only enabled / disabled for display).

| Struct | Fields | Notes |
| --- | --- | --- |
| `SharePointConfig` | `client_id` / `tenant_id` / `enabled` | An unset or empty `tenant_id` is `common` (multi-tenant) |
| `OneDriveConfig` | `client_id` / `tenant_id` / `enabled` | The tenant of OneDrive for Business is determined by `[sharepoint].tenant_id` |
| `GoogleDriveConfig` | `client_id` / `client_secret` / `enabled` / `export_document` / `export_spreadsheet` / `export_presentation` / `export_drawing` | Bring-your-own credentials. `client_secret` is read-only, for migration. `export_*` are the export formats, unrelated to authentication (#1885, below) |
| `DropboxConfig` | `client_id` / `enabled` | It has no secret because it is a public client + PKCE. The app key is not bundled, so it is bring-your-own (`client_id` is required, #2821) |
| `BoxConfig` | `client_id` / `client_secret` / `enabled` | Bring-your-own credentials, because it is a confidential client (PKCE is not supported) |
| `PCloudConfig` | `enabled` | It has no credentials, because it works with the embedded public `client_id` and the token flow. Sign-in is "Sign in to pCloud" in the Network menu. [pCloud specification](../filesystem/pcloud.md) |

Dropbox is a public client with the PKCE flow, so it has only `client_id` (the app key) and does not
use `client_secret` (a value written in the past is ignored when loaded).
Google Drive and Box use the bring-your-own credentials method: `client_id` is kept in `config.toml`,
but `client_secret` is stored in a **DPAPI-encrypted file**; it is written to `config.toml` only
while a plain-text value has not yet been moved into DPAPI
(`#[serde(default, skip_serializing_if = "Option::is_none")]`).

How a plaintext `client_secret` left in an old toml is handled is decided by
`resolve_or_migrate_google_drive_secret` / `resolve_or_migrate_box_secret` in `dpapi_secret_store`.

Both return a `SecretResolution { secret, strip_legacy }`; `main.rs` sets `client_secret = None` and
resaves the config only when `strip_legacy` is true.

- **When there is a value already saved in DPAPI**, it wins, and a plaintext left in the toml is
  discarded (`strip_legacy = true`, so the re-save removes the plaintext).
- When **nothing is saved in DPAPI** and there is plaintext, it is written to DPAPI, and removed
  from the toml (re-save) **only once the DPAPI store holds a copy**. If the re-save fails, only a
  `warn` log is written; the value is already in DPAPI, so the leftover plaintext is removed at the
  next launch by the first branch.
- If saving to DPAPI itself fails, the plaintext stays in `config.toml` (it is serialized while
  `Some`), is used for that session and shown in the settings dialog (`load_or_legacy`), is not lost
  by a later save from the settings dialog (`legacy_secret_to_keep`), and the move is retried at the
  next launch.
For the registration procedure see the [Google Drive specification](../filesystem/google_drive.md#30-registering-credentials-bring-your-own-credentials) /
the [Box specification](../filesystem/box.md#30-registering-credentials-bring-your-own-credentials).

`enabled` is a toggle for whether to show that service in the tree root of the left pane, and
`None` (unset) is **treated as disabled = off by default**. The decision is made by the helpers of
`AppConfig` (`sharepoint_enabled()` / `onedrive_enabled()` / `google_drive_enabled()` /
`dropbox_enabled()` / `box_enabled()`), and it is switched from the "Network" > "Services" panel of
the settings dialog ([3.2](#32-responsibilities-of-each-panel)).

> These are the **application registration information** of OAuth; the access tokens that have been
> obtained are not kept in the settings file but are protected separately with DPAPI. For the whole
> picture of authentication see the [authentication / OAuth specification](../auth/oauth.md).

##### Export formats for Google native formats (#1885)

`export_document` / `export_spreadsheet` / `export_presentation` /
`export_drawing` of `[google_drive]` decide the format to convert to when a Google Doc and the like
are **copied somewhere else** (they have no body on Drive, so they cannot be taken out without
converting; #1868 / #1874). The value is **the same spelling as the extension**, so that a person
reading the config can understand it.

| Key | Selectable values (**bold is the default**) |
| --- | --- |
| `export_document` | **`docx`** / `odt` / `rtf` / `pdf` / `txt` / `epub` / `md` |
| `export_spreadsheet` | **`xlsx`** / `ods` / `pdf` / `csv` / `tsv` |
| `export_presentation` | **`pptx`** / `odp` / `pdf` / `txt` |
| `export_drawing` | **`png`** / `pdf` / `jpg` / `svg` |

**Unset and unknown spellings all fall back to the default** (when a spelling is wrong, it is
easier to notice that the setting has no effect than to have a different format silently written;
the same convention as `[icons] mode`). The default is Drive's own download default, so if nothing
is written the output is the same as in #1874. For `csv` / `tsv`, Drive's specification exports
**only the first sheet**.

Apps Script (`json`) and Google Vids (`mp4`, through `files.download`; #3079) have no setting, because Drive returns only one format for
them. For how the selection reaches the exporting side see the
[Google Drive specification 5.3.1](../filesystem/google_drive.md#531-export-open_export-1874).

#### RegisteredFolder

One bookmark. It has `path`, an optional `label`, and `cascade` (bool, default false, omitted on
save when false; #1359: expanded as a hierarchical submenu in the cascade destination menu).
For the details of the data model and the UI see the [bookmarks specification](registered_folders.md).

#### TabDecorationEntry

One entry of the tab color and custom name (#1437). It applies to all the tabs that open the same
`path` ([the "Rename Tab / Tab Color" section of commands.md](commands.md#rename-tab--tab-color)).

| Field | Type | Description |
| --- | --- | --- |
| `path` | `String` | The canonical URL of the location (the same as the key of `folder_views`; matched exactly) |
| `color` | `Option<String>` | The color. `red` / `orange` / `yellow` / `green` / `blue` / `purple` / `gray` (the same palette as tags; case-insensitive). An unknown value is shown as no color, and on save it is written back as it was (it is not deleted until the color of that path is chosen again) |
| `label` | `Option<String>` | The name shown on the tab. Leading and trailing whitespace is dropped, and an empty one means none |

An entry that lacks `path` (or has only whitespace) and an entry with neither `color` nor `label`
are skipped, **that entry only** (`deserialize_tab_decorations`, the same policy as
`registered_folders`). Changes are saved immediately (`LayoutController::persist_tab_decorations`),
and the `save_config` at exit also writes back the in-memory value. Loading the settings (import)
is re-read by `reload_from_config`.

```toml
[[tab_decorations]]
path = "file:///C:/work"
color = "blue"
label = "Work"
```

#### ViewProperties

The view settings per folder and the global default. Both `folder_views` (per folder) and
`view_defaults` (global default) use the same struct, expressing the hierarchy with the same schema.

| Field | Type | Meaning |
| --- | --- | --- |
| `view_mode` | `Option<String>` | The display mode (`"details"` / `"grid"`) |
| `sort_role` | `Option<String>` | The sort key (`"name"` / `"size"` / `"modified"` / `"created"` / `"type"`, and the metadata columns of #1385: `"date_taken"` / `"dimensions"` / `"title"` / `"artist"` / `"album"` / `"pages"`) |
| `sort_descending` | `Option<bool>` | Whether the sort is descending |
| `sort_then` | `Option<Vec<String>>` | The secondary sort keys (#1462). Each element is `"<role>:asc"` / `"<role>:desc"`, in priority order after the primary key |
| `show_hidden` | `Option<bool>` | Whether to show hidden files |
| `visible_columns` | `Option<Vec<String>>` | The columns to show (a list of column names: `"name"` / `"size"` / `"type"` / `"modified"` / `"created"` / `"status"` / `"zone"` / `"tags"` / `"date_taken"` / `"dimensions"` / `"title"` / `"artist"` / `"album"` / `"pages"`) |
| `column_widths` | `Option<BTreeMap<String, i32>>` | Column name -> width (96 DPI logical pixels) |
| `icon_size` | `Option<String>` | The icon size step of the grid (`"medium"` / `"large"` / `"extra-large"`) |
| `group_role` | `Option<String>` | The key of the group display (the same strings as `sort_role` / `"none"`). A metadata key (such as `"date_taken"`) can also be used (#2570) |

Each field is an `Option`, and unspecified leaves it to the upper fallback. The resolution order is
**per folder (`folder_views[canonical_url]`) -> global default (`view_defaults`) ->
hard-coded default**. Search results (`search://`) get no `folder_views` entry; what the user
changes there is held by the tab only (`Tab.search_view`, #3411) and wins over this resolution
while the tab shows the same search. `AppConfig` has resolve / update helpers for each item.

| Use | Methods |
| --- | --- |
| Resolve | `resolved_sort` / `resolved_view_mode` / `resolved_show_hidden` / `resolved_visible_columns` / `resolved_column_widths` / `resolved_icon_size` / `resolved_group_role` |
| Update (partial upsert) | `set_folder_sort` / `set_folder_view_mode` / `set_folder_show_hidden` / `set_folder_visible_columns` / `set_folder_column_widths` / `set_folder_icon_size` / `set_folder_group_role` |
| Apply to a subtree at once | `resolved_view_properties` (snapshot) / `apply_view_properties_to` (replace the whole entry) |
| Return to the default | `clear_folder_view` (deletes the entry; `true` if it was removed) |

- `sort_role` / `view_mode` / `icon_size` and the like are held as **strings** so that the domain layer
  does not depend on the enums of the application / presentation layers, and
  `SortRole::from_config_str` / `IconSize::from_config_str` and the like convert in both directions.
  For an unknown string the conversion side returns `None`, and only that item falls to the
  hard-coded default.
- `sort_then` **does not fall back on its own**. It is taken as a set from the same side (per folder
  or global default) as the level that supplied `sort_role`, and if that side has no keys there are
  no secondary keys. If it fell back independently, a folder that was returned to "name" only would
  still be sorted with the default's secondary keys mixed in.
  Elements that cannot be read (an unknown key, anything other than `asc` / `desc`, the same key as
  the primary or one already seen, and the fourth and later) are discarded by
  `SortSpec::from_config`. When the secondary keys are empty, the key itself is removed on save.
- Only `group_role` has three states: **no key** (fall back to the upper level) / **`"none"`**
  (decided not to group) / **a role name** (group by that key). If "do not group" were expressed by
  deleting the key, then when the global default groups, clearing it for one folder would fall back
  to the upper level and come back, so the sentinel value `GROUP_ROLE_NONE` is written.
  `SortRole::from_config_str` returns `None` for it as unknown, so the resolving side can pass it
  through. The collapsed state is not saved (reopening the folder expands everything).
- Only `column_widths` is a **per-column overlay** (the individual widths are laid over the global
  default column by column), and the other items fall back as "the individual one if there is one,
  otherwise the default".
- The key of `folder_views` is the string of `VirtualPath::to_canonical_url()`. `#[serde(flatten)]`
  is not used because `toml::Value::try_into` (the route of `ConfigRepository::load`) drops fields
  with it, and the data is held as "key -> nested table" in a `BTreeMap` (the key order is stable and
  the TOML diff is kept small).
- While `set_folder_*` upserts only the specified item and keeps the other fields,
  `apply_view_properties_to` replaces the whole entry (in a subtree-wide application, so that an item
  unset = `None` in the starting folder is also made `None` in the descendants, bringing them to the
  same upper fallback).
- `clear_folder_view` **deletes the whole entry** of one folder ([the "Reset View Settings for This Folder" section of commands.md](commands.md#reset-view-settings-for-this-folder)).
  It does not write `None` back item by item because the sentinel `"none"` of `group_role` is a
  state different from "no key", and leaving the key would not return it to the global default. An
  empty `folder_views` is collapsed to `None` — unlike `pinned_folders`, "not yet seeded" and
  "cleared completely" are not distinguished (an unregistered folder just falls to `view_defaults`
  and there is nothing to re-seed), so there is no point in leaving an empty table written.

#### pinned_folders

The list of paths shown in the Pinned section of the left pane. It is managed separately and
independently of the bookmarks (`registered_folders`), and is not linked to Explorer's Quick Access.
Because it is held as canonical URL strings of `VirtualPath`, cloud paths (`gdrive://` and the like)
can also be pinned.

- `None` (the key does not exist) is the state "never initialized", and on the first launch the
  default set (Desktop / Downloads / Documents) is seeded.
- `Some([])` (an empty list) is the state in which the user removed every pin, and it is not seeded
  again (to distinguish the two, `Some([])` is written even when empty).
- A pin has no label (the display name is resolved from the path), so it is saved as a single string
  array `pinned_folders = ["...", "..."]`. Loading also accepts the old form (an array of tables
  `{ path = ... }`).

### 1.3 Initial determination of zip_filename_encoding

The ZIP specification does not define the file name encoding when the UTF-8 flag is not set, and it
depends on the locale of the OS that created the archive (for example CP932 on Japanese Windows).
Referring to the viewer's execution environment (`CP_ACP`) every time would make it implicitly
dependent on the locale, so it is kept explicitly as a setting.

At the first launch, when `zip_filename_encoding` is `None`, `src/main.rs` obtains the system's ANSI
code page (`GetACP()`), writes it to this field, and saves it to the settings file. From then on
the saved value is used. Examples: `932` (CP932/Shift-JIS), `1252` (Windows-1252), `65001` (UTF-8).

This value is used by **both browsing (the listing when an archive is opened as `archive://`) and
extraction ([the Extract section of commands.md](commands.md#extract))**. If it were given to only one of
them, the names shown in the listing and the file names that are extracted would disagree for the
same archive (#1283).

What is handed out is **not a single value but a single resolver** (#1502). `main.rs` creates one
`ArchiveEncoding` (`src/application/archive_encoding.rs`) and passes the same `Arc` to the three
parties: the browsing side `ZipArchiveProvider::new(encoding)`, the extraction side
`LocalFileSystem::with_zip_encoding(encoding)`, and the specification UI. Both sides receive the
physical path of the target archive on each call and look up this one place by that path, so the
answers always agree.

This setting is **the default when there is no override**. An override for a single archive can be
set from [the "Pick Archive File Name Encoding" section of commands.md](commands.md#pick-archive-file-name-encoding), and it
lasts only for the session and is not left in this file.

**When a format declares its own default, that takes priority over this setting** (#1633). The
priority order is **per-archive override -> the format's default -> this setting**
(`ArchiveEncoding::code_page_for_format`). At present only LZH declares one, CP932
(`LZH_DEFAULT_CODE_PAGE`). The LZH header has nothing that corresponds to ZIP's UTF-8 flag, and the
archives that actually exist are almost all made by tools from Japanese-speaking regions, so CP932
applies even when the viewer's ACP is 1252. ZIP is made by tools all over the world, so it does not
declare one and simply uses this setting as its default.

### 1.4 Update check (update_check)

At startup the latest release on GitHub Releases is checked, and if there is a new version the user
is told with a toast (#803). It is **notification and guidance only**; no download or self-update is
performed.

| Field | Type | Meaning |
| --- | --- | --- |
| `enabled` | `Option<bool>` | Whether to perform the check. **Unset is enabled** (on by default). `false` stops it completely, and no communication is made either |
| `last_checked` | `Option<String>` | The time of the last check that was **attempted** (RFC 3339). Rewritten by the app |

```toml
[update_check]
enabled = true
last_checked = "2026-07-29T09:00:00+00:00"
```

**Destination and timing**

| Item | Content |
| --- | --- |
| Destination | `https://api.github.com/repos/kodamanaoki/nextfiler/releases/latest` (this one only) |
| Authentication | Not needed (the anonymous API of a public repository). Only `User-Agent: nextfiler/<version>` and `Accept` are sent, and no information that identifies the user is sent |
| Timing | At app startup. No query is made if less than 24 hours have passed since the previous check |
| Execution thread | A background thread (HTTP is not called on the UI thread). The timeout is 10 seconds |

- `last_checked` is the time of the "attempt", not of success, and it is saved **before the query**.
  Even if the query fails because of being offline or a rate limit, it is not retried at every
  launch.
- A failure (offline, rate limit, not yet released) is only left in the log and is not notified.
  Startup does not become slow and no error appears.
- A toast is shown only when there is a new version, and clicking it opens the release page in the
  default browser ([ToastNotification specification](../ui/toast_notification.md)).
- The version comparison covers only tags that have all three components `major.minor.patch`.
  Shortened tags (`v1` / `v1.2`), prerelease tags (containing `-`) and tags that cannot be
  interpreted are all treated as "no new version" (padding the missing components with 0 would guide
  the user to a wrong release every time a tagging mistake is made).

Implementation: `src/domain/update_check.rs` (comparison), `src/application/update_check_service.rs`
(rate limiting and judgment), `src/infrastructure/github_release_source.rs` (HTTP), and
`src/main.rs` (started at startup).

### 1.5 Jump list (jump_list)

Two categories, "Pinned" and "Recent locations", are put on the jump list that appears when the
taskbar button is right-clicked (#799). Clicking an item launches NextFiler with an argument that
opens that folder, and if it is already running, the folder is opened as a new tab of the existing
window through the single-instance IPC (#487).

| Field | Type | Meaning |
| --- | --- | --- |
| `recent_enabled` | `Option<bool>` | Whether to put "Recent locations" on the list. **Unset is enabled** (on by default). With `false`, the visit history is not put on it |

```toml
[jump_list]
recent_enabled = false
```

- **"Pinned" is not affected by `recent_enabled`.** It is a place the user explicitly registered, not
  a record of visits.
- When it is changed to `recent_enabled = false`, the "Recent" entries already on the jump list also
  disappear when it is republished upon reflecting the settings change (or restarting the app). The
  jump list is persisted under the user profile and remains after NextFiler exits, so the meaning of
  the setting includes that they disappear.
- What is put on it is **the same set as the places that can be pinned** (`is_real_location`). The
  section headings of the tree (`pinned://` / `drives://` / `cloud://` / `sync://` / `wsl://`) and
  the shell namespace (the Recycle Bin and so on) are not put on it.
- The upper limit of each category is 10 entries. The number actually displayed follows the Windows
  setting ("Number of recent items to display in Jump Lists"), and the overflow is not displayed.
  Turning that setting off **makes the custom categories disappear altogether** (the app cannot
  control this).
- If the user deletes an item of the jump list by themselves, that location is not put on it
  afterwards (the content of `GetRemovedDestinations` is excluded every time; if the exclusion is
  neglected, the registration of the whole category fails).
- The argument of an item is the **native notation** (`C:\Users\foo`) for a local / UNC path that
  actually exists, and the canonical URL (`gdrive://...`) for clouds, archives and cloud pseudo
  roots that have no native notation. The `file:///C:/...` form is not used.

Implementation: `src/domain/jump_list.rs` (the item model and the exclusion of deleted items),
`src/application/jump_list.rs` (assembling the categories),
`src/infrastructure/jump_list.rs` (registration with `ICustomDestinationList`), and
`src/presentation/windows/window_state/jump_list_controller.rs` (the starting point of updates).

### 1.6 Viewer (viewer)

With the `V` key, the focused file is opened in a "view-only app" (#855). It is a slot independent of
`X` (Execute), which follows the Windows association, and of `E` (Edit), which uses the edit verb.
It **has a dispatch by extension pattern** (#1384), and when no row matches, it falls to the single
registration (`command`).

| Field | Type | Meaning |
| --- | --- | --- |
| `command` | `Option<String>` | The **prefix** of the command line that launches the viewer. Unset or whitespace only means "not registered". It is also the fallback when none of the `rules` match |
| `rules` | `Option<Vec<LaunchRuleConfig>>` | The dispatch by extension pattern (#1384). The **order of `[[viewer.rules]]` is the evaluation order**. Unset means "no dispatch" = the behavior before #1384 |

`LaunchRuleConfig` (one element of `[[viewer.rules]]`; **the same type** as `[[open_rules]]`):

| Field | Type | Meaning |
| --- | --- | --- |
| `patterns` | `Option<String>` | The file name pattern of the target. A mask (a form containing `*` / `?`) can list several, separated by `;` |
| `command` | `Option<String>` | The **first** prefix used when this row matches. It is written the same way as `[viewer] command` |
| `commands` | `Option<Vec<String>>` | The **second and later** prefixes (#1919). They follow `command`. A row that has two or more in total shows a selection menu when opening. Unset and an empty array mean the same (the key itself disappears on write) |

```toml
[viewer]
command = '"C:\Program Files\Notepad++\notepad++.exe" -multiInst'

[[viewer.rules]]
patterns = "*.log;*.txt"
command = '"C:\tools\largefileviewer.exe" -readonly'

[[viewer.rules]]
patterns = "*.bin;*.dat"
command = '"C:\tools\hexedit.exe"'
# If a second or later one is written, pressing `V` shows a menu asking which one to open with (#1919).
commands = ['"C:\tools\binviewer.exe"']
```

- The **resolution order** is "look at `rules` from the top and take the first row that matches ->
  `command`". The decision is held by `ViewerDispatch` (`src/application/viewer_rules.rs`) alone, and
  the config side only carries the raw values.
- **If the matched row has two or more prefixes, a selection menu appears at run time** (#1919). The
  order is exactly `command` -> `commands`, and this becomes the order of the menu. It has **exactly
  the same meaning** as on the `X` / Enter side ([1.23](#123-dispatching-the-apps-to-open-with-open_rules)) — even
  though the containers are separate, the way a row is read is one, so there is no difference such
  as a second entry added in the shared edit dialog taking effect on only one of them. The fallback
  (`[viewer] command`) can hold only one, so the menu never appears when no row matched.
- **The way the pattern is read is the same as the quick filter (`/`)** (`NameMatcher`). If it is
  written as `m/.../`, it is a regular expression (#1444; partial match by default, case-insensitive,
  and case can be distinguished with `(?-i)`); otherwise, if it contains `*` / `?`, it is a mask
  against the **whole** file name, and multiple masks separated by `;` are combined with OR. If it
  is neither, it is a **partial match exactly as written**. If only this place read it differently,
  the same `img[0-9]?.txt` would have different meanings in filtering and in dispatch.
  - Therefore writing `log` also hits `catalog.txt` — if you want it to apply only to the extension,
    use `*.log`.
  - **`;` also works as a separator only for a mask.** `"log;txt"` is not "`log` or `txt`" but a
    partial match of the sequence `log;txt`, which effectively hits no file (the quick filter would
    show 0 results and one would notice, but the dispatch silently falls to the fallback).
- **A row that lacks `patterns` or `command` is dropped by `AppConfig::viewer_rules()`** (it is not
  removed from the config). The settings dialog can save a registration that is half typed as it is,
  so the judgment is gathered in one place on the reading side (the same policy as `user_commands`).
- The value is not **only** the path of the executable but the prefix of the command line. At launch
  this string is placed at the head as it is, and the **quoted path of the target file** is added at
  the end. Therefore a registration with arguments passes as it is, while the quoting on the prefix
  side is the user's responsibility (enclose an executable whose path contains spaces in `"` yourself).
  When the prefix launches `wt` / `wt.exe`, every `;` in the added paths is passed as `\;` (#3243, the
  same rule as [user commands](user_commands.md#53-environment-variables-and-quoting)); a `;` in the
  prefix is left as it is.
  When the file is chosen with "Browse..." under "External apps > Viewer" in the settings dialog, it
  is enclosed automatically if necessary. **This convention is the same for every row of `rules`**
  (the implementation is in the one place `executable_prefix`).
- Emptying the input field in the settings dialog saves `command = ""`, and deleting all the
  dispatch rows saves `rules = []` (because deleting the key itself would leave the old value).
  An empty string or whitespace only is folded to "not registered" by `AppConfig::viewer_command()`.
- Launching calls `CreateProcessW` directly. `ShellExecuteW` may return a success value even when it
  cannot launch anything, and a typo in the registration could not be returned to the user.
- When it does not launch (not registered, a folder, non-local, no matching row, command line length
  exceeded), instead of doing nothing it tells the reason with a toast. **The wording differs for each
  reason** — the place to go to fix it is different, so folding them would give guidance that does
  not match the facts. For details see [the "Open in Viewer" section of the command specification](commands.md#open-in-viewer).

#### Why the container of the dispatch is `[viewer]` (#1384 / #1358)

The `X` / Enter side also has a table of the same kind, "apps to open by file name pattern"
([1.23](#123-dispatching-the-apps-to-open-with-open_rules)), but **the place that decides where `V` opens is this
one place**. Adding "another table that `V` also refers to" to a structure in which `[viewer]` (`V`)
and `[editor]` (`E`) are already separated per command would make both the user and the code think
every time about which one wins. What #1358 handles is the `X` / Enter side and the filtering of
`user_commands`, and what is shared is not the container but **the rule type (`LaunchRuleConfig`),
the matcher (`NameMatcher`) and the way the table is read (`LaunchRules`)**.

That is why `Viewer` is not left in the type name, and the keys serde sees (`patterns` / `command`)
remain as in #1384.

Implementation: `src/application/launch_rules.rs` (the dispatch table; shared with `[[open_rules]]`),
`src/application/viewer_rules.rs` (the two-stage structure specific to `V` — table -> `[viewer] command`),
`src/infrastructure/external_app_launch.rs` (assembling the command line and launching; shared with the editor),
`src/presentation/windows/window_state/file_execute_controller.rs` (judging the target and the refusal conditions),
`src/presentation/dialogs/settings_dialog/category/panel_viewer.rs` (the settings UI), and
`src/presentation/dialogs/launch_rule_edit_dialog.rs` (editing one dispatch row; shared with `[[open_rules]]`).

### 1.7 User-defined external commands (user_commands)

The registration of user commands (#867). The **order of the array is the order of the launcher**,
and it is edited in "External apps > User commands" of the settings dialog. This section is the
reference of the keys and of how `config.toml` is read; what each key does — where a registration is
listed, the macros, how it launches and when it does not — is specified in the
[user command specification](user_commands.md).

| Field | Type | Meaning |
| --- | --- | --- |
| `name` | `Option<String>` | The display name shown in the launcher. A registration with it blank is not listed |
| `alias` | `Option<String>` | An English word name for naming the command from the command palette, `[keybindings]` and the other binding tables (#1344). Unset means launcher and right-click menus only. See [user_commands.md §4](user_commands.md#4-aliases-1344) |
| `program` | `Option<String>` | The path of the executable, or a name on PATH. Exactly one of this and `steps` (#1536); a registration with both empty or both present is not listed |
| `args` | `Option<String>` | The argument template (macros and `%NAME%` environment variables, [user_commands.md §5](user_commands.md#5-the-argument-template)). Unset or blank means "no arguments" |
| `working_dir` | `Option<String>` | The template of the working directory (macros and environment variables can be used). Unset or blank is the same as NextFiler's |
| `patterns` | `Option<String>` | The file name pattern of the targets for which this registration is listed (#1358). Unset or blank means always listed. It is written the same way as `patterns` of `[[viewer.rules]]` |
| `when` | `Option<String>` | The condition of the targets for which this registration is listed (#1736). The search token grammar of `ItemCondition` (`type:image` / `size:>1MB` / `attr:hidden` / `after:` and so on). A separate field from `patterns`, combined with AND. Unset or blank means always listed |
| `context_menus` | `Option<Vec<String>>` | The right-click menus in which this registration is listed (#1440 / #1735 / #1734). `"item"` (on an item of the list) / `"background"` (the blank area of the list) / `"tree"` (the folder tree) / `"tab"` (a tab). Unset or an empty array means launcher only |
| `per_item` | `Option<bool>` | Launch once for each checked item (#1345). Unset or `false` launches only once |
| `steps` | `Option<Vec<String>>` | A sequence of built-in command names to run in order instead of an external program (#1536). Exactly one of this and `program`. See [user_commands.md §8](user_commands.md#8-sequences-of-built-in-commands-1536) |

```toml
[[user_commands]]
name = "Diff"
alias = "win-merge"
program = 'C:\Program Files\WinMerge\WinMergeU.exe'
args = "$D $O"

[[user_commands]]
name = "Open image"
program = 'C:\tools\imageviewer.exe'
args = "$F"
patterns = "*.png;*.jpg"
context_menus = ["item"]

[[user_commands]]
name = "Convert small images only"
program = 'C:\tools\convert.exe'
args = "$F"
when = "type:image size:<10MB"
```

How the keys are read:

- **NextFiler does all the quoting.** Both the executable and the paths inserted by macros are
  enclosed as one argument, so there is no need to enclose them yourself like `args = '"$F"'`
  (doing so causes double quoting). The convention differs from the viewer
  ([1.6](#16-viewer-viewer)), which is "one prefix, quoting is the user's responsibility".
- A registration without a display name, and a registration that does not have exactly one of an
  executable and `steps` (`is_runnable`), are dropped by `AppConfig::user_commands()` (the settings
  dialog writes the registrations back as they are, a half-typed one included, so the judgment is
  gathered in one place on the reading side).
- Deleting everything in the settings dialog saves `user_commands = []` (because deleting the key
  itself would leave the old value).
- An `alias` whose word form is outside the convention, one that collides with a built-in command
  or an earlier registration, or one on a registration beyond the 64th runnable one, is not adopted
  and falls to `log::warn!` (the edit dialog refuses it with the reason when OK is pressed). The
  registration itself stays usable from the launcher.
- The spellings of `context_menus` ignore case and leading/trailing whitespace. **An unknown
  spelling drops only that one entry, and the parsing of the settings does not fail** — if it were
  made a `Vec<ContextMenuScope>` and left to serde to judge, a single misspelling would drop the
  whole `config.toml` to the default and erase the original at the next save
  ([backup before saving](#backup-before-saving-configtomlbak)).
- A `patterns` that cannot be read (whitespace only) is treated as **no narrowing**, so a typo does
  not make the registration vanish from everywhere with no clue left.
- `when` is parsed with `ItemCondition::parse_for_listing` when the menu is built, not when the
  settings are read, so a mistyped `when` does not fail the whole `config.toml`. `content:` /
  `empty:` / `tag:` / `in:` / `exclude:` cannot be judged at listing time and are dropped; when
  nothing is left, it is treated as no narrowing.
- `[user_command] confirm_threshold` ([1.27](#127-settings-for-user-commands-as-a-whole-user_command))
  is a separate section because `[[user_commands]]` is an array with no place for a value that
  applies to every registration.

Implementation: see [user_commands.md §10](user_commands.md#10-implementation-files).

---

### 1.8 File list coloring (file_colors)

The text color of the **name** in the list is changed per extension group, and items with the hidden
attribute are shown in a faded color (#865). In addition, a file name built to disguise itself is
shown with the highest priority in a warning color (#1372). The color of the name reaches only the
name; the Size, Type and Created columns stay in the default color (for details see "Drawing" in
the [ListView specification](../ui/listview.md#9-drawing)). **Only the Modified column** is on a separate axis
and can change its color per band of the time elapsed since the last modification (#1416; off by
default). A settings file with no such section is treated as the default (coloring with the built-in
palette, hidden items faded, disguised names in the warning color, and no coloring by elapsed time).

| Field | Type | Meaning |
| --- | --- | --- |
| `enabled` | `Option<bool>` | Whether to color per extension group. Unset is **enabled** |
| `dim_hidden` | `Option<bool>` | Whether to fade items with the hidden attribute (`FILE_ATTRIBUTE_HIDDEN`). Unset is **enabled** |
| `light` | `Option<BTreeMap<String, String>>` | Color overrides in the light theme. "Group name -> `"#RRGGBB"`" |
| `dark` | `Option<BTreeMap<String, String>>` | Color overrides in the dark theme. The format is the same as `light` |
| `warn_suspicious_names` | `Option<bool>` | Whether to show disguised names (#1372) in the warning color. Unset is **enabled** |
| `suspicious_light` | `Option<String>` | Overrides the warning color in the light theme (`"#RRGGBB"`). `None` is the built-in default |
| `suspicious_dark` | `Option<String>` | Overrides the warning color in the dark theme. The format is the same as `suspicious_light` |
| `age_colors` | `Option<bool>` | Whether to color the modification time per band of elapsed time (#1416). Unset is **disabled** (opt-in) |
| `age_light` | `Option<BTreeMap<String, String>>` | Overrides of the band colors in the light theme. "Band name -> `"#RRGGBB"`" |
| `age_dark` | `Option<BTreeMap<String, String>>` | Overrides of the band colors in the dark theme. The format is the same as `age_light` |
| `created_age_colors` | `Option<bool>` | Whether to also color the **Created column** by elapsed time (#1438). Unset is **disabled** (opt-in). The color table, `age_light` / `age_dark`, is shared with the Modified column |
| `attribute_colors` | `Option<bool>` | Whether to color names by attribute (#1438). Unset is **disabled** (opt-in) |
| `attribute_rules` | `Option<Vec<AttributeRuleConfig>>` | The rules of the attribute coloring (#1438). The **order of `[[file_colors.attribute_rules]]` is the evaluation order**. Writing it replaces the built-in default as a whole |

`AttributeRuleConfig` has three fields: `attr` (the attribute name) / `light` / `dark` (`"#RRGGBB"`).

```toml
[file_colors]
enabled = true
dim_hidden = true
warn_suspicious_names = true
suspicious_light = "#A3006E"
suspicious_dark  = "#FF82D1"
age_colors = true
created_age_colors = true
attribute_colors = true

[file_colors.light]
executable = "#B3261E"
archive = "#7A3E9D"

[file_colors.age_light]
day = "#C43E00"
older = "#5B6270"

[[file_colors.attribute_rules]]
attr = "readonly"
light = "#467800"
dark = "#A5D364"
```

- The group names are **spelled the same** as the `type=` filter of search (`executable` / `archive` /
  `image` / `video` / `audio` / `document`). The correspondence between extensions and groups is held
  as a single definition by `FileTypeGroup` in `domain/file_type_group.rs`, and search and coloring
  share it (with the table in two places, updating only one would silently make them disagree).
  `folder` / `file` are pseudo groups for search only, which have no extension, so a color cannot
  be specified for them.
- Only the groups written replace the built-in default. **An item that cannot be interpreted drops
  only that one line** (an unknown group name, an unreadable color). If an enum or a color were held
  as a type, an error in a single value would make the deserialization of the whole `AppConfig` fail,
  and `ConfigRepository::load` would return the settings wholesale to the default, so strings are held
  here (the same reason as `last_compress_format`).
- The default colors meet a contrast of at least the WCAG 2.1 body-text standard (4.5:1) against the
  background of each of light and dark. The unit test `default_colors_are_readable_on_both_themes` is
  the gate, and `config_example_documents_the_current_defaults` also detects any disagreement with
  the default values listed in `config.toml.example`.
- **While the high contrast display is in effect, regardless of this setting, none of coloring,
  fading, coloring by elapsed time or coloring by attribute is done** (the same judgment as #905: the
  system does not mix unexpected colors into a color scheme whose contrast it wants to guarantee).
- `enabled` / `dim_hidden` / `warn_suspicious_names` / `age_colors` / `created_age_colors` /
  `attribute_colors` take effect **independently of each other**.
  Even if the coloring is turned off, the fading of hidden files and the warning for disguised names
  remain. The warning is not made subordinate to the decoration's ON/OFF because it is not a matter
  of visual preference but **a display to prevent mistaken execution**. The coloring by elapsed time
  is independent for a different reason: it differs in **the column the color is applied to** (the
  Name column / the Modified column / the Created column). The coloring by attribute is applied to the
  same column, the Name column, but it is still made independent — the extension coloring is a
  decoration preference that "expresses the kind by color", whereas the attribute color is a display
  of the state "this item needs care in handling", which has the same standing as `dim_hidden`.
- The reflection rides on the theme re-application (`LayoutController::apply_theme_all`). Both a theme
  change and a settings change pass through here, so one place is enough for the hook that recomputes
  the color table. The list model shares the color table through an `Arc`, so the model does not have
  to be rebuilt when a color changes.

#### Warning for disguised names (#1372)

A name that hits any of the following three is regarded as "a name built to disguise itself", and
is drawn in the warning color, **overriding the extension group color**. The judgment is completed by
scanning the name string alone, without any query to the file system.

| Rule | Content | Example (picked up) | Example (not picked up) |
| --- | --- | --- | --- |
| Bidirectional control characters | Contains a Unicode Bidi_Control character (U+061C / U+200E / U+200F / U+202A-U+202E / U+2066-U+2069) | `photo<RLO>gnp.exe` | — |
| Padding before the extension | **4 or more** whitespace characters in a row immediately before the final extension (all Unicode White_Space, including the full-width space and NBSP) | `document.txt          .exe` | `my file .txt` |
| Double extension | The final extension is in `RISKY_FINAL_EXTENSIONS` (below), and the one right before it is a **known extension that is not a dangerous extension** | `invoice.pdf.exe` / `invoice.pdf.lnk` / `請求書.pdf.js` | `setup.v1.exe` / `data.tar.gz` / `installer.msi.exe` |

- The two extension-derived rules are applied **to files only** (what follows the `.` of a folder
  does not express the kind of its contents — the same judgment as the coloring per extension
  excluding `is_dir`). Only the bidirectional control characters are also judged for folder names.
  `..` (`ParentDir`) is not made the target of any rule.
- **Leave no gap between the two extension rules.** Whitespace before and after an extension is
  dropped before matching, so `invoice.pdf .exe` (one space = below the padding threshold) is also
  picked up as a double extension. If it were not dropped, the inner part would become `"pdf "` and
  would not hit the table, and **just adding one space to `invoice.pdf.exe` would slip past both
  rules** (self-review high). For the same reason, the convention "a leading dot is not an extension"
  is not applied to the inner extension (`.pdf.exe` is not a legitimate name).
- **Keep the rules deliberately narrow.** If false positives are produced, users start to ignore the
  warning color, and files that are really dangerous get buried. The inner extension of a double
  extension is limited to known ones so as not to pick up names with a version number such as
  `setup.v1.exe`.

##### The table of dangerous extensions (`RISKY_FINAL_EXTENSIONS`)

The extensions regarded as dangerous when they come on the **outside** of a double extension are
held by `suspicious_name.rs` **separately from** `FileTypeGroup::Executable`.

- There are two **reasons for not riding on `Executable`**. (1) That is a group for appearance, for
  coloring and `type=` search, and it does not hold things like `lnk` / `js` / `hta` / `url`, which
  "are executed but that we do not want to show as executables as a file kind", so it **misses
  `invoice.pdf.lnk` / `請求書.pdf.js`, the most common trick, altogether**. (2) The moment someone
  removes a word from `Executable` for the sake of coloring, the security rule narrows silently.
- The price of splitting the tables (not following when a word is added to `Executable`) is gated by
  `risky_extensions_cover_every_executable_group_extension`, which fails when the inclusion breaks.
- The criterion for inclusion is something that "is executed when double-clicked on Windows, and has
  no legitimate use in the spelling `<harmless extension>.<this>`". **Extensions that are executed
  depending on the association, such as `py` / `sh`, are not included** — whether an association
  exists cannot be known from the name, and false positives would certainly increase more than
  mistaken executions.
- **Launch formats that do not look like executables are easy to miss.** In addition to shortcuts
  (`lnk` / `url` / `scf`) and scripts (`js` / `jse` / `wsh` / `hta`), ClickOnce's `application` (the
  deployment manifest) and `appref-ms` (the file for launching an installed app) are included. The
  latter two were found missing in the review of PR#1986; they are a type that meets the criterion
  but is easy to overlook because "the extension does not look like an executable". When adding a word
  to the table, **go over this type first**, not only the words associated with `.exe`.
- `js` / `jse` are included. A warning color appears in source trees where the generated output has
  names like `bundle.html.js`, but it was judged that the loss of missing `invoice.pdf.js` is larger
  (the price of a false positive is only that the name turns magenta, and it hinders no operation.
  If it bothers you, it can be turned off with `warn_suspicious_names = false`).
- **The default color is magenta-based, not orange.** The source (As/R) and the Issue named orange,
  but in this app `video` (hue about 32 degrees) and `executable` (about 3 degrees) already occupy
  orange to red, and placing the warning color between them would make it **indistinguishable from
  executables, which are the most likely subject of a warning**. The most crowded part of the hue
  circle is between `executable` (about 3 degrees) and `archive` (about 278 degrees), and the position
  that bisects it gives the largest margin that can be taken (about 42 degrees). The light `#A3006E`
  and the dark `#FF82D1` both aim at that bisecting point. The unit test
  `warning_color_is_distinct_from_every_group_color` guards a hue difference of **40 degrees or more**
  from every group as its gate, and `default_colors_are_readable_on_both_themes` guards the 4.5:1
  contrast with the background.
  - If the dark side were simply made "the light color brightened" (`#FF8AC8`), it would be in a
    state where **R and G are the same and only B differs** from the dark color `#FF8A80` of
    `executable`, and the combination that most needs to be told apart (a disguised name versus a
    plain executable) would become the closest (36.5 degrees). When the gate was 25 degrees at first,
    this passed through (self-review medium), so at the same time as moving the colors apart, the gate
    was also tightened to just below the measured upper limit.
- **The priority is resolved inside one `RowDecorator`, not by the order of the decorators.** The
  warning and the extension color compete for the same `ItemRoles::text_color`, so if they were split
  into separate decorators, the invariant "the warning comes later" would be buried in the order of
  `RowDecorators::into_vec`, and the moment the order is changed the warning would silently vanish.
- When the warning color is a spelling that cannot be read, **it falls back to the default color and
  the warning itself continues to be shown** (to avoid a safety feature going silent because of a
  mistake in the settings). It is not shown during high contrast, the same as the coloring.
#### Visualizing bidirectional control characters (#1987)

Of the three rules, **only the bidirectional control characters** are not sufficiently handled by
adding a color. A color only conveys "this name is suspicious", and **the deception itself remains on
the screen** — the real name `photo\u{202E}gnp.exe` is displayed as `photoexe.png` with the warning
color still applied (confirmed in the in-app verification of PR#1986). So `display_safe`
(`suspicious_name.rs`) expands the control characters into the spelling `<U+202E>`, and applies this
**only immediately before drawing**.

- **Visualization, not removal.** Dropping them would silently make the displayed name and the real
  name disagree, and a user who typed in exactly what is seen would look for a file that does not
  exist. What is hidden is shown as hidden.
- **The spelling is unified to the code point.** In Unicode's standard abbreviations, `U+202C` is
  **`PDF`** (Pop Directional Formatting), so with the `<RLO>` form the list would show
  `photo<PDF>gnp.exe`. A display that conveys the disguise of an extension would itself pose as
  another extension, so it is not adopted
  (`display_safe_does_not_spell_a_control_as_a_file_extension`).
- **`ItemRoles::name` is not rewritten.** It doubles as the original for inline rename
  (`state.inline.original`), the matching target of the quick filter, and the material for the D&D
  judgment, and if the sanitizing were lifted up there, **the moment a name opened with F2 is
  confirmed as it is, the file would get the different name `photo<U+202E>gnp.exe`**.
  `roles_keep_the_real_name_even_when_it_carries_bidi_controls` (`item_model.rs`) and
  `filter_matches_the_real_name_not_the_displayed_spelling` are the gates.
- **It is not built uniformly into `text_draw::draw_text`.** That shared wrapper is also passed by the
  **body** of the preview pane (= the content of the file), so a legitimate right-to-left document
  would become a clump scattered with `<U+202B>`. Besides, there are other places that call
  `DrawTextW` directly, and those are not a merge point. The places through which a name reaches the
  screen are counted and explicitly passed.

| Surface | Where it passes |
| --- | --- |
| List (details / grid) and tree | `item_list_view::display_name` (`draw_name_text` / the grid label / `cell_text(NAME)`) |
| Auto-fit of column widths | Measures the same spelling via `effective_cell_text` |
| Group headings | `item_list_view::group_header_text` (the label of a kind group is the extension itself) |
| Type (the kind text, which embeds the extension) | `item_model::file_item_roles` for the list's Type column, the info chip and the MSAA/UIA description (all read `ItemRoles::type_text`); `PreviewController::type_text` for the details tab (#2946). Sorting by type compares `ext_lower`, which keeps the real extension |
| Names for assistive technology (MSAA / UIA) | `accessible::get_accName` / `uia::row` / `uia::cell` (all three use the same spelling as the screen) |
| Breadcrumbs and their flyouts | `breadcrumb::segment_label` / `flyout_children` / `apply_tag_labels` / `address_bar_view` (re-applying the display name of the Shell) / `segments_from_chain` (the share name below its server, #3060) |
| Tab | `Tab::get_name` |
| Cards of the Home screen (recent files, drives) | `home_view::renderer::draw_text` (the only outlet that puts text on this screen) |
| Info chip | `info_tip::build_content` |
| Heading of the preview | `preview_controller::safe_title` (the body is **not** passed) |
| Overwrite confirmation / delete confirmation / transfer confirmation | `heading_text` / `section_title` / `display_items` / `transfer_confirm_text` |

**The Home screen is more dangerous than the list.** A card goes straight to the Shell's execution
route with one click, as `ActivatedCard { is_file: true }`, yet the warning color of #1372 rides only
on the `RowDecorator` of the list. `HomeCard::title` itself must not be rewritten, for the same kind
of reason as `ItemRoles::name`: it is used as `ActivatedCard::name` for the extension judgment of the
file's execution route.

**The transfer confirmation breaks not only the name but also the destination.** `fl!` does not
enclose inserted values in FSI/PDI because of `set_use_isolating(false)` (`i18n.rs`), so a `U+202E`
remaining in the name **reverses the following `dest` sequence as well**. The result is a sentence in
which both the name and the destination are false: "Move `photoexe.png` to `...\pmeT\`?"

##### Surfaces not yet passed

The table above is not all of them. Auxiliary displays that show a name but **do not decide
execution or deletion** have not been handled this time:

- The current item of the progress dialog (`file_progress_dialog.rs`) and the "Name" column of the
  transfer report (`transfer_report_controller.rs`)
- The caption of the properties dialog (`property_dialog.rs`)
- The archive name shown by the archive password input and the character encoding selection
  (`archive_password_dialog.rs` / `archive_encoding_controller.rs`)
- The lists of the file type summary, the folder comparison and the sync preview

Rather than going around pasting it one by one, it is more sensible to **count the messages
themselves that insert a name into `fl!`**. As long as `set_use_isolating(false)` holds, any message
that inserts a name causes the same "reversing continues to the rest of the sentence", so whether to
paste `display_safe` individually or to separate only the name argument on the `fl!` side is a
design decision. This is left to a separate Issue.

- **Always align the drawing side and the measuring side.** The width of the Name column is decided
  by measuring the strings gathered by `effective_cell_text` (all columns are always auto-fit
  since #1829). If only one side is sanitized, the column width is insufficient for the spelling that has
  widened by the expansion, and **the real extension at the end is eaten by `DT_END_ELLIPSIS`**.
  `the_width_measured_matches_the_name_drawn` is the gate.
- **Do not apply it to the surfaces that edit.** The inline rename with F2, the batch rename, the
  address bar (`Omnibar` in the code) put the real name into `EDIT`. The icon resolution of the overwrite
  confirmation (`SectionSpec::name` -> `SHGetFileInfoW`) also passes the real name as it is.

#### Coloring by elapsed time (#1416)

The text color of the **Modified column** is changed by the time elapsed since the last modification.
The newer, the warmer; the older, the cooler (One Commander's hot/cold).

| Band (config key) | Elapsed time | Light default | Dark default |
| --- | --- | --- | --- |
| `day` | Within 24 hours | `#C43E00` | `#FF9E6B` |
| `week` | Within 7 days | `#8A6A00` | `#E0C060` |
| `month` | Within 30 days | `#1A6E5E` | `#66D6BC` |
| `older` | Older than that | `#5B6270` | `#A8B0BE` |

- **Only this one is disabled by default** (opt-in). The extension color attaches only to the
  matching kinds and the warning only to rare names, but the elapsed time **always applies to exactly
  one band for every row**, so enabling it by default would change the appearance of every row of the
  list.
- **The band boundaries (24 hours / 7 days / 30 days) are not made a setting.** If the number and the
  boundaries of the bands were made variable, the premise that "the default colors and the bands
  correspond one to one" would collapse, and the convention for overrides could not be written. A
  value exactly on a boundary belongs to the **newer side** ("within 24 hours" includes 24 hours).
- The color is applied to **the Modified column only**. Showing the same bands on the Created column
  (#1500) is a separate setting (`created_age_colors`, #1438), and enabling only `age_colors` leaves
  the Created column in the default color. Which column uses which role is decided in one place by
  `renderer::cell_text_color`, and `only_the_modified_column_takes_the_age_color` checks it against the
  whole column registry (with a table that lists the column names by hand, a column added later would
  silently bypass the check).
- It is **not shown in the grid view**, which has no columns (the column to apply it to does not
  exist).
- No color is applied to an **item that has no modification time** (the column shows `----`) or to
  `..`. A cell with no value would look as if it belonged to some band. A **future time** (clock
  skew, a value declared by an archive or the cloud) is put into the newest band (safer than telling
  the opposite, "oldest").
- The band is judged **from the current time at each drawing**. The color table holds only the band
  colors — if "now" were folded into the table, the time would freeze in a window left open without
  changing the theme or the settings. Conversely, redrawing does not happen merely because time has
  passed, so the color switches the next time that row is drawn.
- In addition to the 4.5:1 contrast (`default_age_colors_are_readable_on_both_themes`), the default
  colors are gated by `age_bands_are_mutually_distinguishable`, which requires that **the bands are
  at least 25 apart in the CIELAB color difference ΔE76**. The gate on hue distance that the
  warning color of #1372 uses is **not reused** — in a hot-to-cold ramp it is right for adjacent bands to
  be close in hue, and imposing a hue distance would force the four bands to be scattered like a
  rainbow, making "which is newer" unreadable.
- There are combinations whose hue is close to that of an extension group color, but the two appear
  in **separate columns** so they cannot be mistaken (Name column = extension, Modified column =
  elapsed time).

#### Coloring the Created column by elapsed time (#1438)

When `created_age_colors` is enabled, the **same bands and the same color table** as above are shown
in the Created column (#1500) too.

- **The color table is shared** (one pair of `age_light` / `age_dark` applies to both columns). If a
  separate color table were held per column, the same "within 24 hours" would become a different color
  depending on the column, and the single meaning that the band color expresses, "new = warm", would
  collapse. An override also applies to both columns in one place.
- **The gates are separate** (`age_colors` / `created_age_colors`), so either one can be enabled
  alone, or both together. The roles are separate too (`modified_color` / `created_color`) — it is normal for the
  modification and creation bands to differ in the same row (a file edited many times since it was
  created), and if one role were shared, the one put in later would erase the earlier one.
  `the_two_date_columns_do_not_cross_their_age_colors` checks the crossing with **a row where only one
  has a color** (measuring with a row that has the same color in both would produce the same color
  even if the roles were mixed up, and one would not notice).
- **The default is disabled.** The Created column itself is hidden by default (some file systems do
  not supply it; #1748), so enabling it does not change the appearance until the column is shown.
- No color is applied to an **item that has no creation time** (the column shows `----`: S3, SFTP/FTP,
  archives, Dropbox). The handling of future times and the point of not folding "now" into the table
  are the same as for the Modified column.

#### Coloring by attribute (#1438)

When `attribute_colors` is enabled, the **name** of an item that has an attribute is drawn in a
dedicated color.

| Attribute name (`attr`) | `FILE_ATTRIBUTE_*` | Included in the default rules? |
| --- | --- | --- |
| `readonly` | `READONLY` | ✅ |
| `system` | `SYSTEM` | ✅ |
| `hidden` | `HIDDEN` | ❌ (the faded display `dim_hidden` takes care of it) |
| `archive` | `ARCHIVE` | ❌ (it is set on almost every file) |
| `compressed` | `COMPRESSED` | ❌ |
| `encrypted` | `ENCRYPTED` | ❌ |

- **The priority is disguised-name warning > attribute > extension group.** The three compete for the
  same `text_color`, so, as in #1372, they are resolved inside one `RowDecorator`. The attribute is
  above the extension because an attribute expresses the **state of this one item**, whereas an
  extension expresses **a set called a kind**, and because it was the user themselves who turned this
  one on, which is off by default — what the person who switched it on expects is that "the
  attribute is visible".
- **There is one default color, shared by the two default rules** (light `#467800` / dark `#A5D364`,
  hue about 85 degrees). A hue is not assigned per attribute because the Name column already carries
  seven hues, 6 groups + the warning, and **by measurement only one gap remains that can be kept 40
  degrees (`MIN_WARNING_HUE_DISTANCE`) away from every existing color** (the largest gap is the 105
  degrees between `Video` at 32.6 degrees and `Image` at 137.6 degrees). A user who wants to separate
  them can write a color per rule. The default color is guarded by
  `attribute_color_is_distinct_from_every_group_color` as its gate.
- **Writing even one `[[file_colors.attribute_rules]]` replaces the built-in default as a whole.** The
  order is the evaluation order, and the color of the first rule that hits is used. If it were
  additive, the user could not decide "where the added row goes in" (the same judgment as
  `[[open_rules]]`). **"Not written" and "wrote an empty table" are different**: the latter means no
  rules (the default coming back after writing an empty table would be hard to explain).
- The rules are an ordered table so that, when the expression foundation of #1474 arrives,
  `attr = "readonly"` can simply be replaced by `when = "<expression>"` and extended to **coloring
  based on conditional expressions**.
- **A row that cannot be interpreted drops only that row.** A row without an attribute name and a row
  with an unknown attribute name are dropped, and an unreadable color falls back to the default
  attribute color while the rule itself stays alive. **If every row is dropped there are no rules**,
  and it does not return to the built-in default there (the rules the user replaced silently coming
  back would be hard to explain).
- **It also applies to directories.** The extension coloring expresses the kind of the contents, so
  it is not applied to folders, but for system folders, hidden folders and NTFS compression /
  encryption the attribute itself has meaning. `..` is excluded, as with other decorations.
- **Only `readonly` is not applied to folders** (`FileAttrKind::applies_to_dir`). The
  `FILE_ATTRIBUTE_READONLY` set on a folder is not "read-only" but **a mark of "has a custom view
  (has a `desktop.ini`)"**, and Microsoft's documentation also states that it is not honored on
  directories. By measurement (development machine, 2026-09-05), **13 of 62 folders** directly under
  the user profile have this bit, with Desktop / Documents / Downloads / Pictures / OneDrive among
  them — applying it would make **the most frequently opened folders all attribute-colored**, and
  the color would convey nothing (the same kind of mix-up as #1571 not mapping `SFGAO_READONLY` to a
  real attribute). A rule that does not apply is **skipped and the next one is looked at** (if the
  scan were stopped there, the second and later rules of a user who wrote `readonly` first would no
  longer work on folders).
- **It does not appear on file systems without attributes.** Clouds, archives and SFTP / FTP put 0 in
  `attributes` (`filesystem_requirements.md`). For items in the shell namespace, `READONLY` comes in
  from the `PKEY_FileAttributes` side (`merge_attributes` of #1571).
- The spelling of `attr` is `FileAttrKind::as_str`. `archive` is the **archive attribute**, and is a
  different thing from the `archive` (the archive group) written as a key of `[file_colors.light]`.
  They belong to different maps, so they do not collide as keys, but the same spelling has two
  meanings.

Implementation: `src/domain/suspicious_name.rs` (the judgment of disguised names and `display_safe`),
`src/domain/file_type_group.rs` (the correspondence between extensions and groups),
`src/presentation/itemviews/file_colors.rs` (color resolution, the `RowDecorator`, and the elapsed
time bands),
`src/presentation/itemviews/item_list_view/renderer.rs` (the text color per column),
`src/presentation/windows/window_state/directory_listing_controller.rs` (wiring to the model), and
each display surface in the table above.

---

### 1.9 Item state overlays (overlays)

A small circle showing the item's state is overlaid on a corner of the icon frame in the list (#479).
The provider of the state is the
[`OverlayProvider`](../../development/columns_and_roles.md#providers-of-item-state-overlays-479),
and the current implementation provides only the state of a Git working tree. A settings file with
no such section is treated as the default (enabled).

| Field | Type | Meaning |
| --- | --- | --- |
| `enabled` | `Option<bool>` | Whether to show state badges. Unset is **enabled** |

```toml
[overlays]
enabled = true
```

- **Turning it off stops the scan as well.** Not only are the badges not drawn, but the query to
  [`OverlayProvider::begin`] itself is not made. Obtaining the state involves launching an external
  process and network I/O, so there is no reason to scan a folder for a value that will not be shown.
  The judgment is gathered in one color table (`OverlayBadgeState::is_active`), so the mismatches "it
  draws but does not scan" and "it scans but does not draw" cannot occur.
- **While the high contrast display is in effect, badges are not drawn regardless of this setting**
  (the same judgment as #905 / #865). Therefore no scan happens either.
- There is no per-provider switch. It will be added once there are two or more providers.
- The default colors meet a contrast of at least the WCAG 2.1 non-text standard (1.4.11, 3:1) against
  the background of each of light and dark. The unit test `default_colors_are_visible_on_both_themes`
  is the gate.
- The meaning is not conveyed by color alone. Each badge has an i18n message ID, and the info chip of
  the item (#896) shows it in words as the "State" row.
- As with the coloring (#865), the reflection rides on the theme re-application
  (`LayoutController::apply_theme_all`). When it is enabled later in the settings, the scan of all
  panes is also triggered at that point, so it does not wait for the next folder navigation.

[`OverlayProvider::begin`]: ../../development/columns_and_roles.md#providers-of-item-state-overlays-479

Implementation: `src/domain/overlay_state.rs` (the meaning of the states),
`src/application/overlay_provider.rs` (the provider port and the registry),
`src/infrastructure/overlay/git_status.rs` (the Git provider),
`src/presentation/itemviews/overlay_badges.rs` (color resolution and the `RowDecorator`), and
`src/presentation/windows/window_state/overlay_controller.rs` (starting the scan and taking in the
results).

### 1.10 migemo (migemo)

It makes the [incremental search](incremental_search.md) started with `Shift+[A-Z]` (the start
modifier can be changed in `[incremental_search]`) match Japanese file names with romaji input as it
is (#864). Typing `kessan` jumps to "決算資料.xlsx".

**No dictionary is bundled.** The standard dictionary of C/Migemo is GPL, generated from the SKK
dictionary, and cannot be included in the distribution, so it becomes effective only when the user
points `dict_path` at a file they have placed. For where to get a dictionary and how to choose one,
see [obtaining a migemo dictionary](../../development/migemo_dictionary.md).

| Field | Type | Meaning |
| --- | --- | --- |
| `enabled` | `Option<bool>` | Whether to use migemo. Unset is **enabled**. It is for turning it off temporarily without erasing the dictionary path, and when disabled the dictionary is not loaded |
| `dict_path` | `Option<String>` | The path of the dictionary file. Unset or blank means "no dictionary" |

```toml
[migemo]
enabled = true
dict_path = 'C:\tools\migemo\migemo-dict'
```

- Write the path as a **literal string (`'...'`)**. With `"..."`, `\t` and the like are interpreted as
  escapes, the TOML breaks, and the whole settings revert to the default.
- **While there is no dictionary it works as before**, with ASCII matching (prefix match by default;
  it can be made substring match with `[incremental_search] match_mode`, and the same method also
  applies to candidate matching). Even when there is a dictionary, ASCII matching stays alive and the
  candidate matching of migemo is only **added**, so a name that used to hit never stops hitting.
- The dictionary is loaded on a **background thread**. By measurement, 2.6MB / 89,177 entries take
  180ms (debug build), and it takes longer still on a network drive. Waiting on the UI thread would
  freeze the first key input (the same type as #1198). Until loading finishes it works with ASCII
  matching (the method in the settings).
- A dictionary file over **64 MiB** is not loaded (`error-detail-migemo-too-large`; the limit is
  judged by the bytes actually read, not by the reported size). The path can arrive through an
  imported settings archive, and without a cap every start would read an unbounded file (#3217).
- Pressing OK or Apply in the settings dialog while pointing at the same dictionary does not reload it.
  However, **if the previous attempt failed it is reloaded** (a user who has put the dictionary back
  must be able to retry without changing the path).
- For an input with too many candidates (a single consonant spreads its readings over the whole row,
  exceeding 14,000 in the real dictionary), no candidate set is built and it falls to ASCII matching
  (the method in the settings) only. This is because jumping on candidates that have not been
  narrowed down would move the cursor to an item unrelated from the user's point of view. The upper
  limit is `MAX_CANDIDATES` (5,000).
- The load result (the number of readings and the reason for a failure) is shown in "Search >
  Incremental search" of the settings dialog. Even when the path is wrong the search silently falls
  back to the previous behavior, so without that display the cause cannot be found.

Implementation: `src/domain/romaji.rs` (romaji -> reading), `src/application/migemo/` (the dictionary
and candidate expansion), `src/application/incremental_matcher.rs` (the single source of the match
judgment), `src/infrastructure/migemo_dict_loader.rs` (file loading and encodings), and
`src/presentation/windows/window_state/migemo_state.rs` (background loading and state).

### 1.11 How panes are shown (panes)

To make it easy to see which one is the operation target in dual-pane use, **the contents of the
inactive pane are uniformly dimmed** (#1429). A settings file with no such section is treated as the
default (no dimming).

| Field | Type | Meaning |
| --- | --- | --- |
| `dim_inactive` | `Option<bool>` | Whether to dim the contents of the inactive pane. Unset is **disabled** (opt-in) |
| `inactive_opacity` | `Option<i64>` | The opacity after dimming (%). Unset is `80`. Clamped to `50` to `100` (`100` is equivalent to no dimming). Not referred to if `dim_inactive` is false |

```toml
[panes]
dim_inactive = true
inactive_opacity = 80
```

- **The default is off.** Dimming is a decoration in the direction of "making things harder to see",
  so it is an opt-in that leaves the current appearance unchanged. There is an ON/OFF check box in
  "View > File list" of the settings dialog, and the fine adjustment of the opacity is done by
  editing `config.toml` directly (handled the same as the color overrides of `file_colors`).
- **While the high contrast display is in effect, there is no dimming regardless of this setting**
  (the same judgment as #905 / #865 / #479). Overlaying translucency on a color scheme built on the
  two values "visible / invisible" adds no clue for telling things apart and only lowers the contrast
  ([theme 2.5.1](../ui/theme.md)).
- **Nothing happens in a single pane.** The target of dimming is "the pane that is not active", so
  when there is only one pane there is never a target.
- `inactive_opacity` is received as an `i64` (the TOML integer as it is) so that even if `-5` or
  `1000` is written, **only that key** is absorbed by clamping. With a narrower type, a single
  out-of-range line would make the deserialization of the whole `AppConfig` fail, and the settings
  would revert wholesale to the default (the same reason as `last_compress_format`).
- As with the coloring (#865), the reflection rides on the theme re-application
  (`LayoutController::apply_theme_all`). A settings change, a theme change and a high contrast switch
  all pass through this one place, so the accident in which only one side is left in an old state
  does not occur.

Implementation: `src/domain/config.rs` (`PaneConfig` and `AppConfig::inactive_pane_dim_alpha`),
`src/presentation/windows/window_state/pane_manager.rs` (which panes get how much),
`src/presentation/paint.rs` (translucent compositing), and
`src/presentation/itemviews/item_list_view/renderer.rs` and
`src/presentation/components/home_view/renderer.rs` (where to lay the veil).

### 1.12 Sort (sort)

The comparison rule for names (#1357). It is a setting of the **whole application**, not per folder
(`folder_views`). The comparison of names is a common premise of the ordering in the list, the tree
and the enumeration worker, and varying it per folder would split "by which rule it has been
ordered" from route to route.

| Field | Type | Meaning |
| --- | --- | --- |
| `natural` | `Option<bool>` | Whether to compare the sequence numbers in a file name as numbers (natural order). Unset is **enabled** (following Explorer) |

```toml
[sort]
natural = true
```

- When enabled the order is `img1 / img2 / img10`; when disabled it is plain lexicographic order,
  `img1 / img10 / img2`. For the details of the rule (the handling of leading zeros, and the range
  where it does not match Explorer) see
  [the "Natural-order sort" section of listview.md](../ui/listview.md#natural-order-sort-1357).
- It is switched from "View > File list" of the settings dialog. At the moment OK is pressed, the
  lists and trees of all open panes and all tabs are re-sorted **immediately** (no restart and no
  re-enumeration are needed).
- Disabling it stops building the matching key of names, so the cost of sorting a large number of
  items also returns to what it was before #1357. It is an escape hatch for when you want to turn it
  off in exchange for speed.

Implementation: `src/application/name_sort.rs` (the rule and the run-time flag),
`src/application/item_model.rs` (the matching key of the list and `sort_in_display_order`), and
`src/application/tree_item_model.rs` (the comparison of the tree).

### 1.13 Quick filter and always hidden (filter)

The handling of "Up" during the [instant filter](commands.md#instant-filter) (`/`) (#1442), and the always-hidden patterns shared by all folders (#1457). A settings file with
no such section is treated as the default for both (a single press moves to the parent folder, as
before, and no always-hidden patterns).

| Field | Type | Meaning |
| --- | --- | --- |
| `clear_on_go_up` | `Option<bool>` | Whether "Up" while the quick filter is applied is first spent on clearing the filter. Unset is **disabled** (opt-in). It does not apply when only the held word of a held filter (#1347) is applied (a single press moves) |
| `hide_patterns` | `Option<Vec<String>>` | The always-hidden patterns shared by all folders (#1457). One pattern per element. `None` / empty is disabled |
| `held_scopes_operations` | `Option<bool>` | Whether the matching word of a held filter (#1347) also applies to a copy / move with a folder selected and to the descendant computation of folder size (#39) (#2229). Unset is **disabled** (opt-in) |

```toml
[filter]
clear_on_go_up = true
hide_patterns = ['desktop.ini', 'Thumbs.db', '*.tmp']
held_scopes_operations = true
```

- **The default is off.** It is a change in the direction where the number of times "Up" is pressed
  and the number of levels moved are no longer one to one, so it is an opt-in that leaves the current
  feel of operation unchanged (the same judgment as the dimming `panes`). There is an ON/OFF check box
  in "Navigation > Cursor" of the settings dialog.
- The target is the route called as ["Up"](commands.md#go-to-parent-directory) (`BackSpace`, and the "Up" button of the
  command bar). Opening the `..` row with
  Enter / double-click, and the spring transition of a drag dwell, **move as they are even during a
  filter**. For the former, the target row has been chosen by looking at it, so there is no point in
  making it two steps; for the latter, if one cannot spring to `..` during a filter, the means of
  going back without canceling the drag disappears.
- **"Up" executed from the command palette also moves with one press.** The palette (`:`) clears the
  quick filter at the moment it is opened (the existing cleanup in
  `OmnibarController::activate_command`), so there is no hidden row at the time the command is
  chosen, and the rule below, judged by "whether rows are hidden", works as it is.
- **The judgment is not "whether it is in filter mode" but "whether rows are hidden".** The state in
  which only `/` has been pressed (the matching word is empty) has no narrowing applied, so it moves
  as it is without inserting a clear. If this were judged by the mode, "Up" would be swallowed once
  with nothing changing on the screen.
- **`hide_patterns` is a whole-name match** (`NameMatcher::from_masks`; one mask per element, and a
  `;` inside an element is the character itself), and case is ignored. **It does not read `m/.../`
  regular expressions (#1444)** — each row is a container written as the name itself, and being
  unable to hide a name that starts with `m/` would be worse.
  It takes effect on both the list and the tree routes (`VisibilityFilter::admits`), and the
  resolution point is the single `DirectoryListingController::resolve_visibility`. The entry points
  by which an item enters the list are both the enumeration (`StreamingSink`, and the synchronous
  enumeration at startup `apply_initial_listing`) and the diffs of watch events
  (`list_diff_for_event` / `apply_tree_fs_events_for_dir`), and **both pass through the same
  judgment** — if it were dropped in the enumeration only, `Thumbs.db` would appear via the watcher
  the moment it is created and stay until the next re-enumeration. For a rename from a name that was
  being filtered out (`a.tmp` -> `a.txt`), the old name is not in the list, so the view treats
  `Rename` as an insertion.
- It does not depend on the file system. The same patterns take effect on `search://` results,
  inside archives and on clouds (the same as DOpus's global filters). This is why a search for
  `*.tmp` does not show them. Search and Show with Subfolders (flatten) **do not descend into the
  descendants either** of a folder that hits a pattern (and of a hidden-attribute folder when hidden
  files are not shown) (#2338; the rules are passed to the search FS by `ListingSink::visibility`
  at each enumeration).
- Changes are reflected with OK in the settings dialog. Only when the pattern list changes is the
  reflection accompanied by the re-enumeration of all panes and the re-fetching of the tree node of
  each pane's current folder (`GlobalHideState::apply_config`). Other expanded nodes pass through
  the new filter the next time they are collapsed and opened (re-fetching all visible nodes would
  collapse the tree up to the top).
- **The temporary suspension is session-only and is not saved** (`GlobalHideState::suspended`). For
  the command that toggles it, see [commands.md](commands.md#suspend-always-hidden-patterns).
- **`held_scopes_operations` is off by default.** It is an opt-in that makes the matching word of a
  held filter also apply to a copy / move with a folder selected and to the descendant computation of
  folder size (#2229). When turned on, in a transfer made while a held filter is still applied, files
  under the folder that do not match the matching word are silently excluded — if only part of the
  contents were carried without the user noticing, it could be mistaken for data loss, so it does not
  apply by default. The metadata conditions of the held word (`width:` and the like) are also read
  and evaluated one by one by the job (#2577). For details see
  [features.md "Search and filtering"](../features.md#3-search-and-filtering). The toggle is
  `toggle-held-filter-scope` ([commands.md](commands.md)).

Implementation: `src/presentation/windows/window_state/navigation_controller.rs` (the guard of
`navigate_go_up`, and `navigate_go_up_ignoring_filter`, which does not pass the guard),
`src/presentation/windows/window_state/omnibar_controller.rs` (`clear_filter_if_filtering`),
`src/domain/visibility_filter.rs` (`VisibilityFilter::admits`),
`src/application/visibility_filter.rs` (the resolution material `VisibilitySource`), and
`src/presentation/windows/window_state/global_hide_state.rs` (`GlobalHideState`).

### 1.14 Automatic refresh (watch)

How [directory watching](../../architecture/directory_watcher.md) behaves (#1375). A settings file
with no such section is treated as the default (debounce 150ms, no item count threshold, no
exclusions) = the **current behavior**.

| Field | Type | Meaning |
| --- | --- | --- |
| `debounce_ms` | `Option<u32>` | The window (milliseconds) for batching additional changes after a change is detected. Unset is 150. Clamped to 10 to 10000 when read |
| `max_items` | `Option<usize>` | Automatic refresh is not done when the number of items of the displayed folder is **at least** this number. Unset and `0` mean unlimited |
| `excludes` | `Option<Vec<String>>` | Wildcard patterns of paths that are not watched. Unset is empty |
| `on_folder_gone` | `Option<String>` | The behavior when the displayed folder has disappeared (`"ancestor"` = move to the nearest existing ancestor / `"close-tab"` = close that tab). Unset and unknown values are both treated as `"ancestor"` |

```toml
[watch]
debounce_ms = 300
max_items = 200000
excludes = ['\\unstable-server\share', 'Z:\*']
on_folder_gone = "close-tab"
```

- **There is no pause here.** It is held as session-only state and is not saved (it is switched with
  "Pause Auto Update" in the View menu). If it were saved, a user who restarted with it stopped would
  keep seeing a silently stale list. While it is paused, the status bar shows "Auto update paused".
- **`debounce_ms` is clamped at both ends.** If `0` were passed through, a notification would be sent
  for every single change, and during a bulk copy the per-item stat and the diff application would
  run as many times as there are events — by making the debounce configurable, the very event storm
  we wanted to avoid could be created from the settings. The upper limit is there because a window
  that is too long cannot be told apart from "automatic refresh is broken". The value entered in the
  settings dialog is also **clamped with the same constant before saving**, so the saved value and
  the value that actually takes effect agree.
- **`max_items` takes effect only on the list.** The node watching of the tree is not covered — a
  node does not know the number of items of its folder (the number of subfolders read as children is
  a different thing), and counting again would require the directory scan that the threshold is
  trying to avoid. The judgment is made with the count at which the enumeration was finalized, and
  while streaming it is treated as "unknown" and the watch is installed (judging by the count so far
  would make a larger folder look "still small" and slip past the threshold).
- **The pattern of `excludes` points at a folder, and excludes that folder itself and everything under
  it.** `*` / `?` / `[...]` can be used, and the way they are read is shared with the masks of
  [batch rename](commands.md#batch-rename) and of the quick filter.
  Case is not distinguished, and whether there is a trailing `\` does not matter. For UNC, the
  ancestors cannot be traced back with only the server name (`\\server\share` is the root), so to
  exclude per server, write `\\server\*`.
- Changing the settings **re-installs the watches** (`on_settings_changed`). The debounce window is
  handed over once when the watch thread is created, and the exclusions and the threshold are looked
  at only at installation, so without re-installing, the old policy would keep taking effect until
  the next navigation. Only `on_folder_gone` is unrelated to re-installation (it is a choice of
  behavior, not tuning, and is re-read each time the tab is collapsed).
- **What `on_folder_gone` changes is only "how to collapse", not "when to collapse" (#1991).** The
  behavior since #552, moving to an ancestor when the displayed folder disappears, remains the
  default, and `"close-tab"` replaces that destination with closing the tab. The judgment (only when
  it is known for sure that it has disappeared; it does not act while paused; it is postponed during
  enumeration) is still shared, so a tab is not closed by a NAS disconnection or an expired
  authentication (`PathPresence::Unknown` = the "present" side).
- **A tab is not closed by removing removable media or unmapping a drive (#661).** It closes **only
  when the ancestor to fall back to has been found**. When a drive disappears as a whole, the
  displayed folder and its ancestors both become `Missing` together and no destination is found, so
  it falls to "do nothing" as before. No separate condition for closing was provided, so the line
  between "temporary absence" and "permanent deletion" is drawn in one place (whether the ancestor
  survives).
- **The last tab is not closed.** In a pane with only one tab, `tab_ops::close_tabs` refuses to close
  it (the rule of [tabs](../ui/tab_control.md)), so, as with the default, it moves to the ancestor.
  The destination was not made to vary with the number of tabs (collapsing the pane, sending to
  Home).
- Closing is **notified with a toast**. When it moves to an ancestor, a trace of the move remains in
  the address bar and the tree, but when a tab disappears nothing remains on the screen. The name is
  shown after passing through `display_safe` (#1987).
- **The trigger is not limited to "deletion".** The judgment is `PathPresence::Missing` = "there is
  nothing by that name", so a **rename or a move to another drive** in Explorer is handled the same
  way. This is why the wording of the setting and the notification is "when it is gone", not "when it
  is deleted".

Implementation: `src/application/watch_tuning.rs` (resolving the settings),
`src/presentation/windows/window_state/watch_state.rs` (holding the pause and the resolved tuning),
`src/presentation/windows/window_state/dir_watcher_controller.rs` (the installation judgment on the
list side, and `apply_fallback` = the choice of behavior when it has disappeared), and
`src/presentation/windows/window_state/tree_controller.rs` (the installation judgment on the tree
side).

### 1.15 Manual control of rendering effects (theme.backdrop / theme.animations)

The outlet for switching off Mica / Acrylic and the in-app animations by hand (#1421). It belongs to
the `[theme]` section ([ThemeConfig in 1.2](#themeconfig)). **The default is `"auto"` = the current
behavior as it is**; only `"off"` (case-insensitive) disables, and every other spelling is read as
`"auto"`.

| Field | What `"off"` stops |
| --- | --- |
| `backdrop` | The Mica of the main window (#822) and the frame extension of the header band, and the Acrylic of popup menus (#853) |
| `animations` | The hover fade (#682) and the rotation of the tab loading spinner (#679) |

```toml
[theme]
backdrop = "off"
animations = "off"
```

- **It is meant as an escape hatch.** It is a means of stopping the translucent background and the
  short fades in environments where rendering is garbled, on low-spec machines and in remote
  desktop, and is not the kind of thing to turn off by default.
- **There is no `"on"`.** `"auto"` means "do not kill the automatic detection", and the disabling by
  high contrast, an unsupported OS and the system's "Show animations" still takes effect with
  `"auto"`. In "Theme" of the settings dialog, it is written as checked = `"auto"` and unchecked =
  `"off"`.
- **`backdrop` turns off Mica and the menu's Acrylic together.** The reason for wanting to turn off
  translucency does not change with the kind of window, so the judgment is gathered in the single
  `Theme::backdrop_requested()` and both look at it (if only one remained, the state "Mica is off but
  the menu is see-through" would occur).
- **The reflection needs no restart**, and rides on the theme re-application
  (`LayoutController::apply_theme_all`). So that the `DWMSBT_MAINWINDOW` set just before does not
  remain even when it is turned off while running, `DWMSBT_NONE` is explicitly set again on the
  disabling side.

Implementation: `src/domain/config.rs` (`ThemeConfig::backdrop_allowed` / `animations_allowed`),
`src/presentation/theme.rs` (`Theme::backdrop_requested` and `apply_window_frame_attributes`),
`src/presentation/motion.rs` (`set_app_animations` / `animations_enabled`), and
`src/presentation/components/popup_menu.rs` (`MenuPopupStyle::from_theme`).
For details see the [theme specification](../ui/theme.md) (section 2.7).
### 1.16 Icons (icons)

The trade-off between the speed and the quality of icon retrieval (#1374). A settings file with no
such section is treated as the default (normal mode, no extension list, timeout disabled) = the
**current behavior**.

| Field | Type | Meaning |
| --- | --- | --- |
| `mode` | `Option<String>` | The retrieval mode. `"normal"` (default) / `"network-simple"` / `"simple"`. An unknown string falls to `"normal"` |
| `simple_extensions` | `Option<Vec<String>>` | Extensions that are always handled with a simple icon. `"exe"` / `".exe"` / `"EXE"` mean the same. Unset is empty |
| `timeout_ms` | `Option<u32>` | When one retrieval exceeds this time, that volume is thereafter dropped to simple. Unset and `0` are disabled. Clamped to 50 to 60000 when read |

```toml
[icons]
mode = "network-simple"
simple_extensions = ["exe", "dll"]
timeout_ms = 800
```

- **A "simple" icon is an icon fetched with `SHGFI_USEFILEATTRIBUTES`.** It is decided only from the
  extension of the name and the file attributes, so it does not touch the file system. It is the same
  route that cloud URLs, the WSL share root and items inside archives (`is_virtual`) already use, and
  what this setting added is **the judgment, not the means of retrieval**.
- **There are two costs.** Shell overlays (such as the shortcut arrow) are not attached, and an
  executable gets the common EXE icon instead of its embedded icon. It is a setting traded for speed,
  so the default is left off.
- **The network judgment involves no I/O.** UNC (`\\server\share`) is judged by the shape of the
  string, and a drive letter with `GetDriveTypeW`. This judgment is also passed from the UI thread
  (building the tree roots, drive attach/detach, adding a pin), so firing real I/O here would make the
  "setting to avoid the network" itself create a wait for the network. `GetDriveTypeW` only looks up
  mount information, and measured against the NAS of this development machine it took 0.02ms (for
  the same path, `SHGetFileInfoW` cold took 2,984ms). WSL's `\\wsl.localhost` is also included on the
  network side (9P also goes through another process, and letting the shell touch it causes a
  mount; #658).
- **`simple_extensions` does not apply to folders.** It is a setting to "not let the shell read the
  contents of files of that kind", so it does not pull in a folder with a name such as `backup.old`.
  It takes effect even if the mode remains `"normal"`.
- **The unit that `timeout_ms` records is the volume, not the folder** (a drive letter, or
  `\\server\share`). The cause of slowness is the share itself, and if it were remembered per folder,
  every time you opened a neighboring folder on the same dead share you would pay the threshold
  again. A path that cannot name a volume (a relative path, a shell parsing name) is neither recorded
  nor referenced.
- **A retrieval that has exceeded the threshold is itself waited for to the end.** `SHGetFileInfoW`
  cannot be given up halfway, so what takes effect is "from the next one". This record is
  session-only and is reset by changing the settings.
- Changing the settings **re-fetches the icons of the tree roots and of all panes**
  (`on_settings_changed`). This is because resolved icons remain under the old policy unless they are
  re-fetched. The tree roots (drives, Pinned) hold icons fetched synchronously on the UI thread and
  are not re-fetched by the role resolution of visible nodes, so only here the roots are rebuilt.

Implementation: `src/application/icon_tuning.rs` (resolving the settings and the judgment),
`src/infrastructure/network_path.rs` (the Win32 implementation of the network judgment), and
`src/infrastructure/system_icon.rs` (the only retrieval outlet, `resolve_icon`).
**`get_file_icon`, which passes a real path to the shell, cannot be called from outside the
`system_icon` module.** Visibility prevents the "routes where simple mode does not take effect" from
silently increasing every time one retrieval route is added.

### 1.17 Default navigation behavior (navigation)

The default behavior of navigation by mouse and cursor (#1506 / #1350 / #1405 / #1482). A settings
file with no such section is treated as the default (nothing happens on a double-click in the blank
area, no wrapping at the edges, ←/→ do not go to the parent, Backspace at a root does not open the
drive list, and the memory of the last visited directory per drive and of the cursor position is
used).

| Field | Type | Meaning |
| --- | --- | --- |
| `blank_double_click_go_up` | `Option<bool>` | Whether a double-click on the blank area of the list (the region with no rows) moves to the parent folder. Unset is **disabled** (opt-in) |
| `wrap_cursor` | `Option<bool>` | Whether pressing `↑` / `↓` at an edge of the list wraps around to the opposite edge (#1482). Unset is **disabled** (stops at the edge) |
| `side_arrow_go_up` | `Option<bool>` | In a details view that is not grouped, whether **`←` in the left pane / `→` in the right pane** is used to move to the parent folder (#1482). Unset is **disabled** |
| `root_backspace_drives` | `Option<bool>` | Whether pressing `Backspace` in the list at a place with no parent (a root) moves to `drives://` (the drive list) (#1482). Unset is **disabled** (it only re-reads that place) |
| `double_click` | `Option<BTreeMap<String, String>>` | The effective table of held modifier keys (a combination of Ctrl/Shift/Alt) -> command name for a double-click **on a row** of the list (#1737). Unset, and a combination with no binding, are **disabled** (it opens with `ILVN_ITEM_ACTIVATED` as before) |
| `remember_drive_dirs` | `Option<bool>` | Whether to **use** the last visited directory per drive (#1350, `[history] drive_last_dirs`). Unset is **enabled** |
| `remember_cursor_positions` | `Option<bool>` | Whether to **use** the memory of the cursor position per folder (#1405, `[history] cursor_positions`). Unset is **enabled**. It is not in the settings dialog (the "Tabs" panel has no room for a row) |

```toml
[navigation]
blank_double_click_go_up = true
wrap_cursor = true
side_arrow_go_up = true
root_backspace_drives = true
remember_drive_dirs = true
remember_cursor_positions = true

[navigation.double_click]
"Alt" = "properties"
"Ctrl" = "open-in-new-tab"
```

- **The default of `blank_double_click_go_up` is off.** The blank area is also a place pressed to
  clear the selection, and having the location change from just two quick presses is in the
  direction of changing the current feel of operation, so it is the same opt-in as the dimming
  `panes` and the quick filter `filter`. There is an ON/OFF check box in "Navigation > Cursor" of the
  settings dialog (moved from "View" in #1482).
- **The definition of "blank area" is left to the hit test (`Layouter::hit_test`).** In the details
  view it is the remainder to the right of the total column width and the part below with no rows;
  in the grid view it is outside the cells — in every case a "place where pressing does not select a
  row", which automatically coincides with the range where a click clears the selection. **The column
  header band and the group heading band are excluded.** The former is explicitly excluded because
  columns that do not support sorting (the Location column #653 and the State column #1105) and the
  area to the right of the last column are also `None` in the hit test, and the latter is handled
  first by collapsing / expanding ([group display in listview.md](../ui/listview.md)). It does not
  work in the tree view.
- What is called is the same `navigate_go_up` as ["Up"](commands.md#go-to-parent-directory). It is not `navigate_go_up_ignoring_filter`, which is used by Enter /
  double-click on the `..` row, so if `filter` ([1.13](#113-quick-filter-and-always-hidden-filter)) is on, the
  first press during narrowing is spent on clearing the filter. The blank area is not a target chosen
  by looking at it, so it is not put on the "always move" side.
- The setting is **read at every double-click** (`ConfigStore::load`). Unlike `BackSpace`, which runs
  at every keystroke, this is a frequency at which TOML parsing does not show up in the perceived
  response, so it does not hold the `UIComponents` cache (1.13), and it takes effect from the first
  time right after changing it in the settings dialog (the same convention as
  `window.new_tab_find_existing`).

- **`double_click` (#1737) takes effect only on a row, and not on the blank area, the column header
  band or the folder tree.** A double-click with no modifier key held does not consult the table and
  sends `ILVN_ITEM_ACTIVATED` as before. Even with a modifier key held, if the table has no
  binding it falls back to activation in the same way. The table is consulted only on an exact
  match (all three of Ctrl/Shift/Alt matching), so a binding for `"Ctrl"` does not work for
  `Ctrl+Shift`. The target of the command **always includes the double-clicked row** — if that row
  was checked before the click it is the checked set, and if it was outside the checks the checks are
  cleared and it is that one row (making it "if there are checks, the checks are the target" as in
  key operations would make a different item from the pointed row be operated on, between commands
  that take their target from focus and those, such as Properties and Delete, that take it from the
  checks). Because the `WM_LBUTTONDOWN` of the first click rewrites even **the checks** (Ctrl toggles
  the selection and Shift selects a range; #600), for a modifier combination that has a binding
  the selection state is saved just before the first click (`pre_modifier_click`), and at the second
  click it is restored and then that row alone is highlighted
  (`ItemListController::on_modifier_dblclick_command`). When the same modifier combination is
  written twice in different notations, the later one in the lexicographic order of the notation
  remains and a warning is output. Tree-only commands are already excluded at the resolution point of
  `binding::double_click_command`.

#### The three cursor movement toggles (#1482)

The manners of the dual-pane keyboard file manager (AFxW) are provided as three independent opt-ins.
All are **off by default** and can be switched in "Navigation > Cursor" of the settings dialog, and
they **do not apply to the folder tree** (in the tree `↑` / `↓` are folder movement as they are, and
`←` already has "collapse / go to parent"). The view (`ItemListView`) does not hold the config, so
the decisions are made outside the view — the edge wrap is a process-wide flag
(`item_list_view::set_cursor_wrap`, applied at startup and on `SettingsChanged`), and the other two
are caches of `UIComponents` (the same type as `filter_clear_on_go_up`; TOML is not read at every
keystroke). All take effect right after OK in the settings dialog, with no restart.

- **`wrap_cursor`**: Pressing `↑` on the first item moves to the last, and pressing `↓` on the last
  moves to the first. **Only an unmodified `↑` / `↓` wraps**; `Shift` (so that a range selection does
  not jump to the opposite end), `PageUp` / `PageDown` and `Ctrl+Home` / `Ctrl+End` stop at the edge
  as before. In the grid (icon view), "the first item / the last item" are the edges; pressing `↑`
  from the middle of the first row first moves to the first item, as before, and pressing it once
  more wraps to the last. **In a grouped grid the headings are also stopping points**, so it wraps
  where there is no destination left (`↑` at the first heading, `↓` at the last stopping point). The
  landing point is always an item and never a heading (the same as the landing point of `Ctrl+Home` /
  `Ctrl+End`). The implementation is `input::wrap_target` (details and grid), the no-destination case
  of `grid_group_nav`, and `group_focus::wrap_keep` (`↑` / `↓` on a heading).
- **`side_arrow_go_up`**: **`←` in the left pane and `→` in the right pane** (= the arrow pointing
  outward) become "Up". The arrow pointing inward does nothing. **It does nothing at a place with no
  parent** — "Up" falls to "re-read that place" there, so it is stopped before that so that holding
  down the arrow does not re-enumerate the root of an SMB share or a cloud as many times as there are
  keystrokes (even with `root_backspace_drives` on it does not go to `drives://`; that is a rule for
  `Backspace` only). In single-pane view the only pane is the left one (index 0), so `←` works.
  It works **only in the details view when not grouped** — in the grid `←` / `→` are horizontal
  movement, and in grouped display they are used for collapse / expand ([keyboard and assistive
  technology in listview.md](../ui/listview.md)). With a modifier key (`Shift` / `Ctrl`) it is out of
  scope, and it also does nothing during incremental search. What is called is the same
  `navigate_go_up` as `Backspace`, so the two steps of `filter` also take effect. When `Left` /
  `Right` is assigned in `[keybindings]`, **the user's binding takes priority** (an exact-match
  binding is intercepted before it reaches the list). The view only sends the fact of the press
  with `ILVN_LEFT_ARROW` / `ILVN_RIGHT_ARROW`, and the judgment of the pane's left/right and of the
  setting is done by `listview_notify_handler` (`side_arrow_goes_up`). Key bindings cannot express a
  conditional split such as "a different key goes to the parent in the left and right panes", so it
  is held as a setting.
- **`root_backspace_drives`**: Pressing `Backspace` in the list at a place with no parent moves to
  `drives://`. "A place with no parent" is exactly a place for which "Up" has no destination
  (`VirtualPathOps::parent` is `None`), and it hits the root of a UNC share (`\\server\share`), the
  roots of clouds and SFTP / FTP / WebDAV / S3, and sections such as `cloud://`. **A drive root
  (`C:\`) has always gone up to `drives://` regardless of the setting**, so that does not change.
  `drives://` itself and synthetic views such as search results and tags are out of scope
  (`navigation_controller::backspace_opens_drive_list`). The first step of the quick filter (1.13) is
  judged first. It takes effect only on `Backspace` in the list; the "Up" of the toolbar, the `go-up`
  command and `Backspace` in the tree do not change.

Implementation: `src/presentation/itemviews/item_list_view/input.rs` (`dblclick_action` = the split
between on a row and the blank area, and separating command execution by modifier keys and the
effective table),
`src/presentation/keyboard/binding.rs` (`double_click_command` = resolving the effective table), and
`src/presentation/windows/listview_notify_handler.rs` (`handle_blank_dblclick` = the judgment of the
setting and the call of "Up").

`remember_drive_dirs` (#1350) is whether to use the memory of the last visited directory per drive,
and it is kept separate from the memory itself (`[history] drive_last_dirs`). Each time an enumeration
of a path that starts with a drive letter (including assigned network drives and `subst`; UNC is out
of scope) succeeds, the last directory for that drive letter is updated. A completion that reached a
hidden tab is also recorded, and the recording continues even when the setting is off. **A
re-enumeration of the same path (`Replace`) is not recorded** — in addition to the re-enumeration
caused by refresh and watching, switching tabs also falls under this, so **a tab that was only
switched to and looked at is not counted as "last visited"** (the record is only the places reached
by navigation).

- **The default of `remember_drive_dirs` is on.**
- **The entry points that use it** are choosing a drive in the drive bar, cycling through the drives
  with `Ctrl+←`/`Ctrl+→`, the drive card on Home and the drive roots in Pinned (`pinned://`), and the
  activation of a row in the drive list (`drives://`). All of them converge on
  `NavigationController::navigate_to_drive`. **When the same drive as the current one is chosen, it
  moves to the root** (the behavior of #972 as before). "The current drive" is derived from the
  display path (`address_bar_path`), the same as the highlight of the drive bar, so inside an archive
  (`D:\x.zip\inner`) also counts as D: (the memory key excludes the inside of an archive, so it is not
  used for the same-drive judgment).
- **The entry points that do not use it** (always entering at the root) are `\` (move to root), the
  drive nodes of the tree (every time you move up and down through the drive nodes with the arrow
  keys it would jump to the remembered place, and the tree cursor would be pulled away to the
  remembered place), breadcrumbs, address input, and the spring transition during a drag (#902; it is
  an operation to look for a drop target, and opening a folder different from the place the row
  points to would be a mix-up).
- If the enumeration of the remembered place **fails with `PathNotFound` (it is certainly not
  there)**, the memory is erased and it falls back to the root, and no error is shown. For failures
  such as disconnection or a communication break where one cannot say "it is certainly not there", it
  does not fall back and the memory is kept, leaving it to the normal error notification (so that an
  unreachable network drive does not make the user wait for a timeout again with the enumeration of
  the root). `PermissionDenied` does not fall back and is given the normal error notification, and
  **only the memory is erased** — leaving a remembered place that can no longer be entered
  permanently would repeat the same failure every time one enters from another drive, with no way out.
  When the failure reaches a hidden tab, and when the tab is locked (#1395) during the enumeration,
  the memory is only erased and there is no fallback (the fallback works only on the active tab, and a
  locked tab has not yet committed to the remembered place and is still in its original location, so
  there is no reason to move it past the lock).
- What is excluded from the record, in addition to the re-enumeration of the same path (`Replace`), is
  the deferred first time (the `Settle` of `Tab::deferred_settle`; tab restoration, tab sets #1396,
  and tabs opened in the background) when a background tab is shown **for the first time**. In both
  cases the tab was only switched to and looked at, so the memory is not overwritten.
- The fallback mark (`Tab::pending_drive_fallback`) is matched by job ID and attached only to the job
  that `navigate_to_drive` raised in that call. The mark also carries the value of the record used for
  the entry, and the erasure on failure is performed **only when the record still has that value**
  (`HistoryManager::forget_drive_dir_if`; the comparison and the erasure are inside the same lock). If
  another tab has moved to a different place on the same drive during the enumeration and updated the
  record, that is a new valid record, so it is kept.
- There is an ON/OFF check box in "Navigation > Cursor" of the settings dialog (`panel_navigation.rs`).

`remember_cursor_positions` (#1405) is whether to use the memory of the cursor position per folder; it
too is kept separate from the memory itself (`[history] cursor_positions`), and the recording continues
even when the setting is off.

- **When it is recorded**: when leaving that folder (in `request_navigation`, when the kind is other
  than `Replace`; taken from the display before leaving, before the job is submitted), when closing a
  tab / pane (including leaving dual pane), and at `save_config` (all tabs). **It is not recorded
  during streaming display (`Tab::streaming_listing`)** — the list in progress has had its cursor
  collapsed to the top by `set_model`, and it would overwrite the memory with `..`. A tab that has
  never been enumerated (a background tab that has not been shown) is not recorded either. **Merely
  switching tabs does not record** — even if the same folder is opened at the destination of the
  switch, what hits is the last recorded position, not the current position of the original tab.
- **When it is restored**: at enumeration completion (`handle_list_dir_complete`) when the kind is other
  than `Replace` and there is neither a `target_name` nor a cross-boundary landing (#1408). **An empty
  `target_name` (`Some("")` = "select the first") looks up the memory as having no name specified** —
  the routes that open a folder in the list (Enter / double-click), `\`, and opening a cloud item pass
  this, so if it were counted, the memory would not work on the most frequently used way of entering.
  A `target_name` that names a name (such as the name of the original folder of "Up") takes priority
  over the memory. It includes `Settle` (the first display of a new tab or of a background tab
  restored at startup), and is also applied to a completion that reached a hidden tab. It is also
  looked up in the synchronous enumeration at startup (`apply_initial_listing`). The way it is
  restored is the same `SelectionStrategy::Restore` (name -> clamp to position) as the recovery of a
  re-enumeration (#1049 / #1407), and the scroll position is also restored (it is carried over in px,
  so when reopened on a screen with a different DPI the visible range is approximate; the cursor row
  always comes into view with `ensure_visible`). In an enumeration that has a `pending_selection`,
  that takes priority. **There are three exceptions in which the memory is applied even to
  `Replace`**: back / forward / jump that escaped from a locked tab (#1395); duplicating a tab that
  has no display state (`navigate_seeded`; if the seed's selection is empty it is filled with the
  memory); and reopening a pane whose first enumeration at startup failed
  (`retry_failed_initial_listings`; an empty hint is replaced with the memory).
- **Out of scope**: synthetic views (`search://` / `tag://`, whose names can be duplicated) and
  `home://`.
- **The keys written out for the next launch** are only those of the tabs at places restored as tabs
  at startup (local `Physical`, other than UNC) (`compute_cursor_memory_keys`). A tab inside an
  archive is replaced with the parent folder at save time (`Pane::tab_path_string`), but the memory
  of that folder is also **not carried over** — after a restart it starts from the top.

Implementation: `src/presentation/windows/window_state/navigation_controller.rs`
(`cursor_memory_key` / `remember_tab_cursor` / `remembered_selection`), `directory_listing_controller.rs`
(`apply_items_to_pane_with_memory`), and `src/application/history_manager.rs` (the LRU).

### 1.18 Copy / move behavior (file_operations)

How copy / move handles access rights (the NTFS DACL) (#1583), whether to preserve the modification
time of folders (#1486), whether to let same-name conflicts through without asking for confirmation
(unattended mode, #1448), and how far apart modification times may be and still count as "the same
time" (#1485). For a settings file with no such section, **almost everything is the default = the
current behavior** (the only exception is `timestamp_tolerance_secs`; the reason is written in its
section).

| Field | Type | Meaning |
| --- | --- | --- |
| `copy_acl` | `Option<String>` | The access rights of the copy / duplicate destination. `"inherit"` (default) = only inheritance from the destination folder / `"preserve"` = bring over the explicit ACEs of the source and the blocking of inheritance |
| `move_acl` | `Option<String>` | The access rights of the move destination. `"keep"` (default) = the carried explicit ACEs and the blocking as they are / `"reinherit"` = clear the blocking, drop the explicit ACEs, and align with the inheritance of the move destination / `"preserve"` = also keep the source's explicit ACEs and blocking on a move to another volume (captured before the transfer, #2970) |
| `preserve_dir_timestamps` | `Option<bool>` | Whether to restore the **modification time** of the folders that were carried to the same time as the source. `None` / unset and `false` are disabled (default, current behavior = the time the contents were written) |
| `unattended` | `Option<String>` | The default behavior for a same-name conflict (unattended mode). `"off"` (default, current behavior = ask every time) / `"overwrite"` / `"skip"` / `"keep-both"` / `"newer"` (keep the newer one) |
| `timestamp_tolerance_secs` | `Option<u32>` | The tolerance (seconds) within which modification times are regarded as "the same time" in a comparison. `None` / unset is **2 seconds**, and `0` is a strict comparison. Clamped to 0 to 86400 (1 day) when read |
| `flatten_separator` | `Option<String>` | The separator character used when [Copy / Move with Folders Flattened](commands.md#copy-flattening-folders--move-flattening-folders) concatenates the location into the name (the "Copy flattened / Move flattened" section of commands.md). `None` / unset is `"_"`. It must be **one character usable in a file name**, and an empty string, two or more characters, `\ / : * ? " < > \|`, and control characters all fall to the default |
| `parallel_transfers` | `Option<bool>` | Whether to run operations between unrelated destinations (copy / move / duplicate / compress / extract) at the same time. `None` / unset and `false` are disabled (default, current behavior = one at a time) |
| `verify_after_copy` | `Option<bool>` | (The default of) whether to re-read the source and the destination after a copy and compare them with SHA-256. `None` / unset and `false` are disabled (default, current behavior = no verification) |
| `verify_after_move` | `Option<bool>` | (The default of) whether, for a move across file systems or across volumes, to re-read the source and the destination before deleting the source and compare them with SHA-256 (#2621). `None` / unset and `false` are disabled (default, current behavior = no verification) |
| `virtual_trash_days` | `Option<u32>` | The number of days to keep deletions set aside in the Virtual Trash (#1434). `None` / unset is **7**, clamped to an upper limit of 3650. **`0` disables the Virtual Trash**, and deletion on a storage location without a Recycle Bin becomes permanent deletion as before |
| `virtual_trash_max_mb` | `Option<u64>` | The upper limit (MiB) of the total size that one deletion can set aside into the Virtual Trash. `None` / unset is **1024**, clamped to 1 to 1048576. If it is exceeded, nothing is deleted and `Shift+Delete` is suggested |
| `attention_flash_taskbar` | `Option<bool>` | Whether to flash the taskbar button, when a job completes or input is awaited and the window is not in the foreground (#2669). `None` / unset and `false` are disabled (default, current behavior). For details see [the section below](#attention_flash_taskbar-2669) |
| `attention_restore_minimized` | `Option<bool>` | Whether, on the same trigger, to restore the window to its original size if it was minimized (#2669). `None` / unset and `false` are disabled (default, current behavior). For details see [the section below](#attention_restore_minimized-2669) |
| `paste_name_format` | `Option<String>` | The strftime format of the name given by smart paste (#1367; when the clipboard has no files but only text / an image, pasting creates a file). It does not include the extension. `None` / unset is `"clip_%Y%m%d_%H%M%S"`. An invalid format, and a result that cannot be used as a file name (contains `:`, or is empty), leave a warning log and fall to the default. If the name already exists, the sequence number is advanced from `name (2).txt` |
| `clipboard_history_size` | `Option<u32>` | The number of generations kept in the clipboard history (#1433). `None` / unset is 15, and `0` records nothing. Clamped to an upper limit of 100 (the interpretation is in one place, `AppConfig::clipboard_history_size`). What is recorded is only NextFiler's own "Copy to Clipboard / Cut", and it is kept only during the session (not persisted) |

```toml
[file_operations]
copy_acl = "preserve"
move_acl = "reinherit"
preserve_dir_timestamps = true
unattended = "newer"
timestamp_tolerance_secs = 2
flatten_separator = "_"
parallel_transfers = false
verify_after_copy = false
verify_after_move = false
virtual_trash_days = 7
virtual_trash_max_mb = 1024
attention_flash_taskbar = false
attention_restore_minimized = false
paste_name_format = "clip_%Y%m%d_%H%M%S"
clipboard_history_size = 15
```

- **Both default to the current behavior.** As the measurement of #1476 showed, accidents occur in
  both directions — on copy, the blocking of inheritance comes off and a private folder is exposed;
  on a move within the same volume, the explicit ACEs and the blocking are carried and the
  permissions of the sharing side do not come along — **either choice has a direction of accident**
  (if it is re-inherited, the original explicit ACEs are dropped; if it is brought over, an ACE that
  is too loose follows into a place with strict restrictions). It is rewritten only when the user
  chooses.
- **An unknown spelling falls to the default.** The settings file can be written by hand, so a typo
  must not fall to the side of "rewriting the permissions without anyone knowing" (the same
  convention as `theme.backdrop` #1421). Case is also distinguished, so `"Preserve"` becomes the
  default.
- The range in which it takes effect is as written in [Copy](commands.md#copy) /
  [Move](commands.md#move), and is limited to **the top-level items transferred, items that were not
  overwritten, and a source and a destination on local volumes that keep access rights (the same
  volume or two different ones)**. Of course clouds / connection file systems are out, and **an SMB
  share is out of scope even if it has NTFS as its backing** (the judgment needs a volume GUID on
  both sides, and a path on the network has no GUID). A copy across volumes is protected by
  `"preserve"` (the blocking and the explicit ACEs are put back after the transfer, #2968). A move
  across volumes is a copy plus a delete in the shell, so by default it loses the explicit ACEs and
  the blocking just like a copy (measured in #1589), and `copy_acl` does not apply to a move.
  `move_acl = "reinherit"` does nothing there. **`move_acl = "preserve"` protects it** (#2970): the
  source's DACL is captured before the transfer (`capture_transfer_acl`, because the source is gone
  afterwards) and written to the destination; a move within one volume needs nothing, since the OS
  re-links the object with its DACL. A failed capture or write is only reported
  (`AclNotAdjusted`); the transfer is not stopped.
- A move adjusted with `move_acl = "reinherit"` or `"preserve"` also **gets its permissions back with
  [Undo](commands.md#undo)**. The values to restore are those recorded
  at the time of transfer, and even if the setting is changed later, that move is restored as
  recorded.
- The setting is **read every time a transfer is submitted** (`ConfigStore::load`). It takes effect
  from the first time right after changing it in the settings dialog (the same convention as
  `navigation`). There are two combo boxes in "File operations > Permissions" of the settings dialog.

#### `preserve_dir_timestamps` (#1486)

- **Only the modification time is restored.** The creation time and the access time are not touched.
  What a file actually keeps is only the modification time (measured: in a local-to-local copy the
  file's creation time also becomes the transfer time, and in a move across volumes the OS preserves
  the creation time), and the meaning of this setting is to align folders with files.
- **It is written back after everything underneath has been written.** The modification time of a
  folder advances when a child is written, so setting it right after creating it would be lost. The
  same applies to a transfer left to the shell: `PostCopyItem` of `IFileOperationProgressSink` is
  delivered in the order parent -> child -> grandchild (the parent's Post fires before its children are
  written).
- **The default is off.** When carried by mixing into an existing folder, **the modification time of
  the destination folder itself is also overwritten with the source's value**. As with the ACL, it is
  rewritten only when the user chooses.
- **A move within the same volume is preserved from the start** (the OS re-attaches it together with
  the times; measured). This setting takes effect for a copy and for a move across volumes / file
  systems.
- **Clouds / connection destinations are best effort.** It is written back only when
  `WritableFileSystem::timestamp_change_support()` of the destination FS returns something other than
  `None` (the declaration is in
  [the table of section 4.3](../ui/dialogs/properties.md#43-filesystem-support-capability-query)). Even if the write-back fails, **the transfer itself is not made to fail** (the
  bytes have already been carried, and calling the failure to align the times "the copy failed"
  would be contrary to the facts). The failure is left in the warn log.
- **Under a reparse point (junction / symbolic link) is out of scope.** The scan of the source does
  not descend into links by the same rule as #1516, so a destination folder created by the shell
  duplicating the entity at the link target stays at the transfer time.
- **It does not apply to [Duplicate](commands.md#duplicate) or [Folder Sync](commands.md#synchronize-folders)**. Duplicate is a separate route, `duplicate_item`, and sync is
  a separate operation with its own confirmation flow.
- **This setting is for folders only. There is no setting for the modification time of files**
  (#1827. A local native transfer has always had the OS preserve it, and the cross-FS streaming route
  also writes it back for each file it has finished carrying). Even if this setting is left off,
  copying from a cloud or an archive to local does not lose the file's dates. The same is true for
  folder sync. However, as with folders, this holds **only when the destination accepts changing the
  time**, and a server-side transfer completed within the same cloud is not specified, as stated in
  [Copy](commands.md#copy).
- The collection routes divide into three by the nature of the destination FS. In every case **the
  write-back is after everything underneath has been written**, and the convention for applying it is
  common.
    1. The cross-FS streaming copy keeps the return value of `create_dir` (the real id in ID-based
       file systems) on the spot, so no additional enumeration is needed.
    2. A native transfer left to the shell cannot peek at the intermediate progress, so **before the
       transfer** the source tree is scanned and a sequence of relative segments is taken (because in a
       move the source is gone by the time the carrying is finished). For an ID-based destination
       (Box / Google Drive) where children cannot be pointed at with a sequence of relative segments,
       the scan itself is not performed.
    3. The server-side copy of Google Drive reproduces the hierarchy by **creating the container and
       copying the contents under it**, because Drive does not accept a folder copy (#1844). The one
       that created the container is the FS itself, so it holds the real id, and it is made to return
       `(real id, the source's modification time)` for write-back (#1854). There is no additional round
       trip. **What decides whether to restore is this setting**, and the FS side only returns the
       facts.

#### `unattended` (unattended mode, #1448)

When a same-name item is hit, the behavior is **decided one way beforehand, and the transfer goes
through without showing a confirmation dialog**. There are four choices, "Overwrite", "Skip", "Keep
both" and "Keep the newer one", and the default `"off"` is the current behavior of asking every time.

- **It applies to copy and move, and up to Redo.** It is not applied to the restoring transfer of
  [Undo](commands.md#undo) — something at the restore destination means
  "the operation to be undone had overwritten it", and silently handling that by the policy of the
  setting would make the undo a second destruction. It also does not apply to
  [Duplicate](commands.md#duplicate), [Folder Sync](commands.md#synchronize-folders) and [Extract](commands.md#extract) (sync has its own confirmation flow and is a
  separate route for the same reason as `preserve_dir_timestamps`).
- **An unknown spelling falls to `"off"`.** A typo must not fall to the side of "overwriting without
  anyone knowing" (the same convention as `copy_acl`).
- **For "Keep the newer one", an item for which the modification time is unknown on even one side is
  skipped.** Since it cannot be asked, it has to fall to one side, and the side that does not break the
  existing one is chosen. The same time is also skipped.
- **The name given by "Keep both" differs by route, and the spelling on the local side cannot be
  promised.** Local is left to the shell's `FOF_RENAMEONCOLLISION`, so the spelling is decided by the
  OS and the locale (measured: Japanese Windows gives `dup - コピー.txt`; **it did not even match the
  `dup (2).txt` that the OS confirmation dialog of the same environment announces**). Clouds /
  connection file systems / cross-FS use the rule of `application::unique_name` (`foo~1.txt`; #801).
  **Do not write a concrete spelling in the documents or in the UI.**
- **Every policy merges into an existing folder and takes effect per "conflicting file".** Just because
  a folder of the same name exists at the destination, the whole folder is not skipped or given
  another name. It is the same granularity as `cross_fs_copy_items` of the cross-FS merging with
  `create_dir` and resolving per file; if this were not aligned, the same setting and the same
  operation would be different things depending on the kind of destination.
- **A transfer between local locations conveys it to `IFileOperation` with flags.** Overwrite is
  `FOF_NOCONFIRMATION`, keep both is `FOF_RENAMEONCOLLISION`, and keep the newer one is
  `FOFX_KEEPNEWERFILE`. However, **a merge holds with the shell only for overwrite and "keep the
  newer one"** (confirmed on a real FS):
    - **There is no flag corresponding to skip**, so the conflicting items are removed before being
      passed.
    - **`FOF_RENAMEONCOLLISION` does not merge folders.** Passed as is, it creates the conflicting
      folder wholesale under another name and adds nothing to the existing folder (measured: if `box`
      exists, `box - コピー` is made and `box\fresh.txt` is not created).
  
  So for these two policies, when the conflict is **a folder on both sides, it descends into it**, and
  only the leaves it has reached are loaded to the shell (with that existing folder as the
  destination) — skip drops the leaves, and keep both passes the leaves and has the shell rename them
  per file. It descends only when there is a folder on both sides, so this route never creates a
  destination folder. It does not descend into a reparse point of the source (the same
  convention as #1516).
- **Only skip does not add `FOF_NOCONFIRMATION`.** Since the conflicting items are not passed, no
  confirmation normally appears, and if one does appear, it is only **a real race in which another
  process created the same name between the judgment and the execution**. If it were suppressed
  there, skip would overwrite the existing one without confirmation (the opposite of the public
  contract). If a confirmation appears in a race, the unattended run stops, but the judgment is that
  **stopping is better than breaking**.
- **In a move, a source folder that was opened is removed when it becomes empty.** Only the children
  below are loaded into `MoveItem`, and the folder itself is not moved, so without cleanup, even after
  everything has been carried an empty shell would remain at the source and it would look like "I
  moved it but it was only copied". It merely tries `remove_dir` from the deepest, so **a folder in
  which a skipped child or a child that could not be carried remains naturally stays** (it does not
  use `remove_dir_all` — that would delete the remaining children too).
  Items removed according to the policy are not reported as "could not be transferred"
  (`ItemsNotTransferred` #1720) — they were not transferred as the user chose, so they are not an
  omission. On the other hand, **a folder that could not be enumerated when trying to descend for a
  merge, and a child whose name cannot be pointed at in the shell, are reported as omissions** (since
  they were meant to be carried).
- **The overwrite order for clouds does not change.** The order "transfer under a temporary name ->
  delete the existing -> rename" (#1153) is on the FS side, and unattended mode only changes the
  answer that `ConflictResolver` returns.
- **Only in unattended mode is the OS's error UI also suppressed** (`FOF_NOERRORUI`; #1904). Without
  it, a failure of even one item would bring up a shell modal and **the unattended run would stop
  there** (measured: copying with the destination held open exclusively brought up "Folder In Use").
  Rather than silencing the failure, it is oriented toward **capturing the outcome and showing it in
  the list at completion**. By default (`"off"`) the OS's error UI appears as before — it is a route
  that assumes the user is watching, and being able to choose retry on the spot is faster.
- **Items that were not carried are shown in a list at completion** (#1904). Unattended mode, in
  exchange for "not stopping at confirmation", becomes practical only when paired with **a means of
  checking afterwards what was not carried**. For details see
  [the "Copy" section of commands.md](commands.md#copy).
- As with `copy_acl`, the setting is **read every time a transfer is submitted**. There is a combo box
  in "Confirmations > Unattended" of the settings dialog.
- **Overriding for a single transfer** (#2017). The "Conflict" combo of the copy / move destination
  input dialog (with a single pane, or when `[confirmations] ask_transfer_destination` is enabled)
  takes this setting as its initial value and lets you choose a different policy (including "Ask")
  for **that transfer only**. It is not written back to the settings — the next transfer, and Redo,
  also start from the value of this setting. That the restoring transfer of Undo always asks does not
  change. It takes effect only on transfers that pass through that dialog; D&D, paste and transfers
  to a bookmark remain as in the settings. The implementation is
  `FileOperationController::open_transfer_destination` (it overwrites `unattended` of the
  `TransferPolicy` resolved before opening with the confirmed value and passes it to
  `submit_transfer_with_policy`).

Implementation: `src/domain/acl.rs` (interpreting the spelling and the instruction type),
`src/infrastructure/local_filesystem/acl.rs` (reading and writing the DACL),
`src/application/job_manager/transfer_timestamps.rs` (collecting and writing back times; common to
folders and files), `src/application/job_manager/jobs.rs` (applying to the results of the transfer),
`src/presentation/dialogs/settings_dialog/category/panel_file_operations.rs` (access rights), and
`src/presentation/dialogs/settings_dialog/category/panel_timestamps.rs` (the modification time of
folders). Unattended mode is in
`src/domain/job_ui.rs` (`UnattendedPolicy` and `ConflictResolver`),
`src/infrastructure/local_filesystem/transfer.rs` (the flag mapping of `IFileOperation` and the
advance narrowing for skip), and `src/presentation/dialogs/settings_dialog/category/panel_unattended.rs`.
The list at completion (#1904) is in `src/infrastructure/local_filesystem/win32_error_codes.rs`
(judging the outcome of a Post event), `src/infrastructure/local_filesystem/progress_sink.rs`
(capturing the outcome), `src/application/job_manager.rs` (`TransferReport`),
`src/presentation/windows/window_state/transfer_report_controller.rs` (assembling the rows and retry),
and `src/presentation/dialogs/transfer_report_dialog.rs`. The parts that rely on non-guaranteed
behavior of the shell are pinned down by measurement in
`src/infrastructure/local_filesystem/transfer_outcome_probe.rs` (`#[ignore]`).

#### `timestamp_tolerance_secs` (modification time tolerance, #1485)

If the difference in modification times is **within this number of seconds, they are treated as "the
same time"**. `None` (unset) is **2 seconds**, and `0` is a strict comparison. It is clamped to 0 to
86400 (1 day) when read.

- **It takes effect in three places.**
    - "Newer than the opposite pane" in [Mark by Folder Comparison](commands.md#mark-by-folder-comparison)
    - The difference judgment of [Folder Sync](commands.md#synchronize-folders) (it passes through the same index as the
      comparison marks)
    - The "newer" mark that the [overwrite confirmation dialog](commands.md#copy) puts on the modification
      time row
- **It does not apply to the "Keep the newer one" of unattended mode.** A transfer between local
  locations entrusts this policy to `FOFX_KEEPNEWERFILE`, and it is Windows that compares the times,
  with no means of passing a tolerance. Loosening only here would make **the same setting and the same
  operation different things depending on the kind of destination** (a file one second newer would be
  overwritten locally and skipped on a cloud), so it is left as a strict comparison rather than
  splitting. The three places where it does take effect are compared by NextFiler itself, so the same
  rule can be applied on every file system.
- **It is the only setting whose default is not "the current behavior".** The comparison marks and
  folder sync had hard-coded the same 2 seconds since before #1485 (= no change if left at the
  default), whereas only the "newer" mark of the overwrite confirmation dialog was a strict
  comparison. The way the mark appears changes even at the default, but **only the display changes**,
  and what gets overwritten does not.
- **The default is 2 seconds because of FAT/exFAT and the granularity of DOS time.** USB memory sticks
  and the inside of archives can hold the modification time only in 2-second steps, and the sub-second
  part is also rounded in a round trip with the cloud, so with a strict comparison a file with the
  same contents would be judged "newer" permanently.
- **The boundary makes a difference only "when exceeded".** With a tolerance of 2 seconds, a
  difference of exactly 2 seconds is the same time (because the largest difference that rounding can
  produce is exactly 2 seconds).
- The upper limit is stopped at 1 day because, if unlimited, everything would be the same time and the
  comparison feature itself would silently die. 3600 can be written for use cases that want to absorb
  the 1-hour difference of daylight saving time.

Implementation: `src/domain/timestamp_tolerance.rs` (the single source of interpretation, clamping
and comparison), `src/application/folder_compare.rs` (`FolderIndex` holds the value),
`src/domain/job_ui.rs` (`ConflictResolver` stamps it onto `ConflictInfo`),
`src/presentation/dialogs/overwrite_confirm_dialog.rs` (the "newer" mark), and
`src/presentation/dialogs/settings_dialog/category/panel_timestamps.rs`.

#### `virtual_trash_days` / `virtual_trash_max_mb` (#1434)

Settings for the feature that replaces the normal deletion on storage locations without a Recycle Bin
(SFTP / FTP, WebDAV, S3, and local shares, network drives and removable media) with setting items
aside into `virtual-trash\` next to the exe. The mechanism is in
[the deletion section of commands.md](commands.md#delete), and the record is in
[undo_redo.md](../../architecture/undo_redo.md#virtual-trash-1434).

- `virtual_trash_days` is the number of days to keep. Each time something is set aside, only the
  containers whose period has expired (those whose name is of the form `YYYYMMDD-HHMMSS-xxxxxxxx`) are
  permanently deleted. **`0` disables the feature**, and no cleanup is done either. What has already
  been set aside can still be restored by Undo after disabling (because the record holds the FS of
  the place it was set aside to).
- `virtual_trash_max_mb` is the upper limit of the total size of one deletion (measured per source
  FS). It is measured and then moved, so when it is exceeded, not a single item of that FS is deleted.
- It can be changed from "File operations > Virtual Trash" of the settings dialog (#2715,
  `src/presentation/dialogs/settings_dialog/category/panel_virtual_trash.rs`). A blank field writes
  no key and stays at the default, and `0` days is written as disabled. The value saved is clamped to
  the same range as when read, so the value left in the file and the value that actually takes effect
  do not diverge.
- At startup and on OK of the settings dialog it is poured into `JobManager` (`set_virtual_trash`). It
  takes effect from the deletions after that.

Implementation: `src/domain/virtual_trash.rs` (the policy, the container name, the expiry and the
manifest) and `src/application/job_manager/virtual_trash_jobs.rs` (setting aside and restoring).

#### `parallel_transfers` (#1475)

The Exclusive lane of `JobManager` can run jobs whose resource keys do not intersect in parallel. This
setting is the flag for whether to allow that.

- **The default is off.** The kind of medium is not detected automatically. On an HDD, head seeks
  conflict and parallel is slower; on an SSD parallel is faster; but on a NAS or a virtual drive the
  presence of a seek penalty cannot be determined mechanically, so the default is "current behavior =
  serial", and it becomes parallel only when the user chooses.
- **The range in which it takes effect is the 5 transfer kinds** (copy / move / duplicate / compress /
  extract). Rename, delete, create, applying a folder sync, and restoring from the Recycle Bin are
  always executed in the order submitted, regardless of this setting.
- **Operations that touch the same drive / share / account are executed in the order submitted even
  with this setting on.** What runs in parallel is only jobs whose resource keys do not intersect.
- It can be switched from "Jobs > Parallel execution" of the settings dialog.
- The setting is poured into `JobManager` at startup and on OK of the settings dialog
  (`AppMessage::SettingsChanged`) (`set_parallel_transfers`). **It takes effect from the submissions
  after that**, and does not go back to jobs already in the queue or running (`submit()` bundles the
  value at the moment of submission into the submission message, and the dispatcher looks only at that
  — if the dispatcher re-read the settings, items submitted while it was stopped at the key resolution
  of the previous job would be resolved in the mode after the switch).

Implementation: `src/application/job_manager.rs` (`JobManager::set_parallel_transfers` /
`parallel_transfers`),
`src/presentation/windows/main_window_initializer.rs` (reflecting at startup),
`src/presentation/windows/main_window/app_messages.rs` (reflecting in `on_settings_changed`), and
`src/presentation/dialogs/settings_dialog/category/panel_parallel.rs`.

#### `verify_after_copy` (#1387)

A **verification stage** is added after the copy finishes, and the source and the destination of the
files carried are re-read and compared. It is for confirming, in a transfer of important data or to
large-capacity media, that the byte sequence that reached the destination is the same as the source
(equivalent to Total Commander's Verify).

- **The default is off.** It takes time for the re-reading (roughly the time to read the target twice).
- This value is the **default**, and becomes the initial value of the "Verify after copying" check box
  of the destination input dialog ([Copy](commands.md#copy)). The check
  takes effect for that one transfer only and is not written back to the settings. A transfer that does
  not go through the dialog (drag and drop, paste, transfer to a bookmark) stays at the value of the
  setting.
- **This key applies only to copy and its [Redo](commands.md#redo)**.
  The restoring transfer of duplicate, folder sync, extract and Undo is not verified. A move is decided
  by a separate key, `verify_after_move` ("`verify_after_move`" below).
- **What is compared is only the files that the transfer actually wrote.** For a shell transfer
  (local to local) it uses the `(source, actual destination)` of `PostCopyItem` that the shell
  reported, and for a cross-FS transfer the `(source, landing)` kept at the point where the writing was
  finished. Items that were skipped or failed, folders, and items written out after conversion (Google
  Docs -> Office formats and the like, which cannot be compared as byte sequences) are not compared.
- **How it compares**: if the size of the destination differs from the source it is judged a mismatch
  without reading. If it is the same, both sides are read to the end and the SHA-256 values are
  compared. The source is opened through the entry point where the key of an encrypted archive can be
  asked (`open_read_with_password`), and the destination with `FileSystem::open_read_for_verify`.
  - **A local destination is read bypassing the cache** (`FILE_FLAG_NO_BUFFERING`). If opened normally
    right after writing, it would be returned from the cache loaded by the write, and the byte sequence
    that reached the storage device could not be compared. In a place that does not accept bypassing,
    it falls to a normal read. Clouds and connection file systems re-read from the server, so they
    stay at the default (`open_read`). File systems that delegate to other FSs (search results, tag
    aggregation) forward to the delegate.
- **The result is listed in the transfer list** (the reason column). A file that matched is not listed.
  - "Verification mismatch": both sides were read to the end and compared, and they did not match.
    **This is a strong claim that suggests tampering or corruption, so it is used only when both sides
    could be read** (the lesson of #879).
  - "Could not verify": the source or the destination could not be read and could not be compared (with
    the details of the reason).
  - "Not verified (server-side copy)": a copy completed within the same cloud cannot name a
    per-file landing, so it was not verified. If it were silently counted as a success, it would become
    invisible that it was not verified even though verification was chosen. It is not attached to a
    group whose transfer itself failed (the failure is reported by itself).
  - The items could be carried, so the job ends in success and the outcome in the job history becomes
    the existing "Incomplete" (the heading of the details is switched to "Items with copy or
    verification problems"). Retrying from the list copies that item again (an overwrite confirmation
    appears).
- **Progress**: the verification stage is `ByteProgressScope::Verify`, and the total is twice the sum
  of the target files (both sides are read). The progress dialog appends "(verifying)" to the
  operation name and restarts the estimate of speed and remaining time. The bar is re-measured from 0
  for each stage (unlike TC's "copy 0 to 50%, verify 50 to 100%". The progress of a shell transfer is
  counted in the OS's work units, and shrinking it to half would make it deviate from route to route).
- **A retry inherits the verification of the original transfer** (including a verification attached
  for that one time in the destination input dialog). This is so that a re-copy meant to fix a
  "Verification mismatch" does not end in success without being verified.
- **Cancel**: if stopped during the copy, there is no verification. If stopped during verification the
  result becomes canceled, but what was carried remains able to be [undone](commands.md#undo). A canceled job does not show the list dialog, like other transfers, so the
  mismatches found up to then remain **only in the details of the job history**.
- **When the source changed after the copy** (such as a log being appended to) it also becomes a
  "Verification mismatch". A change in the source and corruption of the destination are not
  distinguished.
- **For a destination on the network** (SMB and the like), what can be bypassed is only the cache on
  this PC's side, and the cache on the server side is not bypassed.

Implementation: `src/application/copy_verify.rs` (the comparison and the rows of the list),
`src/application/job_manager/jobs.rs` (the verification stage of `CopyJob::execute` and collecting the
pairs), `src/application/job_manager.rs` (the write completion point of `copy_one_item`),
`src/infrastructure/local_filesystem/transfer.rs` (the pairs of a shell transfer),
`src/infrastructure/local_filesystem/unbuffered_read.rs` (reading that bypasses the cache), and
`src/presentation/dialogs/settings_dialog/category/panel_verify.rs`.

#### `verify_after_move` (#2621)

The move version of [`verify_after_copy`](#verify_after_copy-1387). A move across file systems or
across volumes is "copy and then delete the source", so the source and the destination are compared
**before** the source is deleted, and the source is deleted **only for the items that matched**.

- **The default is off.** It takes time for the re-reading.
- This value is the **default**, and becomes the initial value of the "Verify before deleting the
  source" check box of the destination input dialog ([Move](commands.md#move)). The check takes effect for that one transfer only and is not written back to the
  settings.
- A move within the same volume (re-attaching the name) and a move completed within the server of the
  same account are not compared (the default `false` of `native_move_rewrites_data`). A move within an
  S3 server is not a re-attachment but a server-side copy + delete, but since the deletion is also
  completed in one call, a comparison cannot be inserted in between, and it is out of scope.
- **A streaming move** (a move across clouds, SFTP and so on) performs "copy -> compare -> delete the
  source **only for the top-level items that matched**" for each group. The progress goes back and
  forth Job -> Verify -> Job ..., and the "(verifying)" of the progress dialog is attached only during
  the verification.
- **A top-level item to which even one problem row belongs keeps its source, folder and all.** If one
  child of a folder is a mismatch, unverifiable or unverified, the source of that whole folder is not
  deleted. The items kept appear in the list at completion with the move version of the wording
  ("source kept"), and can be retried from the list.
- **A local move across volumes** (C: -> D:, local -> NAS) is not passed to the shell's move but is
  split into the shell's copy -> compare -> delete. The deletion of the source goes through the
  Recycle Bin, the same deletion as the existing move to a cloud. Therefore, unlike a shell move with
  verification OFF (which permanently deletes the source), **the free space of the source drive does
  not come back until the Recycle Bin is emptied** (an item exceeding the Recycle Bin's limit is
  dropped by the shell to permanent deletion).
- A top-level item that descended into a same-name destination folder in unattended mode (skip, keep
  both) has no landing for the top-level item even if the children were carried, so the source is kept
  as a whole folder and is listed as "Not verified (source kept)" (it is not silently kept).
- **When there are items whose source was kept, no Undo record is made** (it is an intermediate state
  in which the source also remains, and is handled the same as #544).
- If the comparison is canceled, sources that have not been compared are not deleted.
- The restoring transfer of Undo is not verified (`MoveJob.verify` is always false).
- The other check box on the "Verification" page of the settings dialog (`panel_verify.rs`) is the
  write entry point.

#### `attention_flash_taskbar` (#2669)

When a job completes or input is awaited, **if the window is not in the foreground**, the taskbar
button is flashed (`FlashWindowEx`; it stops when the window is brought to the foreground).

- **The default is off.** It keeps the current behavior of not drawing the attention of a user who is
  doing other work without asking.
- The triggers are "when all the submitted file operations have finished" and "when waiting for a
  response in the middle of an operation (an overwrite confirmation, an archive password and so on)".
  It is judged per window, and for a continuous run of built-in commands it notifies when the last step
  has finished.
- The reader goes only through the single window `AppConfig::attention_flash_taskbar()`.
- It can be switched from "Jobs > Attention" of the settings dialog
  (`src/presentation/dialogs/settings_dialog/category/panel_attention.rs`).

#### `attention_restore_minimized` (#2669)

On the same trigger as `attention_flash_taskbar`, if the window is **minimized, it is restored to its
original size**. The default is off (current behavior = it stays minimized). The reader goes only
through the single window `AppConfig::attention_restore_minimized()`. The write entry point is the
same "Attention" page.

---

### 1.19 Confirmation policy (confirmations)

Whether to show a confirmation before an operation starts (per kind), whether to ask for the
destination of a copy / move, and the default behavior when an operation is triggered with no
mark at all (#1484). A config file that lacks the whole section is treated as **all defaults =
the current behavior**.

| Field | Type | Default | Meaning |
| --- | --- | :---: | --- |
| `before_copy` | `Option<bool>` | `false` | Confirm before a copy starts |
| `before_move` | `Option<bool>` | `false` | Confirm before a move starts |
| `before_delete` | `Option<bool>` | **`true`** | Confirm before a delete that sends items to the Recycle Bin |
| `before_permanent_delete` | `Option<bool>` | **`true`** | Confirm before a permanent deletion (#862) |
| `ask_transfer_destination` | `Option<bool>` | `false` | Show the destination input dialog for a dual-pane copy / move too (the initial value is the opposite pane; #1403) |
| `unmarked_action` | `Option<String>` | `"operate"` | What happens when an operation key is pressed with no mark. `"operate"` / `"mark"` / `"nothing"` |

```toml
[confirmations]
before_copy = true
before_move = true
before_delete = false
before_permanent_delete = true
ask_transfer_destination = true
unmarked_action = "mark"
```

This is separate from `[file_operations]` ([1.18](#118-copy--move-behavior-file_operations))
because that section is about "what to preserve while carrying items", and this one is about
"where to stop and ask". The settings dialog lines up the side that **adds** confirmations (this
section) and the side that **removes** them (unattended mode) under "Confirmations".

#### Confirmation before an operation (`before_*`)

- **Every default is the current behavior.** Only the two delete toggles are `true`, because the
  delete confirmation has always been shown; for those, the toggle **removes** confirmations. For
  copy / move it is the other way around: the toggle adds a confirmation to the default `false`.
  The three modes of Files ("Always / Permanent delete only / No confirmation") can be expressed
  by the combination of the two delete toggles.
- **The copy / move confirmation sits at the merge point of transfers (`submit_transfer`).** It
  appears not only for copy / move from keys and menus but also for **internal / external drag &
  drop, paste from the clipboard, a transfer to a bookmark, and moving the selection to a new
  folder (#1412)**. Placing it per entry point would bring back a missed spot every time an entry
  point is added (the same pattern as #1672).
- **Only for a drop from outside, the confirmation is not posted but waited for on the spot**
  (#1957). The confirmation on the other routes is posted as an `AppMessage` and opened from there
  (because `MessageBoxW` cannot be shown while holding `&mut WindowState`;
  `tests/modal_dialog_borrow_test.rs`), but **the return value of `IDropTarget::Drop` becomes
  the `DROPEFFECT` that is handed straight back to the drag source**. If it returned without
  waiting for the answer, an operation that was reported as "not accepted" would be executed
  later — if the drag source sees the rejection and cleans up its temporary data, or the user
  thinks the items are gone and drags them again, the source disappears or the job is submitted
  twice. This route can wait synchronously because `Drop` is a COM call and is not inside the
  borrow of `wnd_proc` (`handle_external_drop` splits the borrow into 3 sections). The gatekeeper
  predicate and its wording are shared with the merge point, so **the way the setting is read
  never differs between routes**.
- **However, "there is one merge point" is not the whole story.** There are 3 other routes that
  submit transfer jobs directly (recounted in #1916). **Whoever adds the next gatekeeper to the
  merge point must decide, for each of those 3, whether it needs it** — adding one without
  deciding gives the same setting a different meaning per route. The list is kept in the
  **comment at the top of the body** of `submit_transfer_with_policy` (the very place where
  someone adding a gatekeeper will be editing), and `tests/transfer_convergence_test.rs` counts
  them by AST and binds them. When a 4th one appears the test turns red and does not pass until
  it is decided whether to add it to the list or to move it to the merge point — the `request_*`
  functions that `JobManager` exposes to callers (including those with restricted visibility such
  as `pub(crate)`) mirror the full set, so **when a new transfer-type job is added, the test does
  not pass until "is this a transfer?" is classified**.
- **The reverse transfer of an Undo does not show it** (exception 1). `UndoController` submits
  jobs directly without going through `submit_transfer`. As with not applying unattended mode
  (#1448) to a reverse transfer, an Undo is the rewinding of an operation the user has already
  answered once.
- **Only "Move selected items to a new folder" (#1412) asks after the folder has been created.**
  This route submits the transfer after receiving the completion notification of `create_dir`
  (`move_into_created_dir`). If the user declines, an empty folder remains — the creation itself
  was a separate operation that the user executed by typing a name, so it is not rolled back (the
  same treatment as "no automatic rollback" in #543 / #544).
- **It does not apply to folder sync (#940)** (exception 2. **Decided to be a permanent
  exception**; #1916). What is executed does not reduce to `(sources, dest)`: the plan is "groups
  of copies split per destination + groups of mirror deletions", and **the order, in which the
  deletions are flowed first,** matters (if the order is reversed in a replacement of a different
  kind, the deletion takes away the file that was just placed). The merge point can only express a
  transfer with a single destination, so moving the sync there would mean splitting it into N
  jobs, which would break the overall progress, the cancellation and the ordering guarantee all
  together. Not stacking a confirmation is part of the decision too: before it runs, the sync
  **shows the whole list of differences and asks for approval** — a stronger confirmation than
  "N items will be copied", so stacking one would ask the same question twice (the same treatment
  as regarding the destination input dialog of extract / compress as the confirmation).
- **Duplicate (#1427) does not pass through the merge point, but `before_copy` does apply**
  (exception 3). `submit_duplicate` throws `request_duplicate_items_probing` directly — what it carries
  is not `(sources, dest)` but a new name per item, so it cannot be moved there — so **only the
  confirmation was added to the approval function `confirm_duplicate` on the submitting side**
  (#1924). What decides it is not the number of items but **whether a dialog that doubles as the
  approval is shown**.
  - **1 item**: the name input dialog is shown and doubles as the approval, so no confirmation is
    stacked (the same reason extract / compress have no dedicated toggle).
  - **Several items**: names are not asked, so nothing doubles as an approval. Only when
    `before_copy` is on, it asks "Duplicate N items?". The toggle that is consulted is the copy
    one because duplicate is treated as a copy internally too (the progress label, `copy_acl`,
    and `is_move: false` of the tag follow-up).
  - With the default (`before_copy = false`), **nothing is added for either count**, as before.
    Before #1924, even a user who set `before_copy = true` explicitly got no confirmation for
    several items only, so **only the larger count went unasked**.
- **It does not apply to permanently deleting items inside the Recycle Bin (#1600) or to emptying
  the Recycle Bin (#1326).** In both, the shell's `delete` verb / `SHEmptyRecycleBin` shows its own
  confirmation, which cannot be suppressed even with `CMIC_MASK_FLAG_NO_UI` set (measured in
  #1765). The setting cannot remove it, so it is outside the toggles.
- **There are no toggles for extract / compress.** Both always show the destination input dialog
  before running, so the role of a confirmation is already fulfilled (a single Enter equals the
  current behavior). Stacking one would ask the same question twice. Note that "Extract from
  inside an archive" (#1364) passes through the merge point of transfers, so the copy toggle
  applies.
- The decision is looked up **after** `permanent` has been lowered. If a file system that cannot
  guarantee permanent deletion is mixed in, the delete falls back to a normal delete (#862 /
  #1757), so the toggle is chosen by the kind of delete that is actually performed.

#### Destination confirmation (`ask_transfer_destination`)

- Default off = the current behavior (with two panes, the items are submitted to the opposite pane
  immediately). When on, the destination input dialog is shown even with two panes. The initial
  value is the current folder of the opposite pane. Pressing Enter as it is gives the same result
  as today. With one pane the dialog was always asked, so nothing changes.
- It is read at one place, the **entry point** of transfers
  (`FileOperationController::handle_transfer_paths`), not at the merge point
  (`submit_transfer`). It concerns the time before the destination is decided, and it does not
  apply to routes where the operation itself decides the destination, such as D&D, paste, a
  transfer to a bookmark, and "Move selected items to a new folder". To stop before a D&D runs,
  use `before_copy` / `before_move` (above) — those are also shown for a drop and state the
  number of items and the destination (the "confirmation for D&D too" requested by a later
  comment on #1403 is satisfied by them).
- It is independent of `before_copy` / `before_move`. When both are on, the confirmation is shown
  after the destination is entered (the same way they stack today with one pane; the treatment
  "the dialog doubles as the confirmation", as with extract / compress, is not applied).
- The dialog has a "Conflict" combo box (#2017), where the policy for same-name conflicts for that
  one transfer only can be chosen. The initial value is `[file_operations] unattended` (see the
  `unattended` section above).

#### Default behavior when nothing is marked (`unmarked_action`)

| Value | Behavior |
| --- | --- |
| `"operate"` | Use the item under the cursor as the target as it is (**default, the current behavior**) |
| `"mark"` | Only mark the item under the cursor and do not start the operation. Pressing again runs it |
| `"nothing"` | Do nothing |

- **It applies only to the file-operation commands that consume the mark set as their target.**
  The table of targets lives at one place, `MARK_CONSUMING_COMMANDS` in `command_handler.rs`, and
  the gatekeeper is applied at the merge point of `WM_COMMAND` (`CommandHandler::handle`). The
  menu bar, the command bar, the palette and the key bindings all merge there, so one gatekeeper
  and one table are enough.
- What is left out: (1) read-only commands (showing information, copying a path, finding
  duplicates), (2) commands specific to the single cursor item (open, edit, viewer, in-place
  rename), (3) paste (what is carried is the clipboard contents), (4) tags (they do not touch the
  file itself, and the same key removes them).
- When the tree has the focus, **only the commands whose target follows the focus pass through**
  (`MarkTarget::FollowsFocus` in the table). The target then is the tree node itself, and the
  concept of a mark does not exist there. **A command whose target is fixed to the list
  (`MarkTarget::ListOnly` = duplicate, split, join, change attributes, change timestamps) works
  regardless of the focus** — they read `panes[active_idx]` directly, so even when run with the
  tree selected, the target is the mark set of the list. Letting all of them pass uniformly would
  make a duplicate pressed with the tree focused duplicate the unmarked cursor row as it is (a
  review finding of PR#1914). The tree versions of change attributes / change timestamps are
  **separate commands**, `IDM_TREE_ATTRIBUTES` / `IDM_TREE_TIMESTAMP`, which do not look at marks
  and so are not in the table.
- **One command does not necessarily have one way of taking its target.** Extract
  (`IDM_FILE_EXTRACT`) branches to `extract_from_open_archive` when the current location is inside
  an archive, where it uses `pane_selection_entries` = fixed to the list (because the tree can
  point at a folder outside the archive), and uses `get_selected_paths` = follows the focus when
  outside an archive; it changes with the context. The table mirrors this branch by branch as
  `MarkTarget::ListOnlyInArchive` — classifying it by looking at only one side would make the
  gatekeeper disagree with the actual target taking in the context of the other side.
- Even with `"mark"`, **`..` (the parent folder) is not marked**. `..` is not a target of file
  operations (#1274), so the result is the same as `"nothing"`.
- **Graying out of commands does not look at this setting.** `CommandContext` is rebuilt every
  time the selection moves, a hot path (#1266), and mixing a settings read into it would put a
  TOML parse on the UI thread for every arrow-key stroke. This also agrees with the policy of
  #1274 to take the side with less harm than "it can run but cannot be pressed".
- The setting is **not cached** (`WindowState::confirmation_policy`). It is read again on the spot
  when the value is needed, so it takes effect from the first time right after it is changed in
  the settings dialog. The flip side is that **it is not read when it is not needed** — the
  gatekeeper resolves it only after it knows that there is not a single marked item to check, and
  does not read it on the normal route where items are marked (#1917). Copy / move / delete have
  another reader, the confirmation before execution (`before_*`), but for the other
  mark-consuming commands (duplicate, change attributes, compress, …) this gatekeeper is the only
  reader, so if there are marks it is not read even once during that command.

Implementation: `src/domain/confirm_policy.rs` (defaults, interpretation of spellings,
`ConfirmationPolicy`) ·
`src/domain/config.rs` (`ConfirmationsConfig`) ·
`src/presentation/windows/window_state/state.rs` (`confirmation_policy` = **the one place that
reads the setting**) ·
`src/presentation/windows/window_state/file_operation_controller/operations.rs`
(the gatekeepers of `confirm_transfer` and `delete_paths_inner`) ·
`src/presentation/command_handler.rs` (`MARK_CONSUMING_COMMANDS` and `passes_unmarked_gate`) ·
`src/presentation/dialogs/settings_dialog/category/panel_confirm_before.rs`.

---

### 1.20 Where to open at startup (startup_location / startup_folder)

Where to open when NextFiler starts (#1472). A config file that has neither key is treated as the
default (restore the previous session = **the current behavior**). The keys sit in the `[window]`
section because the things this setting acts on / overrides (`left_tabs` / `left_pane_path` /
`is_dual_pane`) and `new_tab_location`, a "location policy" of the same shape, are there.

| Value | Where it opens |
| --- | --- |
| `"restore"` (default) | Restore the panes / tabs exactly as they were at the last exit (the behavior from before #1472) |
| `"folder"` | Open `startup_folder` in a single tab |
| `"home"` | Open the Home view (`home://`) in a single tab |

```toml
[window]
startup_location = "folder"
startup_folder = "D:\\work"
```

- **An unknown spelling falls back to the default (restore)** (the same convention as
  `new_tab_location`, #1261). It is held as a string rather than an enum so that a typo does not
  make **the whole config file fall back to defaults** (`ConfigRepository::load` treats a
  deserialization failure as a fallback of the whole config).
- **When it is `"folder"` but `startup_folder` is unset or only whitespace, it falls back to
  restore too.** A "fixed folder" with no destination would just open `C:\` at every startup,
  which has no meaning the user chose. This decision is held at one place,
  `AppConfig::startup_location()`, and consumers only receive combinations that hold.
- The fixed folder and Home open **the same location in both the left and right panes** in a
  single tab. The dual-pane split (`is_dual_pane`) and the visibility of the tree and bars are
  layout, so they are restored regardless of the mode.
- When the fixed folder **does not exist**, `C:\` is opened (the same as when a restored path does
  not exist). `Path::exists()` is not used to check existence (a network path that cannot be
  reached freezes startup for tens of seconds; #1198). A pseudo path such as `drives://` or
  `tag://{id}` has no entity on the file system, so it is not put through this cut-off.
- If the fixed folder points at an **archive**, the root of its contents is opened (the same rule
  of #1212 as the address bar). A directory that happens to be named `foo.zip` is not treated as an
  archive (the decision is based on the entity, not the extension).
- **The session is saved regardless of the mode.** This is so that, when the mode is switched back
  to restore, the user can continue from the previous session.
- For a launch where a location was passed by startup arguments (`argv` / IPC), it navigates to
  that location after opening with this setting (because `IpcCommand` is processed after the
  window is created).
- In the settings dialog, "General > Startup" has radio buttons and a folder input field. The input
  field and "Browse..." are enabled **only while the fixed folder is selected**.

Implementation: `src/presentation/windows/window_state/startup_tabs.rs` (the decision that
determines the tab list from the mode, and the interpretation of archives) ·
`src/presentation/windows/window_state/initialization.rs` (building the panes) ·
`src/presentation/dialogs/settings_dialog/category/panel_startup.rs`.

### 1.21 Editor (editor)

The explicit specification of the editor opened with the `E` key, and how it behaves when several
items are selected with checks (#1490). An old config that lacks the whole section behaves as "no
explicit specification, one cursor row" = the behavior up to #1886.

| Field | Type | Meaning |
| --- | --- | --- |
| `command` | `Option<String>` | The **prefix** of the command line that starts the editor. Unset or only whitespace means "no explicit specification", and `E` falls back to the Windows `edit` verb |
| `multiple` | `Option<String>` | The behavior with several items selected. `"focused"` (default) / `"together"` / `"separate"`. An unknown string falls back to the default |
| `confirm_threshold` | `Option<i64>` | Confirm before launching when the number of targets is **at least** this. Unset is the default 10, `0` means no confirmation. Clamped to 0–100000 when read |

```toml
[editor]
command = '"C:\Program Files\Microsoft VS Code\Code.exe" -n'
multiple = "together"
confirm_threshold = 10
```

- The way to write `command` follows **exactly the same convention** as the [viewer](#16-viewer-viewer)
  — the value is a prefix, which is placed at the head as it is at launch, and the target path
  enclosed in quotes is appended at the end. Therefore an entry with arguments works as it is, and
  quoting on the prefix side is the user's responsibility. Both the assembly and the launch share
  one place, `src/infrastructure/external_app_launch.rs`, so that "a way of writing that works with
  `V` does not work with `E`" cannot happen. The per-extension dispatch (#1358 / #1384) is planned
  to follow the same convention.
- The default of `multiple` is `"focused"` (= keep the status quo) because `E` was consistently
  one cursor row until #1886. Changing the default would **silently change the behavior of
  environments where the setting was never touched**.
- **`"together"` holds only when `command` is specified.** The `edit` verb (`ShellExecuteW`) takes
  only one file at a time, so without it the behavior is the same as `"separate"`. However, **only
  the launch decision is folded**, and the config value is kept as it is — folding it here would
  make the selection of the combo box change to a different value just by clearing the explicit
  specification and reopening the settings dialog.
- What `confirm_threshold` counts is the **number of files**, not the number of processes started.
  Even for the one process of `"together"`, handing it 500 files is still an accident. The default
  of 10 is set toward the lower of the track record of other file managers (As/R 16 items, One
  Commander 3.108.0 10 items) — an over-eager confirmation can be removed with `0`, but the 30
  processes that were not asked about can only be closed afterwards.
- The type is `i64` so that, even if a negative value or a value of the wrong order of magnitude is
  written, **only this key** is absorbed by clamping. A narrower type would make the
  deserialization of the whole `AppConfig` fail with one out-of-range line, and
  `ConfigRepository::load` would put the entire config back to defaults (the same reason as
  `panes.inactive_opacity`).
- Emptying the input field in the settings dialog saves `command = ""` (because removing the key
  would leave the old value). An empty string or only whitespace is folded to unspecified by
  `AppConfig::editor_command()`.
- Selecting too many with `"together"` hits the command line limit of `CreateProcessW` (32,767
  characters including the terminating NUL). It is refused with a dedicated message **before
  trying to launch** — handed over as is, process creation itself would fail, nothing would open,
  and the message "Could not open with an external app (…)" would **read as if the registered
  editor were at fault**. The decision is per launch, so the same selection can be opened with
  `"separate"`. `confirm_threshold` only confirms the number of items and does not look at the
  length.
- When nothing is launched (a folder, the Recycle Bin, a file system that cannot hand items to an
  external app, a row whose source cannot be resolved, a command line that is too long) and when a
  launch fails, the reason is shown in a toast instead of doing nothing. For the details of the
  decision, see [the "Edit" section of commands.md](commands.md#edit).

Implementation: `src/infrastructure/external_app_launch.rs` (assembling the command line and
launching; shared with the viewer) ·
`src/presentation/windows/window_state/file_execute_controller.rs` (the targets, the refusal
conditions and the gate on the item count) ·
`src/presentation/dialogs/settings_dialog/category/panel_editor.rs` (the settings UI) ·
`src/presentation/dialogs/settings_dialog/category/executable_prefix.rs` (the common part of
"Browse..." and quoting).

---

### 1.22 Batch rename presets (batch_rename_presets)

Save the full set of settings of the Batch Rename dialog
([the "Batch Rename" section of commands.md](commands.md#batch-rename)) under a name, so that from the next
time on it can be recalled just by choosing the name (#1452).

```toml
[[batch_rename_presets]]
name = "Photo numbering"
name_template = "photo_{counter}"
seq_start = 1
seq_width = 3

[[batch_rename_presets]]
name = "Spaces to underscores, lowercase"
name_template = "{name}"
search = " "
replace = "_"
case_mode = "lower"
extension_scope = "full-name"
```

| Key | Type | Meaning |
| --- | --- | --- |
| `name` | `Option<String>` | The name shown in the drop-down. **An entry with a blank name is not shown in the list** (it would be an item that cannot be chosen) |
| `name_template` | `Option<String>` | The name template (contains tokens such as `{name}` / `{counter}`; #1386). **An entry that has this key is the new format**; an entry without it is reinterpreted as the old format below |
| `extension_scope` | `Option<String>` | How the extension is treated. `"stem"` (the extension is not included in the target) / `"full-name"` |
| `search` / `replace` | `Option<String>` | The search string and the replacement string of the replacement. If the search string is empty, nothing is replaced |
| `search_mode` | `Option<String>` | How the search string is interpreted. `"fixed"` / `"wildcard"` / `"regex"` |
| `ignore_case` | `Option<bool>` | Replace without distinguishing upper and lower case |
| `seq_start` / `seq_step` / `seq_width` | `Option<u64>` | The default start value, step and zero-padding width of `{counter}` (the "Counter" row of the dialog) |
| `pad_enabled` | `Option<bool>` | Whether to apply the digit-alignment stage (#1386). Unset is false |
| `pad_auto` | `Option<bool>` | Make the alignment width automatically follow the maximum number of digits among the names that take part in the alignment |
| `pad_width` | `Option<u64>` | The fixed number of digits for the alignment (used only when `pad_auto` is false) |
| `pad_target` | `Option<String>` | The target of the alignment. `"all"` / `"first"` / `"last"` / `"nth"` |
| `pad_nth` | `Option<u64>` | The n when `pad_target = "nth"` (**1-based**) |
| `case_mode` | `Option<String>` | Upper / lower case conversion. `"none"` (no change) / `"upper"` / `"lower"` / `"title"`. In the new format, unset or unknown is `"none"` |
| `operation` | `Option<String>` | **Old format only, read-only**. `"replace"` / `"sequence"` / `"pad"` / `"case"` |
| `seq_prefix` / `seq_suffix` | `Option<String>` | **Old format only, read-only**. The prefix and suffix of the counter |

**Reinterpretation of the old format (before #1386)**

An entry without `name_template` was saved by an exclusive dialog in which only one operation could
be chosen, and only the operation named by `operation` took effect. When it is loaded, **only the
stage of that operation** is enabled, and the values that were saved along with it for the other
operations (the search string of the replacement, the kind of case conversion, and so on) are not
applied — loading them as they are would make stages that originally had no effect take effect at
the same time and change the name.

| `operation` | Reinterpretation |
| --- | --- |
| `"replace"`, unset or unknown | Name `{name}`; the replacement is the saved values; no alignment; case is not changed |
| `"sequence"` | Name `<seq_prefix>{counter}<seq_suffix>`; the search is empty; no alignment; case is not changed |
| `"pad"` | Name `{name}`; the search is empty; with alignment; case is not changed |
| `"case"` | Name `{name}`; the search is empty; no alignment; `case_mode` (unset or unknown is `"upper"`) |

The start value, step and number of digits of the counter, the search mode, the width and target of
the alignment, and how the extension is treated are always read from the saved values.
If the old-format `seq_prefix` / `replace` contained characters such as `{name}` / `{ext}` /
`{counter}`, they are read as tokens from #1386 on (if the specification cannot be read, as in
`{name:x}`, the dialog shows the reason and stops the run). **Saving again writes the new format**,
and does not write `operation` / `seq_prefix` / `seq_suffix`.

**Conventions**

- **One preset holds the whole input, not only the fields of the stages that are in effect.** Every
  value the user settled on while switching between stages is part of that preset, and it is what
  is expected to come back in full when the preset is recalled.
- **The choices are held as strings, not as an enum.** If a single wrong spelling made the
  deserialization of the whole `AppConfig` fail, the settings that fell back to defaults would
  overwrite the original at the next save (the error-handling policy of
  [2.2](#22-read--write-flow), and the same reason as `last_compress_format`). **A missing item or an
  unknown spelling falls back to the default for that item only.**
- The order = the saved order, and it is the order of the drop-down. Saving under the same name
  replaces the contents **at that position** (it does not move to the end).
- Names are compared after trimming surrounding whitespace, and **case is distinguished** (it is a
  display name the user chose, so `Photos` and `photos` are different things).
- An entry without a name and entries with a duplicated name (which can be made by writing by hand)
  are folded when loading. However, **the folded result is written back only when the user saves
  or deletes**; merely opening the dialog does not touch the original.
- **The container is not shared with the
  [mark pattern presets](#125-mark-pattern-presets-mark_pattern_presets) or the
  [saved filter presets](#133-saved-filter-presets-saved_filters).**
  The only thing the three have in common is the "name"; their contents are unrelated to each
  other. Mixing them into one array would let a schema change on one side drag the loading of the
  other with it. Only the manners of a named list (the 3 points above) are aligned, and they were
  extracted into `domain::named_presets` when the second request (#1487) arrived.

### 1.23 Dispatching the apps to open with (open_rules)

Specifies the app used when opening a file with `X` (execute), Enter, double-click, or right-click
"Open", per file-name pattern (#1358). **The Windows file associations are not rewritten** —
`[[open_rules]]` is a table laid over the associations, and when no row matches, it falls to
exactly the same route as before #1358 (according to the capability of the file system where the
item lives).

`LaunchRuleConfig` (one element of `[[open_rules]]`; **the same type** as `[[viewer.rules]]`):

| Field | Type | Meaning |
| --- | --- | --- |
| `patterns` | `Option<String>` | The file-name patterns to target. If written as a mask (a form containing `*` / `?`), several can be written separated by `;` |
| `command` | `Option<String>` | The **first** prefix used when this row matches. It is written the same as `[viewer] command` |
| `commands` | `Option<Vec<String>>` | The **second and later** prefixes (#1919). They are lined up after `command`. A row that ends up with 2 or more in total shows a selection menu when opening. Unset and an empty array mean the same (the key disappears altogether when written out) |

```toml
[[open_rules]]
patterns = "*.md;*.markdown"
command = '"C:\tools\marktext.exe"'
# If a second and later ones are written, a menu to choose which one to open with is shown (#1919).
commands = ['"C:\Program Files\Microsoft VS Code\Code.exe"', 'notepad.exe']

[[open_rules]]
patterns = "*.log;*.txt"
command = '"C:\tools\largefileviewer.exe" -readonly'
```

- The **resolution order** is "the first row that matches, looking from the top". The decision is
  held by `LaunchRules` (`src/application/launch_rules.rs`) alone, and it is **the same table** as
  the dispatch of the viewer ([1.6](#16-viewer-viewer)). How the patterns are read
  (`NameMatcher`, the regular expression of `m/…/`, `;` separation, partial match when there is no
  wildcard) is also as written there; writing `log` also hits `catalog.txt`.
- **If the matched row has 2 or more prefixes, a selection menu is shown at run time** (#1919). The
  order is `command` → `commands` as it is.
  - **It is not made a form that "collects all matched rows".** A pattern is a partial match unless
    it contains a wildcard, so it commonly happens that **two unrelated rows hit the same name**,
    like a `log` row and a `*.txt` row — with the collecting form, a two-way choice the user does
    not remember writing would appear every time `catalog.txt` is opened. With the form that lines
    them up inside a row, the menu appears only when the user wrote the combination they want to
    choose from.
  - The length-excess decision (below) is made **after choosing**, per candidate. Dropping it
    before lining them up would make "an app I thought I registered is not in the menu" — a
    disappearance whose cause cannot be read.
  - The menu appears at the **upper left of the list of the active pane** (it is also opened from
    the keyboard, so it is not placed at the cursor position). The first 9 get number keys. If it
    is closed with `Esc`, nothing is launched.
  - Candidates beyond 64 (the width of the command id band) are not put in, and the menu **states
    explicitly how many were omitted**.
- The difference from the viewer is that **there is no fallback field**. `V` has a dedicated slot,
  so when nothing matches it can only fall to `[viewer] command`, but here the place it falls to
  is the Windows association = outside the settings, and there is no need for a field to enter it.
- **It applies only to items for which an OS path can be handed to an external process.** For
  items in the cloud, inside an archive, in a pseudo file system, in the Recycle Bin, or in the
  shell namespace, the dispatch is **not consulted** and it falls to the conventional route
  (Office URI / browser / "there is nothing to open with"). If it were consulted, an unlaunchable
  combination would arise: the pattern hits but there is no path to hand over.
- A `.lnk` / `.url` is looked up in this table **after its target has been resolved**, but the
  name that is matched changes with where the `.lnk` lives. If the target is a folder, it
  navigates inside the pane (#1054 / #1055); if it is a file, it splits into two.
  - A **`.lnk` on a local physical path** (`FileTargetMode::ExecuteLink`) hands the `.lnk` itself
    to the shell, so what is matched is **the name of the `.lnk`**. Extracting the target and
    launching it by ourselves would lose the arguments, working directory and show state that the
    `.lnk` holds (a shortcut pointing at `foo.exe --flag` would turn into a plain launch of
    `foo.exe`), so the design of #1062 is respected as it is. Even if a `*.md` row is written, a
    shortcut to `report.md` is opened by the association, and writing a `*.lnk` row dispatches the
    shortcut itself.
  - A **`.lnk` on a remote file system** (`FileTargetMode::ExecuteTarget`) cannot hand the `.lnk`
    to the shell and directly executes the local path after resolution, so what is matched is
    **the name of the target** — this branch opens the target file itself, so it could not be
    explained unless it opened with the same app as when it is opened directly from the list.
- When the assembled command line exceeds the `CreateProcessW` limit of 32,767 characters, **it
  does not fall to the association but tells the user with a toast**. Falling would give "I wrote
  a dispatch but it opened in the default app", which is indistinguishable from the setting not
  working (the same convention as #1490 / #1384).
- A row lacking `patterns`, and a row with **no usable prefix at all**, are dropped by
  `AppConfig::open_rules()` (they are not removed from the config). The reason is the same as in
  [1.6](#16-viewer-viewer). The decision is not made by the presence of `command`, because a
  row that emptied `command` and wrote only `commands` also has something to open with (#1919).
- Deleting all the dispatch in the settings dialog saves `open_rules = []` (because removing the
  key would leave the old value).
- It does not apply to folders. With `X`, when the cursor is on a folder it moves into it ([the
  "Execute" section of the command spec](commands.md#execute)), so it never enters the route that
  consults this table.
- **For an archive (`FileType::Archive`), only `X` applies.** Enter / double-click / right-click
  "Open" **go into** the archive (the activation route of `listview_notify_handler` /
  `navigation`) and do not go through `open_file_item`. The division since #1718, that `X` is
  "execute" and going inside is the job of the activation side, applies as it is. Therefore a row
  with `patterns = "*.zip"` works only with `X`.

Implementation: `src/application/launch_rules.rs` (the dispatch table; shared with the viewer) ·
`src/infrastructure/external_app_launch.rs` (assembling the command line and launching; shared with
the viewer / editor) ·
`src/presentation/windows/window_state/file_execute_controller.rs` (the decision is
`open_rule_action`. It is called from one place, `launch_by_open_rule`, and there are 2 routes into
it: `open_directly` (`X` / Enter / double-click / right-click "Open") and the branch of
`handle_shortcut_resolved` that directly executes the target of a `.lnk` on a remote file system
(#1062)) ·
`src/presentation/windows/window_state/open_with_menu.rs` (the selection menu when there are 2 or
more, #1919) ·
`src/presentation/dialogs/settings_dialog/category/panel_open.rs` (the settings UI) ·
`src/presentation/dialogs/launch_rule_edit_dialog.rs` (editing one dispatch entry; shared with the
viewer).

### 1.24 Alternating row color (alternating_rows)

In the details (List) view, **lay a faint band on every other row** so that a long row is easy to
follow with the eye (#1430). It is a key of the `[theme]` section, and a config file that lacks
the whole section is treated as the default (no bands).

| Field | Type | Meaning |
| --- | --- | --- |
| `alternating_rows` | `bool` | Whether to lay the bands. Unset is **disabled** (opt-in) |
| `alternating_row_light` | `Option<String>` | The color of the band in the light theme (`"#RRGGBB"`). Unset is the color derived from the tokens |
| `alternating_row_dark` | `Option<String>` | The color of the band in the dark theme. The format is the same |

```toml
[theme]
alternating_rows = true
alternating_row_light = "#F0F0F0"
alternating_row_dark  = "#353535"
```

- **The default is off.** It is an opt-in so that the current appearance does not change (the same
  decision as #1429). ON/OFF is a checkbox in "View › File list" of the settings dialog, and fine
  adjustment of the color is done by editing `config.toml` directly (the same treatment as the color
  override of `file_colors` and `[panes] inactive_opacity`).
- **It applies only to the details (List) view.** In the grid the cells are arranged in a lattice,
  so there is no unit that corresponds to "every other row", and the tree is a place where the
  hierarchy is read by indentation, so bands on every other row would only overlay stripes
  unrelated to the parent-child relationship (File Pilot also limits it to list / column view and
  excludes grid view).
- **While high contrast is displayed, the bands are not laid regardless of this setting** (the same
  decision as #905 / #865 / #1429). The same applies even if a color override is written — colors
  the system does not expect are not mixed in.
- If no color is written, `ColorTokens::list_alternating_fill` is used (the color obtained by
  laying one layer of `SubtleFillColorSecondary` over the content layer). **Light becomes slightly
  darker and dark slightly lighter**, and with the default accent it is `#F0F0F0` (ground
  `#F9F9F9`) / `#353535` (ground `#282828`). It does not follow the accent (the band is a faint
  achromatic film, a system separate from the tint of the accent used for selection and hover).
  The band is weaker than hover — however, **with an achromatic accent the difference narrows to
  1/255 and they are effectively equal** (at the time of #1430 hover collapsed to white and it was
  reversed. #1937 resolved it by putting a lower bound of hue into `accent_wash`. The lower bound
  applies to every accent whose HSV saturation falls below 60%, so even with a hue the actual
  value of the tint moves).
  For details and measured values, see [the "Drawing" section of the ListView spec](../ui/listview.md#9-drawing).
- The color is held as a string, and **an unreadable spelling discards only that key** and falls
  back to the derived color (the same reason as `file_colors` — if it were held as a type, an
  error in one value would make the deserialization of the whole `AppConfig` fail, and
  `ConfigRepository::load` would put the entire config back to defaults).
- `alternating_rows` is a plain `bool` rather than an `Option<bool>` because in this section, which
  has no `skip_serializing_if`, it is **always written out**. An accident in which the key
  disappears when going back from on to off and the old `true` survives (which #1429 avoids by
  explicitly writing `Some(false)`) can no longer happen on the type side.
- **`[theme]` is the only section that 3 panels write** (Theme = mode and rendering effects / Font =
  `font_family` and `font_size` / View = alternating row color). All three read the existing values
  and then replace only their own keys (clone-modify-write), so no value is lost regardless of the
  save order. **Whoever touches this next must recount these three** — since the basis of safety is
  an enumeration, if one item of the enumeration is missing the claim becomes unverified. The
  panels of all categories are created in `on_create`, and `write_to_config` runs on OK even for
  a panel that is not displayed.
- Reflection is done by having [`Theme`] carry the value. `ItemListView::new`, which creates the
  view, and `ItemListView::apply_theme`, which re-applies the theme, **both receive `&Theme`**, so
  the creation of views, the re-application of the theme, a settings change (the whole `Theme` is
  rebuilt) and the high contrast switch are all covered automatically. Distributing the value by
  another route would leave newly created tabs alone without the setting.
- For the priority of overlap (the relationship with selection, hover and the cursor row), see
  [the "Drawing" section of the ListView spec](../ui/listview.md#9-drawing).

Implementation: `src/domain/config.rs` (the 3 keys of `ThemeConfig`) ·
`src/presentation/theme/color_tokens.rs` (the derivation of `list_alternating_fill`) ·
`src/presentation/theme.rs` (`Theme::alternating_row_fill` — the combination of off / high contrast
/ override) · `src/presentation/itemviews/item_list_view/renderer.rs` (drawing the bands and hit
testing).

[`Theme`]: ../ui/theme.md
### 1.25 Mark pattern presets (mark_pattern_presets)

Register the input of Mark by pattern (`G`;
[the "Mark by Pattern" section of commands.md](commands.md#mark-by-pattern)) under a name so that it can be
recalled from the popup of Mark by preset
([the "Mark by Preset" section of commands.md](commands.md#mark-by-preset)) (#1487).

```toml
[[mark_pattern_presets]]
name = "Images only"
pattern = "-F *.jpg;*.png"

[[mark_pattern_presets]]
name = "Numbered photos"
pattern = 'm/^img\d+\.jpg$/'
```

| Key | Type | Meaning |
| --- | --- | --- |
| `name` | `Option<String>` | The name shown in the list. **An entry with a blank name is not shown in the list** (it would be an item that cannot be chosen) |
| `pattern` | `Option<String>` | The same one line (switches included) as typed into the input field of `G`. For the syntax, see [the "Mark by Pattern" section of commands.md](commands.md#mark-by-pattern) |

**Conventions**

- **The contents are held as the raw one line, not decomposed into a parse result.** When the
  syntax is extended, the config schema does not have to be chased, and even if there is one entry
  whose syntax cannot be read, **the list itself can still be opened**. Whether it can be read is
  decided when it is recalled and confirmed, and a toast tells the user.
- The treatment of names (order = saved order; the same name overwrites at that position;
  surrounding whitespace is trimmed and case is distinguished; entries without a name and
  duplicates of the same name are folded when loading) is **the same** as
  [the batch rename presets](#122-batch-rename-presets-batch_rename_presets), and the
  implementation also shares `domain::named_presets`. **Only the container (the config array) is
  separate.**
- Unlike the batch rename presets, registering, deleting and reordering are done in the **settings
  dialog** ("Marks > Presets"). This is because the input field of `G` is a single line of the
  address bar and there is no place to line up fields for registration.
- The folded result is written back only when the user presses OK in the settings dialog; merely
  pressing `G` does not touch the original.

### 1.26 Columns of the details view (columns)

Common settings of the columns of the details view (#1829 / #1422). A config file that lacks the
whole section is treated as the default (open with the saved column widths, and hide columns of
lower priority when the width is insufficient).

| Field | Type | Meaning |
| --- | --- | --- |
| `auto_fit` | `Option<bool>` | Whether to keep fitting all displayed columns to the width of their contents at all times. Unset is **disabled** (opt-in) |
| `auto_hide` | `Option<bool>` | Whether to automatically hide columns, starting from those of lower priority, when the pane is not wide enough (#1422). Unset is **enabled** |

```toml
[columns]
auto_fit = true
auto_hide = false
```

- **The default of `auto_fit` is off.** Because it leaves the current appearance (opening with the
  saved column widths) unchanged, it is an opt-in, like the dimming `panes` and the quick filter
  `filter`. There is an ON/OFF checkbox in "View › File list" of the settings dialog.
- It is **application-wide, not per folder (`folder_views`)**. The value of this setting is that
  "it fits every time at the place opened", so if it had to be turned on folder by folder, the
  [auto-fit on explicit operation](../ui/listview.md#autofit-1499) (in the list view spec;
  double-click on a column boundary / right-click on the header; #1499) would be enough, and the
  point of separating it as a setting would be lost. It is a decision of the same shape as the
  reason `sort` of sorting is application-wide.
- **While it is on, column widths are not written to the config.** Neither the result of auto-fit
  nor a width changed by dragging the header is put into `ViewProperties.column_widths`
  (`stage_pending_widths` stops it). If they were written, "the content width when last seen" would
  accumulate for as many folders as were opened, and a user who went back to off would be left with
  widths they do not remember. The widths saved while it was off are untouched and come back as
  they are when it returns to off (the moment it is turned off in the settings dialog, the resolved
  saved widths are fetched again for all open tabs).
- The trigger for refitting and the measured load are in the [list view
  spec](../ui/listview.md#always-autofit-1829).
- **`auto_hide` is on by default.** What is hidden is only the drawing, and the manual
  show/hide of columns (`visible_columns` of `folder_views`) is not rewritten. When it is turned
  off, the columns at the right edge are cut off outside the pane, as before. The decision rule and
  the priority are in the [list view spec](../ui/listview.md#automatic-hiding-of-columns-1422).

Implementation: `src/presentation/itemviews/item_list_view/autofit.rs` (flag, mark, debounce,
execution) ·
`src/presentation/itemviews/item_list_view/auto_hide.rs` (the flag and decision of automatic
hiding) ·
`src/presentation/windows/window_state/view_settings_controller.rs` (`apply_auto_fit_columns` /
`apply_auto_hide_columns`).

### 1.27 Settings for user commands as a whole (user_command)

Settings that apply to all user-defined external commands regardless of the registration (#1345).
An old config that lacks the whole section is treated as the default.

**This is a section separate from the array of registrations
([1.7](#17-user-defined-external-commands-user_commands)).** `[[user_commands]]` is an array, so there is
no place to put a value that applies to everything regardless of the registration.

| Field | Type | Meaning |
| --- | --- | --- |
| `confirm_threshold` | `Option<i64>` | Confirm before launching when the number of launches is **at least this**. Unset is the default 10, `0` means no confirmation. Clamped to 0–100000 when read |

```toml
[user_command]
confirm_threshold = 10
```

- What is counted is the **number of launches**, not the number of targets. The accident this gate
  guards against is "N processes starting all at once"; with `$MF` (N arguments to one process) the
  process is only one even if the item count grows, so the shape of the accident is different.
  Whether to put a gate on `$MF` was already decided in #1371 as "the purpose is different, so a
  separate Issue", so it is counted as 1 here. This is intentionally different from
  `confirm_threshold` of `[editor]` ([1.21](#121-editor-editor)), which counts the **number of
  files**.
- The default and the upper limit **share the same constants** as `[editor]`
  (`DEFAULT_LAUNCH_CONFIRM_THRESHOLD` / `MAX_LAUNCH_CONFIRM_THRESHOLD`). What they guard is the
  same (external processes started at once), so giving only one of them a different default would
  make an inexplicable difference: "`E` asked but the user command did not".
- The type is `i64` for the same reason as `[editor]`: even if a negative value or a value of the
  wrong order of magnitude is written, **only this key** is absorbed by clamping. A narrower type
  would make the deserialization of the whole `AppConfig` fail with one out-of-range line, and the
  settings would go back entirely to defaults.
- The threshold is **read on the launch-decision side and carried in the plan**. If it were read
  again on the launching side, the decision and the gate could see settings of different
  generations (the same as `EditPlan` of `[editor]`).
- The confirmation is opened **after being posted** (#1957). When the key is pressed the launch plan
  is already fixed, so the recipient only asks and launches, and does not need `WindowState`.

Implementation: `src/domain/config.rs` (`UserCommandOptionsConfig` and the clamp on reading) ·
`src/presentation/windows/window_state/user_command_controller.rs` (`LaunchPlan` carries the
threshold in the plan) ·
`src/presentation/dialogs/settings_dialog/category/panel_user_commands.rs` (the input field).

### 1.28 Where to land after closing a tab (close_tab_focus)

Which tab becomes active after the active tab is closed (#1992). It is held as a spelling in
`close_tab_focus` of the `[window]` section. Unset and an unknown value are both `"right"` = **the
conventional behavior**.

| Value | Where it lands |
| --- | --- |
| `"right"` (default) | The first remaining tab to the right (behind). If there is none, it goes around to the left |
| `"left"` | The first remaining tab to the left (in front). If there is none, it goes around to the right |
| `"first"` | The remaining tab closest to the head |
| `"last"` | The remaining tab closest to the tail |
| `"recent"` | The tab that was active just before (the first remaining one in order of newest activation history) |

```toml
[window]
close_tab_focus = "recent"
```

- **Only "remaining tabs" are chosen.** In a bulk close (close all others / all to the left / all
  to the right) the neighbor of the reference disappears together, so "the tab on the right" means
  *the first tab on the right that **remains***.
- **Left and right fall back to each other.** When the last tab is closed, even "right" goes around
  to the left (otherwise there would be no place to land). This wrap-around is exactly the default
  behavior from before #1992, and `"right"` only makes it selectable by name.
- **Only `"recent"` needs state within the session.** Each pane keeps "the order in which tabs
  became active" in `Pane::activation_history` (a sequence of `Tab::view_id`). It is kept by
  identity rather than by index because the numbers move with reordering and deletion. It is **not
  saved to the config**, so right after startup the history is only the one restored active tab,
  and closing it there falls to the rule of `"right"`.
- **The landing spot is decided at one place** (`tab_ops::next_active_after_close`), and the 2
  closing routes — command / key (`tab_ops::close_tabs`) and a click on the strip
  (`PaneLifecycleController::close_tab`) — go through the same function. The rounding of
  `Pane::remove_tab` only keeps the range and does not choose the landing spot.
- The setting is **read at every close** (the same convention as `window.new_tab_location`). It
  takes effect from the first time right after it is changed in the settings dialog.

Implementation: `src/domain/config.rs` (`CloseTabFocus` and `AppConfig::close_tab_focus`) ·
`src/presentation/keyboard/tab_ops.rs` (`next_active_after_close`) ·
`src/presentation/components/pane.rs` (activation history) ·
`src/presentation/windows/window_state/pane_lifecycle_controller.rs` (the click route on the strip)
· `src/presentation/dialogs/settings_dialog/category/panel_tab.rs` (radio buttons).

### 1.29 Insertion position of a new tab (new_tab_position)

Where in the tab row a new tab is inserted (#1994). It is held as a spelling in `new_tab_position`
of the `[window]` section. Unset and an unknown value are both `"end"` = **the conventional
behavior**. The interpretation of the spelling is held at one place, `AppConfig::new_tab_position`.

| Value | Insertion position |
| --- | --- |
| `"end"` (default) | The end of the tab row |
| `"adjacent"` | Immediately to the right of the active tab |

```toml
[window]
new_tab_position = "adjacent"
```

- **It applies uniformly regardless of the entry point.** A tab added by any of `Ctrl+Insert` / the
  + of the tab bar / an IPC launch / "Open in new tab" (#1418) / duplicating a tab (#1993) follows
  the same rule. Unlike the **location** setting `new_tab_location`, which targets only the route
  of `open_new_tab_in_pane` (`Ctrl+Insert` / + / menu), the insertion position gives priority to
  consistency in "where the added tab appears".
- **Restoring tabs at startup (#1472) is out of scope.** The job of restoration is to put back the
  saved order as it was, and structurally only restoration goes through `Pane::add_tab`, which is
  fixed at the end, and not through `Pane::add_tab_positioned`, which reads the position setting.
- **With `"adjacent"`, tabs opened one after another from the same tab line up to the right in the
  order they were opened.** Inserting next to the reference tab every time would reverse the order,
  so it keeps the tab inserted last and continues to its right (a "chain"). The chain is restarted
  by any of the following: the reference tab changed / the chain's end was closed / the chain's end
  was moved in front of the reference tab.
- **The chain is not split by entry point.** Even if background tabs, foreground tabs and
  duplicates are mixed, those opened from the same reference tab line up in the order they were
  opened. If a route were made that only looks at the chain when reading and does not update it,
  the tab opened next from the same tab would go **to the left of the tab opened earlier**, and
  the reversed order would come right back. A route that opens in the foreground moves to the
  opened tab, so the next time the reference is that tab and the chain naturally restarts.
- The reference tab is the **active tab**. Only duplicating a tab uses the **tab that was clicked**
  as the reference (because the right-click menu (#1734) can be pressed on an inactive tab).
- The setting is **read at every open** (the same convention as `window.close_tab_focus`). It takes
  effect from the first time right after it is changed in the settings dialog.

Implementation: `src/domain/config.rs` (`NewTabPosition` and `AppConfig::new_tab_position`) ·
`src/presentation/components/pane.rs` (`add_tab_positioned` / `adjacent_insert_index`) ·
`src/presentation/keyboard/tab_ops.rs` ·
`src/presentation/windows/window_state/navigation_controller.rs`.

### 1.30 Preview (preview)

When the file stepping of the preview
([the "Advance Preview Through Files" section of commands.md](commands.md#advance-preview-through-files); #1408) reaches the edge of the
folder: whether to continue browsing into the neighboring folder; the auto-advance interval of the
slideshow ([the "Preview Slideshow" section of commands.md](commands.md#preview-slideshow); #2015); and the exclusion
patterns for automatic loading (#1471). A config file that lacks the whole section is treated as
the default (stop at the edge of the folder, 5-second interval, no exclusions).

| Field | Type | Meaning |
| --- | --- | --- |
| `advance_across_folders` | `Option<bool>` | Whether to continue browsing into the neighboring folder when stepping reaches the edge of the folder. Unset is **disabled** (opt-in) |
| `slideshow_interval_secs` | `Option<i64>` | The auto-advance interval of the slideshow (seconds). Unset is **5**. Rounded into the range 1–3600 |
| `excludes` | `Option<Vec<String>>` | Patterns (`*` / `?` / `[...]`) of files that are not loaded automatically even when selected. Unset means no exclusions |

```toml
[preview]
advance_across_folders = true
slideshow_interval_secs = 3
excludes = ['\\*', 'L:\*', '*.iso']
```

- **The default is false.** Stepping changes the current folder of the pane (and also pushes
  history), so it is an opt-in, like `navigation`, the default behavior of movement, and the quick
  filter `filter`.
- When true, reaching the edge of the folder continues browsing into the neighboring folder. When
  false (including unset), it stops at the edge and a toast tells the user.
- It can also be switched from the "Preview" category of the settings dialog.
- Even if an out-of-range value (0, a negative number, or more than 3600) is written in
  `slideshow_interval_secs`, the whole config file is not discarded; it is rounded into 1–3600
  when read (the same convention as `[panes] inactive_opacity`). It is read every time a slideshow
  starts, so a value changed while one is running takes effect the next time it starts. It can
  also be edited from the numeric field of the "Preview" category of the settings dialog, and
  leaving it blank returns it to the default.
- Each element of `excludes` (#1471) is read as a **location** if it contains a separator (`\` `/`)
  or the `:` of a drive, and as a **name** if it does not.
  - Location: `\\*` (everything on the network), `L:\*` (a whole drive), `C:\work\big` (that folder
    itself and everything under it). The matching rule is the same as the exclusion of automatic
    refresh, [`[watch] excludes`](#114-automatic-refresh-watch). A file inside an archive is also matched
    by the location of the archive file (the outermost entity if nested), so `L:\*` also applies to
    the contents of an archive on L:. For the cloud, it hits the internal path of each file system
    (such as `gdrive://*`).
  - A file on a connection file system (SFTP / FTP / FTPS / WebDAV / S3) is matched by both the
    path on the server (`/home/alice/a.txt`) and the URL with the connection target shown in the
    address bar (`sftp://alice@nas.local:22/home/alice/a.txt`) (#2435). The URL always includes the
    port, and includes `user@` if there is a user name, so to exclude per server, write
    `sftp://*@nas.local:*` (`ftp://nas.local:*` for a connection without a user name), putting a
    `:` right after the host name. `*` also crosses separators, so writing something like
    `sftp://*nas.local*` also hits another host such as `nas.local2`, or files of another server
    whose path contains the same string. `sftp://nas.local/*` has no port and so hits nowhere. To
    exclude per scheme, write `sftp://*`. The schemes are `sftp` / `ftp` / `ftps` / `webdav` /
    `davs` (WebDAV over HTTPS) / `s3` / `s3http`, and `webdav://*` does not apply to connections
    of `davs://`. A path-only `/home/*` still hits the same-named path on every connection target,
    as before.
  - Name: `*.pdf` / `*.iso`. It is matched against the whole file name, ignoring case.
- For a file that hit an exclusion, the details (kind, size, modified date and time, attributes) are
  still shown with the values the list holds. The body is loaded with the right-click "Load This
  File" of the preview or with the command `preview-load-excluded`. For the folder information of an
  excluded location, the icon is not fetched either (because `SHGetFileInfoW` at draw time is made
  to wait on a slow share).
- It can also be edited from the multi-line field (one entry per line) of the "Preview" category of
  the settings dialog. A changed exclusion takes effect on the file currently displayed too,
  without selecting it again.

The specification of the whole preview pane is in [preview_pane.md](../ui/preview_pane.md).

Implementation: `src/domain/config.rs` (`PreviewConfig`, `AppConfig::preview_advance_across_folders`,
`AppConfig::preview_slideshow_interval_secs`) · `src/application/preview_exclusion.rs`
(interpreting the exclusions) ·
`src/presentation/dialogs/settings_dialog/category/panel_preview.rs` (the settings panel).

### 1.31 Search (search)

The execution of `search://` (#651). It decides whether a search of a local folder is answered by
the index of the resident voidtools Everything. A config file that lacks the whole section is
treated as the default (use Everything).

| Field | Type | Meaning |
| --- | --- | --- |
| `everything` | `Option<bool>` | Whether to use the Everything index. Unset is **enabled** |

```toml
[search]
everything = true
```

- It has no effect in an environment without Everything (if there is no index, it falls to the
  conventional scan). The resulting set is the same as the scan, and places that Everything does
  not index (network drives, excluded folders) and conditions that the index cannot express
  (`content:` / `empty:folders` / wildcards containing `;` or `[`) automatically switch to the scan
  (a simple mask such as `*.docx` is answered from the index; #2217).
- It can also be switched from "Search > Index" of the settings dialog, where the version of the
  resident Everything is displayed.
- For details, see "Everything backend (#651)" in `docs/dev/development/search_backends.md`.

Implementation: `src/domain/config.rs` (`SearchConfig`, `AppConfig::everything_search_enabled`) ·
`src/presentation/dialogs/settings_dialog/category/panel_search.rs`.

---

### 1.32 Resident operation (resident)

Decides whether closing / minimizing stores the window in the system tray without destroying it
(whether to show a tray icon), and the global hotkey that brings it to the front (#1441). A config
file that lacks the whole section is treated as the default (no tray storage, no hotkey).

| Field | Type | Meaning |
| --- | --- | --- |
| `tray` | `Option<bool>` | Whether the × button and minimize store the window in the system tray instead of closing it. Unset is **disabled** |
| `hotkey` | `Option<String>` | The chord string of the global hotkey that brings the window to the front (stores it in the tray when the main window is in front) (the same format as `[keybindings]`; includes `Ctrl` or `Alt`, and `Shift` only in combination). Unset or an empty string is not registered |

```toml
[resident]
tray = true
hotkey = "Ctrl+Shift+F9"
```

- Automatic launch at Windows sign-in (startup registration) is **not held in this `[resident]`
  section**. The truth is the presence of the value `NextFiler` of
  `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` itself (the absolute path of the executable
  enclosed in quotes with `--tray` appended), and the settings panel reads and writes it directly
  through `StartupRegistrar`. If it were written to the config, "the value in the config" and
  "whether it is actually registered" could drift apart (because, as with other apps, it can also
  be switched from Task Manager), so the config does not hold this state and does not follow it.
  The state of being disabled in the "Startup apps" of Task Manager is a mark on the
  `StartupApproved` side and is managed separately from this.
- The command-line switch `--tray` (`single_instance::TRAY_SWITCH`; the single source of the `Run`
  value and `command_from_args`) decides whether the first window is built while kept hidden,
  based on **whether the tray icon could actually be shown** at startup (the result of calling
  `resident::apply` before building the first window) (`single_instance::first_window_starts_hidden`).
  It is not decided by the `tray` field of the config itself — so that no hidden window with no way
  to bring it back is made when there is no taskbar right after sign-in and
  `Shell_NotifyIconW(NIM_ADD)` fails. The other condition is that **no location to open is
  specified for the first window** — with `--tray --new-window <path…>` the paths are consumed by
  the tab row of the first window and do not go through the IPC bring-to-front
  (`bring_to_front`), so hiding it would leave no window holding the location the user was told to
  open. If the icon could not be shown (even though `tray` is enabled), a `warn` log is written;
  if `tray` is disabled or there is a location to open, a one-line `info` log is written; and it
  falls to a normal launch (the window is shown). For a window that is built while kept hidden, its
  maximized state is carried by the `WS_MAXIMIZE` style rather than by `showCmd` of
  `SetWindowPlacement`, and it appears maximized on restore. "Re-placing at the center of the
  primary monitor" when the saved position is not on any monitor (`center_window_on_primary`; it
  would show the window with `SW_RESTORE` if maximized) is not done for a window built hidden, and
  the position the OS moved it to is used as it is. A launch with only `--tray` (no path) while an
  instance is already running returns `None` from `single_instance::command_to_forward`, sends
  nothing to the existing instance and exits once the pipe is confirmed as the user's own (#3221);
  the existing window is not pulled to the front. If it is not confirmed, this launch goes
  on as the first one would (hidden in the tray).
  `--tray <path…>` with paths is forwarded as usual. An old `Run` value without the switch is
  rewritten with the current executable at every OK in the settings dialog (above), so it is
  brought into line with `--tray` there.
- When tray storage is enabled, ×, `Alt+F4`, the exit confirmation by `Esc`, and minimize hide the
  window without destroying it (it stays in the ledger). Restoring is done by any of a click on the
  tray icon, the global hotkey, or "Open" of the tray menu, which shows all hidden windows and
  brings the last active window to the front. The only things that end the process are the menu bar
  "File > Exit" and "Exit" of the tray menu.
- The global hotkey goes **back and forth** (#2192). When the main window is in front
  (`GetForegroundWindow()` is the main window in the ledger itself; if a modal dialog or the job
  list is in front it falls to the bring-to-front side) and the tray icon is actually shown, pressing
  it stores all displayed windows in the tray. The storing itself is `hide_to_tray`, the same as
  `WM_CLOSE` and minimize (with saving the config); the host window posts
  `AppMessage::HideToTrayRequested` to each main window, and the receiver looks up
  `CloseDisposition` again before letting it through (if the icon has disappeared between posting and
  delivery, it does not hide). A window held down by a modal dialog (`IsWindowEnabled` is false; a
  window that is not in front in a multi-window setup with an overwrite confirmation up, for
  example) is also excluded on the receiving side — unlike × / minimize, a post reaches a disabled
  window too, so hiding it would leave only the dialog floating on the screen. When storage is
  disabled, or when the main window is not in front, it only brings to the front, so a window with
  no way to bring it back is never made. A click on the tray icon and "Open" of the tray menu do
  not go back and forth and always bring to the front. The decision is
  `resident::HotkeyAction::decide`.
- `hotkey` is registered with the OS by `RegisterHotKey`, so it is taken ahead of any window of the
  app. Validation uses the same parser and reserved predicate as `[keybindings]` (modifier + letter
  of incremental search — by default `Shift`+letter and `Ctrl+Shift`+letter — and `Alt+F4` and the
  like are not allowed), and in addition requires "contains `Ctrl` or `Alt`" (a chord of only
  `Shift` is not allowed because it would take the input of capital letters and symbols from the
  whole OS; the hotkey control of the settings panel also rejects the same 2 shapes with
  `HKCOMB_NONE | HKCOMB_S`), and keys that have no name that can be written in the config (numeric
  keypad, OEM symbols) are not let through either. There is no default. If another app holds the
  same chord and `RegisterHotKey` fails, or a hand-written value does not pass validation, a toast
  tells the user both for a change from the settings dialog and at startup (at startup,
  `AppMessage::ResidentApplyFailed` is queued before the loop starts).
- Tray storage works **only while the icon is actually shown**. When there is no taskbar, such as
  right after sign-in, and `Shell_NotifyIconW(NIM_ADD)` fails, × closes as before (so as not to
  make a hidden window with no way to bring it back), and storage takes effect from the moment the
  icon could be shown again by `TaskbarCreated` of Explorer. A toast also tells the user that it
  could not be shown.
- Storing (hiding) also saves the config, as `WM_DESTROY` does. This is to leave the placement and
  the tab row at the moment × / minimize was pressed as the "closed" state, and the maximized
  decision is made by `WS_MAXIMIZE` (`IsZoomed`), which survives even in a hidden window. If Windows
  is signed out / shut down while stored, it is also saved at `WM_ENDSESSION` (#2194; hidden
  windows are covered as long as they are in the ledger).
- Reflection goes through `resident::apply` both at startup and on a settings change, and is
  **idempotent** (only the difference from the previously applied state is applied to the OS). For
  details, see [4. UI reflection routes for settings changes](#4-ui-reflection-routes-for-settings-changes).

Implementation: `src/domain/config.rs` (`ResidentConfig`, `AppConfig::tray_enabled`,
`AppConfig::global_hotkey`) · `src/infrastructure/startup_registration.rs` ·
`src/presentation/windows/resident.rs` · `src/presentation/windows/resident/host.rs` ·
`src/presentation/windows/resident/tray_menu.rs` ·
`src/presentation/keyboard/global_hotkey.rs` ·
`src/presentation/dialogs/settings_dialog/category/panel_startup.rs`.

### 1.33 Saved filter presets (saved_filters)

A container that registers a quick filter / search condition expression under a name (#1451). There
are 4 callers — the lower tier of the "Filter by preset" popup (quick filter), `search-saved-filter`
(search from the current folder), `copy-filtered` / `move-filtered` (carry only what matches the
condition), and `delete-filtered` (send only the files that match the condition to the Recycle Bin; #2240).
For details, see [Commands](commands.md).

```toml
[[saved_filters]]
name = "Large images"
query = "*.jpg size:>=1MB"

[[saved_filters]]
name = "Recently updated"
query = "after:2026-01-01"
```

| Key | Type | Meaning |
| --- | --- | --- |
| `name` | `Option<String>` | The name shown in the list. **An entry with a blank name is not shown in the list** (it would be an item that cannot be chosen) |
| `query` | `Option<String>` | One line of a condition expression in the same token grammar as the quick filter / search (see the token grammar in [3. Search and filtering](../features.md#3-search-and-filtering)) |

**Conventions**

- **The contents are held as the raw one line, not decomposed into a parse result.** The reason is
  the same as for the [mark pattern presets](#125-mark-pattern-presets-mark_pattern_presets)
  — when the syntax is extended, the config schema does not have to be chased, and even if there is
  one entry whose syntax cannot be read, **the list itself can still be opened**. The validity of
  the syntax is settled when it is recalled and `ItemCondition` / `SearchQuery` judges it.
- The treatment of names (order = saved order; the same name overwrites at that position;
  surrounding whitespace is trimmed and case is distinguished; entries without a name and
  duplicates of the same name are folded when loading) is **the same** as
  [the batch rename presets](#122-batch-rename-presets-batch_rename_presets), and the
  implementation also shares `domain::named_presets`. **Only the container (the config array) is
  separate.**
- Registering, deleting and reordering are done in the **settings dialog** ("Filter > Presets").
  This is because the input field of the quick filter / search is a single line of the address bar
  and there is no place to line up fields for registration.
- The folded result is written back only when the user presses OK in the settings dialog; merely
  running a filter / search does not touch the original.

Implementation: `src/domain/config.rs` (`SavedFilterConfig`) · `src/domain/named_presets.rs` ·
`src/presentation/dialogs/settings_dialog/category/panel_saved_filters.rs` (the settings UI).

---

### 1.34 Mouse gestures (mouse_gestures)

Assigns commands to the sequence of directions made by moving up, down, left or right while
holding the right button on the margin of the list / tree (`ItemListView`) (by default; with
`on_items = "gesture"`, also over a row) (#1436). A config file that lacks the whole section is
treated as the default (enabled, the default L/R/U bindings, right-drag takes priority over a
row).

| Field | Type | Meaning |
| --- | --- | --- |
| `enabled` | `Option<bool>` | Whether to enable mouse gestures. Unset is **enabled** |
| `on_items` | `Option<String>` | The default behavior when the right button is pressed over a row. `"drag"` (default; right-drag D&D as before) / `"gesture"` (a press over a row is also a gesture; in that case right-drag D&D from a row is not possible). Unset or an unknown value is `"drag"` |
| `bindings` | `Option<BTreeMap<String, String>>` | A map from gesture notation (`"L"` / `"UD"` etc., a sequence of `U`/`D`/`L`/`R`) to command name. Laid over the default bindings |

```toml
[mouse_gestures]
enabled = true
on_items = "drag"

[mouse_gestures.bindings]
"L" = "go-back"
"R" = "go-forward"
"U" = "go-up"
"LR" = "refresh"
```

- **The default bindings are one stroke each: `L` = back (`go-back`), `R` = forward
  (`go-forward`), `U` = up (`go-up`).** `bindings` is **laid over** the defaults — writing the same
  gesture notation overrides, and making the value an empty string removes that default. Gestures
  that are not written stay at the default.
- **The gesture notation is a sequence of `U`/`D`/`L`/`R`, and a run of the same direction
  (`"LL"`) cannot be written** — the recognizer
  ([`GestureTracker`](../../../../src/domain/mouse_gesture.rs)) merges the continuation in the same
  direction into one stroke, so that shape is never generated, and it is regarded as a hand-typing
  mistake and ignored. The same goes for an empty string and a notation containing characters
  other than `U`/`D`/`L`/`R`.
- **Command name resolution is shared with [`[keybindings]`](keyboard.md)** (looked up in the order
  of built-in command name, alias and old name, and if not found, resolved as an alias of
  `[[user_commands]]`). A command name that cannot be resolved and a gesture notation that cannot
  be parsed have only that entry ignored with `log::warn!`, and do not prevent startup.
- **The decision distance is 24px at 96DPI** (`domain::mouse_gesture::DEFAULT_STROKE_PX_96DPI`,
  scaled in proportion to DPI), and the direction of the larger axis is taken as one stroke.
  **Releasing without a single stroke being established is a normal right-click** (the context menu
  at the press point), and **with one or more strokes but no binding, nothing happens** (no menu
  either).
- **If the press position is on a row that is a drag candidate (a row other than the checkbox, the
  expand glyph and `..`), by default (`on_items = "drag"`) right-drag (D&D) takes priority and a
  gesture does not start.** With `on_items = "gesture"`, a press over a row also goes to the
  gesture, and in exchange right-drag D&D from a row is no longer possible (right-drag from the
  margin never existed under either setting).
- **If not a single binding remains (including when all the defaults are removed with empty
  strings), a gesture does not start even with `enabled = true`**, and the right button returns
  to the conventional route (right-drag over a row, the default-handling menu on the margin).
- **A list-only (`Scope::List`) command is not looked up in the tree, and a tree-only
  (`Scope::Tree`) command is not looked up in the list** (aligned with `[keybindings]`, where "a
  list-only operation does nothing in the tree"). In that case nothing happens, the same as having no
  binding, and the trail chip shows "(Not assigned)". User-defined commands work in both.
- A second press made quickly (`WM_RBUTTONDBLCLK` under `CS_DBLCLKS`) is treated the same as a
  press.
- **There is no key to cancel midway (Esc, etc.).** If you have moved in a direction that has an
  binding, move further in a direction with no binding and then release, and nothing
  happens.
- While tracking, the same window as the info chip (the trail chip) shows the confirmed direction
  sequence (arrows) and the name of the assigned command ("(Not assigned)" if none).
- The tab bar, breadcrumbs and so on are outside this feature (only the `ItemListView` of the list
  and tree).
- The setting is reloaded at startup, and on OK of the settings dialog and on loading the settings
  (`SettingsChanged`) (`binding::reload_from_config`; it is swapped together as one effective
  value with `[keybindings]`, double-click and `[incremental_search]`, #1409). The file is not
  watched.

Implementation: `src/domain/mouse_gesture.rs` (`Gesture` / `GestureTracker`, a recognizer that is
independent of Win32) ·
`src/presentation/keyboard/binding/merge.rs` (`resolve_gestures` = the resolution that lays
`bindings` over the defaults) ·
`src/presentation/itemviews/item_list_view/gesture.rs` (tracking the right-button press, the trail
chip, and posting the execution).

---

### 1.35 Diff tool (diff)

The explicit specification of the external tool to which "Compare with diff tool" (`compare-files`,
[the "Compare with Diff Tool" section of commands.md](commands.md#compare-with-diff-tool)) passes 2 items (#1382). A
config that lacks the whole section means "no explicit specification" and falls to automatic
detection of WinMerge.

| Field | Type | Meaning |
| --- | --- | --- |
| `command` | `Option<String>` | The **prefix** of the command line that starts the diff tool. Unset or only whitespace means "no explicit specification" |

```toml
[diff]
command = '"C:\Program Files\WinMerge\WinMergeU.exe" /u /e'
```

- The way to write `command` follows **the same convention** as the [editor](#121-editor-editor)
  and the [viewer](#16-viewer-viewer): the value is a prefix. It is placed at the head as it is
  at launch, and the left and right absolute paths, enclosed in quotes, are appended at the end
  one by one in this order. The assembly and the launch share
  `src/infrastructure/external_app_launch.rs`. **There is no way of writing that inserts paths in
  the middle of the arguments (the `-diff $F $O` style)** — if needed, register it as a
  [user command](#17-user-defined-external-commands-user_commands).
- **WinMerge detection when unset**: it looks for `WinMerge\WinMergeU.exe` in `%ProgramFiles%` /
  `%ProgramFiles(x86)%` / `%LOCALAPPDATA%\Programs` in order, and launches the first one found
  with `"<path>" /u` (`/u` is the specification not to add to the recent items. Other options are
  not added because tastes differ). It looks only at local disks and does not stop the UI
  thread. The detection result is also shown in the "Diff tool" panel of the settings dialog. If
  neither exists, a toast points the user to the settings.
- Emptying the input field in the settings dialog stops `[diff]` from being written at all (the
  only value is `command`, so even if the whole key disappears no old value remains).
- Examples: for Beyond Compare, `command = '"C:\Program Files\Beyond Compare 5\BComp.exe"'`; for
  VS Code, `command = '"C:\Program Files\Microsoft VS Code\Code.exe" --diff'`.

Implementation: `src/domain/config.rs` (`DiffConfig` / `AppConfig::diff_command`) ·
`src/infrastructure/diff_tool.rs` (detection, command resolution, launch) ·
`src/presentation/windows/window_state/diff_controller.rs` (wiring of target selection, and
launch) · `src/presentation/dialogs/settings_dialog/category/panel_diff.rs` (the settings UI).

---

### 1.36 Pre-check of network reachability (network)

Before enumerating a network share, try to connect to TCP 445 of the server with a short budget
(#1376). If there is no response, it fails with `AppError::NetworkUnreachable` (a toast) without
waiting for the OS's long timeout (about 21 seconds the first time for a UNC on an unreachable IP).
For the mechanism, see [SMB spec §8](../filesystem/smb.md#8-reachability-pre-check-1376). A config file that lacks the whole section is treated as the default.

| Field | Type | Meaning |
| --- | --- | --- |
| `reachability_timeout_ms` | `Option<u32>` | The budget for trying to connect (milliseconds). Unset is **2500**. `0` disables it (leave it to the OS as before). Anything else is rounded into 100–10000 |

```toml
[network]
reachability_timeout_ms = 2500
```

- **The default does not go below 2 seconds.** Windows retransmits the SYN even after receiving a
  refusal of the connection (RST), and it takes about 2.05 seconds until the refusal is returned
  (measured). If the budget is shorter than this, a host that is alive and has closed 445 cannot be
  told apart from "no response", and the enumeration is stopped by mistake as unreachable.
- The interpretation is held at one place, `AppConfig::network_reachability_timeout_ms`. The value
  is distributed to `network_reachability::set_timeout_ms` at startup (before the argv
  classification in `main.rs`, and in `WindowState::new`) and when the settings are applied.
- It is not shown in the settings dialog (config.toml only).

Implementation: `src/domain/config.rs` (`NetworkConfig`) ·
`src/infrastructure/network_reachability.rs`.

### 1.37 Tags (tags)

The `[tags]` section that decides whether file tags (#641 / #1317) are displayed. It is only the
one item `TagConfig { enabled: Option<bool> }`, and a config file that lacks the whole section is
treated as the default.

| Field | Type | Meaning |
| --- | --- | --- |
| `enabled` | `Option<bool>` | Whether to use the tag feature. Unset is **enabled** (`AppConfig::tags_enabled()` is `unwrap_or(true)`) |

```toml
[tags]
enabled = true
```

- **What stops when set to `false`**: the tag badges on rows and the "Tags" column, tags that come
  from metadata rules, the right-click "Tags" menu, the operations to assign / remove tags (those
  triggered from the command palette or `[keybindings]` tell the reason with the toast
  `toast-tags-disabled`), the targets of tag operations in the details tab (#1507), and the "Tags"
  section of the tree. All of them are places that look at `TagState::is_active()` (decided only by
  `enabled` of the settings and the wiring of the store; it does not drop under high contrast) or
  `tags_enabled()`, and the references to the two are the canonical list for completeness.
- **The tags themselves do not disappear**: the actual data of assignments is held by `tags.toml`
  next to the exe (`app_paths::tags_file()`) and is not put in `config.toml`. The settings are
  written back as a whole at exit, so the files are separated so that even one fall of the settings
  to defaults does not lose the tags. Returning from `enabled = false` shows them as before.
- Under **high contrast**, regardless of `enabled`, only the colored dots (badges) are not drawn.
  The tag names, the "Tags" column and the assign / remove menu remain.
- There is no corresponding panel in the settings dialog (`config.toml` only). It has the same
  content as `[tags]` in `config.toml.example`.

Implementation: `src/domain/config.rs` (`TagConfig` / `AppConfig::tags_enabled`) ·
`src/presentation/itemviews/tag_badges.rs` (`TagState`).

### 1.38 Command bar (command_bar)

Decides the commands lined up on the command bar in the header band
([toolbar.md](../ui/toolbar.md)) (#2604). A config file that lacks the whole section is treated as
the default configuration.

| Field | Type | Meaning |
| --- | --- | --- |
| `primary` | `Option<Vec<String>>` | The sequence placed directly on the bar. Unset is the default, `[]` is empty |
| `overflow` | `Option<Vec<String>>` | The sequence stored in the "…" menu. Unset is the default, `[]` is empty |

```toml
[command_bar]
primary = ["go-back", "go-forward", "go-up", "separator", "copy", "move", "rename", "delete"]
overflow = ["new-folder", "toggle-grid", "toggle-hidden", "select-all", "attributes"]
```

The example above is the default configuration itself.

- Each element is a **command name** (the same names and aliases as the command palette and
  [`[keybindings]`](keyboard.md); the separators `-` / `_` and case are ignored), an alias of
  `[[user_commands]]`, or `"separator"` (a divider line; case and hyphens are ignored).
- Each column falls back to the default independently (if only one is written, the other is the
  default). `[]` is empty, and even with 0 primary buttons the "…" alone appears at the head of the
  bar (no rule is drawn). If `overflow` has no command at all, the "…" is disabled (grayed out, and
  unavailable to screen readers too) — because an empty menu would only close immediately.
- **Unknown names, commands that are not in the command palette (not wired to `WM_COMMAND`), and
  duplicates** (the first wins in the order primary → overflow, across both columns) have only that
  entry ignored with `log::warn!`. Consecutive dividers are made one, and those at the head and the
  end are removed.
- **The setting is held as the written string and is not normalized and written back on save**
  (unknown names do not disappear either). The exception is only when the order is changed in the
  panel of the settings dialog, in which case it is rewritten with canonical names by the rules
  below.
- A command with no glyph is drawn with a provisional glyph (a lightning bolt), and a user-defined
  command with the terminal glyph. The display name (tooltip, screen reader, "…") is the alias for
  a user-defined command.
- The id of a user-defined command shares the same naming band as `[keybindings]` / mouse
  gestures.
- It is reflected immediately on OK of the settings dialog (`SettingsChanged`) (no restart
  needed). The child id for assistive technology is the declaration order of the primary button
  row of the effective configuration + "…".
- It can be edited in the settings dialog "Customize › Command bar" (panel index 50; see
  [3.1](#31-overall-structure)) (#2605).
  - Layout: a search edit + a ListView of candidates (icon + name; the wired = `in_palette` built-in
    commands, and the not-yet-placed ones among the user-defined commands that have an alias) +
    the "Add to bar" and "Add to "…" menu" buttons + a ListView of the order (the buttons of the
    bar → the boundary row "▼ Below this: "…" menu ▼" → the contents of "…"; icon + name, which
    doubles as the preview) + the "Move up", "Move down", "Remove" and "Insert separator" buttons +
    the "Reset to default" button + a description label.
  - An addition goes immediately after the row selected in the list on the right (if the boundary
    row is selected and "Add to "…" menu" is used, to the head of "…"; if the selected row is not in
    the same column, to the end of that column). "Move down" at the end of the bar moves to the head
    of "…", and "Move up" at the head of "…" moves to the end of the bar, crossing the boundary.
    Typing in the search field rebuilds only the candidates and keeps the selection on the right.
  - Dividers are always held in the tidied form (no consecutive ones, none at the head or end of a
    column). At positions where tidying would remove it (the ends of a column, next to a divider)
    "Insert separator" is disabled, and a divider that appears at an end or next to another one
    through deletion or movement is removed on the spot — so as not to make a divider that appears
    in the preview but not on the bar, and so as not to rewrite the settings with an operation
    that does not change the appearance.
  - Writing back: if nothing was changed (the same as when opened, in the tidied form), `[command_bar]`
    is not touched (hand-written unknown names stay as they are). When changed, both `primary` and
    `overflow` are rewritten with canonical names (command names, aliases of user commands, and
    `"separator"`). If the result equals the default, the whole section is removed. Hand-written
    unknown names do not remain once changed (the same as editing key bindings).
  - OK reflects without a restart. The candidates for user-defined commands are made from the
    registrations at the time the dialog was opened, so an alias added in the same dialog does not
    appear until it is reopened. If a registration that is already placed is deleted, or its alias
    is changed, in the same dialog, then if the order was changed it is written back with the old
    alias, and is ignored as an unknown name on the next load (the same as editing key bindings).

Implementation: `src/domain/config.rs` (`CommandBarConfig`) ·
`src/presentation/components/toolbar/commands.rs` (`default_layout` / `resolve_layout`) ·
`src/presentation/components/toolbar/commands/draft.rs` (the edit model `CommandBarDraft`) ·
`src/presentation/dialogs/settings_dialog/category/panel_command_bar.rs` (the edit panel).

## 2. Persistence format

### 2.1 Format and location

- **Format**: TOML (serialized with the `toml` crate)
- **File name**: `config.toml`
- **Location**: the **same directory** as the executable (`nextfiler.exe`). The path is decided by
  `infrastructure::app_paths::config_file()` (`data_dir()` returns the parent directory of
  `current_exe()`, and `config.toml` is joined to it). `src/main.rs` only calls it and hands the
  result to `ConfigRepository`. Other data files such as `tags.toml` are derived from the same
  `app_paths` too.
- `config.toml` is a `.gitignore` target (it is user-specific state, so it is not included in the
  repository).
- Backup files may be created in the same directory. `config.toml.bak` keeps one generation of the
  content from before saving, and `config.toml.invalid` is the set-aside of the original that could
  not be read; the app loads neither of them (they are for putting back into `config.toml` by
  hand). For details, see "Backup before saving" and "Notification of the whole-file fallback and
  setting aside the original" in [2.2](#22-read--write-flow).

An example of the TOML representation:

```toml
version = 2
language = "ja"
registered_folders = [
    { path = "C:\\Users\\user\\Documents", label = "Documents" },
    { path = "D:\\Archive" },
]
pinned_folders = ["file:///C:/Users/user/Desktop", "gdrive://root:Google%20Drive"]
zip_filename_encoding = 932

[window]
x = 100
y = 100
width = 1280
height = 800
is_maximized = false
is_dual_pane = true
show_tree_view = true
show_toolbar = true
show_folder_bar = false
show_status_bar = true
splitter_pos = 0.5
tree_splitter_pos = 0.25
preview_visible = true
preview_width = 320
side_pane_tab = "details"
collapsed_tree_sections = ["drives://"]
new_tab_location = "home"
new_tab_find_existing = "pane"
new_tab_position = "adjacent"

[theme]
mode = "dark"
font_family = "Consolas"
font_size = 12
backdrop = "auto"
animations = "auto"

[view_defaults]
sort_role = "name"
sort_descending = false

[folder_views."file:///C:/Users/user/Pictures"]
view_mode = "grid"
icon_size = "large"
show_hidden = true

[keybindings]
"F2" = "rename"
"J I" = "information"    # two-stroke (press J, then I)

[keybindings.list]
"J" = "copy-path"         # redefined in the list only

[box]
enabled = true
```

> **A note on the TOML layout**: top-level scalar values (`version`, `language`, etc.) must be
> placed **before** the table headings (`[window]` etc.). In TOML, key-values after a table heading
> belong to that table. `version` is the first field of `AppConfig`, and on `save` it is written at
> the top of the file as `version = N`.

### 2.2 Read / write flow

`ConfigRepository` (`src/infrastructure/config_repository.rs`) implements the `ConfigStore` trait.

**load**:

1. If the file does not exist, return `AppConfig::default()` (the normal case at first launch).
2. First read the file as a raw `toml::Value`.
3. Pre-read the top-level `version`, and convert step by step to the current schema with `migrate`
   ([2.3](#23-schema-versioning)).
4. Deserialize the converted value into `AppConfig` and return it.

**save**:

1. Always overwrite the `version` of the given settings with `CURRENT_CONFIG_VERSION`.
2. Serialize to TOML. At this point, only `registered_folders` is reformatted with `toml_edit` into
   an array of inline tables (`registered_folders = [ { path = ... }, ... ]`). The default array of
   tables of `toml::to_string` (`[[registered_folders]]`) is redundant, with one block per entry.
   The format of the other sections (`[window]`, etc.) is not changed. The reading side handles both
   formats without distinction through serde deserialization, so a settings file in the old
   array-of-tables format can be loaded as it is.
3. **Before writing**, leave the file currently in place as `config.toml.bak`, for one generation
   only. However, the `.bak` is written **only by the first save of each launch that changes the
   content**, and a second or later save, and a save whose content is the same as the current
   file, does not touch it ([backup before saving](#backup-before-saving-configtomlbak)).
4. Write to the file. However, **if the content to be written matches the current file, the write
   itself is not performed** (`fs::write` truncates the existing file first, so even a save that
   merely rewrites the same content would corrupt the original if it failed midway. This case is
   done without taking a backup, so "the original remains on disk" holds only once the write is
   omitted).

#### Error-handling policy

On load, if any of reading the file, parsing the TOML, or deserializing fails, **it continues with
the default values** so as not to prevent the app from starting, and the content of the failure is
recorded in a `warn` log. This is an intentional design that gives priority to keeping the user
able to operate even if the config file is broken.

However, this fallback acts on the **whole config file** (not a single written setting is left in
effect), so it is limited to the cases "broken as TOML" and "the type of a key does not match".
**A key or section not being written is not treated as a failure** — `AppConfig` and the nested
sections (`[window]` / `[history]` / `[theme]`) have `#[serde(default)]` attached to the whole
struct, and a missing key makes **only that field** the default value (#1289). Therefore a config
file that writes only `[[user_commands]]`, and a config file that is merely a copy of
`config.toml.example` (which does not include `[window]`), both have what they wrote take effect as
it is.

> `#[serde(default)]` must always be attached as a **container attribute** (on the struct). If it
> is attached on a field, the `Default` of the field's **type** is used, so `width` becomes
> `i32::default()` = 0 and a zero-width window is restored. On the struct side it is filled from
> `WindowConfig::default()` (1024×768). The regression test is
> `test_partial_config_keeps_written_values`.

Only `registered_folders` is handled differently: an entry that lacks `path` (or has only
whitespace) has **only that entry** discarded (`deserialize_registered_folders`). `path` is the value
used to identify a bookmark, so leaving it as an empty string would show an "empty row that goes
nowhere" in the bookmark list. It is the same policy as "an item that cannot be interpreted has
only that one line discarded" of `[file_colors]`.

#### Notification of the whole-file fallback and setting aside the original (#1290)

That a whole-file fallback happened is **told with a toast at startup**. With only one warn log
line, all the user sees is "I wrote it but it has no effect", which cannot be told apart from a bug
in the implementation (finding the cause of #1289 actually took a detour).

- It is notified **only when the file exists but could not be read**. A first launch where the file
  does not exist is the normal case, so it is not notified. The decision is made only by
  `ErrorKind::NotFound` of `read_to_string`, and **`Path::exists()` is not used** — it collapses even
  a failure to get the metadata into `false`, so an existing file that merely cannot be read because
  of an ACL or a transient I/O error would turn into "absent", and would be overwritten with the
  defaults without any notification or setting aside.
- What receives the failure is `ConfigRepository::load_reporting`
  (`(AppConfig, Option<ConfigLoadFailure>)`), and **only the one call at startup** uses it.
  `ConfigStore::load` delegates to it while discarding the failure — rereads also run every time
  the selection moves, so this is not the kind of thing to notify each time.
- The toast has a fixed width and wraps, and falls to an ellipsis beyond 8 lines
  ([ToastNotification spec](../ui/toast_notification.md)). The wording is kept to the short text of
  `toast-config-load-failed`, and the details of the failure (`missing field ...` etc.) are left in
  the warn log. Clicking it opens the folder of the set-aside destination.

**The original is set aside to `config.toml.invalid` right after loading**
(`preserve_if_unreadable`). The `AppConfig` that fell to the defaults is **saved as it is in the
middle of this launch** — `main` calls `save` early, for example for initializing
`zip_filename_encoding`, so by the time the notification appears, the settings the user wrote have
already disappeared from the file. Therefore the set-aside is done **before the first `save`**. It
is a `copy` rather than a `rename` so that the original remains in place even if the set-aside
fails. If the destination already exists it is overwritten (when the same breakage repeats, the
newer one is closer to the current state).

**When the set-aside could not be done, `save` of that session is stopped** (`ConfigRepository`
refuses and returns `Err`). Even if the original is left, an immediately following save would
overwrite it, which is the same thing; if the destination is read-only or a directory, the contract
of "leave it" cannot be kept. Stopping the save only means the settings are not saved for one
round, and the settings the user wrote remain at hand.

The set-aside is an operation that rewrites a file, so it is done **after the single-instance
decision** (`main`). If it were done before the decision, all the processes started at the same
time would write to the same `.invalid`, and after the preceding process saved the defaults a later
process would copy and overwrite the original that was supposed to be preserved with the defaults.
The loading of the settings itself is needed for initializing i18n, so it can stay before the
decision.

#### Backup before saving (`config.toml.bak`)

**Before** writing to the file, `save` leaves the content currently in place as `config.toml.bak`,
for one generation only (`back_up_before_overwrite`, #1446).

**Division of roles with `.invalid`.** What `config.toml.invalid` (the previous section) handles
is "the original that **could not be read**", and what `config.toml.bak` protects is the opposite,
the route in which "**load succeeds but content is lost**":

- Hand-written comments and keys that `AppConfig` does not know are replaced by the struct-derived
  output at every save and disappear (annotations added after copying `config.toml.example` are
  the typical case).
- An entry of `registered_folders` that lacks `path` is silently discarded and is finalized at the
  next save.
- If `config.toml` is edited by hand while the app is running, it is overwritten by the save at
  exit.
- Even if a future migration silently drops a section, the pre-save form remains for one
  generation.

**One generation per launch.** It is finalized at the first save, and later saves do not touch the
`.bak`. If it were rotated at every save, then in a launch where the settings fell to the defaults,
which is exactly when the accident happens, the second save of the same session (the window
position at exit, etc.) would overwrite with the defaults the original it could have rescued. Saves
run frequently, so the time left for rescue would be only a few seconds.

- **A generation is not consumed if the content to be written is the same as the current file.** So
  as not to degrade the `.bak` into a duplicate of `config.toml` through a save with no change, the
  generation is received by the first save whose content changes. Both the decision and the
  preservation are made on bytes (turning it into a string would miss a hand-written non-UTF-8
  file). At this time **the writing of the original itself is also omitted** (step 4 of the save
  procedure above).
- **The `.bak` is written out completely to a temporary file and then replaced with `rename`.**
  Writing directly to the destination with `fs::write` truncates the existing file first, so
  running out of space or an I/O error midway would destroy the healthy `.bak` of the previous
  session and then fail. A failure of the backup does not stop `save`, so `config.toml` would be
  overwritten next, and neither generation could be recovered. If it fails midway, only the
  temporary file (`config.toml.bak.tmp`) is discarded.
- **No `.bak` is created at a first launch where the file does not exist.** There is no original to
  leave, and what is written in that session from then on is only what we wrote ourselves, so the
  generation is finalized as it is. `Path::exists()` is not used for the absence decision, for the
  same reason as load (only `ErrorKind::NotFound` counts as absent).
- **The `.bak` is not rotated in a launch where reading failed.** The original of that round is held
  by `.invalid`, so the `.bak` keeps the readable content of the previous generation. Putting the
  same broken content into both would leave no set-aside destination at all that holds the healthy
  settings. The decision is recorded on the repository side at the moment `load_reporting` returns
  a failure (putting it on the caller's side would leak every time an entry point is added).
- **Even if the backup cannot be made, `save` is not stopped.** The failure to set aside `.invalid`
  stops `save` because that is the only original that remains, but here the content being
  overwritten was something that could be read healthily. Stopping would make it impossible to ever
  save the settings again just because the `.bak` is read-only, so it is left in a warn log and the
  save continues. **However, there is no retry at a later `save`** — since that `save` overwrites
  the original, what could next be written to the `.bak` is only what we wrote ourselves, and it
  could crush the previous session's healthy `.bak` with the defaults. The generation is finalized
  at the first `save` regardless of the result.

**Because only one generation is kept, restarting the app without noticing the accident also loses
the `.bak`** (the first save of the new session rotates it). Multiple generations are not managed.

### 2.3 Schema versioning

The version of the settings schema is managed by `AppConfig.version` and the constant
`CURRENT_CONFIG_VERSION`. A **breaking change** such as a key rename, a type change or the removal
of a field is absorbed by a migration that converts an old TOML value step by step to the current
schema at load time.

For the details of the mechanism and the procedure for adding a new migration, see the
[Config Migration guide](../../development/config_migration.md).

---

### 2.4 Tab sets (tab_sets.toml)

Named tab configurations ([the "Tab Sets" section of commands.md](commands.md#tab-sets); #1396) are placed
in `tab_sets.toml` (next to the exe, `app_paths::tab_sets_file()`), separate from `config.toml`. The settings are
written back as a whole at exit, so if they lived in the same file, a save in which the settings
fell to the defaults would erase the tab sets too — the same reason as `tags.toml`.

```toml
version = 1

[[sets]]
name = "Work"
dual = true
active_pane = 0

[[sets.panes]]
tabs = ["file:///C:/work", "file:///C:/work/reports"]
active = 0
locked = [1]      # index of the locked tabs (omit the whole key if none)

[[sets.panes]]
tabs = ["file:///D:/tmp"]
active = 0
```

- The location of a tab is the spelling of `VirtualPath::to_canonical_url()` (the `file:///` form
  for local; names such as Japanese ones are percent-encoded). Loading uses
  `VirtualPath::from_string`, so when writing by hand, the spelling of a Windows path can be read
  too.
- Reading and writing is done by `TabSetRepository` (`infrastructure/tab_set_repository.rs`). It
  **is not held in memory and is read at every operation**, so no reload is needed even when it is
  replaced by loading (importing) the settings.
- Writing is done by writing completely to a temporary file and then replacing (the same as
  `tags.toml`).
- Saving and deleting re-read right before writing (`load_for_update`) and decide on the spot (not
  decided and remembered at startup): an original that cannot be interpreted as TOML is copied to
  `tab_sets.toml.invalid` and then rewritten, and if it cannot be copied, nothing is written. When
  it **could not be read** (a sharing violation, an ACL, etc.), nothing is written — a synced folder
  or antivirus software may be holding it just for a moment, and rewriting from an empty list would
  erase the other tab sets. In both cases it is tried again at the next operation.
- It reads tolerantly of hand-edited values: a lock index out of range is ignored, an active index
  out of range becomes 0, and a pane with no tab at all is skipped (the rule is
  `startup_tabs::saved_tabs`, shared with tab restoration at startup).
- Up to **64** can be saved (the number that fits on the strip of the list popup;
  `TAB_SET_LIMIT`). A new name beyond that is refused with a toast (overwriting the same name does
  not increase the count, so it is let through). If 65 or more are written by hand, the popup shows
  the first 64 and indicates the number that overflowed at the end.

### 2.5 Folder size cache (folder_sizes.toml)

The results of folder size calculation (#1415) are placed in `folder_sizes.toml` (next to the exe,
`app_paths::folder_sizes_file()`). It is separate from `config.toml` for the same reason as
`tab_sets.toml`.

```toml
version = 1

[[entries]]
url = "file:///C:/work"
bytes = 123456
files = 42
dirs = 3
measured_at = 1790000000   # the time of calculation (UNIX seconds)
modified = 1789999999      # the modified date and time of the folder itself at calculation; omit the whole key on a file system where it cannot be obtained
```

- Reading and writing is done by `FolderSizeCacheRepository`
  (`infrastructure/folder_size_cache_repository.rs`). It is read once at startup and held in memory
  as `FolderSizeCache`, and written out along with saving the settings (`save_config`; called not
  only at exit but also at the milestones of operations that write the settings back), **only when
  there has been a change since the previous save**. Writing is done by writing completely to a
  temporary file and then replacing. A file whose version (`version`) is not 1 is not read and
  starts empty.
- It is a **cache that can be rebuilt**, so an original that cannot be read or interpreted is not
  set aside and starts empty. It is not included in exporting / importing the settings either
  (`settings_archive`).
- The upper limit is 4096 entries, and when exceeded they are discarded in order of oldest
  `measured_at`.

## 3. Settings dialog

`src/presentation/dialogs/settings_dialog/`. A modal dialog that shows the category tree on the
left and the panel of the selected category on the right. It is started with
`SettingsDialog::show`.

### 3.1 Overall structure

The tree in the left pane consists of 53 categories. The categories are defined at **one place**,
`CATEGORIES` in `category.rs`, and the tree structure, panel creation and panel indices are all
derived from it (#791). Selecting a tree node (`TVN_SELCHANGEDW`) switches to the corresponding
panel.

```text
General (idx=0)
  ├── Language (idx=1)
  ├── Startup (idx=2)
  ├── Explorer integration (idx=3)
  └── Backup (idx=4)
View (idx=5)
  ├── Layout (idx=6)
  ├── File list (idx=7)
  ├── Icons (idx=8)
  ├── Preview (idx=9)
  └── Auto Update (idx=10)
Appearance (idx=11)
  ├── Theme (idx=12)
  └── Font (idx=13)
Filter (idx=14)
  ├── Always Hidden (idx=15)
  └── Presets (idx=16)
Search (idx=17)
  ├── Incremental search (idx=18)
  └── Index (idx=19)
Navigation (idx=20)
  ├── Cursor (idx=21)
  ├── Tabs (idx=22)
  └── Bookmarks (idx=23)
Network (idx=24)
  ├── Services (idx=25)
  ├── Google Drive (idx=26)
  └── Box (idx=27)
Marks (idx=28)
  ├── Presets (idx=29)
  └── When unmarked (idx=30)
File operations (idx=31)
  ├── Verification (idx=32)
  ├── Permissions (idx=33)
  ├── Timestamps (idx=34)
  └── Virtual Trash (idx=35)
Confirmations (idx=36)
  ├── Before acting (idx=37)
  └── Unattended (idx=38)
Jobs (idx=39)
  ├── Parallel execution (idx=40)
  └── Attention (idx=41)
External apps (idx=42)
  ├── Open with (idx=43)
  ├── Editor (idx=44)
  ├── Viewer (idx=45)
  ├── Diff tool (idx=46)
  └── User commands (idx=47)
Customize (idx=48)
  ├── Key bindings (idx=49)
  └── Command bar (idx=50)
Advanced (idx=51)
  └── All Settings (idx=52)
```

> The index is the `lParam` of the tree node (= the panel ID), and matches the order of
> `CATEGORIES`. The order doubles as "the display order of the tree", "the panel index" and "the
> scan order of `write_to_config` at OK". So that the scan order carries no meaning, the convention
> is that panels that touch the same config section clone-modify-write ([3.3](#33-save-flow)).

The tree diagram above, the number of categories, and the table of [3.2](#32-responsibilities-of-each-panel) are
checked against `CATEGORIES` by `tests/settings_category_doc_test.rs`, so if a category is added
or reordered and the document is forgotten, `cargo test` fails (#1594. The display names are
checked against what is obtained by resolving `i18n_key` in the en catalog).

An entry has `{ id, i18n_key, parent, make_panel }`, and the common scan in `settings_dialog.rs`
does the container creation, the tree insertion (parent-child resolved by the `id` reference of
`parent`) and the construction of the panel `Vec` together. The tree opens only the group of the
initial selection (the first), and from then on opens only the group of the node chosen with the
mouse and collapses the others (#2589. Opening them all makes 53 rows and does not fit in the tree.
With the keyboard, ← / → open and close). A parent is defined before itself (because the insertion
is one pass; `parent_ids_exist_and_precede_children` in `category.rs` guarantees it).
`make_panel: None` is a parent category for grouping that has no controls, and becomes an
`EmptyPanel`.

The procedure for adding a category is the following 2 steps:

1. Create `settings_dialog/category/panel_xxx.rs` (a `SettingsPanel` implementation + `create`).
2. Add `pub mod panel_xxx;` and one `CATEGORIES` entry to `category.rs`.

> The panel body is placed under `category/` and its `pub mod` declaration is also kept in
> `category.rs`, in order to **close the files edited for registering a category into the single
> file `category.rs`** (#1315). Previously the declaration was in `settings_dialog.rs`, and
> registration spanned 2 files. For a grouping category that has no panel, the `CATEGORIES` entry
> alone is enough.
>
> **The position in the tree, the panel index, expansion and the scan order of `write_to_config`
> are decided by `CATEGORIES` alone** — these used to be hand-written in several places, and even
> if they disagreed **the compile still passed** (a tree node opening a different panel, etc.),
> which was what #791 resolved.

Each panel is created stacked in the right pane, and only the selected one is shown with
`ShowWindow`. Layout constants (dialog size, left pane width, etc.) are gathered in `layout.rs` and
scale according to DPI.

The container is created at **one place only**, `DialogState::create_panel_container`, and
`ControlBuilder::hosts_controls()` (`WS_EX_CONTROLPARENT`) is attached there. Without it, the
controls in a panel are not candidates of `GetNextDlgTabItem` even if they have `WS_TABSTOP`, and
Tab goes back and forth only between OK and Cancel (#1681. The whole convention is summarized in
the "Path input dialog" section of the [UI spec](../ui/layout.md)). The controls of unselected
categories do not get mixed into the traversal because **the traversal does not descend into an
invisible container** — it rides directly on the `ShowWindow` of `switch_panel`. Reachability is
measured with real `HWND`s by the tests of `settings_dialog.rs` and `panel_layout.rs` /
`panel_theme.rs` (`panel::test_support::PanelHost` builds the same container as production).

### 3.2 Responsibilities of each panel

Each panel implements the `SettingsPanel` trait of `panel.rs` and holds its own control HWNDs
internally. The dialog body (`settings_dialog.rs`) holds a `Vec<Box<dyn SettingsPanel>>`, and
iterates over this trait for pressing OK, DPI changes and commands.

| Method | Role |
| --- | --- |
| `container()` | The HWND of the container panel (used to switch show/hide when the tree selection changes) |
| `write_to_config(&mut AppConfig)` | Writes the values of the controls to `config` (and DPAPI) when OK is pressed |
| `commit_pending()` | Before the save of OK, commits input that is not yet confirmed (such as a value before [Apply] in the settings list). If it is not accepted, it shows the reason on the panel and returns `false`, and the body neither saves nor closes but moves to that panel (#2809. Because `write_to_config` cannot return a failure). The default is `true` |
| `reposition(dpi)` | Re-places the controls in the panel when the DPI changes |
| `apply_font(font)` | Applies the font recreated by a DPI change to the controls of its own panel |
| `on_command(window, id, code)` | Handles a panel-specific `WM_COMMAND` (returns `true` if handled). `code` is the notification code (the HIWORD of `wParam`). An arm that picks up the id of a list / combo / input field must always narrow by `code` — otherwise the same arm also runs for notifications other than selection changes, such as `LBN_SETFOCUS` / `LBN_KILLFOCUS` (#1946). **What is narrowed is the content of the arm, not the arm itself**: if the id is its own, it returns `true` regardless of `code` (returning `false` would let the id flow to the following panels) |
| `on_list_item_changed(window, id)` | Returns `true` if it handled `LVN_ITEMCHANGED` of a ListView in the panel (#1409). The subclass of the container forwards only this one notification to the body and also passes it to the default handling of the container (hijacking `WM_NOTIFY` wholesale would stop notifications whose return value is meaningful, such as the header's `NM_CUSTOMDRAW`, from reaching the default handling). `id` is the id of the control that is the source of the notification |

| Category | File | Controls | Corresponding settings |
| --- | --- | --- | --- |
| General (0) | — (`EmptyPanel`) | (A parent node for child categories. No dedicated controls) | — |
| Language (1) | `panel_language.rs` | A combo box listing the embedded catalogs, each by its own name (`language-self-name`) | `language` |
| Startup (2) | `panel_startup.rs` | 3 radio buttons (where to open at startup: restore the previous session / open the specified folder / open Home) + a folder edit + "Browse..." button (enabled only while the fixed folder is selected) + a checkbox (start when signing in to Windows) + a checkbox (store in the system tray on close / minimize) + a hotkey control (`msctls_hotkey32`; the global hotkey that brings the window to the front) + a status label | `window.startup_location` / `window.startup_folder` / `resident.tray` / `resident.hotkey` / (the registry `Run` value, via `StartupRegistrar`) |
| Explorer integration (3) | `panel_explorer_integration.rs` | A description label + 1 checkbox (add to the File Explorer context menu) | Not a config value but the **HKCU registry** ([3.5](#35-explorer-integration)) |
| Backup (4) | `panel_settings_transfer.rs` | A description label + "Export..." and "Import..." buttons + the location of the settings file (read-only edit) | An operation, not a setting value ([3.4](#34-exporting-and-importing-settings)) |
| View (5) | — (`EmptyPanel`) | (A parent node for child categories. No dedicated controls) | — |
| Layout (6) | `panel_layout.rs` | 5 checkboxes (show dual pane / tree view / toolbar / status bar / folder bar) | `window.is_dual_pane` / `window.show_tree_view` / `window.show_toolbar` / `window.show_status_bar` / `window.show_folder_bar` (#1431) |
| File list (7) | `panel_list.rs` | 5 checkboxes (dim the inactive pane / alternating row color / compare numbers in names as numbers / always fit all columns to their contents / automatically hide columns of lower priority when the width is insufficient) | `panes.dim_inactive` / `theme.alternating_rows` / `sort.natural` / `columns.auto_fit` / `columns.auto_hide` |
| Icons (8) | `panel_icons.rs` | A description label + a combo box for the acquisition method (normal / simple for network only / always simple) + a timeout edit (`ES_NUMBER`) + a multi-line edit for the extensions to make simple | `icons.mode` / `icons.timeout_ms` / `icons.simple_extensions` |
| Preview (9) | `panel_preview.rs` | 1 checkbox (continue stepping the preview into the neighboring folder) + 1 numeric input field (the slideshow interval) + a description label + a multi-line edit (one entry per line) for the patterns of files not to load automatically | `preview.advance_across_folders` / `preview.slideshow_interval_secs` / `preview.excludes` |
| Auto Update (10) | `panel_watch.rs` | A description label + a debounce time edit (`ES_NUMBER`) + an item count threshold edit (`ES_NUMBER`) + a checkbox (close the tab when the folder is gone, `BS_MULTILINE`) + a multi-line edit for excluded paths | `watch.debounce_ms` / `watch.max_items` / `watch.on_folder_gone` / `watch.excludes` |
| Appearance (11) | — (`EmptyPanel`) | (A parent node for child categories. No dedicated controls) | — |
| Theme (12) | `panel_theme.rs` | 3 radio buttons (System / Light / Dark) + 2 checkboxes (translucent background / animations) + a description label | `theme.mode` / `theme.backdrop` / `theme.animations` |
| Font (13) | `panel_font.rs` | A font name edit + a size spin (an empty size field is saved as no `font_size`, so the type ramp keeps its per-style sizes; text that is not a number keeps the saved size, #3028) | `theme.font_family` / `theme.font_size` |
| Filter (14) | — (`EmptyPanel`) | (A parent node for child categories. No dedicated controls) | — |
| Always Hidden (15) | `panel_global_hide.rs` | A description label + a multi-line edit for the names to always hide (one pattern per line) | `filter.hide_patterns` |
| Presets (16) | `panel_saved_filters.rs` | A list box + a name edit + a condition edit + save / delete / up / down buttons + a description label (Save and Delete are enabled / disabled depending on the content of the name field) | `saved_filters` |
| Search (17) | — (`EmptyPanel`) | (A parent node for child categories. No dedicated controls) | — |
| Incremental search (18) | `panel_migemo.rs` | A match method checkbox (also match in the middle of a file name) + a description label + a checkbox (use migemo) + a dictionary path edit + a "Browse..." button + a loading state label | `incremental_search.match_mode` / `migemo.enabled` / `migemo.dict_path` |
| Index (19) | `panel_search.rs` | A checkbox (use Everything) + a resident state label + a description label | `search.everything` |
| Navigation (20) | — (`EmptyPanel`) | (A parent node for child categories. No dedicated controls) | — |
| Cursor (21) | `panel_navigation.rs` | 6 checkboxes (Up / Down at either end of the list wraps to the other end / Left in the left pane and Right in the right pane move to the parent folder / Backspace at a location with no parent moves to the drive list / double-clicking the blank space of the list moves to the parent folder / when switching drives, return to the previous folder / "Go up" during a quick filter first clears it). Only the drive memory is on by default | `navigation.wrap_cursor` / `navigation.side_arrow_go_up` / `navigation.root_backspace_drives` / `navigation.blank_double_click_go_up` / `navigation.remember_drive_dirs` / `filter.clear_on_go_up` |
| Tabs (22) | `panel_tab.rs` | 2 radio buttons (where a new tab opens: the current folder / Home) + 1 checkbox (switch to the tab if there is one with the same folder) + 2 radio buttons (the position where a new tab is added: the end / immediately to the right of the active tab) + 5 radio buttons (the tab to activate after closing a tab: right / left / first / last / the tab that was active just before) | `window.new_tab_location` / `window.new_tab_find_existing` / `window.new_tab_position` / `window.close_tab_focus` |
| Bookmarks (23) | `panel_bookmark.rs` | A list box + add / delete / up / down buttons | `registered_folders` |
| Network (24) | — (`EmptyPanel`) | (A parent node for child categories. No dedicated controls) | — |
| Services (25) | `panel_cloud.rs` | 6 checkboxes (SharePoint / OneDrive / Google Drive / Dropbox / Box / pCloud) | `enabled` of each service |
| Google Drive (26) | `panel_google_drive.rs` | A client_id edit + a client_secret edit (`ES_PASSWORD`) + 4 export format combos (Documents / Spreadsheets / Slides / Drawings) | `google_drive.client_id` / the client_secret in DPAPI / `google_drive.export_*` |
| Box (27) | `panel_box.rs` | A client_id edit + a client_secret edit (`ES_PASSWORD`) | `box.client_id` / the client_secret in DPAPI |
| Marks (28) | — (`EmptyPanel`) | (A parent node for child categories. No dedicated controls) | — |
| Presets (29) | `panel_mark_presets.rs` | A list box + a name edit + a pattern edit + save / delete / up / down buttons + a description label (Save and Delete are enabled / disabled depending on the content of the name field) | `mark_pattern_presets` |
| When unmarked (30) | `panel_unmarked.rs` | A description label + a combo box for when there is no mark (act on the item under the cursor / mark it / do nothing) + a description label | `confirmations.unmarked_action` |
| File operations (31) | — (`EmptyPanel`) | (A parent node for child categories. No dedicated controls) | — |
| Verification (32) | `panel_verify.rs` | The checkboxes "Verify copies after they finish (default)" and "Verify moves before deleting the source (default)" + a description label | `file_operations.verify_after_copy` / `file_operations.verify_after_move` |
| Permissions (33) | `panel_file_operations.rs` | A description label + a combo box for the permissions of the copy / duplicate destination (inherit from the destination folder / keep the permissions of the copy source) + a combo box for the permissions of the move destination (keep the permissions of the move source (same drive only) / re-inherit from the move destination folder / keep the permissions of the move source also across drives) | `file_operations.copy_acl` / `file_operations.move_acl` |
| Timestamps (34) | `panel_timestamps.rs` | A checkbox "Keep the modified date of folders on copy / move" + a description label + a modified date tolerance edit (`ES_NUMBER`) + a description label | `file_operations.preserve_dir_timestamps` / `file_operations.timestamp_tolerance_secs` |
| Virtual Trash (35) | `panel_virtual_trash.rs` | A description label + a retention days edit (`ES_NUMBER`) + a description label + an edit for the upper limit (MB) that can be set aside in one delete (`ES_NUMBER`) + a description label. A blank does not write the key (the default), and `0` days is saved as disabled | `file_operations.virtual_trash_days` / `file_operations.virtual_trash_max_mb` |
| Confirmations (36) | — (`EmptyPanel`) | (A parent node for child categories. No dedicated controls) | — |
| Before acting (37) | `panel_confirm_before.rs` | A description label + 4 checkboxes per kind of operation (copy / move / delete / permanent delete) + a checkbox for confirming the destination + a description label | `confirmations.before_*` / `confirmations.ask_transfer_destination` |
| Unattended (38) | `panel_unattended.rs` | A description label + a combo box for unattended mode (Ask / Overwrite / Skip / Keep both / Keep the newer one) + a description label | `file_operations.unattended` |
| Jobs (39) | — (`EmptyPanel`) | (A parent node for child categories. No dedicated controls) | — |
| Parallel execution (40) | `panel_parallel.rs` | A checkbox "Run operations on unrelated drives at the same time" + a description label | `file_operations.parallel_transfers` |
| Attention (41) | `panel_attention.rs` | 2 checkboxes, "Flash the taskbar button when the window is not in the foreground" and "Restore the window if it is minimized" + a description label | `file_operations.attention_flash_taskbar` / `file_operations.attention_restore_minimized` |
| External apps (42) | — (`EmptyPanel`) | (A parent node for child categories. No dedicated controls) | — |
| Open with (43) | `panel_open.rs` | A description label + a list box of dispatch rules + add / edit / delete / up / down buttons (editing one entry is `launch_rule_edit_dialog.rs`) | `open_rules` |
| Editor (44) | `panel_editor.rs` | A description label + a command edit + a "Browse..." button + a combo box for the behavior with several items selected (one cursor row / open in one launch / open one at a time) + a confirmation count edit (`ES_NUMBER`) | `editor.command` / `editor.multiple` / `editor.confirm_threshold` |
| Viewer (45) | `panel_viewer.rs` | A list box of dispatch rules + add / edit / delete / up / down buttons (editing one entry is `launch_rule_edit_dialog.rs`) + a fallback command edit + a "Browse..." button | `viewer.rules` / `viewer.command` |
| Diff tool (46) | `panel_diff.rs` | A description label + a command edit + a "Browse..." button + a hint label + a WinMerge detection result label (detected once when the dialog is created) | `diff.command` (a blank does not write the whole `[diff]`) |
| User commands (47) | `panel_user_commands.rs` | A list box + add / edit / delete / up / down buttons + a confirmation count edit (`ES_NUMBER`) | `user_commands` / `user_command.confirm_threshold` |
| Customize (48) | — (`EmptyPanel`) | (A parent node for child categories. No dedicated controls) | — |
| Key bindings (49) | `panel_keybindings.rs` | A filter edit + a ListView (command / key / default) + a list box of the keys of the selected command + the "Add...", "Remove" and "Reset" buttons + a "Reset all" button + a description label ("Add..." is `keybinding_edit_dialog.rs`. Editing uses the pure model `KeymapDraft`; [keyboard.md § GUI editor](keyboard.md#gui-editor-1409)) | `keybindings` (not written if unchanged) |
| Command bar (50) | `panel_command_bar.rs` | A search edit + a candidate ListView + the "Add to bar" and "Add to "…" menu" buttons + a ListView of the order (bar → boundary row → "…") + the "Move up", "Move down", "Remove" and "Insert separator" buttons + a "Reset to default" button + a description label (editing uses the pure model `CommandBarDraft`; [§ 1.38](#138-command-bar-command_bar)) | `command_bar` (not written if unchanged) |
| Advanced (51) | — (`EmptyPanel`) | (A parent node for child categories. No dedicated controls) | — |
| All Settings (52) | `panel_config_list.rs` | A filter edit + a ListView (key / value / state) + a name label of the selected key + a value input field (a combo box for booleans and enumerations, an edit for everything else) + the "Apply", "Reset to default" and "Open panel" buttons + a hint label (kind, range, candidates, default) + a rejection reason label (#2809). The keys are the whitelist of the catalog `config_catalog.rs`. Keys that have a dedicated panel and arrays of tables are read-only, and "Open panel" posts `WM_SETTINGS_OPEN_CATEGORY` to the body to move to the dedicated panel. Edits are accumulated in the pure model `ConfigDraft` (`panel_config_list/draft.rs`) and validated by whether the result of replacing the value can be returned to `AppConfig` (`domain::config::key_value`). Input before [Apply] is committed at OK (`commit_pending`), and if it is not accepted, the reason is shown and the save is stopped | Only the changed ones among the keys without a dedicated panel (not written if unchanged) |

> Category names are written exactly as the display names shown in the tree (the values of the en
> catalog).
>
> The 14 groups ("General", "View", "Appearance", "Filter", "Search", "Navigation", "Network",
> "Marks", "File operations", "Confirmations", "Jobs", "External apps", "Customize", "Advanced")
> only function as parent nodes of the tree and have no dedicated controls.
> They are `make_panel: None` in `CATEGORIES`; the panel itself is created like the others, but it
> is an `EmptyPanel` (`panel.rs`) with empty contents.

The `create` of each panel reads the current `config` (and, for Google Drive / Box, the DPAPI store
too) when the dialog is created to set the initial state of the controls, and writes the values
out with `write_to_config` on confirmation. The bookmark panel adds, deletes and reorders through
`RegisteredFolderManager` and reflects it in the list immediately inside the dialog.

> Panels that have buttons (bookmarks, open with, viewer, user commands, migemo, backup, settings
> list) subclass the container and forward, because the `WM_COMMAND` of a child button stops at the
> container and does not reach the dialog body. The targets are decided not by an index list on the
> `settings_dialog.rs` side but by the declaration of `forwards_commands()` of each panel (a panel
> that implements `on_command` must make this `true` as well).

### 3.3 Save flow

The processing when the OK button is pressed (`ID_OK` of `on_command`):

1. Read the current settings with `config_store.load()`.
2. Scan all panels **in index order (= the order of `CATEGORIES`)** and reflect the UI values with
   `write_to_config(&mut config)`. For bookmarks, the result of `RegisteredFolderManager::to_vec()`
   goes in, and the `client_secret` of Google Drive / Box is saved to the DPAPI store at this point
   (it is not left in `config`).
3. Save to TOML with `config_store.save(&config)`.
4. When the save succeeds, post `AppMessage::SettingsChanged` to **all open windows** with
   `window_registry::broadcast` (#798) (the transport is the single `WM_APP_DISPATCH`. For details,
   see [Async message flow](../../architecture/async_message_flow.md)).

> **A convention so as not to depend on the scan order**: there are several panels that touch the
> same config section (the `client_id` of Google Drive / Box and the `enabled` of the cloud in
> general; the `mode` of the theme and the `font_family` of the font). All of them
> **clone-modify-write** in `write_to_config` (they modify `config.google_drive.clone().unwrap_or_default()`
> and write it back), so the result is the same whatever the order, and reordering `CATEGORIES`
> does not change the saved result. If a section were replaced wholesale, this property would
> break and "which one wins" would depend on the order.

On cancel, the dialog is closed without saving anything.

### 3.4 Exporting and importing settings

The full set of settings is bundled into one zip, taken out, and loaded on another machine or at
recovery (#1504). There are 2 entry points: the "General › Backup" panel of the settings dialog,
and the commands `settings-export` / `settings-import` (the "Settings" menu, the command palette
and `[keybindings]`). **The flow of the operation shares the single
`presentation/dialogs/settings_transfer.rs`** — if the way of confirming or the order of
validation differed per entry point, one of them could tip into a form that "replaces without
confirming".

#### Targets and format

The targets are the 3 files `config.toml`, `tags.toml` and `tab_sets.toml` (#1396) in
`app_paths::data_dir()` (next to the exe), and the list has `ARCHIVED_FILES` of
`infrastructure/settings_archive.rs` as its only source. Key bindings are the `[keybindings]` of
`config.toml`, so they do not appear as a separate file.

Anything under `%APPDATA%\nextfiler\` is **not included**. Credentials (`*.dat`) are tied to the
user / machine by DPAPI and cannot be decrypted on another machine, and `known_hosts.json` and
`*_trusted_certs.json` are themselves the decision "trust this key / this certificate", which is not
something to be carried silently to another machine.

The archive is a zip, and its contents are flat (no directories are created).

```text
nextfiler-settings.toml   <- the manifest (format_version / app_version / exported_at / files)
config.toml
tags.toml                 <- not included in an environment where it does not exist
tab_sets.toml             <- not included in an environment where it does not exist
```

The loading side does not accept a zip without a manifest (so as not to silently extract an
unrelated zip that merely contains `config.toml`). Only an **exact match** with `ARCHIVED_FILES` is
let through for entry names, so entries with `../` or with a directory fall out here. An archive
whose `format_version` is larger than the current one is also refused. The manifest's list and the
actual entries are compared **as sets** — the order changes just by opening and saving again with
a zip tool, so rejecting on it would make an archive with correct contents unreadable.

**The included files are checked all the way to being readable by their "actual reader"**
(`ensure_readable`). If we replaced after looking only at the shape, names and sizes of the zip, an
archive holding a broken `config.toml` would go through with a success message, and right after,
`ConfigRepository::load` would crush it to the defaults (unlike at startup, the set-aside of an
original that could not be read does not take place either), and the next save would overwrite the
imported content with the defaults. The validation does not re-run `toml` but writes to a temporary
file and feeds it as it is to `ConfigRepository` / `TagRepository` / `TabSetRepository` — migration
and schema go through the same route as production, so there is no room for only one side to
loosen.

**If the export destination is itself a protected target, it is refused before reading**
(`reject_protected_destination`). The output starts with `File::create` = it truncates the
destination, so if `data_dir/config.toml` is chosen as the destination, "the operation of backing up
the settings" would crush the live settings with the zip. The filter of the save dialog and
`SetDefaultExtension` do not prevent the user from explicitly typing another name. What is
protected is `ARCHIVED_FILES` and `.preimport` (what this module decides the names of), and the
`.bak` / `.invalid` of `ConfigRepository` are not included — copying the strings that the other side
names into here would silently stop protecting if only one side changed.

#### Order of importing

1. Inspect the zip and read all the included contents into memory.
2. Ask for confirmation (below). **What is written in 3 is the contents read in 1**; the file is not
   read again after the confirmation, so an archive on a share that is replaced while the
   confirmation is up does not change what is written (#3217).
3. Set aside the targets to be replaced to `<name>.preimport`, for one generation only.
4. Write completely to temporary files and then replace.

**The confirmation (#3217).** A settings archive is something people share, and `config.toml` also
holds what NextFiler runs or contacts on its own. Before anything is replaced, the confirmation lists
the values of the archive's `config.toml` that **are not already in the current settings** (new or
changed):

- commands and programs: `[[open_rules]]`, `[viewer]` / `[[viewer.rules]]`, `[editor]`, `[diff]`,
  `[[user_commands]]` (`program` and `args`, compared as separate fields; the program is quoted in
  the display when it contains whitespace, so the boundary stays visible) — only the rows the
  launch paths would actually use. Rules are compared **by row**: every command of a row that is
  not present as it is (new, merged, split — merging two rows with the same pattern brings the
  second row's command into the first row's selection menu) is listed, and, since the first
  matching row wins, so is an unchanged row when **a row that preceded it moved behind it or was
  deleted**; the viewer's fallback command is listed when a viewer rule it sat behind is gone;
- `[migemo] dict_path` (read at every start);
- locations off the local drives that the startup **actually opens under the archive's startup
  mode** (the fixed folder in folder mode; when restoring, per pane, the saved tabs if any and
  otherwise the pane path; nothing for Home — so a change that only makes a saved share start being
  used is listed), `pinned_folders` and the user
  commands' `working_dir`. The test is "not on a drive letter", so
  every spelling Windows opens over the network counts (`\\server\share`, `\\?\UNC\…`,
  `\\.\UNC\…`), as does an archive on a share and a search whose base or `in=` root is on one.
  Cloud and connection-scheme locations are not listed — they reach only providers and hosts
  already registered outside the archive — and neither is a mapped drive letter (that needs I/O).
  A location longer than 4096 characters or nesting more than 16 `search` levels is listed as it
  is, without being parsed (parsing recurses per nested search base).

The confirmation also lists **the cloud sign-in app identifiers that change** (#3246), because the
app the browser sign-in goes to gains access to the user's storage once they sign in: `[sharepoint]`
`client_id` / `tenant_id`, `[onedrive]` `client_id`, and the `client_id` of `[google_drive]`,
`[dropbox]` and `[box]`. `[onedrive]` `tenant_id` is not listed (it is not used) and neither is any
`client_secret` (the DPAPI copy wins, and it is a secret). The values are resolved with the same
rules the sign-in uses and compared with the current ones; a value equal to the current one or to
the embedded default (unset, for the bring-your-own services) is not listed. When this list is not
empty the default button is **No**. Google Drive and Box sign out right after the import whenever
their effective `client_id` changes (`apply_byo_credentials`) — that includes a change to unset,
which is not listed because it cannot redirect the sign-in, so such an import can sign them out
with "Yes" still the default; the other services switch to the new app at the next start. The
selection is `domain/config/sign_in_apps.rs`.

When the list is not empty the default button is **No**. The list shows at most 20 rows (the rest as
one "…and N more" row); in each row the command or path comes first (up to 200 characters) and the
pattern or name follows, cut to 40 characters, so that a long pattern cannot push the command out of
view. `exported_at` and `app_version` of the manifest are free text from the archive, so they are
shown with control and bidirectional-control characters removed and cut to 64 characters. The
selection of values is `domain/config/runnable.rs`; restoring one's own backup lists nothing.

If 3 fails, **it aborts without writing anything**. Importing is an operation that starts by
deciding to "throw away the current settings and replace them with something else", so if the
set-aside cannot be taken it is safer not to start (the opposite judgment from the `.bak` of
`ConfigRepository`, which "does not stop save" — that is an ordinary save in which the original
remains on disk, whereas this is the very operation that erases the original). The suffix is
different from the `.bak` ([2.2](#22-read--write-flow)) because consuming the `.bak` at import would
leave no generation to rescue "a launch where the settings fell to the defaults".

If it fails partway through 4, there is no automatic rollback. The material for recovery is the
set-aside `.preimport`, the same policy as other file operations (#543 / #544).

#### Reflection

When the import succeeds, `AppMessage::SettingsImported` is posted ([4](#4-ui-reflection-routes-for-settings-changes)).
When run from the settings dialog, **the dialog is closed on the spot** — each panel holds the
values from the time it was opened in its controls, and if OK were pressed after the import, the
values from before the import would be written back over it.

Exporting reads `config.toml` / `tags.toml` / `tab_sets.toml` on disk as they are. Changes made in
the settings dialog and not yet confirmed with OK are not included (the description text of the
panel says so).

### 3.5 Explorer integration

The "General › Explorer integration" panel (`panel_explorer_integration.rs`) adds an "Open with
NextFiler" entry to the File Explorer context menu (#1398). The registration lives in
`infrastructure/explorer_verb.rs` (`HkcuVerbRegistrar`), which writes the verb under
`HKCU\Software\Classes` for the three places Explorer shows a folder-like context menu. The label is
the catalog key `shell-context-menu-verb`; the default value of each `NextFiler` key is the label,
`Icon` is `"<exe>",0`, and `command` is as follows.

| Key (under `HKCU\Software\Classes`) | `command` default value |
| --- | --- |
| `Directory\shell\NextFiler` | `"<exe>" "%1"` |
| `Directory\Background\shell\NextFiler` | `"<exe>" "%V"` |
| `Drive\shell\NextFiler` | `"<exe>" "%1"` |

- **The registry is the truth, not the config.** Whether the verb is registered is read from the
  registry every time, and nothing is stored in `config.toml`. The registry can be changed from
  outside (by hand, by another copy of NextFiler), so a copy in the config would drift from it. As
  a consequence the state is **not carried by settings export / import** ([3.4](#34-exporting-and-importing-settings)).
- **Partial = unregistered.** The registration counts only when all three `command` keys carry a
  command line; otherwise the panel shows the check box unchecked. A missing label or `Icon` alone
  is not detected, but it is rewritten by the next OK with the box checked. `register` writes the
  `command` key before the label, so a failure midway never leaves an entry that is shown but starts
  nothing.
- **NextFiler's own context menu.** The verb also appears in the shell menu that NextFiler's
  context menu nests under "More" (#797). Choosing it there starts a second process that hands the
  folder to the running window as a new tab, the same as from Explorer, so it is left as it is.
- **Written only on OK.** While the box is checked, every OK rewrites all three keys; this is also
  the repair after the exe is moved (the `command` points at the old path until OK is pressed
  again). While unchecked, every OK removes whatever is left — including a partial registration,
  which opens unchecked and could otherwise never be removed from the panel. Unregistering what is
  absent only reads (no key is created, no notification is sent). Unregistering deletes only the
  three `NextFiler` verb keys; the `shell` keys above them are left alone.
- **HKCU only.** No UAC prompt and no admin rights are needed, and HKLM is never touched.
- **Notification only on change.** `SHChangeNotify(SHCNE_ASSOCCHANGED)` is sent only when a write
  actually changed something, so an OK that changes nothing does not make Explorer refresh.
- **Label language.** The label is written in the language active at OK, so after changing the
  language it is updated on the next OK.
- **The shell does not escape `%1`.** For a drive root the argument arrives as `C:"`;
  `single_instance::repair_shell_quoted_paths` restores it (#1641).
- **Windows 11 placement.** The entry is listed under "Show more options" (or Shift+right-click),
  not in the short default menu. Putting it in the short menu would need `IExplorerCommand` and
  package identity, which is out of scope.
- **Uninstall.** There is no installer, so nothing removes the verb when NextFiler is deleted.
  Users should uncheck the box before deleting NextFiler ([user guide](../../../user/configuration.md)).
- **Verifying it.** The registration can only be verified from a process outside an MSIX package.
  A process started from an MSIX-packaged app (such as the Claude desktop app) writes HKCU into a
  package-private hive that Explorer does not see, and reading it back from inside the same process
  looks correct.

---

## 4. UI reflection routes for settings changes

Changes saved in the settings dialog are reflected in the main window **without a restart**.

```text
Settings dialog OK
  → config_store.save(&config)
  → window_registry::broadcast(|| AppMessage::SettingsChanged)  // to all windows (#798). Carried to each window by WM_APP_DISPATCH
  → each main window (main_window/app_messages.rs) receives it
       reloads config and reflects the difference
```

The main things reflected by the receiving side (`on_settings_changed` in `app_messages.rs`)
(`on_settings_changed` is the canonical list for completeness):

| Setting | What is reflected |
| --- | --- |
| Enable / disable of the cloud | Only when the presence of the current tree roots and the `enabled` in `config` differ, rebuild the tree roots with `MainWindowInitializer::rebuild_tree_roots` (a difference decision so that the tree is not collapsed every time by a theme change and the like) |
| Theme / font | Rebuild with `Theme::new(&config.theme)` and apply to all controls with `LayoutController::apply_theme_all` |
| Rendering effects (Mica / animations) | `apply_theme_all` calls `apply_window_frame_attributes` again to switch Mica (it explicitly specifies `DWMSBT_NONE`, so nothing remains even if it is turned off at run time); animations are flowed into `motion::set_app_animations`, and the spinner timer is re-armed **only when it changed** (#1421) |
| Dimming of the inactive pane | `apply_theme_all` decides the dim amount from `[panes]` and high contrast, and distributes it to the views of all panes with `PaneManager::set_inactive_dim_alpha` (#1429) |
| Key bindings, gestures, double-click, and the launch modifier of incremental search | Call `binding::reload_from_config` and swap the effective values (including the binding table and the slot table of user-command naming) **as one value** (#1409). No difference decision is inserted, and even if all windows call it, the last call wins |
| Dual pane | If different from the current state, switch with `PaneLifecycleController::set_dual_mode` |
| Tree view | If different from the current state, update the display state and resynchronize the panels after recalculating the layout |
| Language | If changed, switch with `i18n::change_language` and rebuild **the strings placed on controls** with `LocaleController::reapply` (the menu bar / the column headers of the list / Part 0 of the status bar / the headings of the tree / the headings of the breadcrumbs, address bar and tabs / names for assistive technology). Labels that look up `fl!` at every draw (the card headings of the Home screen, the placeholder of the list) are redrawn as a side effect of these updates, so no explicit invalidation is done (no difference from the control was seen in-app). Replacing only the loader would leave the strings already written, so what gets rebuilt is gathered at this one place (#1667 / #1675). **The display names of the shell (Desktop, Recycle Bin, Network) are out of scope** — following the display language of the OS is correct |
| Natural-order sort | The run-time flag (process-wide) is updated unconditionally, and only when it differs from **that window's applied value** (`UIState.applied_view`; initialized with the flag at the time the window was created), `set_natural_sort` is applied to the lists and the tree of all panes and all tabs, and `roles_updater` is re-seeded (it rebuilds the name collation keys of all items, so only when there is a difference). The difference is not taken against the flag because, in a notification distributed to all windows, if the first window rewrites the flag, the second and later windows would judge "no change" and not reflect it (#2384) |
| Always-on auto-fit | In the same form as natural order: the flag is updated unconditionally, and it is reflected to all tabs only when it differs from that window's applied value (on: `request_auto_fit`; off: re-fetch the resolved saved widths; #1829 / #2384) |
| Automatic hiding of columns | The flag is updated unconditionally, and a recalculation of the column layout (`refresh_column_layout`) is requested for the lists of all tabs every time (`apply_auto_hide_columns`, #1422). The recalculation is light, so no difference decision is inserted — stopping on a difference from the flag would not reach the second and later windows |
| "Go up" during a quick filter | Copy `filter.clear_on_go_up` into the cache of `UIComponents` (#1442). This is so that `ConfigRepository::load` is not run at every keystroke of "Go up", and it takes effect from the next "Go up" |
| Resident operation (`[resident]`) | Call `resident::apply` and reflect **only the difference** in showing / hiding the tray icon and registering / unregistering `RegisterHotKey` (idempotent. It is distributed to all windows, so it is called as many times as there are windows). A failure is shown as a toast only by the primary window |
| Export formats of Google native formats | Just replace the contents of the cell with `set_google_export_formats` (the live file system instances look at the same cell, so they are not rebuilt; #1885) |
| Use of Everything | Replace the contents of the switch with `set_everything_search_enabled` (the registry of each tab looks at the same handle, so it is not reassembled; #651) |
| Parallel execution (`parallel_transfers`) | `JobManager::set_parallel_transfers`. The flag is read at submission, so it takes effect from the next submission (#1475) |
| Budget of the network reachability probe | `network_reachability::set_timeout_ms`. It is read at every enumeration, so it takes effect from the next navigation (#1376) |
| Auto refresh (`[watch]`) | Only when `watch.apply_config` returns a change, re-arm the watching with `DirWatcherController::reapply_watch_policy` (the debounce window, exclusions and thresholds are read only when the watcher thread is created and attached. Pause is session state and is not touched; #1375) |
| Exclusion of automatic loading in the preview | `PreviewController::apply_config`. When changed, what is being shown is redisplayed with the new exclusions (#1471) |
| Always-hidden patterns (`[filter] hide_patterns`) | Only when `global_hide.apply_config` returns a change, re-enumerate all panes and re-fetch the tree node of the current folder. A temporary release is session state and is not touched (#1457) |
| Icon settings (`[icons]`) | Only when `RolesController::apply_icon_tuning` returns a change, rebuild the roots of the tree and re-fetch the roles of all panes (#1374) |
| migemo dictionary | `migemo.apply_config`. If the dictionary has not changed, it is not re-read (#864) |
| Match method of incremental search (`match_mode`) | Rebuild the matcher with `search_state.set_match_mode`, and if a search is in progress, swap the highlight to the new matcher too (`SearchController::sync_highlight`; #1469) |
| Display of the toolbar / folder bar / status bar | Copy `show_toolbar` / `show_folder_bar` / `show_status_bar` and call `LayoutController::apply_bar_visibility` (which follows through to the extension amount of Mica and the bottom margin of toasts; #1505). Then recalculate the layout |
| BYO credentials of Google Drive / Box | `apply_byo_credentials` re-reads the `client_id` of `config.toml` and the `client_secret` of the DPAPI store, and swaps the running `AuthService`. Only when the credentials actually changed, it discards the session, timers and tokens tied to the old client and prompts for signing in again (#792) |
| "Recent" of the jump list | Copy `config.jump_list_recent_enabled()` and call `JumpListController::refresh` (#799) |
| Notification to all panels | Finally call `PanelHost::refresh_settings` |

> The difference decision for the cloud iterates over the cloud descriptors of the unified scheme
> registry (`navigator::cloud_services()`) and compares whether the tree root of each service is
> currently displayed with the enabled / disabled state in `config`. Adding a service does not
> change this decision code.

Loading the settings ([3.4](#34-exporting-and-importing-settings)) is a separate message,
`AppMessage::SettingsImported`, and **before** the reflection above it rebuilds the holders on the
memory side (`LayoutController::reload_from_config`).

| Holder | Reason for re-reading |
| --- | --- |
| `HistoryManager` | `save_config` overwrites `history` with the result of `to_config()` |
| `RegisteredFolderManager` | Likewise, overwrites `registered_folders` with the result of `to_vec()` |
| `PinnedFolderManager` | Likewise, overwrites `pinned_folders` with the result of `to_vec()` |
| `TagManager` | Assigning or removing just one tag rewrites the whole `tags.toml` |

**What `save_config` writes back with values on the memory side is re-read on the loading side.**
If the correspondence breaks, it silently breaks in the form "I imported it, but it went back to
the original after exit", so the two are placed as adjacent functions in `layout_controller.rs`,
and `import_then_save_config_keeps_imported_values` binds the correspondence. The window position,
tabs and pane configuration are intentionally not re-read (they are the state of the window that is
open now, and bringing a running window into line with the settings file is not the job of
importing).

Importing rebuilds the tree unconditionally. Unlike the cloud difference decision above, this is
because the sections of bookmarks and pins are what changes the most. The launch modifier of key
bindings, gestures, double-click and incremental search takes effect immediately after the
import (#1409), because `binding::reload_from_config` swaps the effective values separately from
the tree rebuild.

For the detailed steps of reflecting the theme (the dark title bar, regenerating fonts, applying
colors to each control), see the [Theme spec](../ui/theme.md).

---

## 5. Tests

- **Serialization round trip**: in the `#[cfg(test)]` block of `src/domain/config.rs`, it verifies
  that `AppConfig` and each sub-structure can round-trip through TOML. This includes behavior that
  depends on serde attributes, such as the rename of the `box` section name, not writing out
  `client_secret`, and loading the old format of `pinned_folders`.
- **Resolution rules for view settings**: in the same block, it verifies the hierarchical fallback
  of `resolved_*` / `set_folder_*` / `apply_view_properties_to` (per-folder → global default, with
  `column_widths` as a per-column overlay) and that a partial upsert does not break other fields.
- **Reading, writing and regression**: in the `#[cfg(test)]` block of
  `src/infrastructure/config_repository.rs`, it verifies the save/load round trip, continuing with
  the defaults for a nonexistent file or invalid TOML, loading TOML fixed at an old version
  (migration regression), and that `registered_folders` is written out as an inline array (and that
  the old array-of-tables format can still be read).

These tests do not depend on the Win32 API, but the crate is Windows-only, so they too run on
Windows only.

---

## 6. Registering credentials (initial setup)

To use cloud storage (SharePoint / OneDrive / Google Drive / Dropbox / Box / pCloud), set the OAuth
client information of each service (`client_id` and so on) in `config.toml`. The repository
ships **`config.toml.example`** with only placeholders, and you copy it for use.

```powershell
# in the same directory as nextfiler.exe
Copy-Item config.toml.example config.toml
```

The `client_id` lines of `config.toml.example` are all **commented-out examples**. If copied as it
is, SharePoint / OneDrive work with the NextFiler default `client_id`, and Google Drive, Box and
Dropbox are in an unconfigured state (registration required). Only for the services where you use
your own app, uncomment the corresponding line and replace it with the real value. Be careful: if
you leave a placeholder string (`YOUR_...`) enabled, it is sent as the actual `client_id` and
sign-in fails.

`client_id` is a public identifier, so it is kept in plain text in `config.toml`. On the other hand,
`client_secret`, the `tenant_id` (a GUID) of a specific tenant and a personal URL history are not
included in the distribution (the policy of [1.1](#11-appconfig) / the [Auth / OAuth
spec](../auth/oauth.md)). `config.toml` itself is already in `.gitignore`.

Note that even if `client_id` is set, a cloud service is **not shown in the left pane by default**.
Either set `enabled = true` for the service you use, or check it in "Network" > "Services" of the
settings dialog ([1.2](#12-sub-structs) / [3.2](#32-responsibilities-of-each-panel)).

### 6.1 Microsoft (SharePoint / OneDrive for Business)

Register an app (a **public client**) in the Azure portal and obtain the `client_id`.

1. [Azure portal](https://portal.azure.com/) → **Microsoft Entra ID (formerly Azure AD) → App
   registrations → New registration**.
2. If you choose **Accounts in any organizational directory + personal Microsoft accounts**
   (multitenant) under "Supported account types", you can operate with `tenant_id` left as
   `common`.
3. For the **redirect URI**, add the platform "**Mobile and desktop applications**" and register
   the loopback `http://localhost` (which allows a loopback on any port). NextFiler listens on
   `http://localhost:{port}` with a dynamic port at authentication.
4. Under "Authentication", enable **Allow public client flows (mobile and desktop)** (do not create
   a client secret).
5. Set the **Application (client) ID** shown in "Overview" to `[sharepoint].client_id` and
   `[onedrive].client_id` of `config.toml`.
6. Only if you want to pin it to a specific tenant, specify a GUID / domain in
   `[sharepoint].tenant_id`. If unset or empty, it operates with `common`. OneDrive for Business
   shares the same AuthService as `[sharepoint]`, so the tenant is decided by
   `[sharepoint].tenant_id` ([OAuth spec](../auth/oauth.md#resolving-tenant_id-and-the-shipped-default)).

> When `client_id` is unset, the NextFiler default public client is used, so if you only want to try
> it, it works without any settings. Register the above only if you use your own app.

### 6.2 Google Drive

Issue an OAuth client of the "Desktop app" type in a GCP project and register the `client_id` /
`client_secret` (Bring-your-own credentials). For the details of the procedure, see [Google Drive
spec §3.0](../filesystem/google_drive.md#30-registering-credentials-bring-your-own-credentials).

- Set `client_id` in `[google_drive].client_id` of `config.toml`.
- **Do not write `client_secret` in `config.toml`.** If you enter it from the settings dialog →
  "Network" > "Google Drive", it is saved in a file encrypted with DPAPI.

### 6.3 Dropbox

Create an app in the [Dropbox App Console](https://www.dropbox.com/developers/apps) and obtain the
**App key**. Because of the PKCE flow, the **App secret is not needed**. For the details of the
procedure, see [Dropbox spec §3.3](../filesystem/dropbox.md#33-oauth-flow-pkce).

- Set the App key in `[dropbox].client_id` of `config.toml` (`dropbox.client_id` in the settings
  list also works; it takes effect after a restart). If unset, the empty string `""`, or only
  whitespace, it is unconfigured, and a message prompting registration is shown without starting
  sign-in (NextFiler does not ship an app key for Dropbox; #2821).
- Register `http://localhost:48484` as the redirect URI (a fixed port, because Dropbox requires an
  exact match).

### 6.4 Box

Create a **custom app** in the [Box Developer Console](https://app.box.com/developers/console),
choose **User Authentication (OAuth 2.0)** as the authentication method, and obtain the `client_id`
/ `client_secret`. The OAuth 2.0 of Box is a confidential client (the token exchange requires the
`client_secret`) and does not support PKCE, so the same Bring-your-own credentials method as Google
Drive is taken. For the details of the procedure, see [Box spec §3.0](../filesystem/box.md#30-registering-credentials-bring-your-own-credentials).

- Set `client_id` in `[box].client_id` of `config.toml`.
- **Do not write `client_secret` in `config.toml`.** If you enter it from the settings dialog →
  "Network" > "Box", it is saved in a file encrypted with DPAPI.
- Register `http://localhost:48485` as the redirect URI (a fixed port, because Box matches
  including the port exactly).

---

## 7. Related documents

- [Config Migration guide](../../development/config_migration.md) — schema versioning and the
  migration procedure
- [Bookmark spec](registered_folders.md) — the data model and UI of bookmarks
- [Keyboard operation spec](keyboard.md) — the default key bindings and customization through
  `[keybindings]`
- [Theme spec](../ui/theme.md) — the immediate reflection flow of theme / font / language
- [Auth / OAuth spec](../auth/oauth.md) — authentication and token storage for cloud storage
- [Async message flow](../../architecture/async_message_flow.md) — the list of `AppMessage` variants
