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
| `version` | `u32` | The version number of the settings schema. When absent it is treated as `0` (before the version was introduced). See [2.3](#23-スキーマバージョニング) |
| `window` | `WindowConfig` | The window position and size and the pane / tab state. It is not an `Option`, but the `[window]` section may be omitted (a missing key takes its default; see "Error handling policy" in [2.2](#22-読み書きフロー)) |
| `language` | `Option<String>` | The UI language code (`"ja"` / `"en"`). `None` means it is decided from the system locale |
| `theme` | `Option<ThemeConfig>` | The theme (color mode) and font settings, the rendering effects (#1421), and the alternating row color (#1430) |
| `history` | `Option<HistoryConfig>` | The navigation history and the address bar input history |
| `sharepoint` | `Option<SharePointConfig>` | The OAuth client information for SharePoint |
| `onedrive` | `Option<OneDriveConfig>` | The OAuth client information for OneDrive |
| `google_drive` | `Option<GoogleDriveConfig>` | The OAuth client information for Google Drive, and the export formats for native formats (#1885) |
| `dropbox` | `Option<DropboxConfig>` | The OAuth client information for Dropbox |
| `box` | `Option<BoxConfig>` | The OAuth client information for Box. Because `box` is a reserved word in Rust, the field is named `box_storage`, and `#[serde(rename = "box")]` makes the TOML section name `[box]` |
| `pcloud` | `Option<PCloudConfig>` | The pCloud settings (#2534). Only `enabled` (there are no credentials, because the public `client_id` is embedded) |
| `registered_folders` | `Option<Vec<RegisteredFolder>>` | The bookmarks. See the [bookmarks specification](registered_folders.md) |
| `tab_decorations` | `Option<Vec<TabDecorationEntry>>` | The tab colors and custom names (#1437). An array of `{path, color, label}`, where `path` is `VirtualPath::to_canonical_url()`. See [1.2](#12-サブ構造体) |
| `pinned_folders` | `Option<Vec<String>>` | The list of pins in the left pane's Pinned section (canonical URL strings of `VirtualPath`). Managed separately and independently of the bookmarks. See [1.2](#12-サブ構造体) |
| `folder_views` | `Option<BTreeMap<String, ViewProperties>>` | The per-folder view settings. The key is `VirtualPath::to_canonical_url()`. See [1.2](#12-サブ構造体) |
| `view_defaults` | `Option<ViewProperties>` | The global default of the view settings (the fallback one level above `folder_views`). See [1.2](#12-サブ構造体) |
| `keybindings` | `Option<BTreeMap<String, KeybindingEntry>>` | The customization of the key bindings. It overrides the default assignments with a map of `"chord" = "command name"` (`KeybindingEntry::Command`, redefined in every context; a space-separated `"X K"` is a two-stroke sequence) and the sub-tables `[keybindings.list]` / `[keybindings.tree]` (`KeybindingEntry::Section`, which replace only that scope; `#[serde(untagged)]`) (#1351). See the [keyboard operation specification](keyboard.md) |
| `keyboard_layout` | `Option<String>` | The layout that selects the layout differences of the default key bindings (`"jis"` / `"us"`; an unknown value is JIS). With `None` it is determined and saved on the first launch, and from then on the saved value is followed (#1529). See [keyboard.md § Customizing key bindings](keyboard.md#キーバインディングのカスタマイズ41) |
| `incremental_search` | `Option<IncrementalSearchConfig>` | The modifier keys that start incremental search (`forward` / `backward` in `[incremental_search]`; a combination of `Ctrl` / `Alt` / `Shift`, or `"none"`. When unset they are `Shift` / `Ctrl+Shift`; #2585 moved the forward default from `Ctrl`). The reserved band follows it (#1380). See [incremental_search.md § Configuring the start modifier keys](incremental_search.md#起動修飾キーの設定1380). The `match_mode` of the same section selects the match method (`"prefix"` prefix match, the default / `"substring"` substring match) (#1469, [§ Configuring the match method](incremental_search.md#一致方式の設定1469)) |
| `zip_filename_encoding` | `Option<u32>` | The Windows code page number used to decode entry names of an archive (the default unless the format declares its own default). See [1.3](#13-zip_filename_encoding-の初回確定) |
| `last_compress_format` | `Option<String>` | The archive format chosen last in the compress command (`"zip"` / `"7z"` / `"tar"` / `"tar.gz"` / `"tar.bz2"` / `"tar.xz"` / `"tar.zst"`). Used for the next initial selection. Unset and unknown values are treated as ZIP. It is not shown in the settings dialog, and is updated each time a compression is run. See [the Compress section of commands.md](commands.md) |
| `last_compress_level` | `Option<String>` | The compression level chosen last in the compress command (`"store"` / `"fastest"` / `"fast"` / `"normal"` / `"good"` / `"best"`). Used for the next initial selection. Unset and unknown values are treated as "Normal". It is not remembered separately for each format. It is not shown in the settings dialog, and is updated each time a compression is run in a format that offers a level. See [the Compress section of commands.md](commands.md) |
| `last_create_dir_enter_created` | `Option<bool>` | Whether the check box was checked last time in the new folder command ("Open this folder after creating it"). Used for the next initial value. Unset is false = stay where the folder was created, as before. It is not shown in the settings dialog, and is updated only when the value changes as a result of creating a folder. See [the "Enter the created folder" section of commands.md](commands.md) |
| `last_extract_skip_single_root` | `Option<bool>` | Whether the check box was checked last time in the extract command ("If the contents are a single folder, do not create that level"). Used for the next initial value. Unset is false = create the level, as before. It is not shown in the settings dialog, and is updated only when the value changes as a result of an extraction. **Whether an archive can be stripped is decided on the extraction side**, so what is stored here is only the user's intent. See [the Extract section of commands.md](commands.md) |
| `batch_rename_presets` | `Option<Vec<BatchRenamePresetConfig>>` | The named presets of the batch rename dialog (array order = drop-down order = saved order). It is not shown in the settings dialog, and is updated only when a preset is saved or deleted in the dialog. See [1.22](#122-一括リネームのプリセットbatch_rename_presets) |
| `mark_pattern_presets` | `Option<Vec<MarkPatternPresetConfig>>` | The named presets of Mark by Pattern (`G`) (array order = popup order = saved order). See [1.25](#125-パターンマークのプリセットmark_pattern_presets) |
| `saved_filters` | `Option<Vec<SavedFilterConfig>>` | The named presets of the savable filter (array order = order of the list in the settings panel = saved order). See [1.33](#133-保存可能フィルターのプリセットsaved_filters) |
| `update_check` | `Option<UpdateCheckConfig>` | The update check at startup (enabled / disabled and the time of the last check). See [1.4](#14-更新チェックupdate_check) |
| `resident` | `Option<ResidentConfig>` | Resident operation (storing in the tray and the global hotkey; #1441). A settings file with no such section is treated as the default (no storing in the tray, no hotkey). See [1.32](#132-常駐運用resident) |
| `jump_list` | `Option<JumpListConfig>` | The taskbar jump list. See [1.5](#15-ジャンプリストjump_list) |
| `editor` | `Option<EditorConfig>` | The explicit choice of the editor opened with `E`, and the handling of a multiple selection. See [1.21](#121-エディターeditor) |
| `diff` | `Option<DiffConfig>` | The explicit choice of the external tool that "Compare with Diff Tool" launches. When unset, WinMerge is detected automatically. See [1.35](#135-差分ツールdiff) |
| `viewer` | `Option<ViewerConfig>` | The registration of the view-only app (viewer) opened with `V`, and the dispatch by extension pattern. See [1.6](#16-ビューアーviewer) |
| `open_rules` | `Option<Vec<LaunchRuleConfig>>` | The dispatch, by file name pattern, of the app opened with `X` / Enter / double-click (array = evaluation order). When no row matches, the file is opened with the Windows association. A row that lists two or more apps shows a selection menu at run time (#1919). See [1.23](#123-開くアプリの振り分けopen_rules) |
| `user_commands` | `Option<Vec<UserCommandConfig>>` | The registration of user-defined external commands listed in the `Ctrl+U` launcher (and, for registrations with `context_menus`, in the right-click menu) (array = launcher order). A registration with `patterns` is listed only when the target file name matches; one with `when` only when the target matches the condition (ItemCondition). A registration with `steps` runs built-in commands in order instead of an external program. See [1.7](#17-ユーザー定義外部コマンドuser_commands) |
| `user_command` | `Option<UserCommandOptionsConfig>` | The settings that apply to the user-defined external commands as a whole (#1345). A section separate from the registration array `user_commands`. A settings file with no such section is treated as the default. See [1.27](#127-ユーザーコマンド全体の設定user_command) |
| `file_colors` | `Option<FileColorConfig>` | The coloring by extension, the dimmed display of hidden files, the warning color for disguised names, the coloring by elapsed time, and the coloring by attribute. See [1.8](#18-一覧の色分けfile_colors) |
| `overlays` | `Option<OverlayConfig>` | The item state overlays (state badges such as Git). See [1.9](#19-アイテム状態オーバーレイoverlays) |
| `tags` | `Option<TagConfig>` | Whether to show file tags (#641 / #1317). The actual tag data is in `tags.toml`, not `config.toml`. See [1.37](#137-タグtags) |
| `migemo` | `Option<MigemoConfig>` | Incremental search that finds Japanese file names from romaji (migemo). See [1.10](#110-migemomigemo) |
| `search` | `Option<SearchConfig>` | The execution of `search://` (whether to use the Everything index). See [1.31](#131-検索search) |
| `panes` | `Option<PaneConfig>` | The dimming of the inactive pane (opt-in). See [1.11](#111-ペインの見せ方panes) |
| `sort` | `Option<SortConfig>` | The common sort settings (natural sort). See [1.12](#112-並べ替えsort) |
| `filter` | `Option<FilterConfig>` | The common settings of the quick filter (whether "Up" first clears it) and the always-hidden patterns shared by all folders. See [1.13](#113-即時フィルターと常時非表示filter) |
| `columns` | `Option<ColumnsConfig>` | The common settings of the columns of the details view (always auto-fit, and automatic hiding of columns). See [1.26](#126-詳細表示の列columns) |
| `navigation` | `Option<NavigationConfig>` | The default behavior of navigation by mouse and cursor ("Up" on a double-click in the blank area). See [1.17](#117-移動の既定動作navigation) |
| `mouse_gestures` | `Option<MouseGestureConfig>` | The mouse gestures by right-drag in the list and the tree (enabled / disabled, the default behavior over a row, and the assignment of direction sequences to commands). See [1.34](#134-マウスジェスチャmouse_gestures) |
| `command_bar` | `Option<CommandBarConfig>` | The commands listed in the command bar (the ones placed directly on the band and the ones stored under "..."). See [1.38](#138-コマンドバーcommand_bar) |
| `preview` | `Option<PreviewConfig>` | Whether, when file stepping in the preview reaches the end of a folder, browsing continues into the adjacent folder (opt-in), the slideshow interval, and the exclude patterns for auto-loading. See [1.30](#130-プレビューpreview) |
| `file_operations` | `Option<FileOperationsConfig>` | The behavior of copy / move (permissions, folder modification times, unattended mode). See [1.18](#118-コピー--移動の振る舞いfile_operations) |
| `confirmations` | `Option<ConfirmationsConfig>` | Whether to show a confirmation before an operation (per kind), whether to confirm the destination of a copy / move, and the default behavior when an operation is started with no marks. See [1.19](#119-操作確認ポリシーconfirmations) |
| `watch` | `Option<WatchConfig>` | The tuning of directory watching (automatic refresh). See [1.14](#114-自動更新watch) |
| `icons` | `Option<IconConfig>` | The responsiveness tuning of icon retrieval (simple mode, extension list, timeout). See [1.16](#116-アイコンicons) |
| `network` | `Option<NetworkConfig>` | The pre-check of the reachability of a network share (the budget for trying TCP 445). See [1.36](#136-ネットワーク到達性の事前チェックnetwork) |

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
| `x` / `y` | `i32` | `100` / `100` | The upper-left coordinates of the window. **Workspace coordinates** (real pixels) derived from `rcNormalPosition` of `GetWindowPlacement`, and restoring is also done with `SetWindowPlacement`. **At startup it is verified that the window is not off screen**, and if it is not on any monitor it returns to the center of the primary monitor (the settings are not rewritten; [UI specification](../ui/layout.md) (section "Restoring the window position and returning from off screen", #1419)) |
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
| `expanded_tree_nodes` | `Option<Vec<String>>` | `None` | The paths of the folder nodes that are **expanded** in the tree (#1456). They are reopened after a restart. The saved form is **a physical path string** (in the form `C:\work`), not a canonical URL. What is listed is an absolute path of `VirtualPath::Physical`; nodes of network locations (UNC and assigned drives; `network_path::is_network_path`), clouds, connection file systems and archives are not listed (`TreeController::is_persistable_expansion_path`; the restore side goes through the same gate). Besides the visible expanded nodes, the branches from the previous run that could not yet be opened (`pending_expansions`) are also written. The order is shallowest first, with an upper limit of 200 entries. The section headings are held by `collapsed_tree_sections`, so they are not included here |
| `new_tab_location` | `Option<String>` | `None` | The initial view of a new tab (`"current"` = the current folder / `"home"` = the Home screen `home://`). Unset and unknown values are both treated as `"current"` |
| `new_tab_find_existing` | `Option<String>` | `None` | Whether "Open in New Tab" merges into an existing tab when one for the same location already exists (`"never"` = always a new tab / `"pane"` = switch to the tab of that pane). Unset and unknown values are both treated as `"never"`. `Ctrl+Insert` and the + of the tab bar are not covered |
| `new_tab_position` | `Option<String>` | `None` | Where in the tab row a new tab is inserted (`"end"` = at the end / `"adjacent"` = right next to the active tab). Unset and unknown values are both treated as `"end"` (the previous behavior). **The tab restoration at startup is not covered**. See [1.29](#129-新規タブの挿入位置new_tab_position) |
| `startup_location` | `Option<String>` | `None` | The location opened at startup (`"restore"` = restore the previous session / `"folder"` = `startup_folder` / `"home"` = the Home screen `home://`). Unset and unknown values are both treated as `"restore"`. See [1.20](#120-起動時に開く場所startup_location--startup_folder) |
| `startup_folder` | `Option<String>` | `None` | The location to open when `startup_location = "folder"`. See [1.20](#120-起動時に開く場所startup_location--startup_folder) |
| `close_tab_focus` | `Option<String>` | `None` | The tab to activate after the active tab is closed (`"right"` = the tab to the right / `"left"` = the tab to the left / `"first"` = the first / `"last"` = the last / `"recent"` = the tab that was active just before). Unset and unknown values are both treated as `"right"` (the previous behavior). See [1.28](#128-タブを閉じたあとの落とし先close_tab_focus) |

#### ThemeConfig

| Field | Type | Meaning |
| --- | --- | --- |
| `mode` | `String` | The color mode (`"system"` / `"light"` / `"dark"`) |
| `font_family` | `Option<String>` | The font name. With `None`, the type ramp default face (`Segoe UI Variable Text` / `Small`; an environment without it falls back to `Segoe UI`) |
| `font_size` | `Option<i32>` | The font size (pt). With `None`, the type ramp default (the px size per `TextStyle`). See the [theme specification](../ui/theme.md) |
| `backdrop` | `String` | Whether to apply the translucent backdrop (Mica + Acrylic for popup menus). `"auto"` (default) / `"off"`. #1421 |
| `animations` | `String` | Whether to run the in-app animations (hover fade / tab spinner). `"auto"` (default) / `"off"`. #1421 |
| `alternating_rows` | `bool` | Whether to lay a band on every other row in the details (List) view. Default `false` (opt-in). See [1.24](#124-交互行色alternating_rows) |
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
| `history` | `Vec<String>` | The history of visited paths |
| `current_index` | `usize` | The current position in the history |
| `input_history` | `Vec<String>` | The input history of the address bar |
| `exclude_patterns` | `Vec<String>` | The input history of copy / move with exclusion (`copy-excluding` / `move-excluding`, #1406). The newest is first, with at most 20 entries |
| `drive_last_dirs` | `BTreeMap<String, String>` | The last visited directory of each drive (#1350). The key is a one-character uppercase drive letter (for example `"C"`), and the value is a path in display form (for example `"C:\\Windows"`). `HistoryManager` holds it while running and saves it to the config at exit. See [1.17](#117-移動の既定動作navigation) |
| `cursor_positions` | `BTreeMap<String, SavedCursorPosition>` | The last cursor position of each folder (#1405). The key is `VirtualPath::to_canonical_url()`, and the value is `name` (the name of the row), `index` (the row position) and `scroll_offset` (px). While running, `HistoryManager` holds it as an LRU (at most 256 entries), and **only the entries for the locations of the tabs open at save time are written** (a tab inside an archive is excluded, because its saved path changes to the parent folder). Nothing is output when it is empty. See [1.17](#117-移動の既定動作navigation) |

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
but `client_secret` is stored in a **DPAPI-encrypted file** and is not written to `config.toml`
(`#[serde(skip_serializing)]`).

How a plaintext `client_secret` left in an old toml is handled is decided by
`resolve_or_migrate_google_drive_secret` / `resolve_or_migrate_box_secret` in `dpapi_secret_store`.

- **When there is a value already saved in DPAPI**, it takes priority, the plaintext is not read, and
  **no migration is performed**. In this case the plaintext is not removed even if it remains in the
  toml (it is still there at the next launch).
- Only when **nothing is saved in DPAPI** and there is plaintext is it migrated to DPAPI, and
  `main.rs` sets `client_secret = None` and then saves the config again. **Only when this re-save
  succeeds** (together with `skip_serializing`) does the plaintext disappear from the toml. If the
  re-save fails, only a `warn` log is written and the plaintext remains.
  If saving to DPAPI itself fails, the plaintext is simply used for that session, and no re-save is
  performed either.

> **A case in which the plaintext keeps remaining**: after the migration the value is in DPAPI, so
> the following launches enter the first branch (the existing value takes priority and nothing is
> migrated). Therefore, if the re-save of the config at migration time fails, that plaintext is not
> removed at the later launches either. Delete the `client_secret` line from your `config.toml` by
> hand, or enter it again in the settings dialog and save (it is rewritten to DPAPI and not output to
> the toml).
For the registration procedure see the [Google Drive specification](../filesystem/google_drive.md) (section 30, "Registering credentials (bring-your-own credentials)") /
the [Box specification](../filesystem/box.md) (section 30, "Registering credentials (bring-your-own credentials)").

`enabled` is a toggle for whether to show that service in the tree root of the left pane, and
`None` (unset) is **treated as disabled = off by default**. The decision is made by the helpers of
`AppConfig` (`sharepoint_enabled()` / `onedrive_enabled()` / `google_drive_enabled()` /
`dropbox_enabled()` / `box_enabled()`), and it is switched from the "Network" > "Services" panel of
the settings dialog ([3.2](#32-各パネルの責務)).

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

Apps Script (`json`) and Vids (`mp4`) have no setting, because Drive returns only one format for
them. For how the selection reaches the exporting side see the
[Google Drive specification](../filesystem/google_drive.md) (section 5.3.1, "Export (open_export, #1874)").

#### RegisteredFolder

One bookmark. It has `path`, an optional `label`, and `cascade` (bool, default false, omitted on
save when false; #1359: expanded as a hierarchical submenu in the cascade destination menu).
For the details of the data model and the UI see the [bookmarks specification](registered_folders.md).

#### TabDecorationEntry

One entry of the tab color and custom name (#1437). It applies to all the tabs that open the same
`path` ([the "Rename Tab / Tab Color" section of commands.md](commands.md)).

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
hard-coded default**. `AppConfig` has resolve / update helpers for each item.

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
- `clear_folder_view` **deletes the whole entry** of one folder ([the "Reset view settings to default" section of commands.md](commands.md)).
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
extraction ([the Extract section of commands.md](commands.md))**. If it were given to only one of
them, the names shown in the listing and the file names that are extracted would disagree for the
same archive (#1283).

What is handed out is **not a single value but a single resolver** (#1502). `main.rs` creates one
`ArchiveEncoding` (`src/application/archive_encoding.rs`) and passes the same `Arc` to the three
parties: the browsing side `ZipArchiveProvider::new(encoding)`, the extraction side
`LocalFileSystem::with_zip_encoding(encoding)`, and the specification UI. Both sides receive the
physical path of the target archive on each call and look up this one place by that path, so the
answers always agree.

This setting is **the default when there is no override**. An override for a single archive can be
set from [the "Specify the archive character encoding" section of commands.md](commands.md), and it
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
  the same meaning** as on the `X` / Enter side ([1.23](#123-開くアプリの振り分けopen_rules)) — even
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
  not match the facts. For details see [the "View" section of the command specification](commands.md).

#### Why the container of the dispatch is `[viewer]` (#1384 / #1358)

The `X` / Enter side also has a table of the same kind, "apps to open by file name pattern"
([1.23](#123-開くアプリの振り分けopen_rules)), but **the place that decides where `V` opens is this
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

The registration of external commands listed in the `Ctrl+U` launcher (#867). The **order of the
array is the order of the launcher**, and it is edited in "External apps > User commands" of the
settings dialog.

| Field | Type | Meaning |
| --- | --- | --- |
| `name` | `Option<String>` | The display name shown in the launcher. A registration with it blank is not listed |
| `alias` | `Option<String>` | An English word name for naming the command from the command palette and `[keybindings]` (#1344). Unset means launcher only |
| `program` | `Option<String>` | The path of the executable, or a name on PATH. Exactly one of this and `steps` (#1536); a registration with both empty or both present is not listed |
| `args` | `Option<String>` | The argument template (macros and `%NAME%` environment variables can be used; for the list see [the command specification](commands.md)). Unset or blank means "no arguments" |
| `working_dir` | `Option<String>` | The template of the working directory (macros and environment variables can be used). Unset or blank is the same as NextFiler's |
| `patterns` | `Option<String>` | The file name pattern of the targets for which this registration is listed (#1358). Unset or blank means always listed. It is written the same way as `patterns` of `[[viewer.rules]]` |
| `when` | `Option<String>` | The condition of the targets for which this registration is listed (#1736). The search token grammar of `ItemCondition` (`type:image` / `size:>1MB` / `attr:hidden` / `after:` and so on). A separate field from `patterns`, combined with AND. Unset or blank means always listed |
| `context_menus` | `Option<Vec<String>>` | The right-click menus in which this registration is listed (#1440 / #1735). `"item"` (on an item of the list) / `"background"` (the blank area of the list) / `"tree"` (the folder tree). Unset or an empty array means launcher only |
| `per_item` | `Option<bool>` | Launch once for each checked item (#1345). Unset or `false` launches only once, as before |
| `steps` | `Option<Vec<String>>` | A sequence of built-in command names to run in order instead of an external program (#1536). Exactly one of this and `program`. The names are resolved all at once at launch, and if even one cannot be found, nothing is started. See [the "Sequence of built-in commands (#1536)" section of the command specification](commands.md) |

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

- **NextFiler does all the quoting.** Both the executable and the paths inserted by macros are
  enclosed as one argument, so there is no need to enclose them yourself like `args = '"$F"'`
  (doing so causes double quoting). The literal parts of the template are not enclosed, so a spelling
  such as `--input=$F` does not break either. The convention differs from the viewer
  ([1.6](#16-ビューアーviewer)), which is "one prefix, quoting is the user's responsibility".
- For the macros that can be used, see [the "User commands" section of the command specification](commands.md).
  `$$` is `$` itself, and an unknown spelling (such as `$JAVA_HOME`) passes through as a literal.
- A registration without a display name, and a registration that does not have exactly one of an
  executable and `steps` (`is_runnable`), are dropped by `AppConfig::user_commands()` (the settings
  dialog saves a registration that is half typed as it is, so the judgment is gathered in one place).
- Deleting everything in the settings dialog saves `user_commands = []` (because deleting the key
  itself would leave the old value).
- A registration that has an `alias` is listed in the command palette (`:`) alongside the built-in
  commands, and a key can be assigned to it from `[keybindings]` (#1344). For the convention of the
  word form, the priority when it collides with a built-in command, and the mechanism by which key
  bindings follow reordering, see
  [the "User-defined commands (#1344)" section of the command specification](commands.md).
  A value whose word form is outside the convention, or one that collides with a built-in, is not
  adopted and falls to `log::warn!` (the settings dialog gives the reason when typing and refuses
  it).
- A registration that has `context_menus` is placed flat at the end of the right-click menu
  (#1440 / #1735). The spellings are `"item"` (on an item of the list), `"background"` (the blank
  area of the list) and `"tree"` (the folder tree), and case and leading/trailing whitespace are ignored. **An
  unknown spelling drops only that one entry, and the parsing of the settings does not fail** — if it
  were made a `Vec<ContextMenuScope>` and left to serde to judge, a single misspelling would drop the
  whole `config.toml` to the default and erase the original at the next save
  ([backup before saving](#保存前バックアップconfigtomlbak)). Because it is a field that decides
  only whether to list, non-local and missing macro values are **not looked at at listing time**
  (it is listed, and the existing toast says the reason at run time).
- A registration that has `patterns` is placed in the launcher and the right-click menu **only when
  the target file name matches** (#1358). It is written with the same `NameMatcher` as the dispatch
  ([1.6](#16-ビューアーviewer)): `m/.../` is a regular expression (#1444), one containing `*` / `?`
  is a whole-name mask, `;` separates alternatives combined with OR, and anything else is a partial
  match. The target is the cursor row / pressed row for `Ctrl+U` and for a right-click in the list,
  and the pressed node for a right-click in the tree. **It is not listed where the target is not
  determined (the blank area of the list).**
  - **This field is the only one looked at at listing time.** The "because it is a field that decides
    only whether to list, non-local and missing macro values are not looked at at listing time"
    above is about circumstances **on the environment side**, and `patterns` is handled differently
    because it is a condition the user explicitly wrote as "list this only for this name".
  - **A launch named by an alias or a key binding is not narrowed.** Since the user is naming that
    registration, silently doing nothing because of the target's name would be harder to explain.
  - A pattern that cannot be read (whitespace only) is treated as **no narrowing**. If it were
    dropped here, the registration would vanish from everywhere the moment it is mistyped and there
    would be no clue to fix it (the same leniency as the unknown spelling of `context_menus`).
  - When there are 0 registrations and when there are some but none matches, a toast is shown with
    **different wording** (the place to go to fix it is different).
- A registration that has `when` is placed in the launcher and the right-click menu **only when the
  target matches the condition** (#1736). It is written in the search token grammar of
  `ItemCondition` (`type:image` / `size:>1MB` / `attr:hidden` / `after:` / name masks and so on), in
  a separate field from `patterns`, combined with **AND**.
  - On an item of the list and in the launcher (the same selection set as `$MF`), it is listed
    **only when all the selected items match**. For the tree and tabs, the pressed node / tab is
    matched as a name and a folder, and a `when` containing a condition whose reading needs extra
    access to the file system, such as size / date / attr, is not listed there (the kind is always
    seen as a folder, so even a tab that opened the root of an archive does not match `type:archive`).
    It is not listed where the target is not determined (the blank area of the list).
  - `content:` / `empty:` / `tag:` / `in:` / `exclude:` cannot be read by `ItemCondition::parse` and
    are dropped (`dropped`). When the condition becomes empty as a result of dropping (only these
    tokens were written), it is treated as no narrowing.
  - **A launch named by an alias or a key binding is not narrowed** (handled the same as
    `patterns`).
- Only when launched from `"tree"`, **the target of the macros is the right-clicked node, not the
  list** (#1735). For details see [the "User commands" section of the command specification](commands.md).
- A registration that has `per_item` is launched **once for each checked item** (#1345). In each run
  `$F` / `$N` / `$MF` point to that one item only, and `$D` / `$O` are kept fixed (the opposite-pane
  item macros of the `$OF` family, `$MO`, `$I` and `$~` are also kept fixed, #1537). It is meant for
  passing to external tools that assume 1 file = 1 process (conversion and upload kinds), and it is
  passed differently from `$MF` (all items to one process).
  - **Only a registration that uses a macro tied to the item (`$F` / `$N` / `$MF`) is repeated.**
    Launching N times a registration that uses only `$D` would merely line up N processes with the
    same arguments, each unrelated to the item (the external tool succeeds, so it becomes an accident
    in a form that does not look like one). "Judging by the macros actually used" is the same rule as
    the judgment of whether it can be launched.
  - The launch order is the **mark order** (= the order of the list). **However, "serial" applies
    only to the order of launching, and the end of the previous process is not waited for** —
    waiting would stop the UI thread for the running time of the external tool. A form that waits for
    completion and then starts the next belongs to #1536 (the sequence of built-in commands).
  - Even if one in the middle cannot be launched, **the rest continue**. What the user asked for is
    "to run this on this sequence", and the decision to give up is not ours to make (the same as the
    multiple launch of `E`). The toast notifies **only the first failure** — only one can be shown, so
    stacking N would make the first reason unreadable.
  - When launched from a right-click in the tree, the target is one node, so the launch is once even
    if `per_item` is written.
  - A runaway with a large number of marks is stopped by `[user_command] confirm_threshold`
    ([1.27](#127-ユーザーコマンド全体の設定user_command)).

Implementation: `src/domain/user_command.rs` (the macro definitions, the template parsing, and the
scope of the right-click menu),
`src/infrastructure/user_command_launch.rs` (inserting values, quoting, and launching),
`src/infrastructure/process_launch.rs` (`CreateProcessW` and the shared part of the Win32 quoting rules),
`src/presentation/command_registry/user_entries.rs` (judging whether an alias is adopted; #1344),
`src/presentation/windows/window_state/user_command_controller.rs` (the launcher and judging the target),
`src/presentation/dialogs/settings_dialog/category/panel_user_commands.rs`, and
`src/presentation/dialogs/user_command_edit_dialog.rs` (the settings UI).

---

### 1.8 File list coloring (file_colors)

The text color of the **name** in the list is changed per extension group, and items with the hidden
attribute are shown in a faded color (#865). In addition, a file name built to disguise itself is
shown with the highest priority in a warning color (#1372). The color of the name reaches only the
name; the Size, Type and Created columns stay in the default color (for details see "Rendering" in
the [ListView specification](../ui/listview.md)). **Only the Modified column** is on a separate axis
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
| Names for assistive technology (MSAA / UIA) | `accessible::get_accName` / `uia::row` / `uia::cell` (all three use the same spelling as the screen) |
| Breadcrumbs and their flyouts | `breadcrumb::segment_label` / `flyout_children` / `apply_tag_labels` / `address_bar_view` (re-applying the display name of the Shell) |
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
- **The gates are separate** (`age_colors` / `created_age_colors`), and only one of them can be
  enabled. The roles are separate too (`modified_color` / `created_color`) — it is normal for the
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
- Pressing OK in the settings dialog while pointing at the same dictionary does not reload it.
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

To make it easy to see which one is the operation target in two-pane use, **the contents of the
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
  [the "Natural sort" section of listview.md](../ui/listview.md).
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

The handling of "Up" during the [quick filter](commands.md) (`/`) (#1442; the "Quick filter" section
of commands.md), and the always-hidden patterns shared by all folders (#1457). A settings file with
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
- The target is the route called as ["Up"](commands.md) (`BackSpace`, and the "Up" button of the
  command bar; the "Go to parent directory" section of commands.md). Opening the `..` row with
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
  the command that toggles it, see [commands.md](commands.md).
- **`held_scopes_operations` is off by default.** It is an opt-in that makes the matching word of a
  held filter also apply to a copy / move with a folder selected and to the descendant computation of
  folder size (#2229). When turned on, in a transfer made while a held filter is still applied, files
  under the folder that do not match the matching word are silently excluded — if only part of the
  contents were carried without the user noticing, it could be mistaken for data loss, so it does not
  apply by default. The metadata conditions of the held word (`width:` and the like) are also read
  and evaluated one by one by the job (#2577). For details see
  [features.md "Search and filtering"](../features.md#3-検索絞り込み). The toggle is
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
  [batch rename](commands.md) (the "Batch rename" section of commands.md) and of the quick filter.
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
| `double_click` | `Option<BTreeMap<String, String>>` | The effective table of held modifier keys (a combination of Ctrl/Shift/Alt) -> command name for a double-click **on a row** of the list (#1737). Unset, and a combination with no assignment, are **disabled** (it opens with `ILVN_ITEM_ACTIVATED` as before) |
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
- What is called is the same `navigate_go_up` as ["Up"](commands.md) (the "Go to parent directory"
  section of commands.md). It is not `navigate_go_up_ignoring_filter`, which is used by Enter /
  double-click on the `..` row, so if `filter` ([1.13](#113-即時フィルターと常時非表示filter)) is on, the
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
  assignment it falls back to activation in the same way. The table is consulted only on an exact
  match (all three of Ctrl/Shift/Alt matching), so an assignment for `"Ctrl"` does not work for
  `Ctrl+Shift`. The target of the command **always includes the double-clicked row** — if that row
  was checked before the click it is the checked set, and if it was outside the checks the checks are
  cleared and it is that one row (making it "if there are checks, the checks are the target" as in
  key operations would make a different item from the pointed row be operated on, between commands
  that take their target from focus and those, such as Properties and Delete, that take it from the
  checks). Because the `WM_LBUTTONDOWN` of the first click rewrites even **the checks** (Ctrl toggles
  the selection and Shift selects a range; #600), for a modifier combination that has an assignment
  the selection state is saved just before the first click (`pre_modifier_click`), and at the second
  click it is restored and then that row alone is highlighted
  (`ItemListController::on_modifier_dblclick_command`). When the same modifier combination is
  written twice in different notations, the later one in the lexicographic order of the notation
  remains and a warning is output. Tree-only commands are already excluded at the resolution point of
  `binding::double_click_command`.

#### The three cursor movement toggles (#1482)

The manners of the two-pane keyboard file manager (AFxW) are provided as three independent opt-ins.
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
  `Right` is assigned in `[keybindings]`, **the user's assignment takes priority** (an exact-match
  assignment is intercepted before it reaches the list). The view only sends the fact of the press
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
| `move_acl` | `Option<String>` | The access rights of the move destination. `"keep"` (default) = the carried explicit ACEs and the blocking as they are / `"reinherit"` = clear the blocking, drop the explicit ACEs, and align with the inheritance of the move destination |
| `preserve_dir_timestamps` | `Option<bool>` | Whether to restore the **modification time** of the folders that were carried to the same time as the source. `None` / unset and `false` are disabled (default, current behavior = the time the contents were written) |
| `unattended` | `Option<String>` | The default behavior for a same-name conflict (unattended mode). `"off"` (default, current behavior = ask every time) / `"overwrite"` / `"skip"` / `"keep-both"` / `"newer"` (keep the newer one) |
| `timestamp_tolerance_secs` | `Option<u32>` | The tolerance (seconds) within which modification times are regarded as "the same time" in a comparison. `None` / unset is **2 seconds**, and `0` is a strict comparison. Clamped to 0 to 86400 (1 day) when read |
| `flatten_separator` | `Option<String>` | The separator character used when [Copy / Move with Folders Flattened](commands.md) concatenates the location into the name (the "Copy flattened / Move flattened" section of commands.md). `None` / unset is `"_"`. It must be **one character usable in a file name**, and an empty string, two or more characters, `\ / : * ? " < > \|`, and control characters all fall to the default |
| `parallel_transfers` | `Option<bool>` | Whether to run operations between unrelated destinations (copy / move / duplicate / compress / extract) at the same time. `None` / unset and `false` are disabled (default, current behavior = one at a time) |
| `verify_after_copy` | `Option<bool>` | (The default of) whether to re-read the source and the destination after a copy and compare them with SHA-256. `None` / unset and `false` are disabled (default, current behavior = no verification) |
| `verify_after_move` | `Option<bool>` | (The default of) whether, for a move across file systems or across volumes, to re-read the source and the destination before deleting the source and compare them with SHA-256 (#2621). `None` / unset and `false` are disabled (default, current behavior = no verification) |
| `virtual_trash_days` | `Option<u32>` | The number of days to keep deletions set aside in the Virtual Trash (#1434). `None` / unset is **7**, clamped to an upper limit of 3650. **`0` disables the Virtual Trash**, and deletion on a storage location without a Recycle Bin becomes permanent deletion as before |
| `virtual_trash_max_mb` | `Option<u64>` | The upper limit (MiB) of the total size that one deletion can set aside into the Virtual Trash. `None` / unset is **1024**, clamped to 1 to 1048576. If it is exceeded, nothing is deleted and `Shift+Delete` is suggested |
| `attention_flash_taskbar` | `Option<bool>` | Whether to flash the taskbar button, when a job completes or input is awaited and the window is not in the foreground (#2669). `None` / unset and `false` are disabled (default, current behavior). For details see [the section below](#attention_flash_taskbar2669) |
| `attention_restore_minimized` | `Option<bool>` | Whether, on the same trigger, to restore the window to its original size if it was minimized (#2669). `None` / unset and `false` are disabled (default, current behavior). For details see [the section below](#attention_restore_minimized2669) |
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
  on move, the explicit ACEs and the blocking are carried and the permissions of the sharing side do
  not come along — **either choice has a direction of accident** (if it is re-inherited, the original
  explicit ACEs are dropped; if it is brought over, an ACE that is too loose follows into a place with
  strict restrictions). It is rewritten only when the user chooses.
- **An unknown spelling falls to the default.** The settings file can be written by hand, so a typo
  must not fall to the side of "rewriting the permissions without anyone knowing" (the same
  convention as `theme.backdrop` #1421). Case is also distinguished, so `"Preserve"` becomes the
  default.
- The range in which it takes effect is as written in [Copy](commands.md) / [Move](commands.md) (the
  "Copy" and "Move" sections of commands.md), and is limited to **the top-level items transferred,
  items that were not overwritten, and a source and a destination on the same local volume**. Of
  course clouds / connection file systems are out, and **an SMB share is out of scope even if it has
  NTFS as its backing** (the judgment is by a match of the volume GUID, and a path on the network has
  no GUID). Between different volumes is also out of scope, which is the range that #1589 leaves
  unverified.
- A move adjusted with `move_acl = "reinherit"` also **gets its permissions back with
  [Undo](commands.md)** (the "Undo" section of commands.md). The values to restore are those recorded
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
  [the table of section 4.3](../ui/dialogs/properties.md) (section 4.3, "Capability query on the
  FileSystem side")). Even if the write-back fails, **the transfer itself is not made to fail** (the
  bytes have already been carried, and calling the failure to align the times "the copy failed"
  would be contrary to the facts). The failure is left in the warn log.
- **Under a reparse point (junction / symbolic link) is out of scope.** The scan of the source does
  not descend into links by the same rule as #1516, so a destination folder created by the shell
  duplicating the entity at the link target stays at the transfer time.
- **It does not apply to [Duplicate](commands.md) or [Folder Sync](commands.md)** (the "Duplicate" and
  "Folder sync" sections of commands.md). Duplicate is a separate route, `duplicate_item`, and sync is
  a separate operation with its own confirmation flow.
- **This setting is for folders only. There is no setting for the modification time of files**
  (#1827. A local native transfer has always had the OS preserve it, and the cross-FS streaming route
  also writes it back for each file it has finished carrying). Even if this setting is left off,
  copying from a cloud or an archive to local does not lose the file's dates. The same is true for
  folder sync. However, as with folders, this holds **only when the destination accepts changing the
  time**, and a server-side transfer completed within the same cloud is not specified, as stated in
  [Copy](commands.md) (the "Copy" section of commands.md).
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
  [Undo](commands.md) (the "Undo" section of commands.md) — something at the restore destination means
  "the operation to be undone had overwritten it", and silently handling that by the policy of the
  setting would make the undo a second destruction. It also does not apply to
  [Duplicate](commands.md), [Folder Sync](commands.md) and [Extract](commands.md) (the "Duplicate",
  "Folder sync" and "Extract" sections of commands.md) (sync has its own confirmation flow and is a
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
  [the "Copy" section of commands.md](commands.md).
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
    - "Newer than the opposite pane" in [Mark by Folder Comparison](commands.md) (the "Mark by folder
      comparison" section of commands.md)
    - The difference judgment of [Folder Sync](commands.md) (it passes through the same index as the
      comparison marks) (the "Folder sync" section of commands.md)
    - The "newer" mark that the [overwrite confirmation dialog](commands.md) puts on the modification
      time row (the "Copy" section of commands.md)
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
[the deletion section of commands.md](commands.md), and the record is in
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
  of the destination input dialog ([Copy](commands.md), the "Copy" section of commands.md). The check
  takes effect for that one transfer only and is not written back to the settings. A transfer that does
  not go through the dialog (drag and drop, paste, transfer to a bookmark) stays at the value of the
  setting.
- **This key applies only to copy and its [Redo](commands.md)** (the "Redo" section of commands.md).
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
  result becomes canceled, but what was carried remains able to be [undone](commands.md) (the "Undo"
  section of commands.md). A canceled job does not show the list dialog, like other transfers, so the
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

The move version of [`verify_after_copy`](#verify_after_copy1387). A move across file systems or
across volumes is "copy and then delete the source", so the source and the destination are compared
**before** the source is deleted, and the source is deleted **only for the items that matched**.

- **The default is off.** It takes time for the re-reading.
- This value is the **default**, and becomes the initial value of the "Verify before deleting the
  source" check box of the destination input dialog ([Move](commands.md), the "Move" section of
  commands.md). The check takes effect for that one transfer only and is not written back to the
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

### 1.19 操作確認ポリシー（confirmations）

操作を始める前に確認を出すか（種別ごと）と、コピー / 移動の宛先を確認するか、マークが 1 件も
無いまま操作を起こしたときの既定動作（#1484）。セクションごと無い設定ファイルは**どれも既定＝
現行挙動**として扱います。

| フィールド | 型 | 既定 | 意味 |
| --- | --- | :---: | --- |
| `before_copy` | `Option<bool>` | `false` | コピーを始める前に確認する |
| `before_move` | `Option<bool>` | `false` | 移動を始める前に確認する |
| `before_delete` | `Option<bool>` | **`true`** | ごみ箱へ送る削除の前に確認する |
| `before_permanent_delete` | `Option<bool>` | **`true`** | 恒久削除（#862）の前に確認する |
| `ask_transfer_destination` | `Option<bool>` | `false` | 2 ペインのコピー / 移動でも宛先入力ダイアログを挟む（初期値は反対ペイン。#1403） |
| `unmarked_action` | `Option<String>` | `"operate"` | マークが無いまま操作キーを押したとき。`"operate"` / `"mark"` / `"nothing"` |

```toml
[confirmations]
before_copy = true
before_move = true
before_delete = false
before_permanent_delete = true
ask_transfer_destination = true
unmarked_action = "mark"
```

`[file_operations]`（[1.18](#118-コピー--移動の振る舞いfile_operations)）と分けてあるのは、
あちらが「運ぶときに何を保つか」で、こちらが「どこで手を止めるか」だからです。設定ダイアログ
では確認を**増やす**側（ここ）と**減らす**側（無人モード）を「確認」の下に並べます。

#### 操作前の確認（`before_*`）

- **既定はすべて現行挙動。** 削除の 2 つだけ `true` なのは、削除の確認がもともと常に出て
  いるためで、ここは確認を**減らす**側のトグルになります。コピー / 移動は逆に、既定 `false`
  から増やす側です。Files の「常時 / 完全削除のみ / 確認なし」に当たる 3 通りは、削除 2 つの
  組み合わせで表せます。
- **コピー / 移動の確認は転送の合流点（`submit_transfer`）に置きます。** キー・メニューの
  コピー / 移動だけでなく、**内部 / 外部のドラッグ＆ドロップ、クリップボードからの貼り付け、
  登録フォルダーへの転送、選択を新しいフォルダーへ移す（#1412）にも出ます**。入口ごとに
  置くと、入口を足すたびに取りこぼしが再発します（#1672 と同じ型）。
- **外部からのドロップだけは、確認を投函せずその場で待ちます**（#1957）。他の経路の確認は
  `AppMessage` として投函してから開きます（`&mut WindowState` を握ったまま `MessageBoxW` を
  出せないため。`tests/modal_dialog_borrow_test.rs`）が、`IDropTarget::Drop` は**戻り値が
  そのままドラッグ元へ返す `DROPEFFECT` になる**ので、答えを待たずに戻ると「受理しなかった」と
  伝えた操作を後から実行することになります——ドラッグ元が拒否を見て一時データを片付けたり、
  利用者が消えたと思って引き直したりすると、出所の消失や二重投入になります。この経路が同期で
  待てるのは、`Drop` が COM の呼び出しで `wnd_proc` の借用の内側に居ないためです（借用は
  `handle_external_drop` が 3 区間へ割ります）。門番の述語と文言は合流点と共有しているので、
  **設定の読み方が経路で分かれることはありません**。
- **ただし「合流点は 1 つ」ではありません。** 転送ジョブを直に投入する経路が別に 3 本あります
  （#1916 で数え直したもの）。**合流点に次の門番を足す人は、その 3 本それぞれで要るかどうかを
  判断してください**——判断しないまま増やすと、同じ設定が経路ごとに違う意味を持ちます。
  一覧は `submit_transfer_with_policy` の**本体先頭のコメント**（門番を足す人が手を入れる
  場所そのもの）に置き、`tests/transfer_convergence_test.rs` が AST で数えて縛ります。
  4 本目が生えるとテストが赤になり、一覧へ足すか合流点へ寄せるかを決めるまで通りません
  ——`JobManager` が外から呼べる形で持つ `request_*`（`pub(crate)` などの制限付き公開を
  含む）は全体集合を鏡写しにしてあるので、**新しい転送系のジョブを足したときも「これは
  転送か」を分類しないと通りません**。
- **取り消し（Undo）の戻し転送には出ません**（例外 1）。`UndoController` は `submit_transfer`
  を通らずジョブを直に投入します。無人モード（#1448）を戻し転送に効かせないのと同じで、
  取り消しは利用者が既に一度答えた操作の巻き戻しにあたります。
- **「選択項目を新しいフォルダーへ移動」（#1412）だけは、フォルダーを作ったあとに訊きます。**
  この経路は `create_dir` の完了通知を受けてから転送を投入する（`move_into_created_dir`）ため
  です。断ると空のフォルダーが残ります——作成そのものは利用者が名前を入力して実行した別の
  操作なので、巻き戻しません（#543 / #544 の「自動でロールバックしない」と同じ扱い）。
- **フォルダーの同期（#940）には効きません**（例外 2。**恒久的な例外と決めました**。#1916）。
  実行内容が `(sources, dest)` に落ちないためです——プランは「宛先ごとに分かれたコピー群 ＋
  ミラーの削除群」で、しかも**削除を先に流す順序**に意味があります（種別違いの置き換えで順序が
  逆になると、置いたばかりのファイルを削除が持っていく）。合流点は宛先 1 つの転送しか表せない
  ので、寄せるには N ジョブへ割ることになり、通し進捗・キャンセル・その順序保証がまとめて
  壊れます。確認を重ねないのも決めのうちで、同期は実行前に**差分の全件を一覧で見せて承認を
  取る**——「N 件をコピーします」より強い確認なので、重ねると同じ問いが 2 回になります
  （展開 / 圧縮の宛先入力ダイアログを確認の代わりと見なすのと同じ扱い）。
- **複製（#1427）は合流点を通りませんが、`before_copy` は効きます**（例外 3）。
  `submit_duplicate` が `request_duplicate_items` を直に投げる——運ぶのが
  `(sources, dest)` ではなく項目ごとの新しい名前なので寄せられない——ため、**確認だけを投入元の
  承認関数 `confirm_duplicate` へ足しました**（#1924）。決めているのは件数ではなく**承認を
  兼ねるダイアログが出るかどうか**です。
  - **1 件**: 名前入力ダイアログが出て承認を兼ねるので、確認は重ねません（展開 / 圧縮に専用
    トグルを置かないのと同じ理由）。
  - **複数件**: 名前を訊かないので承認を兼ねるものが 1 つもありません。`before_copy` が on の
    ときだけ「N 件を複製します」と訊きます。引くトグルがコピーのものなのは、複製が内部でも
    コピーとして扱われている（進捗ラベル・`copy_acl`・タグ追従の `is_move: false`）ためです。
  - 既定（`before_copy = false`）では**どちらの件数でも現行どおり**何も増えません。#1924 の前は
    `before_copy = true` を明示した利用者にも複数件だけ無確認で、**件数の多い側だけ訊かない**
    状態でした。
- **ごみ箱の中の項目の恒久削除（#1600）とごみ箱を空にする（#1326）には効きません。** どちらも
  シェルの `delete` verb / `SHEmptyRecycleBin` が自前の確認を出し、`CMIC_MASK_FLAG_NO_UI` を
  立てても抑止できません（実測 #1765）。設定で消せないので、トグルの対象外です。
- **展開 / 圧縮のトグルはありません。** どちらも実行前に宛先入力ダイアログが必ず出るので、
  確認の役割は既に果たされています（Enter 一発で現行同等）。重ねると同じ問いが 2 回に
  なります。なお「書庫の中から取り出す」（#1364）は転送の合流点を通るため、コピーのトグルが
  効きます。
- 判定は `permanent` を**倒したあと**に引きます。恒久削除を保証できない FS が混ざれば通常削除
  へ倒れる（#862 / #1757）ので、実際に行う削除の種別でトグルを選びます。

#### 宛先の確認（`ask_transfer_destination`）

- 既定オフ＝現行挙動（2 ペインなら反対ペインへ即投入）。オンで 2 ペインでも宛先入力ダイアログが
  出る。初期値は反対ペインの現在フォルダー。そのまま Enter なら現行と同じ結果。1 ペインは元から
  尋ねるので変わらない。
- 読むのは転送の**入口**（`FileOperationController::handle_transfer_paths`）1 か所で、合流点
  （`submit_transfer`）ではない。宛先が決まる前の話で、D&D・貼り付け・登録フォルダーへの転送・
  「選択項目を新しいフォルダーへ移動」のように宛先が操作そのもので決まる経路には効かない。
  D&D の実行前に手を止めたいなら `before_copy` / `before_move`（上）を使う——あちらは
  ドロップにも出て、件数と宛先を名乗る（#1403 の後続コメントが求めた「D&D にも確認」は
  そちらで満たされている）。
- `before_copy` / `before_move` とは独立。両方オンなら宛先を入力した後に確認も出る（1 ペインの
  現行と同じ重なり方。展開 / 圧縮のように「ダイアログが確認を兼ねる」扱いにはしていない）。
- ダイアログには「衝突時」コンボ（#2017）が並び、その転送 1 回だけの同名衝突の方針を選べる。
  初期値は `[file_operations] unattended`（上の `unattended` 節を参照）。

#### マークが無いときの既定動作（`unmarked_action`）

| 値 | 動作 |
| --- | --- |
| `"operate"` | カーソル位置の項目をそのまま対象にする（**既定・現行挙動**） |
| `"mark"` | カーソル位置の項目をマークするだけで、操作は始めない。もう一度押すと実行される |
| `"nothing"` | 何もしない |

- **効くのはマーク集合を対象として消費するファイル操作コマンドだけ**です。対象の表は
  `command_handler.rs` の `MARK_CONSUMING_COMMANDS` 1 か所にあり、`WM_COMMAND` の合流点
  （`CommandHandler::handle`）で門番を通します。メニューバー・コマンドバー・パレット・
  キー割当はすべてここへ合流するので、門番も表も 1 つで足ります。
- 載せないのは (1) 読み取り専用（情報の表示・パスの複写・重複検索）、(2) カーソル 1 件に固有
  （開く・編集・ビューアー・その場改名）、(3) 貼り付け（運ばれるのはクリップボードの中身）、
  (4) タグ（ファイルの実体に触れず、同じキーで外せる）です。
- ツリーにフォーカスがあるとき**素通りするのは、対象がフォーカスに追随するコマンドだけ**です
  （表の `MarkTarget::FollowsFocus`）。そのときの対象はツリーのノードそのもので、マークという
  概念がありません。**対象が一覧固定のコマンド（`MarkTarget::ListOnly` ＝ 複製・分割・結合・
  属性変更・日時変更）はフォーカスに関係なく効きます**——これらは `panes[active_idx]` を直に
  引くので、ツリーを選んだまま実行しても対象は一覧のマーク集合です。一律に素通りさせると、
  ツリーにフォーカスしたまま押した複製が未マークのカーソル行をそのまま複製します
  （PR#1914 のレビュー指摘）。属性変更・日時変更のツリー版は `IDM_TREE_ATTRIBUTES` /
  `IDM_TREE_TIMESTAMP` という**別のコマンド**で、そちらはマークを見ないので表に載せません。
- **コマンド 1 つに対して対象の採り方が 1 つとは限りません。** 展開（`IDM_FILE_EXTRACT`）は
  カレントが書庫の中なら `extract_from_open_archive` へ分岐し、そこは `pane_selection_entries`
  ＝一覧固定（ツリーは書庫の外のフォルダーを指しうるため）、書庫の外なら `get_selected_paths`
  ＝フォーカス追随、と文脈で変わります。表ではこれを `MarkTarget::ListOnlyInArchive` として
  分岐ごと写しています——片方だけ見て分類すると、もう片方の文脈で門番が実際の対象採取と
  ずれます。
- `"mark"` でも **`..`（親フォルダー）はマークしません**。`..` はファイル操作の対象にならない
  （#1274）ので、結果は `"nothing"` と同じになります。
- **コマンドの淡色表示（グレーアウト）はこの設定を見ません。** `CommandContext` は選択が動く
  たびに組み直されるホットパス（#1266）で、そこへ設定の読み取りを混ぜると矢印キー 1 打ごとに
  TOML の解析が UI スレッドへ乗ります。「実行できるのに押せない」より害が小さい側を採る
  という #1274 のポリシーにも沿います。
- 設定は**キャッシュしません**（`WindowState::confirmation_policy`）。値が要るときにその場で
  読み直すので、設定ダイアログで変えた直後の 1 回目から効きます。裏返すと**要らないときは
  読みません**——門番がこれを解くのはチェックが 1 件も無いと分かってからで、マーク済みの
  通常経路では読みません（#1917）。コピー / 移動 / 削除には実行前確認（`before_*`）という
  別の読み手がいますが、それ以外のマーク消費コマンド（複製・属性変更・圧縮など）では
  この門番が唯一の読み手なので、マークがあればそのコマンドのあいだ 1 度も読まれません。

実装: `src/domain/confirm_policy.rs`（既定値・綴りの解釈・`ConfirmationPolicy`）・
`src/domain/config.rs`（`ConfirmationsConfig`）・
`src/presentation/windows/window_state/state.rs`（`confirmation_policy` ＝ **設定を読む 1 か所**）・
`src/presentation/windows/window_state/file_operation_controller/operations.rs`
（`confirm_transfer` と `delete_paths_inner` の門番）・`src/presentation/command_handler.rs`
（`MARK_CONSUMING_COMMANDS` と `passes_unmarked_gate`）・
`src/presentation/dialogs/settings_dialog/category/panel_confirm_before.rs`。

---

### 1.20 起動時に開く場所（startup_location / startup_folder）

起動したときにどこを開くか（#1472）。どちらのキーも無い設定ファイルは既定
（前回のセッションを復元する＝**現行挙動**）として扱います。`[window]` セクションに置くのは、
この設定が効く／殺す対象（`left_tabs` / `left_pane_path` / `is_dual_pane`）と、同じ形の
「場所の方針」である `new_tab_location` がそこにあるためです。

| 値 | 開く場所 |
| --- | --- |
| `"restore"`（既定） | 前回終了時のペイン / タブをそのまま復元する（#1472 以前からの挙動） |
| `"folder"` | `startup_folder` をタブ 1 枚で開く |
| `"home"` | ホーム画面（`home://`）をタブ 1 枚で開く |

```toml
[window]
startup_location = "folder"
startup_folder = "D:\\work"
```

- **未知の綴りは既定（復元）へ倒します**（`new_tab_location` #1261 と同じ規約）。enum ではなく
  文字列で持つのは、打ち間違いで**設定ファイル全体が既定へ落ちない**ようにするためです
  （`ConfigRepository::load` はデシリアライズ失敗を全体のフォールバックとして扱う）。
- **`"folder"` なのに `startup_folder` が未設定 / 空白だけのときも復元へ倒します。** 行き先の
  無い「固定フォルダー」は起動のたびに `C:\` を開くだけで、利用者が選んだ意味を持ちません。
  この判断は `AppConfig::startup_location()` 1 か所が持ち、消費側は成立している組み合わせしか
  受け取りません。
- 固定フォルダー・ホームは**左右のペインとも同じ場所**をタブ 1 枚で開きます。2 画面分割
  （`is_dual_pane`）とツリー・バーの表示状態はレイアウトなので、モードに関わらず復元します。
- 固定フォルダーが**実在しない**ときは `C:\` を開きます（復元パスが実在しないときと同じ）。
  実在の確認に `Path::exists()` は使いません（到達できないネットワークパスで起動が数十秒
  固まる。#1198）。`drives://` や `tag://{id}` のような疑似パスはファイルシステム上の実体を
  持たないので、この足切りを通しません。
- 固定フォルダーが**書庫**を指していれば、その中身のルートを開きます（アドレスバーと同じ
  #1212 の規則）。`foo.zip` という名前のディレクトリは書庫にしません（判定は拡張子ではなく
  実体）。
- **セッションの保存はモードに関わらず行います。** 復元モードへ戻したときに、直前の
  セッションから続けられるようにするためです。
- 起動引数（`argv` / IPC）で場所を渡された起動では、この設定で開いたあとにその場所へ移動
  します（`IpcCommand` はウィンドウ生成後に処理されるため）。
- 設定ダイアログの「全般 > 起動」にラジオボタンとフォルダーの入力欄があります。入力欄と
  「参照...」は**固定フォルダーを選んでいる間だけ**有効です。

実装: `src/presentation/windows/window_state/startup_tabs.rs`（モードからタブ列を決める判断と
書庫の解釈）・`src/presentation/windows/window_state/initialization.rs`（ペインの構築）・
`src/presentation/dialogs/settings_dialog/category/panel_startup.rs`。

### 1.21 エディター（editor）

`E` キーで開くエディターの明示指定と、チェックで複数選択しているときの扱い（#1490）。
セクションごと無い旧 config は「明示指定なし・カーソル行 1 件」＝ #1886 までの挙動になる。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `command` | `Option<String>` | エディターを起動するコマンドラインの**前置き**。未設定・空白のみは「明示指定なし」で、`E` は Windows の `edit` 動詞へ回る |
| `multiple` | `Option<String>` | 複数選択時の動作。`"focused"`（既定）/ `"together"` / `"separate"`。未知の文字列は既定へ倒す |
| `confirm_threshold` | `Option<i64>` | 対象がこの件数**以上**なら起動前に確認する。未設定は既定 10 件、`0` は確認しない。読み出し時に 0〜100000 へクランプする |

```toml
[editor]
command = '"C:\Program Files\Microsoft VS Code\Code.exe" -n'
multiple = "together"
confirm_threshold = 10
```

- `command` の書き方は[ビューアー](#16-ビューアーviewer)と**まったく同じ規約**である——値は
  前置きで、起動時にそのまま先頭へ置き、末尾へ引用符で囲んだ対象パスを足す。したがって
  引数付きの登録がそのまま通り、前置き側の引用は利用者の責任になる。組み立ても起動も
  `src/infrastructure/external_app_launch.rs` の 1 か所を共有しており、「`V` では動く書き方が
  `E` では動かない」が起きないようにしてある。拡張子別の振り分け（#1358 / #1384）も同じ
  規約に乗る予定。
- `multiple` の既定が `"focused"`（＝現状維持）なのは、`E` が #1886 まで一貫してカーソル行
  1 件だったから。既定を変えると**設定を触っていない環境の挙動が黙って変わる**。
- **`"together"` は `command` の指定があって初めて成立する。** `edit` 動詞（`ShellExecuteW`）は
  1 回に 1 ファイルしか受け取らないので、指定が無ければ `"separate"` と同じ動作になる。
  ただし**畳むのは起動の判定だけ**で、config の値はそのまま保つ——ここで畳むと、明示指定を
  消して設定ダイアログを開き直しただけでコンボボックスの選択が別の値へ変わってしまう。
- `confirm_threshold` が数えるのは**ファイルの件数**で、起こすプロセスの数ではない。
  `"together"` の 1 プロセスでも 500 件を渡してしまえば事故であることに変わりはない。
  既定 10 件は他ファイラーの実績（As/R 16 件、One Commander 3.108.0 は 10 件）の低いほうへ
  寄せてある——出過ぎる確認は `0` で消せるが、出なかった 30 プロセスは後から閉じるしかない。
- 型が `i64` なのは、負値や桁違いの値を書かれても**このキーだけを**クランプで吸収するため。
  狭い型にすると範囲外の 1 行で `AppConfig` 全体のデシリアライズが失敗し、`ConfigRepository::load`
  が設定をまるごと既定へ戻してしまう（`panes.inactive_opacity` と同じ理由）。
- 設定ダイアログで入力欄を空にすると `command = ""` として保存される（キーごと消すと旧値が
  残ってしまうため）。空文字列・空白のみは `AppConfig::editor_command()` が未指定へ畳む。
- `"together"` で選びすぎると `CreateProcessW` のコマンドライン上限（終端 NUL を含めて
  32,767 文字）に当たる。**起動を試みる前に**専用の文言で断る——超えたまま渡すとプロセス生成
  そのものが失敗し、1 件も開かないうえに「外部アプリで開けませんでした（…）」という
  **登録したエディターが悪いように読める**案内になる。判定は起動 1 回ぶんごとなので、
  `"separate"` なら同じ選択でも開ける。`confirm_threshold` は件数を確認するだけで長さは見ない。
- 起動しない場合（フォルダー・ごみ箱・外部へ渡せない FS・出所を解決できない行・コマンドラインが
  長すぎる）と起動の失敗は、無反応にせずトーストで理由を知らせる。判定の詳細は
  [コマンド仕様の「編集」](commands.md#編集)。

実装: `src/infrastructure/external_app_launch.rs`（コマンドラインの組み立てと起動。ビューアーと
共有）・`src/presentation/windows/window_state/file_execute_controller.rs`（対象・拒否条件・
件数の関門）・`src/presentation/dialogs/settings_dialog/category/panel_editor.rs`（設定 UI）・
`src/presentation/dialogs/settings_dialog/category/executable_prefix.rs`（「参照…」と引用の共通部）。

---

### 1.22 一括リネームのプリセット（batch_rename_presets）

[一括リネーム](commands.md#一括リネーム)ダイアログの設定一式に名前を付けて保存し、次回以降は
名前を選ぶだけで呼び出せるようにする（#1452）。

```toml
[[batch_rename_presets]]
name = "写真の連番"
name_template = "photo_{counter}"
seq_start = 1
seq_width = 3

[[batch_rename_presets]]
name = "空白をアンダースコアへ・小文字"
name_template = "{name}"
search = " "
replace = "_"
case_mode = "lower"
extension_scope = "full-name"
```

| キー | 型 | 意味 |
| --- | --- | --- |
| `name` | `Option<String>` | ドロップダウンに出す名前。**空欄の登録は一覧に出さない**（選べない項目になるため） |
| `name_template` | `Option<String>` | 名前テンプレート（`{name}` / `{counter}` 等のトークンを含む, #1386）。**このキーが有る登録が新形式**で、無い登録は下の旧形式として読み替える |
| `extension_scope` | `Option<String>` | 拡張子の扱い。`"stem"`（拡張子を対象に含めない）/ `"full-name"` |
| `search` / `replace` | `Option<String>` | 置換の検索文字列・置換文字列。検索文字列が空なら置換しない |
| `search_mode` | `Option<String>` | 検索文字列の解釈。`"fixed"` / `"wildcard"` / `"regex"` |
| `ignore_case` | `Option<bool>` | 置換で大文字小文字を区別しない |
| `seq_start` / `seq_step` / `seq_width` | `Option<u64>` | `{counter}` の既定の開始値・増分・ゼロ埋め桁数（ダイアログの「連番」行） |
| `pad_enabled` | `Option<bool>` | 桁揃えの段を掛けるか（#1386）。未設定は偽 |
| `pad_auto` | `Option<bool>` | 桁揃えの幅を、桁揃えに入る名前の最大桁に自動追従させる |
| `pad_width` | `Option<u64>` | 桁揃えの固定桁数（`pad_auto` が偽のときだけ使う） |
| `pad_target` | `Option<String>` | 桁揃えの対象。`"all"` / `"first"` / `"last"` / `"nth"` |
| `pad_nth` | `Option<u64>` | `pad_target = "nth"` のときの n（**1 始まり**） |
| `case_mode` | `Option<String>` | 大文字小文字変換。`"none"`（変えない）/ `"upper"` / `"lower"` / `"title"`。新形式では未設定・未知は `"none"` |
| `operation` | `Option<String>` | **旧形式専用・読み込みのみ**。`"replace"` / `"sequence"` / `"pad"` / `"case"` |
| `seq_prefix` / `seq_suffix` | `Option<String>` | **旧形式専用・読み込みのみ**。連番の接頭辞・接尾辞 |

**旧形式（#1386 より前）の読み替え**

`name_template` の無い登録は、操作を 1 つだけ選ぶ排他のダイアログで保存されたもので、`operation`
の操作だけが効いていた。読み込むときは**その操作の段だけ**を有効にし、ほかの操作のために一緒に
保存されていた値（置換の検索文字列・大文字小文字の種類など）は効かせない——そのまま載せると、
元は効いていなかった段が同時に効いて名前が変わってしまう。

| `operation` | 読み替え |
| --- | --- |
| `"replace"`・未設定・未知 | 名前 `{name}`・置換は保存値・桁揃えなし・大文字小文字は変えない |
| `"sequence"` | 名前 `<seq_prefix>{counter}<seq_suffix>`・検索は空・桁揃えなし・大文字小文字は変えない |
| `"pad"` | 名前 `{name}`・検索は空・桁揃えあり・大文字小文字は変えない |
| `"case"` | 名前 `{name}`・検索は空・桁揃えなし・`case_mode`（未設定・未知は `"upper"`） |

連番の開始値・増分・桁数、検索モード、桁揃えの幅・対象、拡張子の扱いは、どの場合も保存値を読む。
旧形式の `seq_prefix` / `replace` に `{name}` / `{ext}` / `{counter}` のような文字が入っていた
場合は、#1386 以後はトークンとして読まれる（`{name:x}` のように指定が読めなければ、ダイアログが
理由を出して実行を止める）。**保存し直すと新形式で書き**、`operation` / `seq_prefix` / `seq_suffix` は書かない。

**規約**

- **1 件のプリセットは効いている段の欄だけでなく入力一式を持つ。** 利用者が段を切り替え
  ながら詰めた値はどれもそのプリセットの中身で、呼び出したときに全部戻るのが期待どおり
  だからである。
- **選択肢は enum ではなく文字列で持つ。** 綴りが 1 つ違うだけで `AppConfig` 全体の
  デシリアライズが落ちると、既定へ落ちた設定が次の保存で原本を上書きする
  （[2.2](#22-読み書きフロー) のエラーハンドリング方針、および `last_compress_format` と
  同じ理由）。**欠けた項目・未知の綴りは、その項目だけ**既定へ倒す。
- 並び順＝保存順で、それがドロップダウンの並び順になる。同名で保存すると**その位置のまま**
  中身が差し替わる（末尾へ移動しない）。
- 名前は前後の空白を落として比較し、**大文字小文字は区別する**（利用者が付けた表示名なので
  `Photos` と `photos` は別物とする）。
- 名前の無い登録と、同名が複数ある登録（手で書けば作れる）は読み込み時に畳む。ただし
  **畳んだ結果を書き戻すのは利用者が保存・削除したときだけ**で、ダイアログを開いただけでは
  原本に触らない。
- **[パターンマークのプリセット](#125-パターンマークのプリセットmark_pattern_presets)・
  [保存可能フィルターのプリセット](#133-保存可能フィルターのプリセットsaved_filters)とは器を共有しない。**
  3 者に共通するのは「名前」だけで、中身は互いに無関係である。1 つの配列へ混ぜると片方の
  スキーマ変更が他方の読み込みを巻き込む。名前付き一覧の作法（上記の 3 点）だけは揃うので、
  2 つ目の要求（#1487）が来た時点で `domain::named_presets` へ抽出した。

### 1.23 開くアプリの振り分け（open_rules）

`X`（実行）・Enter・ダブルクリック・右クリック「開く」でファイルを開くときのアプリを、ファイル名
パターンごとに指定する（#1358）。**Windows の関連付けは書き換えない**——`[[open_rules]]` は
関連付けの上から被せる表で、一致する行が無ければ #1358 以前とまったく同じ経路（置き場所の FS の
能力どおり）へ落ちる。

`LaunchRuleConfig`（`[[open_rules]]` の 1 要素。`[[viewer.rules]]` と**同じ型**）:

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `patterns` | `Option<String>` | 対象のファイル名パターン。マスク（`*` / `?` を含む書き方）なら `;` 区切りで複数書ける |
| `command` | `Option<String>` | この行に一致したときの**1 つ目**の前置き。書き方は `[viewer] command` と同一 |
| `commands` | `Option<Vec<String>>` | **2 つ目以降**の前置き（#1919）。`command` の後ろへ並ぶ。合わせて 2 件以上になる行は、開くときに選択メニューが出る。未設定と空配列は同じ意味（書き出しではキーごと消える） |

```toml
[[open_rules]]
patterns = "*.md;*.markdown"
command = '"C:\tools\marktext.exe"'
# 2 つ目以降を書くと、開くときにどれで開くかのメニューが出る（#1919）。
commands = ['"C:\Program Files\Microsoft VS Code\Code.exe"', 'notepad.exe']

[[open_rules]]
patterns = "*.log;*.txt"
command = '"C:\tools\largefileviewer.exe" -readonly'
```

- **解決順**は「先頭から見て最初に一致した行」。判定は `LaunchRules`
  （`src/application/launch_rules.rs`）が単独で持ち、ビューアーの振り分け（[1.6](#16-ビューアーviewer)）と
  **同じ表**である。パターンの読み方（`NameMatcher`・`m/…/` の正規表現・`;` 区切り・
  ワイルドカードなしは部分一致）もそこに書いたとおりで、`log` と書くと `catalog.txt` にも当たる。
- **一致した行が 2 件以上の前置きを持つなら、実行時に選択メニューが出る**（#1919）。並びは
  `command` → `commands` の順そのまま。
  - **「一致した行を全部集める」形にはしない。** パターンはワイルドカードを含まなければ
    部分一致なので、`log` の行と `*.txt` の行のように**互いに無関係な 2 行が同じ名前に当たる**
    ことが普通に起きる——集める形にすると、`catalog.txt` を開くたびに書いた覚えのない 2 択が
    出る。行の中に並べる形なら、選ばせたい組み合わせを書いたときだけメニューが出る。
  - 長さ超過（下記）の判定は**選んだ後**に候補ごとに行う。並べる前に落とすと「登録したはず
    のアプリがメニューに出ない」という、原因が読み取れない消え方になる。
  - メニューは**アクティブペインの一覧の左上**に出る（キーボードからも開くので、カーソル
    位置には出さない）。先頭 9 件には数字キーが振られる。`Esc` で閉じれば何も起動しない。
  - 候補が 64 件（コマンド id 帯の広さ）を超える分は載せず、**省略した件数をメニューに明示
    する**。
- **フォールバックの欄が無い**のがビューアーとの違い。`V` は専用の枠なので一致しなければ
  `[viewer] command` へ落ちるしかないが、こちらの落ちる先は Windows の関連付け＝設定の外側で、
  入力させる欄そのものが要らない。
- **外部プロセスへ OS のパスを渡せる項目にだけ効く。** クラウド・書庫の中・疑似 FS・ごみ箱・
  シェル名前空間の項目では振り分けを**引かずに**従来経路（Office URI / ブラウザー /「開く先が
  ありません」）へ落ちる。引いてしまうと、パターンには当たるのに渡すパスが無い、という起動
  できない組み合わせができる。
- `.lnk` / `.url` は**参照先を解決してから**この表を見るが、照合する名前は `.lnk` の置き場所で
  変わる。参照先がフォルダーならペイン内で遷移し（#1054 / #1055）、ファイルの場合は 2 つに分かれる。
  - **ローカル物理パス上の `.lnk`**（`FileTargetMode::ExecuteLink`）は `.lnk` 自体をシェルへ渡すので、
    照合するのは **`.lnk` の名前**。参照先を取り出して自前で起動すると `.lnk` が持つ引数・作業
    ディレクトリ・表示状態が失われる（`foo.exe --flag` を指すショートカットが単なる `foo.exe` の
    起動に化ける）ので、#1062 の設計をそのまま尊重する。`*.md` の行を書いても `report.md` への
    ショートカットは関連付けで開き、`*.lnk` の行を書けばショートカット自体を振り分けられる。
  - **リモート FS 上の `.lnk`**（`FileTargetMode::ExecuteTarget`）は `.lnk` をシェルへ渡せず解決後の
    ローカルパスを直接実行するため、照合するのは**参照先の名前**——この枝が開くのは参照先の
    ファイルそのものなので、一覧から直接開いたときと同じアプリでなければ説明が付かない。
- 組み立てたコマンドラインが `CreateProcessW` の 32,767 文字の上限を超えるときは、**関連付けへ
  落とさずトーストで知らせる**。落とすと「振り分けを書いたのに既定のアプリで開いた」になり、
  設定が効いていないのと区別が付かない（#1490 / #1384 と同じ規約）。
- `patterns` を欠く行と、**使える前置きが 1 件も無い行**は `AppConfig::open_rules()` が落とす
  （config からは消さない）。理由は [1.6](#16-ビューアーviewer) と同じ。判定を `command` の
  有無で行わないのは、`command` を空にして `commands` にだけ書いた行も開き先を持っているため
  （#1919）。
- 設定ダイアログで振り分けを全部消すと `open_rules = []` として保存される（キーごと消すと旧値が
  残ってしまうため）。
- フォルダーには効かない。`X` でフォルダーにカーソルがあるときはその中へ移動する（[コマンド仕様の
  「ファイルの実行」](commands.md#ファイルの実行)）ので、そもそもこの表を引く経路に入らない。
- **書庫（`FileType::Archive`）に効くのは `X` だけ。** Enter / ダブルクリック / 右クリック「開く」は
  書庫の**中へ入る**（`listview_notify_handler` / `navigation` の活性化経路）ので `open_file_item` を
  通らない。`X` は「実行」であって中へ入るのは活性化側の役目、という #1718 以来の切り分けが
  そのまま効いている。したがって `patterns = "*.zip"` の行は `X` でだけ働く。

実装: `src/application/launch_rules.rs`（振り分けの表。ビューアーと共有）・
`src/infrastructure/external_app_launch.rs`（コマンドラインの組み立てと起動。ビューアー / エディターと共有）・
`src/presentation/windows/window_state/file_execute_controller.rs`（判定は `open_rule_action`。
呼ぶのは `launch_by_open_rule` の 1 か所で、そこへ入る経路は `open_directly`（`X` / Enter /
ダブルクリック / 右クリック「開く」）と、リモート FS 上の `.lnk` の参照先を直接実行する
`handle_shortcut_resolved` の枝（#1062）の 2 つ）・
`src/presentation/windows/window_state/open_with_menu.rs`（2 件以上のときの選択メニュー、#1919）・
`src/presentation/dialogs/settings_dialog/category/panel_open.rs`（設定 UI）・
`src/presentation/dialogs/launch_rule_edit_dialog.rs`（振り分け 1 件の編集。ビューアーと共有）。

### 1.24 交互行色（alternating_rows）

詳細（List）表示で **1 行おきに薄い帯を敷き**、横に長い行を目で追いやすくする（#1430）。
`[theme]` セクションのキーで、セクションごと無い設定ファイルは既定（敷かない）として扱う。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `alternating_rows` | `bool` | 帯を敷くか。未設定は**無効**（オプトイン） |
| `alternating_row_light` | `Option<String>` | ライトテーマでの帯の色（`"#RRGGBB"`）。未設定はトークンからの導出色 |
| `alternating_row_dark` | `Option<String>` | ダークテーマでの帯の色。形式は同上 |

```toml
[theme]
alternating_rows = true
alternating_row_light = "#F0F0F0"
alternating_row_dark  = "#353535"
```

- **既定はオフ。** 現行の見た目を変えずに済むオプトインにしてある（#1429 と同じ判断）。
  ON/OFF は設定ダイアログの「表示 › 一覧」にチェックボックスがあり、色の微調整は `config.toml` を
  直接編集する（`file_colors` の色上書き・`[panes] inactive_opacity` と同じ扱い）。
- **適用は詳細（List）表示だけ。** グリッドはセルが格子に並ぶので「1 行おき」に対応する単位が
  無く、ツリーは階層をインデントで読ませる場所なので、1 行おきの帯は親子関係と無関係な縞を
  重ねるだけになる（File Pilot も list / column view に限り grid view を外している）。
- **ハイコントラスト表示中は、この設定に関わらず敷かない**（#905 / #865 / #1429 と同じ判断）。
  色の上書きを書いてあっても同じ——システムの想定外の色を混ぜない。
- 色を書かなければ `ColorTokens::list_alternating_fill`（コンテンツレイヤーへ
  `SubtleFillColorSecondary` を 1 枚重ねた色）を使う。**ライトはわずかに暗く・ダークはわずかに
  明るく**なり、既定アクセントで `#F0F0F0`（地 `#F9F9F9`）/ `#353535`（地 `#282828`）。
  アクセントには追随しない（帯は無彩色の薄膜で、アクセントの淡色を使う選択・hover とは別系統）。
  帯は hover より弱い——ただし**無彩色のアクセントでは差が 1/255 まで詰まり、実質は同値**
  （#1430 の時点では hover が白へ潰れて逆転していた。#1937 で `accent_wash` に色味の下限を
  入れて解消。下限は HSV 彩度が 60% を割るアクセント全般に効くので、色味があっても淡色の
  実値は動く）。
  詳細と実測値は [ListView 仕様の「描画」](../ui/listview.md#9-描画)。
- 色は文字列で持ち、**読めない綴りはそのキーだけを捨てて**導出色へ落ちる（`file_colors` と
  同じ理由——型で持つと値 1 つの誤りで `AppConfig` 全体のデシリアライズが失敗し、
  `ConfigRepository::load` が設定をまるごと既定へ戻す）。
- `alternating_rows` が `Option<bool>` ではなく素の `bool` なのは、`skip_serializing_if` を
  持たないこのセクションでは**必ず書き出される**ため。オンからオフへ戻したときにキーごと
  消えて旧 `true` が生き残る事故（#1429 が `Some(false)` を明示的に書いて避けているもの）が、
  型の側で起こり得なくなる。
- **`[theme]` は 3 つのパネルが書く唯一のセクション**（テーマ＝モードと描画効果／フォント＝
  `font_family` と `font_size`／表示＝交互行色）。3 つとも既存の値を読んでから自分のキーだけを
  差し替える（clone-modify-write）ので、保存順に関わらず値は失われない。**次にここを触る人は
  この 3 つを数え直すこと**——安全性の根拠が列挙である以上、列挙が 1 つ欠ければ主張は未検証に
  なる。パネルは全カテゴリぶんが `on_create` で作られ、表示していないパネルも OK で
  `write_to_config` が走る。
- 反映は値を [`Theme`] が運ぶことで済む。ビューを作る `ItemListView::new` とテーマを当て直す
  `ItemListView::apply_theme` が**どちらも `&Theme` を受け取る**ため、ビューの生成・テーマ
  再適用・設定変更（`Theme` ごと作り直される）・ハイコントラスト切替がすべて自動で覆われる。
  値を別経路で配ると、新しく作ったタブだけ設定が効かないまま残る。
- 重なりの優先順位（選択・hover・カーソル行との関係）は
  [ListView 仕様の「描画」](../ui/listview.md#9-描画)。

実装: `src/domain/config.rs`（`ThemeConfig` の 3 キー）・
`src/presentation/theme/color_tokens.rs`（`list_alternating_fill` の導出）・
`src/presentation/theme.rs`（`Theme::alternating_row_fill` — オフ / ハイコントラスト / 上書きの
掛け合わせ）・`src/presentation/itemviews/item_list_view/renderer.rs`（帯の描画と当たり判定）。

[`Theme`]: ../ui/theme.md
### 1.25 パターンマークのプリセット（mark_pattern_presets）

[パターンでマーク](commands.md#パターンでマーク)（`G`）の入力に名前を付けて登録し、
[プリセットでマーク](commands.md#プリセットでマーク)のポップアップから呼び出せるようにする（#1487）。

```toml
[[mark_pattern_presets]]
name = "画像だけ"
pattern = "-F *.jpg;*.png"

[[mark_pattern_presets]]
name = "連番の写真"
pattern = 'm/^img\d+\.jpg$/'
```

| キー | 型 | 意味 |
| --- | --- | --- |
| `name` | `Option<String>` | 一覧に出す名前。**空欄の登録は一覧に出さない**（選べない項目になるため） |
| `pattern` | `Option<String>` | `G` の入力欄へ打つのと同じ 1 行（スイッチ込み）。書式は[パターンでマーク](commands.md#パターンでマーク)を参照 |

**規約**

- **中身は解析結果へ分解せず、生の 1 行で持つ。** 書式を足したときに config のスキーマを
  追いかけずに済み、書式が読めない登録が 1 つあっても**一覧そのものは開ける**。読めるか
  どうかは呼び出して確定したときに判定し、トーストで知らせる。
- 名前の扱い（並び順＝保存順・同名はその位置のまま上書き・前後の空白を落として大文字小文字は
  区別する・名前の無い登録と同名の重複は読み込み時に畳む）は
  [一括リネームのプリセット](#122-一括リネームのプリセットbatch_rename_presets)と**同一**で、
  実装も `domain::named_presets` を共有する。**器（config の配列）だけが別**である。
- 一括リネームのプリセットと違い、登録・削除・並べ替えは**設定ダイアログ**（「マーク > プリセット」）で行う。`G` の入力欄は Omnibar の 1 行しかなく、登録用の欄を並べる場所が無いため。
- 畳んだ結果を書き戻すのは利用者が設定ダイアログで OK を押したときだけで、`G` を押しただけでは
  原本に触らない。

### 1.26 詳細表示の列（columns）

詳細表示の列の共通設定（#1829 / #1422）。セクションごと無い設定ファイルは既定（保存済みの
列幅で開き、幅が足りなければ優先度の低い列を隠す）として扱います。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `auto_fit` | `Option<bool>` | 表示中の全列を常に内容の幅へ合わせ続けるか。未設定は**無効**（オプトイン） |
| `auto_hide` | `Option<bool>` | ペインの幅が足りないとき、優先度の低い列から自動で隠すか（#1422）。未設定は**有効** |

```toml
[columns]
auto_fit = true
auto_hide = false
```

- **`auto_fit` の既定はオフ。** 現行の見え方（保存済みの列幅で開く）を変えない方向なので、減光 `panes`・
  即時フィルター `filter` と同じオプトインにしてあります。設定ダイアログの「表示 › 一覧」に ON/OFF の
  チェックボックスがあります。
- **フォルダー個別（`folder_views`）ではなくアプリ全体**です。この設定の価値は「開いた先で毎回
  合っている」ことなので、フォルダーごとに入れて回るなら[明示操作のオートフィット](../ui/listview.md#オートフィット1499)
  （列境界のダブルクリック / ヘッダー右クリック、#1499）で足りてしまい、設定として分けた意味が
  消えます。並べ替えの `sort` がアプリ全体である理由と同じ形の判断です。
- **on のあいだ、列幅は config へ書かれません。** オートフィットの結果もヘッダードラッグで変えた
  幅も `ViewProperties.column_widths` へは載りません（`stage_pending_widths` が止める）。書いて
  しまうと、開いたフォルダーの数だけ「最後に見たときの内容幅」が溜まり、off へ戻した利用者に
  身に覚えのない幅が残ります。off の間に保存した幅は無傷で、off に戻すとそのまま復活します
  （設定ダイアログで off にした瞬間に、開いている全タブへ解決済みの保存幅を引き直します）。
- 合わせ直す契機と負荷の測定値は[一覧ビュー仕様](../ui/listview.md#常時オートフィット1829)に
  あります。
- **`auto_hide` は既定オン**です。隠すのは描画だけで、手動の列の表示/非表示
  （`folder_views` の `visible_columns`）は書き換えません。オフにすると、従来どおり右端の列が
  ペインの外で切れます。判定規則と優先度は[一覧ビュー仕様](../ui/listview.md#列の自動非表示1422)に
  あります。

実装: `src/presentation/itemviews/item_list_view/autofit.rs`（フラグ・印・デバウンス・実行）・
`src/presentation/itemviews/item_list_view/auto_hide.rs`（自動非表示のフラグと判定）・
`src/presentation/windows/window_state/view_settings_controller.rs`（`apply_auto_fit_columns` /
`apply_auto_hide_columns`）。

### 1.27 ユーザーコマンド全体の設定（user_command）

登録によらずユーザー定義外部コマンド全体に掛かる設定（#1345）。セクションごと無い旧 config は
既定として扱う。

**登録の配列（[1.7](#17-ユーザー定義外部コマンドuser_commands)）とは別のセクションである。**
`[[user_commands]]` は配列なので、登録によらず全体へ掛かる値を置く場所が無い。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `confirm_threshold` | `Option<i64>` | 起動が**この回数以上**になるなら起こす前に確認する。未設定は既定 10 回、`0` は確認しない。読み出し時に 0〜100000 へクランプする |

```toml
[user_command]
confirm_threshold = 10
```

- 数えるのは**起動回数**であって対象の件数ではない。この関門が守るのは「N 個のプロセスが
  一斉に立ち上がる」事故で、`$MF`（1 プロセスへ N 引数）は件数が伸びてもプロセスは 1 つ＝
  事故の形が別である。`$MF` へ関門を掛けるかは #1371 で「趣旨が違うので別 Issue」と判断済み
  なので、ここでは 1 回と数える。`[editor]` の `confirm_threshold`
  （[1.21](#121-エディターeditor)）が**ファイルの件数**を数えるのとは意図的に違う。
- 既定値と上限は `[editor]` と**同じ定数を共有する**（`DEFAULT_LAUNCH_CONFIRM_THRESHOLD` /
  `MAX_LAUNCH_CONFIRM_THRESHOLD`）。守っているものが同じ（一度に起こす外部プロセス）なので、
  片方だけ別の既定にすると「`E` では訊かれたのにユーザーコマンドでは訊かれない」という説明の
  付かない差になる。
- 型が `i64` なのは `[editor]` と同じ理由で、負値や桁違いの値を書かれても**このキーだけを**
  クランプで吸収するため。狭い型にすると範囲外の 1 行で `AppConfig` 全体のデシリアライズが
  失敗し、設定がまるごと既定へ戻る。
- 閾値は**起動の判定側で読んで計画に載せる**。起動する側で読み直すと、判定と関門が別々の
  世代の設定を見うる（`[editor]` の `EditPlan` と同じ）。
- 確認は**投函してから**開く（#1957）。押した時点で起動の計画は確定しているので、配送先は
  訊いて起こすだけで `WindowState` を要らない。

実装: `src/domain/config.rs`（`UserCommandOptionsConfig` と読み出しのクランプ）・
`src/presentation/windows/window_state/user_command_controller.rs`（`LaunchPlan` が閾値を
計画へ載せて運ぶ）・
`src/presentation/dialogs/settings_dialog/category/panel_user_commands.rs`（入力欄）。

### 1.28 タブを閉じたあとの落とし先（close_tab_focus）

アクティブタブを閉じたあと、どのタブをアクティブにするか（#1992）。`[window]` セクションの
`close_tab_focus` に綴りで持つ。未設定・未知の値はいずれも `"right"`＝**従来の挙動**。

| 値 | 落とし先 |
| --- | --- |
| `"right"`（既定） | 右（後ろ）で最初に残るタブ。無ければ左へ回る |
| `"left"` | 左（手前）で最初に残るタブ。無ければ右へ回る |
| `"first"` | 残っているタブのうち最も先頭に近いもの |
| `"last"` | 残っているタブのうち最も末尾に近いもの |
| `"recent"` | 直前にアクティブだったタブ（活性化履歴が新しい順で最初に残るもの） |

```toml
[window]
close_tab_focus = "recent"
```

- **選ぶのは「残っているタブ」だけ。** 一括クローズ（他 / 左 / 右をすべて閉じる）では基準の
  隣も一緒に消えるので、「右のタブ」は *右で最初に**残る**タブ* を意味する。
- **左右は互いにフォールバックする。** 末尾のタブを閉じたら「右」でも左へ回る（回らないと
  落とし先が無くなる）。この折り返しが #1992 以前からの既定の挙動そのもので、`"right"` は
  それを名前で選べるようにしただけである。
- **`"recent"` だけがセッション内の状態を要る。** ペインごとに「タブがアクティブになった順」を
  `Pane::activation_history`（`Tab::view_id` の列）で持つ。index ではなく同一性で持つのは、
  並べ替えと削除で番号が動くため。**config へは保存しない**ので、起動直後は履歴が復元した
  アクティブタブ 1 件だけになり、そこで閉じると `"right"` の規則へ倒れる。
- **落とし先を決めるのは 1 か所**（`tab_ops::next_active_after_close`）で、閉じる経路 2 本
  ——コマンド / キー（`tab_ops::close_tabs`）と帯のクリック
  （`PaneLifecycleController::close_tab`）——が同じ関数を通る。`Pane::remove_tab` の丸め込みは
  範囲を保つだけで落とし先を選ばない。
- 設定は**閉じるたびに読む**（`window.new_tab_location` と同じ規約）。設定ダイアログで変えた
  直後の 1 回から効く。

実装: `src/domain/config.rs`（`CloseTabFocus` と `AppConfig::close_tab_focus`）・
`src/presentation/keyboard/tab_ops.rs`（`next_active_after_close`）・
`src/presentation/components/pane.rs`（活性化履歴）・
`src/presentation/windows/window_state/pane_lifecycle_controller.rs`（帯のクリック経路）・
`src/presentation/dialogs/settings_dialog/category/panel_tab.rs`（ラジオボタン）。

### 1.29 新規タブの挿入位置（new_tab_position）

新規タブをタブ列のどこへ挿すか（#1994）。`[window]` セクションの `new_tab_position` に
綴りで持つ。未設定・未知の値はいずれも `"end"`＝**従来の挙動**。綴りの解釈は
`AppConfig::new_tab_position` 1 か所が持つ。

| 値 | 挿入位置 |
| --- | --- |
| `"end"`（既定） | タブ列の末尾 |
| `"adjacent"` | アクティブタブの右隣 |

```toml
[window]
new_tab_position = "adjacent"
```

- **入口を問わず一律に効く。** `Ctrl+Insert` / タブバーの + / IPC 起動 / 「新しいタブで開く」
  （#1418）/ タブの複製（#1993）のどれで増えたタブも同じ規則に従う。開く**場所**の設定
  `new_tab_location` が `open_new_tab_in_pane` の経路（`Ctrl+Insert` / + / メニュー）だけを
  対象にしているのとは違い、挿入位置は「増えたタブがどこに現れるか」の一貫性を優先している。
- **起動時のタブ復元（#1472）は対象外。** 復元は保存された並びをそのまま戻すのが仕事で、
  構造としても復元だけが末尾固定の `Pane::add_tab` を通り、位置設定を読む
  `Pane::add_tab_positioned` を経由しない。
- **`"adjacent"` で同じタブから連続して開いた分は開いた順に右へ並ぶ。** 毎回基準タブの隣へ
  挿すと逆順になるため、直前に挿したタブを覚えて右へ続ける「連鎖」を持つ。連鎖は次の
  いずれかでやり直す: 基準タブが変わった／連鎖先が閉じられた／連鎖先が基準タブより手前へ
  動かされた。
- **連鎖は入口で分けない。** 背景タブ・前面タブ・複製が混ざっても、同じ基準タブから開いた
  ものは開いた順に並ぶ。読むときだけ連鎖を見て更新しない経路を作ると、その次に同じタブから
  開いたタブが**先に開いたタブより左**へ入り、逆順がそのまま戻る。前面で開く経路は開いた
  タブへ移るので、次に開くときは基準がそのタブになり自然に連鎖がやり直しになる。
- 基準タブは**アクティブタブ**。ただしタブの複製だけは**押したタブ**が基準になる
  （右クリックメニュー（#1734）は非アクティブなタブを押せるため）。
- 設定は**開くたびに読む**（`window.close_tab_focus` と同じ規約）。設定ダイアログで変えた
  直後の 1 回目から効く。

実装: `src/domain/config.rs`（`NewTabPosition` と `AppConfig::new_tab_position`）・
`src/presentation/components/pane.rs`（`add_tab_positioned` / `adjacent_insert_index`）・
`src/presentation/keyboard/tab_ops.rs`・
`src/presentation/windows/window_state/navigation_controller.rs`。

### 1.30 プレビュー（preview）

[プレビューのファイル送り](commands.md#プレビューのファイル送り)（#1408）がフォルダーの端まで
送ったとき、隣のフォルダーへ続けて閲覧するかと、[スライドショー](commands.md#プレビューのスライドショー)
（#2015）の自動送りの間隔、自動読み込みの除外パターン（#1471）。セクションごと無い設定ファイルは
既定（フォルダーの端で止まる・5 秒間隔・除外なし）として扱います。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `advance_across_folders` | `Option<bool>` | フォルダーの端まで送ったとき、隣のフォルダーへ続けて閲覧するか。未設定は**無効**（オプトイン） |
| `slideshow_interval_secs` | `Option<i64>` | スライドショーの自動送りの間隔（秒）。未設定は **5**。1〜3600 の範囲へ丸める |
| `excludes` | `Option<Vec<String>>` | 選んでも自動では読み込まないファイルのパターン（`*` / `?` / `[...]`）。未設定は除外なし |

```toml
[preview]
advance_across_folders = true
slideshow_interval_secs = 3
excludes = ['\\*', 'L:\*', '*.iso']
```

- **既定は false。** 送りがペインの現在フォルダーを変える（履歴も積む）方向の変更なので、
  移動の既定動作 `navigation`・即時フィルター `filter` と同じオプトインにしてあります。
- true にすると、フォルダーの端に達したとき隣のフォルダーへ続けて閲覧します。false（未設定を
  含む）では端で止まり、トーストで知らせます。
- 設定ダイアログの「プレビュー」カテゴリからも切り替えられます。
- `slideshow_interval_secs` は範囲外の値（0 や負数、3600 超）を書いても設定ファイル全体は
  捨てられず、読み出し時に 1〜3600 へ丸めます（`[panes] inactive_opacity` と同じ規約）。
  スライドショーの開始のたびに読むので、走行中に変えた値は次に始めたときから効きます。
  設定ダイアログの「プレビュー」カテゴリの数値欄からも編集でき、空欄にすると既定へ戻ります。
- `excludes`（#1471）の各要素は、区切り（`\` `/`）かドライブの `:` を含めば**場所**、含まなければ
  **名前**として読みます。
  - 場所: `\\*`（ネットワーク上のすべて）・`L:\*`（ドライブ丸ごと）・`C:\work\big`（そのフォルダー
    自身と配下）。照合規則は自動更新の除外 [`[watch] excludes`](#114-自動更新watch) と同じです。
    書庫の中のファイルは、書庫ファイル（ネストしていれば最外の実体）の場所でも照合するので、
    `L:\*` は L: 上の書庫の中身にも効きます。クラウドでは各ファイルシステムの内部パス
    （`gdrive://*` など）に当たります。
  - 接続型（SFTP / FTP・FTPS / WebDAV / S3）のファイルは、サーバー上のパス（`/home/alice/a.txt`）と、
    アドレスバーに出る接続先つきの URL（`sftp://alice@nas.local:22/home/alice/a.txt`）の両方で
    照合します（#2435）。URL は常にポートを含み、ユーザー名があれば `ユーザー@` を含むので、
    サーバー単位で外すには `sftp://*@nas.local:*`（ユーザー名の無い接続なら `ftp://nas.local:*`）と、
    ホスト名の直後に `:` を書きます。`*` は区切りもまたぐため、`sftp://*nas.local*` のように
    書くと `nas.local2` のような別ホストや、パスに同じ文字列を含む別サーバーのファイルにも当たります。
    `sftp://nas.local/*` はポートが無いのでどこにも当たりません。スキームごと外すときは
    `sftp://*` と書きます。スキームは `sftp` / `ftp` / `ftps` / `webdav` / `davs`（HTTPS の WebDAV）/
    `s3` / `s3http` で、`webdav://*` は `davs://` の接続には効きません。パスだけの `/home/*` は
    従来どおりすべての接続先の同名パスに当たります。
  - 名前: `*.pdf` / `*.iso`。ファイル名全体と大文字小文字を無視して照合します。
- 除外に当たったファイルも、詳細（種類・サイズ・更新日時・属性）は一覧が持っている値で表示します。
  本文は、プレビューの右クリック「このファイルを読み込む」かコマンド `preview-load-excluded` で
  読み込みます。除外した場所のフォルダー情報では、アイコンも引きません（描画時の
  `SHGetFileInfoW` が低速な共有で待たされるため）。
- 設定ダイアログの「プレビュー」カテゴリの複数行の欄（1 行 1 件）からも編集できます。変えた
  除外は、いま表示しているファイルにも選び直さずに効きます。

実装: `src/domain/config.rs`（`PreviewConfig`・`AppConfig::preview_advance_across_folders`・
`AppConfig::preview_slideshow_interval_secs`）・`src/application/preview_exclusion.rs`（除外の解釈）・
`src/presentation/dialogs/settings_dialog/category/panel_preview.rs`（設定パネル）。

### 1.31 検索（search）

`search://` の実行（#651）。ローカルフォルダーの検索を、常駐している voidtools Everything の
索引で答えるかを決めます。セクションごと無い設定ファイルは既定（Everything を使う）として
扱います。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `everything` | `Option<bool>` | Everything の索引を使うか。未設定は**有効** |

```toml
[search]
everything = true
```

- Everything が無い環境では効果がありません（索引が無ければ従来どおりの走査へ落ちます）。
  結果の集合は走査と同じで、Everything が索引しない場所（ネットワークドライブ・除外フォルダー）
  や索引で表せない条件（`content:` / `empty:folders` / `;` や `[` を含むワイルドカード）は
  自動的に走査へ切り替わります（`*.docx` のような単純なマスクは索引から答えます、#2217）。
- 設定ダイアログの「検索 > 索引」からも切り替えられ、そちらには常駐している Everything の版が
  表示されます。
- 詳細は `docs/dev/development/search_backends.md` の「Everything backend (#651)」を
  参照してください。

実装: `src/domain/config.rs`（`SearchConfig`・`AppConfig::everything_search_enabled`）・
`src/presentation/dialogs/settings_dialog/category/panel_search.rs`。

---

### 1.32 常駐運用（resident）

閉じる・最小化でウィンドウを壊さずタスクトレイへ格納するか（トレイアイコンを出すか）と、
前面化するグローバルホットキーを決めます（#1441）。セクションごと無い設定ファイルは既定
（トレイ格納なし・ホットキーなし）として扱います。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `tray` | `Option<bool>` | ×ボタンと最小化でウィンドウを閉じずタスクトレイへ格納するか。未設定は**無効** |
| `hotkey` | `Option<String>` | 前面化（主窓が前面のときはトレイへ格納）するグローバルホットキーの chord 文字列（`[keybindings]` と同じ書式。`Ctrl` か `Alt` を含み、`Shift` は併用のみ）。未設定・空文字列は登録しない |

```toml
[resident]
tray = true
hotkey = "Ctrl+Shift+F9"
```

- Windows サインイン時の自動起動（スタートアップ登録）は**この `[resident]` セクションに
  持ちません**。真実は `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` の値 `NextFiler`
  （実行ファイルの絶対パスを引用符で囲んだものに `--tray` を添えたもの）の有無そのもので、
  設定パネルが `StartupRegistrar` 越しに直接読み書きします。config へ書くと「config の値」と
  「実際に登録されているか」がズレうる（他アプリの体験と同じくタスクマネージャーからも切り替え
  られるため）ので、config はこの状態を持たず追随もしません。タスクマネージャーの「スタートアップ
  アプリ」で無効化された状態は `StartupApproved` 側の印であり、これとは別に管理されます。
- コマンドラインスイッチ `--tray`（`single_instance::TRAY_SWITCH`。`Run` 値と
  `command_from_args` の単一ソース）は、起動時に**トレイアイコンを実際に出せたか**
  （`resident::apply` を最初のウィンドウを建てる前に呼んだ結果）で最初のウィンドウを隠したまま
  建てるかを決めます（`single_instance::first_window_starts_hidden`）。config の `tray` フィールド
  そのものでは判定しません——サインイン直後にタスクバーが無く `Shell_NotifyIconW(NIM_ADD)` が
  失敗したとき、戻す手段の無い隠れた窓を作らないためです。もう 1 つの条件は**最初のウィンドウに
  開く場所が指定されていない**こと——`--tray --new-window <path…>` はパス群が最初のウィンドウの
  タブ列へ消費されて IPC の前面化（`bring_to_front`）を通らないので、隠すと開けと言われた場所を
  持った窓が出てきません。アイコンを出せなかった（`tray` が有効なのに）なら `warn`、`tray` が
  無効・開く場所がある場合は `info` のログを 1 行出して通常起動（ウィンドウを表示）へ倒れます。
  隠したまま建てる窓の最大化は `SetWindowPlacement` の `showCmd` でなく `WS_MAXIMIZE` スタイルで
  持たせ、復帰時に最大化のまま出します。保存位置がどのモニターにも載っていなかったときの
  「主モニター中央へ置き直す」（`center_window_on_primary`。最大化中なら `SW_RESTORE` で表示して
  しまう）は隠したまま建てる窓では行わず、OS が寄せた位置をそのまま使います。既にインスタンスが
  動いているときの `--tray` だけの起動（パス無し）は `single_instance::command_to_forward` が
  `None` を返して既存インスタンスへ何も送らず終了します（既存の窓を前面へ引き出さない）。パスを
  添えた `--tray <path…>` は通常どおり転送されます。スイッチを持たない古い `Run` 値は、設定
  ダイアログの OK のたびに今の実行ファイルで書き直される（上）ので、そこで `--tray` 付きへ揃います。
- トレイ格納が有効なとき、×・`Alt+F4`・`Esc` の終了確認・最小化はウィンドウを壊さず隠します
  （台帳には残る）。復帰はトレイアイコンのクリック・グローバルホットキー・トレイメニューの
  「開く」のいずれでも、隠れている窓を全部表示して最後にアクティブだった窓を前面化します。
  プロセスを終えるのはメニューバー「ファイル > 終了」とトレイメニューの「終了」だけです。
- グローバルホットキーは**往復**します（#2192）。主窓が前面（`GetForegroundWindow()` が台帳の
  主窓そのもの。モーダルダイアログやジョブ一覧が前面なら前面化側へ倒れます）で、かつトレイ
  アイコンが実際に出ているときに押すと、表示中の全窓をトレイへ格納します。格納の実体は
  `WM_CLOSE`・最小化と同じ `hide_to_tray`（config 保存つき）で、ホスト窓から各主窓へ
  `AppMessage::HideToTrayRequested` を投函し、受け側が `CloseDisposition` を引き直してから
  通します（投函から配達までの間にアイコンが消えていれば隠しません）。モーダルダイアログに
  押さえられている窓（`IsWindowEnabled` が偽。多窓で前面でない窓が上書き確認等を出したまま）も
  受け側が除きます——× / 最小化と違って投函は無効化された窓にも届くので、隠すとダイアログだけが
  画面に浮きます。格納が無効なとき、または
  主窓が前面でないときは前面化のみで、隠すと戻す手段が無い窓を作ることはありません。トレイ
  アイコンのクリックとトレイメニューの「開く」は往復させず、常に前面化です。判定は
  `resident::HotkeyAction::decide`。
- `hotkey` は `RegisterHotKey` で OS に登録するため、アプリのどの窓より手前で奪われます。
  検証は `[keybindings]` と同じパーサと予約述語（インクリメンタルサーチの修飾キー+英字——既定は `Shift`+英字と `Ctrl+Shift`+英字——・`Alt+F4` 等は不可）に加えて
  「`Ctrl` か `Alt` を含む」ことを要求し（`Shift` だけの chord は OS 全体から大文字・記号の
  入力を奪うので不可。設定パネルの hotkey コントロールも `HKCOMB_NONE | HKCOMB_S` で同じ
  2 形を拒む）、config に書ける名前を持たないキー（テンキー・OEM 記号）も通しません。既定値は
  ありません。他のアプリが同じ chord を握っていて `RegisterHotKey` が失敗した場合や、手書きの
  値が検証を通らない場合は、設定ダイアログからの変更・起動時のどちらもトーストで知らせます
  （起動時は `AppMessage::ResidentApplyFailed` をループ開始前に積む）。
- トレイ格納は**アイコンが実際に出ているとき**だけ効きます。サインイン直後などタスクバーが
  無く `Shell_NotifyIconW(NIM_ADD)` が失敗したときは、× は従来どおり閉じ（戻す手段の無い
  隠れた窓を作らない）、エクスプローラーの `TaskbarCreated` で出し直せた時点から格納が効きます。
  出せなかったこともトーストで知らせます。
- 格納（隠す）のときも `WM_DESTROY` と同じく config を保存します。×／最小化を押した時点の
  配置とタブ列を「閉じた」状態として残すためで、最大化の判定は隠れた窓でも残る
  `WS_MAXIMIZE`（`IsZoomed`）で見ます。格納したまま Windows をサインアウト／シャットダウン
  した場合は `WM_ENDSESSION` でも保存されます（#2194。隠れている窓も台帳にある限り対象）。
- 反映は起動時と設定変更時の両方から `resident::apply` を通り、**冪等**（前回反映した状態との
  差分だけを OS へ反映）です。詳細は [4. 設定変更の UI 反映経路](#4-設定変更の-ui-反映経路)。

実装: `src/domain/config.rs`（`ResidentConfig`・`AppConfig::tray_enabled`・
`AppConfig::global_hotkey`）・`src/infrastructure/startup_registration.rs`・
`src/presentation/windows/resident.rs`・`src/presentation/windows/resident/host.rs`・
`src/presentation/windows/resident/tray_menu.rs`・
`src/presentation/keyboard/global_hotkey.rs`・
`src/presentation/dialogs/settings_dialog/category/panel_startup.rs`。

### 1.33 保存可能フィルターのプリセット（saved_filters）

即時フィルター／検索の条件式に名前を付けて登録する器（#1451）。呼び出し側は 4 つ——
「プリセットで絞り込み」ポップアップの下段（即時フィルター）・`search-saved-filter`（現在の
フォルダーからの検索）・`copy-filtered` / `move-filtered`（条件に一致するものだけを運ぶ）・
`delete-filtered`（条件に一致するファイルだけをごみ箱へ送る, #2240）。
詳細は [コマンド](commands.md)。

```toml
[[saved_filters]]
name = "大きい画像"
query = "*.jpg size:>=1MB"

[[saved_filters]]
name = "最近の更新"
query = "after:2026-01-01"
```

| キー | 型 | 意味 |
| --- | --- | --- |
| `name` | `Option<String>` | 一覧に出す名前。**空欄の登録は一覧に出さない**（選べない項目になるため） |
| `query` | `Option<String>` | 即時フィルター／検索と同じトークン文法の条件式 1 行（[3. 検索・絞り込み](../features.md#3-検索絞り込み)のトークン文法参照） |

**規約**

- **中身は解析結果へ分解せず、生の 1 行で持つ。** [パターンマークのプリセット](#125-パターンマークのプリセットmark_pattern_presets)
  と同じ理由——書式を足したときに config のスキーマを追いかけずに済み、書式が読めない登録が
  1 つあっても**一覧そのものは開ける**。書式の妥当性は呼び出して `ItemCondition` /
  `SearchQuery` が判定したときに確定する。
- 名前の扱い（並び順＝保存順・同名はその位置のまま上書き・前後の空白を落として大文字小文字は
  区別する・名前の無い登録と同名の重複は読み込み時に畳む）は
  [一括リネームのプリセット](#122-一括リネームのプリセットbatch_rename_presets)と**同一**で、
  実装も `domain::named_presets` を共有する。**器（config の配列）だけが別**である。
- 登録・削除・並べ替えは**設定ダイアログ**（「フィルター > プリセット」）で行う。即時
  フィルター／検索の入力欄は Omnibar の 1 行しかなく、登録用の欄を並べる場所が無いため。
- 畳んだ結果を書き戻すのは利用者が設定ダイアログで OK を押したときだけで、フィルター／検索を
  実行しただけでは原本に触らない。

実装: `src/domain/config.rs`（`SavedFilterConfig`）・`src/domain/named_presets.rs`・
`src/presentation/dialogs/settings_dialog/category/panel_saved_filters.rs`（設定 UI）。

---

### 1.34 マウスジェスチャ（mouse_gestures）

一覧・ツリー（`ItemListView`）の余白（既定。`on_items = "gesture"` なら行の上も）で右ボタンを
押したまま上下左右へ動かした方向列に、コマンドを割り当てます（#1436）。セクションごと無い
設定ファイルは既定（有効・L/R/U の既定割当・行の上は右ドラッグ優先）として扱います。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `enabled` | `Option<bool>` | マウスジェスチャを有効にするか。未設定は**有効** |
| `on_items` | `Option<String>` | 行の上で右ボタンを押したときの既定動作。`"drag"`（既定・従来どおり右ドラッグ D&D）／`"gesture"`（行の上もジェスチャにする。その場合、行の上からの右ドラッグ D&D はできない）。未設定・未知の値は `"drag"` |
| `bindings` | `Option<BTreeMap<String, String>>` | ジェスチャ表記（`"L"` / `"UD"` 等、`U`/`D`/`L`/`R` の並び）→ コマンド名のマップ。既定の割当へ重ねる |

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

- **既定の割当は `L` = 戻る（`go-back`）・`R` = 進む（`go-forward`）・`U` = 上へ（`go-up`）の
  1 画ずつ**です。`bindings` は既定へ**重ねます**——同じジェスチャ表記を書けば上書き、値を
  空文字列にすればその既定を外せます。書いていないジェスチャは既定のまま。
- **ジェスチャ表記は `U`/`D`/`L`/`R` の並びで、同じ向きの連続（`"LL"`）は書けません**——認識器
  （[`GestureTracker`](../../../../src/domain/mouse_gesture.rs)）が同方向の続きを 1 画にまとめる
  ため、その形は絶対に生成されず、手打ちの誤りとみなして無視します。空文字列・`U`/`D`/`L`/`R`
  以外の文字を含む表記も同様です。
- **コマンド名の解決は [`[keybindings]`](keyboard.md) と共通**です
  （内蔵コマンド名・エイリアス・旧名の順で引き、無ければ `[[user_commands]]` のエイリアスとして
  解決します）。解決できないコマンド名・パースできないジェスチャ表記は、そのエントリだけを
  `log::warn!` して無視し、起動を妨げません。
- **判定距離は 96DPI で 24px**（`domain::mouse_gesture::DEFAULT_STROKE_PX_96DPI`、DPI に比例して拡大）で、大きい軸の
  向きを 1 画として採ります。**1 画も成立せずに離すと通常の右クリック**（押下点でコンテキスト
  メニュー）、**1 画以上あって割当が無ければ何もしません**（メニューも出しません）。
- **押下位置がドラッグ候補の行（チェックボックス・展開 glyph・`..` 以外の行）なら、既定
  （`on_items = "drag"`）では右ドラッグ（D&D）を優先し、ジェスチャは始まりません。**
  `on_items = "gesture"` にすると行の上の押下もジェスチャへ回り、その代わり行の上からの右ドラッグ
  D&D ができなくなります（余白からの右ドラッグはどちらの設定でも元々ありません）。
- **割当が 1 件も残らなければ（既定を全部空文字列で外した場合も）、`enabled = true` のままでも
  ジェスチャは始まらず**、右ボタンは従来の経路（行の上は右ドラッグ、余白は既定処理のメニュー）に
  戻ります。
- **一覧専用（`Scope::List`）のコマンドはツリーでは、ツリー専用（`Scope::Tree`）は一覧では引きません**
  （`[keybindings]` で「一覧専用の操作はツリーでは何も起きない」のと揃える）。その場合は割当が
  無いのと同じく何も起きず、軌跡チップにも「（未割り当て）」と出ます。ユーザー定義コマンドは
  どちらでも効きます。
- 素早く押し直した 2 回目（`CS_DBLCLKS` の下での `WM_RBUTTONDBLCLK`）も押下と同じに扱います。
- **途中で取り消すキー（Esc 等）はありません**。割当のある向きへ動いてしまったら、割当の無い
  向きへさらに動かしてから離せば何も起きません。
- 追跡中はインフォチップと同じ窓（軌跡チップ）に、確定した方向列（矢印）と割り当てコマンド名
  （無ければ「（未割り当て）」）を出します。
- タブバー・パンくず等はこの機能の対象外です（一覧・ツリーの `ItemListView` だけ）。
- 設定は起動時と、設定ダイアログの OK・設定の読み込み（`SettingsChanged`）で読み込み直します
  （`binding::reload_from_config`。`[keybindings]`・ダブルクリック・`[incremental_search]` と
  同じ 1 つの実効値としてまとめて差し替わる、#1409）。ファイルは監視しません。

実装: `src/domain/mouse_gesture.rs`（`Gesture` / `GestureTracker`、Win32 非依存の認識器）・
`src/presentation/keyboard/binding/merge.rs`（`resolve_gestures`＝既定へ `bindings` を重ねる解決）・
`src/presentation/itemviews/item_list_view/gesture.rs`（右ボタン押下の追跡・軌跡チップ・実行の投函）。

---

### 1.35 差分ツール（diff）

「差分ツールで比較」（`compare-files`、[コマンド仕様](commands.md#差分ツールで比較)）が 2 件を渡す
外部ツールの明示指定（#1382）。セクションごと無い config は「明示指定なし」で、WinMerge の自動検出に回る。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `command` | `Option<String>` | 差分ツールを起動するコマンドラインの**前置き**。未設定・空白のみは「明示指定なし」 |

```toml
[diff]
command = '"C:\Program Files\WinMerge\WinMergeU.exe" /u /e'
```

- `command` の書き方は[エディター](#121-エディターeditor)・[ビューアー](#16-ビューアーviewer)と
  **同じ規約**で、値は前置き。起動時にそのまま先頭へ置き、末尾へ引用符で囲んだ左・右の絶対パスを
  この順に 1 本ずつ足す。組み立てと起動は `src/infrastructure/external_app_launch.rs` を共有する。
  **引数の途中へパスを差し込む書き方（`-diff $F $O` 形式）は持たない**——必要な場合は
  [ユーザーコマンド](#17-ユーザー定義外部コマンドuser_commands)で登録する。
- **未設定のときの WinMerge 検出**: `%ProgramFiles%` / `%ProgramFiles(x86)%` / `%LOCALAPPDATA%\Programs`
  の `WinMerge\WinMergeU.exe` を順に探し、最初に見つかったものを `"<パス>" /u` で起動する
  （`/u` は最近使った項目へ載せない指定。ほかのオプションは好みが分かれるので付けない）。見る場所は
  ローカルディスクだけで、UI スレッドを止めない。検出結果は設定ダイアログの「差分ツール」パネルにも出る。
  どちらも無ければトーストで設定を案内する。
- 設定ダイアログで入力欄を空にすると `[diff]` ごと書かれなくなる（値が `command` 1 つだけなので、
  キーごと消えても旧値は残らない）。
- 例: Beyond Compare は `command = '"C:\Program Files\Beyond Compare 5\BComp.exe"'`、VS Code は
  `command = '"C:\Program Files\Microsoft VS Code\Code.exe" --diff'`。

実装: `src/domain/config.rs`（`DiffConfig` / `AppConfig::diff_command`）・
`src/infrastructure/diff_tool.rs`（検出・コマンド解決・起動）・
`src/presentation/windows/window_state/diff_controller.rs`（対象選定の結線と起動）・
`src/presentation/dialogs/settings_dialog/category/panel_diff.rs`（設定 UI）。

---

### 1.36 ネットワーク到達性の事前チェック（network）

ネットワーク共有を列挙する前に、サーバーの TCP 445 へ短い予算で接続を試みる（#1376）。
応答が無ければ OS の長いタイムアウト（到達不能 IP の UNC は初回約 21 秒）を待たずに
`AppError::NetworkUnreachable`（トースト）で失敗させる。仕組みは
[SMB 仕様 §8](../filesystem/smb.md#8-到達性の事前チェック1376) を参照。セクションごと無い設定ファイルは既定として扱う。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `reachability_timeout_ms` | `Option<u32>` | 接続を試みる予算（ミリ秒）。未設定は **2500**。`0` は無効（従来どおり OS に任せる）。それ以外は 100〜10000 へ丸める |

```toml
[network]
reachability_timeout_ms = 2500
```

- **既定は 2 秒を割らない。** Windows は接続の拒否（RST）を受けても SYN を再送し、拒否が返るまで
  約 2.05 秒かかる（実測）。予算がこれより短いと、生きていて 445 を閉じているホストを
  「応答なし」と区別できず、到達不能と誤って列挙を止める。
- 解釈は `AppConfig::network_reachability_timeout_ms` 1 か所。値は起動時（`main.rs` の argv 分類の前と
  `WindowState::new`）と設定の適用時に `network_reachability::set_timeout_ms` へ配る。
- 設定ダイアログには載せない（config.toml のみ）。

実装: `src/domain/config.rs`（`NetworkConfig`）・`src/infrastructure/network_reachability.rs`。

### 1.37 タグ（tags）

ファイルタグ（#641 / #1317）の表示の可否を決める `[tags]` セクション。`TagConfig { enabled: Option<bool> }`
の 1 項目だけで、セクションごと無い設定ファイルは既定として扱う。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `enabled` | `Option<bool>` | タグ機能を使うか。未設定は**有効**（`AppConfig::tags_enabled()` が `unwrap_or(true)`） |

```toml
[tags]
enabled = true
```

- **`false` にすると止まるもの**: 行のタグバッジと「タグ」列、メタデータルール由来のタグ、右クリックの
  「タグ」メニュー、タグの付与 / 解除の操作（コマンドパレット・`[keybindings]` から起こしたものは
  `toast-tags-disabled` のトーストで理由を知らせる）、詳細タブ（#1507）のタグ操作の対象、
  ツリーの「タグ」セクション。
  いずれも `TagState::is_active()`（設定の `enabled` とストアの配線だけで決まる。ハイコントラストでは
  落ちない）か `tags_enabled()` を見る箇所で、網羅は両者の参照元を正典とする。
- **タグそのものは消えない**: 付与の実データは exe 隣の `tags.toml`（`app_paths::tags_file()`）が持ち、
  `config.toml` には置かない。設定は終了時に全体を書き戻すため、設定が既定へ落ちた 1 回でタグまで
  失わないようにファイルを分けてある。`enabled = false` から戻せば元どおり出る。
- **ハイコントラスト**では `enabled` に関わらず色の丸（バッジ）だけを描かない。タグ名・「タグ」列・
  付与 / 解除のメニューは残る。
- 設定ダイアログに対応するパネルは無い（`config.toml` のみ）。`config.toml.example` の `[tags]` と
  同じ内容。

実装: `src/domain/config.rs`（`TagConfig` / `AppConfig::tags_enabled`）・
`src/presentation/itemviews/tag_badges.rs`（`TagState`）。

### 1.38 コマンドバー（command_bar）

ヘッダー帯のコマンドバー（[toolbar.md](../ui/toolbar.md)）に並べるコマンドを決めます（#2604）。
セクションごと無い設定ファイルは既定構成として扱います。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `primary` | `Option<Vec<String>>` | 帯へ直接並べる並び。未設定は既定、`[]` は空 |
| `overflow` | `Option<Vec<String>>` | 「…」メニューへ収める並び。未設定は既定、`[]` は空 |

```toml
[command_bar]
primary = ["go-back", "go-forward", "go-up", "separator", "copy", "move", "rename", "delete"]
overflow = ["new-folder", "toggle-grid", "toggle-hidden", "select-all", "attributes"]
```

上の例が既定構成そのものです。

- 各要素は**コマンド名**（コマンドパレット・[`[keybindings]`](keyboard.md) と同じ名前・エイリアス。
  区切り `-` / `_` と大小は無視）、`[[user_commands]]` の alias、または `"separator"`（区切り線。
  大小・ハイフンは無視）です。
- 列ごとに独立して既定へ落ちます（片方だけ書けばもう片方は既定）。`[]` は空で、主ボタンが 0 個でも
  「…」だけは帯の先頭に出ます（罫線は引きません）。`overflow` にコマンドが 1 つも無ければ「…」は
  無効（グレーアウト・読み上げでも利用不可）になります——空のメニューが即座に閉じるだけになるため。
- **不明名・コマンドパレットに載らない（`WM_COMMAND` に配線されていない）コマンド・重複**
  （primary → overflow の順で先勝ち、両列をまたぐ）は、そのエントリだけ `log::warn!` して無視します。
  区切り線は連続を 1 本に、先頭・末尾を除去します。
- **設定は書かれた文字列のまま保持し、保存で正規化して書き戻しません**（不明名も消えません）。
  例外は設定ダイアログのパネルで並びを変えたときだけで、その場合は下記の規則で正規名に書き直します。
- glyph の無いコマンドは仮グリフ（稲妻）、ユーザー定義コマンドはターミナルのグリフで描きます。
  表示名（ツールチップ・読み上げ・「…」）はユーザー定義コマンドならエイリアスです。
- ユーザー定義コマンドの id は `[keybindings]` / マウスジェスチャと同じ名指し帯を共有します。
- 設定ダイアログの OK（`SettingsChanged`）で即時に反映されます（再起動不要）。
  支援技術の child id は実効構成の主ボタン列の宣言順 + 「…」です。
- 設定ダイアログ「カスタマイズ › コマンドバー」（パネル index 49、`CATEGORIES` の末尾）で編集できます（#2605）。
  - 構成: 検索エディット + 候補の ListView（アイコン + 名前。配線済み＝`in_palette` の内蔵コマンドと、
    エイリアスを持つユーザー定義コマンドのうち未配置のもの）+ 「帯に追加」「「…」に追加」ボタン +
    並びの ListView（帯のボタン → 境界行「ここから下は「…」メニュー」→「…」の中身。アイコン + 名前で
    プレビューを兼ねる）+ 「上へ」「下へ」「削除」「区切り線を挿入」ボタン + 「既定に戻す」ボタン + 説明ラベル。
  - 追加は右の一覧で選んだ行の直後（境界行を選んで「「…」に追加」なら「…」の先頭、選んだ行が同じ列に無ければ
    その列の末尾）。帯の末尾で「下へ」→「…」の先頭へ、「…」の先頭で「上へ」→帯の末尾へ移り、境界をまたぎます。
    検索欄の入力は候補だけを組み直し、右の選択は保ちます。
  - 区切り線は常に整えた形（連続なし・列の先頭末尾なし）で持ちます。整えると消える位置（列の端・区切り線の隣）
    では「区切り線を挿入」を無効にし、削除・移動で端や隣どうしに出た区切り線はその場で取り除きます——
    プレビューに出るのに帯には出ない区切り線を作らず、見た目の変わらない操作で設定を書き直さないためです。
  - 書き戻し: 何も変えていなければ（整えた形で開いた時点と同じなら）`[command_bar]` に触れません（手書きの
    不明名もそのまま）。変えたときは正規名（コマンド名・ユーザーコマンドのエイリアス・`"separator"`）で
    `primary` / `overflow` の両方を書き直します。結果が既定と同じならセクションごと消します。手書きの不明名は
    変えた時点で残りません（キーバインドの編集と同じ）。
  - OK で再起動なしに反映します。ユーザー定義コマンドの候補はダイアログを開いた時点の登録から作るため、
    同じダイアログで付け足したエイリアスは開き直すまで出ません。同じダイアログで配置済みの登録を消す・
    エイリアスを変えると、並びを変えていれば古いエイリアスのまま書き戻され、次の読み込みで不明名として
    無視されます（キーバインドの編集と同じ）。

実装: `src/domain/config.rs`（`CommandBarConfig`）・
`src/presentation/components/toolbar/commands.rs`（`default_layout` / `resolve_layout`）・
`src/presentation/components/toolbar/commands/draft.rs`（編集モデル `CommandBarDraft`）・
`src/presentation/dialogs/settings_dialog/category/panel_command_bar.rs`（編集パネル）。

## 2. 永続化フォーマット

### 2.1 形式と保存場所

- **形式**: TOML（`toml` クレートでシリアライズ）
- **ファイル名**: `config.toml`
- **保存場所**: 実行ファイル（`nextfiler.exe`）と**同じディレクトリ**。
  パスを決めるのは `infrastructure::app_paths::config_file()`（`data_dir()` が `current_exe()` の
  親ディレクトリを返し、そこに `config.toml` を結合する）。`src/main.rs` はそれを呼んで
  `ConfigRepository` へ渡すだけ。`tags.toml` などほかのデータファイルも同じ `app_paths` から導く。
- `config.toml` は `.gitignore` 対象（ユーザー固有の状態のためリポジトリには含めない）。
- 同じディレクトリに退避ファイルが作られることがある。`config.toml.bak` は保存前の内容を
  1 世代残したもの、`config.toml.invalid` は読めなかった原本の退避で、いずれもアプリは
  読み込まない（手で `config.toml` へ戻すためのもの）。詳細は
  [2.2](#22-読み書きフロー) の「保存前バックアップ」「全体フォールバックの通知と原本の退避」。

TOML 表現の例:

```toml
version = 2
language = "ja"
registered_folders = [
    { path = "C:\\Users\\user\\Documents", label = "ドキュメント" },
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
"J I" = "information"    # 二段ストローク（J を押してから I）

[keybindings.list]
"J" = "copy-path"         # 一覧でだけ再定義

[box]
enabled = true
```

> **TOML レイアウト上の注意**: トップレベルのスカラー値（`version`、`language` など）は、
> テーブル見出し（`[window]` 等）より**前**に置く必要がある。TOML ではテーブル見出し以降の
> key-value はそのテーブルに属するため。`version` は `AppConfig` の先頭フィールドであり、
> `save` 時はファイル冒頭に `version = N` として書き込まれる。

### 2.2 読み書きフロー

`ConfigRepository`（`src/infrastructure/config_repository.rs`）が `ConfigStore` トレイトを実装する。

**load**:

1. ファイルが存在しなければ `AppConfig::default()` を返す（初回起動時の正常系）。
2. ファイルをまず生の `toml::Value` として読み込む。
3. トップレベルの `version` を先読みし、`migrate` で現行スキーマへ段階的に変換する（[2.3](#23-スキーマバージョニング)）。
4. 変換後の値を `AppConfig` へデシリアライズして返す。

**save**:

1. 渡された設定の `version` を常に `CURRENT_CONFIG_VERSION` で上書きする。
2. TOML へシリアライズする。このとき `registered_folders` だけは
   `toml_edit` でインラインテーブルの配列（`registered_folders = [ { path = ... }, ... ]`）へ
   整形し直す。`toml::to_string` 既定のテーブル配列（`[[registered_folders]]`）は
   1 エントリ 1 ブロックで冗長になるため。他のセクション（`[window]` など）の書式は変えない。
   読み込み側は serde のデシリアライズで両書式を区別なく扱うので、旧来のテーブル配列形式の
   設定ファイルもそのまま読み込める。
3. **書き込む前に**、いま置かれているファイルを `config.toml.bak` へ 1 世代だけ残す。ただし
   `.bak` を書くのは**起動ごとに最初の、内容が変わる save だけ**で、2 回目以降の save と書く内容が
   現ファイルと同じ save は触らない（[保存前バックアップ](#保存前バックアップconfigtomlbak)）。
4. ファイルへ書き込む。ただし**書く内容が現ファイルと一致するなら書き込み自体を行わない**
   （`fs::write` は既存ファイルを先に truncate するため、同じ内容で書き直すだけの save でも
   途中失敗すれば原本を壊す。このケースはバックアップを取らずに済ませているので、書き込みを
   省いて初めて「原本はディスクに残る」が成り立つ）。

#### エラーハンドリング方針

load 時、ファイル読み込み・TOML パース・デシリアライズのいずれかに失敗しても、
アプリの起動を妨げないよう**デフォルト値で続行**し、失敗内容は `warn` ログに記録する。
これは意図的な設計で、設定ファイルが壊れていてもユーザーが操作できる状態を維持することを優先する。

ただしこのフォールバックは**設定ファイル全体**に効く（書いた設定が 1 つ残らず無かったことに
なる）ため、対象は「TOML として壊れている」「キーの型が合わない」場合だけに限る。
**キーやセクションが書かれていないことは失敗として扱わない**——`AppConfig` および
ネストしたセクション（`[window]` / `[history]` / `[theme]`）には struct 全体へ
`#[serde(default)]` を付けてあり、欠けたキーは**そのフィールドだけ**が既定値になる（#1289）。
したがって `[[user_commands]]` だけを書いた設定ファイルも、`config.toml.example` を
コピーしただけの設定ファイル（`[window]` を含まない）も、書いた内容がそのまま効く。

> `#[serde(default)]` は必ず**コンテナ属性**（struct 側）として付けること。フィールド側に
> 付けるとフィールド**型**の `Default` が使われるため、`width` が `i32::default()` ＝ 0 に
> なり幅ゼロのウィンドウが復元される。struct 側なら `WindowConfig::default()`（1024×768）
> から埋まる。回帰テストは `test_partial_config_keeps_written_values`。

`registered_folders` だけは扱いが別で、`path` を欠く（または空白だけの）エントリは
**そのエントリだけ**を捨てる（`deserialize_registered_folders`）。`path` は登録フォルダーの
同定に使う値なので、空文字で残すと「どこへも行かない空行」がブックマーク一覧に出るため。
`[file_colors]` の「解釈できない項目はその 1 行だけを捨てる」と同じ方針。

#### 全体フォールバックの通知と原本の退避（#1290）

全体フォールバックが起きたことは**起動時にトーストで伝える**。warn ログ 1 行だけだと、
利用者からは「書いたのに効かない」としか見えず実装のバグと区別が付かないため
（#1289 の原因特定が実際に遠回りになった）。

- 通知するのは**ファイルはあるのに読めなかった**ときだけ。ファイルが存在しない初回起動は
  正常系なので通知しない。判定は `read_to_string` の `ErrorKind::NotFound` だけで行い、
  **`Path::exists()` は使わない**——metadata の取得失敗も `false` に潰すため、ACL や一時的な
  I/O エラーで読めないだけの既存ファイルが「無い」に化け、通知も退避もされないまま既定で
  上書きされる。
- 失敗を受け取るのは `ConfigRepository::load_reporting`（`(AppConfig, Option<ConfigLoadFailure>)`）
  で、**起動時の 1 回だけ**が使う。`ConfigStore::load` はこれへ委譲しつつ失敗を捨てる——
  読み直しは選択が動くたびにも走るため、都度通知する類のものではない。
- トーストは幅固定で折り返し、8 行を超えると省略記号に落ちる（[ToastNotification 仕様](../ui/toast_notification.md)）。
  文面は `toast-config-load-failed` の短文に留め、失敗の詳細（`missing field ...` など）は
  warn ログに残す。クリックすると退避先のフォルダーを開く。

**原本は読み込み直後に `config.toml.invalid` へ退避する**（`preserve_if_unreadable`）。
既定へ落ちた `AppConfig` は**この起動の途中でそのまま保存される**——`main` が
`zip_filename_encoding` の初期化などで早々に `save` を呼ぶため、通知が出るころには
書いた設定がファイルからも消えている。したがって退避は**最初の `save` より前**に行う。
`rename` ではなく `copy` なのは退避に失敗しても原本をその場に残すため。退避先が既にある
場合は上書きする（同じ壊れ方を繰り返したときは新しいほうが現状に近い）。

**退避できなかったときは、そのセッションの `save` を止める**（`ConfigRepository` が拒否して
`Err` を返す）。原本を残しても直後の保存が上書きしてしまえば同じことで、退避先が読み取り
専用やディレクトリだと「残す」という契約が守れない。保存を止めれば設定が 1 回分保存され
ないだけで、書いた設定は手元に残る。

退避はファイルを書き換える操作なので、**single-instance の判定より後**に行う（`main`）。
判定前に行うと同時起動した全プロセスが同じ `.invalid` へ書き、先行プロセスが既定を保存した
後に後発プロセスがコピーして、保全したはずの原本を既定値で上書きしてしまう。設定の読み込み
自体は i18n の初期化に必要なので判定より前のままでよい。

#### 保存前バックアップ（`config.toml.bak`）

`save` は、ファイルへ書き込む**前**に、いま置かれている内容を `config.toml.bak` へ
1 世代だけ残す（`back_up_before_overwrite`, #1446）。

**`.invalid` との役割分担**。`config.toml.invalid`（前節）が受け持つのは「**読めなかった**原本」で、
`config.toml.bak` が守るのはその逆、「**load は成功するのに内容が失われる**」経路である:

- 手書きのコメントや `AppConfig` が知らないキーは、保存のたびに struct 由来の出力へ
  置き換わって消える（`config.toml.example` をコピーして書き足した注釈が典型）。
- `path` を欠く `registered_folders` のエントリは黙って捨てられ、次の保存で確定する。
- アプリの実行中に手で `config.toml` を編集すると、終了時の保存で上書きされる。
- 将来の migration がセクションを黙って落としても、保存前の姿が 1 世代残る。

**世代は起動につき 1 つ**。最初の save で確定させ、以降の save では `.bak` を触らない。
save のたびに回転させると、設定が既定へ落ちた起動でまさに事故が起きたときに、同じセッションの
2 回目の save（終了時のウィンドウ位置など）が救えていた原本を既定値で上書きしてしまう。
保存は頻繁に走るので、それでは救出できる時間が数秒しか残らない。

- **書く内容が現ファイルと同じなら世代を消費しない**。無変更の save で `.bak` を
  `config.toml` の複製に劣化させないため、世代は最初に内容が変わる save が受け取る。
  判定も保全もバイト列で行う（文字列にすると非 UTF-8 の手書きファイルを取りこぼす）。
  このとき原本の**書き込み自体も省く**（上の save 手順 4）。
- **`.bak` は一時ファイルへ書き切ってから `rename` で置き換える**。退避先へ直接 `fs::write`
  すると既存ファイルを先に truncate するため、容量不足や途中の I/O エラーで前セッションの
  健全な `.bak` を壊したうえで失敗する。バックアップの失敗は `save` を止めないので、続けて
  `config.toml` も上書きされ、どちらの世代も復旧できなくなる。途中で落ちたら一時ファイル
  （`config.toml.bak.tmp`）だけを捨てる。
- **ファイルが無い初回起動では `.bak` を作らない**。残す原本が無く、以降そのセッションで
  書かれるのは自分が書いた内容だけなので、世代はそのまま確定させる。欠損判定に
  `Path::exists()` を使わないのは load と同じ理由（`ErrorKind::NotFound` だけを欠損とする）。
- **読めなかった起動では `.bak` を回転させない**。その回の原本は `.invalid` が持つので、
  `.bak` には前世代の読めていた内容を残す。両方へ同じ壊れた中身を入れると、健全だった設定を
  持つ退避先が 1 つも無くなる。判定は `load_reporting` が失敗を返した時点でリポジトリ側に
  記録する（呼び出し側に置くと入口を足すたび漏れる）。
- **バックアップを作れなくても `save` は止めない**。`.invalid` の退避失敗が `save` を止めるのは
  それが唯一残っている原本だからで、ここは上書きされる内容自体が健全に読めたもの。止めると
  `.bak` が読み取り専用になっているだけで設定を二度と保存できなくなるので、warn ログに残して
  保存は続ける。**ただし後続の `save` で再試行はしない**——その `save` が原本を上書きして
  しまう以上、次に `.bak` へ書けるのは自分が書いた内容だけで、前セッションの健全な `.bak` を
  既定値で潰しかねない。世代は最初の `save` で結果によらず確定させる。

**1 世代しか持たないため、事故に気づかずアプリを再起動すると `.bak` も失われる**
（新しいセッションの最初の save が回転させる）。多世代管理は行わない。

### 2.3 スキーマバージョニング

`AppConfig.version` と `CURRENT_CONFIG_VERSION` 定数により、設定スキーマのバージョンを管理する。
キー名変更・型変更・フィールド廃止といった**破壊的変更**は、読み込み時に古い TOML 値を
現行スキーマへ段階的に変換する migration で吸収する。

仕組みの詳細・新しい migration の追加手順は
[Config Migration ガイド](../../development/config_migration.md) を参照。

---

### 2.4 タブセット（tab_sets.toml）

名前付きのタブ構成（[コマンド仕様](commands.md#タブセット)、#1396）は `config.toml` とは別の
`tab_sets.toml`（exe の隣、`app_paths::tab_sets_file()`）に置く。設定は終了時に全体を書き戻す
ので、同じファイルに同居させると設定が既定へ落ちた保存でタブセットまで消える——`tags.toml` と
同じ理由。

```toml
version = 1

[[sets]]
name = "作業用"
dual = true
active_pane = 0

[[sets.panes]]
tabs = ["file:///C:/work", "file:///C:/work/reports"]
active = 0
locked = [1]      # ロック中のタブの index（無ければキーごと省く）

[[sets.panes]]
tabs = ["file:///D:/tmp"]
active = 0
```

- タブの場所は `VirtualPath::to_canonical_url()` の綴り（ローカルなら `file:///` 形。日本語などの
  名前はパーセントエンコードされる）。読み込みは `VirtualPath::from_string` なので、手で書くときは
  Windows のパスの綴りでも読める。
- 読み書きは `TabSetRepository`（`infrastructure/tab_set_repository.rs`）。**メモリ上に持たず
  操作のたびに読む**ので、設定の読み込み（インポート）で置き換わっても再読込は要らない。
- 書き込みは一時ファイルへ書き切ってから置き換える（`tags.toml` と同じ）。
- 保存・削除は書く直前に読み直し（`load_for_update`）、その場で判断する（起動時に決めて覚えて
  おかない）: TOML として解釈できない原本は `tab_sets.toml.invalid` へ複製してから書き直し、
  複製できなければ書かない。**読めなかった**（共有違反・ACL 等）ときは書かない——同期フォルダーや
  ウイルス対策が一瞬掴んでいるだけのことがあり、空の一覧から書き直すと他のタブセットが消える。
  どちらも次の操作でもう一度試す。
- 手で編集された値に寛容に読む: ロック index の範囲外は無視、アクティブ index の範囲外は 0、
  タブが 1 枚も無いペインは読み飛ばす（規則は起動時のタブ復元と共通の `startup_tabs::saved_tabs`）。
- 保存できるのは **64 件まで**（一覧のポップアップの帯に載る数。`TAB_SET_LIMIT`）。超える新しい
  名前は保存を断ってトーストで知らせる（同名の上書きは件数が増えないので通す）。手で 65 件以上
  書いた場合、ポップアップには先頭 64 件が出て溢れた件数を末尾に示す。

### 2.5 フォルダーサイズキャッシュ（folder_sizes.toml）

フォルダーサイズの計算結果（#1415）は `folder_sizes.toml`（exe の隣、`app_paths::folder_sizes_file()`）
に置く。`config.toml` と分けるのは `tab_sets.toml` と同じ理由。

```toml
version = 1

[[entries]]
url = "file:///C:/work"
bytes = 123456
files = 42
dirs = 3
measured_at = 1790000000   # 計算した時刻（UNIX 秒）
modified = 1789999999      # 計算時点のフォルダー自身の更新日時。取れない FS ではキーごと省く
```

- 読み書きは `FolderSizeCacheRepository`（`infrastructure/folder_size_cache_repository.rs`）。
  起動時に 1 回読んでメモリ上の `FolderSizeCache` に持ち、設定の保存（`save_config`。終了時の
  ほか、設定を書き戻す操作の節目でも呼ばれる）のついでに、**前回の保存から変更があったときだけ**
  書き出す。書き込みは一時ファイルへ書き切ってから置き換える。版（`version`）が 1 でない
  ファイルは読まずに空で始める。
- **作り直せるキャッシュ**なので、読めない・解釈できない原本は退避せず空で始める。設定の
  書き出し / 読み込み（`settings_archive`）にも含めない。
- 上限は 4096 件で、超えたら `measured_at` の古い順に捨てる。

## 3. 設定ダイアログ

`src/presentation/dialogs/settings_dialog/`。左にカテゴリツリー、右に選択カテゴリのパネルを
表示するモーダルダイアログ。`SettingsDialog::show` で起動する。

### 3.1 全体構成

左ペインのツリーは 52 カテゴリで構成される。カテゴリの定義は `category.rs` の `CATEGORIES`
**1 箇所**にあり、ツリー構造・パネル生成・パネル index はすべてここから導出される（#791）。
ツリーノードの選択（`TVN_SELCHANGEDW`）で対応するパネルへ切り替わる。

```text
全般 (idx=0)
  ├── 言語 (idx=1)
  ├── 起動 (idx=2)
  └── バックアップ (idx=3)
表示 (idx=4)
  ├── レイアウト (idx=5)
  ├── 一覧 (idx=6)
  ├── アイコン (idx=7)
  ├── プレビュー (idx=8)
  └── 自動更新 (idx=9)
外観 (idx=10)
  ├── テーマ (idx=11)
  └── フォント (idx=12)
フィルター (idx=13)
  ├── 常時非表示 (idx=14)
  └── プリセット (idx=15)
検索 (idx=16)
  ├── インクリメンタルサーチ (idx=17)
  └── 索引 (idx=18)
移動 (idx=19)
  ├── カーソル (idx=20)
  ├── タブ (idx=21)
  └── 登録フォルダー (idx=22)
ネットワーク (idx=23)
  ├── サービス (idx=24)
  ├── Google Drive (idx=25)
  └── Box (idx=26)
マーク (idx=27)
  ├── プリセット (idx=28)
  └── 未マーク時 (idx=29)
ファイル操作 (idx=30)
  ├── 検証 (idx=31)
  ├── アクセス権 (idx=32)
  ├── タイムスタンプ (idx=33)
  └── 仮想ごみ箱 (idx=34)
確認 (idx=35)
  ├── 操作前 (idx=36)
  └── 無人モード (idx=37)
ジョブ (idx=38)
  ├── 並列実行 (idx=39)
  └── 注意喚起 (idx=40)
外部アプリ (idx=41)
  ├── 開くアプリ (idx=42)
  ├── エディター (idx=43)
  ├── ビューアー (idx=44)
  ├── 差分ツール (idx=45)
  └── ユーザーコマンド (idx=46)
カスタマイズ (idx=47)
  ├── キーバインド (idx=48)
  └── コマンドバー (idx=49)
詳細設定 (idx=50)
  └── 設定一覧 (idx=51)
```

> インデックスはツリーノードの `lParam`（＝パネル ID）で、`CATEGORIES` の並び順に一致する。
> 並び順は「ツリーの表示順」「パネル index」「OK 時の `write_to_config` の走査順」を兼ねる。
> 走査順に意味を持たせないため、同じ config セクションを触るパネルは clone-modify-write する
> 規約になっている（[3.3](#33-保存フロー)）。

上のツリー図とカテゴリ数、[3.2](#32-各パネルの責務) の表は `tests/settings_category_doc_test.rs` が
`CATEGORIES` と突き合わせており、カテゴリを足したり並べ替えたりしたまま文書を直し忘れると
`cargo test` が落ちる（#1594。表示名は `i18n_key` を ja カタログで解決したもので照合する）。

エントリは `{ id, i18n_key, parent, make_panel }` を持ち、`settings_dialog.rs` の共通走査が
コンテナ生成・ツリー挿入（`parent` の `id` 参照で親子を解決）・パネル `Vec` の構築をまとめて行う。
ツリーは初期選択（先頭）のグループだけを開き、以降はマウスで選んだノードのグループだけを開いて
ほかを畳む（#2589。全部開くと 52 行になりツリーに収まらない。キーボードでは ← / → で開閉する）。親は自身より前に定義する（挿入が 1 パスのため。
`category.rs` の `parent_ids_exist_and_precede_children` が保証する）。
`make_panel: None` はコントロールを持たないグルーピング用の親カテゴリで、`EmptyPanel` になる。

カテゴリを足す手順は次の 2 つ:

1. `settings_dialog/category/panel_xxx.rs` を作る（`SettingsPanel` 実装 + `create`）。
2. `category.rs` へ `pub mod panel_xxx;` と `CATEGORIES` のエントリを 1 つずつ足す。

> パネル本体を `category/` 配下に置き、その `pub mod` 宣言も `category.rs` に持たせているのは、
> **カテゴリ登録で編集するファイルを `category.rs` 1 本に閉じる**ため（#1315）。以前は宣言が
> `settings_dialog.rs` にあり、登録が 2 ファイルに跨っていた。パネルを持たないグルーピング用
> カテゴリなら `CATEGORIES` のエントリだけで済む。
>
> **ツリー上の位置・パネル index・展開・`write_to_config` の走査順は `CATEGORIES` だけで決まる**——
> これらは以前は複数箇所へ手書きされ、食い違っても**コンパイルは通ってしまう**（ツリーのノードが
> 別のパネルを開く等）のが #791 の解消対象だった。

各パネルは右ペインに重ねて生成され、選択中のものだけを `ShowWindow` で表示する。
レイアウト定数（ダイアログサイズ・左ペイン幅など）は `layout.rs` に集約され、DPI に応じてスケールする。

入れ物を作るのは `DialogState::create_panel_container` **1 か所だけ**で、そこで
`ControlBuilder::hosts_controls()`（`WS_EX_CONTROLPARENT`）を付ける。これが無いと、パネル内の
コントロールは `WS_TABSTOP` を持っていても `GetNextDlgTabItem` の候補に入らず、Tab が OK と
キャンセルだけを行き来する（#1681。決まりの全体は [UI仕様](../ui/layout.md) の
「パス入力ダイアログ」節にまとめてある）。
選択されていないカテゴリのコントロールが巡回に混ざらないのは、**不可視の入れ物には巡回が
降りない**ため——`switch_panel` の `ShowWindow` にそのまま乗っている。到達性は
`settings_dialog.rs` と `panel_layout.rs` / `panel_theme.rs` のテストが実物の `HWND` で測る
（`panel::test_support::PanelHost` が production と同じ入れ物を建てる）。

### 3.2 各パネルの責務

各パネルは `panel.rs` の `SettingsPanel` トレイトを実装し、自身のコントロール HWND を内部に
保持する。ダイアログ本体（`settings_dialog.rs`）は `Vec<Box<dyn SettingsPanel>>` を持ち、
OK 押下・DPI 変更・コマンドをすべてこのトレイト越しにイテレートする。

| メソッド | 役割 |
| --- | --- |
| `container()` | コンテナパネルの HWND（ツリー選択時の show/hide 切替に使う） |
| `write_to_config(&mut AppConfig)` | OK 押下時にコントロールの値を `config`（および DPAPI）へ書き出す |
| `commit_pending()` | OK の保存より前に、未確定の入力（設定一覧の［適用］前の値など）を確定する。受け付けなければ理由をパネルに出して `false` を返し、本体は保存も閉じもせずそのパネルへ移る（#2809。`write_to_config` は失敗を返せないため）。既定は `true` |
| `reposition(dpi)` | DPI 変更時にパネル内コントロールを再配置する |
| `apply_font(font)` | DPI 変更で作り直したフォントを自パネルのコントロールへ適用する |
| `on_command(window, id, code)` | パネル固有の `WM_COMMAND` を処理する（処理したら `true`）。`code` は通知コード（`wParam` の HIWORD）。一覧・コンボ・入力欄の id を拾う腕は必ず `code` で絞る——絞らないと `LBN_SETFOCUS` / `LBN_KILLFOCUS` のような選択変更以外の通知でも同じ腕が走る（#1946）。**絞るのは腕の中身であって腕そのものではない**: id が自分のものなら `code` によらず `true` を返す（`false` を返すと後続パネルへ id が流れる） |
| `on_list_item_changed(window, id)` | パネル内 ListView の `LVN_ITEMCHANGED` を処理したら `true`（#1409）。コンテナのサブクラスがこの 1 通知だけ本体へ転送し、コンテナの既定処理にも渡す（`WM_NOTIFY` を丸ごと横取りすると、戻り値に意味のあるヘッダーの `NM_CUSTOMDRAW` などが既定処理へ届かなくなる）。`id` は通知元コントロールの id |

| カテゴリ | ファイル | コントロール | 対応する設定 |
| --- | --- | --- | --- |
| 全般 (0) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| 言語 (1) | `panel_language.rs` | コンボボックス（日本語 / 英語） | `language` |
| 起動 (2) | `panel_startup.rs` | ラジオボタン 3 種（起動時に開く場所: 前回のセッションを復元する / 指定したフォルダーを開く / ホームを開く）＋ フォルダーエディット + 「参照...」ボタン（固定フォルダーを選んでいる間だけ有効）＋ チェックボックス（Windows へのサインイン時に起動する）＋ チェックボックス（閉じる・最小化でタスクトレイに格納する）＋ hotkey コントロール（`msctls_hotkey32`。前面化するグローバルホットキー）+ 状態ラベル | `window.startup_location` / `window.startup_folder` / `resident.tray` / `resident.hotkey` /（レジストリ `Run` 値。`StartupRegistrar` 越し） |
| バックアップ (3) | `panel_settings_transfer.rs` | 説明ラベル + 「書き出し...」「読み込み...」ボタン + 設定ファイルの場所（読み取り専用エディット） | 設定値ではなく操作（[3.4](#34-設定の書き出しと読み込み)） |
| 表示 (4) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| レイアウト (5) | `panel_layout.rs` | チェックボックス 5 種（2 画面分割 / ツリービュー / ツールバー / ステータスバー / フォルダーバーを表示する） | `window.is_dual_pane` / `window.show_tree_view` / `window.show_toolbar` / `window.show_status_bar` / `window.show_folder_bar`（#1431） |
| 一覧 (6) | `panel_list.rs` | チェックボックス 5 種（非アクティブペインの減光 / 交互行色 / 連番を数値として比較 / 全列を常に内容の幅に合わせる / 幅が足りないとき優先度の低い列から自動で隠す） | `panes.dim_inactive` / `theme.alternating_rows` / `sort.natural` / `columns.auto_fit` / `columns.auto_hide` |
| アイコン (7) | `panel_icons.rs` | 説明ラベル + 取得方法のコンボボックス（通常 / ネットワークのみ簡易 / 常に簡易）+ タイムアウトエディット（`ES_NUMBER`）+ 簡易にする拡張子の複数行エディット | `icons.mode` / `icons.timeout_ms` / `icons.simple_extensions` |
| プレビュー (8) | `panel_preview.rs` | チェックボックス 1 種（プレビューの送りを隣のフォルダーへ続ける）＋ 数値入力欄 1 つ（スライドショーの間隔）＋ 説明ラベル ＋ 自動で読み込まないファイルのパターンの複数行エディット（1 行 1 件） | `preview.advance_across_folders` / `preview.slideshow_interval_secs` / `preview.excludes` |
| 自動更新 (9) | `panel_watch.rs` | 説明ラベル + デバウンス時間エディット（`ES_NUMBER`）+ 項目数閾値エディット（`ES_NUMBER`）+ チェックボックス（フォルダーがなくなったらタブを閉じる, `BS_MULTILINE`）+ 除外パスの複数行エディット | `watch.debounce_ms` / `watch.max_items` / `watch.on_folder_gone` / `watch.excludes` |
| 外観 (10) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| テーマ (11) | `panel_theme.rs` | ラジオボタン 3 種（System / Light / Dark）＋ チェックボックス 2 種（半透明の背景 / アニメーション）＋ 説明ラベル | `theme.mode` / `theme.backdrop` / `theme.animations` |
| フォント (12) | `panel_font.rs` | フォント名エディット + サイズスピン | `theme.font_family` / `theme.font_size` |
| フィルター (13) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| 常時非表示 (14) | `panel_global_hide.rs` | 説明ラベル + 常時非表示にする名前の複数行エディット（1 行 1 パターン） | `filter.hide_patterns` |
| プリセット (15) | `panel_saved_filters.rs` | リストボックス + 名前エディット + 条件エディット + 保存 / 削除 / 上 / 下ボタン + 説明ラベル（「保存」「削除」は名前欄の内容で有効/無効が変わる） | `saved_filters` |
| 検索 (16) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| インクリメンタルサーチ (17) | `panel_migemo.rs` | 一致方式チェックボックス（ファイル名の途中にも一致させる）+ 説明ラベル + チェックボックス（migemo を使う）＋ 辞書パスエディット + 「参照…」ボタン + 読み込み状態ラベル | `incremental_search.match_mode` / `migemo.enabled` / `migemo.dict_path` |
| 索引 (18) | `panel_search.rs` | チェックボックス（Everything を使う）+ 常駐状態ラベル + 説明ラベル | `search.everything` |
| 移動 (19) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| カーソル (20) | `panel_navigation.rs` | チェックボックス 6 種（一覧の端で ↑↓ を押すと反対の端へ回り込む / 左ペインの ←・右ペインの → で親フォルダーへ移動する / 親の無い場所で Backspace を押すとドライブ一覧へ移動する / 一覧の余白をダブルクリックしたら親フォルダーへ移動する / ドライブを切り替えたとき前回のフォルダーに戻る / 即時フィルター中の「上へ」でまず解除する）。ドライブの記憶だけ既定オン | `navigation.wrap_cursor` / `navigation.side_arrow_go_up` / `navigation.root_backspace_drives` / `navigation.blank_double_click_go_up` / `navigation.remember_drive_dirs` / `filter.clear_on_go_up` |
| タブ (21) | `panel_tab.rs` | ラジオボタン 2 種（新規タブで開く場所: 現在のフォルダー / ホーム）＋ チェックボックス 1 種（同じフォルダーのタブがあれば切り替える）＋ ラジオボタン 2 種（新規タブを追加する位置: 末尾 / アクティブタブの右隣）＋ ラジオボタン 5 種（タブを閉じたあとにアクティブにするタブ: 右 / 左 / 先頭 / 末尾 / 直前にアクティブだったタブ） | `window.new_tab_location` / `window.new_tab_find_existing` / `window.new_tab_position` / `window.close_tab_focus` |
| 登録フォルダー (22) | `panel_bookmark.rs` | リストボックス + 追加 / 削除 / 上 / 下ボタン | `registered_folders` |
| ネットワーク (23) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| サービス (24) | `panel_cloud.rs` | チェックボックス 6 種（SharePoint / OneDrive / Google Drive / Dropbox / Box / pCloud） | 各サービスの `enabled` |
| Google Drive (25) | `panel_google_drive.rs` | client_id エディット + client_secret エディット（`ES_PASSWORD`）+ 書き出し形式コンボ 4 種（ドキュメント / スプレッドシート / スライド / 図形描画） | `google_drive.client_id` / DPAPI の client_secret / `google_drive.export_*` |
| Box (26) | `panel_box.rs` | client_id エディット + client_secret エディット（`ES_PASSWORD`） | `box.client_id` / DPAPI の client_secret |
| マーク (27) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| プリセット (28) | `panel_mark_presets.rs` | リストボックス + 名前エディット + パターンエディット + 保存 / 削除 / 上 / 下ボタン + 説明ラベル（「保存」「削除」は名前欄の内容で有効/無効が変わる） | `mark_pattern_presets` |
| 未マーク時 (29) | `panel_unmarked.rs` | 説明ラベル + マークが無いときのコンボボックス（カーソル位置を対象 / マークする / 何もしない）+ 説明ラベル | `confirmations.unmarked_action` |
| ファイル操作 (30) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| 検証 (31) | `panel_verify.rs` | 「コピー後に検証する（既定）」「移動で出所を消す前に検証する（既定）」チェックボックス + 説明ラベル | `file_operations.verify_after_copy` / `file_operations.verify_after_move` |
| アクセス権 (32) | `panel_file_operations.rs` | 説明ラベル + コピー / 複製先のアクセス権のコンボボックス（運び先フォルダーから継承する / コピー元のアクセス権を保持する）+ 移動先のアクセス権のコンボボックス（移動元のアクセス権を保持する / 移動先フォルダーから継承し直す） | `file_operations.copy_acl` / `file_operations.move_acl` |
| タイムスタンプ (33) | `panel_timestamps.rs` | 「コピー・移動でフォルダーの更新日時を保持する」チェックボックス + 説明ラベル + 更新日時の許容誤差エディット（`ES_NUMBER`）+ 説明ラベル | `file_operations.preserve_dir_timestamps` / `file_operations.timestamp_tolerance_secs` |
| 仮想ごみ箱 (34) | `panel_virtual_trash.rs` | 説明ラベル + 保持日数エディット（`ES_NUMBER`）+ 説明ラベル + 1 回の削除で退避できる上限（MB）エディット（`ES_NUMBER`）+ 説明ラベル。空欄はキーを書かない（既定）、`0` 日は無効として保存する | `file_operations.virtual_trash_days` / `file_operations.virtual_trash_max_mb` |
| 確認 (35) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| 操作前 (36) | `panel_confirm_before.rs` | 説明ラベル + 操作種別ごとのチェックボックス 4 種（コピー / 移動 / 削除 / 恒久削除）+ 宛先の確認チェックボックス + 説明ラベル | `confirmations.before_*` / `confirmations.ask_transfer_destination` |
| 無人モード (37) | `panel_unattended.rs` | 説明ラベル + 無人モードのコンボボックス（確認する / 上書き / スキップ / 両方残す / 新しい方を残す）+ 説明ラベル | `file_operations.unattended` |
| ジョブ (38) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| 並列実行 (39) | `panel_parallel.rs` | 「関係のないドライブどうしの操作を同時に実行する」チェックボックス + 説明ラベル | `file_operations.parallel_transfers` |
| 注意喚起 (40) | `panel_attention.rs` | 「窓が前面に無いとき、タスクバーのボタンを点滅させる」「最小化されていたら元のサイズに戻す」チェックボックス 2 種 + 説明ラベル | `file_operations.attention_flash_taskbar` / `file_operations.attention_restore_minimized` |
| 外部アプリ (41) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| 開くアプリ (42) | `panel_open.rs` | 説明ラベル + 振り分けのリストボックス + 追加 / 編集 / 削除 / 上 / 下ボタン（1 件の編集は `launch_rule_edit_dialog.rs`） | `open_rules` |
| エディター (43) | `panel_editor.rs` | 説明ラベル + コマンドエディット + 「参照…」ボタン + 複数選択時の動作のコンボボックス（カーソル行 1 件 / 1 回で開く / 1 件ずつ開く） + 確認件数エディット（`ES_NUMBER`） | `editor.command` / `editor.multiple` / `editor.confirm_threshold` |
| ビューアー (44) | `panel_viewer.rs` | 振り分けのリストボックス + 追加 / 編集 / 削除 / 上 / 下ボタン（1 件の編集は `launch_rule_edit_dialog.rs`）+ フォールバックのコマンドエディット + 「参照…」ボタン | `viewer.rules` / `viewer.command` |
| 差分ツール (45) | `panel_diff.rs` | 説明ラベル + コマンドエディット + 「参照…」ボタン + ヒントラベル + WinMerge の検出結果ラベル（ダイアログ生成時に 1 回検出） | `diff.command`（空欄は `[diff]` ごと書かない） |
| ユーザーコマンド (46) | `panel_user_commands.rs` | リストボックス + 追加 / 編集 / 削除 / 上 / 下ボタン + 確認回数エディット（`ES_NUMBER`） | `user_commands` / `user_command.confirm_threshold` |
| カスタマイズ (47) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| キーバインド (48) | `panel_keybindings.rs` | 絞り込みエディット + ListView（コマンド / キー / 既定）+ 選んだコマンドのキーのリストボックス + 「追加...」「削除」「既定に戻す」ボタン + 「すべて既定に戻す」ボタン + 説明ラベル（「追加...」は `keybinding_edit_dialog.rs`。編集は純粋モデル `KeymapDraft`、[keyboard.md § GUI エディター](keyboard.md#gui-エディター1409)） | `keybindings`（無変更なら書かない） |
| コマンドバー (49) | `panel_command_bar.rs` | 検索エディット + 候補 ListView + 「帯に追加」「「…」に追加」ボタン + 並びの ListView（帯 → 境界行 → 「…」）+ 「上へ」「下へ」「削除」「区切り線を挿入」ボタン + 「既定に戻す」ボタン + 説明ラベル（編集は純粋モデル `CommandBarDraft`、[§ 1.38](#138-コマンドバーcommand_bar)） | `command_bar`（無変更なら書かない） |
| 詳細設定 (50) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| 設定一覧 (51) | `panel_config_list.rs` | 絞り込みエディット + ListView（キー / 値 / 状態）+ 選んだキーの名前ラベル + 値の入力欄（真偽・列挙はコンボボックス、それ以外はエディット）+ 「適用」「既定に戻す」「パネルを開く」ボタン + ヒントラベル（種類・範囲・候補・既定値）+ 拒否理由ラベル（#2809）。キーはカタログ `config_catalog.rs` のホワイトリスト。専用パネルを持つキーと表の配列は読み取り専用で、「パネルを開く」は `WM_SETTINGS_OPEN_CATEGORY` を本体へ投函して専用パネルへ移る。編集は純粋モデル `ConfigDraft`（`panel_config_list/draft.rs`）に溜め、値を差し替えた結果を `AppConfig` へ戻せるかで検証する（`domain::config::key_value`）。［適用］前の入力は OK で確定し（`commit_pending`）、受け付けなければ理由を出して保存を止める | 専用パネルの無いキーのうち変えたものだけ（無変更なら書かない） |

> カテゴリ名はツリーに出る表示名（ja カタログの値）をそのまま書く。
>
> 14 のグループ（「全般」「表示」「外観」「フィルター」「検索」「移動」「ネットワーク」「マーク」「ファイル操作」「確認」「ジョブ」「外部アプリ」「カスタマイズ」「詳細設定」）はツリーの親ノードとして機能するのみで、
> 専用コントロールを持たない。
> `CATEGORIES` 上は `make_panel: None` で、パネル自体は他と同様に生成されるが
> `EmptyPanel`（`panel.rs`）で中身は空。

各パネルの `create` はダイアログ生成時に現在の `config`（Google Drive / Box は加えて DPAPI ストア）を
読んでコントロールの初期状態を設定し、確定時は `write_to_config` で値を書き出す。登録フォルダー
パネルは `RegisteredFolderManager` を介して追加・削除・並べ替えを行い、ダイアログ内で即座にリストへ
反映する。

> ボタンを持つパネル（登録フォルダー・開くアプリ・ビューアー・ユーザーコマンド・migemo・バックアップ・設定一覧）は、子ボタンの `WM_COMMAND` が
> コンテナ止まりでダイアログ本体へ届かないため、コンテナをサブクラス化して転送する。対象は
> `settings_dialog.rs` 側の index リストではなく各パネルの `forwards_commands()` の申告で決まる
> （`on_command` を実装するパネルは必ずこれも `true` にする）。

### 3.3 保存フロー

OK ボタン押下時（`on_command` の `ID_OK`）の処理:

1. `config_store.load()` で現在の設定を読み込む。
2. 全パネルを**インデックス順（＝`CATEGORIES` の並び順）に**走査し、`write_to_config(&mut config)`
   で UI の値を反映する。登録フォルダーは `RegisteredFolderManager::to_vec()` の結果が入り、
   Google Drive / Box の `client_secret` はこの時点で DPAPI ストアへ保存される（`config` には残さない）。
3. `config_store.save(&config)` で TOML へ保存する。
4. 保存成功時、`window_registry::broadcast` で**開いている全窓へ** `AppMessage::SettingsChanged` を投函する（#798）
   （搬送は `WM_APP_DISPATCH` 1 本。詳細は [非同期メッセージフロー](../../architecture/async_message_flow.md)）。

> **走査順に依存しないための規約**: 同じ config セクションを触るパネルが複数ある
> （Google Drive / Box の `client_id` とクラウド全般の `enabled`、テーマの `mode` とフォントの
> `font_family`）。いずれも `write_to_config` で **clone-modify-write** する
> （`config.google_drive.clone().unwrap_or_default()` を変更して書き戻す）ため、どの順で走っても
> 結果は同じで、`CATEGORIES` の並べ替えが保存結果を変えない。セクションごと差し替える書き方を
> すると、この性質が壊れて「どちらが勝つか」が並び順依存になる。

キャンセル時は何も保存せずダイアログを閉じる。

### 3.4 設定の書き出しと読み込み

設定一式を 1 つの zip にまとめて持ち出し、別のマシンや復旧時に読み込む（#1504）。導線は
設定ダイアログの「全般 › バックアップ」パネルと、コマンド `settings-export` / `settings-import`
（メニュー「設定」・コマンドパレット・`[keybindings]`）の 2 つ。**操作の流れは
`presentation/dialogs/settings_transfer.rs` の 1 本を共有する**——確認の取り方や検証の順序が
入口ごとに違うと、片方だけ「確認せずに置き換える」形へ倒れうる。

#### 対象と形式

対象は `app_paths::data_dir()`（exe の隣）の `config.toml` と `tags.toml`、`tab_sets.toml`（#1396）の 3 つで、一覧は
`infrastructure/settings_archive.rs` の `ARCHIVED_FILES` が唯一のソース。キーバインドは
`config.toml` の `[keybindings]` なので別ファイルとしては現れない。

`%APPDATA%\nextfiler\` 配下は**入れない**。認証情報（`*.dat`）は DPAPI でユーザー / マシンに
紐づいており他のマシンでは復号できず、`known_hosts.json` と `*_trusted_certs.json` は
「この鍵 / この証明書を信頼する」という判断そのもので、別マシンへ黙って運ぶ性質のものではない。

アーカイブは zip で、中身はフラット（ディレクトリを作らない）。

```text
nextfiler-settings.toml   ← マニフェスト（format_version / app_version / exported_at / files）
config.toml
tags.toml                 ← 無い環境では入らない
tab_sets.toml             ← 無い環境では入らない
```

読み込み側はマニフェストが無い zip を受け付けない（`config.toml` を含むだけの無関係な zip を
黙って展開しないため）。エントリ名は `ARCHIVED_FILES` との**完全一致**しか通さないので、
`../` 付きやディレクトリ付きのエントリはここで落ちる。`format_version` が現行より大きい
アーカイブも拒否する。マニフェストの一覧と実体は**集合として**突き合わせる——並び順は
zip ツールで開いて保存し直すだけで変わるので、そこで弾くと中身の正しいアーカイブが読めなくなる。

**収録ファイルは「実際の読み手」で読めることまで確かめる**（`ensure_readable`）。zip の形・名前・
大きさだけを見て置き換えると、壊れた `config.toml` を持つアーカイブが成功メッセージのまま通り、
直後に `ConfigRepository::load` が既定値へ潰し（起動時と違って読めなかった原本の退避も通らない）、
次の保存が持ち込んだ内容を既定値で上書きする。検証は `toml` を叩き直すのではなく、一時ファイルへ
書いて `ConfigRepository` / `TagRepository` / `TabSetRepository` にそのまま食わせる——移行もスキーマも本番と同じ経路を
通るので、片方だけが緩む余地が無い。

**書き出し先が保全対象そのものなら、読む前に断る**（`reject_protected_destination`）。出力は
`File::create` で始まる＝宛先を truncate するので、`data_dir/config.toml` を宛先に選ばれると
「設定を控える操作」が現用の設定を zip で潰す。保存ダイアログのフィルターと `SetDefaultExtension`
は、利用者が明示的に別の名前を打つことまでは防がない。守るのは `ARCHIVED_FILES` と
`.preimport`（このモジュールが名前を決めているもの）で、`ConfigRepository` の `.bak` / `.invalid`
は含めない——あちらが名付けている文字列をここへ写すと、片方だけ変わったときに黙って守れなくなる。

#### 読み込みの順序

1. zip を検査し、収録内容をすべてメモリへ読み出す。
2. 置き換える対象を 1 世代だけ `<名前>.preimport` へ退避する。
3. 一時ファイルへ書き切ってから置き換える。

2 が失敗したら**何も書かずに中断する**。読み込みは「今の設定を捨てて別のものにする」と決めて
始める操作なので、退避が取れないなら始めない方が安全側になる（`ConfigRepository` の `.bak` が
「save を止めない」のとは逆の判断——あちらは原本がディスクに残る通常の保存で、こちらは原本を
消す操作そのもの）。`.bak`（[2.2](#22-読み書きフロー)）とは別のサフィックスにするのは、
読み込みで `.bak` を消費すると「設定が既定へ落ちた起動」を救う世代が無くなるため。

3 の途中で落ちた場合は自動でロールバックしない。復旧材料は退避した `.preimport` で、
これは他のファイル操作（#543 / #544）と同じ方針。

#### 反映

読み込みが成功すると `AppMessage::SettingsImported` を投函する（[4](#4-設定変更の-ui-反映経路)）。
設定ダイアログから実行した場合は**その場でダイアログを閉じる**——各パネルは開いた時点の値を
コントロールに持っており、読み込みの後に OK を押されると読み込む前の値が上から書き戻るため。

書き出しはディスク上の `config.toml` / `tags.toml` / `tab_sets.toml` をそのまま読む。設定ダイアログで変更して
まだ OK していない内容は入らない（パネルの説明文にそう書いてある）。

---

## 4. 設定変更の UI 反映経路

設定ダイアログで保存した変更は、**再起動なし**でメインウィンドウへ反映される。

```text
設定ダイアログ OK
  → config_store.save(&config)
  → window_registry::broadcast(|| AppMessage::SettingsChanged)  // 全窓へ（#798）。各窓へ WM_APP_DISPATCH で搬送
  → 各メインウィンドウ（main_window/app_messages.rs）が受信
       config を再ロードし、差分を反映
```

受信側（`app_messages.rs` の `on_settings_changed`）が行う反映の主なもの（網羅は `on_settings_changed`
を正典とする）:

| 設定 | 反映内容 |
| --- | --- |
| クラウドの有効/無効 | 現在のツリールートの有無と `config` の `enabled` に差があるときだけ `MainWindowInitializer::rebuild_tree_roots` でツリールートを再構築（テーマ変更等で毎回ツリーを畳まないための差分判定） |
| テーマ / フォント | `Theme::new(&config.theme)` で再構築し `LayoutController::apply_theme_all` で全コントロールへ適用 |
| 描画効果（Mica / アニメーション） | `apply_theme_all` が `apply_window_frame_attributes` を呼び直して Mica を切替（`DWMSBT_NONE` を明示するので実行中に切っても残らない）、アニメーションは `motion::set_app_animations` へ流し込み、**変わったときだけ**スピナーのタイマーを張り直す（#1421） |
| 非アクティブペインの減光 | `apply_theme_all` が `[panes]` とハイコントラストから減光量を決め、`PaneManager::set_inactive_dim_alpha` で全ペインのビューへ配る（#1429） |
| キー割当・ジェスチャ・ダブルクリック・インクリメンタルサーチの起動修飾 | `binding::reload_from_config` を呼び、実効値（束縛表・ユーザーコマンド名指しの slot 表を含む）を**1 つの値として**差し替える（#1409）。差分判定は挟まず、全窓が呼んでも最後の 1 回が勝つ |
| 2 画面分割 | 現状と異なれば `PaneLifecycleController::set_dual_mode` で切り替え |
| ツリービュー | 現状と異なれば表示状態を更新し、レイアウト再計算後にパネルを再同期 |
| 言語 | 変更があれば `i18n::change_language` で切り替え、`LocaleController::reapply` で**コントロールへ置いてある文字列**を作り直す（メニューバー / 一覧の列ヘッダー / ステータスバー Part 0 / ツリーの見出し / パンくず・アドレスバー・タブの見出し / 支援技術向けの名前）。描画のたびに `fl!` を引くラベル（ホーム画面のカード見出し・一覧のプレースホルダー）は、これらの更新に巻き添えで描き直されるため明示的な無効化はしない（実機で対照と差が出なかった）。ローダーの差し替えだけでは既に書き込んだ文字列が残るため、作り直す対象はこの 1 か所に集約してある（#1667 / #1675）。**シェルの表示名（デスクトップ・ごみ箱・ネットワーク）は対象外**——OS の表示言語に従うのが正しい |
| 自然順ソート | 実行時フラグ（プロセス共通）は無条件に更新し、**その窓の反映済みの値**（`UIState.applied_view`。窓を作った時点のフラグで初期化）と異なるときだけ、全ペイン・全タブの一覧とツリーへ `set_natural_sort` を適用して `roles_updater` を再 seed（名前の照合キーを全件作り直すため、差があるときに限る）。差をフラグと取らないのは、全窓へ配られる通知で 1 窓目がフラグを立て替えると 2 窓目以降が「変化なし」と判定して反映しなくなるため（#2384） |
| 常時オートフィット | 自然順と同じ形で、フラグは無条件に更新し、その窓の反映済みの値と異なるときだけ全タブへ反映する（on: `request_auto_fit`、off: 解決済みの保存幅の引き直し, #1829 / #2384） |
| 列の自動非表示 | フラグを無条件に更新し、全タブの一覧へ列構成の再計算（`refresh_column_layout`）を毎回要求する（`apply_auto_hide_columns`, #1422）。再計算は軽いので差分判定は挟まない——フラグとの差分で止めると 2 窓目以降へ届かない |
| 即時フィルター中の「上へ」 | `filter.clear_on_go_up` を `UIComponents` のキャッシュへ写す（#1442）。「上へ」の打鍵ごとに `ConfigRepository::load` を通さないためのもので、次の「上へ」から効く |
| 常駐運用（`[resident]`） | `resident::apply` を呼び、トレイアイコンの表示 / 非表示・`RegisterHotKey` の登録 / 解除を**差分だけ**反映する（冪等。全窓へ配られるので窓の数だけ呼ばれる）。失敗は primary の窓だけがトーストにする |
| Google ネイティブ形式の書き出し形式 | `set_google_export_formats` でセルの中身を入れ替えるだけ（生きている FS インスタンスは同じセルを見ているので作り直さない。#1885） |
| Everything の利用 | `set_everything_search_enabled` でスイッチの中身を入れ替える（タブごとのレジストリは同じハンドルを見ているので組み直さない。#651） |
| 並列実行（`parallel_transfers`） | `JobManager::set_parallel_transfers`。旗は投入時に読まれるので、以後の投入から効く（#1475） |
| ネットワーク到達性プローブの予算 | `network_reachability::set_timeout_ms`。列挙のたびに読まれるので、以後のナビゲーションから効く（#1376） |
| 自動更新（`[watch]`） | `watch.apply_config` が変化を返したときだけ `DirWatcherController::reapply_watch_policy` で監視を張り直す（デバウンス窓・除外・閾値は監視スレッドの生成・装着時にしか読まれないため。一時停止はセッション状態なので触らない。#1375） |
| プレビューの自動読み込みの除外 | `PreviewController::apply_config`。変わったときは映しているものを新しい除外で出し直す（#1471） |
| 常時非表示パターン（`[filter] hide_patterns`） | `global_hide.apply_config` が変化を返したときだけ全ペインを再列挙し、現在フォルダーのツリーノードを取り直す。一時解除はセッション状態なので触らない（#1457） |
| アイコン設定（`[icons]`） | `RolesController::apply_icon_tuning` が変化を返したときだけツリーのルートを再構築し、全ペインのロールを引き直す（#1374） |
| migemo 辞書 | `migemo.apply_config`。辞書が変わっていなければ読み直さない（#864） |
| インクリメンタルサーチの一致方式（`match_mode`） | `search_state.set_match_mode` で照合器を組み直し、検索中ならハイライトも新しい照合器へ差し替える（`SearchController::sync_highlight`。#1469） |
| ツールバー / フォルダーバー / ステータスバーの表示 | `show_toolbar` / `show_folder_bar` / `show_status_bar` を写して `LayoutController::apply_bar_visibility`（Mica の延長量とトーストの下端余白まで追随させる。#1505）。続けてレイアウトを再計算する |
| Google Drive / Box の BYO 資格情報 | `apply_byo_credentials` が `config.toml` の `client_id` と DPAPI ストアの `client_secret` を読み直し、実行中の `AuthService` を差し替える。資格情報が実際に変わったときだけ、旧 client に紐づくセッション・タイマー・トークンを破棄して再ログインを促す（#792） |
| ジャンプリストの「最近」 | `config.jump_list_recent_enabled()` を写して `JumpListController::refresh`（#799） |
| 全パネルへの通知 | 最後に `PanelHost::refresh_settings` を呼ぶ |

> クラウドの差分判定は、統合スキームレジストリのクラウド記述子（`navigator::cloud_services()`）を
> 反復し、各サービスのツリールートが現在表示されているかと `config` 上の有効/無効を突き合わせる。
> サービスを増やしてもこの判定コードは変わらない。

設定の読み込み（[3.4](#34-設定の書き出しと読み込み)）は `AppMessage::SettingsImported` という
別のメッセージで、上の反映の**前に**メモリ側のホルダーを作り直す
（`LayoutController::reload_from_config`）。

| ホルダー | 読み直す理由 |
| --- | --- |
| `HistoryManager` | `save_config` が `to_config()` の結果で `history` を上書きする |
| `RegisteredFolderManager` | 同じく `to_vec()` の結果で `registered_folders` を上書きする |
| `PinnedFolderManager` | 同じく `to_vec()` の結果で `pinned_folders` を上書きする |
| `TagManager` | タグを 1 つ付け外しするだけで `tags.toml` 全体を書き直す |

**`save_config` がメモリ側の値で書き戻すものは、読み込み側で読み直す。** 対応が崩れると
「読み込んだのに、終了したら元に戻っていた」という形で静かに壊れるので、両者は
`layout_controller.rs` の隣り合った関数として置き、`import_then_save_config_keeps_imported_values`
が対応を縛る。ウィンドウ位置・タブ・ペイン構成は意図的に読み直さない（今開いている窓の状態で
あって、実行中のウィンドウを設定ファイルへ合わせにいくのは読み込みの仕事ではない）。

読み込みではツリーを無条件に組み直す。上のクラウド差分判定と違い、登録フォルダーとピン留めの
セクションこそが最も変わるため。キーバインド・ジェスチャ・ダブルクリック・インクリメンタルサーチの
起動修飾は、ツリー再構築とは別に `binding::reload_from_config` が実効値を差し替えるので、
読み込みの直後から反映される（#1409）。

テーマ反映の詳細なステップ（ダークタイトルバー・フォント再生成・各コントロールへの配色適用）は
[テーマ仕様](../ui/theme.md) を参照。

---

## 5. テスト

- **シリアライズ往復**: `src/domain/config.rs` の `#[cfg(test)]` ブロックで、`AppConfig` と
  各サブ構造体が TOML を往復できることを検証する。`box` セクション名の rename・`client_secret` を
  書き出さないこと・`pinned_folders` の旧形式読み込みなど、serde 属性に依存する挙動も含む。
- **ビュー設定の解決規則**: 同ブロックで `resolved_*` / `set_folder_*` / `apply_view_properties_to`
  の階層フォールバック（フォルダー個別 → グローバル既定、`column_widths` は列単位オーバーレイ）と
  部分 upsert が他フィールドを壊さないことを検証する。
- **読み書きと回帰**: `src/infrastructure/config_repository.rs` の `#[cfg(test)]` ブロックで、
  save/load の往復、存在しないファイル・不正な TOML でのデフォルト継続、旧バージョン固定 TOML の
  読み込み（migration 回帰）、`registered_folders` がインライン配列で書き出されること
  （旧テーブル配列形式も読めること）を検証する。

CI は `windows-latest` で動作するが、これらのテストは Win32 API に依存しないため
すべてのプラットフォームで実行可能である。

---

## 6. 認証情報の登録（初期セットアップ）

クラウドストレージ（SharePoint / OneDrive / Google Drive / Dropbox / Box / pCloud）を使うには、各サービスの
OAuth クライアント情報（`client_id` など）を `config.toml` に設定する。リポジトリには
プレースホルダのみの **`config.toml.example`** を同梱しており、これをコピーして使う。

```powershell
# nextfiler.exe と同じディレクトリで
Copy-Item config.toml.example config.toml
```

`config.toml.example` の `client_id` 行はすべて**コメントアウト済みの例**になっている。
そのままコピーすると、SharePoint / OneDrive は NextFiler 既定の `client_id` で動作し、
Google Drive・Box・Dropbox は未構成（要登録）の状態になる。独自アプリを使うサービスだけ、対応する行の
コメントを外して実値に置き換える。プレースホルダ文字列（`YOUR_...`）を有効化したままにすると、
それが実際の `client_id` として送られてログインに失敗するため注意する。

`client_id` は公開識別子のため `config.toml` に平文で保持する。一方、`client_secret`・
特定テナントの `tenant_id`（GUID）・個人の URL 履歴は配布物に含めない（[1.1](#11-appconfig) /
[認証 / OAuth 仕様](../auth/oauth.md) の方針）。`config.toml` 自体は `.gitignore` 済み。

なお、クラウドサービスは `client_id` を設定しても**既定では左ペインに表示されない**。
利用するサービスの `enabled = true` を設定するか、設定ダイアログの「ネットワーク」＞「サービス」で
チェックを入れる（[1.2](#12-サブ構造体) / [3.2](#32-各パネルの責務)）。

### 6.1 Microsoft（SharePoint / OneDrive for Business）

Azure ポータルでアプリ（**パブリッククライアント**）を登録し、`client_id` を取得する。

1. [Azure ポータル](https://portal.azure.com/) → **Microsoft Entra ID（旧 Azure AD）→ アプリの登録 →
   新規登録**。
2. 「サポートされているアカウントの種類」で**任意の組織ディレクトリ＋個人の Microsoft アカウント**
   （マルチテナント）を選ぶと、`tenant_id` を `common` のまま運用できる。
3. **リダイレクト URI** はプラットフォーム「**モバイルアプリケーションとデスクトップアプリケーション**」を
   追加し、ループバック `http://localhost`（任意ポートのループバックを許可）を登録する。NextFiler は
   認証時に動的ポートで `http://localhost:{port}` を待ち受ける。
4. 「認証」で**パブリッククライアントフロー（モバイルおよびデスクトップ）を許可**を有効にする
   （クライアントシークレットは作らない）。
5. 「概要」に表示される**アプリケーション (クライアント) ID** を、`config.toml` の `[sharepoint].client_id`
   と `[onedrive].client_id` に設定する。
6. 特定テナントへ固定したい場合のみ `[sharepoint].tenant_id` に GUID／ドメインを指定する。未設定・空なら
   `common` で動作する。OneDrive for Business は `[sharepoint]` と同じ AuthService を共有するため、
   tenant は `[sharepoint].tenant_id` で決まる（[OAuth 仕様](../auth/oauth.md#tenant_id-の解決と配布既定)）。

> `client_id` 未設定時は NextFiler 既定のパブリッククライアントが使われるため、まず試すだけなら
> 設定なしでも動作する。独自アプリを使う場合のみ上記を登録する。

### 6.2 Google Drive

GCP プロジェクトで「デスクトップアプリ」型 OAuth クライアントを発行し、`client_id` /
`client_secret` を登録する（Bring-your-own credentials）。手順の詳細は
[Google Drive 仕様 §3.0](../filesystem/google_drive.md#30-認証情報の登録bring-your-own-credentials) を参照。

- `client_id` は `config.toml` の `[google_drive].client_id` に設定する。
- `client_secret` は **`config.toml` に書かない**。設定ダイアログ →「ネットワーク」＞「Google Drive」から
  入力すると DPAPI で暗号化したファイルに保存される。

### 6.3 Dropbox

[Dropbox App Console](https://www.dropbox.com/developers/apps) でアプリを作成し、**App key** を取得する。
PKCE フローのため **App secret は不要**。手順の詳細は
[Dropbox 仕様 §3.3](../filesystem/dropbox.md#33-oauth-フローpkce) を参照。

- App key を `config.toml` の `[dropbox].client_id` に設定する（設定一覧の `dropbox.client_id` でもよい。
  反映は再起動後）。未設定・空文字 `""`・空白のみなら未構成で、ログインを始めずに登録を促す案内を出す
  （NextFiler は Dropbox 用の app key を同梱しない。#2821）。
- リダイレクト URI として `http://localhost:48484` を登録する（Dropbox は完全一致が必要なため固定ポート）。

### 6.4 Box

[Box Developer Console](https://app.box.com/developers/console) で**カスタムアプリ**を作成し、認証方式に
**ユーザー認証（OAuth 2.0）** を選んで `client_id` / `client_secret` を取得する。Box の OAuth 2.0 は confidential client
（token 交換に `client_secret` が必須）で PKCE 非対応のため、Google Drive と同じ
Bring-your-own credentials 方式を採る。手順の詳細は
[Box 仕様 §3.0](../filesystem/box.md#30-認証情報の登録bring-your-own-credentials) を参照。

- `client_id` は `config.toml` の `[box].client_id` に設定する。
- `client_secret` は **`config.toml` に書かない**。設定ダイアログ →「ネットワーク」＞「Box」から入力すると
  DPAPI で暗号化したファイルに保存される。
- リダイレクト URI として `http://localhost:48485` を登録する（Box はポートを含む完全一致で照合するため
  固定ポート）。

---

## 7. 関連ドキュメント

- [Config Migration ガイド](../../development/config_migration.md) — スキーマバージョニングと移行手順
- [登録フォルダー仕様](registered_folders.md) — ブックマークのデータモデルと UI
- [キーボード操作仕様](keyboard.md) — 既定のキー割当と `[keybindings]` によるカスタマイズ
- [テーマ仕様](../ui/theme.md) — テーマ／フォント／言語の即時反映フロー
- [認証 / OAuth 仕様](../auth/oauth.md) — クラウドストレージの認証とトークン保存
- [非同期メッセージフロー](../../architecture/async_message_flow.md) — `AppMessage` バリアント一覧
