use crate::domain::archive_format::{ArchiveFormat, CompressionLevel};
use crate::domain::auth::REDACTED;
use crate::domain::named_presets::NamedPreset;
use crate::domain::virtual_path::{location_match_key, same_location};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

pub mod key_value;
pub mod runnable;
pub mod sign_in_apps;

/// The current version number of the settings schema.
///
/// Every time the schema is changed destructively (renaming a key, changing a type, retiring a
/// field, and so on), increment this value and add the matching migration to
/// `infrastructure::config_migration::MIGRATIONS`.
///
/// A settings file without a version field is treated as v0 (the schema before version numbers
/// were introduced).
///
/// Conversely, **a change that only loosens reading needs no migration**. For example, adding
/// `#[serde(default)]` to a required field (#1289) changes neither the key name nor the type, and
/// does not change how values that are already written are read (a missing key just becomes the
/// default instead of a failure), so the version is left as it is.
pub const CURRENT_CONFIG_VERSION: u32 = 2;

pub trait ConfigStore: Send + Sync {
    fn load(&self) -> AppConfig;
    fn save(&self, config: &AppConfig) -> Result<(), Box<dyn std::error::Error>>;
}

/// The kind of failure when the settings file could not be read and the **whole** settings fell
/// back to the default (#1290).
///
/// [`ConfigStore::load`] swallows the failure and returns `AppConfig::default()` so as not to
/// block startup. Left that quiet, the user sees only "I wrote it but it has no effect", which
/// cannot be told apart from an implementation bug (it actually made finding the cause of #1289
/// a detour). So only once, at startup, the failure is received through
/// `ConfigRepository::load_reporting` and announced with a toast.
///
/// The remaining calls that go through `load` (including the hot path that runs every time the
/// selection moves) ignore the failure as before. The notification is shown once at startup, not
/// on every reload.
///
/// The details of a failure (the original text such as `missing field ...`) do not fit the width
/// of a toast, so only the kind is held and the details stay in the warn log as before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigLoadFailure {
    /// The file exists but could not be read (permissions, a lock, an I/O error).
    Read,
    /// It could not be parsed as TOML (the syntax is broken).
    Parse,
    /// It was read as TOML but could not be converted to `AppConfig` (a key's type does not fit,
    /// for example).
    Deserialize,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct RegisteredFolder {
    pub path: String,
    pub label: Option<String>,
    /// #1359: In the cascading destination menus (copy-to-folder-menu / move-to-folder-menu),
    /// expands what is under this folder as hierarchical submenus. The default is false, and when
    /// it is false the key is omitted on save (so the look of existing settings files does not
    /// change).
    #[serde(default, skip_serializing_if = "is_false")]
    pub cascade: bool,
    /// #1461: An alias for opening it with `/name`. When None, the key is omitted on save.
    /// The spelling rules and the handling of duplicates are in `application::location_alias` /
    /// `RegisteredFolderManager::set_alias`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl RegisteredFolder {
    pub fn new(path: String) -> Self {
        Self {
            path,
            label: None,
            cascade: false,
            alias: None,
        }
    }

    /// Returns the string used for UI display. When label is None, the last component of the path
    /// is used. A segment of an https:// URL is returned percent-decoded. Other paths are not
    /// converted.
    pub fn display_label(&self) -> String {
        if let Some(label) = &self.label {
            return label.clone();
        }
        let seg = self
            .path
            .rsplit(['\\', '/'])
            .find(|s| !s.is_empty())
            .unwrap_or(&self.path);
        // In the scheme:// forms (https / file / archive) the segments are percent-encoded, so
        // they are decoded. Native paths (C:\...) are not decoded (so as not to change a % in
        // the name of a directory that really exists).
        if self.path.starts_with("https://")
            || self.path.starts_with("file://")
            || self.path.starts_with("archive://")
        {
            urlencoding::decode(seg)
                .map(|s| s.into_owned())
                .unwrap_or_else(|_| seg.to_string())
        } else {
            seg.to_string()
        }
    }
}

/// View settings per folder and as a global default (equivalent to Dolphin's `ViewProperties`,
/// #478).
///
/// Every field is an `Option`, and an unspecified one is left to the fallback above it (per
/// folder → global default → hard-coded default). This expresses, in one schema and as a
/// hierarchy, per-folder settings such as "large icons for Pictures, details for Documents" and
/// the overall default values.
///
/// What this Issue (#478) actually reads and writes is only the sort (`sort_role` /
/// `sort_descending`). The remaining fields are defined as containers, and later Issues wire
/// them into the same save route: `view_mode` → #535, `column_widths` → #834, `show_hidden` →
/// #835, `visible_columns` → #836.
///
/// `sort_role` is converted to and from the application layer's `SortRole` as a string (the
/// domain layer does not depend on application, so it is held as a string rather than an enum,
/// and `SortRole::as_config_str` / `SortRole::from_config_str` do the conversion).
/// The value put into `ViewProperties.group_role` for "explicitly do not group" (#880).
///
/// This field has three states: no key (= fall back to the level above) / this value (= decided
/// not to group) / a role name (= group by that criterion). If it were implemented by removing
/// the key, a per-folder reset would stop working when the global default groups.
///
/// `SortRole::from_config_str` returns `None` for this value as unknown, so the resolving side
/// passes it straight through and ends up with "no grouping".
pub const GROUP_ROLE_NONE: &str = "none";

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct ViewProperties {
    /// The view mode ("details" / "grid", etc.). To be used by #535 in the future.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_mode: Option<String>,
    /// The sort criterion ("name" / "size" / "modified" / "created" / "type" / the metadata
    /// columns of #1385: "date_taken" / "dimensions" / "title" / "artist" / "album" / "pages").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort_role: Option<String>,
    /// Whether the sort is descending.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort_descending: Option<bool>,
    /// Secondary sort keys (multi-level sort, #1462). Each element is `"<role>:asc"` /
    /// `"<role>:desc"` (`<role>` is in the same string space as `sort_role`). They follow the
    /// primary key in priority order. It is resolved as a pair with `sort_role` (taken from the
    /// same level), so no key = no secondary keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort_then: Option<Vec<String>>,
    /// Whether to show hidden files. To be used by #835 in the future.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_hidden: Option<bool>,
    /// The columns to show. To be used by #836 in the future.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible_columns: Option<Vec<String>>,
    /// Column name → width (px). To be used by #834 in the future. A BTreeMap keeps the key order
    /// stable and keeps the TOML diff small.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column_widths: Option<BTreeMap<String, i32>>,
    /// The icon size step of the grid view ("medium" / "large" / "extra-large"). Used by #883.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_size: Option<String>,
    /// The criterion of the grouped view ("name" / "size" / "modified" / "created" / "type").
    /// Used by #880. Metadata criteria (#1385) cannot be grouped by, and resolution falls back to
    /// "no grouping".
    ///
    /// It uses the same string space as `sort_role` (`SortRole::as_config_str`). No key = do not
    /// group, which is the default. The collapsed state is not saved (reopening the list expands
    /// everything).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_role: Option<String>,
}

/// Reads `pinned_folders` from either a string array (current) or an array of `{path=...}`
/// tables (old format). The old format has its `path` taken out and is absorbed into a string
/// array (#657).
fn deserialize_pinned_folders<'de, D>(deserializer: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Entry {
        Str(String),
        Table { path: String },
    }
    let entries: Option<Vec<Entry>> = Option::deserialize(deserializer)?;
    Ok(entries.map(|list| {
        list.into_iter()
            .map(|e| match e {
                Entry::Str(s) => s,
                Entry::Table { path } => path,
            })
            .collect()
    }))
}

/// Reads `registered_folders` and discards **only the entries that have no `path` (or only
/// whitespace)** (#1289). The other entries and the settings file as a whole are kept as they are.
///
/// `path` means nothing without a value (identifying a bookmark and toggling it off compare
/// `path` for equality), so making it an empty string with `#[serde(default)]` would put "an
/// empty row that goes nowhere" in the bookmark list. Yet leaving it a required field would mean
/// that one mistyped entry makes [`ConfigRepository::load`] **throw away the whole settings
/// file** and fall back to the default. So "discard only that entry" is chosen (the same policy
/// as `FileColorConfig`'s "an item that cannot be interpreted loses only that one row").
///
/// [`ConfigRepository::load`]: crate::infrastructure::config_repository::ConfigRepository
fn deserialize_registered_folders<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<RegisteredFolder>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    struct Entry {
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        cascade: bool,
        #[serde(default)]
        alias: Option<String>,
    }
    let entries: Option<Vec<Entry>> = Option::deserialize(deserializer)?;
    Ok(entries.map(|list| {
        list.into_iter()
            .filter_map(|entry| {
                let path = entry.path?;
                if path.trim().is_empty() {
                    return None;
                }
                Some(RegisteredFolder {
                    path,
                    label: entry.label,
                    cascade: entry.cascade,
                    alias: entry.alias,
                })
            })
            .collect()
    }))
}

/// One tab color / custom name (#1437). `path` is the canonical URL string from
/// `VirtualPath::to_canonical_url()`, and the same `color` / `label` apply to every tab that
/// opens the same `path`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct TabDecorationEntry {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Reads `tab_decorations` and discards only **entries that have no `path` (or only whitespace)**
/// and **entries that have neither `color` nor `label`** (= meaningless as a decoration) (the
/// same policy as #1289; see [`deserialize_registered_folders`]). The other entries and the
/// settings file as a whole are kept as they are. The validity of the color string itself is not
/// checked here (the reading side, `TabDecorationManager::load_state`, drops an unknown color to
/// `None`).
fn deserialize_tab_decorations<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<TabDecorationEntry>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    struct Entry {
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        label: Option<String>,
    }
    let entries: Option<Vec<Entry>> = Option::deserialize(deserializer)?;
    Ok(entries.map(|list| {
        list.into_iter()
            .filter_map(|entry| {
                let path = entry.path?;
                if path.trim().is_empty() {
                    return None;
                }
                if entry.color.is_none() && entry.label.is_none() {
                    return None;
                }
                Some(TabDecorationEntry {
                    path,
                    color: entry.color,
                    label: entry.label,
                })
            })
            .collect()
    }))
}

/// The settings of the whole application (the top level of `config.toml`).
///
/// # A missing field does not drag the whole down (#1289)
///
/// `#[serde(default)]` is put on the whole struct, so that **a key that is not written makes only
/// that field take the value of [`AppConfig::default`]**. Without it, a settings file lacking
/// even one required field fails to deserialize, and [`ConfigRepository::load`] **throws away
/// the whole settings file** and returns to the default (to the user this looks like an
/// implementation bug: "none of the settings I wrote take effect"). The same care that holds
/// `last_compress_format` / `new_tab_location` as strings rather than enums is applied here to
/// whether a field is present.
///
/// It is a **container attribute** rather than a per-field one so that the same breakage does not
/// recur when a non-`Option` field is added later (a fix per entry point leaks every time an
/// entry point is added). For the same reason it is also attached individually to the nested
/// sections ([`WindowConfig`] / [`HistoryConfig`] / [`ThemeConfig`]).
///
/// Note that the whole-file fallback remains only when the file is "broken as TOML" or "the types
/// do not fit".
///
/// [`ConfigRepository::load`]: crate::infrastructure::config_repository::ConfigRepository
#[derive(Default, Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct AppConfig {
    /// The version number of the settings schema.
    ///
    /// When reading from a file, a missing one is treated as 0 (the schema before version was
    /// introduced), and migrations are applied one after another up to
    /// `CURRENT_CONFIG_VERSION`. On save, `CURRENT_CONFIG_VERSION` is always written.
    #[serde(default)]
    pub version: u32,
    /// Window position, size and pane layout. Even a settings file without the `[window]` section
    /// makes only this field take the default (the `#[serde(default)]` on the whole struct
    /// applies).
    pub window: WindowConfig,
    pub language: Option<String>,
    pub theme: Option<ThemeConfig>,
    pub history: Option<HistoryConfig>,
    pub sharepoint: Option<SharePointConfig>,
    pub onedrive: Option<OneDriveConfig>,
    pub google_drive: Option<GoogleDriveConfig>,
    pub dropbox: Option<DropboxConfig>,
    /// Box's OAuth client information. `box` is a Rust reserved word, so the field is named
    /// `box_storage` and renamed by serde so that the TOML section name is `[box]`.
    #[serde(rename = "box")]
    pub box_storage: Option<BoxConfig>,
    /// pCloud settings (#2534). It holds no credentials (the embedded public client_id and the
    /// token flow).
    pub pcloud: Option<PCloudConfig>,
    /// The list of bookmarks (`registered_folders`).
    ///
    /// An entry without `path` has **only that entry** discarded on load (see
    /// [`deserialize_registered_folders`]).
    #[serde(default, deserialize_with = "deserialize_registered_folders")]
    pub registered_folders: Option<Vec<RegisteredFolder>>,
    /// The list of pins in the left pane's "Pinned" section (#657). It is managed separately and
    /// independently of `registered_folders` (the bookmark feature), and is not linked to
    /// Explorer's Quick access either. It keeps paths as `VirtualPath` canonical URL strings, so
    /// cloud paths (`gdrive://` etc.) can be pinned too.
    ///
    /// `None` (the key is absent) means "never initialized", and the default set
    /// (Desktop / Downloads / Documents) is seeded on first launch. `Some([])` (an empty list)
    /// means the user removed every pin, and it is not seeded again (to tell the two apart,
    /// `Some([])` is written out on save even when empty).
    ///
    /// A pin has no label (the display name is resolved from the path), so unlike the
    /// `[[registered_folders]]` table array of `registered_folders`, it is saved as a single
    /// string array, `pinned_folders = ["...", "..."]`.
    ///
    /// Loading also accepts the old format (a `{path=...}` table array under
    /// `[[pinned_folders]]`) and absorbs it into a string array by taking out `path` (backward
    /// compatibility, because the format was changed during development).
    #[serde(default, deserialize_with = "deserialize_pinned_folders")]
    pub pinned_folders: Option<Vec<String>>,
    /// View settings per folder (#478). Keyed by the `VirtualPath` canonical URL
    /// (`to_canonical_url()`), it holds the sort etc. last used in that folder. A folder that is
    /// not registered falls back to [`view_defaults`](Self::view_defaults) → the hard-coded
    /// default. `None` (the key is absent) means nothing has been saved yet.
    ///
    /// In TOML it becomes a table keyed by a quoted path string (`sort_role` etc. under
    /// `[folder_views."file:///C:/..."]`). `#[serde(flatten)]` is not used, because
    /// `toml::Value::try_into` (the route of `ConfigRepository::load`) drops fields with it;
    /// instead it is held as `BTreeMap<String, ViewProperties>`, "key → nested table" (the
    /// BTreeMap keeps the key order stable and the TOML diff small).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_views: Option<BTreeMap<String, ViewProperties>>,
    /// The global default of the view settings (#478). The first-level fallback that resolves
    /// the items the per-folder setting ([`folder_views`](Self::folder_views)) leaves
    /// unspecified. If it is unspecified here too, the hard-coded default (sort by Name
    /// ascending) is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_defaults: Option<ViewProperties>,
    /// Key binding customization (#41). A map of `"chord" = "command name"` that overrides the
    /// default key bindings (the default table and the apply logic live in the presentation
    /// layer's `keyboard::binding`).
    ///
    /// A key (the TOML key) is a chord string such as `"K"` / `"Ctrl+K"` / `"Ctrl+Insert"` /
    /// `"Delete"`, and the value is a command name (e.g. `"new_folder"` / `"delete"` /
    /// `"tree_info"`). An entry whose value is an empty string disables that chord.
    ///
    /// A chord that is not listed stays at its default. Writing a **flat value** redefines that
    /// chord in every focus context (the scope is derived from the command name). To write per
    /// context, use the `[keybindings.list]` / `[keybindings.tree]` subtables
    /// ([`KeybindingEntry::Section`]). A section's chords replace **only that context** and are
    /// layered on top of the flat values (if both touch the same chord, the section wins).
    /// A binding to an invalid command name, an unparseable chord, or a reserved key (`/`
    /// `:` `S` without `Ctrl` (including with `Shift` / `Alt`), the launch modifier of
    /// incremental search plus a letter (by default `Shift`+letter / `Ctrl+Shift`+letter),
    /// `Ctrl+Alt`+letter, `Enter`/`Esc`/`Tab`/`Backspace` regardless of modifiers,
    /// `Alt+F4`/`Alt+Space`) is skipped with a `log::warn!` at startup and falls back to the
    /// default. The canonical source is
    /// [`parse::is_reserved`](crate::presentation::keyboard::binding::parse::is_reserved)
    /// (`F5` was removed from the reserved set in #1044, `F11` in #1531, and a bare
    /// `PageUp`/`PageDown` in #1575).
    ///
    /// The keys of the pass-through set (arrows, `PageUp`/`PageDown`, `F10`) are not reserved, but
    /// they take effect **only when the chord exactly as written is pressed** (no modifier
    /// fallback and no crossing of focus; #1575).
    ///
    /// As with `folder_views`, `#[serde(flatten)]` is not used (because `toml::Value::try_into`
    /// drops fields with it); it is held as `BTreeMap<String, KeybindingEntry>`, "chord → command
    /// name, or section name → (chord → command name)".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keybindings: Option<BTreeMap<String, KeybindingEntry>>,
    /// The keyboard layout that selects the default key bindings (#1529). Saved as the string of
    /// [`KeyboardLayout::as_config_value`] (`"jis"` / `"us"`).
    ///
    /// When `None`, the actual keyboard layout is detected on first launch and saved in this
    /// field (the same shape as [`zip_filename_encoding`](Self::zip_filename_encoding)).
    /// Afterwards the saved value is followed, and it is not rewritten on its own even if the
    /// keyboard is swapped. An explicit `[keybindings]` setting is layered on top of this. An
    /// unknown value is treated as JIS ([`KeyboardLayout::from_config_value`]). It is held as a
    /// string rather than an enum so that a single misspelling does not fail the deserialization
    /// of the whole `AppConfig` (#1446).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyboard_layout: Option<String>,
    /// The Windows code page number used to decode ZIP entry names.
    ///
    /// The ZIP specification does not define the file name encoding when the UTF-8 flag is not
    /// set, so it depends on the locale of the OS that created it (CP932 on Japanese Windows,
    /// CP1252 on English Windows, and so on). Referring to the viewer's runtime environment
    /// (`CP_ACP`) every time would make it implicitly depend on the locale, so it is held
    /// explicitly as a setting.
    ///
    /// When `None`, the system's ANSI code page is obtained on first launch and saved in this
    /// field. Examples: 932 (CP932/Shift-JIS), 437 (CP437), 1252 (Windows-1252), 65001 (UTF-8).
    pub zip_filename_encoding: Option<u32>,
    /// The archive format last chosen in the compress command (#866). Saved as the string of
    /// [`ArchiveFormat::config_key`] (`"zip"` / `"7z"` / `"tar.gz"` …). `None` and an unknown
    /// value are treated as the default (ZIP).
    ///
    /// The enum is not stored directly because a single unknown value would fail the
    /// deserialization of the whole `AppConfig` and `ConfigRepository::load` would **return the
    /// settings entirely to the default** (the same reason as `new_tab_location`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_compress_format: Option<String>,
    /// The compression level last chosen in the compress command (#1454). Saved as the string of
    /// [`CompressionLevel::config_key`] (`"store"` / `"normal"` / `"best"` …). `None` and an
    /// unknown value are treated as the default (normal).
    ///
    /// The reason it is held as a string is the same as for `last_compress_format`. It holds
    /// **just one value rather than remembering it paired with the format** — "I want it done
    /// fast" and "I want it small" depend on the purpose at that moment, not on the format, so
    /// remembering a separate value per format would make the choice on the next open
    /// unpredictable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_compress_level: Option<String>,
    /// Whether the box was checked last time in the extract command — "if the contents of the
    /// archive are only a single folder, do not create that level" (#1364). `None` is the default
    /// (= create it = the previous behavior).
    ///
    /// What is remembered is **the value the user chose in the dialog**, handled the same way as
    /// `last_compress_format`. Whether an archive can be stripped is decided by the side that
    /// opened the archive, so only the intent goes in here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_extract_skip_single_root: Option<bool>,
    /// Whether the box was checked last time in new folder creation — "open this folder after
    /// creating it" (#1483). `None` is the default (= do not open = the previous behavior).
    ///
    /// What is remembered is **the value the user chose in the dialog**, handled the same way as
    /// `last_extract_skip_single_root`. A one-off check would not shorten the flow of "create it
    /// and start working in it right away" by a single step, so this row is placed on the
    /// remembering side. It is not shown in the settings dialog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_create_dir_enter_created: Option<bool>,
    /// Named presets for batch rename (#1452). An array of `[[batch_rename_presets]]`, and
    /// **the order is the order of the dialog's drop-down** (= the order they were saved).
    ///
    /// An old config without the section is treated as "0 registered" (the drop-down is just
    /// empty). It is not shown in the settings dialog and is updated only when saved or deleted
    /// in the batch rename dialog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_rename_presets: Option<Vec<BatchRenamePresetConfig>>,
    /// Named presets for pattern marks (#1487). An array of `[[mark_pattern_presets]]`, and
    /// **the order is the order of the "Mark by preset" popup**.
    ///
    /// An old config without the section is treated as "0 registered" (the drop-down is just
    /// empty). It is updated only when saved or deleted under "Pattern mark" in the settings
    /// dialog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark_pattern_presets: Option<Vec<MarkPatternPresetConfig>>,
    /// Named presets for saveable filters (#1451). An array of `[[saved_filters]]`, and
    /// **the order is the order of the list in the settings panel** (= the save order).
    ///
    /// An old config without the section is treated as "0 registered". It is updated only when
    /// saved or deleted under "Saved filters" in the settings dialog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_filters: Option<Vec<SavedFilterConfig>>,
    /// The update check at startup (#803). An old config without the section is treated as the
    /// default (enabled, never checked).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_check: Option<UpdateCheckConfig>,
    /// Resident operation (#1441). An old config without the section is treated as the default
    /// (no tray minimizing, no hotkey).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resident: Option<ResidentConfig>,
    /// The taskbar jump list (#799). An old config without the section is treated as the default
    /// (shows "Recent").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jump_list: Option<JumpListConfig>,
    /// Registration of the view-only app (viewer) (#855). An old config without the section is
    /// treated as "not registered" (`V` tells the user with a toast and does nothing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer: Option<ViewerConfig>,
    /// The explicit editor for `E` (edit) and how multiple selection is handled (#1490). An old
    /// config without the section is treated as "no explicit editor, the one row under the
    /// cursor" (= the behavior up to #1886).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor: Option<EditorConfig>,
    /// The external diff tool used by "Compare with diff tool" (#1382). An old config without the
    /// section is treated as "no explicit tool" (WinMerge is used if it is found).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<DiffConfig>,
    /// Dispatch by extension for the app that `X` / Enter opens (#1358). An array of
    /// `[[open_rules]]`, and **the order is the evaluation order** (the first row that matches
    /// from the top launches).
    ///
    /// An old config without the key behaves as before #1358: "no dispatch" = every item is
    /// opened by the Windows association. When no row matches, it falls to the same route, so
    /// **this table does not replace the association; it is only laid on top of it**.
    ///
    /// It is a top-level array because, unlike [`ViewerConfig`], it has no fallback "single app
    /// to open with". What it falls back to is the OS, not a setting, so no container to wrap it
    /// is needed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_rules: Option<Vec<LaunchRuleConfig>>,
    /// Registration of user-defined external commands (launcher) (#867). An array of
    /// `[[user_commands]]`, and **the order is the launcher's order** (the user reorders it in
    /// the settings dialog).
    ///
    /// An old config without the section is treated as "0 registered" (`Ctrl+U` tells the user
    /// with a toast and does nothing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_commands: Option<Vec<UserCommandConfig>>,
    /// Settings that apply to all user-defined external commands as a whole (#1345). An old
    /// config without the section is treated as the default.
    ///
    /// **It is a section separate from the array of registrations (`user_commands`).**
    /// `[[user_commands]]` is an array, so there is no place to put a value that applies to the
    /// whole regardless of the registrations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_command: Option<UserCommandOptionsConfig>,
    /// Color coding by extension (#865). An old config without the section is treated as the
    /// default (colored with the built-in palette, hidden files dimmed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_colors: Option<FileColorConfig>,
    /// Item state overlays (#479). An old config without the section is treated as the default
    /// (enabled).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlays: Option<OverlayConfig>,
    /// File tags (#641 / #1317). An old config without the section is treated as the default
    /// (enabled).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<TagConfig>,
    /// Incremental search with migemo support (#864). An old config without the section is
    /// treated as "no dictionary set" (the ASCII prefix match as before).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migemo: Option<MigemoConfig>,
    /// The launch modifier keys of incremental search (#1380). An old config without the section
    /// is treated as the default (forward `Ctrl` / backward `Ctrl+Shift`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incremental_search: Option<IncrementalSearchConfig>,
    /// Execution of `search://` (#651). An old config without the section is treated as the
    /// default (use Everything).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<SearchConfig>,
    /// How panes are shown (#1429). An old config without the section is treated as the default
    /// (no dimming).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panes: Option<PaneConfig>,
    /// Common sort settings (#1357). An old config without the section is treated as the default
    /// (natural order on).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<SortConfig>,
    /// Common settings for the columns of the details view (#1829). An old config without the
    /// section is treated as the default (no constant autofit = use the saved column widths as
    /// before).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub columns: Option<ColumnsConfig>,
    /// Common settings for the instant filter (#1442). An old config without the section is
    /// treated as the default ("Up" does not clear the filter = moves to the parent immediately
    /// as before).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<FilterConfig>,
    /// Default behavior of navigation by mouse and cursor (#1506). An old config without the
    /// section is treated as the default (a double-click on the blank area does not navigate =
    /// as before).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub navigation: Option<NavigationConfig>,
    /// Mouse gestures (#1436). An old config without the section is treated as the default
    /// (enabled, the default L/R/U bindings, right-drag takes priority over a row).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mouse_gestures: Option<MouseGestureConfig>,
    /// The command bar layout (#2604). An old config without the section is treated as the
    /// default (the current layout of #677/#1038).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_bar: Option<CommandBarConfig>,
    /// File stepping in the preview (#1408). An old config without the section is treated as the
    /// default (stops at the edge of the folder = the **current behavior**).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<PreviewConfig>,
    /// Handling of access rights (ACL) in copy / move (#1583). An old config without the section
    /// is treated as the default (Windows's default as it is = the **current behavior**).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_operations: Option<FileOperationsConfig>,
    /// The operation confirmation policy (#1484). An old config without the section is treated as
    /// the default (confirm only deletion, and target the cursor row when nothing is marked = the
    /// **current behavior**).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmations: Option<ConfirmationsConfig>,
    /// Tuning of directory watching (auto refresh) (#1375). An old config without the section is
    /// treated as the default (debounce 150ms, no item count threshold, no exclusions) = the
    /// **current behavior**.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch: Option<WatchConfig>,

    /// Responsiveness tuning of icon retrieval (#1374). An old config without the section is
    /// treated as the default (normal mode, no extension list, timeout disabled) = the
    /// **current behavior**.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icons: Option<IconConfig>,
    /// The reachability probe for network shares (#1376). An old config without the section is
    /// treated as the default (check TCP 445 within a budget of 2500ms before enumerating).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<NetworkConfig>,
    /// Tab colors and custom names (#1437). `path` is held as the `VirtualPath` canonical URL
    /// (`to_canonical_url()`), same as `folder_views`, and every tab that opens the same path
    /// gets the same color and name.
    ///
    /// An entry that lacks `path`, or that lacks both `color` and `label`, has **only that
    /// entry** discarded on load (see [`deserialize_tab_decorations`]).
    #[serde(
        default,
        deserialize_with = "deserialize_tab_decorations",
        skip_serializing_if = "Option::is_none"
    )]
    pub tab_decorations: Option<Vec<TabDecorationEntry>>,
}

impl AppConfig {
    /// Whether to show SharePoint as a tree root in the left pane. Unset is treated as disabled
    /// (off by default).
    pub fn sharepoint_enabled(&self) -> bool {
        self.sharepoint
            .as_ref()
            .and_then(|c| c.enabled)
            .unwrap_or(false)
    }

    /// Whether to show OneDrive as a tree root in the left pane. Unset is treated as disabled
    /// (off by default).
    pub fn onedrive_enabled(&self) -> bool {
        self.onedrive
            .as_ref()
            .and_then(|c| c.enabled)
            .unwrap_or(false)
    }

    /// Whether to show Google Drive as a tree root in the left pane. Unset is treated as disabled
    /// (off by default).
    pub fn google_drive_enabled(&self) -> bool {
        self.google_drive
            .as_ref()
            .and_then(|c| c.enabled)
            .unwrap_or(false)
    }

    /// The export formats used when taking Google native formats out (#1885).
    ///
    /// **Unset or unknown spellings fall back to the default** (Drive's own download default =
    /// the fixed values of #1874). How to fall back is held by each format's `from_config_key`
    /// alone and is not written here — **this is the single place that reads it**, and the
    /// resolved values are distributed to the FS through `ExportFormatCell`.
    pub fn google_export_formats(&self) -> crate::domain::google_export::GoogleExportFormats {
        use crate::domain::google_export::{
            DocumentFormat, DrawingFormat, GoogleExportFormats, PresentationFormat,
            SpreadsheetFormat,
        };
        let gd = self.google_drive.as_ref();
        let key = |pick: fn(&GoogleDriveConfig) -> Option<&String>| {
            gd.and_then(pick).map(String::as_str).unwrap_or_default()
        };
        GoogleExportFormats {
            document: DocumentFormat::from_config_key(key(|c| c.export_document.as_ref())),
            spreadsheet: SpreadsheetFormat::from_config_key(key(|c| c.export_spreadsheet.as_ref())),
            presentation: PresentationFormat::from_config_key(key(|c| {
                c.export_presentation.as_ref()
            })),
            drawing: DrawingFormat::from_config_key(key(|c| c.export_drawing.as_ref())),
        }
    }

    /// Whether to show Dropbox as a tree root in the left pane. Unset is treated as disabled
    /// (off by default).
    pub fn dropbox_enabled(&self) -> bool {
        self.dropbox
            .as_ref()
            .and_then(|c| c.enabled)
            .unwrap_or(false)
    }

    /// Whether to show Box as a tree root in the left pane. Unset is treated as disabled (off by
    /// default).
    pub fn box_enabled(&self) -> bool {
        self.box_storage
            .as_ref()
            .and_then(|c| c.enabled)
            .unwrap_or(false)
    }

    /// Whether to show pCloud as a tree root in the left pane. Unset is treated as disabled (off
    /// by default).
    pub fn pcloud_enabled(&self) -> bool {
        self.pcloud
            .as_ref()
            .and_then(|c| c.enabled)
            .unwrap_or(false)
    }

    /// Whether to check for updates at startup (#803). **Unset is enabled** (unlike the cloud
    /// integrations, it is an opt-out setting that involves neither extra credentials nor a UI
    /// change).
    pub fn update_check_enabled(&self) -> bool {
        self.update_check
            .as_ref()
            .and_then(|c| c.enabled)
            .unwrap_or(true)
    }

    /// Whether × and minimize send the window to the system tray instead of closing it (#1441).
    /// **Unset is disabled** (opt-in; it is not on by default because it changes the behavior so
    /// that a process the user thought was closed stays around).
    pub fn tray_enabled(&self) -> bool {
        self.resident.as_ref().and_then(|c| c.tray).unwrap_or(false)
    }

    /// The chord string of the global hotkey that brings the window to the front (#1441). Unset or
    /// an empty string is `None` (not registered). Interpreting and validating the string is done
    /// by an upper layer (the same parser as the key bindings); this only holds the string as
    /// written.
    pub fn global_hotkey(&self) -> Option<&str> {
        self.resident
            .as_ref()
            .and_then(|c| c.hotkey.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Whether to compare the numbers in a file name as numbers (natural order, #1357). **Unset is
    /// enabled** (following Explorer). Turning it off returns to the plain lexicographic order of
    /// `1.txt` / `10.txt` / `2.txt`, and since no name collation key is built, sorting a large
    /// number of items also returns to the cost before #1357.
    pub fn natural_sort_enabled(&self) -> bool {
        self.sort
            .as_ref()
            .and_then(|c| c.natural)
            .unwrap_or(DEFAULT_NATURAL_SORT)
    }

    /// Whether to use Everything's index when searching a local folder with `search://` (#651).
    /// **Unset is enabled** (nothing changes in an environment without Everything — without an
    /// index it falls back to a scan).
    pub fn everything_search_enabled(&self) -> bool {
        self.search
            .as_ref()
            .is_none_or(|s| s.is_everything_enabled())
    }

    /// Whether to keep fitting every visible column to its contents at all times (constant
    /// autofit, #1829). **Unset is disabled** = open with the saved column widths (#834) as
    /// before (an opt-in setting like dimming, #1429).
    ///
    /// While on, the column widths are **decided by the contents**. The saved widths are not
    /// used, and neither the autofit result nor a width changed by dragging is written to
    /// `ViewProperties.column_widths` (turning it back off restores the saved widths as they
    /// were). For details see `docs/dev/specs/ui/listview.md`.
    pub fn auto_fit_columns_enabled(&self) -> bool {
        self.columns
            .as_ref()
            .and_then(|c| c.auto_fit)
            .unwrap_or(DEFAULT_AUTO_FIT_COLUMNS)
    }

    /// Whether to automatically hide columns starting from the lowest priority when the width is
    /// not enough (#1422). **Unset is enabled**. The manual visible set (`visible_columns`) is
    /// not rewritten; the columns are just taken out of what is drawn.
    pub fn auto_hide_columns_enabled(&self) -> bool {
        self.columns
            .as_ref()
            .and_then(|c| c.auto_hide)
            .unwrap_or(DEFAULT_AUTO_HIDE_COLUMNS)
    }

    /// Whether "Up" during an instant filter is first spent on clearing the filter (#1442).
    /// **Unset is disabled** = move to the parent folder in one press as before (an opt-in
    /// setting like dimming, #1429).
    ///
    /// When on, "Up" while a filter is **actually applied** does not navigate but only clears the
    /// filter, and moves to the parent only on the next press. The decision is made on "is it
    /// applied" rather than "is it in filter mode" because, if it fell to clearing when the match
    /// term is empty (just `/` was pressed), the screen would not change at all and only the key
    /// would be swallowed.
    pub fn filter_clear_on_go_up(&self) -> bool {
        self.filter
            .as_ref()
            .and_then(|c| c.clear_on_go_up)
            .unwrap_or(false)
    }

    /// Whether the match term of the held filter (#1347) also applies to copy/move with a folder
    /// selected and to the computation under a folder for folder size (#2229). **Unset is
    /// disabled**.
    pub fn held_filter_scopes_operations(&self) -> bool {
        self.filter
            .as_ref()
            .and_then(|c| c.held_scopes_operations)
            .unwrap_or(false)
    }

    /// Always-hidden patterns common to all folders (#1457). One pattern per element; `None` or
    /// unset collapses to an empty slice (= disabled). Building the matcher is done by
    /// [`GlobalHideState`](crate::presentation::windows::window_state::GlobalHideState).
    pub fn global_hide_patterns(&self) -> &[String] {
        self.filter
            .as_ref()
            .and_then(|c| c.hide_patterns.as_deref())
            .unwrap_or(&[])
    }

    /// Whether a double-click on the blank area of the list (the region without rows) moves to the
    /// parent folder (#1506). **Unset is disabled** = nothing happens as before (an opt-in
    /// setting like #1442 for the instant filter).
    ///
    /// When on, a double-click that hits no row in the details view and the grid view goes
    /// through the same [`NavigationController::navigate_go_up`] as "Up". Even though the
    /// destination of a misfire is limited to the parent folder (= a place there is always a way
    /// back from), the blank area is also where one clicks to clear the selection, so it is an
    /// opt-in that leaves the current feel of the operation unchanged.
    ///
    /// [`NavigationController::navigate_go_up`]:
    ///     crate::presentation::windows::window_state::NavigationController::navigate_go_up
    pub fn blank_double_click_goes_up(&self) -> bool {
        self.navigation
            .as_ref()
            .and_then(|c| c.blank_double_click_go_up)
            .unwrap_or(false)
    }

    /// Whether ↑↓ wrap around to the opposite end at the edge of the list (#1482). **Unset is
    /// disabled**.
    pub fn wrap_cursor(&self) -> bool {
        self.navigation
            .as_ref()
            .and_then(|c| c.wrap_cursor)
            .unwrap_or(false)
    }

    /// Whether, in an ungrouped list, ← in the left pane / → in the right pane move to the parent
    /// folder (#1482). **Unset is disabled**.
    pub fn side_arrow_goes_up(&self) -> bool {
        self.navigation
            .as_ref()
            .and_then(|c| c.side_arrow_go_up)
            .unwrap_or(false)
    }

    /// Whether Backspace moves to `drives://` in a place with no parent (#1482). **Unset is
    /// disabled**.
    pub fn root_backspace_opens_drives(&self) -> bool {
        self.navigation
            .as_ref()
            .and_then(|c| c.root_backspace_drives)
            .unwrap_or(false)
    }

    /// Whether to remember the last visited directory of each drive (#1350). **Unset is
    /// enabled**.
    pub fn remember_drive_dirs(&self) -> bool {
        self.navigation
            .as_ref()
            .and_then(|c| c.remember_drive_dirs)
            .unwrap_or(true)
    }

    /// Whether to remember the last cursor position of each folder (#1405). **Unset is enabled**.
    pub fn remember_cursor_positions(&self) -> bool {
        self.navigation
            .as_ref()
            .and_then(|c| c.remember_cursor_positions)
            .unwrap_or(true)
    }

    /// Whether to enable mouse gestures (#1436). **Unset is enabled**.
    pub fn mouse_gestures_enabled(&self) -> bool {
        self.mouse_gestures
            .as_ref()
            .and_then(|c| c.enabled)
            .unwrap_or(true)
    }

    /// The default behavior when the right button is pressed on an item in the list (#1436).
    /// **Unset or an unknown value is [`GestureOnItems::Drag`]** (right-drag takes priority, as
    /// before).
    pub fn gesture_on_items(&self) -> GestureOnItems {
        match self
            .mouse_gestures
            .as_ref()
            .and_then(|c| c.on_items.as_deref())
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("gesture") => GestureOnItems::Gesture,
            _ => GestureOnItems::Drag,
        }
    }

    /// Whether, when the preview's file stepping (#1408) reaches the edge of the folder, browsing
    /// continues into the neighboring folder. **Unset is disabled** = stops at the edge of the
    /// folder (as before).
    ///
    /// When on, stepping the preview (`preview-next` / `preview-prev`) moves to the neighboring
    /// folder at the edge where there are no more files, and resumes the cursor and the preview
    /// from the next file.
    pub fn preview_advance_across_folders(&self) -> bool {
        self.preview
            .as_ref()
            .and_then(|c| c.advance_across_folders)
            .unwrap_or(false)
    }

    /// The auto-advance interval of the slideshow (#2015), in seconds. **Unset is
    /// [`DEFAULT_SLIDESHOW_INTERVAL_SECS`]**. It is clamped to
    /// [`MIN_SLIDESHOW_INTERVAL_SECS`]–[`MAX_SLIDESHOW_INTERVAL_SECS`].
    ///
    /// It is read each time a slideshow starts (rewriting the config while one is running does
    /// not take effect until the next start).
    pub fn preview_slideshow_interval_secs(&self) -> u32 {
        let secs = self
            .preview
            .as_ref()
            .and_then(|c| c.slideshow_interval_secs)
            .unwrap_or(DEFAULT_SLIDESHOW_INTERVAL_SECS)
            .clamp(MIN_SLIDESHOW_INTERVAL_SECS, MAX_SLIDESHOW_INTERVAL_SECS);
        secs as u32
    }

    /// The adjustment applied to the destination's access rights after a copy / duplicate (#1583).
    /// **Unset is the default = the current behavior**.
    ///
    /// Interpreting the spelling is held in one place by [`crate::domain::acl::copy_acl_action`].
    /// This and [`move_acl_action`](Self::move_acl_action) are both just entry points that call
    /// that one function — if the consuming side (job submission) re-read the spelling, one of
    /// them could change how an unknown value falls back on its own.
    pub fn copy_acl_action(&self) -> crate::domain::acl::AclAction {
        crate::domain::acl::copy_acl_action(
            self.file_operations
                .as_ref()
                .and_then(|c| c.copy_acl.as_deref()),
        )
    }

    /// The adjustment applied to the destination's access rights after a move (#1583). The
    /// convention is the same as [`copy_acl_action`](Self::copy_acl_action).
    pub fn move_acl_action(&self) -> crate::domain::acl::AclAction {
        crate::domain::acl::move_acl_action(
            self.file_operations
                .as_ref()
                .and_then(|c| c.move_acl.as_deref()),
        )
    }

    /// Whether copy / move sets a folder's modified time to that of the source (#1486).
    /// **Unset is disabled = the current behavior** (the modified time of a created folder is
    /// the transfer time).
    pub fn preserve_dir_timestamps(&self) -> bool {
        self.file_operations
            .as_ref()
            .and_then(|c| c.preserve_dir_timestamps)
            .unwrap_or(false)
    }

    /// Whether to re-read and compare the source and the destination after a copy (#1387).
    /// `None`/unset is disabled (the default and the current behavior = no comparison).
    pub fn verify_after_copy(&self) -> bool {
        self.file_operations
            .as_ref()
            .and_then(|c| c.verify_after_copy)
            .unwrap_or(false)
    }

    /// Whether to compare the source and the destination before a move deletes the source
    /// (#2621). `None`/unset is disabled (the default and the current behavior = no comparison).
    pub fn verify_after_move(&self) -> bool {
        self.file_operations
            .as_ref()
            .and_then(|c| c.verify_after_move)
            .unwrap_or(false)
    }

    /// Whether to run copy / move / duplicate / compress / extract operations with unrelated
    /// destinations in parallel (#1475). `None`/unset is disabled (the default and the current
    /// behavior = one at a time, serially).
    pub fn parallel_transfers(&self) -> bool {
        self.file_operations
            .as_ref()
            .and_then(|c| c.parallel_transfers)
            .unwrap_or(false)
    }

    /// The retention period of the Virtual Trash (#1434), in days. Unset is 7 days, clamped to an
    /// upper limit of 3650 days. **`0` is disabled** (deleting from a location without a Recycle
    /// Bin is a permanent deletion, as before).
    pub fn virtual_trash_days(&self) -> u32 {
        self.file_operations
            .as_ref()
            .and_then(|c| c.virtual_trash_days)
            .unwrap_or(DEFAULT_VIRTUAL_TRASH_DAYS)
            .min(MAX_VIRTUAL_TRASH_DAYS)
    }

    /// The upper limit of the total size set aside in the Virtual Trash (#1434), in bytes. Unset
    /// is 1024 MiB. The setting (in MiB) is clamped to 1–1048576 before conversion.
    pub fn virtual_trash_max_bytes(&self) -> u64 {
        let mb = self
            .file_operations
            .as_ref()
            .and_then(|c| c.virtual_trash_max_mb)
            .unwrap_or(DEFAULT_VIRTUAL_TRASH_MAX_MB)
            .clamp(1, MAX_VIRTUAL_TRASH_MAX_MB);
        mb * 1024 * 1024
    }

    /// The number of entries kept in the persistent operation log (#1449). Unset is 1000, clamped
    /// to an upper limit of 100000. **`0` means nothing is recorded**.
    pub fn operation_log_max_entries(&self) -> usize {
        self.file_operations
            .as_ref()
            .and_then(|c| c.operation_log_max_entries)
            .unwrap_or(DEFAULT_OPERATION_LOG_MAX_ENTRIES)
            .min(MAX_OPERATION_LOG_MAX_ENTRIES) as usize
    }

    /// Whether to flash the taskbar button when a job completes or waits for input and the window
    /// is not in the foreground (#2669). `None`/unset is disabled (the default and the current
    /// behavior = no flashing).
    pub fn attention_flash_taskbar(&self) -> bool {
        self.file_operations
            .as_ref()
            .and_then(|c| c.attention_flash_taskbar)
            .unwrap_or(false)
    }

    /// Whether to restore the window to its original size when a job completes or waits for input
    /// and the window is minimized (#2669). `None`/unset is disabled (the default and the current
    /// behavior = stays minimized).
    pub fn attention_restore_minimized(&self) -> bool {
        self.file_operations
            .as_ref()
            .and_then(|c| c.attention_restore_minimized)
            .unwrap_or(false)
    }

    /// The name format of smart paste (#1367). Unset is `None` (validation is on the
    /// `smart_paste` side).
    pub fn paste_name_format(&self) -> Option<&str> {
        self.file_operations
            .as_ref()
            .and_then(|c| c.paste_name_format.as_deref())
    }

    /// The number of generations kept in the clipboard history (#1433). Unset is the default 15,
    /// `0` means nothing is recorded, and the upper limit is 100.
    pub fn clipboard_history_size(&self) -> usize {
        self.file_operations
            .as_ref()
            .and_then(|c| c.clipboard_history_size)
            .map_or(DEFAULT_CLIPBOARD_HISTORY_SIZE, |n| {
                (n as usize).min(MAX_CLIPBOARD_HISTORY_SIZE)
            })
    }

    /// The separator used when a centralized copy / move folds the location into the name
    /// (#1479).
    ///
    /// **Every spelling that violates this falls back to the default** — empty, two or more
    /// characters, or a single character that cannot be used in a file name (`/` `\` `:`). Even
    /// if it were not dropped here,
    /// [`flatten_name`](crate::domain::file_system::TransferSource::with_flattened_name) checks
    /// the folded name as a real name, so **the transfer never breaks**, but falling through to
    /// that would take the confusing form of "I set it but the name is not folded". So it is
    /// resolved when the setting is interpreted.
    pub fn flatten_separator(&self) -> char {
        self.file_operations
            .as_ref()
            .and_then(|c| c.flatten_separator.as_deref())
            .and_then(|s| {
                let mut chars = s.chars();
                let first = chars.next()?;
                if chars.next().is_some() || !crate::domain::file_name::is_usable_in_name(first) {
                    log::warn!(
                        "file_operations.flatten_separator {s:?} is not a single character usable in a file name, so the default {:?} is used",
                        crate::domain::file_name::DEFAULT_FLATTEN_SEPARATOR
                    );
                    return None;
                }
                Some(first)
            })
            .unwrap_or(crate::domain::file_name::DEFAULT_FLATTEN_SEPARATOR)
    }

    /// The default behavior of unattended mode (#1448). **Unset, `"off"` and unknown spellings are
    /// all `None` = ask for confirmation**.
    ///
    /// Interpreting the spelling is held by
    /// [`UnattendedPolicy::from_config_str`](crate::domain::job_ui::UnattendedPolicy::from_config_str),
    /// and this is its entry point. As with ACL, the consuming side (job submission) is not made
    /// to re-read it.
    pub fn unattended_policy(&self) -> Option<crate::domain::job_ui::UnattendedPolicy> {
        crate::domain::job_ui::UnattendedPolicy::from_config_str(
            self.file_operations
                .as_ref()
                .and_then(|c| c.unattended.as_deref()),
        )
    }

    /// The budget of the network reachability probe (milliseconds, #1376). **Unset is 2500**, `0`
    /// is disabled, and anything else is rounded to 100–10000. This is the single place that
    /// reads it.
    pub fn network_reachability_timeout_ms(&self) -> u32 {
        match self
            .network
            .as_ref()
            .and_then(|c| c.reachability_timeout_ms)
        {
            None => NETWORK_REACHABILITY_TIMEOUT_DEFAULT_MS,
            Some(0) => 0,
            Some(ms) => ms.clamp(
                NETWORK_REACHABILITY_TIMEOUT_MIN_MS,
                NETWORK_REACHABILITY_TIMEOUT_MAX_MS,
            ),
        }
    }

    /// The tolerance within which modified times count as "the same time" in a comparison
    /// (#1485). **Unset is the default 2 seconds**.
    ///
    /// Clamping and the handling of `Some(0)` (= exact comparison) are held by
    /// [`TimestampTolerance::from_config_secs`](crate::domain::timestamp_tolerance::TimestampTolerance::from_config_secs)
    /// alone and are not written here (the same convention as `unattended_policy` — **this is the
    /// single place that reads it**).
    pub fn timestamp_tolerance(&self) -> crate::domain::timestamp_tolerance::TimestampTolerance {
        crate::domain::timestamp_tolerance::TimestampTolerance::from_config_secs(
            self.file_operations
                .as_ref()
                .and_then(|c| c.timestamp_tolerance_secs),
        )
    }

    /// The operation confirmation policy (#1484). **A settings file without the section is all
    /// default = the current behavior**.
    ///
    /// How to resolve it is held by [`ConfirmationPolicy::from_config`] alone and is not written
    /// here (the same convention as `unattended_policy` — **this is the single place that reads
    /// it**).
    ///
    /// [`ConfirmationPolicy::from_config`]: crate::domain::confirm_policy::ConfirmationPolicy::from_config
    pub fn confirmation_policy(&self) -> crate::domain::confirm_policy::ConfirmationPolicy {
        crate::domain::confirm_policy::ConfirmationPolicy::from_config(self)
    }

    /// Whether to put the "Recent" category in the taskbar jump list (#799). **Unset is enabled**
    /// (an opt-out setting like the update check).
    ///
    /// When off, the visit history is not shown in the jump list. The jump list is persisted in
    /// the user profile and remains after NextFiler exits, so this is an escape hatch for when
    /// one does not want visited places left on a shared PC. Once switched off, the "Recent"
    /// already published also disappears at the next re-publish ("Pinned" is kept because the
    /// user registered it explicitly).
    pub fn jump_list_recent_enabled(&self) -> bool {
        self.jump_list
            .as_ref()
            .and_then(|c| c.recent_enabled)
            .unwrap_or(true)
    }

    /// Whether a new tab opens on Home (`home://`, #681) (#1261). **Unset is disabled** = opens at
    /// the current path (the previous behavior). Any value other than `"home"` (including an
    /// unknown string) falls back to the default.
    pub fn new_tab_opens_home(&self) -> bool {
        self.window.new_tab_location.as_deref() == Some(NEW_TAB_LOCATION_HOME)
    }

    /// Whether "Open in new tab" (#1418) merges into an existing tab of the same location if one
    /// is already open (#1712). **Unset is disabled** = always creates a new tab (the previous
    /// behavior). Any value other than `"pane"` (including an unknown string) falls back to the
    /// default.
    ///
    /// It applies only to the entry points of #1418 (middle-click / the command `open-in-new-tab`
    /// / the right-click menu of the list and the tree / the right-click menu of a breadcrumb
    /// segment (#1714)); `Ctrl+Insert` and the + on the tab bar (the route of
    /// [`Self::new_tab_opens_home`]) are out of scope. Those mean "open the current location once
    /// more" = **they always match the active tab itself**, so merging would make duplicating a
    /// tab impossible.
    pub fn new_tab_finds_existing(&self) -> bool {
        self.window.new_tab_find_existing.as_deref() == Some(NEW_TAB_FIND_EXISTING_PANE)
    }

    /// Where in the tab row a new tab is inserted (#1994). **Unset and unknown values all fall
    /// back to the default** = [`NewTabPosition::End`] (the end = the current behavior). This is
    /// the only place that interprets the spelling, and downstream (`Pane::add_tab_positioned`)
    /// receives only valid values.
    ///
    /// It applies to **every route that creates a new tab** — `Ctrl+Insert` / the + on the tab
    /// bar / IPC (#487) / duplicating a tab (#1993) / "Open in new tab" (#1418). Unlike
    /// [`Self::new_tab_finds_existing`], which targets only some entry points, this is about
    /// "where does the added tab appear", so changing the behavior per entry point would make the
    /// result of the same operation unpredictable.
    ///
    /// **Only restoring tabs at startup is out of scope** (see the explanation of
    /// [`WindowConfig::new_tab_position`]).
    pub fn new_tab_position(&self) -> NewTabPosition {
        match self.window.new_tab_position.as_deref() {
            Some(NEW_TAB_POSITION_ADJACENT) => NewTabPosition::Adjacent,
            _ => NewTabPosition::End,
        }
    }

    /// Which tab becomes active after the active tab is closed (#1992). **Unset and unknown values
    /// all fall back to the default** = [`CloseTabFocus::Right`] (the tab next to the closed
    /// position). This is the only place that interprets the spelling, and downstream
    /// (`tab_ops::next_active_after_close`) receives only valid values.
    pub fn close_tab_focus(&self) -> CloseTabFocus {
        match self.window.close_tab_focus.as_deref() {
            Some(CLOSE_TAB_FOCUS_LEFT) => CloseTabFocus::Left,
            Some(CLOSE_TAB_FOCUS_FIRST) => CloseTabFocus::First,
            Some(CLOSE_TAB_FOCUS_LAST) => CloseTabFocus::Last,
            Some(CLOSE_TAB_FOCUS_RECENT) => CloseTabFocus::Recent,
            _ => CloseTabFocus::Right,
        }
    }

    /// Whether to close the tab instead of moving to an ancestor when the folder being shown
    /// disappears (#1991). **Unset is disabled** = move to the nearest existing ancestor (the
    /// current behavior since #552). Any value other than `"close-tab"` (including an unknown
    /// string) falls back to the default.
    ///
    /// **This does not change "when to fold".** The decision (only `PathPresence::Missing` counts
    /// as disappearance, nothing happens while auto refresh is paused, nothing happens if every
    /// ancestor is gone) stays with [`DirWatcherController::apply_fallback`], and this setting
    /// chooses **only the verb**. In particular "nothing happens if every ancestor is gone"
    /// applies as it is, so removing a removable drive or unmapping a network drive (#661) never
    /// closes the tab — when the ancestors disappear too, no fallback destination can be found,
    /// and no separate condition for closing has been introduced.
    ///
    /// [`DirWatcherController::apply_fallback`]:
    ///     crate::presentation::windows::window_state::DirWatcherController
    pub fn closes_tab_when_folder_gone(&self) -> bool {
        self.watch
            .as_ref()
            .and_then(|w| w.on_folder_gone.as_deref())
            == Some(WATCH_ON_FOLDER_GONE_CLOSE_TAB)
    }

    /// The location to open at startup (#1472). **Unset and unknown values restore the previous
    /// session** = the current behavior.
    ///
    /// Interpreting the spelling is confined to this one place, so the consuming side (the
    /// startup pane construction in `WindowState::new`) looks only at the three branches of
    /// [`StartupLocation`]. In particular `"folder"` becomes [`StartupLocation::Folder`] **only
    /// when the destination is not empty** — passing it through empty would make the consuming
    /// side decide again how to fall back for "a fixed folder with no destination".
    ///
    /// It does not check whether the destination exists. Calling `Path::exists()` on a network
    /// drive freezes startup for tens of seconds (#1198), so the consuming side does the cut-off
    /// with `path_probably_exists`.
    pub fn startup_location(&self) -> StartupLocation<'_> {
        match self.window.startup_location.as_deref() {
            Some(STARTUP_LOCATION_HOME) => StartupLocation::Home,
            Some(STARTUP_LOCATION_FOLDER) => self
                .window
                .startup_folder
                .as_deref()
                .map(str::trim)
                .filter(|folder| !folder.is_empty())
                .map_or(StartupLocation::Restore, StartupLocation::Folder),
            _ => StartupLocation::Restore,
        }
    }

    /// Whether to color by extension group (#865). **Unset is enabled** (an opt-out setting like
    /// the update check, matching the Issue's "embed a default group/color set").
    pub fn file_colors_enabled(&self) -> bool {
        self.file_colors
            .as_ref()
            .and_then(|c| c.enabled)
            .unwrap_or(true)
    }

    /// Whether to show item state overlays (#479). **Unset is enabled** (an opt-out setting like
    /// the color coding of #865).
    ///
    /// Turning it off empties the color table and does not even query the [`OverlayProvider`].
    /// It **stops the scan itself** rather than just removing the badges because obtaining the
    /// state involves launching an external process or network I/O — there is no reason to scan
    /// the folder every time for values that are not shown.
    ///
    /// [`OverlayProvider`]: crate::application::overlay_provider::OverlayProvider
    pub fn overlays_enabled(&self) -> bool {
        self.overlays
            .as_ref()
            .and_then(|c| c.enabled)
            .unwrap_or(true)
    }

    /// Whether to use file tags (#641 / #1317). **Unset is enabled** (an opt-out setting like the
    /// overlays of #479).
    ///
    /// Turning it off empties the color table, and neither the row badges nor the values of the
    /// tag column are shown. The assignments themselves (the contents of `tags.toml`) are not
    /// erased — turning the setting back on shows them as they were.
    pub fn tags_enabled(&self) -> bool {
        self.tags.as_ref().and_then(|c| c.enabled).unwrap_or(true)
    }

    /// The opacity of the background-color veil laid over the inactive pane (0–255, #1429).
    /// **0 means no dimming**.
    ///
    /// **Unset is 0** = opt-in. Only when `dim_inactive = true`, it returns
    /// `255 * (100 - opacity%) / 100` from [`inactive_opacity`](PaneConfig::inactive_opacity).
    /// The opacity is clamped to [`MIN_INACTIVE_PANE_OPACITY`]–100, so even a mistyped setting
    /// does not make it so dark that the contents become unreadable.
    ///
    /// High-contrast detection is not done here (color scheme matters belong to the presentation
    /// layer). The caller (`LayoutController::apply_theme_all`) drops it to 0 under HC.
    pub fn inactive_pane_dim_alpha(&self) -> u8 {
        let Some(panes) = self.panes.as_ref() else {
            return 0;
        };
        if !panes.dim_inactive.unwrap_or(false) {
            return 0;
        }
        let opacity = panes
            .inactive_opacity
            .unwrap_or(DEFAULT_INACTIVE_PANE_OPACITY)
            .clamp(MIN_INACTIVE_PANE_OPACITY, 100);
        ((255 * (100 - opacity)) / 100) as u8
    }

    /// Whether to dim items with the hidden attribute (#865). **Unset is enabled** (following
    /// Explorer). It works independently of [`file_colors_enabled`](Self::file_colors_enabled).
    pub fn dim_hidden_files(&self) -> bool {
        self.file_colors
            .as_ref()
            .and_then(|c| c.dim_hidden)
            .unwrap_or(true)
    }

    /// Color overrides for the given theme (#865). "Group name → `"#RRGGBB"`". Returns empty when
    /// unset.
    ///
    /// The validity of the values (whether the group name exists, whether the color is readable)
    /// is not judged here. So that one broken row does not drop the other groups, the reader
    /// interprets each item.
    pub fn file_color_overrides(&self, dark: bool) -> &BTreeMap<String, String> {
        static EMPTY: std::sync::LazyLock<BTreeMap<String, String>> =
            std::sync::LazyLock::new(BTreeMap::new);
        self.file_colors
            .as_ref()
            .and_then(|c| {
                if dark {
                    c.dark.as_ref()
                } else {
                    c.light.as_ref()
                }
            })
            .unwrap_or(&EMPTY)
    }

    /// Whether to show names built to deceive (#1372) in the warning color. **Unset is enabled**.
    ///
    /// It is independent of [`file_colors_enabled`](Self::file_colors_enabled), and the warning
    /// remains even if the per-extension coloring is turned off (its purpose is to prevent
    /// running the wrong file, so it is not made subordinate to the decoration's ON/OFF). Not
    /// showing it under high contrast is the same as for the coloring (the decision is in
    /// `FileColorTable::build`).
    pub fn warn_suspicious_names(&self) -> bool {
        self.file_colors
            .as_ref()
            .and_then(|c| c.warn_suspicious_names)
            .unwrap_or(true)
    }

    /// The warning color override for the given theme (#1372). `None` when unset (the built-in
    /// default is used).
    ///
    /// As with [`file_color_overrides`](Self::file_color_overrides), the validity of the spelling
    /// is not judged here. The reader falls back to the default for a color it cannot read.
    pub fn suspicious_name_color(&self, dark: bool) -> Option<&str> {
        self.file_colors
            .as_ref()
            .and_then(|c| {
                if dark {
                    c.suspicious_dark.as_ref()
                } else {
                    c.suspicious_light.as_ref()
                }
            })
            .map(String::as_str)
    }

    /// Whether to color the modified time by band of elapsed time (#1416). **Unset is disabled**
    /// (opt-in).
    ///
    /// It works independently of [`file_colors_enabled`](Self::file_colors_enabled). The columns
    /// that receive the colors differ (the extension color goes on the name column, this one on
    /// the modified time column), and there is no relation such that turning one off turns the
    /// other off too. Not showing it under high contrast is the same as the other colorings (the
    /// decision is in `FileColorTable::build`).
    pub fn modified_age_colors_enabled(&self) -> bool {
        self.file_colors
            .as_ref()
            .and_then(|c| c.age_colors)
            .unwrap_or(false)
    }

    /// Elapsed-time color overrides for the given theme (#1416). "Band name → `"#RRGGBB"`".
    /// Empty when unset.
    ///
    /// As with [`file_color_overrides`](Self::file_color_overrides), the validity of the spelling
    /// (whether the band name exists, whether the color is readable) is not judged here. So that
    /// one broken row does not drop the other bands, the reader interprets each item.
    pub fn modified_age_color_overrides(&self, dark: bool) -> &BTreeMap<String, String> {
        static EMPTY: std::sync::LazyLock<BTreeMap<String, String>> =
            std::sync::LazyLock::new(BTreeMap::new);
        self.file_colors
            .as_ref()
            .and_then(|c| {
                if dark {
                    c.age_dark.as_ref()
                } else {
                    c.age_light.as_ref()
                }
            })
            .unwrap_or(&EMPTY)
    }

    /// Whether to color names by attribute (#1438). **Unset is disabled** (opt-in).
    ///
    /// It works independently of [`file_colors_enabled`](Self::file_colors_enabled). Turning it
    /// off leaves the per-extension coloring, and conversely turning the per-extension coloring
    /// off still shows the attribute colors (the same independence as `dim_hidden`).
    pub fn attribute_colors_enabled(&self) -> bool {
        self.file_colors
            .as_ref()
            .and_then(|c| c.attribute_colors)
            .unwrap_or(false)
    }

    /// The rules for coloring by attribute (#1438). **The order is the evaluation order**.
    /// Returns empty when unset.
    ///
    /// `None` = "not written", so the built-in default rules are used; `Some(&[])` = "wrote an
    /// empty table", so there are no rules at all. **The two are not collapsed** because the
    /// default rules coming back to a user who wrote an empty table would be behavior that cannot
    /// be explained. The reader (`FileColorTable::build`) decides whether to mix in the defaults.
    pub fn attribute_color_rules(&self) -> Option<&[AttributeRuleConfig]> {
        self.file_colors
            .as_ref()
            .and_then(|c| c.attribute_rules.as_deref())
    }

    /// Whether to apply the elapsed-time coloring to the created time column too (#1438).
    /// **Unset is disabled** (opt-in).
    ///
    /// It works independently of
    /// [`modified_age_colors_enabled`](Self::modified_age_colors_enabled). The color table
    /// (`age_light` / `age_dark`) is shared by the two.
    pub fn created_age_colors_enabled(&self) -> bool {
        self.file_colors
            .as_ref()
            .and_then(|c| c.created_age_colors)
            .unwrap_or(false)
    }

    /// The command-line prefix of the registered viewer (#855). `None` when not registered.
    ///
    /// Since #1384 it is also the **fallback** when none of [`viewer_rules`](Self::viewer_rules)
    /// matches. The decision of which to use is held by
    /// [`ViewerDispatch`](crate::application::viewer_rules::ViewerDispatch).
    ///
    /// **A whitespace-only value is treated as not registered.** Emptying the input field in the
    /// settings dialog is saved as `Some("")` (folding it to `None` on the writing side would
    /// become "I cleared it but it remains"), so the decision is gathered here into one place.
    /// Leading and trailing whitespace is dropped, but whitespace in between separates the
    /// arguments and is kept as it is.
    pub fn viewer_command(&self) -> Option<&str> {
        self.viewer
            .as_ref()
            .and_then(|c| c.command.as_deref())
            .map(str::trim)
            .filter(|command| !command.is_empty())
    }

    /// Dispatch to viewers by extension pattern (#1384). Returned **in registration order** (=
    /// evaluation order).
    ///
    /// **A row lacking the pattern or the prefix is dropped.** The settings dialog can save a
    /// half-typed registration as it is, so the decision that prevents "a row whose launch target
    /// cannot be determined from taking part in the dispatch" is gathered here into one place
    /// (the same policy as `user_commands`).
    pub fn viewer_rules(&self) -> Vec<&LaunchRuleConfig> {
        self.viewer
            .as_ref()
            .and_then(|c| c.rules.as_deref())
            .unwrap_or_default()
            .iter()
            .filter(|rule| rule.is_runnable())
            .collect()
    }

    /// Dispatch by extension to the app that `X` / Enter opens (#1358). Returned **in
    /// registration order** (= evaluation order).
    ///
    /// **A row lacking the pattern or the prefix is dropped.** The reason is the same as for
    /// [`viewer_rules`](Self::viewer_rules), and the decision is gathered into one place on the
    /// reading side.
    ///
    /// Unlike the viewer side, there is no fallback in the settings for when nothing matches —
    /// what it falls to is the Windows association itself (`ShellActionFileSystem::execute`).
    pub fn open_rules(&self) -> Vec<&LaunchRuleConfig> {
        self.open_rules
            .as_deref()
            .unwrap_or_default()
            .iter()
            .filter(|rule| rule.is_runnable())
            .collect()
    }

    /// The command-line prefix of the explicitly specified editor (#1490). `None` when not
    /// specified (= `E` goes to the Windows `edit` verb).
    ///
    /// The reason whitespace-only is folded to unspecified is the same as for
    /// [`viewer_command`](Self::viewer_command).
    pub fn editor_command(&self) -> Option<&str> {
        self.editor
            .as_ref()
            .and_then(|c| c.command.as_deref())
            .map(str::trim)
            .filter(|command| !command.is_empty())
    }

    /// The command-line prefix of the explicitly specified diff tool (#1382). `None` when not
    /// specified (= use the detected WinMerge). The convention of folding whitespace-only to
    /// unspecified is the same as for [`editor_command`](Self::editor_command).
    pub fn diff_command(&self) -> Option<&str> {
        self.diff
            .as_ref()
            .and_then(|c| c.command.as_deref())
            .map(str::trim)
            .filter(|command| !command.is_empty())
    }

    /// The behavior when `E` is pressed with multiple items selected (#1490). Unset and unknown
    /// values are the default ([`EditorMultiple::Focused`]).
    ///
    /// **Folding `Together` into `Separate` is not done here.** Whether it can be folded is
    /// decided by whether [`editor_command`](Self::editor_command) is present, but the settings
    /// panel needs to put in and take out "the value the user chose" as it is — folding here
    /// would make the combo box selection silently change to another value just by clearing the
    /// explicit setting and reopening. The folding is done on the launch decision side
    /// (`edit_action`).
    pub fn editor_multiple(&self) -> EditorMultiple {
        EditorMultiple::from_config_value(self.editor.as_ref().and_then(|c| c.multiple.as_deref()))
    }

    /// The lower bound on the number of targets at which a confirmation dialog is shown before
    /// `E` launches (#1490 / #1371). `0` means "do not confirm".
    ///
    /// The upper bound is clamped by [`MAX_LAUNCH_CONFIRM_THRESHOLD`] so that even a negative
    /// value or one off by orders of magnitude is absorbed by this key alone (without dropping
    /// the whole `AppConfig` to the default).
    pub fn editor_confirm_threshold(&self) -> usize {
        let raw = self
            .editor
            .as_ref()
            .and_then(|c| c.confirm_threshold)
            .unwrap_or(DEFAULT_LAUNCH_CONFIRM_THRESHOLD);
        raw.clamp(0, MAX_LAUNCH_CONFIRM_THRESHOLD) as usize
    }

    /// The user-defined external commands that can be shown in the launcher (#867). Returned in
    /// registration order.
    ///
    /// **Registrations that cannot be run ([`UserCommandConfig::is_runnable`]) are dropped** —
    /// those lacking a display name, or lacking both or having both of the executable and the
    /// sequence of built-in commands (#1536). The settings dialog can save a blank left
    /// mid-edit as it is (a half-typed registration is not erased), so the decision that
    /// prevents "items that cannot be chosen from lining up in the launcher" is gathered here
    /// into one place (the same policy as `viewer_command`).
    pub fn user_commands(&self) -> Vec<&UserCommandConfig> {
        self.user_commands
            .as_deref()
            .unwrap_or_default()
            .iter()
            .filter(|entry| entry.is_runnable())
            .collect()
    }

    /// The lower bound on the **number of launches** at which a confirmation dialog is shown
    /// before a user command launches (#1345 / #1371). `0` means "do not confirm".
    ///
    /// What is counted is the **number of launches**, not the number of targets, because the
    /// accident this gate guards against is "N processes starting all at once". With `$MF` (N
    /// arguments to one process), there is only one process even as the item count grows, and
    /// the shape of the accident is different — whether to put a gate on that was already
    /// decided in #1371 ("the intent differs, so a separate Issue"), so none is put here.
    ///
    /// The upper bound is clamped by [`MAX_LAUNCH_CONFIRM_THRESHOLD`] for the same reason as
    /// `[editor]` (a negative value or one off by orders of magnitude is absorbed by this key
    /// alone, without dropping the whole `AppConfig` to the default).
    pub fn user_command_confirm_threshold(&self) -> usize {
        let raw = self
            .user_command
            .as_ref()
            .and_then(|c| c.confirm_threshold)
            .unwrap_or(DEFAULT_LAUNCH_CONFIRM_THRESHOLD);
        raw.clamp(0, MAX_LAUNCH_CONFIRM_THRESHOLD) as usize
    }

    /// The format used for the initial selection of the compress dialog (#866). Unset and unknown
    /// values fall back to the default (ZIP).
    pub fn last_compress_format(&self) -> ArchiveFormat {
        self.last_compress_format
            .as_deref()
            .and_then(ArchiveFormat::from_config_key)
            .unwrap_or_default()
    }

    /// The compression level used for the initial selection of the compress dialog (#1454). Unset
    /// and unknown values fall back to the default (normal).
    ///
    /// What is returned is a level that **cannot necessarily be chosen as it is**. The choices
    /// differ by format ([`ArchiveFormat::compression_levels`]), so snapping it to the level
    /// actually offered is the dialog's job ([`ArchiveFormat::nearest_level`]).
    pub fn last_compress_level(&self) -> CompressionLevel {
        self.last_compress_level
            .as_deref()
            .and_then(CompressionLevel::from_config_key)
            .unwrap_or_default()
    }

    /// The initial state of "do not create a single-folder level" in the extract dialog (#1364).
    /// Unset is false.
    pub fn last_extract_skip_single_root(&self) -> bool {
        self.last_extract_skip_single_root.unwrap_or(false)
    }

    /// The initial state of "open this folder after creating it" in the new folder dialog
    /// (#1483). Unset is false (= stays where it was created, as before).
    pub fn last_create_dir_enter_created(&self) -> bool {
        self.last_create_dir_enter_created.unwrap_or(false)
    }

    /// The time of the last update check (RFC 3339). `None` if never checked.
    pub fn update_check_last_checked(&self) -> Option<&str> {
        self.update_check
            .as_ref()
            .and_then(|c| c.last_checked.as_deref())
    }

    /// Records the time the update check was made (RFC 3339). Call it **before the query** and
    /// save, so that even if the query fails offline or from rate limiting, an interval is left
    /// until the next check.
    pub fn set_update_check_last_checked(&mut self, timestamp: String) {
        self.update_check
            .get_or_insert_with(UpdateCheckConfig::default)
            .last_checked = Some(timestamp);
    }

    /// Returns the per-folder view settings for `canonical_url`
    /// (`VirtualPath::to_canonical_url()`) (#478). `None` if not registered.
    ///
    /// Matching prefers an exact match, and otherwise looks for an existing key that matches
    /// after folding case with [`location_match_key`] (#2302). The spelling of the saved key
    /// itself is not changed. When there are several old keys differing in case and no exact
    /// match, the first one in `BTreeMap` key order is returned.
    pub fn folder_view(&self, canonical_url: &str) -> Option<&ViewProperties> {
        let views = self.folder_views.as_ref()?;
        if let Some(props) = views.get(canonical_url) {
            return Some(props);
        }
        let query_key = location_match_key(canonical_url);
        views
            .iter()
            .find(|(key, _)| location_match_key(key) == query_key)
            .map(|(_, props)| props)
    }

    /// Carries the per-folder view settings over to the new user's URL after a connection was
    /// reconnected as another user (#2886). `f` is given the stored spelling of each key and
    /// returns `Some(new_key)` for the entries to move there (`None` leaves the entry alone).
    /// The `ViewProperties` value is moved as it is.
    ///
    /// If an entry for the same location (matched by [`location_match_key`]) already exists at
    /// the destination, neither side is touched, so no value is lost. Returns `true` when at
    /// least one entry was moved; `false` when `folder_views` is `None`.
    pub fn rekey_folder_views(&mut self, mut f: impl FnMut(&str) -> Option<String>) -> bool {
        let Some(views) = self.folder_views.as_mut() else {
            return false;
        };
        let candidates: Vec<(String, String)> = views
            .keys()
            .filter_map(|key| f(key).map(|new_key| (key.clone(), new_key)))
            .collect();
        let mut moved = false;
        for (old_key, new_key) in candidates {
            let new_match = location_match_key(&new_key);
            let collides = views
                .keys()
                .any(|key| *key != old_key && location_match_key(key) == new_match);
            if collides {
                continue;
            }
            if let Some(props) = views.remove(&old_key) {
                views.insert(new_key, props);
                moved = true;
            }
        }
        moved
    }

    /// Returns the per-folder view settings entry for `canonical_url` for writing (#2302).
    ///
    /// If there is an exact-match key, it is returned as it is. Otherwise every existing key that
    /// matches by `location_match_key` (old spellings differing in case) is removed, their
    /// contents are merged into one, and the current spelling of `canonical_url` is put back as
    /// the new key. If nothing matches, a new entry is created with the default value. Even when
    /// there is an exact-match key, any other keys differing in case that remain are removed (the
    /// contents of the exact-match side are kept).
    fn folder_view_entry(&mut self, canonical_url: String) -> &mut ViewProperties {
        let views = self.folder_views.get_or_insert_with(BTreeMap::new);
        let query_key = location_match_key(&canonical_url);
        if views.contains_key(&canonical_url) {
            let stale_keys: Vec<String> = views
                .keys()
                .filter(|key| **key != canonical_url && location_match_key(key) == query_key)
                .cloned()
                .collect();
            for key in stale_keys {
                views.remove(&key);
            }
            return views
                .get_mut(&canonical_url)
                .expect("just checked contains_key");
        }

        let stale_keys: Vec<String> = views
            .keys()
            .filter(|key| location_match_key(key) == query_key)
            .cloned()
            .collect();
        let mut inherited = None;
        for key in stale_keys {
            let props = views.remove(&key);
            if inherited.is_none() {
                inherited = props;
            }
        }
        views.insert(canonical_url.clone(), inherited.unwrap_or_default());
        views.get_mut(&canonical_url).expect("just inserted")
    }

    /// Resolves the sort by hierarchical fallback (#478): per folder → global default.
    /// If neither has `sort_role`, `None` (the caller uses the hard-coded default).
    /// `sort_role` and `sort_descending` fall back independently, so for an old entry where only
    /// the role was saved, descending takes the default (ascending). The secondary keys
    /// (`sort_then`, #1462) are taken as a pair from the same level that supplied `sort_role`
    /// (if the folder has `sort_role`, that folder's `sort_then`, and if it has none, = no
    /// secondary keys. If the folder has none, the pair on the default side).
    ///
    /// The returned `sort_role` is a string ("name", etc.). The caller (application/presentation
    /// layer) converts it to an enum with `SortRole::from_config_str`.
    pub fn resolved_sort(&self, canonical_url: &str) -> Option<(String, bool, Vec<String>)> {
        let folder = self.folder_view(canonical_url);
        let defaults = self.view_defaults.as_ref();
        let (role, then_source) = match folder.and_then(|p| p.sort_role.clone()) {
            Some(role) => (role, folder),
            None => (defaults.and_then(|p| p.sort_role.clone())?, defaults),
        };
        let then = then_source
            .and_then(|p| p.sort_then.clone())
            .unwrap_or_default();
        let descending = folder
            .and_then(|p| p.sort_descending)
            .or_else(|| defaults.and_then(|p| p.sort_descending))
            .unwrap_or(false);
        Some((role, descending, then))
    }

    /// Upserts the sort (`role`, `descending`, secondary keys) into the per-folder view settings
    /// for `canonical_url` (#478). If an entry exists, only the three sort fields are updated and
    /// the other fields (future items) are kept. If not, a new entry is added.
    /// `then` is the secondary keys ([`ViewProperties::sort_then`]). If empty, the key is removed
    /// (`None`).
    pub fn set_folder_sort(
        &mut self,
        canonical_url: String,
        role: String,
        descending: bool,
        then: Vec<String>,
    ) {
        let entry = self.folder_view_entry(canonical_url);
        entry.sort_role = Some(role);
        entry.sort_descending = Some(descending);
        entry.sort_then = if then.is_empty() { None } else { Some(then) };
    }

    /// Resolves the view mode by hierarchical fallback (#535): per folder → global default.
    /// If neither has `view_mode`, `None` (the caller uses the hard-coded default = the details
    /// view).
    ///
    /// The returned `view_mode` is a string ("details" / "grid"). The caller (presentation layer)
    /// converts it to an enum with `ViewMode::from_config_str`.
    pub fn resolved_view_mode(&self, canonical_url: &str) -> Option<String> {
        let folder = self.folder_view(canonical_url);
        let defaults = self.view_defaults.as_ref();
        folder
            .and_then(|p| p.view_mode.clone())
            .or_else(|| defaults.and_then(|p| p.view_mode.clone()))
    }

    /// Upserts the view mode (`mode`) into the per-folder view settings for `canonical_url`
    /// (#535). If an entry exists, only `view_mode` is updated and the other fields (the sort,
    /// etc.) are kept. If not, a new entry is added.
    pub fn set_folder_view_mode(&mut self, canonical_url: String, mode: String) {
        let entry = self.folder_view_entry(canonical_url);
        entry.view_mode = Some(mode);
    }

    /// Resolves the grid icon size step by hierarchical fallback (#883): per folder → global
    /// default. If neither has `icon_size`, `None` (the caller uses the hard-coded default =
    /// medium size).
    ///
    /// The returned value is a string ("medium" / "large" / "extra-large"). The caller
    /// (presentation layer) converts it to an enum with `IconSize::from_config_str`. An unknown
    /// string falls to `None` on the conversion side and falls back to the default size.
    pub fn resolved_icon_size(&self, canonical_url: &str) -> Option<String> {
        let folder = self.folder_view(canonical_url);
        let defaults = self.view_defaults.as_ref();
        folder
            .and_then(|p| p.icon_size.clone())
            .or_else(|| defaults.and_then(|p| p.icon_size.clone()))
    }

    /// Upserts the icon size step (`size`) into the per-folder view settings for `canonical_url`
    /// (#883). If an entry exists, only `icon_size` is updated and the other fields (sort,
    /// view_mode, etc.) are kept. If not, a new entry is added.
    pub fn set_folder_icon_size(&mut self, canonical_url: String, size: String) {
        let entry = self.folder_view_entry(canonical_url);
        entry.icon_size = Some(size);
    }

    /// Resolves the grouped view criterion by hierarchical fallback (#880): per folder → global
    /// default. If neither has `group_role`, `None` (= do not group).
    ///
    /// The returned value is the same string as `sort_role` ("name" / "size" / "modified" /
    /// "type"), and the caller (presentation layer) converts it to an enum with
    /// `SortRole::from_config_str`. An unknown string falls to `None` on the conversion side and
    /// falls back to no grouping.
    pub fn resolved_group_role(&self, canonical_url: &str) -> Option<String> {
        let folder = self.folder_view(canonical_url);
        let defaults = self.view_defaults.as_ref();
        folder
            .and_then(|p| p.group_role.clone())
            .or_else(|| defaults.and_then(|p| p.group_role.clone()))
    }

    /// Upserts the grouped view criterion into the per-folder view settings for `canonical_url`
    /// (#880). When `role` is `None`, "do not group" is saved explicitly (if the key were
    /// removed, the reset would not work in a folder that groups by the global default). The
    /// other fields are kept.
    pub fn set_folder_group_role(&mut self, canonical_url: String, role: Option<String>) {
        let entry = self.folder_view_entry(canonical_url);
        entry.group_role = role.or_else(|| Some(GROUP_ROLE_NONE.to_string()));
    }

    /// Resolves hidden file display by hierarchical fallback (#835): per folder → global default.
    /// If neither has `show_hidden`, `None` (the caller uses the hard-coded default = hidden,
    /// false).
    pub fn resolved_show_hidden(&self, canonical_url: &str) -> Option<bool> {
        let folder = self.folder_view(canonical_url);
        let defaults = self.view_defaults.as_ref();
        folder
            .and_then(|p| p.show_hidden)
            .or_else(|| defaults.and_then(|p| p.show_hidden))
    }

    /// Upserts hidden file display (`show`) into the per-folder view settings for `canonical_url`
    /// (#835). If an entry exists, only `show_hidden` is updated and the other fields (sort,
    /// view_mode, etc.) are kept. If not, a new entry is added.
    pub fn set_folder_show_hidden(&mut self, canonical_url: String, show: bool) {
        let entry = self.folder_view_entry(canonical_url);
        entry.show_hidden = Some(show);
    }

    /// Resolves the columns to show (visible columns) by hierarchical fallback (#836): per folder
    /// → global default. If neither has `visible_columns`, `None` (the caller uses the default
    /// visible set = `columns::default_columns()`).
    ///
    /// The returned column names are strings ("name" / "size" / "type" / "modified" / "status").
    /// The caller (presentation layer) converts them to `ColumnId` with
    /// `columns::column_by_config_str`.
    pub fn resolved_visible_columns(&self, canonical_url: &str) -> Option<Vec<String>> {
        let folder = self.folder_view(canonical_url);
        let defaults = self.view_defaults.as_ref();
        folder
            .and_then(|p| p.visible_columns.clone())
            .or_else(|| defaults.and_then(|p| p.visible_columns.clone()))
    }

    /// Upserts the columns to show (`columns`) into the per-folder view settings for
    /// `canonical_url` (#836). If an entry exists, only `visible_columns` is updated and the
    /// other fields (sort, view_mode, etc.) are kept. If not, a new entry is added.
    pub fn set_folder_visible_columns(&mut self, canonical_url: String, columns: Vec<String>) {
        let entry = self.folder_view_entry(canonical_url);
        entry.visible_columns = Some(columns);
    }

    /// Resolves column widths (column name → width px) by hierarchical fallback (#834): the
    /// per-folder values are overlaid on the global default **per column**. This gives a
    /// column-by-column fallback such as "only this folder has a wide name column, the rest use
    /// the default" (a column not in the returned map falls to the hard-coded default on the
    /// caller's side). If neither has `column_widths`, `None`.
    pub fn resolved_column_widths(&self, canonical_url: &str) -> Option<BTreeMap<String, i32>> {
        let folder = self
            .folder_view(canonical_url)
            .and_then(|p| p.column_widths.clone());
        let defaults = self
            .view_defaults
            .as_ref()
            .and_then(|p| p.column_widths.clone());
        match (defaults, folder) {
            (None, None) => None,
            (defaults, folder) => {
                let mut merged = defaults.unwrap_or_default();
                if let Some(folder) = folder {
                    merged.extend(folder);
                }
                Some(merged)
            }
        }
    }

    /// Upserts column widths (`widths`: column name → width px) into the per-folder view settings
    /// for `canonical_url` (#834). If `column_widths` already exists, only the given columns are
    /// overwritten (other columns and other fields are kept); if not, it is created anew. The
    /// widths are logical px at 96 dpi (the caller passes them converted back from DPI scaling).
    pub fn set_folder_column_widths(
        &mut self,
        canonical_url: String,
        widths: BTreeMap<String, i32>,
    ) {
        let entry = self.folder_view_entry(canonical_url);
        entry
            .column_widths
            .get_or_insert_with(BTreeMap::new)
            .extend(widths);
    }

    /// Resolves the effective view settings of `canonical_url` in the order per folder → global
    /// default and composes them into a `ViewProperties` (#485). The hard-coded default is not
    /// interposed, and an item that neither has stays `None` (= an item for which that folder
    /// falls to the hard-coded default is `None`).
    ///
    /// It is used to snapshot "how the start folder currently looks" in a bulk apply over a
    /// subtree and transcribe it to the descendants. Each item is resolved by reusing the
    /// existing `resolved_*` (`column_widths` is a per-column overlay, the others fall back
    /// folder→defaults).
    pub fn resolved_view_properties(&self, canonical_url: &str) -> ViewProperties {
        let (sort_role, sort_descending, sort_then) = match self.resolved_sort(canonical_url) {
            Some((role, descending, then)) => (
                Some(role),
                Some(descending),
                (!then.is_empty()).then_some(then),
            ),
            None => (None, None, None),
        };
        ViewProperties {
            view_mode: self.resolved_view_mode(canonical_url),
            sort_role,
            sort_descending,
            sort_then,
            show_hidden: self.resolved_show_hidden(canonical_url),
            visible_columns: self.resolved_visible_columns(canonical_url),
            column_widths: self.resolved_column_widths(canonical_url),
            icon_size: self.resolved_icon_size(canonical_url),
            group_role: self.resolved_group_role(canonical_url),
        }
    }

    /// **Replaces entirely** the per-folder view settings for `canonical_url` with `props`
    /// (#485). In a bulk apply over a subtree (equivalent to `ApplyViewPropsJob`), it aligns each
    /// folder under the start folder with the snapshot. Unlike the partial upsert of
    /// `set_folder_*`, which keeps the other fields item by item, it replaces the whole entry (an
    /// item unset = `None` in the start folder is also made `None` in the descendants, aligning
    /// them to the same upper fallback so that the subtree is uniform). If there is none, a new
    /// entry is created.
    pub fn apply_view_properties_to(&mut self, canonical_url: String, props: &ViewProperties) {
        self.apply_view_properties_to_many(std::iter::once(canonical_url), props);
    }

    /// The multi-item version of [`Self::apply_view_properties_to`] (#2302). A bulk apply over a
    /// subtree has as many `canonical_url`s as there are descendant folders, so repeating
    /// `apply_view_properties_to`, which scans the whole `folder_views` each time, would be
    /// O(N²). The index of match keys of the existing keys is built only once at the start, and
    /// for each `canonical_url` every existing key that matches in the index (including old
    /// spellings differing in case) is removed and then put back in the current spelling, which
    /// keeps the whole to O(N+M).
    pub fn apply_view_properties_to_many(
        &mut self,
        canonical_urls: impl IntoIterator<Item = String>,
        props: &ViewProperties,
    ) {
        let views = self.folder_views.get_or_insert_with(BTreeMap::new);
        let mut index: HashMap<String, Vec<String>> = HashMap::new();
        for key in views.keys() {
            index
                .entry(location_match_key(key))
                .or_default()
                .push(key.clone());
        }

        for url in canonical_urls {
            let query_key = location_match_key(&url);
            if let Some(existing_keys) = index.remove(&query_key) {
                for key in existing_keys {
                    views.remove(&key);
                }
            }
            views.insert(url.clone(), props.clone());
            index.insert(query_key, vec![url]);
        }
    }

    /// **Discards the whole entry** of the per-folder view settings for `canonical_url` (#1492).
    /// `true` if something was actually removed, `false` if there was nothing to begin with (so
    /// the caller can tell the user "there was nothing to restore").
    ///
    /// It removes the entry rather than writing `None` back item by item (the reverse of
    /// `set_folder_*`) because each item of `ViewProperties` has three states (no key = fall
    /// back to the level above / a value / the `group_role` sentinel [`GROUP_ROLE_NONE`]). To
    /// return to the default from a state where "do not group" was saved explicitly, there is no
    /// way but to remove the sentinel = drop the key itself.
    ///
    /// An emptied `folder_views` is folded to `None`. Unlike `pinned_folders`, it does not
    /// distinguish "not seeded" from "cleared all" (a folder with no entry just falls to
    /// [`view_defaults`](Self::view_defaults), and there is nothing to re-seed), so there is no
    /// point in leaving an empty table written.
    ///
    /// Only the one entry of the specified folder is removed; other folders and the global
    /// default (`view_defaults`) are not touched — what it returns to is the default itself, so
    /// dragging the default in would not be a "restore".
    ///
    /// If old spelling keys differing in case (`location_match_key`, #2302) remain, they are all
    /// removed together. `true` if even one was removed.
    pub fn clear_folder_view(&mut self, canonical_url: &str) -> bool {
        let Some(views) = self.folder_views.as_mut() else {
            return false;
        };
        let stale_keys: Vec<String> = views
            .keys()
            .filter(|key| same_location(key, canonical_url))
            .cloned()
            .collect();
        let removed = !stale_keys.is_empty();
        for key in stale_keys {
            views.remove(&key);
        }
        if views.is_empty() {
            self.folder_views = None;
        }
        removed
    }
}

/// The last cursor position remembered per folder (#1405).
///
/// `name` is the name of the selected item, `index` is the row index in the list, and
/// `scroll_offset` is the scroll position. `index` / `scroll_offset` are `Option` (`None` when
/// missing, through the field attribute `#[serde(default)]`) — some view implementations cannot
/// obtain these values, so they are not forced to 0.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct SavedCursorPosition {
    pub name: String,
    #[serde(default)]
    pub index: Option<i32>,
    #[serde(default)]
    pub scroll_offset: Option<i32>,
}

/// The address bar's input history and the other remembered places (the `[history]` section).
///
/// `#[serde(default)]` is there so that writing the section only partially just makes the other
/// fields take the default (#1289). Even a settings file that writes only `input_history` does not
/// drop the whole `AppConfig` to the default.
///
/// The back / forward stack is not here: it lives in each tab's `Navigator` and is not kept across
/// a restart. Files written before #3059 still carry `history` / `current_index` (the active tab's
/// stack, written at exit and never read back since tab restoration replaced it); serde skips those
/// unknown keys on load and the next save drops them.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(default)]
pub struct HistoryConfig {
    pub input_history: Vec<String>,
    /// The input history of copy / move with exclusion (#1406). The newest is first, up to 20
    /// entries (`FileOperationController::push_exclude_history`).
    pub exclude_patterns: Vec<String>,
    /// The last visited directory of each drive (#1350). The key is a single uppercase drive
    /// letter (e.g. `"C"`), and the value is a display-form path (e.g. `"C:\\Windows"`). Entering
    /// from the drive bar (`drive_entry_target`) refers to this and returns to the place visited
    /// last.
    pub drive_last_dirs: std::collections::BTreeMap<String, String>,
    /// The last cursor position of each folder (#1405). The key is
    /// `VirtualPath::to_canonical_url()`. What is written here is only the locations of the tabs
    /// open at save time (`LayoutController::save_config` narrows it down with
    /// `HistoryManager::cursor_positions_for` and puts it in; `to_config` returns empty) — the
    /// whole in-memory LRU (up to 256 entries) is not written. At startup this is read as the
    /// initial value of the LRU.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub cursor_positions: std::collections::BTreeMap<String, SavedCursorPosition>,
}

/// The color scheme and font settings (the `[theme]` section).
///
/// `#[serde(default)]` is there to prevent the whole `AppConfig` from falling to the default in a
/// settings file that omits `mode` and writes only `font_size` (#1289). The default of `mode` is
/// an empty string, but the resolving side (`ThemeMode::from`) makes an unknown string `System`,
/// so the behavior is the same as when the whole `[theme]` section is absent.
///
/// [`backdrop`](Self::backdrop) / [`animations`](Self::animations) follow the same convention:
/// the default (an empty string) and unknown values both become `"auto"` = **automatic detection
/// as before** (#1421).
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(default)]
pub struct ThemeConfig {
    pub mode: String, // "system", "light", "dark"
    pub font_family: Option<String>,
    pub font_size: Option<i32>,
    /// Whether to apply the translucent system backdrop (Mica #822 on the main window, and
    /// Acrylic #853 on popup menus). `"auto"` (the default) or `"off"`.
    ///
    /// `"off"` is a manual escape hatch meaning **do not apply it even though it could be
    /// applied**, intended for rendering glitches, low-spec environments, remote desktop and the
    /// like. Even with `"auto"` it is disabled automatically under high contrast and on
    /// unsupported OSes (`docs/dev/specs/ui/theme.md` §2.5.2 / §2.7).
    pub backdrop: String,
    /// Whether to run in-app animations (the hover fade #682 and the tab spinner #679).
    /// `"auto"` (the default) or `"off"`.
    ///
    /// `"off"` is the setting for stopping only the app without changing the OS's "Show
    /// animations". Even with `"auto"` they stop automatically under the system setting
    /// (`SPI_GETCLIENTAREAANIMATION`) and high contrast (same §5.5.5).
    pub animations: String,
    /// Whether to lay a band on every other row in the details (List) view (#1430). **Off by
    /// default** (opt-in).
    ///
    /// The type is a plain `bool` rather than `Option<bool>` because in this section, which has
    /// no `skip_serializing_if`, it is **always written out**. The accident where turning it
    /// from on to off removes the key and the old `true` survives (which #1429 avoids by writing
    /// `Some(false)` explicitly) can no longer happen on the type side.
    pub alternating_rows: bool,
    /// The color that overrides the alternating row bands in the light theme (`"#RRGGBB"`).
    /// `None` is the color derived from tokens.
    ///
    /// The color is held as a string for the same reason as [`AppConfig::file_colors`] — held as
    /// a type, a single spelling mistake would fail the deserialization of the whole `AppConfig`
    /// and return the settings entirely to the default. An unreadable value has **only that
    /// key** discarded and falls to the derived color.
    pub alternating_row_light: Option<String>,
    /// The color that overrides the alternating row bands in the dark theme (`"#RRGGBB"`). The
    /// format is the same as [`alternating_row_light`](Self::alternating_row_light).
    pub alternating_row_dark: Option<String>,
}

/// The only spelling that means "disabled" in the manual control of rendering effects (#1421).
const EFFECT_OFF: &str = "off";

/// Whether to allow a rendering effect. Only `"off"` (case-insensitive) disables it; an empty
/// string, `"auto"` and unknown values all fall to automatic detection.
///
/// **The spelling is confined to this one place.** If the decision were distributed to the
/// consuming side, the spellings accepted for `backdrop` and `animations` would drift apart bit
/// by bit.
fn effect_allowed(value: &str) -> bool {
    !value.eq_ignore_ascii_case(EFFECT_OFF)
}

impl ThemeConfig {
    /// Whether the translucent system backdrop may be applied (#1421).
    ///
    /// Even if this is true, it is not actually applied under high contrast or on unsupported
    /// OSes. It represents only the manual `"off"`; automatic detection is held by the
    /// [`Theme`](crate::presentation::theme::Theme) side.
    pub fn backdrop_allowed(&self) -> bool {
        effect_allowed(&self.backdrop)
    }

    /// Whether in-app animations may run (#1421).
    ///
    /// Even if this is true, they stop under the system setting (`SPI_GETCLIENTAREAANIMATION`)
    /// and high contrast.
    pub fn animations_allowed(&self) -> bool {
        effect_allowed(&self.animations)
    }
}

/// The update check settings at startup (#803). The `[update_check]` section.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct UpdateCheckConfig {
    /// Whether to perform the check. `None`/unset is **enabled** (on by default). `false` stops
    /// it completely and no network communication takes place either.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// The time of the last attempted check (RFC 3339). It is used for the 24-hour interval
    /// decision and is rewritten by the app. It is the time of the "attempt", not of success or
    /// failure, so it is updated even when offline.
    #[serde(default)]
    pub last_checked: Option<String>,
}

/// The resident operation settings (#1441). The `[resident]` section.
///
/// Startup registration (auto launch at Windows sign-in) is not held here. The presence of the
/// value under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` is the truth, and the
/// settings panel reads and writes it directly through
/// [`crate::infrastructure::startup_registration`].
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct ResidentConfig {
    /// Whether the × button and minimize send the window to the system tray instead of closing
    /// it, and show a tray icon. `None`/unset is **disabled** (off by default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tray: Option<bool>,
    /// The chord string of the global hotkey that brings the window to the front (the same format
    /// as `[keybindings]`: `Ctrl` / `Alt` (+`Shift`) + key name). If unset or an empty string, it
    /// is not registered. Interpretation and validation are done by an upper layer; this only
    /// holds the string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotkey: Option<String>,
}

/// Color coding by extension (#865). The `[file_colors]` section.
///
/// Colors are held as `"#RRGGBB"` strings, and group names are keyed by the spelling of
/// [`FileTypeGroup::as_str`] (`executable` / `archive` / `image` / `video` / `audio` /
/// `document`).
///
/// **Both the enum and the color are held as strings** because writing just one unknown group
/// name or one broken color would fail the deserialization of the whole `AppConfig`, and
/// `ConfigRepository::load` would **return the settings entirely to the default** (the same
/// reason as `last_compress_format`). Items that cannot be interpreted are ignored individually
/// by the reader, and the colors of other groups and unrelated settings survive as they are.
///
/// [`FileTypeGroup::as_str`]: crate::domain::file_type_group::FileTypeGroup::as_str
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct FileColorConfig {
    /// Whether to change the text color per extension group. `None`/unset is **enabled** (on by
    /// default). With `false`, nothing is applied, including the [`light`](Self::light) /
    /// [`dark`](Self::dark) overrides, and it returns to the uniform theme-default text color.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Whether to dim items with the hidden attribute (`FILE_ATTRIBUTE_HIDDEN`). `None`/unset is
    /// **enabled** (on by default; following Explorer). It is independent of
    /// [`enabled`](Self::enabled), so the dimming alone can remain even when the color coding is
    /// turned off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dim_hidden: Option<bool>,
    /// Color overrides for the light theme. "Group name → `"#RRGGBB"`". Only the groups written
    /// replace the built-in defaults (groups not listed stay at the default).
    ///
    /// A BTreeMap keeps the key order stable and the TOML diff small (the same reason as
    /// `folder_views`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub light: Option<BTreeMap<String, String>>,
    /// Color overrides for the dark theme. The format is the same as [`light`](Self::light).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dark: Option<BTreeMap<String, String>>,
    /// Whether to show names built to deceive (#1372) in the warning color. `None`/unset is
    /// **enabled**.
    ///
    /// It works independently of [`enabled`](Self::enabled). Color coding is a matter of
    /// appearance preference, but this is a **display meant to prevent running the wrong file**,
    /// and it must not be silenced as collateral of turning the decoration off (the same shape as
    /// [`dim_hidden`](Self::dim_hidden) being independent of `enabled`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warn_suspicious_names: Option<bool>,
    /// Overrides the warning color in the light theme (`"#RRGGBB"`). `None` is the built-in
    /// default.
    ///
    /// It is not mixed into the [`light`](Self::light) map because the keys of that map are
    /// limited to the spellings of [`FileTypeGroup::as_str`], with the convention of "ignore and
    /// warn" for unknown keys. Putting something that is not an extension group in the same
    /// namespace would conflict with that convention.
    ///
    /// [`FileTypeGroup::as_str`]: crate::domain::file_type_group::FileTypeGroup::as_str
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspicious_light: Option<String>,
    /// Overrides the warning color in the dark theme. The format is the same as
    /// [`suspicious_light`](Self::suspicious_light).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspicious_dark: Option<String>,
    /// Whether to color the modified time by band of elapsed time (#1416). `None`/unset is
    /// **disabled**.
    ///
    /// This is the only one whose default is "disabled" because it targets **all files** —
    /// extension coloring applies only to the matching kinds and the warning for deceptive names
    /// only to rare names, whereas an elapsed-time band always applies to every row. Enabling it
    /// by default would change the look of every row in the list, so it is opt-in as the Issue
    /// specifies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_colors: Option<bool>,
    /// Overrides the color of each elapsed-time band in the light theme. "Band name →
    /// `"#RRGGBB"`".
    ///
    /// The band names are `day` / `week` / `month` / `older` (`AgeBand::as_str`). They are not
    /// mixed into the [`light`](Self::light) map because the keys of that map are limited to the
    /// spellings of [`FileTypeGroup::as_str`] (the same reason as `suspicious_light`).
    ///
    /// [`FileTypeGroup::as_str`]: crate::domain::file_type_group::FileTypeGroup::as_str
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_light: Option<BTreeMap<String, String>>,
    /// Overrides the color of each elapsed-time band in the dark theme. The format is the same as
    /// [`age_light`](Self::age_light).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_dark: Option<BTreeMap<String, String>>,
    /// Whether to color names by attribute (read-only, system, etc.) (#1438). `None`/unset is
    /// **disabled** (opt-in).
    ///
    /// The default is disabled, as with [`age_colors`](Self::age_colors), but for a different
    /// reason. This **overrides the color of the extension group on the name column**, so
    /// enabling it by default would silently change the existing reading "this color represents
    /// the kind". If the user themselves switched it on, they know the meaning of the colors
    /// has grown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribute_colors: Option<bool>,
    /// The rules for coloring by attribute (#1438). **The order is the evaluation order**, and
    /// the color of the first rule that matches is used.
    ///
    /// **Writing it replaces the built-in defaults entirely** (adding just one row is not
    /// possible). It is a table where order carries meaning, so if it were appended to the
    /// built-in defaults, the user could not decide where "the row I added" goes — the same
    /// judgment by which `[[open_rules]]` makes the order the evaluation order as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribute_rules: Option<Vec<AttributeRuleConfig>>,
    /// Whether to apply elapsed-time coloring (the bands of #1416) to the **created time column**
    /// too (#1438). `None`/unset is **disabled** (opt-in).
    ///
    /// The colors **are shared** with the modified time column through
    /// [`age_light`](Self::age_light) / [`age_dark`](Self::age_dark). The band colors express a
    /// single meaning, "new = warm color, old = cool color", and giving each column a separate
    /// color table would make the same band a different color depending on the column, breaking
    /// that meaning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_age_colors: Option<bool>,
}

/// One rule for coloring by attribute (#1438). `[[file_colors.attribute_rules]]`.
///
/// **Both the attribute name and the color are held as strings** for the same reason as
/// [`FileColorConfig`] — to avoid the deserialization of the whole `AppConfig` failing, and the
/// settings returning entirely to the default, from writing just one row with an unknown
/// attribute name or a broken color. A row that cannot be interpreted is discarded by the
/// reader (`FileColorTable::build`) for **that row only**.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct AttributeRuleConfig {
    /// The target attribute name. `readonly` / `hidden` / `system` / `archive` / `compressed` /
    /// `encrypted` (the spellings of `FileAttrKind::as_str`). A row where it is missing or the
    /// spelling is unknown is discarded.
    ///
    /// **`archive` is the "archive attribute"** (`FILE_ATTRIBUTE_ARCHIVE`), a different thing
    /// from the `archive` (the archive group) written as a key of [`FileColorConfig::light`].
    /// They belong to different maps, so they do not collide as keys, but the same spelling
    /// carries two meanings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attr: Option<String>,
    /// The color used in the light theme (`"#RRGGBB"`). `None` is the built-in default attribute
    /// color.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub light: Option<String>,
    /// The color used in the dark theme. The format is the same as [`light`](Self::light).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dark: Option<String>,
}

/// Item state overlays (#479). The `[overlays]` section.
///
/// The source of the state ([`OverlayProvider`]) **touches external processes and the network**,
/// as Git does, so one switch that stops it entirely is provided. Switching per individual
/// provider will be added once there are two or more providers (splitting an axis that has only
/// one member now would just add settings without widening what can be chosen).
///
/// [`OverlayProvider`]: crate::application::overlay_provider::OverlayProvider
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct OverlayConfig {
    /// Whether to show the state badges. `None`/unset is **enabled** (on by default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// The `[tags]` section for file tags (#641 / #1317).
///
/// The **definitions and assignments of tags themselves are not placed in `config.toml`**. The
/// settings are written back as a whole on exit (#1289 / #1290), so mixing in an assignment
/// table whose size grows would take the tags down with it the one time the settings fall to the
/// default. The actual data is held by `tags.toml` next to the exe
/// ([`TagRepository`](crate::infrastructure::tag_repository::TagRepository)), and what is here
/// is only whether to display them.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct TagConfig {
    /// Whether to show tag badges and the tag column. `None`/unset is **enabled** (on by
    /// default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// Incremental search with migemo support (#864). The `[migemo]` section.
///
/// **The dictionary is not bundled.** The standard dictionary of C/Migemo is GPL, generated from
/// the SKK dictionary, and the app is MIT (#1511), so it cannot be included in the distribution.
/// So it is enabled only when the user points to a dictionary they placed with
/// [`dict_path`](Self::dict_path). For where to get a dictionary, see
/// `docs/dev/development/migemo_dictionary.md`.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(default)]
pub struct MigemoConfig {
    /// Whether to use migemo. `None`/unset is **enabled** (on by default).
    ///
    /// It is for turning it off temporarily without erasing the dictionary path. When disabled,
    /// the dictionary is not loaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// The path of the dictionary file. `None`/unset or blank means "no dictionary", and
    /// incremental search works with the ASCII prefix match as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dict_path: Option<String>,
}

impl MigemoConfig {
    /// Whether migemo is enabled. Unset is treated as enabled (on by default).
    ///
    /// Even if enabled, nothing happens without [`dict_path`](Self::dict_path). "Whether it is
    /// enabled" and "whether there is a dictionary" are separate, and the settings dialog shows
    /// the two separately.
    pub fn is_enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }
}

/// The launch modifier keys of incremental search (#1380). The `[incremental_search]` section.
///
/// The value is a non-empty combination of `Ctrl`/`Alt`/`Shift` (case-insensitive, any order,
/// `Control` allowed as an alias, the same modifier tokens as the chord strings of
/// `[keybindings]`), or `"none"`/`""` meaning disabled. **It is held as a string, not an
/// enum** — even a misspelling makes only that value fall to the default and does not drag the
/// deserialization of the whole `AppConfig` down with it (the same reason as #1446).
/// Interpretation is done by
/// [`IncrementalSearchKeys::from_config`](crate::presentation::keyboard::binding::IncrementalSearchKeys::from_config).
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(default)]
pub struct IncrementalSearchConfig {
    /// The launch modifier for the forward direction (next candidate). `None`/unset is the
    /// default `Shift` (#2585). The one exception: when `backward` is written as `Shift` (the
    /// combination of the new default), unset applies the previous default `Ctrl` instead, so
    /// that a config written before #2585 keeps its backward binding — see
    /// [`IncrementalSearchKeys::from_config`](crate::presentation::keyboard::binding::IncrementalSearchKeys::from_config).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward: Option<String>,
    /// The launch modifier for the backward direction (previous candidate). `None`/unset is the
    /// default `Ctrl+Shift`. When forward and backward both end up bound to the same modifier
    /// combination (written or default), backward is disabled with a warning; both being
    /// disabled (`"none"`) is not a collision and warns nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backward: Option<String>,
    /// The method of deciding a match (#1469). `"prefix"` (the default, prefix match) or
    /// `"substring"` (substring match). **It is held as a string, not an enum** — the reason is
    /// the same as for [`forward`](Self::forward). Interpretation is done by
    /// [`IncrementalMatchMode::from_config`](crate::application::incremental_matcher::IncrementalMatchMode::from_config).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_mode: Option<String>,
}

/// Execution of `search://` (#651). The `[search]` section.
///
/// `everything`: whether, if Everything is resident, a search of a local folder is answered from
/// its index. `None`/unset is **enabled** (nothing changes in an environment without Everything
/// — without an index it falls back to a scan).
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(default)]
pub struct SearchConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub everything: Option<bool>,
}

impl SearchConfig {
    pub fn is_everything_enabled(&self) -> bool {
        self.everything.unwrap_or(true)
    }
}

/// The default number of items at which a confirmation is inserted before launching.
///
/// The thresholds of other file managers that were used as references are 16 for As/R and 10 for
/// One Commander 3.108.0 (a preliminary survey for #1371). The default leans toward the lower
/// side because what this gate guards against is an **external launch that cannot be undone** —
/// too many confirmations can be turned off with `0`, but the 30 processes that were not
/// confirmed can only be closed afterwards.
///
/// **`[editor]` (#1490) and `[user_command]` (#1345) use the same value.** What they guard is
/// the same (external processes started at once), so giving only one a different default would
/// create an unexplainable difference: "`E` asked but the user command did not".
pub const DEFAULT_LAUNCH_CONFIRM_THRESHOLD: i64 = 10;
/// The upper limit of the number of items at which a confirmation is inserted before launching.
/// Beyond this it is equivalent to "effectively no confirmation", so even a value off by orders
/// of magnitude is capped here.
pub const MAX_LAUNCH_CONFIRM_THRESHOLD: i64 = 100_000;

/// The default value (%) of [`PaneConfig::inactive_opacity`].
pub const DEFAULT_INACTIVE_PANE_OPACITY: i64 = 80;
/// The lower limit (%) of [`PaneConfig::inactive_opacity`]. It is never made darker than this.
pub const MIN_INACTIVE_PANE_OPACITY: i64 = 50;

/// How panes are shown (#1429). The `[panes]` section.
///
/// In two-pane operation, which one is the target of operations can be told only from the focus
/// frame and the shade of the selection color. A switch that uniformly dims the contents of the
/// inactive side is placed here (equivalent to File Pilot's `Inactive Panel Contents Opacity`).
///
/// **Off by default.** Dimming is a decoration in the direction of "making things harder to
/// see", so it is an opt-in that leaves the current appearance unchanged. Under high contrast it
/// has no effect regardless of the setting (the "do not go through compositing" rule of
/// `docs/dev/specs/ui/theme.md` §2.5.1).
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct PaneConfig {
    /// Whether to dim the contents of the inactive pane. `None`/unset is **disabled** (off by
    /// default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dim_inactive: Option<bool>,
    /// The opacity (%) after dimming. `None`/unset is [`DEFAULT_INACTIVE_PANE_OPACITY`]. It is
    /// clamped to [`MIN_INACTIVE_PANE_OPACITY`]–100 (100 is equivalent to no dimming). It is not
    /// referenced when [`dim_inactive`](Self::dim_inactive) is false.
    ///
    /// The type is `i64` (= the TOML integer itself) rather than `u8` so that even if `-5` or
    /// `1000` is written, only this key is absorbed by clamping. With a narrow type, one
    /// out-of-range row would fail the deserialization of the whole `AppConfig`, and
    /// `ConfigRepository::load` would **return the settings entirely to the default** (the same
    /// reason as `last_compress_format`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inactive_opacity: Option<i64>,
}

/// Registration of the view-only app (viewer) (#855 / #1384). The `[viewer]` section.
///
/// # Why the container for dispatch is placed in `[viewer]` (#1384)
///
/// Dispatch by extension overlaps with #1358's "generic open-with app table", but **the place
/// that decides where `V` opens is this one place**. If "another table that `V` also refers to"
/// were added to a structure where `[viewer]` (`V`) and [`EditorConfig`] (`E`) are already split
/// per command, both the user and the code would have to think each time about which one wins.
/// What #1358 handles is the `X`/Enter side ([`AppConfig::open_rules`]) and the narrowing of
/// [`UserCommandConfig`], and what is shared is not the container but **the rule type and the
/// matcher** ([`LaunchRuleConfig`] and
/// [`NameMatcher`](crate::domain::name_matcher::NameMatcher)).
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct ViewerConfig {
    /// The **prefix** of the command line that launches the viewer. `None`/unset or whitespace
    /// only means "not registered", and pressing `V` does not launch anything but tells the
    /// user with a toast.
    ///
    /// It is also the fallback when none of [`rules`](Self::rules) matches (#1384).
    ///
    /// Not only the path of the executable but also arguments can be written (e.g.
    /// `"C:\\Program Files\\Notepad++\\notepad++.exe" -multiInst`). At launch this string is
    /// placed **as it is** at the head of the command line, and the quoted path of the target
    /// file is appended at the end
    /// ([`external_app_launch`](crate::infrastructure::external_app_launch)). Therefore quoting
    /// on the prefix side is the user's responsibility, and an executable whose path contains
    /// spaces must be wrapped in `"` by the user (when chosen with "Browse…" in the settings
    /// dialog, it is wrapped automatically when necessary).
    #[serde(default)]
    pub command: Option<String>,
    /// Dispatch by extension pattern (#1384). The order of `[[viewer.rules]]` **is the
    /// evaluation order**, and the prefix of the first row that matches from the top launches.
    /// If none matches, it falls back to [`command`](Self::command).
    ///
    /// Interpretation (how patterns are read, how incomplete rows are handled, the evaluation
    /// order) is held by [`ViewerDispatch`](crate::application::viewer_rules::ViewerDispatch)
    /// alone. This only carries the raw value, and `None`/unset means "no dispatch = the behavior
    /// before #1384" (the same policy as [`IconConfig`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<Vec<LaunchRuleConfig>>,
}

/// One launch dispatch entry (#1384 / #1358 / #1919). One element of `[[viewer.rules]]` and
/// `[[open_rules]]`.
///
/// The destinations a row holds are **not necessarily one** (#1919). If `commands` is written
/// after `command`, a file matching that row lets the user choose the destination from a
/// selection menu at run time. The order is assembled in one place by
/// [`commands`](Self::commands).
///
/// **The container is not shared, but the row type is.** The place that decides where `V` opens
/// (`[viewer]`) and the place that decides where `X` / Enter open (`[[open_rules]]`) must be
/// separate (see the doc of [`ViewerConfig`]), but if even the shape of a row, "which pattern
/// opens with which prefix", were made separate, there would be a difference the user cannot
/// explain: the same notation works on only one side. That is why `Viewer` is not kept in the
/// type name, and the keys serde sees (`patterns` / `command`) are unchanged from #1384.
///
/// A row lacking the pattern, and **a row with not even one usable prefix, is dropped from the
/// execution targets** ([`is_runnable`](Self::is_runnable)). It is not judged by whether
/// `command` is present — a row with `command` emptied and written only in `commands` also has
/// destinations (#1919). The settings dialog can save a half-typed registration as it is (a row
/// mid-edit is not erased), so the decision that prevents "a registration that cannot be chosen
/// from taking part in the dispatch" is gathered into [`AppConfig::viewer_rules`] /
/// [`AppConfig::open_rules`] in one place (the same policy as [`UserCommandConfig`]).
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchRuleConfig {
    /// The target file name pattern (`*.log;*.txt`).
    ///
    /// How it is read is **identical to the instant filter (`/`)** — if it contains `*` / `?`,
    /// it is a mask against the whole file name and multiple masks separated by `;` are ORed; if
    /// it does not, it is **a substring match exactly as written**
    /// ([`NameMatcher`](crate::domain::name_matcher::NameMatcher)). Reading it differently only
    /// here would make the same `img[0-9]?.txt` mean different things in filtering and in
    /// dispatch.
    ///
    /// **`;` works as a separator only for a mask.** `"log;txt"` is not "`log` or `txt`" but a
    /// substring match of the sequence `log;txt`, and effectively matches no file.
    #[serde(default)]
    pub patterns: Option<String>,
    /// The **prefix** of the command line launched when this row matches. The notation is
    /// identical to [`ViewerConfig::command`] (arguments can be written / quoting on the prefix
    /// side is the user's responsibility / the quoted target path is appended at the end).
    ///
    /// The second and later ones are held by [`commands`](Self::commands). **This field is the
    /// first one**, and a row that registers only one produces exactly the same TOML as in
    /// #1358.
    #[serde(default)]
    pub command: Option<String>,
    /// The **second and later** prefixes assigned to the same row (#1919). The notation is
    /// identical to [`command`](Self::command).
    ///
    /// When there are two or more, a file matching that row lets the user choose the destination
    /// from a **selection menu at run time** (the same for `X` / Enter / double-click and `V`).
    /// The order is the order of the menu, and [`command`](Self::command) always comes first.
    ///
    /// **It follows `command` rather than replacing it.** If only one of the two were looked at,
    /// one would be silently ignored in a row that wrote both — to avoid creating "I wrote it
    /// but it has no effect", the order of destinations is assembled in one place by
    /// [`commands`](Self::commands).
    ///
    /// Unset and an empty array mean the same thing (no additional destinations), so on writing
    /// out the key is removed ([`is_blank_command_list`]). **`Option::is_none` is not enough** —
    /// if a config where `commands = []` was written by hand is opened and saved in the settings
    /// dialog, a key that carries no meaning would remain as it is.
    #[serde(default, skip_serializing_if = "is_blank_command_list")]
    pub commands: Option<Vec<String>>,
}

/// Whether to omit the `commands` key when writing out (#1919). Both unset and an empty array
/// are omitted.
///
/// An empty array may be omitted because this field **carries only additional destinations**.
/// The circumstances differ from writing out the array of `[[open_rules]]` itself
/// (`AppConfig::open_rules`) empty — that one has to distinguish "deleted everything" from
/// "never written" (removing the key would leave the old value), whereas here the whole row is
/// rewritten, so no key = no additional destinations can be read uniquely.
fn is_blank_command_list(commands: &Option<Vec<String>>) -> bool {
    commands.as_ref().is_none_or(Vec::is_empty)
}

impl LaunchRuleConfig {
    /// The pattern with leading and trailing whitespace dropped. `None` for blank or
    /// whitespace-only.
    pub fn patterns(&self) -> Option<&str> {
        Self::non_empty(self.patterns.as_deref())
    }

    /// The first prefix with leading and trailing whitespace dropped. `None` for blank or
    /// whitespace-only. Whitespace in between separates arguments and is kept.
    ///
    /// When the sequence including the second and later ones is needed, use
    /// [`commands`](Self::commands).
    pub fn command(&self) -> Option<&str> {
        Self::non_empty(self.command.as_deref())
    }

    /// The **sequence** of destinations this row can open (#1919). [`command`](Self::command) is
    /// first, and each element of the [`commands`](Self::commands) field follows it.
    ///
    /// Blank and whitespace-only elements are dropped (the same convention as `command`), so what
    /// is returned is **only usable prefixes**. The decision that a selection menu appears at run
    /// time when there are two or more is made by the length of this sequence — counting a
    /// whitespace-only row would make "a menu appear although only one is written", so the
    /// removal is done in this one place.
    pub fn commands(&self) -> Vec<&str> {
        self.command()
            .into_iter()
            .chain(
                self.commands
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|command| Self::non_empty(Some(command.as_str()))),
            )
            .collect()
    }

    /// Whether this row can be used for dispatch (whether it has a pattern and at least one
    /// usable prefix).
    ///
    /// **It is not judged by whether `command` is present.** A row that writes only the second
    /// and later ones (with `command` emptied and the destinations listed in `commands`) also
    /// has destinations, so dropping it would become "saved but has no effect".
    pub fn is_runnable(&self) -> bool {
        self.patterns().is_some() && !self.commands().is_empty()
    }

    fn non_empty(value: Option<&str>) -> Option<&str> {
        value.map(str::trim).filter(|v| !v.is_empty())
    }
}

/// The external diff tool specification (#1382). The `[diff]` section.
///
/// It is the same "single prefix" as [`EditorConfig`], and the absolute paths of the left and
/// right sides are appended after it, quoted one each (e.g.
/// `command = '"C:\Program Files\WinMerge\WinMergeU.exe" /u /e'`).
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffConfig {
    /// The prefix of the command line that launches the diff tool. `None`/unset or
    /// whitespace-only means "no explicit specification" (folded by `diff_command`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

/// The explicit specification of the editor opened by `E` (edit), and how multiple selection is
/// handled (#1490). The `[editor]` section.
///
/// # Why it is the same "single prefix" as [`ViewerConfig`]
///
/// There are two styles for dividing the responsibility of quoting — the viewer (#855) is "place
/// the prefix as it is, and only the trailing path is quoted by us", while the user command
/// (#867) is "hold the executable and the arguments separately, and all quoting is on us". The
/// latter is needed because **the user must decide the insertion position** (`-diff $F $O`),
/// whereas an editor needs only to have the path appended at the end. So the former is taken.
/// A different way of writing the registration for `V` and `E` would be a burden on the user.
///
/// # Why the default for multiple selection ([`multiple`](Self::multiple)) keeps the status quo
///
/// `E` was consistently "the one row under the cursor" up to #1886, and a user who presses `E`
/// with items checked expects the cursor row to open. Changing the default would **silently
/// change the behavior of environments whose settings were never touched**. Multiple selection
/// is made reachable only by users who set it.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct EditorConfig {
    /// The **prefix** of the command line that launches the editor. `None`/unset or
    /// whitespace-only means "no explicit specification", and `E` goes to the Windows `edit`
    /// verb as before.
    ///
    /// The notation is identical to [`ViewerConfig::command`] (arguments can be written /
    /// quoting on the prefix side is the user's responsibility / the quoted target path is
    /// appended at the end).
    #[serde(default)]
    pub command: Option<String>,
    /// The behavior with multiple selection. `"focused"` (the default; the one row under the
    /// cursor) / `"together"` (open everything checked in a single launch) / `"separate"` (open
    /// them one by one separately). An unknown string falls back to the default.
    ///
    /// **`"together"` holds only when [`command`](Self::command) is explicitly specified.** The
    /// `edit` verb (`ShellExecuteW`) accepts only one file at a time, so without an explicit
    /// specification it behaves the same as `"separate"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multiple: Option<String>,
    /// If the number of targets is **at least** this count, a confirmation dialog is shown before
    /// launching (#1371). `None`/unset is the default [`DEFAULT_LAUNCH_CONFIRM_THRESHOLD`], and
    /// `0` means "do not confirm".
    ///
    /// What is counted is **the number of targets**, not the number of processes started. Even
    /// with the single process of `"together"`, passing 500 items is still an accident.
    ///
    /// The type is `i64` (= the TOML integer itself) rather than `usize` so that even if `-5` is
    /// written, only this key is absorbed by clamping (the same reason as
    /// [`PaneConfig::inactive_opacity`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_threshold: Option<i64>,
}

/// Settings that apply to all user-defined external commands as a whole (#1345). The
/// `[user_command]` section.
///
/// The settings per registration are held by [`UserCommandConfig`] (an element of
/// `[[user_commands]]`). This holds only what "works the same whichever registration it is
/// launched from".
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct UserCommandOptionsConfig {
    /// If the number of launches is **at least** this count, a confirmation dialog is shown
    /// before launching (#1345 / #1371). `None`/unset is the default
    /// [`DEFAULT_LAUNCH_CONFIRM_THRESHOLD`], and `0` means "do not confirm".
    ///
    /// The type is `i64` (= the TOML integer itself) rather than `usize` for the same reason as
    /// `[editor]`: so that even if `-5` is written, only this key is absorbed by clamping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_threshold: Option<i64>,
}

/// The behavior when `E` is pressed with multiple items selected (#1490). The interpreted form of
/// [`EditorConfig::multiple`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EditorMultiple {
    /// Open only the one row under the cursor (the default; the behavior up to #1886).
    #[default]
    Focused,
    /// Open everything checked in **a single launch**. An explicitly specified editor is
    /// required.
    Together,
    /// Open everything checked **one by one, separately**.
    Separate,
}

impl EditorMultiple {
    /// Interprets the string of `[editor] multiple`. An unknown value or unset is the default
    /// ([`Focused`](Self::Focused)).
    ///
    /// The interpretation is gathered here so that the settings panel (combo box selection ↔
    /// string) and the executing side look at **the same table**. If they were written
    /// separately, "I set it but it has no effect" would appear quietly when only one side's
    /// spelling changes.
    pub fn from_config_value(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("together") => Self::Together,
            Some("separate") => Self::Separate,
            _ => Self::Focused,
        }
    }

    /// The string written out to the config. The inverse of
    /// [`from_config_value`](Self::from_config_value).
    pub fn as_config_value(self) -> &'static str {
        match self {
            Self::Focused => "focused",
            Self::Together => "together",
            Self::Separate => "separate",
        }
    }
}

/// The keyboard layout that selects the layout differences of the default key bindings (#1529).
/// The interpreted form of [`AppConfig::keyboard_layout`].
///
/// The binding table is held by virtual key code, so all that changes with the layout is the
/// engraving and position of symbol keys. The default table (`binding::BINDINGS`) assumes JIS,
/// and for US only those differences are swapped in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyboardLayout {
    /// The Japanese (JIS) layout. The default table itself. A layout that is neither JIS nor US
    /// is also drawn to this (the behavior of the default table is not changed).
    #[default]
    Jis,
    /// The English (US / ANSI) layout.
    Us,
}

impl KeyboardLayout {
    /// Interprets the string of `keyboard_layout`. An unknown value or unset is
    /// [`Jis`](Self::Jis).
    pub fn from_config_value(value: Option<&str>) -> Self {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("us") => Self::Us,
            _ => Self::Jis,
        }
    }

    /// The string written out to the config. The inverse of
    /// [`from_config_value`](Self::from_config_value).
    pub fn as_config_value(self) -> &'static str {
        match self {
            Self::Jis => "jis",
            Self::Us => "us",
        }
    }
}

/// One named preset for batch rename (#1452). One element of `[[batch_rename_presets]]`.
///
/// It holds the dialog's whole input as it is (the choice of operation and all the parameters of
/// that operation). **It is put in a single flat struct rather than split into a separate type
/// per operation** — every value the user filled in while switching operations is "the contents
/// of that preset", and having all of them come back when it is called is what is expected
/// (it would be surprising for the sequence fields to be empty after calling a replace preset and
/// then switching to sequence).
///
/// **The choices are held as strings, not enums.** If serde were to judge an enum, a single value
/// with a different spelling, or a single choice that disappeared in the future, would fail the
/// deserialization of the whole `AppConfig`, and the settings that fell to the default would
/// overwrite the original on the next save (#1446; the same reason as `last_compress_format`).
/// The re-reading and the fallback to the default are held by the batch rename dialog that
/// actually uses these values — which spellings are valid is the dialog's choices themselves, so
/// the domain side only keeps the strings.
///
/// Note that **the container is not shared with [`MarkPatternPresetConfig`] (#1487) or
/// [`SavedFilterConfig`] (#1451).** All three have in common only the "name", and the contents
/// (this struct / a pattern string plus switches / a search condition expression) are unrelated
/// to one another. Mixing them into one array would let a schema change of one drag in the
/// loading of the other (the surface of #1446 above would widen). Only the manners of a named
/// list (an empty name is not registered, the same name overwrites, the order is the save order)
/// are common to the three, so they were extracted into
/// [`named_presets`](crate::domain::named_presets) when the second request (#1487) came.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(default)]
pub struct BatchRenamePresetConfig {
    /// The name shown in the drop-down. A registration with a blank name is not shown in the
    /// list (it would be an item that cannot be chosen).
    pub name: Option<String>,
    /// The name template (a string containing tokens such as `{name}` / `{counter}`, #1386).
    /// **If present, it is the new format** (a composite model that applies name, replace,
    /// padding and letter case at the same time); if absent, it is read as the old format from
    /// `operation`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_template: Option<String>,
    /// The choice of operation in the old format (before #1386) (`"replace"` / `"sequence"` /
    /// `"pad"` / `"case"`). Read-only; it is not written on save. Unset or unknown is treated as
    /// replace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
    /// Which part of the name the rule applies to (`"stem"` / `"full-name"`). Unset or unknown is
    /// treated as `"stem"` (= the extension is not included in the target). It corresponds to the
    /// checkbox common to all operations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension_scope: Option<String>,
    /// The search string of the replace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<String>,
    /// The replacement string of the replace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace: Option<String>,
    /// How the search string is interpreted (`"fixed"` / `"wildcard"` / `"regex"`). Unset or
    /// unknown is treated as `"fixed"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_mode: Option<String>,
    /// Whether the replace is case-insensitive. Unset is false (= case-sensitive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_case: Option<bool>,
    /// The sequence number prefix in the old format (before #1386). Read-only; it is not written
    /// on save.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_prefix: Option<String>,
    /// The sequence number suffix in the old format (before #1386). Read-only; it is not written
    /// on save.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_suffix: Option<String>,
    /// The start value of the sequence number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_start: Option<u64>,
    /// The increment of the sequence number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_step: Option<u64>,
    /// The number of zero-padded digits of the sequence number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_width: Option<u64>,
    /// Whether to enable the digit-alignment step (#1386). Unset is false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pad_enabled: Option<bool>,
    /// Whether the digit-alignment width automatically follows the largest number of digits in the
    /// batch. Unset is true (= automatic).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pad_auto: Option<bool>,
    /// The fixed number of digits for alignment (used only when `pad_auto` is false).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pad_width: Option<u64>,
    /// The target of the digit alignment (`"all"` / `"first"` / `"last"` / `"nth"`). Unset or
    /// unknown is treated as `"all"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pad_target: Option<String>,
    /// n when `pad_target = "nth"` (**1-based**). Not used for other targets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pad_nth: Option<u64>,
    /// The kind of letter-case conversion (`"none"` (no change) / `"upper"` / `"lower"` /
    /// `"title"`). In the new format, unset or unknown is treated as `"none"`. In the old format
    /// (`operation = "case"`), unset or unknown is treated as `"upper"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_mode: Option<String>,
}

impl NamedPreset for BatchRenamePresetConfig {
    fn preset_name(&self) -> &str {
        self.name.as_deref().unwrap_or_default()
    }
    fn set_preset_name(&mut self, name: String) {
        self.name = Some(name);
    }
}

/// One named preset for pattern marks (#1487). One element of `[[mark_pattern_presets]]`.
///
/// The contents are the same **raw single line** (switches included) that is typed into the input
/// field of `G`. The parse result is not broken down and held so that, when a syntax is added,
/// the config-side schema does not have to be chased; the validity of the notation is judged by
/// [`MarkPatternSpec`] when it is called — keeping **what can be written in the settings**
/// separate from **what can be executed** means the list itself can be opened even if there is a
/// registration whose syntax cannot be read.
///
/// For why the container is not shared with [`BatchRenamePresetConfig`], see the note there. Only
/// the handling of names (an empty name is not registered, the same name overwrites, the order is
/// the save order) is shared through [`named_presets`](crate::domain::named_presets).
///
/// [`MarkPatternSpec`]: crate::application::mark_pattern::MarkPatternSpec
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(default)]
pub struct MarkPatternPresetConfig {
    /// The name shown in the popup. A registration with a blank name is not shown (it would be an
    /// item that cannot be chosen).
    pub name: Option<String>,
    /// The single pattern line to apply (such as `-D *.txt` / `m/^img\d+/`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
}

impl MarkPatternPresetConfig {
    /// The single line to put in the input field (an empty string if unset).
    pub fn pattern(&self) -> &str {
        self.pattern.as_deref().unwrap_or_default()
    }
}

impl NamedPreset for MarkPatternPresetConfig {
    fn preset_name(&self) -> &str {
        self.name.as_deref().unwrap_or_default()
    }
    fn set_preset_name(&mut self, name: String) {
        self.name = Some(name);
    }
}

/// One named preset for saveable filters (#1451). One element of `[[saved_filters]]`.
///
/// The contents are a **raw single line in the same token grammar** as the instant filter /
/// search (`docs/dev/specs/features.md` §3). The parse result is not broken down and held for the
/// same reason as [`MarkPatternPresetConfig`] — the config-side schema does not have to be
/// chased when a syntax is added, and the list itself can be opened even if there is one
/// registration whose syntax cannot be read. The validity of the syntax is judged by
/// `ItemCondition` / `SearchQuery` when it is called.
///
/// For why the container is not shared with [`BatchRenamePresetConfig`] /
/// [`MarkPatternPresetConfig`], see the note on [`BatchRenamePresetConfig`]. Only the handling of
/// names (an empty name is not registered, the same name overwrites, the order is the save order)
/// is shared through [`named_presets`](crate::domain::named_presets).
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(default)]
pub struct SavedFilterConfig {
    /// The name shown in the list. A registration with a blank name is not shown (it would be an
    /// item that cannot be chosen).
    pub name: Option<String>,
    /// The single condition expression line to apply (such as
    /// `*.jpg size:>=1MB after:2026-01-01`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
}

impl SavedFilterConfig {
    /// The condition expression to put in the input field (an empty string if unset).
    pub fn query(&self) -> &str {
        self.query.as_deref().unwrap_or_default()
    }
}

impl NamedPreset for SavedFilterConfig {
    fn preset_name(&self) -> &str {
        self.name.as_deref().unwrap_or_default()
    }
    fn set_preset_name(&mut self, name: String) {
        self.name = Some(name);
    }
}

/// One registration of a user-defined external command (#867). One element of
/// `[[user_commands]]`.
///
/// Whereas the viewer ([`ViewerConfig`]) is "a single prefix string", this holds the executable
/// and the arguments separately. The arguments are a template into which the target files are
/// inserted by macros (`$F` / `$MF` …), because the user must be able to decide **where to insert
/// them** (it is not necessarily at the end, as in `-diff $F $O`). Quoting is done by the
/// assembling side ([`user_command_launch`]), so there is no need to write `"` in the template.
///
/// [`user_command_launch`]: crate::infrastructure::user_command_launch
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct UserCommandConfig {
    /// The display name shown in the launcher. A registration with a blank name is not shown in
    /// the list (it would be an item that cannot be chosen).
    #[serde(default)]
    pub name: Option<String>,
    /// An English-word name for naming it from the command palette (`:`) and `[keybindings]`
    /// (#1344).
    ///
    /// If unset or blank, it is for the `Ctrl+U` launcher only, as before, and appears neither
    /// in the palette nor in key bindings (it is not made mandatory, so that existing settings
    /// keep working unchanged).
    ///
    /// The decision to accept it is made not here but by
    /// [`command_registry::user_entries`](crate::presentation::command_registry::user_entries) —
    /// both the convention for the word form and the collision check against built-in commands
    /// cannot be decided without knowing the word space on the built-in side. What the domain
    /// holds is only the string itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    /// The path of the executable (`C:\tools\diff.exe`) or a name on PATH (`notepad.exe`). Even
    /// if it contains spaces, the user does not need to quote it — the assembling side wraps it as
    /// one argument. Write only one of this and [`steps`](Self::steps) (#1536).
    #[serde(default)]
    pub program: Option<String>,
    /// The argument template (the macros of [`user_command`](crate::domain::user_command) can be
    /// used). Unset or blank means "no arguments".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<String>,
    /// The template for the working directory. Unset or blank is the same as NextFiler (= not
    /// specified). The target is passed as an absolute path, so it normally works without
    /// specifying one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    /// The file name pattern of the targets for which this registration is shown (#1358). If
    /// unset or blank, it is **always shown** (= the behavior before #1358).
    ///
    /// How it is read is identical to [`LaunchRuleConfig::patterns`] (`NameMatcher`). The
    /// Issue's original proposal was an array of extensions, `extensions = ["png", "jpg"]`, but
    /// it was aligned to this one so as to **keep a single way of writing name filtering in the
    /// app** — to avoid the same `img[0-9]?.txt` meaning different things in the instant filter,
    /// in dispatch and in the launcher.
    ///
    /// **Filtering applies only where candidates are listed** (the `Ctrl+U` launcher and the
    /// right-click menu of `context_menus`). A launch named through an alias or a key binding
    /// is not filtered — since the user is naming that registration, going silently unresponsive
    /// because of the target's name would be harder to explain.
    ///
    /// It is a **separate field from [`when`](Self::when), combined with AND** (if both are
    /// written, it is shown only for targets that satisfy both).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patterns: Option<String>,
    /// The item condition that narrows the targets for which this registration is shown (#1736).
    /// If unset or blank, it is **always shown**.
    ///
    /// Write it in the search token grammar of
    /// [`ItemCondition`](crate::application::item_condition::ItemCondition) (`type:image` /
    /// `size:>1MB` / `attr:hidden` / dates / name masks). It is a **separate field from
    /// [`patterns`](Self::patterns) (#1358, `NameMatcher` alone), combined with AND** —
    /// `patterns` is a light filter on the name only, whereas this is a condition expression
    /// that includes metadata, aligned to the existing `ItemCondition` so as not to add another
    /// language for writing conditions in the app (#1474).
    ///
    /// The target is the same set as `$MF`, unlike [`patterns`](Self::patterns) (the name of the
    /// one item that was clicked) — the launcher and the list's right-click show it only when
    /// **all** of the checked items (or the cursor row if none) match. In the tree and tabs, the
    /// place the clicked node points to is matched as "name + folder", and registrations whose
    /// condition includes size, date or attributes are not shown there (because the entity is not
    /// read). It is not shown where there is no target (the blank area of the list).
    ///
    /// Parsing is done when deciding whether to list it, and the whole `config.toml` is not
    /// dropped because of a single mistyped `when` (#1446). **An unreadable value (one that
    /// writes only `content:` / `tag:` and the like, so that the `ItemCondition` becomes empty)
    /// is treated as no filtering** — with the same leniency as whitespace-only `patterns`, to
    /// avoid the accident of losing any clue for fixing it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    /// The right-click menus in which this registration is shown (#1440). Write it like
    /// `["item", "background"]`.
    ///
    /// If unset or an empty array, it is for the `Ctrl+U` launcher only, as before, and does not
    /// appear in right-click menus (so that existing settings keep working unchanged).
    ///
    /// **It is held as a sequence of strings, not `Vec<ContextMenuScope>`.** If serde were to
    /// judge it, a single misspelling would fail parsing of the whole `config.toml`, and the
    /// settings that fell to the default would overwrite the original on the next save (#1446).
    /// The re-reading is done by
    /// [`parse_context_menus`](crate::domain::user_command::parse_context_menus), which drops only
    /// unknown spellings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_menus: Option<Vec<String>>,
    /// Launch once for each checked item (#1345). Unset or `false` launches **only once** as
    /// before (`$MF` passes all items to one process).
    ///
    /// Only a registration that uses **a macro tied to an item** (`$F` / `$N` / `$MF`) iterates.
    /// Launching a registration whose macros point at no item N times would make every launch
    /// unrelated to that item, and only N identical processes would line up. The decision is made
    /// by [`CommandMacro::is_per_item`](crate::domain::user_command::CommandMacro::is_per_item).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_item: Option<bool>,
    /// Instead of an external program, lists the names of built-in commands and runs them in
    /// order (#1536). Write it like `["select-all", "clipboard-copy"]`.
    ///
    /// Write **only one** of this and [`program`](Self::program). A registration that writes both
    /// cannot be run ([`is_runnable`](Self::is_runnable)) — if we guessed which one was meant to
    /// run, something different from the name the user sees would run.
    ///
    /// Matching of names (whether they exist among the built-in commands) is not checked here.
    /// It is [`command_registry`](crate::presentation::command_registry) that holds the word
    /// space (the same as `alias`). Only built-in commands can be written, and aliases of user
    /// commands cannot — so that a sequence naming itself does not recurse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<String>>,
}

impl UserCommandConfig {
    /// The display name with leading and trailing whitespace dropped. `None` if blank.
    pub fn display_name(&self) -> Option<&str> {
        Self::non_empty(self.name.as_deref())
    }

    /// The alias with leading and trailing whitespace dropped (#1344). `None` if blank.
    ///
    /// **Neither whether the word form is correct nor whether it collides with a built-in is
    /// checked here** (that is the job of `command_registry`).
    pub fn alias(&self) -> Option<&str> {
        Self::non_empty(self.alias.as_deref())
    }

    /// The executable with leading and trailing whitespace dropped. `None` if blank.
    pub fn program(&self) -> Option<&str> {
        Self::non_empty(self.program.as_deref())
    }

    /// The argument template. Unset or blank is `""` (no arguments). **Whitespace in between
    /// separates arguments and is kept**.
    pub fn args(&self) -> &str {
        self.args.as_deref().map(str::trim).unwrap_or_default()
    }

    /// The template for the working directory. `None` if unset or blank.
    pub fn working_dir(&self) -> Option<&str> {
        Self::non_empty(self.working_dir.as_deref())
    }

    /// The file name pattern that narrows the targets for which it is listed (#1358). `None` if
    /// unset or blank = always listed.
    ///
    /// **Whether it is readable (whether it passes `NameMatcher`) is not checked here.** If it
    /// were mixed into `is_runnable`, merely mistyping the pattern would make the registration
    /// itself vanish from the launcher, leaving no clue for fixing it.
    pub fn patterns(&self) -> Option<&str> {
        Self::non_empty(self.patterns.as_deref())
    }

    /// The item condition that narrows the targets for which it is listed (#1736). `None` if
    /// unset or blank = always listed.
    ///
    /// **Whether it is readable (whether `ItemCondition::parse` becomes empty) is not checked
    /// here.** For the same reason as `patterns`, to avoid the accident where merely mistyping
    /// makes the registration itself vanish.
    pub fn when(&self) -> Option<&str> {
        Self::non_empty(self.when.as_deref())
    }

    /// Whether to launch once per checked item (#1345). Unset is false (= the behavior before
    /// #1345).
    ///
    /// **Even if this is true, it does not necessarily iterate.** Whether it actually splits is
    /// decided by whether the argument template uses a macro tied to an item (the launch decision
    /// side looks at that). What is held here is the value the user wrote, as it is.
    pub fn per_item(&self) -> bool {
        self.per_item.unwrap_or(false)
    }

    /// The names of the built-in commands to run in order (#1536). Leading and trailing
    /// whitespace is dropped, and blank elements are dropped. Empty if none remain (= a
    /// registration with no sequence).
    pub fn steps(&self) -> Vec<&str> {
        self.steps
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|step| step.trim())
            .filter(|step| !step.is_empty())
            .collect()
    }

    /// Whether this is a registration that can be shown in the launcher. It has a display name
    /// and **exactly one** of the executable and the sequence of built-in commands (#1536).
    ///
    /// A registration with both is dropped because, if we decided which one runs, something
    /// different from what the user expected from the name would run. The settings dialog does not
    /// let this combination be saved.
    pub fn is_runnable(&self) -> bool {
        self.display_name().is_some() && (self.program().is_some() != !self.steps().is_empty())
    }

    /// The right-click menus in which this registration is shown (#1440). Empty if unset = not
    /// shown anywhere.
    pub fn context_menus(&self) -> Vec<crate::domain::user_command::ContextMenuScope> {
        crate::domain::user_command::parse_context_menus(
            self.context_menus.as_deref().unwrap_or_default(),
        )
    }

    /// Whether to show this registration in the right-click menu of `scope` (#1440).
    pub fn shows_in(&self, scope: crate::domain::user_command::ContextMenuScope) -> bool {
        self.context_menus().contains(&scope)
    }

    fn non_empty(value: Option<&str>) -> Option<&str> {
        value.map(str::trim).filter(|v| !v.is_empty())
    }
}

/// The default of natural-order sort (#1357). **ON**, to match Explorer, which makes the natural
/// order by `StrCmpLogicalW` its default.
///
/// The default when there is no setting is held by this one place only. The initial value of the
/// static flag of `application::name_sort`, which holds the current value at run time, is also
/// taken from this constant (so that code that runs right after startup, before the settings are
/// loaded, does not run with a different default).
pub const DEFAULT_NATURAL_SORT: bool = true;

/// Common sort settings (#1357). The `[sort]` section.
///
/// It is an application-wide setting rather than the per-folder [`ViewProperties`] because the
/// name comparison rule is a premise common to the ordering in the list, the tree and the
/// enumeration worker (if it varied per folder, "by which rule it has been ordered" would split
/// per route).
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct SortConfig {
    /// Whether to compare the numbers in a file name as numbers (natural order). `None`/unset is
    /// **enabled** (an opt-out setting matching Explorer, whose default is the natural order by
    /// `StrCmpLogicalW`).
    #[serde(default)]
    pub natural: Option<bool>,
}

/// The default of constant autofit (#1829). **Off** = opt-in, which leaves the current look
/// (opening with the saved column widths) unchanged.
///
/// The default when there is no setting is held by this one place only. The initial value of the
/// static flag of [`item_list_view::autofit`], which holds the current value at run time, is also
/// taken from this constant (so that code that runs right after startup, before the settings are
/// loaded, does not run with a different default; the same as [`DEFAULT_NATURAL_SORT`]).
///
/// [`item_list_view::autofit`]: crate::presentation::itemviews::item_list_view
pub const DEFAULT_AUTO_FIT_COLUMNS: bool = false;

/// The default of automatically hiding columns when the width is not enough (#1422). The details
/// view has no horizontal scrolling and the right-hand columns are cut off and invisible in a
/// narrow pane, so it is **on** (hide columns starting from the lowest priority).
///
/// The default when there is no setting is held by this one place only. The initial value of the
/// static flag of [`item_list_view::auto_hide`], which holds the current value at run time, is
/// also taken from this constant (the same as [`DEFAULT_AUTO_FIT_COLUMNS`]).
///
/// [`item_list_view::auto_hide`]: crate::presentation::itemviews::item_list_view
pub const DEFAULT_AUTO_HIDE_COLUMNS: bool = true;

/// Common settings for the columns of the details view (#1829). The `[columns]` section.
///
/// It is an application-wide setting rather than the per-folder [`ViewProperties`] because the
/// value of this feature is that it is "**right every time you open somewhere**". If one had to go
/// around putting it in per folder, the autofit by explicit operation (#1499: double-clicking a
/// column boundary / right-clicking the header) would be enough, and the point of separating it
/// as a setting would vanish (a judgment of the same shape as the reason [`SortConfig`] is
/// application-wide).
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct ColumnsConfig {
    /// Whether to keep fitting every visible column to its contents at all times. `None`/unset is
    /// **disabled** ([`DEFAULT_AUTO_FIT_COLUMNS`]). Reading goes through
    /// [`AppConfig::auto_fit_columns_enabled`].
    #[serde(default)]
    pub auto_fit: Option<bool>,
    /// Whether to automatically hide columns starting from the lowest priority when the width is
    /// not enough. `None`/unset is **enabled** ([`DEFAULT_AUTO_HIDE_COLUMNS`]). The manual
    /// visible set `visible_columns` is not rewritten (#1422). Reading goes through
    /// [`AppConfig::auto_hide_columns_enabled`].
    #[serde(default)]
    pub auto_hide: Option<bool>,
}

/// Common settings for the instant filter (#642) (#1442). The `[filter]` section.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct FilterConfig {
    /// Whether "Up" while an instant filter is applied is first spent on clearing the filter
    /// (equivalent to Tablacus Explorer's `clearfilterwithup`). `None`/unset is **disabled** (off
    /// by default = move to the parent folder in one press as before).
    ///
    /// **Off by default.** It is a change in the direction where the number of "Up" presses no
    /// longer matches the levels moved one to one, so it is an opt-in that leaves the current feel
    /// of the operation unchanged.
    #[serde(default)]
    pub clear_on_go_up: Option<bool>,

    /// Always-hidden patterns common to all folders (#1457). One pattern per element; an item
    /// (file or folder alike) whose **whole name** matches the `*`/`?` wildcards is excluded from
    /// the list and the tree. Case is ignored. `None`/empty is disabled (off by default = the same
    /// default as DOpus's global filters).
    #[serde(default)]
    pub hide_patterns: Option<Vec<String>>,

    /// Whether the match term of the held filter (#1347) also applies to copy/move with a folder
    /// selected and to the computation under a folder for folder size (#2229). `None`/unset is
    /// **disabled**.
    ///
    /// **Off by default.** When on, a copy/move done while a held filter is applied silently
    /// excludes the files under a folder that do not match the term — if only part is carried
    /// without the user noticing, they may mistake it for data loss, so it is an opt-in.
    #[serde(default)]
    pub held_scopes_operations: Option<bool>,
}

/// Default behavior of navigation by mouse and cursor (#1506). The `[navigation]` section.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct NavigationConfig {
    /// Whether a double-click on the blank area of the list (the region without rows) moves to
    /// the parent folder (a staple operation of xplorer² / Files). `None`/unset is **disabled**
    /// (off by default = a double-click on the blank area does nothing, as before).
    ///
    /// **Off by default.** The blank area is also where one clicks to clear the selection, and
    /// having the location change from just two quick clicks changes the current feel of the
    /// operation, so it is an opt-in.
    #[serde(default)]
    pub blank_double_click_go_up: Option<bool>,

    /// Whether ↑↓ wrap around to the opposite end when pressed at the edge of the list (#1482).
    /// `None`/unset is **disabled** (off by default = stops at the edge, as before).
    #[serde(default)]
    pub wrap_cursor: Option<bool>,

    /// Whether, in an ungrouped list, ← in the left pane / → in the right pane are used to move to
    /// the parent folder (#1482). `None`/unset is **disabled** (off by default = nothing happens,
    /// as before).
    #[serde(default)]
    pub side_arrow_go_up: Option<bool>,

    /// Whether pressing Backspace in a place with no parent (a root) moves to `drives://`
    /// (#1482). `None`/unset is **disabled** (off by default = does not move as before and just
    /// reloads that location).
    #[serde(default)]
    pub root_backspace_drives: Option<bool>,

    /// Assigns the command name to run on a double-click on an item according to the modifier keys
    /// held (notation such as `"Ctrl"` / `"Alt+Shift"`) (#1737). `None`/unset is **empty** (by
    /// default only open/navigate as before, with no per-modifier binding). The vocabulary of
    /// command names is shared with `[keybindings]` / `[mouse_gestures]` (aliases of the user
    /// commands of #1344 are resolved in the same frame).
    #[serde(default)]
    pub double_click: Option<BTreeMap<String, String>>,
    /// Whether to remember the last visited directory of each drive (#1350) and return there when
    /// entering from the drive bar. `None`/unset is **enabled** (on by default).
    #[serde(default)]
    pub remember_drive_dirs: Option<bool>,
    /// Whether to remember the last cursor position of each folder (#1405) and restore it on a
    /// revisit. `None`/unset is **enabled** (on by default). Even when off, the recording itself
    /// continues and only the restoring stops (the same style as `remember_drive_dirs`).
    #[serde(default)]
    pub remember_cursor_positions: Option<bool>,
}

/// One entry of `[keybindings]` (#1351). Either a flat `"chord" = "command name"` or a
/// per-context subtable (`[keybindings.list]` / `[keybindings.tree]`).
///
/// It is `untagged`, so a string becomes [`Command`](Self::Command) and a table becomes
/// [`Section`](Self::Section). It does not drop fields on the `toml::Value::try_into` route
/// either.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(untagged)]
pub enum KeybindingEntry {
    /// A flat value (a command name. An empty string disables).
    Command(String),
    /// A per-context section (chord → command name). Interpreting the section name is held by the
    /// presentation layer's `merge`.
    Section(BTreeMap<String, String>),
}

/// The command bar layout (#2604). The `[command_bar]` section.
///
/// Each element is a command name (the `name` / alias of `command_registry`; an alias of
/// `[[user_commands]]` is also accepted) or `"separator"` (a divider). **It is held as the string
/// written, and the normalized result is not written back** — saving a list with unknown names
/// dropped would make the settings the user wrote vanish on save. If one of the two lists is
/// absent, that list takes the default layout (an empty array `[]` means "empty").
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct CommandBarConfig {
    /// The sequence of buttons placed directly on the bar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<Vec<String>>,
    /// The sequence to be put into the "…" overflow menu.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overflow: Option<Vec<String>>,
}

/// Mouse gestures (#1436). The `[mouse_gestures]` section.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct MouseGestureConfig {
    /// Whether to enable mouse gestures. `None`/unset is **enabled**.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// The default behavior when the right button is pressed on a row (`"drag"` / `"gesture"`).
    /// `None`/unset or an unknown value is treated as `"drag"` (right-drag, as before).
    #[serde(default)]
    pub on_items: Option<String>,
    /// A map of gesture notation (`"L"` / `"UD"`, etc.) → command name. It is layered on top of
    /// the default bindings ([`crate::domain::mouse_gesture::DEFAULT_GESTURE_BINDINGS`]). An
    /// entry whose value is an empty string removes the binding of that direction sequence.
    #[serde(default)]
    pub bindings: Option<BTreeMap<String, String>>,
}

/// The default behavior when the right button is pressed on an item in the list
/// ([`AppConfig::gesture_on_items`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GestureOnItems {
    /// Give priority to right-drag (copy/move), as before.
    Drag,
    /// Give priority to the gesture.
    Gesture,
}

/// The default value (seconds) of [`PreviewConfig::slideshow_interval_secs`].
pub const DEFAULT_SLIDESHOW_INTERVAL_SECS: i64 = 5;
/// The lower limit (seconds) of [`PreviewConfig::slideshow_interval_secs`].
pub const MIN_SLIDESHOW_INTERVAL_SECS: i64 = 1;
/// The upper limit (seconds) of [`PreviewConfig::slideshow_interval_secs`].
pub const MAX_SLIDESHOW_INTERVAL_SECS: i64 = 3600;

/// File stepping in the preview (#1408) and the slideshow (#2015). The `[preview]` section.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct PreviewConfig {
    /// Whether, when stepping reaches the edge of the folder, browsing continues into the
    /// neighboring folder. `None`/unset is **disabled** (off by default = stops at the edge).
    ///
    /// **Off by default.** Stepping would change the pane's current folder (and push history),
    /// so it is an opt-in that leaves the current feel of the operation unchanged.
    #[serde(default)]
    pub advance_across_folders: Option<bool>,
    /// The auto-advance interval of the slideshow (seconds). `None`/unset is the default 5
    /// seconds. It is clamped to [`MIN_SLIDESHOW_INTERVAL_SECS`]–[`MAX_SLIDESHOW_INTERVAL_SECS`].
    ///
    /// The type is `i64` rather than `u32` for the same reason as
    /// [`PaneConfig::inactive_opacity`] — putting an out-of-range value into a narrow type would
    /// fail the deserialization of the whole `AppConfig` from that one row and return the
    /// settings entirely to the default.
    #[serde(default)]
    pub slideshow_interval_secs: Option<i64>,
    /// Patterns of files that are not loaded automatically even when selected (#1471). An element
    /// containing a separator or a drive `:` is a location (`\\*` / `L:\*` / `C:\big`; the folder
    /// itself and what is under it), and an element without one is a name (`*.pdf`).
    /// Interpretation is by
    /// [`PreviewExclusion`](crate::application::preview_exclusion::PreviewExclusion).
    /// `None`/unset excludes nothing (the current behavior).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excludes: Option<Vec<String>>,
}

/// The operation confirmation policy (#1484). The `[confirmations]` section.
///
/// It holds, per kind, "whether to ask for confirmation before an operation", and also "what to
/// do when an operation is started with nothing marked". **Both are settings about "where to
/// stop"**, and they are gathered in the same settings panel as unattended mode (#1448, the
/// direction of fewer confirmations) — if the settings that add and the settings that reduce
/// were in separate places, the user would find only one of them.
///
/// It is kept apart from `[file_operations]` (#1583 / #1486 / #1448) because that is the
/// settings for "what to keep when carrying". Even for the same transfer, the situations in which
/// they are read differ.
///
/// **`None` (unset) is always the current behavior.** The default values themselves are held by
/// [`ConfirmableOp::default_enabled`](crate::domain::confirm_policy::ConfirmableOp::default_enabled)
/// and [`UnmarkedAction::from_config_str`](crate::domain::confirm_policy::UnmarkedAction::from_config_str)
/// alone and are not written here — unless the initial values of the settings panel and the
/// config's defaults are decided from the same single place, changing a default would leave only
/// one of them behind.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfirmationsConfig {
    /// Whether to confirm before starting a copy. `None`/unset is **disabled** (off by default =
    /// the current behavior).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_copy: Option<bool>,
    /// Whether to confirm before starting a move. `None`/unset is **disabled** (off by default =
    /// the current behavior).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_move: Option<bool>,
    /// Whether to confirm before a deletion that sends to the Recycle Bin. `None`/unset is
    /// **enabled** (on by default = the current behavior).
    ///
    /// **Only this one has the default in the opposite direction** because the deletion
    /// confirmation was always shown to begin with. Turning it off removes the confirmation, so
    /// this is a toggle on the "fewer confirmations" side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_delete: Option<bool>,
    /// Whether to confirm before a permanent deletion (#862). `None`/unset is **enabled** (on by
    /// default = the current behavior).
    ///
    /// It is separate from the normal deletion so that Files' three modes of "always / permanent
    /// deletion only / no confirmation" can be expressed by combining two toggles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_permanent_delete: Option<bool>,
    /// The default behavior when an operation is started with nothing marked.
    /// `"operate"` (the default and the current behavior = target the cursor row) / `"mark"` /
    /// `"nothing"`.
    ///
    /// Interpreting the spelling is held in one place by
    /// [`UnmarkedAction::from_config_str`](crate::domain::confirm_policy::UnmarkedAction::from_config_str),
    /// and an unknown spelling also falls to the current behavior — leaning toward the side where
    /// a typo does not turn into "the operation key has no effect".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unmarked_action: Option<String>,
    /// Whether to confirm the destination of copy / move in a dialog before starting the
    /// transfer (#1403). `None`/unset is **disabled** (off by default = the current behavior =
    /// with two panes, submit immediately to the opposite pane).
    ///
    /// When enabled, the destination input dialog appears even with two panes, and its initial
    /// value is the current folder of the opposite pane. Pressing Enter as it is gives the same
    /// result as now, and rewriting it can carry to any location. With one pane it already asks,
    /// so nothing changes. It applies only to `C` / `M` (and the variants that keep the
    /// hierarchy or flatten), and not to drag and drop, paste, or transfer to a bookmark — for
    /// those, the destination is decided by the operation itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_transfer_destination: Option<bool>,
}

/// The behavior of copy / move (#1583 / #1486). The `[file_operations]` section.
///
/// How access rights (ACL) are handled, and whether folder modified times are kept.
///
/// Interpretation of the values (the defaults and how unknown spellings fall back) is held by
/// [`crate::domain::acl`] alone. This only carries the raw strings, and `None` means, for both,
/// "default = Windows's default as it is (the current behavior)".
///
/// **The default is the current behavior because both choices have a direction of accident.**
/// Re-inheriting drops the original explicit ACEs, and bringing them over makes overly loose ACEs
/// follow into a place with stricter restrictions. It is rewritten only when the user chooses.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct FileOperationsConfig {
    /// The access rights of the copy / duplicate destination. `"inherit"` (the default and the
    /// current behavior) / `"preserve"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_acl: Option<String>,
    /// The access rights of the move destination. `"keep"` (the default and the current
    /// behavior) / `"reinherit"` / `"preserve"` (also keeps the source's permissions on a move to
    /// another volume).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub move_acl: Option<String>,
    /// Whether to set the **modified time** of folders created by copy / move to that of the
    /// source (#1486). `None`/unset is disabled (the default and the current behavior).
    ///
    /// **The default is the current behavior** for the same reason as ACL. In a copy that merges
    /// into an existing destination folder, the destination folder's own modified time is also
    /// overwritten with the source's value — it is rewritten only when the user chooses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preserve_dir_timestamps: Option<bool>,
    /// The **separator** used when a centralized copy / move (#1479) folds the location into the
    /// name. `None`/unset is the default
    /// [`DEFAULT_FLATTEN_SEPARATOR`](crate::domain::file_name::DEFAULT_FLATTEN_SEPARATOR).
    ///
    /// `a.txt` in `2024\Q1` is placed as `2024_Q1_a.txt`. **It must be one character and a
    /// spelling usable in a file name** — putting `/` `\` `:` would make the folded name point to
    /// a different place. Interpretation is held in one place by
    /// [`AppConfig::flatten_separator`], and a spelling that violates this falls back to the
    /// default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flatten_separator: Option<String>,
    /// The default behavior of unattended mode (#1448). `"off"` (the default and the current
    /// behavior = confirm at every conflict) / `"overwrite"` / `"skip"` / `"keep-both"` /
    /// `"newer"`.
    ///
    /// **The default is the current behavior** as with ACL and folder times, and the reason is
    /// stronger — if it fell to "overwrite" here, the copy of a user who never touched the
    /// settings would silently destroy existing files. Interpreting the spelling is held in one
    /// place by
    /// [`UnattendedPolicy::from_config_str`](crate::domain::job_ui::UnattendedPolicy::from_config_str),
    /// and an unknown spelling also falls to the confirming side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unattended: Option<String>,
    /// The tolerance within which modified times count as "the same time" in a comparison
    /// (seconds; #1485). `None`/unset is the default
    /// [`DEFAULT_TOLERANCE_SECS`](crate::domain::timestamp_tolerance::DEFAULT_TOLERANCE_SECS), and
    /// `0` is an exact comparison. It is clamped to the upper limit when read.
    ///
    /// **Only this one has a default that is not "the current behavior".** The comparison mark
    /// (#861) and folder sync (#940) had hard-coded the same 2 seconds, so they do not change at
    /// the default, but the "newer" indicator of the overwrite confirmation dialog was an exact
    /// comparison, so how the indicator appears changes even at the default — that is the aim of
    /// #1485 (to stop files that made a round trip through FAT / the cloud from showing as "newer"
    /// permanently). Only the display changes; what gets overwritten does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp_tolerance_secs: Option<u32>,
    /// Whether to run copy / move / duplicate / compress / extract operations with unrelated
    /// destinations in parallel (#1475). `None`/unset is disabled (the default and the current
    /// behavior = one at a time, serially).
    ///
    /// **The default is the current behavior** because on an HDD parallelism is slower due to
    /// head-seek contention, and that cannot be told apart by machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallel_transfers: Option<bool>,
    /// Whether to re-read the source and the destination after a copy and compare them with
    /// SHA-256 (#1387). It applies only to copy; for move it is `verify_after_move`. `None`/unset
    /// is disabled (the default and the current behavior = no comparison).
    ///
    /// **The default is the current behavior** because the comparison adds transfer time by the
    /// amount of the re-read. In the destination input dialog, this value becomes the initial
    /// value of the confirmation dialog, and can be overridden for that one time only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_after_copy: Option<bool>,
    /// Whether, for a move across file systems or across volumes, to re-read the source and the
    /// destination and compare them with SHA-256 before the source is deleted (#2621). A move
    /// within the same volume does not rewrite the contents, so it is not compared. `None`/unset
    /// is disabled (the default and the current behavior = no comparison).
    ///
    /// The reason **the default is the current behavior**, and the point that it becomes the
    /// initial value of the destination input dialog, are the same as for `verify_after_copy`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_after_move: Option<bool>,
    /// Whether to flash the taskbar button when a job completes or waits for input and the window
    /// is not in the foreground (#2669). `None`/unset is disabled (the default and the current
    /// behavior = no flashing).
    ///
    /// **The default is the current behavior** so as not to draw the attention of a user who is
    /// doing something else without being asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_flash_taskbar: Option<bool>,
    /// Whether to restore the window to its original size when a job completes or waits for input
    /// and the window is minimized (#2669). `None`/unset is disabled (the default and the current
    /// behavior = stays minimized).
    ///
    /// The reason **the default is the current behavior** is the same as for
    /// `attention_flash_taskbar`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_restore_minimized: Option<bool>,
    /// The retention period of the Virtual Trash (#1434), in days. `None`/unset is the default 7
    /// days, and `0` is disabled (a location without a Recycle Bin is permanently deleted, as
    /// before). It is clamped to an upper limit of 3650 days when read.
    ///
    /// Interpretation is held in one place by [`AppConfig::virtual_trash_days`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_trash_days: Option<u32>,
    /// The upper limit (MiB) of the total size of a single deletion set aside in the Virtual
    /// Trash (#1434). `None`/unset is the default 1024 MiB. If exceeded, it fails with an error
    /// **without deleting anything**. It is clamped to 1–1048576 when read.
    ///
    /// Interpretation is held in one place by [`AppConfig::virtual_trash_max_bytes`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_trash_max_mb: Option<u64>,
    /// The number of entries kept in the persistent operation log (#1449). `None`/unset is the
    /// default 1000, and `0` means nothing is recorded. It is clamped to an upper limit of 100000
    /// when read.
    ///
    /// Interpretation is held in one place by [`AppConfig::operation_log_max_entries`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_log_max_entries: Option<u32>,
    /// The **strftime format** (without the extension) of the file name created from clipboard
    /// text/images in smart paste (#1367). `None`/unset is the default `"clip_%Y%m%d_%H%M%S"`
    /// (the application layer's `smart_paste::DEFAULT_PASTE_NAME_FORMAT`).
    ///
    /// Falling back to the default when the format is invalid or the result cannot be used in a
    /// file name is held by `smart_paste`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paste_name_format: Option<String>,
    /// The number of generations kept in the clipboard history (#1433). `None`/unset is the
    /// default 15, and `0` means nothing is recorded. It is clamped to an upper limit of 100 when
    /// read.
    ///
    /// Interpretation is held in one place by [`AppConfig::clipboard_history_size`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clipboard_history_size: Option<u32>,
}

/// The default number of generations kept in the clipboard history (#1433).
pub const DEFAULT_CLIPBOARD_HISTORY_SIZE: usize = 15;
/// The upper limit of the number of generations kept in the clipboard history.
pub const MAX_CLIPBOARD_HISTORY_SIZE: usize = 100;

/// The default retention period of the Virtual Trash (#1434), in days.
pub const DEFAULT_VIRTUAL_TRASH_DAYS: u32 = 7;
/// The upper limit of the retention period of the Virtual Trash (about 10 years).
pub const MAX_VIRTUAL_TRASH_DAYS: u32 = 3650;
/// The default of the set-aside size limit (MiB) of the Virtual Trash.
pub const DEFAULT_VIRTUAL_TRASH_MAX_MB: u64 = 1024;
/// The maximum of the set-aside size limit (MiB) of the Virtual Trash (1 TiB).
pub const MAX_VIRTUAL_TRASH_MAX_MB: u64 = 1_048_576;
/// The default number of entries kept in the persistent operation log (#1449).
pub const DEFAULT_OPERATION_LOG_MAX_ENTRIES: u32 = 1000;
/// The upper limit of the number of entries kept in the persistent operation log.
pub const MAX_OPERATION_LOG_MAX_ENTRIES: u32 = 100_000;

/// Tuning of directory watching (auto refresh) (#1375). The `[watch]` section.
///
/// Interpretation of the **tuning** values (the defaults, clamping, how exclusion patterns are
/// read) is held by [`WatchTuning`](crate::application::watch_tuning::WatchTuning) alone. This
/// only carries the raw values, and `None` always means "default = the current behavior".
///
/// Only [`on_folder_gone`](WatchConfig::on_folder_gone) is a **choice of behavior** rather than
/// tuning, so it is not put on `WatchTuning` (putting it there would break the meaning of
/// `WatchState::apply_config`: "this setting changes the tuning" = re-establishing the watch is
/// needed). Interpretation is held by [`AppConfig::closes_tab_when_folder_gone`] alone.
///
/// The **pause** of auto refresh is not here. It is held as session-only state and not saved —
/// if it were saved, a user who restarts with it paused would keep seeing the list silently stay
/// stale.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct WatchConfig {
    /// The debounce window (milliseconds) that batches additional changes after a change is
    /// detected. `None`/unset is the default 150ms (the current behavior). It is clamped to
    /// 10–10000ms when read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debounce_ms: Option<u32>,
    /// Do not auto refresh if the number of items in the folder being shown is **at least** this
    /// number. `None`/unset and `0` mean unlimited (the current behavior). The item count is
    /// known only for the list, so this does not apply to the watching of tree nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_items: Option<usize>,
    /// Wildcard patterns (`*` / `?` / `[...]`) of paths not to watch. The folder the pattern
    /// points to and everything under it are out of scope. It is for removing an unstable SMB
    /// server and the like wholesale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excludes: Option<Vec<String>>,
    /// The behavior when the folder being shown is known to have **definitely disappeared**
    /// (#1991). `"ancestor"` (move to the nearest existing ancestor; the default = the current
    /// behavior) or `"close-tab"` (close that tab). Use [`AppConfig::closes_tab_when_folder_gone`]
    /// to read it.
    ///
    /// As with `new_tab_location`, it is held as a string rather than an enum (to avoid the whole
    /// config falling to the default from an unknown value). It is not a boolean because this is
    /// not "a feature on/off" but a **choice between two behaviors**, and it also leaves room to
    /// add a third destination later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_folder_gone: Option<String>,
}

/// A value of [`WatchConfig::on_folder_gone`]: move to the nearest existing ancestor (the default
/// and the current behavior, #552).
pub const WATCH_ON_FOLDER_GONE_ANCESTOR: &str = "ancestor";
/// A value of [`WatchConfig::on_folder_gone`]: close the tab that was showing that folder
/// (#1991).
pub const WATCH_ON_FOLDER_GONE_CLOSE_TAB: &str = "close-tab";

/// Responsiveness tuning of icon retrieval (#1374). The `[icons]` section.
///
/// Interpretation of the values (the mode string, normalization of extensions, clamping of the
/// timeout) is held by [`IconTuning`](crate::application::icon_tuning::IconTuning) alone. This
/// only carries the raw values, and `None` always means "default = the current behavior".
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct IconConfig {
    /// The icon retrieval mode. `"normal"` (the default and the current behavior) /
    /// `"network-simple"` (simple only for network paths) / `"simple"` (always simple). An unknown
    /// string falls back to the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Extensions for which a simple icon is always used (either `"exe"` or `".exe"` can be
    /// written). It is for naming and removing kinds that get slow because shell extensions or
    /// antivirus software get involved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub simple_extensions: Option<Vec<String>>,
    /// If retrieving one icon exceeds this time (milliseconds), that volume is dropped to simple
    /// from then on. `None`/unset and `0` are disabled (the current behavior). It is clamped to
    /// 50–60000ms when read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u32>,
}

/// The settings of the reachability probe for network shares (#1376). The `[network]` section.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct NetworkConfig {
    /// The budget (milliseconds) for attempting a connection to TCP 445 before enumeration.
    /// `None`/unset is [`NETWORK_REACHABILITY_TIMEOUT_DEFAULT_MS`], and `0` disables the probe
    /// (leaving it to the OS, as before). Anything else is rounded to 100–10000ms when read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reachability_timeout_ms: Option<u32>,
}

/// The default value (milliseconds) of [`NetworkConfig::reachability_timeout_ms`].
///
/// **Do not go below 2 seconds.** Windows retransmits the SYN even after receiving a refusal
/// (RST), and it takes about 2.05 seconds until the refusal comes back (measured in #1376). If the
/// budget is shorter than this, a host that is alive and has 445 closed cannot be told apart from
/// "no response", and enumeration is wrongly stopped as unreachable.
pub const NETWORK_REACHABILITY_TIMEOUT_DEFAULT_MS: u32 = 2500;
/// The lower limit of [`NetworkConfig::reachability_timeout_ms`] (excluding `0`).
pub const NETWORK_REACHABILITY_TIMEOUT_MIN_MS: u32 = 100;
/// The upper limit of [`NetworkConfig::reachability_timeout_ms`].
pub const NETWORK_REACHABILITY_TIMEOUT_MAX_MS: u32 = 10_000;

/// The taskbar jump list settings (#799). The `[jump_list]` section.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct JumpListConfig {
    /// Whether to put the "Recent" category. `None`/unset is **enabled** (on by default). With
    /// `false`, the visit history is not shown in the jump list ("Pinned" remains).
    #[serde(default)]
    pub recent_enabled: Option<bool>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct SharePointConfig {
    pub client_id: Option<String>,
    pub tenant_id: Option<String>,
    /// Whether to show it as a tree root in the left pane. `None`/unset is treated as disabled
    /// (false) (off by default).
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct OneDriveConfig {
    pub client_id: Option<String>,
    pub tenant_id: Option<String>,
    /// Whether to show it as a tree root in the left pane. `None`/unset is treated as disabled
    /// (false) (off by default).
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// The OAuth client information of Google Drive (bring-your-own credentials).
///
/// Google's "desktop app" type of OAuth requires `client_secret` for the token exchange even with
/// PKCE, so the secret cannot be dropped. NextFiler does not bundle an official secret, and takes
/// the approach where the user registers the `client_id` / `client_secret` they issued in their
/// own GCP project.
///
/// `client_id` is a public identifier, so it is saved in plain text in config.toml, but
/// `client_secret` is encrypted with DPAPI and saved in a separate file. The plain text in
/// config.toml is only a fallback: startup moves it to the DPAPI store and sets the field to
/// `None` once DPAPI holds a copy, so it is written back only while that move has not succeeded
/// (#3107; dropping it on save would lose the secret when the DPAPI write failed).
///
/// `export_*` have nothing to do with authentication; they are **the formats used when taking
/// native formats out** (#1885). The `[google_drive]` section is the home of the settings related
/// to Google Drive, so they go in the same table as the credentials (splitting the section in two
/// would make one page of the settings dialog clone-modify-write two tables).
///
/// `Debug` is implemented by hand so that `client_secret` is redacted (#2891).
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct GoogleDriveConfig {
    pub client_id: Option<String>,
    /// The plain-text secret of the old config.toml (for migration). Written back only while
    /// DPAPI does not hold a copy; startup sets it to `None` once the move to DPAPI succeeded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    /// Whether to show it as a tree root in the left pane. `None`/unset is treated as disabled
    /// (false) (off by default).
    #[serde(default)]
    pub enabled: Option<bool>,
    /// The format to export Google Docs to (#1885). `None`/an unknown spelling is the default
    /// (`docx`).
    #[serde(default)]
    pub export_document: Option<String>,
    /// The format to export Google Sheets to (#1885). `None`/an unknown spelling is the default
    /// (`xlsx`).
    #[serde(default)]
    pub export_spreadsheet: Option<String>,
    /// The format to export Google Slides to (#1885). `None`/an unknown spelling is the default
    /// (`pptx`).
    #[serde(default)]
    pub export_presentation: Option<String>,
    /// The format to export Google Drawings to (#1885). `None`/an unknown spelling is the default
    /// (`png`).
    #[serde(default)]
    pub export_drawing: Option<String>,
}

impl std::fmt::Debug for GoogleDriveConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Destructured without `..` so that a new field fails to compile until it is decided
        // whether it is a secret.
        let GoogleDriveConfig {
            client_id,
            client_secret,
            enabled,
            export_document,
            export_spreadsheet,
            export_presentation,
            export_drawing,
        } = self;
        f.debug_struct("GoogleDriveConfig")
            .field("client_id", client_id)
            .field("client_secret", &client_secret.as_ref().map(|_| REDACTED))
            .field("enabled", enabled)
            .field("export_document", export_document)
            .field("export_spreadsheet", export_spreadsheet)
            .field("export_presentation", export_presentation)
            .field("export_drawing", export_drawing)
            .finish()
    }
}

/// The OAuth client information of Dropbox.
///
/// Dropbox uses a public client (native) + PKCE configuration, so it holds only `client_id` (the
/// app key). The app secret should not be embedded in the source and is not needed in the PKCE
/// flow, so there is no field for it (a config.toml in which `client_secret` was written in the
/// past is ignored on load).
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct DropboxConfig {
    pub client_id: Option<String>,
    /// Whether to show it as a tree root in the left pane. `None`/unset is treated as disabled
    /// (false) (off by default).
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// pCloud settings (#2534).
///
/// pCloud works with the embedded public `client_id` and the token (implicit) flow, so there are
/// no credentials for the user to register, and all it holds is whether the display is enabled.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct PCloudConfig {
    /// Whether to show it as a tree root in the left pane. `None`/unset is treated as disabled
    /// (false) (off by default).
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// The OAuth client information of Box (bring-your-own credentials).
///
/// Box's OAuth 2.0 requires `client_secret` for the token exchange (a confidential client) and
/// does not support PKCE, so the secret cannot be dropped. NextFiler does not bundle an official
/// secret, and takes the approach where the user registers the `client_id` / `client_secret` they
/// issued in their own Box app.
///
/// `client_id` is a public identifier, so it is saved in plain text in config.toml, but
/// `client_secret` is encrypted with DPAPI and saved in a separate file. The plain text in
/// config.toml is only a fallback: startup moves it to the DPAPI store and sets the field to
/// `None` once DPAPI holds a copy, so it is written back only while that move has not succeeded
/// (#3107; dropping it on save would lose the secret when the DPAPI write failed).
///
/// `Debug` is implemented by hand so that `client_secret` is redacted (#2891).
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct BoxConfig {
    pub client_id: Option<String>,
    /// The plain-text secret of the old config.toml (for migration). Written back only while
    /// DPAPI does not hold a copy; startup sets it to `None` once the move to DPAPI succeeded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    /// Whether to show it as a tree root in the left pane. `None`/unset is treated as disabled
    /// (false) (off by default).
    #[serde(default)]
    pub enabled: Option<bool>,
}

impl std::fmt::Debug for BoxConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Destructured without `..` so that a new field fails to compile until it is decided
        // whether it is a secret.
        let BoxConfig {
            client_id,
            client_secret,
            enabled,
        } = self;
        f.debug_struct("BoxConfig")
            .field("client_id", client_id)
            .field("client_secret", &client_secret.as_ref().map(|_| REDACTED))
            .field("enabled", enabled)
            .finish()
    }
}

/// The tab shown by the right dock's side pane (#796 preview / #1507 details).
///
/// It is held independently of shown/hidden ([`WindowConfig::preview_visible`]) and is kept even
/// when closed.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum SidePaneTab {
    /// Content preview (the default and the previous behavior).
    #[default]
    Preview,
    /// Details (metadata).
    Details,
}

/// The window rectangle of the floating preview (#1443). Screen coordinates, physical pixels.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewWindowBounds {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// The window position, size and pane layout (the `[window]` section).
///
/// `#[serde(default)]` is attached **as a container attribute** so that missing fields are filled
/// from [`WindowConfig::default`] (x=100 / width=1024 …) (#1289). A per-field `#[serde(default)]`
/// uses the `Default` of the field's **type**, so `width` would become `i32::default()` = **0**
/// and a zero-width window would be restored.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct WindowConfig {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub is_maximized: bool,
    pub is_dual_pane: bool,
    pub show_tree_view: bool,
    /// The visibility of the toolbar (command bar) (#1505). ON by default.
    ///
    /// An old config (without the field) is filled from [`WindowConfig::default`] by the
    /// **container-level** `#[serde(default)]`, so it is `true` = shown as before. With a
    /// per-field `#[serde(default)]` it would be `bool::default()` = `false`, and the toolbar
    /// would vanish just from updating (the same trap as #1289).
    pub show_toolbar: bool,
    /// The visibility of the permanent bar for bookmarks (the folder bar, #1431). OFF by default.
    ///
    /// No per-field `#[serde(default)]` is attached (the container attribute fills it from
    /// [`WindowConfig::default`]; the same convention as `show_toolbar`).
    pub show_folder_bar: bool,
    /// The visibility of the status bar (#1505). ON by default. How the default is filled is the
    /// same as [`WindowConfig::show_toolbar`].
    pub show_status_bar: bool,
    pub splitter_pos: Option<f32>,
    /// The width of the tree view (as a ratio of the working width, #1420). `None` uses the
    /// default (the default `tree_splitter_pos` of `LayoutState`). The value the user changed with
    /// the splitter is saved here.
    ///
    /// It is held as a ratio rather than the width itself (px) for the same reason as
    /// `splitter_pos`: so that it keeps following as a ratio even if the window width or monitor
    /// changes. When read, it is rounded to the same range as dragging by `sanitize_splitter_pos`
    /// (so the layout does not break even if an out-of-range value is written by hand).
    #[serde(default)]
    pub tree_splitter_pos: Option<f32>,
    pub left_pane_path: Option<String>,
    pub right_pane_path: Option<String>,
    pub left_tabs: Option<Vec<String>>,
    pub left_active_tab_index: Option<usize>,
    /// The indices of the locked tabs of the left pane (indices into the order of `left_tabs`,
    /// #1395). The elements of `left_tabs` are not changed into a table form such as
    /// `{path, locked}` because an old build could not deserialize that form and **the
    /// container-level `#[serde(default)]` would kick in and drop the whole config to the
    /// default** (unlike a `Vec<usize>`, where unknown fields are merely skipped). If there are
    /// no locks, nothing is written (`None`; `Some(vec![])` is not used).
    #[serde(default)]
    pub left_locked_tabs: Option<Vec<usize>>,
    pub right_tabs: Option<Vec<String>>,
    pub right_active_tab_index: Option<usize>,
    /// The right-pane version with the same convention as
    /// [`left_locked_tabs`](Self::left_locked_tabs).
    #[serde(default)]
    pub right_locked_tabs: Option<Vec<usize>>,
    /// The visibility of the preview/details pane (#796). Restored after a restart. OFF by
    /// default. An old config (without the field) becomes `false` through `serde(default)`.
    #[serde(default)]
    pub preview_visible: bool,
    /// The width of the preview pane (logical pixels at 96 DPI). `None` uses the default width
    /// (the default `preview_width_px` of `LayoutState`). The value the user changed with the
    /// splitter is saved here.
    #[serde(default)]
    pub preview_width: Option<i32>,
    /// The tab shown by the side pane (#1507). For an old config (without the field), the
    /// container-level `#[serde(default)]` fills in [`SidePaneTab::Preview`].
    pub side_pane_tab: SidePaneTab,
    /// Whether to show the side pane in a floating separate window (#1443). OFF by default (the
    /// right dock).
    pub preview_floating: bool,
    /// Whether the separate window is always on top (#1443). ON by default. No per-field
    /// `#[serde(default)]` is attached (attaching it would make it `bool::default()` = false, and
    /// always-on-top would vanish in an old config; the same trap as `show_toolbar`). The
    /// container attribute fills it from [`WindowConfig::default`].
    pub preview_window_topmost: bool,
    /// The position and size of the separate window (#1443). `None` is not saved (the default
    /// placement is used).
    pub preview_window_bounds: Option<PreviewWindowBounds>,
    /// The list of pseudo root paths (`"drives://"` / `"pinned://"` / `"cloud://"`, etc.) of the
    /// tree's section headings that are **collapsed** (#659).
    ///
    /// By holding the "collapsed side", **a section that is not here defaults to expanded**. Even
    /// if the section composition changes (disabling the cloud, adding a section), a missing key
    /// automatically falls back to expanded, so no migration is needed. An old config (without
    /// the field) is `None` through `serde(default)` = everything expanded.
    #[serde(default)]
    pub collapsed_tree_sections: Option<Vec<String>>,
    /// The pseudo root paths (the `root_path` of `scheme_registry::section_specs()`, e.g.
    /// `"wsl://"`, `"devices://"`) of the top-level tree sections that are **hidden** (#2999).
    /// `None` / empty = every section is shown.
    ///
    /// Hiding affects only the folder tree: paths inside a hidden section still open from the
    /// omnibar, argv, bookmarks and history. Unknown entries are kept and ignored, so a section
    /// removed or added later needs no migration.
    #[serde(default)]
    pub hidden_tree_sections: Option<Vec<String>>,
    /// The list of physical path strings (in the form `C:\Users\foo`) of the folder nodes
    /// **expanded** in the tree (#1456). They are reopened after a restart.
    ///
    /// Contrary to [`collapsed_tree_sections`](Self::collapsed_tree_sections), it holds the
    /// "expanded side". Section headings are held by that one, so they are **not put here** — if
    /// the same state were managed in two places, which one wins when only one is rewritten would
    /// become implicit.
    ///
    /// Only **local real paths** go in. Putting in the cloud, connection file systems or archives
    /// would trigger an OAuth refresh or an SFTP connection just from opening the app (the
    /// narrowing is done by the collecting side, `TreeController::collect_expanded_nodes`).
    ///
    /// The order is **shallowest first**. Restoring relies on opening from the ancestors down and
    /// loading the children, and if the order breaks, cutting at the limit leaves branches that
    /// have lost their ancestors.
    ///
    /// An old config (without the field) is `None` through `serde(default)` = no restoring.
    #[serde(default)]
    pub expanded_tree_nodes: Option<Vec<String>>,
    /// What a newly opened tab shows initially (#1261). `"current"` (the current path; the
    /// default) or `"home"` (the Home screen, #681). Use [`AppConfig::new_tab_opens_home`] to read
    /// it.
    ///
    /// It is held as a string rather than an enum so that an unknown value does not drop the whole
    /// config to the default (`ConfigRepository::load` treats a deserialization failure as a
    /// whole-file fallback). Unset and unknown values both become the default = the current path.
    #[serde(default)]
    pub new_tab_location: Option<String>,
    /// Whether "Open in new tab" (#1418) merges into an existing tab when a tab of the same
    /// location is already open (#1712). `"never"` (always a new tab; the default) or `"pane"`
    /// (search among that pane's tabs and switch). Use [`AppConfig::new_tab_finds_existing`] to
    /// read it.
    ///
    /// As with `new_tab_location`, it is held as a string rather than an enum (to avoid the whole
    /// config falling to the default from an unknown value). It is not a boolean to leave room, as
    /// a value, to widen the search range later (all panes).
    #[serde(default)]
    pub new_tab_find_existing: Option<String>,
    /// **Where in the tab row a new tab is inserted** (#1994). `"end"` (the end; the default =
    /// the current behavior) or `"adjacent"` (to the right of the active tab). Use
    /// [`AppConfig::new_tab_position`] to read it.
    ///
    /// As with `new_tab_location`, it is held as a string rather than an enum (to avoid the whole
    /// config falling to the default from an unknown value). It is not a boolean to leave room, as
    /// a value, to add more insertion points later (the start; the right end of the tab it was
    /// opened from).
    ///
    /// **Restoring tabs at startup (#1472) does not look at this setting.** The job of restoring
    /// is to put the saved order back as it is, and applying a preference for the insertion
    /// position would break the previous order. Structurally, only the restore route uses
    /// `Pane::add_tab`, which is fixed to the end, and does not go through
    /// `Pane::add_tab_positioned`, which looks at the setting.
    #[serde(default)]
    pub new_tab_position: Option<String>,
    /// Where to open at startup (#1472). `"restore"` (restore the previous session; the default)
    /// / `"folder"` (the fixed folder of [`startup_folder`](Self::startup_folder)) / `"home"` (the
    /// Home screen, #681). Use [`AppConfig::startup_location`] to read it.
    ///
    /// As with `new_tab_location`, it is held as a string rather than an enum (to avoid the whole
    /// config falling to the default from an unknown value). Unset and unknown values both become
    /// the default = restore the previous session (= the **current behavior**).
    #[serde(default)]
    pub startup_location: Option<String>,
    /// The location to open when [`startup_location`](Self::startup_location) is `"folder"`
    /// (#1472). A single path string that
    /// [`crate::domain::virtual_path::VirtualPath::from_string`] can interpret.
    ///
    /// When it is `"folder"` but this is unset/empty, **the whole mode falls back to the default
    /// (restore)** — a "fixed folder" with no destination would just open `C:\` at every startup
    /// and carry none of the meaning the user chose. This decision is held in one place by
    /// [`AppConfig::startup_location`], and downstream does not receive that combination.
    #[serde(default)]
    pub startup_folder: Option<String>,
    /// Which tab becomes active after the active tab is closed (#1992). `"right"` (the right tab;
    /// the default = the current behavior) / `"left"` / `"first"` / `"last"` / `"recent"` (the tab
    /// that was active just before). Use [`AppConfig::close_tab_focus`] to read it.
    ///
    /// As with `new_tab_location`, it is held as a string rather than an enum (to avoid the whole
    /// config falling to the default from an unknown value). Unset and unknown values both become
    /// the default = the right tab.
    #[serde(default)]
    pub close_tab_focus: Option<String>,
}

/// A value of [`WindowConfig::new_tab_location`]: the current path (the default).
pub const NEW_TAB_LOCATION_CURRENT: &str = "current";
/// A value of [`WindowConfig::new_tab_location`]: the Home screen (`home://`, #681).
pub const NEW_TAB_LOCATION_HOME: &str = "home";

/// A value of [`WindowConfig::new_tab_find_existing`]: do not merge (always a new tab; the
/// default).
pub const NEW_TAB_FIND_EXISTING_NEVER: &str = "never";
/// A value of [`WindowConfig::new_tab_find_existing`]: search **that pane's** tabs and merge.
pub const NEW_TAB_FIND_EXISTING_PANE: &str = "pane";

/// A value of [`WindowConfig::new_tab_position`]: append at the end (the default and the current
/// behavior).
pub const NEW_TAB_POSITION_END: &str = "end";
/// A value of [`WindowConfig::new_tab_position`]: insert to the right of the active tab.
pub const NEW_TAB_POSITION_ADJACENT: &str = "adjacent";

/// A value of [`WindowConfig::startup_location`]: restore the previous session (the default and
/// the current behavior).
pub const STARTUP_LOCATION_RESTORE: &str = "restore";
/// A value of [`WindowConfig::startup_location`]: open the fixed folder (`startup_folder`).
pub const STARTUP_LOCATION_FOLDER: &str = "folder";
/// A value of [`WindowConfig::startup_location`]: open the Home screen (`home://`, #681).
pub const STARTUP_LOCATION_HOME: &str = "home";

/// A value of [`WindowConfig::close_tab_focus`]: the right tab (the default and the current
/// behavior).
pub const CLOSE_TAB_FOCUS_RIGHT: &str = "right";
/// A value of [`WindowConfig::close_tab_focus`]: the left tab.
pub const CLOSE_TAB_FOCUS_LEFT: &str = "left";
/// A value of [`WindowConfig::close_tab_focus`]: the first tab.
pub const CLOSE_TAB_FOCUS_FIRST: &str = "first";
/// A value of [`WindowConfig::close_tab_focus`]: the last tab.
pub const CLOSE_TAB_FOCUS_LAST: &str = "last";
/// A value of [`WindowConfig::close_tab_focus`]: the tab that was active just before.
pub const CLOSE_TAB_FOCUS_RECENT: &str = "recent";

/// Where to land after the active tab is closed (#1992). Interpreting the spelling is held by
/// [`AppConfig::close_tab_focus`] alone.
///
/// **Whichever is chosen, the pick is made from among the "remaining tabs"** — in a bulk close,
/// the neighbor of the reference may disappear along with it, so the rule becomes "the first
/// **surviving** tab in that direction". The actual selection is made in one place by
/// `tab_ops::next_active_after_close`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CloseTabFocus {
    /// The first remaining tab on the right (after). If there is none, go around to the left (the
    /// default and the current behavior).
    #[default]
    Right,
    /// The first remaining tab on the left (before). If there is none, go around to the right.
    Left,
    /// The remaining tab closest to the start.
    First,
    /// The remaining tab closest to the end.
    Last,
    /// The tab that was active just before (the first remaining one in newest-first activation
    /// history). If no tab remains in the history, it falls back to the same rule as
    /// [`Right`](Self::Right).
    Recent,
}

/// Where in the tab row a new tab is inserted (#1994). Interpreting the spelling is held by
/// [`AppConfig::new_tab_position`] alone.
///
/// **It chooses only the insertion point, and does not change "which tab becomes active".** The
/// routes that open in the foreground (`Ctrl+Insert` / the + on the tab bar / IPC / duplicating a
/// tab) move to the opened tab, and a background tab (#1418) does not move what is at hand —
/// both as before, regardless of the insertion position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NewTabPosition {
    /// Append at the end of the tab row (the default and the current behavior).
    #[default]
    End,
    /// Insert to the right of the active tab. **When tabs are opened consecutively from the same
    /// tab, they line up to the right in the order opened** — inserting next to it every time
    /// would reverse the order relative to the order opened, so the tab inserted last is
    /// remembered and the next one continues to its right (the rule is
    /// `presentation::components::pane::adjacent_insert_index`).
    Adjacent,
}

/// Where to open at startup (#1472). Interpreting the spelling is held by
/// [`AppConfig::startup_location`] alone, and what reaches here is **only valid combinations**.
///
/// [`Folder`](Self::Folder) carries the destination so that the state "a fixed folder was chosen
/// but the destination is empty" cannot be expressed downstream. If the consuming side (the
/// startup pane construction) re-read `startup_folder`, it would decide again how to fall back for
/// an empty string, and the decision would scatter to two places.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupLocation<'a> {
    /// Restore the panes/tabs from the last exit (the default and the current behavior).
    Restore,
    /// Open the fixed folder in a single tab. The content is a non-empty raw path string.
    Folder(&'a str),
    /// Open the Home screen (`home://`) in a single tab.
    Home,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            x: 100, // Default position
            y: 100,
            width: 1024,
            height: 768,
            is_maximized: false,
            is_dual_pane: false,
            show_tree_view: true,
            show_toolbar: true,
            show_folder_bar: false,
            show_status_bar: true,
            splitter_pos: None,
            tree_splitter_pos: None,
            left_pane_path: None,
            right_pane_path: None,
            left_tabs: None,
            left_active_tab_index: None,
            left_locked_tabs: None,
            right_tabs: None,
            right_active_tab_index: None,
            right_locked_tabs: None,
            preview_visible: false,
            preview_width: None,
            side_pane_tab: SidePaneTab::Preview,
            preview_floating: false,
            preview_window_topmost: true,
            preview_window_bounds: None,
            collapsed_tree_sections: None,
            hidden_tree_sections: None,
            expanded_tree_nodes: None,
            new_tab_location: None,
            new_tab_find_existing: None,
            new_tab_position: None,
            startup_location: None,
            startup_folder: None,
            close_tab_focus: None,
        }
    }
}

impl WindowConfig {
    /// Whether the top-level tree section whose pseudo root path is `root_path` is hidden
    /// (#2999). Exact string match against `hidden_tree_sections`; `None` hides nothing.
    pub fn is_tree_section_hidden(&self, root_path: &str) -> bool {
        self.hidden_tree_sections
            .as_ref()
            .is_some_and(|list| list.iter().any(|s| s == root_path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(config: AppConfig) -> AppConfig {
        let toml_str = toml::to_string(&config).expect("Failed to serialize AppConfig to TOML");
        toml::from_str(&toml_str).expect("Failed to deserialize AppConfig from TOML")
    }

    fn roundtrip_single_folder(path: &str) -> RegisteredFolder {
        let config = AppConfig {
            registered_folders: Some(vec![RegisteredFolder::new(path.to_string())]),
            ..Default::default()
        };
        let loaded = roundtrip(config);
        let folders = loaded
            .registered_folders
            .expect("registered_folders should be present");
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].path, path);
        folders.into_iter().next().unwrap()
    }

    #[test]
    fn test_window_config_default() {
        // Check that the default values of WindowConfig are as expected
        let config = WindowConfig::default();
        assert_eq!(config.x, 100);
        assert_eq!(config.y, 100);
        assert_eq!(config.width, 1024);
        assert_eq!(config.height, 768);
        assert!(!config.is_maximized);
        assert!(!config.is_dual_pane);
        assert!(config.show_tree_view);
        // #1505: the bars are shown by default. If this is false, the toolbar and the status bar
        // silently disappear for users who merely updated.
        assert!(config.show_toolbar);
        assert!(!config.show_folder_bar);
        assert!(config.show_status_bar);
        assert_eq!(config.splitter_pos, None);
        assert_eq!(config.left_pane_path, None);
        assert_eq!(config.right_pane_path, None);
        assert_eq!(config.left_tabs, None);
        assert_eq!(config.left_active_tab_index, None);
        assert_eq!(config.right_tabs, None);
        assert_eq!(config.right_active_tab_index, None);
        // The default is "nothing collapsed", i.e. every section expanded (#659)
        assert_eq!(config.collapsed_tree_sections, None);
        // The default is unset, i.e. the expanded state of the nodes is not restored (#1456)
        assert_eq!(config.expanded_tree_nodes, None);
        // The default is unset, i.e. a new tab opens at the current path (#1261)
        assert_eq!(config.new_tab_location, None);
        // The default is unset, i.e. it never merges into an existing tab and always creates a new
        // one (#1712)
        assert_eq!(config.new_tab_find_existing, None);
        // The default is unset, i.e. the previous session is restored (#1472)
        assert_eq!(config.startup_location, None);
        assert_eq!(config.startup_folder, None);
    }

    /// The side pane tab (#1507). The default is the preview (the previous behavior), `"details"`
    /// can be read, an old config without the key can be read, and the value is kept when written
    /// out and read back.
    #[test]
    fn window_config_side_pane_tab_roundtrip() {
        assert_eq!(WindowConfig::default().side_pane_tab, SidePaneTab::Preview);

        let details: AppConfig = toml::from_str(
            "[window]
side_pane_tab = \"details\"
",
        )
        .expect("side_pane_tab = \"details\" must parse");
        assert_eq!(details.window.side_pane_tab, SidePaneTab::Details);

        // An old config with the key missing becomes the preview without breaking the defaults of
        // the other fields.
        let legacy: AppConfig = toml::from_str(
            "[window]
preview_visible = true
",
        )
        .expect("legacy config");
        assert_eq!(legacy.window.side_pane_tab, SidePaneTab::Preview);
        assert_eq!(legacy.window.width, 1024);

        let mut config = AppConfig::default();
        config.window.side_pane_tab = SidePaneTab::Details;
        assert_eq!(roundtrip(config).window.side_pane_tab, SidePaneTab::Details);
    }

    /// The floating preview settings (#1443). An old config (no keys) gives floating=false,
    /// topmost=true and bounds=None. This fails if a field-level default is put on topmost.
    #[test]
    fn preview_window_settings_default_for_a_legacy_config() {
        let legacy: AppConfig = toml::from_str(
            "[window]
preview_visible = true
",
        )
        .expect("legacy config");
        assert!(!legacy.window.preview_floating);
        assert!(legacy.window.preview_window_topmost);
        assert_eq!(legacy.window.preview_window_bounds, None);
    }

    #[test]
    fn preview_window_settings_survive_a_roundtrip() {
        let mut config = AppConfig::default();
        config.window.preview_floating = true;
        config.window.preview_window_topmost = false;
        let bounds = PreviewWindowBounds {
            x: -1200,
            y: 40,
            width: 640,
            height: 480,
        };
        config.window.preview_window_bounds = Some(bounds);
        let back = roundtrip(config).window;
        assert!(back.preview_floating);
        assert!(!back.preview_window_topmost);
        assert_eq!(back.preview_window_bounds, Some(bounds));
    }

    /// `[view_defaults]` is written by hand only — nothing in the app writes it (#3034) — so a save
    /// must carry the user's table through unchanged, and a folder without a `folder_views` entry
    /// must resolve to it.
    #[test]
    fn hand_written_view_defaults_survive_a_roundtrip() {
        // Read the way `ConfigRepository::load` does (`toml::Value::try_into`), which can drop
        // fields that a plain `toml::from_str` keeps.
        let config: AppConfig = toml::from_str::<toml::Value>(
            r#"
[view_defaults]
view_mode = "grid"
sort_role = "modified"
sort_descending = true
show_hidden = true
"#,
        )
        .expect("a hand-written [view_defaults] parses")
        .try_into()
        .expect("a hand-written [view_defaults] converts to AppConfig");
        let written = config.view_defaults.clone();
        assert!(written.is_some(), "[view_defaults] was read");

        let back = roundtrip(config);
        assert_eq!(back.view_defaults, written);
        assert_eq!(
            back.resolved_view_mode("file:///C:/unregistered")
                .as_deref(),
            Some("grid")
        );
        assert_eq!(
            back.resolved_sort("file:///C:/unregistered")
                .map(|(role, descending, _)| (role, descending)),
            Some(("modified".to_string(), true))
        );
        assert_eq!(
            back.resolved_show_hidden("file:///C:/unregistered"),
            Some(true)
        );
    }

    /// The initial view of a new tab (#1261). The default is the current path; only `"home"` makes
    /// it Home.
    #[test]
    fn test_new_tab_opens_home_defaults_to_false() {
        assert!(!AppConfig::default().new_tab_opens_home());

        let config = AppConfig {
            window: WindowConfig {
                new_tab_location: Some(NEW_TAB_LOCATION_HOME.to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(config.new_tab_opens_home());
        // The setting survives a TOML roundtrip (it still applies after a restart).
        assert!(roundtrip(config).new_tab_opens_home());
    }

    /// An explicit `"current"` and an unknown value both fall back to the default (the current
    /// path). It also checks that an unknown value does not drop the whole config to its defaults.
    #[test]
    fn test_new_tab_location_unknown_value_falls_back_to_current() {
        for value in [NEW_TAB_LOCATION_CURRENT, "Home", "desktop", ""] {
            let toml_str = format!(
                r#"
[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true
new_tab_location = "{value}"
"#
            );
            let loaded: AppConfig =
                toml::from_str(&toml_str).unwrap_or_else(|e| panic!("{value:?} should parse: {e}"));
            assert!(
                !loaded.new_tab_opens_home(),
                "{value:?} should fall back to the current path"
            );
            // The other keys survive even with an unknown value (no fallback of the whole config).
            assert_eq!(loaded.window.width, 1024);
        }
    }

    /// Merging into an existing tab (#1712). The default is disabled; only `"pane"` enables it.
    #[test]
    fn test_new_tab_finds_existing_defaults_to_false() {
        assert!(!AppConfig::default().new_tab_finds_existing());

        let config = AppConfig {
            window: WindowConfig {
                new_tab_find_existing: Some(NEW_TAB_FIND_EXISTING_PANE.to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(config.new_tab_finds_existing());
        // The setting survives a TOML roundtrip (it still applies after a restart).
        assert!(roundtrip(config).new_tab_finds_existing());
    }

    /// An explicit `"never"` and an unknown value both fall back to the default (always a new
    /// tab) (#1712).
    /// It also checks that an unknown value does not drop the whole config to its defaults (same
    /// shape as #1261).
    #[test]
    fn test_new_tab_find_existing_unknown_value_falls_back_to_never() {
        for value in [NEW_TAB_FIND_EXISTING_NEVER, "Pane", "all-panes", "true", ""] {
            let toml_str = format!(
                r#"
[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true
new_tab_find_existing = "{value}"
"#
            );
            let loaded: AppConfig =
                toml::from_str(&toml_str).unwrap_or_else(|e| panic!("{value:?} should parse: {e}"));
            assert!(
                !loaded.new_tab_finds_existing(),
                "{value:?} should fall back to always opening a new tab"
            );
            // The other keys survive even with an unknown value (no fallback of the whole config).
            assert_eq!(loaded.window.width, 1024);
        }
    }

    /// The insertion position of a new tab (#1994). The default is the end (the current
    /// behavior); only `"adjacent"` inserts it immediately to the right of the active tab.
    #[test]
    fn test_new_tab_position_defaults_to_end() {
        assert_eq!(
            AppConfig::default().new_tab_position(),
            NewTabPosition::End,
            "unset means the end (the current behavior)"
        );

        let config = AppConfig {
            window: WindowConfig {
                new_tab_position: Some(NEW_TAB_POSITION_ADJACENT.to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(config.new_tab_position(), NewTabPosition::Adjacent);
        // The setting survives a TOML roundtrip (it still applies after a restart).
        assert_eq!(
            roundtrip(config).new_tab_position(),
            NewTabPosition::Adjacent
        );
    }

    /// An explicit `"end"` and an unknown value both fall back to the default (the end) (#1994).
    /// It also checks that an unknown value does not drop the whole config to its defaults (same
    /// shape as #1712).
    #[test]
    fn test_new_tab_position_unknown_value_falls_back_to_end() {
        for value in [
            NEW_TAB_POSITION_END,
            "Adjacent",
            "next",
            "right",
            "true",
            "",
        ] {
            let toml_str = format!(
                r#"
[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true
new_tab_position = "{value}"
"#
            );
            let loaded: AppConfig =
                toml::from_str(&toml_str).unwrap_or_else(|e| panic!("{value:?} should parse: {e}"));
            assert_eq!(
                loaded.new_tab_position(),
                NewTabPosition::End,
                "{value:?} should fall back to appending at the end"
            );
            // The other keys survive even with an unknown value (no fallback of the whole config).
            assert_eq!(loaded.window.width, 1024);
        }
    }

    /// The behavior when the displayed folder disappears (#1991). The default is to move to an
    /// ancestor (the current behavior since #552); only `"close-tab"` closes the tab.
    #[test]
    fn test_closes_tab_when_folder_gone_defaults_to_false() {
        assert!(!AppConfig::default().closes_tab_when_folder_gone());
        // An old config without the whole `[watch]` section is also on the default side.
        assert!(
            !AppConfig {
                watch: Some(WatchConfig::default()),
                ..Default::default()
            }
            .closes_tab_when_folder_gone(),
            "a config that has the section but not the key is also on the default side"
        );

        let config = AppConfig {
            watch: Some(WatchConfig {
                on_folder_gone: Some(WATCH_ON_FOLDER_GONE_CLOSE_TAB.to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(config.closes_tab_when_folder_gone());
        // The setting survives a TOML roundtrip (it still applies after a restart).
        assert!(roundtrip(config).closes_tab_when_folder_gone());
    }

    /// An explicit `"ancestor"` and an unknown value both fall back to the default (move to an
    /// ancestor) (#1991).
    /// It also checks that an unknown value does not drop the whole config to its defaults (same
    /// shape as #1712).
    #[test]
    fn test_on_folder_gone_unknown_value_falls_back_to_ancestor() {
        for value in [
            WATCH_ON_FOLDER_GONE_ANCESTOR,
            "Close-Tab",
            "close_tab",
            "true",
            "",
        ] {
            let toml_str = format!(
                r#"
[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true

[watch]
debounce_ms = 300
on_folder_gone = "{value}"
"#
            );
            let loaded: AppConfig =
                toml::from_str(&toml_str).unwrap_or_else(|e| panic!("{value:?} should parse: {e}"));
            assert!(
                !loaded.closes_tab_when_folder_gone(),
                "{value:?} should fall back to moving to the nearest ancestor"
            );
            // The other keys survive even with an unknown value (no fallback of the whole config).
            assert_eq!(loaded.window.width, 1024);
            assert_eq!(
                loaded.watch.as_ref().and_then(|w| w.debounce_ms),
                Some(300),
                "the other keys of the same `[watch]` survive too"
            );
        }
    }

    /// The location opened at startup (#1472). The default is "restore the previous session" (the
    /// current behavior), and each of the 3 selectable values keeps taking effect across a TOML
    /// roundtrip.
    #[test]
    fn test_startup_location_defaults_to_restore() {
        assert_eq!(
            AppConfig::default().startup_location(),
            StartupLocation::Restore
        );

        let cases: [(&str, Option<&str>, StartupLocation<'_>); 3] = [
            (STARTUP_LOCATION_RESTORE, None, StartupLocation::Restore),
            (
                STARTUP_LOCATION_FOLDER,
                Some("D:\\work"),
                StartupLocation::Folder("D:\\work"),
            ),
            (STARTUP_LOCATION_HOME, None, StartupLocation::Home),
        ];
        for (location, folder, expected) in cases {
            let config = AppConfig {
                window: WindowConfig {
                    startup_location: Some(location.to_string()),
                    startup_folder: folder.map(str::to_string),
                    ..Default::default()
                },
                ..Default::default()
            };
            assert_eq!(config.startup_location(), expected, "{location:?}");
            // The setting survives a TOML roundtrip (it still applies after a restart).
            let restored = roundtrip(config);
            assert_eq!(restored.startup_location(), expected, "{location:?}");
        }
    }

    /// If "fixed folder" is chosen but the destination is empty, the whole mode falls back to the
    /// default (restore) (#1472).
    ///
    /// If it is not folded back here, the consumer receives a "fixed folder with no destination"
    /// and has to decide again how to treat an empty string (the decision is scattered over 2
    /// places).
    #[test]
    fn test_startup_folder_without_a_destination_falls_back_to_restore() {
        for folder in [None, Some(""), Some("   ")] {
            let config = AppConfig {
                window: WindowConfig {
                    startup_location: Some(STARTUP_LOCATION_FOLDER.to_string()),
                    startup_folder: folder.map(str::to_string),
                    ..Default::default()
                },
                ..Default::default()
            };
            assert_eq!(
                config.startup_location(),
                StartupLocation::Restore,
                "{folder:?} should fall back to restoring the previous session"
            );
        }
    }

    /// An unknown value falls back to the default (restore) and **does not drop the whole config
    /// to its defaults** (same shape as #1261).
    #[test]
    fn test_startup_location_unknown_value_falls_back_to_restore() {
        for value in [STARTUP_LOCATION_RESTORE, "Home", "last-session", "true", ""] {
            let toml_str = format!(
                r#"
[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true
startup_location = "{value}"
startup_folder = "D:\\work"
"#
            );
            let loaded: AppConfig =
                toml::from_str(&toml_str).unwrap_or_else(|e| panic!("{value:?} should parse: {e}"));
            assert_eq!(
                loaded.startup_location(),
                StartupLocation::Restore,
                "{value:?} should fall back to restoring the previous session"
            );
            // The other keys survive even with an unknown value (no fallback of the whole config).
            assert_eq!(loaded.window.width, 1024);
        }
    }

    /// The last compression format (#866) survives a TOML roundtrip. It is checked for every
    /// format, so adding a format widens this check automatically.
    #[test]
    fn test_last_compress_format_roundtrip() {
        for format in ArchiveFormat::ALL {
            let config = AppConfig {
                last_compress_format: Some(format.config_key().to_string()),
                ..Default::default()
            };
            let toml_str = toml::to_string(&config).expect("serialize");
            let loaded: AppConfig = toml::from_str(&toml_str).expect("deserialize");
            assert_eq!(
                loaded.last_compress_format(),
                *format,
                "{format:?} does not survive a TOML roundtrip"
            );
        }
    }

    /// The extraction option "do not create a single-folder level" (#1364) survives a TOML
    /// roundtrip, and **unset is false**.
    ///
    /// The default is false because that is the previous behavior. If this flips to true, the
    /// extraction result of users who have not touched the setting silently becomes 1 level
    /// shallower.
    #[test]
    fn test_last_extract_skip_single_root_roundtrip() {
        assert!(
            !AppConfig::default().last_extract_skip_single_root(),
            "unset means \"create\" (as before)"
        );

        for value in [true, false] {
            let config = AppConfig {
                last_extract_skip_single_root: Some(value),
                ..Default::default()
            };
            let toml_str = toml::to_string(&config).expect("serialize");
            let loaded: AppConfig = toml::from_str(&toml_str).expect("deserialize");
            assert_eq!(
                loaded.last_extract_skip_single_root(),
                value,
                "{value} does not survive a TOML roundtrip"
            );
        }
    }

    /// Whether to open the folder after creating it (#1483) survives a TOML roundtrip, and
    /// **unset is false**.
    ///
    /// The default is false because that is the previous behavior. If this flips to true, `K` of
    /// users who have not touched the setting moves them to another folder when they meant only
    /// to type a name.
    #[test]
    fn test_last_create_dir_enter_created_roundtrip() {
        assert!(
            !AppConfig::default().last_create_dir_enter_created(),
            "unset means \"do not open\" (as before)"
        );

        for value in [true, false] {
            let config = AppConfig {
                last_create_dir_enter_created: Some(value),
                ..Default::default()
            };
            let toml_str = toml::to_string(&config).expect("serialize");
            let loaded: AppConfig = toml::from_str(&toml_str).expect("deserialize");
            assert_eq!(
                loaded.last_create_dir_enter_created(),
                value,
                "{value} does not survive a TOML roundtrip"
            );
        }
    }

    /// Unset and an unknown value both fall back to the default (ZIP) and **do not drag the other
    /// keys along**. This verifies the very reason it is held as an `Option<String>`.
    #[test]
    fn test_last_compress_format_unknown_value_falls_back_to_zip() {
        assert_eq!(
            AppConfig::default().last_compress_format(),
            ArchiveFormat::Zip,
            "unset is ZIP"
        );

        for value in ["rar", "ZIP", "", "tar.lz4"] {
            let toml_str = format!(
                r#"
last_compress_format = "{value}"

[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true
"#
            );
            let loaded: AppConfig =
                toml::from_str(&toml_str).unwrap_or_else(|e| panic!("{value:?} should parse: {e}"));
            assert_eq!(
                loaded.last_compress_format(),
                ArchiveFormat::Zip,
                "{value:?} should fall back to the default"
            );
            assert_eq!(
                loaded.window.width, 1024,
                "{value:?}: no fallback of the whole config"
            );
        }
    }

    /// The batch rename presets (#1452) survive a TOML roundtrip.
    #[test]
    fn test_batch_rename_presets_roundtrip() {
        let config = AppConfig {
            batch_rename_presets: Some(vec![
                BatchRenamePresetConfig {
                    name: Some("写真の連番".to_string()),
                    operation: Some("sequence".to_string()),
                    seq_prefix: Some("photo_".to_string()),
                    seq_start: Some(1),
                    seq_width: Some(3),
                    ..BatchRenamePresetConfig::default()
                },
                BatchRenamePresetConfig {
                    name: Some("空白をアンダースコアへ".to_string()),
                    operation: Some("replace".to_string()),
                    search: Some(" ".to_string()),
                    replace: Some("_".to_string()),
                    extension_scope: Some("full-name".to_string()),
                    ignore_case: Some(true),
                    ..BatchRenamePresetConfig::default()
                },
            ]),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        let loaded: AppConfig = toml::from_str(&toml_str).expect("deserialize");
        assert_eq!(
            loaded.batch_rename_presets, config.batch_rename_presets,
            "the preset does not survive a TOML roundtrip"
        );
    }

    /// Unset means "0 entries". A minimal hand-written entry can also be read **without dragging
    /// the other keys along**.
    ///
    /// This verifies the very reason the choices are held as an `Option<String>` (#1446). If a
    /// single unknown spelling dropped the whole `AppConfig` to its defaults, the next save would
    /// erase the original.
    #[test]
    fn test_batch_rename_presets_tolerate_partial_and_unknown_entries() {
        assert_eq!(
            AppConfig::default().batch_rename_presets,
            None,
            "unset is None (0 entries)"
        );

        let toml_str = r#"
[[batch_rename_presets]]
name = "名前だけ"

[[batch_rename_presets]]
name = "未知の綴り"
operation = "teleport"
search_mode = "fuzzy"
pad_target = "middle"

[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true
"#;
        let loaded: AppConfig =
            toml::from_str(toml_str).expect("should parse even with an unknown spelling");
        let presets = loaded
            .batch_rename_presets
            .expect("the entries should be readable");
        assert_eq!(presets.len(), 2);
        assert_eq!(presets[0].name.as_deref(), Some("名前だけ"));
        // Items that are not written stay None (the reading side falls back to the default).
        assert_eq!(presets[0].operation, None);
        // An unknown spelling also passes through as a string (discarding it or falling back to
        // the default is the job of the reading side).
        assert_eq!(presets[1].operation.as_deref(), Some("teleport"));
        assert_eq!(loaded.window.width, 1024, "no fallback of the whole config");
    }

    /// The pattern mark presets (#1487) survive a TOML roundtrip.
    #[test]
    fn test_mark_pattern_presets_roundtrip() {
        let config = AppConfig {
            mark_pattern_presets: Some(vec![
                MarkPatternPresetConfig {
                    name: Some("画像だけ".to_string()),
                    pattern: Some("-F *.jpg;*.png".to_string()),
                },
                MarkPatternPresetConfig {
                    name: Some("連番の写真".to_string()),
                    pattern: Some(r"m/^img\d+\.jpg$/".to_string()),
                },
            ]),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        let loaded: AppConfig = toml::from_str(&toml_str).expect("deserialize");
        assert_eq!(
            loaded.mark_pattern_presets, config.mark_pattern_presets,
            "the preset does not survive a TOML roundtrip"
        );
    }

    /// Unset means "0 entries". An entry missing its pattern can also be read **without dragging
    /// the other keys along**.
    ///
    /// This verifies the very reason the content is held as a raw single line rather than being
    /// decomposed into a parse result (#1487). Even with one entry whose syntax cannot be read,
    /// parsing the config does not fail and the list can be opened.
    #[test]
    fn test_mark_pattern_presets_tolerate_partial_and_unreadable_entries() {
        assert_eq!(
            AppConfig::default().mark_pattern_presets,
            None,
            "unset is None (0 entries)"
        );

        let toml_str = r#"
[[mark_pattern_presets]]
name = "名前だけ"

[[mark_pattern_presets]]
name = "閉じていない正規表現"
pattern = "m/^img"

[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true
"#;
        let loaded: AppConfig =
            toml::from_str(toml_str).expect("should parse even when the syntax cannot be read");
        let presets = loaded
            .mark_pattern_presets
            .expect("the entries should be readable");
        assert_eq!(presets.len(), 2);
        assert_eq!(presets[0].name.as_deref(), Some("名前だけ"));
        assert_eq!(
            presets[0].pattern(),
            "",
            "items that are not written are an empty string"
        );
        // A syntax that cannot be executed also passes through as a string (whether it can be
        // read is decided at run time).
        assert_eq!(presets[1].pattern(), "m/^img");
        assert_eq!(loaded.window.width, 1024, "no fallback of the whole config");
    }

    /// The savable filter presets (#1451) survive a TOML roundtrip.
    #[test]
    fn test_saved_filters_roundtrip() {
        let config = AppConfig {
            saved_filters: Some(vec![
                SavedFilterConfig {
                    name: Some("大きい画像".to_string()),
                    query: Some("*.jpg size:>=1MB".to_string()),
                },
                SavedFilterConfig {
                    name: Some("最近の更新".to_string()),
                    query: Some("after:2026-01-01".to_string()),
                },
            ]),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        let loaded: AppConfig = toml::from_str(&toml_str).expect("deserialize");
        assert_eq!(
            loaded.saved_filters, config.saved_filters,
            "the preset does not survive a TOML roundtrip"
        );
    }

    /// Unset means "0 entries". An existing settings file (one without `saved_filters`) can be
    /// read.
    #[test]
    fn test_saved_filters_tolerate_missing_section() {
        assert_eq!(
            AppConfig::default().saved_filters,
            None,
            "unset is None (0 entries)"
        );

        let toml_str = r#"
[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true
"#;
        let loaded: AppConfig = toml::from_str(toml_str)
            .expect("an existing config without saved_filters should be readable");
        assert_eq!(loaded.saved_filters, None);
        assert_eq!(loaded.window.width, 1024, "no fallback of the whole config");
    }

    /// The compression level (#1454) also survives a TOML roundtrip as a setting.
    #[test]
    fn test_last_compress_level_roundtrip() {
        for level in CompressionLevel::ALL {
            let config = AppConfig {
                last_compress_level: Some(level.config_key().to_string()),
                ..Default::default()
            };
            let toml_str = toml::to_string(&config).expect("serialize");
            let loaded: AppConfig = toml::from_str(&toml_str).expect("deserialize");
            assert_eq!(
                loaded.last_compress_level(),
                *level,
                "{level:?} does not survive a TOML roundtrip"
            );
        }
    }

    /// Unset and an unknown value both fall back to the default (standard) and **do not drag the
    /// other keys along**. It is an `Option<String>` for the same reason as
    /// `last_compress_format`.
    #[test]
    fn test_last_compress_level_unknown_value_falls_back_to_normal() {
        assert_eq!(
            AppConfig::default().last_compress_level(),
            CompressionLevel::Normal,
            "unset is standard"
        );

        for value in ["ultra", "Best", "", "9"] {
            let toml_str = format!(
                r#"
last_compress_level = "{value}"

[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true
"#
            );
            let loaded: AppConfig =
                toml::from_str(&toml_str).unwrap_or_else(|e| panic!("{value:?} should parse: {e}"));
            assert_eq!(
                loaded.last_compress_level(),
                CompressionLevel::Normal,
                "{value:?} should fall back to the default"
            );
            assert_eq!(
                loaded.window.width, 1024,
                "{value:?}: no fallback of the whole config"
            );
        }
    }

    /// The list of collapsed sections is kept, order included, across a TOML roundtrip (#659).
    #[test]
    fn test_collapsed_tree_sections_roundtrip() {
        let config = AppConfig {
            window: WindowConfig {
                collapsed_tree_sections: Some(vec![
                    "drives://".to_string(),
                    "cloud://".to_string(),
                ]),
                ..Default::default()
            },
            ..Default::default()
        };

        let loaded = roundtrip(config);

        assert_eq!(
            loaded.window.collapsed_tree_sections,
            Some(vec!["drives://".to_string(), "cloud://".to_string()])
        );
    }

    /// "Every section expanded" survives a roundtrip even when saved explicitly as an empty Vec
    /// (#659).
    #[test]
    fn test_collapsed_tree_sections_empty_roundtrip() {
        let config = AppConfig {
            window: WindowConfig {
                collapsed_tree_sections: Some(Vec::new()),
                ..Default::default()
            },
            ..Default::default()
        };

        let loaded = roundtrip(config);

        assert_eq!(loaded.window.collapsed_tree_sections, Some(Vec::new()));
    }

    /// An old config without the key falls back to `None` (= everything expanded) (#659).
    /// `None` is not written to TOML, so serializing the default config yields the old format as
    /// is.
    #[test]
    fn test_collapsed_tree_sections_absent_in_old_config() {
        let toml_str =
            toml::to_string(&AppConfig::default()).expect("failed to serialize AppConfig");
        assert!(
            !toml_str.contains("collapsed_tree_sections"),
            "None is assumed not to be written to TOML: {toml_str}"
        );

        let loaded: AppConfig = toml::from_str(&toml_str).expect("failed to deserialize AppConfig");
        assert_eq!(loaded.window.collapsed_tree_sections, None);
    }

    /// The list of hidden sections is kept across a TOML roundtrip (#2999).
    #[test]
    fn test_hidden_tree_sections_roundtrip() {
        let config = AppConfig {
            window: WindowConfig {
                hidden_tree_sections: Some(vec!["wsl://".to_string(), "devices://".to_string()]),
                ..Default::default()
            },
            ..Default::default()
        };

        let loaded = roundtrip(config);

        assert_eq!(
            loaded.window.hidden_tree_sections,
            Some(vec!["wsl://".to_string(), "devices://".to_string()])
        );
    }

    /// An old config without the key hides nothing (#2999).
    #[test]
    fn test_hidden_tree_sections_absent_in_old_config() {
        let toml_str =
            toml::to_string(&AppConfig::default()).expect("failed to serialize AppConfig");
        assert!(
            !toml_str.contains("hidden_tree_sections"),
            "None is assumed not to be written to TOML: {toml_str}"
        );

        let loaded: AppConfig = toml::from_str(&toml_str).expect("failed to deserialize AppConfig");
        assert_eq!(loaded.window.hidden_tree_sections, None);
        assert!(!loaded.window.is_tree_section_hidden("wsl://"));
    }

    /// The match is exact on the root path string (#2999).
    #[test]
    fn test_is_tree_section_hidden_matches_exact_root() {
        let window = WindowConfig {
            hidden_tree_sections: Some(vec!["wsl://".to_string()]),
            ..Default::default()
        };

        assert!(window.is_tree_section_hidden("wsl://"));
        assert!(!window.is_tree_section_hidden("devices://"));
        assert!(!window.is_tree_section_hidden("wsl:"));
    }

    /// The list of expanded nodes is kept **order included** across a TOML roundtrip (#1456).
    ///
    /// The order is not decoration — restoration assumes opening from the ancestors down, so if the
    /// shallow-first order breaks, a branch that lost its ancestor remains when the list is cut at
    /// the limit.
    #[test]
    fn test_expanded_tree_nodes_roundtrip() {
        let config = AppConfig {
            window: WindowConfig {
                expanded_tree_nodes: Some(vec![
                    "C:\\".to_string(),
                    r"C:\Users".to_string(),
                    r"C:\Users\foo".to_string(),
                ]),
                ..Default::default()
            },
            ..Default::default()
        };

        let loaded = roundtrip(config);

        assert_eq!(
            loaded.window.expanded_tree_nodes,
            Some(vec![
                "C:\\".to_string(),
                r"C:\Users".to_string(),
                r"C:\Users\foo".to_string(),
            ])
        );
    }

    /// "Nothing is expanded" survives a roundtrip even when saved explicitly as an empty Vec
    /// (#1456).
    #[test]
    fn test_expanded_tree_nodes_empty_roundtrip() {
        let config = AppConfig {
            window: WindowConfig {
                expanded_tree_nodes: Some(Vec::new()),
                ..Default::default()
            },
            ..Default::default()
        };

        let loaded = roundtrip(config);

        assert_eq!(loaded.window.expanded_tree_nodes, Some(Vec::new()));
    }

    /// An old config without the key falls back to `None` (= do not restore) (#1456).
    #[test]
    fn test_expanded_tree_nodes_absent_in_old_config() {
        let toml_str =
            toml::to_string(&AppConfig::default()).expect("failed to serialize AppConfig");
        assert!(
            !toml_str.contains("expanded_tree_nodes"),
            "None is assumed not to be written to TOML: {toml_str}"
        );

        let loaded: AppConfig = toml::from_str(&toml_str).expect("failed to deserialize AppConfig");
        assert_eq!(loaded.window.expanded_tree_nodes, None);
    }

    #[test]
    fn test_app_config_serialization() {
        // Check that AppConfig can be serialized and deserialized
        let config = AppConfig::default();
        let loaded = roundtrip(config.clone());

        assert_eq!(loaded.window.width, config.window.width);
        assert_eq!(loaded.window.height, config.window.height);
        assert_eq!(loaded.window.splitter_pos, config.window.splitter_pos);
    }

    #[test]
    fn test_theme_config_default() {
        let config = ThemeConfig::default();
        // Since it derives Default, string defaults to empty
        assert_eq!(config.mode, "");
        assert_eq!(config.font_family, None);
        assert_eq!(config.font_size, None);
        // The default of the rendering effects (#1421) is the empty string = "auto" (automatic
        // detection, as it is now).
        assert_eq!(config.backdrop, "");
        assert_eq!(config.animations, "");
        assert!(config.backdrop_allowed());
        assert!(config.animations_allowed());
    }

    #[test]
    fn test_app_config_with_theme() {
        let config = AppConfig {
            theme: Some(ThemeConfig {
                mode: "dark".to_string(),
                font_family: Some("Consolas".to_string()),
                font_size: Some(12),
                ..Default::default()
            }),
            ..Default::default()
        };

        let loaded = roundtrip(config);

        let theme = loaded.theme.expect("Theme should be present");
        assert_eq!(theme.mode, "dark");
        assert_eq!(theme.font_family, Some("Consolas".to_string()));
        assert_eq!(theme.font_size, Some(12));
    }

    /// Only `"off"` disables the rendering effects (#1421). Case is ignored, and every other
    /// spelling falls back to automatic detection (`"auto"`) — the same convention as `mode`
    /// folding an unknown string to `System`, so that one misspelled line does not turn into
    /// "the effects vanished".
    #[test]
    fn theme_effects_are_only_disabled_by_off() {
        for (value, allowed) in [
            ("", true),
            ("auto", true),
            ("AUTO", true),
            ("on", true),
            ("なんでもない値", true),
            ("off", false),
            ("OFF", false),
            ("Off", false),
        ] {
            let config = ThemeConfig {
                backdrop: value.to_string(),
                animations: value.to_string(),
                ..Default::default()
            };
            assert_eq!(
                config.backdrop_allowed(),
                allowed,
                "resolution of backdrop = {value:?}"
            );
            assert_eq!(
                config.animations_allowed(),
                allowed,
                "resolution of animations = {value:?}"
            );
        }
    }

    /// The two effects are independent (turning one off leaves the other on automatic detection).
    #[test]
    fn theme_effects_are_independent_of_each_other() {
        let config = ThemeConfig {
            backdrop: "off".to_string(),
            ..Default::default()
        };
        assert!(!config.backdrop_allowed());
        assert!(config.animations_allowed());
    }

    /// A settings file that writes only the rendering effects in `[theme]` goes through the **real
    /// `load()` route** (`toml::Value::try_into`), and the values written take effect as is.
    ///
    /// `ThemeConfig` gained a non-`Option` field, so if the container's `#[serde(default)]`
    /// (#1289) is missing, this file, which does not write `mode`, drops the whole `AppConfig` to
    /// its defaults. What is checked is not "did deserialization succeed" but **"could the values
    /// written be read"**.
    #[test]
    fn theme_effects_survive_a_config_file_without_the_other_theme_keys() {
        let toml_str = r#"
version = 1
language = "ja"

[theme]
backdrop = "off"
animations = "off"
"#;
        let value: toml::Value = toml::from_str(toml_str).expect("must be readable as TOML");
        let config: AppConfig = value.try_into().expect("must convert to AppConfig");

        assert_eq!(
            config.language,
            Some("ja".to_string()),
            "the other keys did not fall back to their defaults"
        );
        let theme = config.theme.expect("[theme] must be readable");
        assert!(!theme.backdrop_allowed());
        assert!(!theme.animations_allowed());
        assert_eq!(
            theme.mode, "",
            "a key that is not written defaults only its own field"
        );
    }

    /// #1430: A settings file that writes only the alternating row color goes through the **real
    /// `load()` route** and does not drop the other keys to their defaults. A color override stays
    /// `None` (= the derived color) unless it is written.
    #[test]
    fn alternating_rows_survive_a_config_file_without_the_other_theme_keys() {
        let toml_str = r##"
version = 1
language = "ja"

[theme]
alternating_rows = true
alternating_row_light = "#F0F0F0"
"##;
        let value: toml::Value = toml::from_str(toml_str).expect("must be readable as TOML");
        let config: AppConfig = value.try_into().expect("must convert to AppConfig");

        assert_eq!(
            config.language,
            Some("ja".to_string()),
            "the other keys did not fall back to their defaults"
        );
        let theme = config.theme.expect("[theme] must be readable");
        assert!(theme.alternating_rows);
        assert_eq!(theme.alternating_row_light.as_deref(), Some("#F0F0F0"));
        assert_eq!(theme.alternating_row_dark, None);
        assert!(
            theme.backdrop_allowed() && theme.animations_allowed(),
            "the rendering effects are not written, so they stay on automatic detection"
        );
    }

    /// #1430: The default is off. A settings file without the whole `[theme]` section can also be
    /// read.
    #[test]
    fn alternating_rows_default_to_off() {
        assert!(!ThemeConfig::default().alternating_rows);
        let config: AppConfig = toml::from_str("version = 1").expect("deserialize");
        assert!(config.theme.is_none_or(|t| !t.alternating_rows));
    }

    /// #1430: The setting survives a TOML roundtrip (it still applies after a restart).
    ///
    /// `alternating_rows` is a plain `bool` rather than an `Option<bool>`, so **off is always
    /// written out** — the accident where switching from on back to off removes the whole key and
    /// the old `true` survives (which #1429 avoids by writing `Some(false)` explicitly) cannot
    /// happen on the type's side.
    #[test]
    fn test_alternating_rows_toml_roundtrip() {
        for on in [true, false] {
            let config = AppConfig {
                theme: Some(ThemeConfig {
                    alternating_rows: on,
                    alternating_row_dark: Some("#343434".to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let toml_str = toml::to_string(&config).expect("serialize");
            assert!(
                toml_str.contains(&format!("alternating_rows = {on}")),
                "the key must remain even when off: {toml_str}"
            );
            let parsed = roundtrip(config);
            let theme = parsed.theme.expect("[theme] remains");
            assert_eq!(theme.alternating_rows, on);
            assert_eq!(theme.alternating_row_dark.as_deref(), Some("#343434"));
        }
    }

    #[test]
    fn test_app_config_with_language() {
        let config = AppConfig {
            language: Some("ja".to_string()),
            ..Default::default()
        };

        let loaded = roundtrip(config);

        assert_eq!(loaded.language, Some("ja".to_string()));
    }

    #[test]
    fn test_history_config_default() {
        let config = HistoryConfig::default();
        assert!(config.input_history.is_empty());
    }

    #[test]
    fn test_app_config_with_history() {
        let mut config = AppConfig::default();
        let history_config = HistoryConfig {
            input_history: vec!["C:\\input".to_string()],
            exclude_patterns: Vec::new(),
            drive_last_dirs: Default::default(),
            cursor_positions: Default::default(),
        };
        config.history = Some(history_config);
        config.registered_folders = Some(vec![RegisteredFolder::new("D:\\data".to_string())]);

        let loaded = roundtrip(config);

        let history = loaded.history.expect("History should be present");
        assert_eq!(history.input_history.len(), 1);
        assert_eq!(history.input_history[0], "C:\\input");
        let folders = loaded
            .registered_folders
            .expect("registered_folders should be present");
        assert_eq!(folders[0].path, "D:\\data");
    }

    #[test]
    fn test_pinned_folders_toml_roundtrip() {
        // Check that Pinned (#657) can roundtrip through TOML as a string array, independently of
        // registered_folders.
        let config = AppConfig {
            pinned_folders: Some(vec![
                "file://C:/Users/foo/Desktop".to_string(),
                "gdrive://root".to_string(),
            ]),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        // A single `pinned_folders = [...]` string array (not a [[pinned_folders]] table array).
        assert!(
            toml_str.contains("pinned_folders = ["),
            "pinned_folders should be a string array: {toml_str}"
        );
        let loaded = roundtrip(config);
        let pins = loaded
            .pinned_folders
            .expect("pinned_folders should be present");
        assert_eq!(
            pins,
            vec![
                "file://C:/Users/foo/Desktop".to_string(),
                "gdrive://root".to_string()
            ]
        );
        // It is a separate field from registered_folders, so the two do not get mixed up.
        assert!(loaded.registered_folders.is_none());
    }

    #[test]
    fn test_pinned_folders_reads_legacy_table_array() {
        // The old format (a {path=...} table array of [[pinned_folders]]) can also be read, with
        // the path absorbed.
        let toml_str = r#"
[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true

[[pinned_folders]]
path = "file://C:/Users/foo/Desktop"

[[pinned_folders]]
path = "gdrive://root"
label = "旧ラベル"
"#;
        let loaded: AppConfig = toml::from_str(toml_str).expect("legacy format should parse");
        assert_eq!(
            loaded.pinned_folders,
            Some(vec![
                "file://C:/Users/foo/Desktop".to_string(),
                "gdrive://root".to_string()
            ])
        );
    }

    #[test]
    fn test_pinned_folders_default_is_none() {
        // The default (uninitialized) is None. It is the criterion for the first-run seed check.
        assert!(AppConfig::default().pinned_folders.is_none());
    }

    /// The jump list's "Recent" is opt-out (#799). An old config without the whole section is
    /// also treated as enabled, and it stops only when `false` is given explicitly.
    #[test]
    fn test_jump_list_recent_enabled_defaults_to_true() {
        assert!(AppConfig::default().jump_list_recent_enabled());

        let config = AppConfig {
            jump_list: Some(JumpListConfig {
                recent_enabled: Some(false),
            }),
            ..Default::default()
        };
        assert!(!config.jump_list_recent_enabled());
        // The setting survives a TOML roundtrip.
        assert!(!roundtrip(config).jump_list_recent_enabled());
    }

    /// Resident mode (#1441) is opt-in. An old config without the whole `[resident]` section is
    /// also treated as no tray minimization and no hotkey.
    #[test]
    fn test_resident_defaults_to_off() {
        assert!(!AppConfig::default().tray_enabled());
        assert_eq!(AppConfig::default().global_hotkey(), None);

        let toml_str = r#"
[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true
"#;
        let loaded: AppConfig =
            toml::from_str(toml_str).expect("config without [resident] should parse");
        assert!(!loaded.tray_enabled());
        assert_eq!(loaded.global_hotkey(), None);
    }

    #[test]
    fn test_resident_roundtrip() {
        let config = AppConfig {
            resident: Some(ResidentConfig {
                tray: Some(true),
                hotkey: Some("Ctrl+Alt+F12".to_string()),
            }),
            ..Default::default()
        };
        let loaded = roundtrip(config);
        assert!(loaded.tray_enabled());
        assert_eq!(loaded.global_hotkey(), Some("Ctrl+Alt+F12"));
    }

    #[test]
    fn test_global_hotkey_blank_is_none() {
        let blank = AppConfig {
            resident: Some(ResidentConfig {
                tray: None,
                hotkey: Some("   ".to_string()),
            }),
            ..Default::default()
        };
        assert_eq!(blank.global_hotkey(), None);

        let padded = AppConfig {
            resident: Some(ResidentConfig {
                tray: None,
                hotkey: Some(" Ctrl+F9 ".to_string()),
            }),
            ..Default::default()
        };
        assert_eq!(padded.global_hotkey(), Some("Ctrl+F9"));
    }

    /// An old config that does not write `[[open_rules]]` has "no routing", i.e. every item opens
    /// with the Windows association (the same behavior as before #1358).
    #[test]
    fn open_rules_default_to_none_without_the_key() {
        assert!(AppConfig::default().open_rules().is_empty());
        assert!(AppConfig::default().open_rules.is_none());
    }

    /// `[[open_rules]]` keeps its order (= evaluation order) and values across a TOML roundtrip
    /// (#1358).
    #[test]
    fn open_rules_survive_a_toml_roundtrip_in_order() {
        let config = AppConfig {
            open_rules: Some(vec![
                LaunchRuleConfig {
                    patterns: Some("*.md".to_string()),
                    command: Some(r#""C:\tools\md.exe" --preview"#.to_string()),
                    commands: None,
                },
                LaunchRuleConfig {
                    patterns: Some("*.log;*.txt".to_string()),
                    command: Some("tail.exe".to_string()),
                    commands: None,
                },
            ]),
            ..Default::default()
        };

        let toml_str = toml::to_string(&config).expect("AppConfig must be writable to TOML");
        assert!(toml_str.contains("[[open_rules]]"), "{toml_str}");

        let parsed = roundtrip(config.clone());
        assert_eq!(parsed.open_rules, config.open_rules);
        let rules = parsed.open_rules();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].patterns(), Some("*.md"));
        assert_eq!(rules[0].command(), Some(r#""C:\tools\md.exe" --preview"#));
        assert_eq!(rules[1].patterns(), Some("*.log;*.txt"));
    }

    /// A row missing the pattern or the prefix is dropped by `open_rules()` (it stays in the
    /// config).
    ///
    /// The reason is the same as for `viewer_rules()` — the settings dialog can save a
    /// half-typed entry as is, so the decision to drop is gathered in the single place on the
    /// reading side.
    #[test]
    fn open_rules_drop_incomplete_entries_without_deleting_them() {
        let config = AppConfig {
            open_rules: Some(vec![
                LaunchRuleConfig {
                    patterns: Some("  ".to_string()),
                    command: Some("blank-pattern.exe".to_string()),
                    commands: None,
                },
                LaunchRuleConfig {
                    patterns: Some("*.md".to_string()),
                    command: None,
                    commands: None,
                },
                LaunchRuleConfig {
                    patterns: Some("*.log".to_string()),
                    command: Some("tail.exe".to_string()),
                    commands: None,
                },
            ]),
            ..Default::default()
        };

        let rules = config.open_rules();
        assert_eq!(rules.len(), 1, "only the usable rows remain");
        assert_eq!(rules[0].patterns(), Some("*.log"));
        assert_eq!(
            config.open_rules.as_ref().map(Vec::len),
            Some(3),
            "do not remove it from the config (do not create a \"saved it, but it was gone after reopening\")"
        );
    }

    /// The openers of one row are ordered `command` then `commands` (#1919). Whitespace-only
    /// elements are dropped.
    ///
    /// This order becomes the order of the selection menu as is, so if it were swapped, what the
    /// user wrote thinking of it as the "first" would appear second.
    #[test]
    fn a_launch_rule_lists_its_commands_in_written_order() {
        let rule = LaunchRuleConfig {
            patterns: Some("*.md".to_string()),
            command: Some("  md.exe  ".to_string()),
            commands: Some(vec![
                "  code.exe  ".to_string(),
                "   ".to_string(),
                "notepad.exe".to_string(),
            ]),
        };

        assert_eq!(rule.commands(), vec!["md.exe", "code.exe", "notepad.exe"]);
        assert_eq!(
            rule.command(),
            Some("md.exe"),
            "the first one can be looked up as before"
        );
    }

    /// A row that leaves `command` empty and writes only `commands` is also a **usable row**
    /// (#1919).
    ///
    /// If `is_runnable` looked only at whether `command` exists, this shape would be misjudged as
    /// a "half-typed row" and dropped at run time, becoming "saved but has no effect".
    #[test]
    fn a_rule_with_only_extra_commands_is_runnable() {
        let config = AppConfig {
            open_rules: Some(vec![
                LaunchRuleConfig {
                    patterns: Some("*.md".to_string()),
                    command: None,
                    commands: Some(vec!["code.exe".to_string()]),
                },
                LaunchRuleConfig {
                    patterns: Some("*.log".to_string()),
                    command: None,
                    commands: Some(vec!["   ".to_string()]),
                },
            ]),
            ..Default::default()
        };

        let rules = config.open_rules();
        assert_eq!(
            rules.len(),
            1,
            "only rows with no usable prefix at all are dropped"
        );
        assert_eq!(rules[0].patterns(), Some("*.md"));
        assert_eq!(rules[0].commands(), vec!["code.exe"]);
    }

    /// `commands` keeps its order across a TOML roundtrip (#1919).
    ///
    /// **A row that writes only 1 entry does not emit the `commands` key at all**
    /// (`skip_serializing_if`). If it were emitted, the `config.toml` of a user who keeps using 1
    /// entry as in #1358 would be rewritten just by opening and closing the settings dialog.
    #[test]
    fn open_rules_survive_a_toml_roundtrip_with_several_commands() {
        let config = AppConfig {
            open_rules: Some(vec![
                LaunchRuleConfig {
                    patterns: Some("*.md".to_string()),
                    command: Some("md.exe".to_string()),
                    commands: Some(vec!["code.exe".to_string(), "notepad.exe".to_string()]),
                },
                LaunchRuleConfig {
                    patterns: Some("*.log".to_string()),
                    command: Some("tail.exe".to_string()),
                    commands: None,
                },
            ]),
            ..Default::default()
        };

        let toml_str = toml::to_string_pretty(&config).expect("serialize");
        assert_eq!(
            toml_str.matches("commands").count(),
            1,
            "do not write `commands` for a row with only 1 entry: {toml_str}"
        );

        // A row that has `commands = []` written by hand also loses the whole key, since it means
        // nothing. If only `Option::is_none` were checked, this would remain as `commands = []`.
        let empty = AppConfig {
            open_rules: Some(vec![LaunchRuleConfig {
                patterns: Some("*.md".to_string()),
                command: Some("md.exe".to_string()),
                commands: Some(Vec::new()),
            }]),
            ..Default::default()
        };
        let empty_toml = toml::to_string_pretty(&empty).expect("serialize");
        assert!(
            !empty_toml.contains("commands"),
            "an empty array is not written out: {empty_toml}"
        );

        let parsed: AppConfig = toml::from_str(&toml_str).expect("deserialize");
        assert_eq!(parsed.open_rules, config.open_rules);
        let rules = parsed.open_rules();
        assert_eq!(
            rules[0].commands(),
            vec!["md.exe", "code.exe", "notepad.exe"]
        );
        assert_eq!(rules[1].commands(), vec!["tail.exe"]);
    }

    /// An entry that does not write `patterns` has no filtering (settings from before #1358 work
    /// unchanged). Whitespace only is also folded into unspecified.
    #[test]
    fn user_command_patterns_fold_blank_values_to_unset() {
        let cases = [
            (None, None, "the key is absent"),
            (Some(""), None, "empty string"),
            (Some("   "), None, "whitespace only"),
            (
                Some("  *.png;*.jpg  "),
                Some("*.png;*.jpg"),
                "surrounding whitespace is dropped",
            ),
        ];
        for (raw, expected, desc) in cases {
            let entry = UserCommandConfig {
                name: Some("画像".to_string()),
                program: Some("view.exe".to_string()),
                patterns: raw.map(str::to_string),
                ..Default::default()
            };
            assert_eq!(entry.patterns(), expected, "{desc}");
            assert!(
                entry.is_runnable(),
                "{desc}: whether a pattern exists does not affect whether it can run"
            );
        }
    }

    /// `when` (#1736) is kept across a TOML roundtrip if written, and the key itself does not
    /// appear in the output if unset (a guard for `skip_serializing_if`).
    #[test]
    fn user_command_when_round_trips_and_is_omitted_when_unset() {
        let config = AppConfig {
            user_commands: Some(vec![UserCommandConfig {
                name: Some("画像".to_string()),
                program: Some("view.exe".to_string()),
                when: Some("type:image".to_string()),
                ..Default::default()
            }]),
            ..Default::default()
        };

        let toml_str = toml::to_string_pretty(&config).expect("serialize");
        assert!(toml_str.contains("when"), "{toml_str}");
        assert_eq!(
            roundtrip(config).user_commands()[0].when(),
            Some("type:image")
        );

        let unset = AppConfig {
            user_commands: Some(vec![UserCommandConfig {
                name: Some("いつでも".to_string()),
                program: Some("tool.exe".to_string()),
                ..Default::default()
            }]),
            ..Default::default()
        };
        let unset_toml = toml::to_string_pretty(&unset).expect("serialize");
        assert!(
            !unset_toml.contains("when"),
            "do not write it out when unset: {unset_toml}"
        );
        assert_eq!(roundtrip(unset).user_commands()[0].when(), None);
    }

    /// An old config that does not write routing has "no routing" (the same behavior as before
    /// #1384).
    #[test]
    fn viewer_rules_default_to_none_without_the_section() {
        assert!(AppConfig::default().viewer_rules().is_empty());

        let only_command = AppConfig {
            viewer: Some(ViewerConfig {
                command: Some("v.exe".to_string()),
                rules: None,
            }),
            ..Default::default()
        };
        assert!(only_command.viewer_rules().is_empty());
        assert_eq!(only_command.viewer_command(), Some("v.exe"));
    }

    /// Routing keeps its order (= evaluation order) and values across a TOML roundtrip (#1384).
    #[test]
    fn viewer_rules_survive_a_toml_roundtrip_in_order() {
        let config = AppConfig {
            viewer: Some(ViewerConfig {
                command: Some("fallback.exe".to_string()),
                rules: Some(vec![
                    LaunchRuleConfig {
                        patterns: Some("*.log;*.txt".to_string()),
                        command: Some(r#""C:\tools\tail.exe" -f"#.to_string()),
                        commands: None,
                    },
                    LaunchRuleConfig {
                        patterns: Some("*.bin".to_string()),
                        command: Some("hex.exe".to_string()),
                        commands: None,
                    },
                ]),
            }),
            ..Default::default()
        };

        let toml_str = toml::to_string(&config).expect("AppConfig must be writable to TOML");
        assert!(toml_str.contains("[[viewer.rules]]"), "{toml_str}");

        let parsed = roundtrip(config.clone());
        assert_eq!(parsed.viewer, config.viewer);
        let rules = parsed.viewer_rules();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].patterns(), Some("*.log;*.txt"));
        assert_eq!(rules[0].command(), Some(r#""C:\tools\tail.exe" -f"#));
        assert_eq!(rules[1].patterns(), Some("*.bin"));
    }

    /// A row missing the pattern or the prefix is dropped by `viewer_rules()` (it stays in the
    /// config).
    ///
    /// The settings dialog can save a half-typed entry as is, so the decision to drop is in this
    /// single place. Conversely, if it were removed from the config, it would become "saved it,
    /// but it was gone after reopening".
    #[test]
    fn viewer_rules_drop_incomplete_entries_without_deleting_them() {
        let config = AppConfig {
            viewer: Some(ViewerConfig {
                command: None,
                rules: Some(vec![
                    LaunchRuleConfig {
                        patterns: Some("  ".to_string()),
                        command: Some("v.exe".to_string()),
                        commands: None,
                    },
                    LaunchRuleConfig {
                        patterns: Some("*.log".to_string()),
                        command: Some("  ".to_string()),
                        commands: None,
                    },
                    LaunchRuleConfig {
                        patterns: None,
                        command: None,
                        commands: None,
                    },
                    LaunchRuleConfig {
                        patterns: Some("  *.bin  ".to_string()),
                        command: Some("  hex.exe  ".to_string()),
                        commands: None,
                    },
                ]),
            }),
            ..Default::default()
        };

        let rules = config.viewer_rules();
        assert_eq!(rules.len(), 1, "only the 4th row is usable");
        assert_eq!(
            rules[0].patterns(),
            Some("*.bin"),
            "surrounding whitespace is dropped"
        );
        assert_eq!(rules[0].command(), Some("hex.exe"));
        assert_eq!(
            config
                .viewer
                .as_ref()
                .unwrap()
                .rules
                .as_ref()
                .unwrap()
                .len(),
            4,
            "only the reading side drops it; it is not removed from the config"
        );
    }

    /// An old config without the whole `[editor]` section means "no explicit setting, 1 cursor
    /// row" (#1490).
    ///
    /// **This is the acceptance condition for the default in this Issue** — the behavior of an
    /// environment where the settings were not touched must be the same as up to #1886.
    #[test]
    fn editor_settings_default_to_the_pre_1490_behavior() {
        let config = AppConfig::default();
        assert_eq!(config.editor_command(), None);
        assert_eq!(config.editor_multiple(), EditorMultiple::Focused);
        assert_eq!(
            config.editor_confirm_threshold(),
            DEFAULT_LAUNCH_CONFIRM_THRESHOLD as usize
        );
    }

    /// An explicit setting folds whitespace only into unspecified (the same convention as
    /// `viewer_command`, #1490).
    ///
    /// The settings dialog saves the result of emptying the input field as `Some("")` (because
    /// removing the whole key would leave the old value), so without folding it here you get "I
    /// cleared the setting, yet `E` still opens that app". Whitespace in the middle separates
    /// arguments, so it is not dropped.
    #[test]
    fn editor_command_folds_blank_values_to_unset() {
        // (description, stored value, resolved result)
        let cases: [(&str, Option<&str>, Option<&str>); 5] = [
            ("the key is absent", None, None),
            ("blank", Some(""), None),
            ("whitespace only", Some("   "), None),
            ("trims both ends", Some("  code.exe  "), Some("code.exe")),
            (
                "whitespace in the middle separates arguments, so it stays",
                Some(r#""C:\app\code.exe" -n"#),
                Some(r#""C:\app\code.exe" -n"#),
            ),
        ];

        for (desc, stored, expected) in cases {
            let config = AppConfig {
                editor: Some(EditorConfig {
                    command: stored.map(str::to_string),
                    ..Default::default()
                }),
                ..Default::default()
            };
            assert_eq!(config.editor_command(), expected, "{desc}");
            assert_eq!(
                roundtrip(config).editor_command(),
                expected,
                "{desc} (after the TOML roundtrip)"
            );
        }
    }

    #[test]
    fn diff_command_blank_is_none() {
        let cases: [(Option<&str>, Option<&str>); 4] = [
            (None, None),
            (Some(""), None),
            (Some("   "), None),
            (Some("  wm.exe /u  "), Some("wm.exe /u")),
        ];
        for (stored, expected) in cases {
            let config = AppConfig {
                diff: Some(DiffConfig {
                    command: stored.map(str::to_string),
                }),
                ..Default::default()
            };
            assert_eq!(config.diff_command(), expected, "{stored:?}");
        }
        assert_eq!(AppConfig::default().diff_command(), None);
    }

    #[test]
    fn diff_config_roundtrip() {
        let command = r#""C:\Program Files\WinMerge\WinMergeU.exe" /u /e"#;
        let config = AppConfig {
            diff: Some(DiffConfig {
                command: Some(command.to_string()),
            }),
            ..Default::default()
        };
        assert_eq!(roundtrip(config).diff_command(), Some(command));
    }

    #[test]
    fn diff_absent_is_not_serialized() {
        let toml_str = toml::to_string(&AppConfig::default()).expect("serialize");
        assert!(!toml_str.contains("[diff]"), "{toml_str}");
    }

    /// The multi-selection behavior accepts only the 3 known values, and an unknown value falls
    /// back to the default (#1490).
    ///
    /// So that an unknown value does not fail the deserialization of the whole `AppConfig`, the
    /// config side stays an `Option<String>`. The point is that the fallback target is the
    /// default = keeping the status quo; a config with a misspelling must not turn into **a
    /// different behavior**.
    #[test]
    fn editor_multiple_accepts_the_three_known_values_and_falls_back() {
        // (stored value, resolved result)
        let cases: [(Option<&str>, EditorMultiple); 7] = [
            (None, EditorMultiple::Focused),
            (Some("focused"), EditorMultiple::Focused),
            (Some("together"), EditorMultiple::Together),
            (Some("separate"), EditorMultiple::Separate),
            (Some("  together  "), EditorMultiple::Together),
            (Some(""), EditorMultiple::Focused),
            (Some("parallel"), EditorMultiple::Focused),
        ];

        for (stored, expected) in cases {
            let config = AppConfig {
                editor: Some(EditorConfig {
                    multiple: stored.map(str::to_string),
                    ..Default::default()
                }),
                ..Default::default()
            };
            assert_eq!(config.editor_multiple(), expected, "{stored:?}");
            assert_eq!(
                roundtrip(config).editor_multiple(),
                expected,
                "{stored:?} (after the TOML roundtrip)"
            );
        }
    }

    /// The confirmation threshold is clamped **on the reading side too** (#1490).
    ///
    /// The writing side of the settings panel has the same clamp, but **that is a different
    /// function** and a hand-written `config.toml` does not go through it. If this is removed,
    /// `confirm_threshold = -1` overflows at `(-1i64) as usize` and breaks silently, with **the
    /// gate never firing**.
    #[test]
    fn editor_confirm_threshold_is_clamped_on_read() {
        // (description, stored value, resolved result)
        let cases: [(&str, Option<i64>, usize); 5] = [
            (
                "unset is the default",
                None,
                DEFAULT_LAUNCH_CONFIRM_THRESHOLD as usize,
            ),
            ("0 means never confirm", Some(0), 0),
            ("passes through as is", Some(25), 25),
            ("a negative value becomes 0 (no overflow)", Some(-1), 0),
            (
                "an order of magnitude too large is capped at the upper limit",
                Some(MAX_LAUNCH_CONFIRM_THRESHOLD + 1),
                MAX_LAUNCH_CONFIRM_THRESHOLD as usize,
            ),
        ];

        for (desc, stored, expected) in cases {
            let config = AppConfig {
                editor: Some(EditorConfig {
                    confirm_threshold: stored,
                    ..Default::default()
                }),
                ..Default::default()
            };
            assert_eq!(config.editor_confirm_threshold(), expected, "{desc}");
        }
    }

    /// The confirmation threshold of user commands is also clamped on the reading side (#1345).
    ///
    /// Even though it shares the same constants with `[editor]`, **the accessors are separate**,
    /// so removing the clamp on one side leaves the test on the other side green. The same table
    /// is run through here too.
    #[test]
    fn user_command_confirm_threshold_is_clamped_on_read() {
        // (description, stored value, resolved result)
        let cases: [(&str, Option<i64>, usize); 5] = [
            (
                "unset is the default",
                None,
                DEFAULT_LAUNCH_CONFIRM_THRESHOLD as usize,
            ),
            ("0 means never confirm", Some(0), 0),
            ("passes through as is", Some(25), 25),
            ("a negative value becomes 0 (no overflow)", Some(-1), 0),
            (
                "an order of magnitude too large is capped at the upper limit",
                Some(MAX_LAUNCH_CONFIRM_THRESHOLD + 1),
                MAX_LAUNCH_CONFIRM_THRESHOLD as usize,
            ),
        ];

        for (desc, stored, expected) in cases {
            let config = AppConfig {
                user_command: Some(UserCommandOptionsConfig {
                    confirm_threshold: stored,
                }),
                ..Default::default()
            };
            assert_eq!(config.user_command_confirm_threshold(), expected, "{desc}");
            assert_eq!(
                roundtrip(config).user_command_confirm_threshold(),
                expected,
                "{desc} (after the TOML roundtrip)"
            );
        }

        // An old config without the whole section can also be read as the default.
        assert_eq!(
            AppConfig::default().user_command_confirm_threshold(),
            DEFAULT_LAUNCH_CONFIRM_THRESHOLD as usize
        );
    }

    /// For `per_item`, unset and `false` mean "launch only once", and this does not change across
    /// a TOML roundtrip (#1345).
    ///
    /// A guard that the default is **the same as the not-written state**. If this flips to true,
    /// entries in an environment where the settings were not touched silently start N processes.
    #[test]
    fn per_item_defaults_to_a_single_launch_and_survives_a_roundtrip() {
        // (stored value, resolved result)
        let cases = [(None, false), (Some(false), false), (Some(true), true)];

        for (stored, expected) in cases {
            let config = AppConfig {
                user_commands: Some(vec![UserCommandConfig {
                    name: Some("ツール".to_string()),
                    program: Some("tool.exe".to_string()),
                    per_item: stored,
                    ..Default::default()
                }]),
                ..Default::default()
            };
            let read = |config: &AppConfig| config.user_commands()[0].per_item();
            assert_eq!(read(&config), expected, "{stored:?}");
            assert_eq!(
                read(&roundtrip(config)),
                expected,
                "{stored:?} (after the TOML roundtrip)"
            );
        }
    }

    /// An entry that has only a sequence of built-in commands (#1536) can be run. An entry that
    /// has **both** an executable and a sequence cannot decide which one to run, so it cannot be
    /// run (it is dropped from the launcher).
    #[test]
    fn steps_entry_is_runnable_without_program() {
        let entry = |program: Option<&str>, steps: Option<&[&str]>| UserCommandConfig {
            name: Some("まとめて".to_string()),
            program: program.map(str::to_string),
            steps: steps.map(|s| s.iter().map(|step| step.to_string()).collect()),
            ..Default::default()
        };
        type Case<'a> = (Option<&'a str>, Option<&'a [&'a str]>, bool, &'a str);
        let cases: [Case; 6] = [
            (None, Some(&["select-all"]), true, "sequence only"),
            (Some("tool.exe"), None, true, "executable only (old)"),
            (Some("tool.exe"), Some(&["select-all"]), false, "both"),
            (None, None, false, "neither"),
            (None, Some(&[]), false, "empty sequence"),
            (None, Some(&["  ", ""]), false, "sequence of blanks only"),
        ];
        for (program, steps, expected, desc) in cases {
            assert_eq!(entry(program, steps).is_runnable(), expected, "{desc}");
        }
    }

    /// `steps` (#1536) is read with surrounding whitespace and blank elements dropped, is kept
    /// across a TOML roundtrip, and the key itself does not appear in the output when unset.
    #[test]
    fn user_command_steps_round_trip_and_are_omitted_when_unset() {
        let config = AppConfig {
            user_commands: Some(vec![UserCommandConfig {
                name: Some("まとめて".to_string()),
                steps: Some(vec![
                    " select-all ".to_string(),
                    String::new(),
                    "clipboard-copy".to_string(),
                ]),
                ..Default::default()
            }]),
            ..Default::default()
        };
        assert_eq!(
            roundtrip(config).user_commands()[0].steps(),
            vec!["select-all", "clipboard-copy"]
        );

        let unset = AppConfig {
            user_commands: Some(vec![UserCommandConfig {
                name: Some("ツール".to_string()),
                program: Some("tool.exe".to_string()),
                ..Default::default()
            }]),
            ..Default::default()
        };
        let text = toml::to_string(&unset).expect("serialize");
        assert!(!text.contains("steps"), "wrote out an unset steps: {text}");
    }

    /// Natural-order sort is opt-out (#1357). An old config without the whole section is also
    /// treated as enabled, and it returns to plain lexicographic order only when `false` is given
    /// explicitly.
    #[test]
    fn test_natural_sort_enabled_defaults_to_true() {
        assert!(AppConfig::default().natural_sort_enabled());

        let config = AppConfig {
            sort: Some(SortConfig {
                natural: Some(false),
            }),
            ..Default::default()
        };
        assert!(!config.natural_sort_enabled());
        // The setting survives a TOML roundtrip (OFF is not left unsaved and reverted to ON).
        assert!(!roundtrip(config).natural_sort_enabled());
    }

    /// Using the Everything index is opt-out (#651). An old config without the whole section is
    /// also treated as enabled, and it returns to scan-only only when `false` is given
    /// explicitly.
    #[test]
    fn everything_search_is_on_by_default_and_roundtrips() {
        assert!(AppConfig::default().everything_search_enabled());

        let disabled: AppConfig = toml::from_str("[search]\neverything = false").unwrap();
        assert!(!disabled.everything_search_enabled());

        let enabled: AppConfig = toml::from_str("[search]\neverything = true").unwrap();
        assert!(enabled.everything_search_enabled());

        // The setting survives a TOML roundtrip (OFF is not left unsaved and reverted to ON).
        assert!(!roundtrip(disabled).everything_search_enabled());
    }

    /// Always-on auto-fit is opt-in (#1829). An old config without the whole section behaves as
    /// before (opens with the saved column widths).
    #[test]
    fn test_auto_fit_columns_defaults_to_false() {
        // Look at the default through the accessor. Asserting on `DEFAULT_AUTO_FIT_COLUMNS`
        // directly would merely evaluate a constant (clippy's `assertions_on_constants`) and
        // would not pass through a single resolution route.
        assert!(!AppConfig::default().auto_fit_columns_enabled());

        let config = AppConfig {
            columns: Some(ColumnsConfig {
                auto_fit: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(config.auto_fit_columns_enabled());
        // The setting survives a TOML roundtrip (ON is not left unsaved and reverted to the
        // default).
        assert!(roundtrip(config).auto_fit_columns_enabled());
    }

    /// Auto-hiding of columns is enabled by default (#1422). An old config without the whole
    /// section is also enabled, only an explicit false disables it, and this is kept across a
    /// TOML roundtrip.
    #[test]
    fn test_auto_hide_columns_defaults_to_true() {
        assert!(AppConfig::default().auto_hide_columns_enabled());

        let disabled = AppConfig {
            columns: Some(ColumnsConfig {
                auto_hide: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(!disabled.auto_hide_columns_enabled());
        // The setting survives a TOML roundtrip (false is not left unsaved and reverted to the
        // default true).
        assert!(!roundtrip(disabled).auto_hide_columns_enabled());
    }

    /// Having the preview's file stepping continue browsing into the neighboring folder is opt-in
    /// (#1408). An old config without the whole section behaves as before (stops at the edge of
    /// the folder).
    #[test]
    fn test_preview_advance_across_folders_defaults_to_false() {
        assert!(!AppConfig::default().preview_advance_across_folders());

        // It stays false even for an old config without a `[preview]` section (the convention of
        // #1289).
        let legacy: AppConfig =
            toml::from_str("version = 1").expect("cannot read the minimal config");
        assert!(!legacy.preview_advance_across_folders());
    }

    /// Both ON and OFF are kept across a TOML roundtrip (#1408). This prevents the key from being
    /// dropped when `false` is given explicitly, letting the old `true` survive (the same shape
    /// as #1429 onward).
    #[test]
    fn test_preview_advance_across_folders_survives_a_roundtrip() {
        let enabled = AppConfig {
            preview: Some(PreviewConfig {
                advance_across_folders: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(roundtrip(enabled).preview_advance_across_folders());

        let disabled = AppConfig {
            preview: Some(PreviewConfig {
                advance_across_folders: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        };
        let back = roundtrip(disabled)
            .preview
            .and_then(|c| c.advance_across_folders);
        assert_eq!(
            back,
            Some(false),
            "the key with an explicit false must not be dropped"
        );
    }

    /// The slideshow interval (#2015) defaults to 5 seconds when unset. The same holds for an old
    /// config without the `[preview]` section itself (the convention of #1289).
    #[test]
    fn preview_slideshow_interval_defaults_to_five_seconds() {
        assert_eq!(
            AppConfig::default().preview_slideshow_interval_secs(),
            DEFAULT_SLIDESHOW_INTERVAL_SECS as u32
        );

        let legacy: AppConfig =
            toml::from_str("version = 1").expect("cannot read the minimal config");
        assert_eq!(
            legacy.preview_slideshow_interval_secs(),
            DEFAULT_SLIDESHOW_INTERVAL_SECS as u32
        );
    }

    /// An out-of-range value is clamped on reading to [`MIN_SLIDESHOW_INTERVAL_SECS`] through
    /// [`MAX_SLIDESHOW_INTERVAL_SECS`] (the same shape as `inactive_opacity`).
    #[test]
    fn preview_slideshow_interval_is_clamped_into_range() {
        let zero = AppConfig {
            preview: Some(PreviewConfig {
                slideshow_interval_secs: Some(0),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(zero.preview_slideshow_interval_secs(), 1);

        let negative = AppConfig {
            preview: Some(PreviewConfig {
                slideshow_interval_secs: Some(-3),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(negative.preview_slideshow_interval_secs(), 1);

        let too_large = AppConfig {
            preview: Some(PreviewConfig {
                slideshow_interval_secs: Some(100_000),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(too_large.preview_slideshow_interval_secs(), 3600);
    }

    /// An explicit value is kept across a TOML roundtrip (#2015).
    #[test]
    fn preview_slideshow_interval_survives_a_roundtrip() {
        let config = AppConfig {
            preview: Some(PreviewConfig {
                slideshow_interval_secs: Some(12),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(roundtrip(config).preview_slideshow_interval_secs(), 12);
    }

    /// The preview's exclusion patterns (#1471) are kept, order included, across a TOML
    /// roundtrip. If the UNC `\\` breaks in the escape roundtrip, the whole network is not
    /// excluded even though it was meant to be.
    #[test]
    fn preview_excludes_survive_a_roundtrip() {
        let patterns = vec![r"\\*".to_string(), "*.pdf".to_string()];
        let config = AppConfig {
            preview: Some(PreviewConfig {
                excludes: Some(patterns.clone()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let back = roundtrip(config).preview.and_then(|c| c.excludes);
        assert_eq!(back, Some(patterns));
    }

    /// `[columns]` can be read even from a config that writes none of the other keys (the
    /// convention of #1289). If the section-level `#[serde(default)]` is lost, this file is
    /// thrown away as a whole and becomes "none of the settings I wrote take effect".
    #[test]
    fn auto_fit_survives_a_config_file_with_nothing_else() {
        let toml_str = "\
[columns]
auto_fit = true
";
        let config: AppConfig = toml::from_str(toml_str).expect("cannot read the minimal config");
        assert!(config.auto_fit_columns_enabled());
    }

    /// The 3 cursor-movement toggles (#1482) are off by default and are kept across a TOML
    /// roundtrip.
    #[test]
    fn test_cursor_nav_toggles_default_false_and_roundtrip() {
        let d = AppConfig::default();
        assert!(!d.wrap_cursor());
        assert!(!d.side_arrow_goes_up());
        assert!(!d.root_backspace_opens_drives());

        let config = AppConfig {
            navigation: Some(NavigationConfig {
                wrap_cursor: Some(true),
                side_arrow_go_up: Some(true),
                root_backspace_drives: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let loaded = roundtrip(config);
        assert!(loaded.wrap_cursor());
        assert!(loaded.side_arrow_goes_up());
        assert!(loaded.root_backspace_opens_drives());
    }

    /// Having "Up" during an instant filter first clear the filter is opt-in (#1442). An old
    /// config without the whole section behaves as before (moves to the parent in one step).
    #[test]
    fn test_filter_clear_on_go_up_defaults_to_false() {
        assert!(!AppConfig::default().filter_clear_on_go_up());

        let config = AppConfig {
            filter: Some(FilterConfig {
                clear_on_go_up: Some(true),
                hide_patterns: None,
                held_scopes_operations: None,
            }),
            ..Default::default()
        };
        assert!(config.filter_clear_on_go_up());
        // The setting survives a TOML roundtrip (ON is not left unsaved and reverted to the
        // default).
        assert!(roundtrip(config).filter_clear_on_go_up());
    }

    /// The always-hidden patterns common to all folders (#1457). The default is an empty slice;
    /// once set they are kept across a TOML roundtrip and can also be read through the real load
    /// route of raw TOML, like the other keys of `[filter]`.
    #[test]
    fn test_filter_hide_patterns_round_trip() {
        assert!(AppConfig::default().global_hide_patterns().is_empty());

        let config = AppConfig {
            filter: Some(FilterConfig {
                clear_on_go_up: None,
                hide_patterns: Some(vec!["desktop.ini".to_string(), "*.tmp".to_string()]),
                held_scopes_operations: None,
            }),
            ..Default::default()
        };
        assert_eq!(
            config.global_hide_patterns(),
            &["desktop.ini".to_string(), "*.tmp".to_string()]
        );
        assert_eq!(
            roundtrip(config).global_hide_patterns(),
            &["desktop.ini".to_string(), "*.tmp".to_string()]
        );

        let loaded: AppConfig = toml::from_str("[filter]\nhide_patterns = ['Thumbs.db']\n")
            .expect("cannot read a config with only hide_patterns");
        assert_eq!(loaded.global_hide_patterns(), &["Thumbs.db".to_string()]);

        let empty_section: AppConfig =
            toml::from_str("[filter]\n").expect("an empty section can also be read");
        assert!(empty_section.global_hide_patterns().is_empty());
    }

    /// Even for a config that has the `[filter]` section but lacks a key, only that key becomes
    /// the default (the container `#[serde(default)]` of #1289 takes effect).
    #[test]
    fn test_filter_section_without_key_falls_back_to_default() {
        let loaded: AppConfig =
            toml::from_str("[filter]\n").expect("an empty section can also be read");
        assert!(!loaded.filter_clear_on_go_up());
    }

    #[test]
    fn test_registered_folder_display_label_with_label() {
        let mut f = RegisteredFolder::new("C:\\Projects\\foo".to_string());
        f.label = Some("プロジェクト".to_string());
        assert_eq!(f.display_label(), "プロジェクト");
    }

    #[test]
    fn test_registered_folder_display_label_no_label() {
        let f = RegisteredFolder::new("C:\\Projects\\foo".to_string());
        assert_eq!(f.display_label(), "foo");
    }

    #[test]
    fn test_registered_folder_display_label_no_label_forward_slash() {
        let f = RegisteredFolder::new("sharepoint://sites/data".to_string());
        assert_eq!(f.display_label(), "data");
    }

    #[test]
    fn test_registered_folder_display_label_decodes_percent_encoding() {
        let f =
            RegisteredFolder::new("https://tenant.sharepoint.com/Shared%20Documents".to_string());
        assert_eq!(f.display_label(), "Shared Documents");
    }

    #[test]
    fn test_registered_folder_display_label_decodes_site_library() {
        let f = RegisteredFolder::new(
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents".to_string(),
        );
        assert_eq!(f.display_label(), "Shared Documents");
    }

    #[test]
    fn test_registered_folder_display_label_local_path_not_decoded() {
        // The percent sign in a local path is not converted (so the name of a real directory is
        // not changed)
        let f = RegisteredFolder::new("C:\\Projects\\foo%20bar".to_string());
        assert_eq!(f.display_label(), "foo%20bar");
    }

    #[test]
    fn test_registered_folder_alias_none_is_omitted_and_some_roundtrips() {
        // When None, the key is not written to TOML (so the look of an existing settings file does
        // not change).
        let plain = AppConfig {
            registered_folders: Some(vec![RegisteredFolder::new("C:\\p".to_string())]),
            ..AppConfig::default()
        };
        let text = toml::to_string(&plain).expect("can be serialized");
        assert!(!text.contains("alias"), "{text}");

        let mut aliased = RegisteredFolder::new("C:\\p".to_string());
        aliased.alias = Some("仕事".to_string());
        let config = AppConfig {
            registered_folders: Some(vec![aliased]),
            ..AppConfig::default()
        };
        let text = toml::to_string(&config).expect("can be serialized");
        assert!(text.contains("alias"), "{text}");
        let loaded: AppConfig = toml::from_str(&text).expect("can be read back");
        let folders = loaded.registered_folders.expect("the bookmarks remain");
        assert_eq!(folders[0].alias.as_deref(), Some("仕事"));
    }

    #[test]
    fn test_onedrive_config_default() {
        let config = OneDriveConfig::default();
        assert_eq!(config.client_id, None);
        assert_eq!(config.tenant_id, None);
    }

    #[test]
    fn test_app_config_with_onedrive() {
        let config = AppConfig {
            onedrive: Some(OneDriveConfig {
                client_id: Some("test-client-id".to_string()),
                tenant_id: Some("test-tenant-id".to_string()),
                enabled: None,
            }),
            ..Default::default()
        };

        let loaded = roundtrip(config);

        let onedrive = loaded.onedrive.expect("OneDrive config should be present");
        assert_eq!(onedrive.client_id, Some("test-client-id".to_string()));
        assert_eq!(onedrive.tenant_id, Some("test-tenant-id".to_string()));
    }

    #[test]
    fn test_cloud_enabled_defaults_false_when_unset() {
        // An unset enabled (the whole config struct being None, or enabled = None) is always
        // treated as disabled (off by default). Only services that explicitly write
        // enabled = true are shown.
        let config = AppConfig::default();
        assert!(!config.sharepoint_enabled());
        assert!(!config.onedrive_enabled());
        assert!(!config.google_drive_enabled());
        assert!(!config.dropbox_enabled());
        assert!(!config.box_enabled());
        assert!(!config.pcloud_enabled());
        // Even with a `[pcloud]` section, it stays disabled unless `enabled` is written.
        let section_only = AppConfig {
            pcloud: Some(PCloudConfig::default()),
            ..Default::default()
        };
        assert!(!section_only.pcloud_enabled());
    }

    /// **The export format of users who have not written any settings stays at the fixed values
    /// of #1874** (#1885).
    ///
    /// Both an old config without the whole section and a config that has `[google_drive]` but
    /// does not write `export_*` fall back to the same default. If this moves, the shape of the
    /// output changes just from updating.
    #[test]
    fn google_export_formats_default_when_unset() {
        use crate::domain::google_export::GoogleExportFormats;

        assert_eq!(
            AppConfig::default().google_export_formats(),
            GoogleExportFormats::default(),
            "a config without the whole section"
        );
        let with_section = AppConfig {
            google_drive: Some(GoogleDriveConfig {
                client_id: Some("id".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            with_section.google_export_formats(),
            GoogleExportFormats::default(),
            "a config that does not write `export_*`"
        );
    }

    /// **The spelling written is reflected per kind, and only an unknown spelling falls back to
    /// the default** (#1885).
    ///
    /// With an implementation where a single misspelling drops everything to the default, a user
    /// who thinks they fixed it hits "the other 3 stopped working too". Only the kind that was
    /// misspelled falls back.
    #[test]
    fn google_export_formats_read_each_kind_and_fall_back_per_kind() {
        use crate::domain::google_export::{
            DocumentFormat, DrawingFormat, PresentationFormat, SpreadsheetFormat,
        };

        let config = AppConfig {
            google_drive: Some(GoogleDriveConfig {
                export_document: Some("pdf".to_string()),
                export_spreadsheet: Some("csv".to_string()),
                // A spelling that can be chosen only for another kind = unknown for this kind.
                // Only this one falls back to the default.
                export_presentation: Some("epub".to_string()),
                export_drawing: Some("SVG".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let formats = config.google_export_formats();
        assert_eq!(formats.document, DocumentFormat::Pdf);
        assert_eq!(formats.spreadsheet, SpreadsheetFormat::Csv);
        assert_eq!(
            formats.presentation,
            PresentationFormat::Pptx,
            "an unknown spelling must fall back to the default for that kind only"
        );
        assert_eq!(
            formats.drawing,
            DrawingFormat::Svg,
            "case is not distinguished"
        );
    }

    /// `export_*` survives a toml roundtrip (#1885). If it is not written out, the choice made in
    /// the settings dialog reverts to the default on the next launch.
    #[test]
    fn google_export_formats_survive_a_toml_roundtrip() {
        use crate::domain::google_export::DocumentFormat;

        let config = AppConfig {
            google_drive: Some(GoogleDriveConfig {
                export_document: Some("md".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            roundtrip(config).google_export_formats().document,
            DocumentFormat::Md
        );
    }

    #[test]
    fn test_cloud_enabled_reflects_explicit_value() {
        let config = AppConfig {
            sharepoint: Some(SharePointConfig {
                enabled: Some(true),
                ..Default::default()
            }),
            dropbox: Some(DropboxConfig {
                client_id: None,
                enabled: Some(false),
            }),
            ..Default::default()
        };
        // An explicit true is enabled, an explicit false is disabled.
        assert!(config.sharepoint_enabled());
        assert!(!config.dropbox_enabled());
        // A service without enabled is treated as disabled (off by default).
        assert!(!config.onedrive_enabled());
    }

    #[test]
    fn test_cloud_enabled_roundtrip() {
        // Check that enabled = Some(true) is kept across a toml roundtrip.
        let config = AppConfig {
            box_storage: Some(BoxConfig {
                client_id: Some("box-client".to_string()),
                client_secret: None,
                enabled: Some(true),
            }),
            ..Default::default()
        };
        let loaded = roundtrip(config);
        assert!(loaded.box_enabled());
    }

    /// `[pcloud] enabled = true` remains across a toml roundtrip, and `false` / unset stay
    /// disabled.
    #[test]
    fn test_pcloud_enabled_roundtrip() {
        let config = AppConfig {
            pcloud: Some(PCloudConfig {
                enabled: Some(true),
            }),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        assert!(
            toml_str.contains("[pcloud]"),
            "the toml section should be [pcloud]: {toml_str}"
        );
        assert!(roundtrip(config).pcloud_enabled());

        let parsed: AppConfig = toml::from_str("[pcloud]\nenabled = false\n").expect("parse");
        assert!(!parsed.pcloud_enabled());
        let parsed: AppConfig = toml::from_str("[pcloud]\nenabled = true\n").expect("parse");
        assert!(parsed.pcloud_enabled());
    }

    #[test]
    fn test_box_config_toml_roundtrip_uses_box_section() {
        // `box` is a Rust reserved word, so the field name is box_storage, but check that the
        // serde rename makes the toml section [box].
        let config = AppConfig {
            box_storage: Some(BoxConfig {
                client_id: Some("box-client".to_string()),
                client_secret: None,
                enabled: None,
            }),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        assert!(
            toml_str.contains("[box]"),
            "the toml section should be [box]: {toml_str}"
        );
        let loaded = roundtrip(config);
        let box_cfg = loaded.box_storage.expect("box config should be present");
        assert_eq!(box_cfg.client_id, Some("box-client".to_string()));
    }

    #[test]
    fn test_google_drive_and_box_client_secret_serialization() {
        // None: no `client_secret` key at all.
        let config = AppConfig {
            google_drive: Some(GoogleDriveConfig {
                client_id: Some("gd-client".to_string()),
                ..Default::default()
            }),
            box_storage: Some(BoxConfig {
                client_id: Some("box-client".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        assert!(!toml_str.contains("client_secret"), "{toml_str}");

        // Some: written and read back equal (the move to DPAPI has not succeeded yet).
        let config = AppConfig {
            google_drive: Some(GoogleDriveConfig {
                client_secret: Some("gd-plain".to_string()),
                ..Default::default()
            }),
            box_storage: Some(BoxConfig {
                client_secret: Some("box-plain".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        let back: AppConfig = toml::from_str(&toml_str).expect("deserialize");
        assert_eq!(
            back.google_drive.unwrap().client_secret.as_deref(),
            Some("gd-plain")
        );
        assert_eq!(
            back.box_storage.unwrap().client_secret.as_deref(),
            Some("box-plain")
        );
    }

    /// #2891: `Debug` of the BYO credential sections prints `client_secret` redacted, and keeps
    /// whether it is set (`None` stays `None`).
    #[test]
    fn test_google_drive_and_box_config_debug_redacts_client_secret() {
        let gd = GoogleDriveConfig {
            client_id: Some("gd-client-id".to_string()),
            client_secret: Some("gd-secret-value".to_string()),
            ..Default::default()
        };
        let box_cfg = BoxConfig {
            client_id: Some("box-client-id".to_string()),
            client_secret: Some("box-secret-value".to_string()),
            enabled: None,
        };
        for out in [
            format!("{gd:?}"),
            format!("{gd:#?}"),
            format!("{box_cfg:?}"),
            format!("{box_cfg:#?}"),
        ] {
            assert!(!out.contains("gd-secret-value"), "{out}");
            assert!(!out.contains("box-secret-value"), "{out}");
            assert!(out.contains(REDACTED), "{out}");
            assert!(out.contains("-client-id"), "{out}");
        }

        for out in [
            format!("{:?}", GoogleDriveConfig::default()),
            format!("{:?}", BoxConfig::default()),
        ] {
            assert!(out.contains("client_secret: None"), "{out}");
            assert!(!out.contains(REDACTED), "{out}");
        }
    }

    /// #2891: formatting the whole `AppConfig` does not leak the embedded `client_secret`.
    #[test]
    fn test_app_config_debug_redacts_cloud_client_secret() {
        let config = AppConfig {
            google_drive: Some(GoogleDriveConfig {
                client_secret: Some("gd-secret-value".to_string()),
                ..Default::default()
            }),
            box_storage: Some(BoxConfig {
                client_secret: Some("box-secret-value".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        for out in [format!("{config:?}"), format!("{config:#?}")] {
            assert!(!out.contains("gd-secret-value"), "{out}");
            assert!(!out.contains("box-secret-value"), "{out}");
            assert!(out.contains(REDACTED), "{out}");
        }
    }

    /// #1359: `cascade` is false when absent, true remains across a roundtrip, and false is
    /// omitted on save.
    #[test]
    fn registered_folder_cascade_roundtrips_and_defaults_false() {
        let loaded: AppConfig = toml::from_str(
            "registered_folders = [\n  { path = 'C:\\a' },\n  { path = 'C:\\b', cascade = true },\n  { path = 'C:\\c', cascade = false },\n]\n",
        )
        .expect("deserialize");
        let folders = loaded.registered_folders.clone().expect("folders");
        assert_eq!(folders.len(), 3);
        assert!(!folders[0].cascade, "an absent cascade is false");
        assert!(folders[1].cascade, "cascade = true is true");
        assert!(!folders[2].cascade);

        let serialized = toml::to_string(&loaded).expect("serialize");
        assert_eq!(
            serialized.matches("cascade").count(),
            1,
            "write cascade only for the entry that is true: {serialized}"
        );
        assert!(serialized.contains("cascade = true"));
        let again = roundtrip(loaded);
        let folders = again.registered_folders.expect("folders");
        assert!(!folders[0].cascade && folders[1].cascade && !folders[2].cascade);
    }

    #[test]
    fn test_registered_folder_toml_roundtrip_sharepoint() {
        // Check that a SharePoint https:// URL roundtrips correctly through TOML
        use crate::domain::virtual_path::VirtualPath;
        let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents";
        let folder = roundtrip_single_folder(url);
        // Also check that it can be restored as a VirtualPath
        assert_eq!(
            VirtualPath::from_string(&folder.path),
            VirtualPath::SharePoint {
                url: url.to_string()
            }
        );
    }

    #[test]
    fn test_registered_folder_toml_roundtrip_onedrive() {
        // Check that a OneDrive https:// URL roundtrips correctly through TOML
        use crate::domain::virtual_path::VirtualPath;
        let url = "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder";
        let folder = roundtrip_single_folder(url);
        // Also check that it can be restored as a VirtualPath
        assert_eq!(
            VirtualPath::from_string(&folder.path),
            VirtualPath::OneDrive {
                url: url.to_string()
            }
        );
    }

    #[test]
    fn test_registered_folder_toml_roundtrip_local() {
        // Check that a local path roundtrips correctly through TOML
        use crate::domain::virtual_path::VirtualPath;
        let path = "C:\\Users\\foo\\Documents";
        let folder = roundtrip_single_folder(path);
        assert_eq!(
            VirtualPath::from_string(&folder.path),
            VirtualPath::Physical(std::path::PathBuf::from(path))
        );
    }

    #[test]
    fn test_registered_folder_toml_roundtrip_unc() {
        // Check that a UNC path (\\server\share) roundtrips correctly through TOML
        use crate::domain::virtual_path::VirtualPath;
        let path = r"\\server\share\folder";
        let folder = roundtrip_single_folder(path);
        let vpath = VirtualPath::from_string(&folder.path);
        assert!(vpath.is_smb(), "UNC path should be recognized as SMB");
    }

    #[test]
    fn test_file_colors_defaults_when_section_absent() {
        // #865: An old config without the whole section means "color by the built-in palette,
        // hidden items dimmed".
        let config = AppConfig::default();
        assert!(config.file_colors_enabled());
        assert!(config.dim_hidden_files());
        assert!(config.file_color_overrides(false).is_empty());
        assert!(config.file_color_overrides(true).is_empty());
    }

    #[test]
    fn test_file_colors_toml_roundtrip() {
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                enabled: Some(false),
                dim_hidden: Some(true),
                light: Some(BTreeMap::from([(
                    "executable".to_string(),
                    "#B3261E".to_string(),
                )])),
                dark: Some(BTreeMap::from([(
                    "archive".to_string(),
                    "#D9A6F2".to_string(),
                )])),
                warn_suspicious_names: Some(false),
                suspicious_light: Some("#A3006E".to_string()),
                suspicious_dark: Some("#FF8AC8".to_string()),
                age_colors: Some(true),
                age_light: Some(BTreeMap::from([("day".to_string(), "#C43E00".to_string())])),
                age_dark: Some(BTreeMap::from([(
                    "older".to_string(),
                    "#A8B0BE".to_string(),
                )])),
                attribute_colors: Some(true),
                attribute_rules: Some(vec![AttributeRuleConfig {
                    attr: Some("readonly".to_string()),
                    light: Some("#467800".to_string()),
                    dark: None,
                }]),
                created_age_colors: Some(true),
            }),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        assert!(toml_str.contains("[file_colors]"), "{toml_str}");
        assert!(toml_str.contains("[file_colors.light]"), "{toml_str}");
        assert!(toml_str.contains("[file_colors.age_light]"), "{toml_str}");
        assert!(
            toml_str.contains("[[file_colors.attribute_rules]]"),
            "{toml_str}"
        );
        let parsed: AppConfig = toml::from_str(&toml_str).expect("deserialize");
        assert_eq!(parsed.file_colors, config.file_colors);
        assert!(!parsed.file_colors_enabled());
        assert!(parsed.dim_hidden_files());
        assert_eq!(
            parsed
                .file_color_overrides(true)
                .get("archive")
                .map(String::as_str),
            Some("#D9A6F2")
        );
        // The opposite theme side is empty (a setting written for only one side does not leak
        // into the other).
        assert!(parsed.file_color_overrides(false).get("archive").is_none());
        // The disguised-name warning (#1372) also roundtrips through the same section.
        assert!(!parsed.warn_suspicious_names());
        assert_eq!(parsed.suspicious_name_color(false), Some("#A3006E"));
        assert_eq!(parsed.suspicious_name_color(true), Some("#FF8AC8"));
        // The coloring by elapsed time (#1416) also roundtrips through the same section.
        assert!(parsed.modified_age_colors_enabled());
        assert_eq!(
            parsed
                .modified_age_color_overrides(false)
                .get("day")
                .map(String::as_str),
            Some("#C43E00")
        );
        assert_eq!(
            parsed
                .modified_age_color_overrides(true)
                .get("older")
                .map(String::as_str),
            Some("#A8B0BE")
        );
        // This too does not cross themes (a band written for light does not leak into dark).
        assert!(
            parsed
                .modified_age_color_overrides(true)
                .get("day")
                .is_none()
        );
        // The coloring by attribute and by creation time (#1438) also roundtrip through the same
        // section.
        assert!(parsed.attribute_colors_enabled());
        assert!(parsed.created_age_colors_enabled());
        let rules = parsed
            .attribute_color_rules()
            .expect("the rules did not roundtrip");
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].attr.as_deref(), Some("readonly"));
        assert_eq!(rules[0].light.as_deref(), Some("#467800"));
        assert_eq!(rules[0].dark, None);
    }

    #[test]
    fn attribute_and_created_age_colors_are_opt_in() {
        // #1438: Both are disabled when unset. The rules do not collapse "not written" and
        // "wrote an empty table" into one.
        let config = AppConfig::default();
        assert!(!config.attribute_colors_enabled());
        assert!(!config.created_age_colors_enabled());
        assert!(config.attribute_color_rules().is_none());

        let empty = AppConfig {
            file_colors: Some(FileColorConfig {
                attribute_rules: Some(Vec::new()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(empty.attribute_color_rules(), Some(&[][..]));
    }

    /// #1416: The coloring by elapsed time is **opt-in**. Even for a config without the key, it
    /// is not enabled by being dragged along by the other axes of `[file_colors]` (on by
    /// default).
    #[test]
    fn test_modified_age_colors_default_to_off() {
        assert!(!AppConfig::default().modified_age_colors_enabled());
        assert!(
            AppConfig::default()
                .modified_age_color_overrides(false)
                .is_empty()
        );
        assert!(
            AppConfig::default()
                .modified_age_color_overrides(true)
                .is_empty()
        );
        // The same holds when the section exists but the key does not (the other axes stay
        // enabled).
        let config = AppConfig {
            file_colors: Some(FileColorConfig::default()),
            ..Default::default()
        };
        assert!(!config.modified_age_colors_enabled());
        assert!(config.file_colors_enabled());
    }

    /// #1372: An old config whose `[file_colors]` has no warning key is treated as "enabled,
    /// built-in default color".
    #[test]
    fn test_suspicious_name_warning_defaults_to_on() {
        assert!(AppConfig::default().warn_suspicious_names());
        assert_eq!(AppConfig::default().suspicious_name_color(false), None);
        assert_eq!(AppConfig::default().suspicious_name_color(true), None);
        // The same holds when the section exists but the key does not.
        let config = AppConfig {
            file_colors: Some(FileColorConfig::default()),
            ..Default::default()
        };
        assert!(config.warn_suspicious_names());
        assert_eq!(config.suspicious_name_color(false), None);
    }

    /// #1429: An old config without the whole `[panes]` section does not dim (opt-in).
    #[test]
    fn test_inactive_pane_dim_defaults_to_off() {
        assert_eq!(AppConfig::default().inactive_pane_dim_alpha(), 0);
        // The same holds when the section exists but the key does not (off by default).
        let config = AppConfig {
            panes: Some(PaneConfig::default()),
            ..Default::default()
        };
        assert_eq!(config.inactive_pane_dim_alpha(), 0);
        // Writing only the opacity does not dim unless it is enabled.
        let config = AppConfig {
            panes: Some(PaneConfig {
                dim_inactive: None,
                inactive_opacity: Some(60),
            }),
            ..Default::default()
        };
        assert_eq!(config.inactive_pane_dim_alpha(), 0);
    }

    /// #1429: When enabled, the veil opacity is `255 * (100 - opacity%) / 100`.
    /// The default (80%) gives 51, and 100% gives 0, which is synonymous with "no dimming".
    #[test]
    fn test_inactive_pane_dim_alpha_from_opacity() {
        let alpha_for = |opacity: Option<i64>| {
            AppConfig {
                panes: Some(PaneConfig {
                    dim_inactive: Some(true),
                    inactive_opacity: opacity,
                }),
                ..Default::default()
            }
            .inactive_pane_dim_alpha()
        };
        assert_eq!(alpha_for(None), 51, "the default is 80% = 51/255");
        assert_eq!(alpha_for(Some(DEFAULT_INACTIVE_PANE_OPACITY)), 51);
        assert_eq!(alpha_for(Some(100)), 0, "100% means no dimming");
        assert_eq!(alpha_for(Some(50)), 127);
        // Out of range is clamped to the lower limit 50% / upper limit 100% (it never goes pitch
        // dark).
        assert_eq!(
            alpha_for(Some(0)),
            alpha_for(Some(MIN_INACTIVE_PANE_OPACITY))
        );
        assert_eq!(
            alpha_for(Some(-5)),
            alpha_for(Some(MIN_INACTIVE_PANE_OPACITY))
        );
        assert_eq!(alpha_for(Some(1000)), 0);
    }

    /// #1429: Even if an out-of-range opacity is written, only that key is clamped and the other
    /// settings survive (the whole `AppConfig` does not fall back to its defaults).
    #[test]
    fn test_inactive_opacity_out_of_range_does_not_fail_the_whole_config() {
        let toml_str = r#"
language = "ja"

[panes]
dim_inactive = true
inactive_opacity = 900
"#;
        let loaded: AppConfig = toml::from_str(toml_str).expect("deserialize");
        assert_eq!(loaded.language.as_deref(), Some("ja"));
        assert_eq!(loaded.inactive_pane_dim_alpha(), 0);
    }

    /// #1429: The setting survives a TOML roundtrip (it still applies after a restart).
    #[test]
    fn test_panes_toml_roundtrip() {
        let config = AppConfig {
            panes: Some(PaneConfig {
                dim_inactive: Some(true),
                inactive_opacity: Some(70),
            }),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        assert!(toml_str.contains("[panes]"), "{toml_str}");
        let parsed = roundtrip(config.clone());
        assert_eq!(parsed.panes, config.panes);
        assert_eq!(parsed.inactive_pane_dim_alpha(), 76);
    }

    /// #1429: A section that is not used is not written out (treated the same as `file_colors`).
    #[test]
    fn test_panes_absent_section_is_not_serialized() {
        let toml_str = toml::to_string(&AppConfig::default()).expect("serialize");
        assert!(!toml_str.contains("panes"), "{toml_str}");
    }

    #[test]
    fn test_file_colors_absent_section_is_not_serialized() {
        // A section that is not used is not written out (`skip_serializing_if`). This avoids
        // unfamiliar sections appearing just from saving the default config.
        let toml_str = toml::to_string(&AppConfig::default()).expect("serialize");
        assert!(!toml_str.contains("file_colors"), "{toml_str}");
    }

    #[test]
    fn test_file_colors_unknown_entries_do_not_fail_the_whole_config() {
        // Even with an unknown group name or a broken color, the deserialization of the whole
        // `AppConfig` goes through, and the other settings (here, language) are not rolled back to
        // their defaults.
        // Use the default config as the base (to avoid hand-writing required fields such as
        // `[window]`).
        // The section is appended at the end — in TOML everything after a table heading belongs to
        // that table, so inserting it in the middle would swallow top-level keys into that table.
        let base = AppConfig {
            language: Some("ja".to_string()),
            ..Default::default()
        };
        // Use `r##"…"##` so that the `#` of a color does not collide with the closing delimiter.
        let toml_str = format!(
            "{}{}",
            toml::to_string(&base).expect("serialize"),
            r##"
[file_colors]
enabled = true

[file_colors.light]
executable = "not-a-color"
nonexistent-group = "#FFFFFF"
"##
        );
        let parsed: AppConfig = toml::from_str(&toml_str).expect("deserialize");
        assert_eq!(parsed.language.as_deref(), Some("ja"));
        assert_eq!(parsed.file_color_overrides(false).len(), 2);
    }

    #[test]
    fn test_view_properties_default_is_all_none() {
        // The default of the container is None for every item (= everything is left to the
        // upper-level fallback).
        let vp = ViewProperties::default();
        assert_eq!(vp.view_mode, None);
        assert_eq!(vp.sort_role, None);
        assert_eq!(vp.sort_descending, None);
        assert_eq!(vp.show_hidden, None);
        assert_eq!(vp.visible_columns, None);
        assert_eq!(vp.column_widths, None);
    }

    #[test]
    fn test_folder_views_toml_shape() {
        // folder_views becomes a nested table keyed by the path string as a quoted key (no
        // flatten).
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "file://C:/Users/foo/Pictures".to_string(),
                ViewProperties {
                    sort_role: Some("size".to_string()),
                    sort_descending: Some(true),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        // A table heading with a quoted key.
        assert!(
            toml_str.contains("[folder_views.\"file://C:/Users/foo/Pictures\"]"),
            "folder_views should be a table with quoted keys: {toml_str}"
        );
        assert!(toml_str.contains("sort_role = \"size\""), "{toml_str}");
        assert!(toml_str.contains("sort_descending = true"), "{toml_str}");
        // None items are not written out because of skip_serializing_if.
        assert!(!toml_str.contains("view_mode"), "{toml_str}");
        assert!(!toml_str.contains("show_hidden"), "{toml_str}");
    }

    #[test]
    fn test_folder_views_roundtrip() {
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([
                (
                    "file://C:/Users/foo/Pictures".to_string(),
                    ViewProperties {
                        sort_role: Some("size".to_string()),
                        sort_descending: Some(true),
                        ..Default::default()
                    },
                ),
                (
                    "gdrive://root".to_string(),
                    ViewProperties {
                        sort_role: Some("modified".to_string()),
                        sort_descending: Some(false),
                        column_widths: Some(BTreeMap::from([("name".to_string(), 300)])),
                        ..Default::default()
                    },
                ),
            ])),
            ..Default::default()
        };
        let loaded = roundtrip(config);
        let views = loaded.folder_views.expect("folder_views present");
        assert_eq!(views.len(), 2);
        let pics = views
            .get("file://C:/Users/foo/Pictures")
            .expect("pics entry");
        assert_eq!(pics.sort_role, Some("size".to_string()));
        assert_eq!(pics.sort_descending, Some(true));
        let gd = views.get("gdrive://root").expect("gdrive entry");
        assert_eq!(
            gd.column_widths,
            Some(BTreeMap::from([("name".to_string(), 300)]))
        );
    }

    /// `rekey_folder_views` moves the mapped entry to the new key with its value intact (#2886).
    #[test]
    fn rekey_folder_views_moves_the_entry() {
        let mut config = AppConfig::default();
        assert!(!config.rekey_folder_views(|_| Some("x".to_string())));

        config.folder_views = Some(BTreeMap::from([(
            "sftp://alice@nas:22/home".to_string(),
            ViewProperties {
                sort_role: Some("size".to_string()),
                ..Default::default()
            },
        )]));
        assert!(config.rekey_folder_views(|k| Some(k.replace("alice@", "bob@"))));
        assert!(config.folder_view("sftp://alice@nas:22/home").is_none());
        assert_eq!(
            config
                .folder_view("sftp://bob@nas:22/home")
                .and_then(|p| p.sort_role.as_deref()),
            Some("size")
        );
        assert!(!config.rekey_folder_views(|_| None));
    }

    /// An existing entry at the destination is never overwritten, and the source stays (#2886).
    #[test]
    fn rekey_folder_views_does_not_overwrite_an_existing_entry() {
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([
                (
                    "sftp://alice@nas:22/home".to_string(),
                    ViewProperties {
                        sort_role: Some("size".to_string()),
                        ..Default::default()
                    },
                ),
                (
                    "sftp://bob@nas:22/home".to_string(),
                    ViewProperties {
                        sort_role: Some("name".to_string()),
                        ..Default::default()
                    },
                ),
            ])),
            ..Default::default()
        };
        assert!(
            !config.rekey_folder_views(|k| {
                k.contains("alice@").then(|| k.replace("alice@", "bob@"))
            })
        );
        let views = config.folder_views.as_ref().unwrap();
        assert_eq!(views.len(), 2);
        assert_eq!(
            views["sftp://alice@nas:22/home"].sort_role.as_deref(),
            Some("size")
        );
        assert_eq!(
            views["sftp://bob@nas:22/home"].sort_role.as_deref(),
            Some("name")
        );
    }

    /// A spelling that differs only in case can still be looked up as the same location through
    /// `location_match_key` (#2302).
    #[test]
    fn folder_view_matches_other_case() {
        use crate::domain::virtual_path::VirtualPath;
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "file:///C:/work/Foo".to_string(),
                ViewProperties {
                    sort_role: Some("size".to_string()),
                    sort_descending: Some(true),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert!(config.folder_view("file:///C:/Work/foo").is_some());
        assert_eq!(
            config.resolved_sort("file:///C:/Work/foo"),
            Some(("size".to_string(), true, Vec::new()))
        );

        let a = VirtualPath::Physical(std::path::PathBuf::from(r"\\LOCALHOST\c$\x"));
        let b = VirtualPath::Physical(std::path::PathBuf::from(r"\\localhost\C$\X"));
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                a.to_canonical_url(),
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert!(config.folder_view(&b.to_canonical_url()).is_some());
    }

    /// Writing to an old key that differs only in case moves it to the single entry in the
    /// current spelling and carries the content over (#2302).
    #[test]
    fn set_folder_sort_rekeys_legacy_spelling() {
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "file:///C:/work/Foo".to_string(),
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        config.set_folder_sort(
            "file:///C:/Work/foo".to_string(),
            "size".to_string(),
            false,
            Vec::new(),
        );
        let views = config.folder_views.as_ref().expect("present");
        assert_eq!(views.len(), 1, "no duplicate may remain: {views:?}");
        let entry = views
            .get("file:///C:/Work/foo")
            .expect("the key in the current spelling");
        assert_eq!(
            entry.view_mode,
            Some("grid".to_string()),
            "the content of the old key is carried over"
        );
        assert_eq!(entry.sort_role, Some("size".to_string()));
        assert_eq!(entry.sort_descending, Some(false));
    }

    /// If an exact-match key exists, the other keys that differ only in case are removed, but the
    /// content of the exact-match side is kept (#2302).
    #[test]
    fn folder_view_entry_exact_match_drops_other_variants() {
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([
                (
                    "file:///C:/Work/foo".to_string(),
                    ViewProperties {
                        view_mode: Some("grid".to_string()),
                        ..Default::default()
                    },
                ),
                (
                    "file:///C:/work/Foo".to_string(),
                    ViewProperties {
                        sort_role: Some("size".to_string()),
                        ..Default::default()
                    },
                ),
            ])),
            ..Default::default()
        };
        config.set_folder_sort(
            "file:///C:/Work/foo".to_string(),
            "name".to_string(),
            false,
            Vec::new(),
        );
        let views = config.folder_views.as_ref().expect("present");
        assert_eq!(
            views.len(),
            1,
            "everything other than the exact match is removed: {views:?}"
        );
        let entry = views
            .get("file:///C:/Work/foo")
            .expect("the exact-match key");
        assert_eq!(
            entry.view_mode,
            Some("grid".to_string()),
            "the content of the exact-match side is kept"
        );
        assert_eq!(entry.sort_role, Some("name".to_string()));
    }

    /// Even with several keys that differ only in case, `clear_folder_view` removes them all
    /// (#2302).
    #[test]
    fn clear_folder_view_removes_all_case_variants() {
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([
                (
                    "file:///C:/work/Foo".to_string(),
                    ViewProperties {
                        sort_role: Some("size".to_string()),
                        ..Default::default()
                    },
                ),
                (
                    "file:///C:/Work/foo".to_string(),
                    ViewProperties {
                        view_mode: Some("grid".to_string()),
                        ..Default::default()
                    },
                ),
            ])),
            ..Default::default()
        };
        assert!(config.clear_folder_view("file:///C:/WORK/FOO"));
        assert!(config.folder_views.is_none());
    }

    /// A scheme that distinguishes case stays a separate entry (#2302).
    #[test]
    fn folder_view_case_sensitive_scheme_stays_distinct() {
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "gdrive://A".to_string(),
                ViewProperties {
                    sort_role: Some("size".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert!(config.folder_view("gdrive://a").is_none());
    }

    #[test]
    fn test_keybindings_toml_roundtrip_via_try_into() {
        // #41: [keybindings] is a flat string map of "chord = command name".
        // Check that nothing is dropped through the same toml::Value::try_into route as
        // ConfigRepository::load (a guarantee that flatten is not used). Going through a complete
        // config also satisfies required fields such as window.
        let config = AppConfig {
            keybindings: Some(BTreeMap::from([
                cmd("F2", "rename"),
                cmd("Ctrl+Insert", "tab_new"),
                cmd("D", ""),
            ])),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        let value: toml::Value = toml::from_str(&toml_str).expect("parse to Value");
        let cfg: AppConfig = value.try_into().expect("try_into AppConfig");
        let kb = cfg.keybindings.expect("keybindings present");
        assert_eq!(
            kb.get("F2"),
            Some(&KeybindingEntry::Command("rename".into()))
        );
        assert_eq!(
            kb.get("Ctrl+Insert"),
            Some(&KeybindingEntry::Command("tab_new".into()))
        );
        assert_eq!(kb.get("D"), Some(&KeybindingEntry::Command(String::new())));
    }

    /// A helper that turns the flat values of `[keybindings]` into `KeybindingEntry::Command`.
    fn cmd(chord: &str, name: &str) -> (String, KeybindingEntry) {
        (
            chord.to_string(),
            KeybindingEntry::Command(name.to_string()),
        )
    }

    /// #1351: A mix of flat values and `list` / `tree` subtables roundtrips through
    /// `toml::to_string` and a reload. It must not break even when values are placed after a
    /// table (in BTreeMap order `list` comes before `Z`).
    #[test]
    fn keybindings_sections_roundtrip_via_toml() {
        let config = AppConfig {
            keybindings: Some(BTreeMap::from([
                cmd("F2", "rename"),
                cmd("Z", "delete"),
                (
                    "list".to_string(),
                    KeybindingEntry::Section(BTreeMap::from([
                        ("I".to_string(), "copy".to_string()),
                        ("D".to_string(), String::new()),
                    ])),
                ),
                (
                    "tree".to_string(),
                    KeybindingEntry::Section(BTreeMap::from([(
                        "K".to_string(),
                        "new_folder".to_string(),
                    )])),
                ),
            ])),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        assert!(toml_str.contains("[keybindings.list]"), "{toml_str}");
        assert!(toml_str.contains("[keybindings.tree]"), "{toml_str}");
        let value: toml::Value = toml::from_str(&toml_str).expect("parse to Value");
        let cfg: AppConfig = value.try_into().expect("try_into AppConfig");
        assert_eq!(cfg.keybindings, config.keybindings);
        // Deserializing directly from a string behaves the same.
        let direct: AppConfig = toml::from_str(&toml_str).expect("from_str");
        assert_eq!(direct.keybindings, config.keybindings);
    }

    /// #1351: The previous flat `[keybindings]` (strings only) can still be read unchanged.
    #[test]
    fn legacy_flat_keybindings_still_deserialize() {
        let cfg: AppConfig = toml::from_str(
            "[keybindings]
F2 = \"rename\"
\"Ctrl+Insert\" = \"tab_new\"
D = \"\"
",
        )
        .expect("from_str");
        assert_eq!(
            cfg.keybindings,
            Some(BTreeMap::from([
                cmd("F2", "rename"),
                cmd("Ctrl+Insert", "tab_new"),
                cmd("D", ""),
            ]))
        );
    }

    #[test]
    fn test_keybindings_serialize_shape() {
        // When Some, it is written out as a [keybindings] table.
        let config = AppConfig {
            keybindings: Some(BTreeMap::from([cmd("F2", "rename")])),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        assert!(toml_str.contains("[keybindings]"), "{toml_str}");
        assert!(toml_str.contains("F2 = \"rename\""), "{toml_str}");
        // When None (unset), it is not written out because of skip_serializing_if.
        let empty_toml = toml::to_string(&AppConfig::default()).expect("serialize");
        assert!(!empty_toml.contains("keybindings"), "{empty_toml}");
    }

    /// #1380: The toml → struct → toml roundtrip of `[incremental_search]`. It is not written out
    /// when unset.
    #[test]
    fn test_incremental_search_config_toml_roundtrip() {
        let config = AppConfig {
            incremental_search: Some(IncrementalSearchConfig {
                forward: Some("Alt".to_string()),
                backward: Some("Alt+Shift".to_string()),
                match_mode: Some("substring".to_string()),
            }),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        assert!(toml_str.contains("[incremental_search]"), "{toml_str}");
        let value: toml::Value = toml::from_str(&toml_str).expect("parse to Value");
        let cfg: AppConfig = value.try_into().expect("try_into AppConfig");
        let isearch = cfg.incremental_search.expect("incremental_search present");
        assert_eq!(isearch.forward, Some("Alt".to_string()));
        assert_eq!(isearch.backward, Some("Alt+Shift".to_string()));
        assert_eq!(isearch.match_mode, Some("substring".to_string()));

        // When unset, it is not written out because of skip_serializing_if.
        let empty_toml = toml::to_string(&AppConfig::default()).expect("serialize");
        assert!(!empty_toml.contains("incremental_search"), "{empty_toml}");
    }

    #[test]
    fn test_keyboard_layout_roundtrip_and_unknown_falls_back_to_jis() {
        // #1529: The detection result is saved as a string and, read back, becomes the same
        // array.
        for layout in [KeyboardLayout::Jis, KeyboardLayout::Us] {
            let config = AppConfig {
                keyboard_layout: Some(layout.as_config_value().to_string()),
                ..Default::default()
            };
            let toml_str = toml::to_string(&config).expect("serialize");
            let back: AppConfig = toml::from_str(&toml_str).expect("deserialize");
            assert_eq!(
                KeyboardLayout::from_config_value(back.keyboard_layout.as_deref()),
                layout,
                "{toml_str}"
            );
        }
        // Not written is None (= subject to the first-time detection), and it is not written out
        // either.
        let empty: AppConfig = toml::from_str("").expect("deserialize");
        assert_eq!(empty.keyboard_layout, None);
        let empty_toml = toml::to_string(&AppConfig::default()).expect("serialize");
        assert!(!empty_toml.contains("keyboard_layout"), "{empty_toml}");
        // Case is ignored, and an unknown value is treated as JIS without dropping the whole
        // config.
        assert_eq!(
            KeyboardLayout::from_config_value(Some(" US ")),
            KeyboardLayout::Us
        );
        let typo: AppConfig = toml::from_str("keyboard_layout = \"usa\"").expect("deserialize");
        assert_eq!(
            KeyboardLayout::from_config_value(typo.keyboard_layout.as_deref()),
            KeyboardLayout::Jis
        );
    }

    #[test]
    fn test_resolved_sort_prefers_folder_over_defaults() {
        // A per-folder setting, if any, takes precedence over the global default.
        let config = AppConfig {
            view_defaults: Some(ViewProperties {
                sort_role: Some("name".to_string()),
                sort_descending: Some(false),
                ..Default::default()
            }),
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    sort_role: Some("size".to_string()),
                    sort_descending: Some(true),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert_eq!(
            config.resolved_sort("C:\\pics"),
            Some(("size".to_string(), true, Vec::new()))
        );
    }

    #[test]
    fn test_resolved_sort_falls_back_to_defaults() {
        // A path with no per-folder setting falls back to the global default.
        let config = AppConfig {
            view_defaults: Some(ViewProperties {
                sort_role: Some("modified".to_string()),
                sort_descending: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            config.resolved_sort("C:\\other"),
            Some(("modified".to_string(), true, Vec::new()))
        );
    }

    #[test]
    fn test_resolved_sort_none_when_unset() {
        // With neither a per-folder setting nor a global default, None (the caller applies the
        // hard-coded default).
        let config = AppConfig::default();
        assert_eq!(config.resolved_sort("C:\\any"), None);
    }

    #[test]
    fn test_resolved_sort_descending_defaults_false_when_role_only() {
        // For an old entry where only role was saved, descending is treated as ascending (false).
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    sort_role: Some("type".to_string()),
                    sort_descending: None,
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert_eq!(
            config.resolved_sort("C:\\pics"),
            Some(("type".to_string(), false, Vec::new()))
        );
    }

    /// `sort_then` (#1462) is written to TOML as an array and matches when read back.
    #[test]
    fn sort_then_roundtrips_in_toml() {
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    sort_role: Some("type".to_string()),
                    sort_then: Some(vec!["modified:desc".to_string(), "size:asc".to_string()]),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        assert!(
            toml_str.contains("sort_then = [\"modified:desc\", \"size:asc\"]"),
            "{toml_str}"
        );
        let parsed: AppConfig = toml::from_str(&toml_str).expect("deserialize");
        assert_eq!(parsed.folder_views, config.folder_views);
    }

    /// Saving the secondary keys as empty writes no `sort_then` key, and the previously saved
    /// secondary keys are also removed.
    #[test]
    fn set_folder_sort_with_empty_secondaries_writes_no_sort_then_key() {
        let mut config = AppConfig::default();
        config.set_folder_sort(
            "C:\\pics".to_string(),
            "size".to_string(),
            true,
            vec!["name:asc".to_string()],
        );
        assert!(toml::to_string(&config).unwrap().contains("sort_then"));
        config.set_folder_sort("C:\\pics".to_string(), "size".to_string(), true, Vec::new());
        let toml_str = toml::to_string(&config).expect("serialize");
        assert!(!toml_str.contains("sort_then"), "{toml_str}");
        assert_eq!(
            config.resolved_sort("C:\\pics"),
            Some(("size".to_string(), true, Vec::new()))
        );
    }

    /// The secondary keys are taken as a pair with the level that supplied `sort_role` (if the
    /// folder has only `sort_role`, the `sort_then` on the default side is not mixed in). If the
    /// folder has nothing, the default pair is used as is.
    #[test]
    fn resolved_sort_secondaries_follow_role_source() {
        let config = AppConfig {
            view_defaults: Some(ViewProperties {
                sort_role: Some("name".to_string()),
                sort_then: Some(vec!["size:desc".to_string()]),
                ..Default::default()
            }),
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    sort_role: Some("type".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert_eq!(
            config.resolved_sort("C:\\pics"),
            Some(("type".to_string(), false, Vec::new())),
            "do not attach the default side's sort_then to a per-folder sort_role"
        );
        assert_eq!(
            config.resolved_sort("C:\\other"),
            Some(("name".to_string(), false, vec!["size:desc".to_string()])),
            "if the folder has none, take the default role and sort_then as a pair"
        );
    }

    /// The snapshot for applying to a whole subtree (`resolved_view_properties`) also carries the
    /// secondary keys.
    #[test]
    fn resolved_view_properties_carries_sort_then() {
        let mut config = AppConfig::default();
        config.set_folder_sort(
            "C:\\pics".to_string(),
            "type".to_string(),
            false,
            vec!["modified:desc".to_string()],
        );
        assert_eq!(
            config.resolved_view_properties("C:\\pics").sort_then,
            Some(vec!["modified:desc".to_string()])
        );
        config.set_folder_sort(
            "C:\\pics".to_string(),
            "type".to_string(),
            false,
            Vec::new(),
        );
        assert_eq!(config.resolved_view_properties("C:\\pics").sort_then, None);
    }

    #[test]
    fn test_set_folder_sort_inserts_new_entry() {
        let mut config = AppConfig::default();
        config.set_folder_sort("C:\\pics".to_string(), "size".to_string(), true, Vec::new());
        let views = config.folder_views.as_ref().expect("inserted");
        assert_eq!(views.len(), 1);
        let entry = views.get("C:\\pics").expect("pics entry");
        assert_eq!(entry.sort_role, Some("size".to_string()));
        assert_eq!(entry.sort_descending, Some(true));
    }

    #[test]
    fn test_resolved_view_mode_folder_over_defaults() {
        // A per-folder setting takes precedence over the global default (#535).
        let config = AppConfig {
            view_defaults: Some(ViewProperties {
                view_mode: Some("details".to_string()),
                ..Default::default()
            }),
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert_eq!(
            config.resolved_view_mode("C:\\pics"),
            Some("grid".to_string())
        );
        // A path with no per-folder setting falls back to the global default.
        assert_eq!(
            config.resolved_view_mode("C:\\other"),
            Some("details".to_string())
        );
    }

    #[test]
    fn test_resolved_view_mode_none_when_unset() {
        let config = AppConfig::default();
        assert_eq!(config.resolved_view_mode("C:\\any"), None);
    }

    #[test]
    fn test_resolved_icon_size_folder_over_defaults() {
        // The icon size step (#883) also uses the same hierarchical fallback as view_mode.
        let config = AppConfig {
            view_defaults: Some(ViewProperties {
                icon_size: Some("large".to_string()),
                ..Default::default()
            }),
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    icon_size: Some("extra-large".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert_eq!(
            config.resolved_icon_size("C:\\pics"),
            Some("extra-large".to_string())
        );
        assert_eq!(
            config.resolved_icon_size("C:\\other"),
            Some("large".to_string())
        );
        assert_eq!(AppConfig::default().resolved_icon_size("C:\\any"), None);
    }

    /// Saving the icon size does not break the other items of the same entry (view mode, sort)
    /// (#883). If this were a full replacement, the other view settings of that folder would be
    /// lost every time the size changes.
    #[test]
    fn test_set_folder_icon_size_upsert_preserves_other_fields() {
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    sort_role: Some("name".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        config.set_folder_icon_size("C:\\pics".to_string(), "large".to_string());
        let entry = config
            .folder_views
            .as_ref()
            .unwrap()
            .get("C:\\pics")
            .expect("pics entry");
        assert_eq!(entry.icon_size, Some("large".to_string()));
        assert_eq!(entry.view_mode, Some("grid".to_string()));
        assert_eq!(entry.sort_role, Some("name".to_string()));
    }

    /// The icon size appears in the snapshot for applying to a whole subtree (#485).
    /// `resolved_view_properties` is a struct literal that enumerates every field, so if an item
    /// is added but not wired in here, it becomes a one-sided omission: "saved for the folder but
    /// not distributed to descendants".
    #[test]
    fn test_resolved_view_properties_includes_icon_size() {
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    icon_size: Some("extra-large".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert_eq!(
            config.resolved_view_properties("C:\\pics").icon_size,
            Some("extra-large".to_string())
        );
    }

    /// The grouping criterion (#880) also uses the same hierarchical fallback as view_mode.
    #[test]
    fn test_resolved_group_role_folder_over_defaults() {
        let config = AppConfig {
            view_defaults: Some(ViewProperties {
                group_role: Some("type".to_string()),
                ..Default::default()
            }),
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    group_role: Some("modified".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert_eq!(
            config.resolved_group_role("C:\\pics"),
            Some("modified".to_string())
        );
        assert_eq!(
            config.resolved_group_role("C:\\other"),
            Some("type".to_string())
        );
        assert_eq!(AppConfig::default().resolved_group_role("C:\\any"), None);
    }

    /// "Do not group" is **saved as a sentinel value without removing the key** (#880).
    ///
    /// With an implementation that removes the key, when the global default
    /// (`view_defaults.group_role`) groups, a per-folder clearing falls back to the upper level
    /// and reverts.
    #[test]
    fn test_set_folder_group_role_none_overrides_the_global_default() {
        let mut config = AppConfig {
            view_defaults: Some(ViewProperties {
                group_role: Some("type".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        config.set_folder_group_role("C:\\pics".to_string(), None);
        assert_eq!(
            config.resolved_group_role("C:\\pics"),
            Some(GROUP_ROLE_NONE.to_string()),
            "the clearing remains as a sentinel value and does not revert to the global default"
        );
        // The sentinel value is rejected as unknown by `SortRole::from_config_str` = on the
        // resolving side it becomes no grouping.
        assert_eq!(
            crate::application::item_model::SortRole::from_config_str(GROUP_ROLE_NONE),
            None
        );
    }

    /// Saving the grouping criterion does not break the other items of the same entry (#880).
    #[test]
    fn test_set_folder_group_role_upsert_preserves_other_fields() {
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    sort_role: Some("name".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        config.set_folder_group_role("C:\\pics".to_string(), Some("size".to_string()));
        let entry = config
            .folder_views
            .as_ref()
            .unwrap()
            .get("C:\\pics")
            .expect("pics entry");
        assert_eq!(entry.group_role, Some("size".to_string()));
        assert_eq!(entry.view_mode, Some("grid".to_string()));
        assert_eq!(entry.sort_role, Some("name".to_string()));
    }

    /// The grouping criterion appears in the snapshot for applying to a whole subtree (#485)
    /// (#880).
    #[test]
    fn test_resolved_view_properties_includes_group_role() {
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    group_role: Some("modified".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert_eq!(
            config.resolved_view_properties("C:\\pics").group_role,
            Some("modified".to_string())
        );
    }

    #[test]
    fn test_set_folder_view_mode_upsert_preserves_sort() {
        // Saving view_mode keeps the existing sort items (#535 and #478 coexisting in the same
        // entry).
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    sort_role: Some("name".to_string()),
                    sort_descending: Some(false),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        config.set_folder_view_mode("C:\\pics".to_string(), "grid".to_string());
        let entry = config
            .folder_views
            .as_ref()
            .and_then(|v| v.get("C:\\pics"))
            .expect("pics entry");
        assert_eq!(entry.view_mode, Some("grid".to_string()));
        assert_eq!(
            entry.sort_role,
            Some("name".to_string()),
            "the sort is kept"
        );
        assert_eq!(entry.sort_descending, Some(false));
    }

    #[test]
    fn test_resolved_show_hidden_folder_over_defaults() {
        // A per-folder setting takes precedence over the global default (#835).
        let config = AppConfig {
            view_defaults: Some(ViewProperties {
                show_hidden: Some(false),
                ..Default::default()
            }),
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    show_hidden: Some(true),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert_eq!(config.resolved_show_hidden("C:\\pics"), Some(true));
        // A path with no per-folder setting falls back to the global default.
        assert_eq!(config.resolved_show_hidden("C:\\other"), Some(false));
    }

    #[test]
    fn test_resolved_show_hidden_none_when_unset() {
        let config = AppConfig::default();
        assert_eq!(config.resolved_show_hidden("C:\\any"), None);
    }

    #[test]
    fn test_set_folder_show_hidden_upsert_preserves_other_fields() {
        // Saving show_hidden keeps the existing sort and view_mode (#835 and #478/#535 coexisting
        // in the same entry).
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    sort_role: Some("name".to_string()),
                    sort_descending: Some(false),
                    view_mode: Some("grid".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        config.set_folder_show_hidden("C:\\pics".to_string(), true);
        let views = config.folder_views.as_ref().expect("present");
        assert_eq!(views.len(), 1, "an existing entry is not added again");
        let entry = views.get("C:\\pics").expect("pics entry");
        assert_eq!(entry.show_hidden, Some(true));
        assert_eq!(
            entry.sort_role,
            Some("name".to_string()),
            "the sort is kept"
        );
        assert_eq!(
            entry.view_mode,
            Some("grid".to_string()),
            "view_mode is kept"
        );
    }

    #[test]
    fn test_set_folder_show_hidden_creates_entry_when_absent() {
        // A new entry is created for an unregistered path.
        let mut config = AppConfig::default();
        config.set_folder_show_hidden("C:\\new".to_string(), true);
        assert_eq!(config.resolved_show_hidden("C:\\new"), Some(true));
    }

    #[test]
    fn test_resolved_visible_columns_folder_over_defaults() {
        // A per-folder setting takes precedence over the global default (#836).
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    visible_columns: Some(vec!["name".to_string(), "size".to_string()]),
                    ..Default::default()
                },
            )])),
            view_defaults: Some(ViewProperties {
                visible_columns: Some(vec!["name".to_string()]),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            config.resolved_visible_columns("C:\\pics"),
            Some(vec!["name".to_string(), "size".to_string()]),
        );
        // A folder with no entry falls back to the global default.
        assert_eq!(
            config.resolved_visible_columns("C:\\other"),
            Some(vec!["name".to_string()]),
        );
    }

    #[test]
    fn test_resolved_visible_columns_none_when_unset() {
        // With no specification anywhere, None (the caller applies the hard-coded default = all
        // columns).
        let config = AppConfig::default();
        assert_eq!(config.resolved_visible_columns("C:\\any"), None);
    }

    #[test]
    fn test_set_folder_visible_columns_upsert_preserves_other_fields() {
        // Saving visible_columns keeps the existing sort and view_mode (#836 coexisting with
        // #478/#535).
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    sort_role: Some("name".to_string()),
                    sort_descending: Some(false),
                    view_mode: Some("grid".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        config.set_folder_visible_columns(
            "C:\\pics".to_string(),
            vec!["name".to_string(), "modified".to_string()],
        );
        let views = config.folder_views.as_ref().expect("present");
        assert_eq!(views.len(), 1, "an existing entry is not added again");
        let entry = views.get("C:\\pics").expect("pics entry");
        assert_eq!(
            entry.visible_columns,
            Some(vec!["name".to_string(), "modified".to_string()])
        );
        assert_eq!(
            entry.sort_role,
            Some("name".to_string()),
            "the sort is kept"
        );
        assert_eq!(
            entry.view_mode,
            Some("grid".to_string()),
            "view_mode is kept"
        );
    }

    #[test]
    fn test_set_folder_visible_columns_creates_entry_when_absent() {
        // A new entry is created for an unregistered path.
        let mut config = AppConfig::default();
        config.set_folder_visible_columns("C:\\new".to_string(), vec!["name".to_string()]);
        assert_eq!(
            config.resolved_visible_columns("C:\\new"),
            Some(vec!["name".to_string()])
        );
    }

    #[test]
    fn test_set_folder_sort_updates_existing_and_preserves_other_fields() {
        // An existing entry has only its sort updated and keeps future items (here,
        // column_widths).
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    sort_role: Some("name".to_string()),
                    sort_descending: Some(false),
                    column_widths: Some(BTreeMap::from([("name".to_string(), 250)])),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        config.set_folder_sort(
            "C:\\pics".to_string(),
            "modified".to_string(),
            true,
            Vec::new(),
        );
        let views = config.folder_views.as_ref().expect("present");
        assert_eq!(views.len(), 1, "an existing entry is not added again");
        let entry = views.get("C:\\pics").expect("pics entry");
        assert_eq!(entry.sort_role, Some("modified".to_string()));
        assert_eq!(entry.sort_descending, Some(true));
        assert_eq!(
            entry.column_widths,
            Some(BTreeMap::from([("name".to_string(), 250)])),
            "future items other than the sort are kept"
        );
    }

    #[test]
    fn test_resolved_column_widths_folder_overlays_defaults_per_column() {
        // The per-folder setting is overlaid on the global default column by column (#834).
        let config = AppConfig {
            view_defaults: Some(ViewProperties {
                column_widths: Some(BTreeMap::from([
                    ("name".to_string(), 200),
                    ("size".to_string(), 100),
                ])),
                ..Default::default()
            }),
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    column_widths: Some(BTreeMap::from([("name".to_string(), 320)])),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        // name uses the per-folder setting, size falls back to the default.
        assert_eq!(
            config.resolved_column_widths("C:\\pics"),
            Some(BTreeMap::from([
                ("name".to_string(), 320),
                ("size".to_string(), 100),
            ]))
        );
        // A folder with no entry gets the default only.
        assert_eq!(
            config.resolved_column_widths("C:\\other"),
            Some(BTreeMap::from([
                ("name".to_string(), 200),
                ("size".to_string(), 100),
            ]))
        );
    }

    #[test]
    fn test_resolved_column_widths_none_when_unset() {
        let config = AppConfig::default();
        assert_eq!(config.resolved_column_widths("C:\\any"), None);
    }

    #[test]
    fn test_set_folder_column_widths_upsert_preserves_other_fields() {
        // Saving column widths keeps the existing sort and the other column widths and overwrites
        // only the columns given (#834 coexisting with #478).
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    sort_role: Some("name".to_string()),
                    column_widths: Some(BTreeMap::from([
                        ("name".to_string(), 200),
                        ("size".to_string(), 100),
                    ])),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        config.set_folder_column_widths(
            "C:\\pics".to_string(),
            BTreeMap::from([("name".to_string(), 320)]),
        );
        let views = config.folder_views.as_ref().expect("present");
        assert_eq!(views.len(), 1, "an existing entry is not added again");
        let entry = views.get("C:\\pics").expect("pics entry");
        assert_eq!(
            entry.sort_role,
            Some("name".to_string()),
            "the sort is kept"
        );
        assert_eq!(
            entry.column_widths,
            Some(BTreeMap::from([
                ("name".to_string(), 320), // overwritten
                ("size".to_string(), 100), // kept
            ]))
        );
    }

    #[test]
    fn test_set_folder_column_widths_creates_entry_when_absent() {
        let mut config = AppConfig::default();
        config.set_folder_column_widths(
            "C:\\new".to_string(),
            BTreeMap::from([("name".to_string(), 300)]),
        );
        assert_eq!(
            config.resolved_column_widths("C:\\new"),
            Some(BTreeMap::from([("name".to_string(), 300)]))
        );
    }

    #[test]
    fn test_resolved_view_properties_composes_folder_over_defaults() {
        // The effective view settings are composed by resolving each item as folder→defaults
        // (the #485 snapshot).
        let config = AppConfig {
            view_defaults: Some(ViewProperties {
                view_mode: Some("details".to_string()),
                sort_role: Some("name".to_string()),
                sort_descending: Some(false),
                show_hidden: Some(false),
                column_widths: Some(BTreeMap::from([
                    ("name".to_string(), 200),
                    ("size".to_string(), 100),
                ])),
                ..Default::default()
            }),
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    sort_role: Some("size".to_string()),
                    sort_descending: Some(true),
                    column_widths: Some(BTreeMap::from([("name".to_string(), 320)])),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        let props = config.resolved_view_properties("C:\\pics");
        assert_eq!(props.view_mode, Some("grid".to_string()));
        assert_eq!(props.sort_role, Some("size".to_string()));
        assert_eq!(props.sort_descending, Some(true));
        assert_eq!(
            props.show_hidden,
            Some(false),
            "not set per folder, so defaults"
        );
        // column_widths is a per-column overlay (name = per-folder 320, size = defaults 100).
        assert_eq!(
            props.column_widths,
            Some(BTreeMap::from([
                ("name".to_string(), 320),
                ("size".to_string(), 100),
            ]))
        );
    }

    #[test]
    fn test_resolved_view_properties_all_none_when_unset() {
        // With no setting anywhere, every item is None (= each item falls to its hard-coded
        // default).
        let config = AppConfig::default();
        let props = config.resolved_view_properties("C:\\any");
        assert_eq!(props, ViewProperties::default());
    }

    #[test]
    fn test_apply_view_properties_to_replaces_whole_entry() {
        // Full replacement: the existing entry of a descendant is replaced wholesale by props
        // (other items are not kept).
        let snapshot = ViewProperties {
            sort_role: Some("modified".to_string()),
            sort_descending: Some(true),
            ..Default::default()
        };
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics\\sub".to_string(),
                ViewProperties {
                    // The descendant's own settings (lost by the replacement).
                    view_mode: Some("grid".to_string()),
                    visible_columns: Some(vec!["name".to_string()]),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        config.apply_view_properties_to("C:\\pics\\sub".to_string(), &snapshot);
        let entry = config
            .folder_views
            .as_ref()
            .and_then(|v| v.get("C:\\pics\\sub"))
            .expect("entry");
        assert_eq!(
            entry, &snapshot,
            "the whole entry is replaced by the snapshot"
        );
        assert_eq!(
            entry.view_mode, None,
            "the descendant's old view_mode is lost"
        );
        assert_eq!(
            entry.visible_columns, None,
            "the descendant's old column settings are lost too"
        );
    }

    #[test]
    fn test_apply_view_properties_to_creates_entry_when_absent() {
        // A new entry is created for an unregistered descendant path.
        let snapshot = ViewProperties {
            sort_role: Some("size".to_string()),
            sort_descending: Some(false),
            ..Default::default()
        };
        let mut config = AppConfig::default();
        config.apply_view_properties_to("C:\\new\\deep".to_string(), &snapshot);
        assert_eq!(
            config.resolved_sort("C:\\new\\deep"),
            Some(("size".to_string(), false, Vec::new()))
        );
    }

    /// Applying in the current spelling when a key in the old spelling exists moves it to a
    /// single entry whose content equals props (#2302).
    #[test]
    fn apply_view_properties_to_rekeys_legacy_spelling() {
        let props = ViewProperties {
            sort_role: Some("size".to_string()),
            ..Default::default()
        };
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "file:///C:/work/Foo".to_string(),
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        config.apply_view_properties_to("file:///C:/Work/foo".to_string(), &props);
        let views = config.folder_views.as_ref().expect("present");
        assert_eq!(views.len(), 1, "no old spelling may remain: {views:?}");
        let entry = views
            .get("file:///C:/Work/foo")
            .expect("the key in the current spelling");
        assert_eq!(entry, &props);
    }

    /// The bulk version keeps the moving of old spellings and does not become quadratic even for
    /// a large number of entries (#2302).
    #[test]
    fn apply_view_properties_to_many_rekeys_and_scales() {
        let props = ViewProperties {
            sort_role: Some("size".to_string()),
            ..Default::default()
        };
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "file:///C:/work/Foo".to_string(),
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        config.apply_view_properties_to_many(
            [
                "file:///C:/Work/foo".to_string(),
                "file:///C:/other/a".to_string(),
                "file:///C:/other/b".to_string(),
            ],
            &props,
        );
        let views = config.folder_views.as_ref().expect("present");
        assert_eq!(views.len(), 3, "no old spelling may remain: {views:?}");
        assert!(!views.contains_key("file:///C:/work/Foo"));
        for key in [
            "file:///C:/Work/foo",
            "file:///C:/other/a",
            "file:///C:/other/b",
        ] {
            assert_eq!(views.get(key), Some(&props), "{key}");
        }

        let mut config = AppConfig::default();
        let urls: Vec<String> = (0..5000).map(|i| format!("file:///C:/t/d{i}")).collect();
        let start = std::time::Instant::now();
        config.apply_view_properties_to_many(urls, &props);
        assert!(
            start.elapsed() < std::time::Duration::from_secs(1),
            "reverting to a quadratic scan exceeds 1 second at 5000 entries: {:?}",
            start.elapsed()
        );
        assert!(config.folder_views.as_ref().expect("present").len() >= 5000);
    }

    /// Reset to the default (#1492): only the entry of that folder is removed, and the other
    /// folders and the global default remain. The return value is "whether something was actually
    /// removed".
    ///
    /// After removal, resolution falls to the global default — not all the way to the hard-coded
    /// default. If this were implemented by removing `view_defaults` as a whole, canceling one
    /// folder would affect every folder.
    #[test]
    fn test_clear_folder_view_removes_only_that_folder() {
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([
                (
                    "C:\\pics".to_string(),
                    ViewProperties {
                        view_mode: Some("grid".to_string()),
                        icon_size: Some("extra-large".to_string()),
                        // The state where "do not group" was saved explicitly (the sentinel). It is
                        // a value that an implementation writing None back item by item cannot
                        // clear, and only removing the entry returns it to the default.
                        group_role: Some(GROUP_ROLE_NONE.to_string()),
                        show_hidden: Some(true),
                        ..Default::default()
                    },
                ),
                (
                    "C:\\docs".to_string(),
                    ViewProperties {
                        view_mode: Some("details".to_string()),
                        ..Default::default()
                    },
                ),
            ])),
            view_defaults: Some(ViewProperties {
                view_mode: Some("grid".to_string()),
                group_role: Some("type".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };

        assert!(
            config.clear_folder_view("C:\\pics"),
            "true if it was removed"
        );

        assert_eq!(
            config.folder_view("C:\\pics"),
            None,
            "the whole entry is removed"
        );
        // The grouping that had been suppressed by the sentinel returns to the global default (an
        // implementation that leaves the key would stay "none").
        assert_eq!(
            config.resolved_group_role("C:\\pics"),
            Some("type".to_string()),
            "after removal it falls to the global default"
        );
        assert_eq!(
            config.resolved_show_hidden("C:\\pics"),
            None,
            "an item absent from the default returns to unspecified"
        );
        // Guard against collateral damage.
        assert_eq!(
            config.resolved_view_mode("C:\\docs"),
            Some("details".to_string()),
            "the per-folder settings of other folders remain"
        );
        assert!(config.view_defaults.is_some(), "the global default remains");
    }

    #[test]
    fn test_clear_folder_view_reports_absent_entry() {
        // A folder with no entry: nothing happens and it returns false. The caller uses this to
        // report "there was nothing to reset".
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\docs".to_string(),
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert!(!config.clear_folder_view("C:\\pics"));
        assert!(
            config.folder_view("C:\\docs").is_some(),
            "do not remove it as collateral damage"
        );

        // It does not fail even for a config that has no `folder_views` at all.
        let mut empty = AppConfig::default();
        assert!(!empty.clear_folder_view("C:\\pics"));
    }

    /// When the last entry is removed, `folder_views` is folded into `None` (#1492).
    ///
    /// `skip_serializing_if = "Option::is_none"` works only for `None`, so leaving an empty
    /// `BTreeMap` would write an empty table to `config.toml`.
    #[test]
    fn test_clear_folder_view_collapses_empty_map() {
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert!(config.clear_folder_view("C:\\pics"));
        assert!(
            config.folder_views.is_none(),
            "an empty map is folded into None"
        );

        let toml_str = toml::to_string(&config).expect("serialize");
        assert!(
            !toml_str.contains("folder_views"),
            "an empty table was written out: {toml_str}"
        );
    }

    #[test]
    fn test_window_config_with_tabs() {
        let mut config = AppConfig::default();
        config.window.left_tabs = Some(vec!["C:\\".to_string(), "D:\\".to_string()]);
        config.window.left_active_tab_index = Some(1);
        config.window.right_tabs = Some(vec!["E:\\".to_string()]);
        config.window.right_active_tab_index = Some(0);

        let loaded = roundtrip(config);

        assert_eq!(loaded.window.left_tabs.as_ref().unwrap().len(), 2);
        assert_eq!(loaded.window.left_tabs.as_ref().unwrap()[0], "C:\\");
        assert_eq!(loaded.window.left_active_tab_index, Some(1));
        assert_eq!(loaded.window.right_tabs.as_ref().unwrap().len(), 1);
        assert_eq!(loaded.window.right_active_tab_index, Some(0));
    }

    /// The permission settings each read **only their own key** (#1583).
    ///
    /// The 2 accessors have the same shape, so the types still pass if the keys are swapped when
    /// copying one from the other — if the copy setting drives the move, then merely choosing
    /// "keep the permissions of the copy source" makes the move start re-inheriting. A config
    /// that sets only one of them catches the cross-over.
    #[test]
    fn the_two_acl_settings_read_their_own_key() {
        use crate::domain::acl::{AclAction, CopyAclChoice, MoveAclChoice};

        let copy_only = AppConfig {
            file_operations: Some(FileOperationsConfig {
                flatten_separator: None,
                copy_acl: Some(CopyAclChoice::Preserve.as_config_str().to_string()),
                move_acl: None,
                preserve_dir_timestamps: None,
                parallel_transfers: None,
                verify_after_copy: None,
                verify_after_move: None,
                attention_flash_taskbar: None,
                attention_restore_minimized: None,
                paste_name_format: None,
                clipboard_history_size: None,
                unattended: None,
                timestamp_tolerance_secs: None,
                virtual_trash_days: None,
                virtual_trash_max_mb: None,
                operation_log_max_entries: None,
            }),
            ..Default::default()
        };
        assert_eq!(copy_only.copy_acl_action(), AclAction::PreserveFromSource);
        assert_eq!(copy_only.move_acl_action(), AclAction::SystemDefault);

        let move_only = AppConfig {
            file_operations: Some(FileOperationsConfig {
                flatten_separator: None,
                copy_acl: None,
                move_acl: Some(MoveAclChoice::Reinherit.as_config_str().to_string()),
                preserve_dir_timestamps: None,
                parallel_transfers: None,
                verify_after_copy: None,
                verify_after_move: None,
                attention_flash_taskbar: None,
                attention_restore_minimized: None,
                paste_name_format: None,
                clipboard_history_size: None,
                unattended: None,
                timestamp_tolerance_secs: None,
                virtual_trash_days: None,
                virtual_trash_max_mb: None,
                operation_log_max_entries: None,
            }),
            ..Default::default()
        };
        assert_eq!(move_only.move_acl_action(), AclAction::ReinheritAtDest);
        assert_eq!(move_only.copy_acl_action(), AclAction::SystemDefault);

        // An old config without the whole section keeps the current behavior for both.
        let none = AppConfig::default();
        assert_eq!(none.copy_acl_action(), AclAction::SystemDefault);
        assert_eq!(none.move_acl_action(), AclAction::SystemDefault);
    }

    /// `[file_operations]` survives a TOML roundtrip (#1583).
    #[test]
    fn file_operations_round_trips_through_toml() {
        let config = AppConfig {
            file_operations: Some(FileOperationsConfig {
                flatten_separator: None,
                copy_acl: Some("preserve".to_string()),
                move_acl: Some("reinherit".to_string()),
                preserve_dir_timestamps: None,
                parallel_transfers: None,
                verify_after_copy: None,
                verify_after_move: None,
                attention_flash_taskbar: None,
                attention_restore_minimized: None,
                paste_name_format: None,
                clipboard_history_size: None,
                unattended: None,
                timestamp_tolerance_secs: None,
                virtual_trash_days: None,
                virtual_trash_max_mb: None,
                operation_log_max_entries: None,
            }),
            ..Default::default()
        };
        let loaded = roundtrip(config);
        let file_operations = loaded
            .file_operations
            .expect("[file_operations] has disappeared");
        assert_eq!(file_operations.copy_acl.as_deref(), Some("preserve"));
        assert_eq!(file_operations.move_acl.as_deref(), Some("reinherit"));
    }

    /// The spelling of unattended mode (#1448) survives a TOML roundtrip, and the `AppConfig`
    /// front end resolves it all the way to the policy.
    #[test]
    fn the_unattended_policy_round_trips_through_toml() {
        use crate::domain::job_ui::UnattendedPolicy;

        let config = AppConfig {
            file_operations: Some(FileOperationsConfig {
                flatten_separator: None,
                copy_acl: None,
                move_acl: None,
                preserve_dir_timestamps: None,
                parallel_transfers: None,
                verify_after_copy: None,
                verify_after_move: None,
                attention_flash_taskbar: None,
                attention_restore_minimized: None,
                paste_name_format: None,
                clipboard_history_size: None,
                unattended: Some(UnattendedPolicy::KeepNewer.as_config_str().to_string()),
                timestamp_tolerance_secs: None,
                virtual_trash_days: None,
                virtual_trash_max_mb: None,
                operation_log_max_entries: None,
            }),
            ..Default::default()
        };
        let loaded = roundtrip(config);
        assert_eq!(
            loaded.unattended_policy(),
            Some(UnattendedPolicy::KeepNewer)
        );
    }

    /// The modification-time tolerance (#1485) survives a TOML roundtrip, and the `AppConfig`
    /// front end resolves it all the way to the value.
    ///
    /// It goes as far as checking that **writing `0` returns `0`** — since
    /// `skip_serializing_if = "Option::is_none"` is attached, an implementation that folds
    /// `Some(0)` into `None` on the writing side would make a setting that chose exact comparison
    /// revert to the default 2 seconds on the next launch (it can be saved but not read).
    #[test]
    fn the_timestamp_tolerance_round_trips_through_toml() {
        use crate::domain::timestamp_tolerance::{DEFAULT_TOLERANCE_SECS, TimestampTolerance};

        // An old config without the whole section gets the default 2 seconds.
        assert_eq!(
            AppConfig::default().timestamp_tolerance().as_secs(),
            DEFAULT_TOLERANCE_SECS
        );

        for secs in [0u32, 2, 3600] {
            let config = AppConfig {
                file_operations: Some(FileOperationsConfig {
                    flatten_separator: None,
                    copy_acl: None,
                    move_acl: None,
                    preserve_dir_timestamps: None,
                    parallel_transfers: None,
                    verify_after_copy: None,
                    verify_after_move: None,
                    attention_flash_taskbar: None,
                    attention_restore_minimized: None,
                    paste_name_format: None,
                    clipboard_history_size: None,
                    unattended: None,
                    timestamp_tolerance_secs: Some(secs),
                    virtual_trash_days: None,
                    virtual_trash_max_mb: None,
                    operation_log_max_entries: None,
                }),
                ..Default::default()
            };
            let loaded = roundtrip(config);
            assert_eq!(
                loaded.timestamp_tolerance(),
                TimestampTolerance::from_secs(secs),
                "{secs}"
            );
        }

        // A value above the upper limit is clamped on reading (the settings file can be written by
        // hand).
        let config = AppConfig {
            file_operations: Some(FileOperationsConfig {
                flatten_separator: None,
                copy_acl: None,
                move_acl: None,
                preserve_dir_timestamps: None,
                parallel_transfers: None,
                verify_after_copy: None,
                verify_after_move: None,
                attention_flash_taskbar: None,
                attention_restore_minimized: None,
                paste_name_format: None,
                clipboard_history_size: None,
                unattended: None,
                timestamp_tolerance_secs: Some(u32::MAX),
                virtual_trash_days: None,
                virtual_trash_max_mb: None,
                operation_log_max_entries: None,
            }),
            ..Default::default()
        };
        assert_eq!(
            roundtrip(config).timestamp_tolerance().as_secs(),
            crate::domain::timestamp_tolerance::MAX_TOLERANCE_SECS
        );
    }

    /// The retention days of the Virtual Trash (#1434) are 7 when unset, `0` is disabled, and the
    /// value is clamped to the upper limit 3650.
    #[test]
    fn virtual_trash_days_defaults_and_zero_disables() {
        assert_eq!(AppConfig::default().virtual_trash_days(), 7);
        let with = |d: Option<u32>| AppConfig {
            file_operations: Some(FileOperationsConfig {
                virtual_trash_days: d,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(with(Some(0)).virtual_trash_days(), 0);
        assert_eq!(with(Some(30)).virtual_trash_days(), 30);
        assert_eq!(with(Some(u32::MAX)).virtual_trash_days(), 3650);
    }

    /// The retained entry count of the operation log (#1449) is 1000 when unset, `0` is
    /// disabled, and the value is clamped to the upper limit 100000.
    #[test]
    fn operation_log_max_entries_defaults_and_zero_disables() {
        assert_eq!(AppConfig::default().operation_log_max_entries(), 1000);
        let with = |n: Option<u32>| AppConfig {
            file_operations: Some(FileOperationsConfig {
                operation_log_max_entries: n,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(with(Some(0)).operation_log_max_entries(), 0);
        assert_eq!(with(Some(50)).operation_log_max_entries(), 50);
        assert_eq!(with(Some(u32::MAX)).operation_log_max_entries(), 100_000);
    }

    /// The Virtual Trash limit (#1434) is 1024 MiB when unset, and the MiB value is clamped to
    /// 1..=1048576 and then converted.
    #[test]
    fn virtual_trash_max_bytes_defaults_and_clamps() {
        const MIB: u64 = 1024 * 1024;
        assert_eq!(AppConfig::default().virtual_trash_max_bytes(), 1024 * MIB);
        let with = |m: Option<u64>| AppConfig {
            file_operations: Some(FileOperationsConfig {
                virtual_trash_max_mb: m,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(with(Some(0)).virtual_trash_max_bytes(), MIB);
        assert_eq!(with(Some(5)).virtual_trash_max_bytes(), 5 * MIB);
        assert_eq!(
            with(Some(u64::MAX)).virtual_trash_max_bytes(),
            1_048_576 * MIB
        );
    }

    /// The number of clipboard history generations (#1433) is 15 when unset, `0` is kept as is,
    /// and the value is clamped to the upper limit 100.
    #[test]
    fn clipboard_history_size_defaults_and_clamps() {
        assert_eq!(AppConfig::default().clipboard_history_size(), 15);
        let size = |n: u32| -> usize {
            let config: AppConfig = toml::from_str(&format!(
                "[file_operations]\nclipboard_history_size = {n}\n"
            ))
            .unwrap();
            config.clipboard_history_size()
        };
        assert_eq!(size(0), 0);
        assert_eq!(size(1000), 100);
        assert_eq!(size(7), 7);
    }

    #[test]
    fn clipboard_history_size_round_trips() {
        let config: AppConfig =
            toml::from_str("[file_operations]\nclipboard_history_size = 7\n").unwrap();
        assert_eq!(roundtrip(config).clipboard_history_size(), 7);
    }

    /// The name format of smart paste (#1367) is `None` when unset, and once set it survives a
    /// TOML roundtrip.
    #[test]
    fn paste_name_format_round_trips() {
        assert_eq!(AppConfig::default().paste_name_format(), None);
        let config: AppConfig =
            toml::from_str("[file_operations]\npaste_name_format = \"memo-%Y\"\n").unwrap();
        assert_eq!(config.paste_name_format(), Some("memo-%Y"));
        assert_eq!(roundtrip(config).paste_name_format(), Some("memo-%Y"));
    }

    /// Parallel execution (#1475) defaults to `None`/`Some(false)` (= serial) and takes effect
    /// only for `Some(true)`.
    #[test]
    fn parallel_transfers_defaults_to_false() {
        assert!(!AppConfig::default().parallel_transfers());

        let disabled = AppConfig {
            file_operations: Some(FileOperationsConfig {
                flatten_separator: None,
                copy_acl: None,
                move_acl: None,
                preserve_dir_timestamps: None,
                parallel_transfers: Some(false),
                verify_after_copy: None,
                verify_after_move: None,
                attention_flash_taskbar: None,
                attention_restore_minimized: None,
                paste_name_format: None,
                clipboard_history_size: None,
                unattended: None,
                timestamp_tolerance_secs: None,
                virtual_trash_days: None,
                virtual_trash_max_mb: None,
                operation_log_max_entries: None,
            }),
            ..Default::default()
        };
        assert!(!disabled.parallel_transfers());

        let enabled = AppConfig {
            file_operations: Some(FileOperationsConfig {
                flatten_separator: None,
                copy_acl: None,
                move_acl: None,
                preserve_dir_timestamps: None,
                parallel_transfers: Some(true),
                verify_after_copy: None,
                verify_after_move: None,
                attention_flash_taskbar: None,
                attention_restore_minimized: None,
                paste_name_format: None,
                clipboard_history_size: None,
                unattended: None,
                timestamp_tolerance_secs: None,
                virtual_trash_days: None,
                virtual_trash_max_mb: None,
                operation_log_max_entries: None,
            }),
            ..Default::default()
        };
        assert!(enabled.parallel_transfers());
    }

    /// Verification after a copy (#1387) is false when unset (the default, the current
    /// behavior), and the TOML `verify_after_copy = true` can be read.
    #[test]
    fn verify_after_copy_defaults_to_false_and_reads_toml() {
        assert!(!AppConfig::default().verify_after_copy());

        let enabled: AppConfig = toml::from_str(
            "[file_operations]
verify_after_copy = true
",
        )
        .unwrap();
        assert!(enabled.verify_after_copy());

        let disabled: AppConfig = toml::from_str(
            "[file_operations]
verify_after_copy = false
",
        )
        .unwrap();
        assert!(!disabled.verify_after_copy());

        // The default is false even for a section that has only other keys.
        let other: AppConfig = toml::from_str(
            "[file_operations]
parallel_transfers = true
",
        )
        .unwrap();
        assert!(!other.verify_after_copy());
    }

    /// The 2 alert keys (#2669) map unset, `Some(false)` and `Some(true)` to a bool, and are
    /// independent of each other.
    #[test]
    fn attention_flags_default_to_false() {
        let default = AppConfig::default();
        assert!(!default.attention_flash_taskbar());
        assert!(!default.attention_restore_minimized());

        let make = |flash, restore| AppConfig {
            file_operations: Some(FileOperationsConfig {
                attention_flash_taskbar: flash,
                attention_restore_minimized: restore,
                ..Default::default()
            }),
            ..Default::default()
        };
        let off = make(Some(false), Some(false));
        assert!(!off.attention_flash_taskbar());
        assert!(!off.attention_restore_minimized());
        let flash_only = make(Some(true), None);
        assert!(flash_only.attention_flash_taskbar());
        assert!(!flash_only.attention_restore_minimized());
        let restore_only = make(None, Some(true));
        assert!(!restore_only.attention_flash_taskbar());
        assert!(restore_only.attention_restore_minimized());

        let from_toml: AppConfig = toml::from_str(
            "[file_operations]\nattention_flash_taskbar = true\nattention_restore_minimized = true\n",
        )
        .unwrap();
        assert!(from_toml.attention_flash_taskbar());
        assert!(from_toml.attention_restore_minimized());
    }

    /// Verification before a move (#2621) is false when unset (the default, the current
    /// behavior), the TOML `verify_after_move = true` can be read, and it is independent of the
    /// key on the copy side.
    #[test]
    fn verify_after_move_defaults_to_false_and_reads_toml() {
        assert!(!AppConfig::default().verify_after_move());

        let enabled: AppConfig = toml::from_str(
            "[file_operations]
verify_after_move = true
",
        )
        .unwrap();
        assert!(enabled.verify_after_move());
        assert!(!enabled.verify_after_copy());

        let disabled: AppConfig = toml::from_str(
            "[file_operations]
verify_after_move = false
verify_after_copy = true
",
        )
        .unwrap();
        assert!(!disabled.verify_after_move());
        assert!(disabled.verify_after_copy());

        let other: AppConfig = toml::from_str(
            "[file_operations]
parallel_transfers = true
",
        )
        .unwrap();
        assert!(!other.verify_after_move());
    }

    /// The operation confirmation policy (#1484) survives a TOML roundtrip, and the `AppConfig`
    /// front end resolves it all the way to the policy.
    ///
    /// **Check that the spelling saved is read back as is** — `[confirmations]` mixes booleans
    /// and strings, so a mistyped field name appears only in the form "it can be saved but not
    /// read" (= it reverts to the default on the next launch).
    #[test]
    fn the_confirmation_policy_round_trips_through_toml() {
        use crate::domain::confirm_policy::{ConfirmableOp, UnmarkedAction};

        let config = AppConfig {
            confirmations: Some(ConfirmationsConfig {
                before_copy: Some(true),
                before_move: Some(true),
                before_delete: Some(false),
                before_permanent_delete: Some(true),
                unmarked_action: Some(UnmarkedAction::Mark.as_config_str().to_string()),
                ask_transfer_destination: Some(true),
            }),
            ..Default::default()
        };
        let policy = roundtrip(config).confirmation_policy();
        assert!(policy.before(ConfirmableOp::Copy));
        assert!(policy.before(ConfirmableOp::Move));
        assert!(!policy.before(ConfirmableOp::Delete));
        assert!(policy.before(ConfirmableOp::PermanentDelete));
        assert_eq!(policy.unmarked, UnmarkedAction::Mark);
        assert!(policy.asks_transfer_destination());
    }

    /// **A config without the section keeps the current behavior** (#1484). Only deletion is
    /// confirmed, and with no marks the cursor row is the target. The operation of a user who
    /// opens an old config must not silently change.
    #[test]
    fn an_absent_confirmations_section_is_the_current_behaviour() {
        use crate::domain::confirm_policy::{ConfirmableOp, ConfirmationPolicy, UnmarkedAction};

        let loaded = roundtrip(AppConfig::default());
        assert!(
            loaded.confirmations.is_none(),
            "an empty section was written out"
        );
        let policy = loaded.confirmation_policy();
        assert_eq!(policy, ConfirmationPolicy::default());
        assert!(!policy.before(ConfirmableOp::Copy));
        assert!(policy.before(ConfirmableOp::Delete));
        assert_eq!(policy.unmarked, UnmarkedAction::Operate);
        assert!(!policy.asks_transfer_destination());
    }

    /// **A config without the section, `"off"` and a typo all mean "confirm"** (#1448).
    ///
    /// If the default fell to the unattended side, the copy of a user who has not touched the
    /// settings would silently destroy existing files.
    #[test]
    fn an_absent_or_unreadable_unattended_setting_asks() {
        assert_eq!(AppConfig::default().unattended_policy(), None);

        for value in [
            Some(crate::domain::job_ui::UnattendedPolicy::OFF.to_string()),
            Some("Overwrite".to_string()),
            None,
        ] {
            let config = AppConfig {
                file_operations: Some(FileOperationsConfig {
                    flatten_separator: None,
                    copy_acl: None,
                    move_acl: None,
                    preserve_dir_timestamps: None,
                    parallel_transfers: None,
                    verify_after_copy: None,
                    verify_after_move: None,
                    attention_flash_taskbar: None,
                    attention_restore_minimized: None,
                    paste_name_format: None,
                    clipboard_history_size: None,
                    unattended: value.clone(),
                    timestamp_tolerance_secs: None,
                    virtual_trash_days: None,
                    virtual_trash_max_mb: None,
                    operation_log_max_entries: None,
                }),
                ..Default::default()
            };
            assert_eq!(config.unattended_policy(), None, "{value:?}");
        }
    }

    /// The separator character of gathering copy (#1479) survives a TOML roundtrip, and the
    /// `AppConfig` front end resolves it all the way to a single character.
    #[test]
    fn the_flatten_separator_round_trips_through_toml() {
        for spelling in ["-", "＋", "."] {
            let config = AppConfig {
                file_operations: Some(FileOperationsConfig {
                    flatten_separator: Some(spelling.to_string()),
                    copy_acl: None,
                    move_acl: None,
                    preserve_dir_timestamps: None,
                    parallel_transfers: None,
                    verify_after_copy: None,
                    verify_after_move: None,
                    attention_flash_taskbar: None,
                    attention_restore_minimized: None,
                    paste_name_format: None,
                    clipboard_history_size: None,
                    unattended: None,
                    timestamp_tolerance_secs: None,
                    virtual_trash_days: None,
                    virtual_trash_max_mb: None,
                    operation_log_max_entries: None,
                }),
                ..Default::default()
            };
            assert_eq!(
                roundtrip(config).flatten_separator(),
                spelling.chars().next().expect("1 character"),
                "{spelling:?}"
            );
        }
    }

    /// **A config without the section, an empty value, 2 or more characters, and a single
    /// character that cannot be used in a file name all fall back to the default** (#1479).
    ///
    /// Even if it is not dropped here, the real-name check of the folded name would catch it, but
    /// falling through to that gives the confusing form "I set it, yet the names are not folded".
    /// So it is folded back at the interpretation of the setting.
    #[test]
    fn an_unusable_flatten_separator_falls_back_to_the_default() {
        use crate::domain::file_name::DEFAULT_FLATTEN_SEPARATOR;

        assert_eq!(
            AppConfig::default().flatten_separator(),
            DEFAULT_FLATTEN_SEPARATOR
        );

        for value in [
            Some(String::new()),
            Some("__".to_string()),
            Some("/".to_string()),
            Some("\\".to_string()),
            Some(":".to_string()),
            Some("*".to_string()),
            None,
        ] {
            let config = AppConfig {
                file_operations: Some(FileOperationsConfig {
                    flatten_separator: value.clone(),
                    copy_acl: None,
                    move_acl: None,
                    preserve_dir_timestamps: None,
                    parallel_transfers: None,
                    verify_after_copy: None,
                    verify_after_move: None,
                    attention_flash_taskbar: None,
                    attention_restore_minimized: None,
                    paste_name_format: None,
                    clipboard_history_size: None,
                    unattended: None,
                    timestamp_tolerance_secs: None,
                    virtual_trash_days: None,
                    virtual_trash_max_mb: None,
                    operation_log_max_entries: None,
                }),
                ..Default::default()
            };
            assert_eq!(
                config.flatten_separator(),
                DEFAULT_FLATTEN_SEPARATOR,
                "{value:?}"
            );
        }
    }

    // ===== Command binding per modifier key for double-click (#1737) =====

    #[test]
    fn navigation_double_click_roundtrip() {
        let mut double_click = BTreeMap::new();
        double_click.insert("Ctrl".to_string(), "open-in-new-tab".to_string());
        double_click.insert("Alt+Shift".to_string(), "properties".to_string());
        let config = AppConfig {
            navigation: Some(NavigationConfig {
                blank_double_click_go_up: Some(true),
                double_click: Some(double_click.clone()),
                remember_drive_dirs: None,
                remember_cursor_positions: None,
                ..Default::default()
            }),
            ..Default::default()
        };
        let loaded = roundtrip(config);
        let nav = loaded.navigation.expect("navigation should be present");
        assert_eq!(nav.blank_double_click_go_up, Some(true));
        assert_eq!(nav.double_click, Some(double_click));
    }

    // ===== Mouse gestures (#1436) =====

    /// `[command_bar]` keeps the strings written as is (an unknown name or a spelling variant is
    /// not normalized and written back). If there is no section, it does not appear in the output
    /// either.
    #[test]
    fn command_bar_roundtrips_names_verbatim() {
        let toml_str = r#"
[command_bar]
primary = ["copy", "no-such", "Separator"]
"#;
        let loaded: AppConfig = toml::from_str(toml_str).expect("parse");
        let cb = loaded.command_bar.clone().expect("command_bar");
        assert_eq!(
            cb.primary,
            Some(vec![
                "copy".to_string(),
                "no-such".to_string(),
                "Separator".to_string()
            ])
        );
        assert_eq!(cb.overflow, None);
        let again = roundtrip(loaded);
        assert_eq!(again.command_bar, Some(cb));

        let out = toml::to_string(&AppConfig::default()).expect("serialize");
        assert!(!out.contains("command_bar"), "{out}");
    }

    #[test]
    fn mouse_gestures_roundtrip() {
        let mut bindings = BTreeMap::new();
        bindings.insert("UD".to_string(), "refresh".to_string());
        let config = AppConfig {
            mouse_gestures: Some(MouseGestureConfig {
                enabled: Some(false),
                on_items: Some("gesture".to_string()),
                bindings: Some(bindings.clone()),
            }),
            ..Default::default()
        };
        let loaded = roundtrip(config);
        let mg = loaded
            .mouse_gestures
            .expect("mouse_gestures should be present");
        assert_eq!(mg.enabled, Some(false));
        assert_eq!(mg.on_items.as_deref(), Some("gesture"));
        assert_eq!(mg.bindings, Some(bindings));
    }

    #[test]
    fn gesture_on_items_unknown_falls_back_to_drag() {
        for value in [None, Some(""), Some("nope"), Some("DRAG")] {
            let config = AppConfig {
                mouse_gestures: Some(MouseGestureConfig {
                    enabled: None,
                    on_items: value.map(str::to_string),
                    bindings: None,
                }),
                ..Default::default()
            };
            assert_eq!(config.gesture_on_items(), GestureOnItems::Drag, "{value:?}");
        }
        // Only "gesture" (case-insensitive) is Gesture.
        let config = AppConfig {
            mouse_gestures: Some(MouseGestureConfig {
                enabled: None,
                on_items: Some("Gesture".to_string()),
                bindings: None,
            }),
            ..Default::default()
        };
        assert_eq!(config.gesture_on_items(), GestureOnItems::Gesture);
    }

    #[test]
    fn mouse_gestures_enabled_defaults_true() {
        assert!(AppConfig::default().mouse_gestures_enabled());
        let config = AppConfig {
            mouse_gestures: Some(MouseGestureConfig {
                enabled: Some(false),
                on_items: None,
                bindings: None,
            }),
            ..Default::default()
        };
        assert!(!config.mouse_gestures_enabled());
    }

    /// Remembering the last visited directory per drive (#1350) is enabled by default.
    #[test]
    fn remember_drive_dirs_defaults_true() {
        assert!(AppConfig::default().remember_drive_dirs());
        let config = AppConfig {
            navigation: Some(NavigationConfig {
                blank_double_click_go_up: None,
                remember_drive_dirs: Some(false),
                double_click: None,
                remember_cursor_positions: None,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(!config.remember_drive_dirs());
    }

    /// An old `[history]` section without `drive_last_dirs` can also be read (the same convention
    /// as #1289).
    #[test]
    fn test_history_without_drive_last_dirs_falls_back_to_empty() {
        let toml_str = r#"
[history]
history = ["C:\\nav"]
current_index = 0
input_history = ["C:\\old"]
"#;
        let loaded: AppConfig = toml::from_str(toml_str)
            .expect("an existing config without drive_last_dirs should be readable");
        let history = loaded.history.expect("history should be present");
        assert_eq!(history.input_history, vec!["C:\\old".to_string()]);
        assert!(history.drive_last_dirs.is_empty());
    }

    /// The tab coloring and custom names (#1437) keep their values across a TOML roundtrip.
    #[test]
    fn tab_decorations_roundtrip() {
        let config = AppConfig {
            tab_decorations: Some(vec![
                TabDecorationEntry {
                    path: "file:///C:/work".to_string(),
                    color: Some("red".to_string()),
                    label: Some("仕事".to_string()),
                },
                TabDecorationEntry {
                    path: "file:///C:/private".to_string(),
                    color: Some("blue".to_string()),
                    label: None,
                },
            ]),
            ..Default::default()
        };

        let loaded = roundtrip(config);
        let decorations = loaded
            .tab_decorations
            .expect("tab_decorations should be present");
        assert_eq!(decorations.len(), 2);
        assert_eq!(decorations[0].path, "file:///C:/work");
        assert_eq!(decorations[0].color.as_deref(), Some("red"));
        assert_eq!(decorations[0].label.as_deref(), Some("仕事"));
        assert_eq!(decorations[1].path, "file:///C:/private");
        assert_eq!(decorations[1].color.as_deref(), Some("blue"));
        assert_eq!(decorations[1].label, None);
    }

    /// A `tab_decorations` entry missing `path` has only that entry discarded, and the settings
    /// file as a whole does not fall back to its defaults (the same policy as #1289; see
    /// `deserialize_tab_decorations`).
    #[test]
    fn tab_decoration_without_path_is_dropped_alone() {
        let toml_str = r#"
[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true

[[tab_decorations]]
color = "red"
label = "パス無し"

[[tab_decorations]]
path = "file:///C:/ok"
color = "blue"
"#;
        let loaded: AppConfig = toml::from_str(toml_str)
            .expect("the whole config should be readable even with an entry missing path");
        // The other keys must not have fallen to their defaults.
        assert_eq!(loaded.window.width, 1024);
        let decorations = loaded
            .tab_decorations
            .expect("tab_decorations should be present");
        assert_eq!(
            decorations.len(),
            1,
            "only the entry missing path is discarded"
        );
        assert_eq!(decorations[0].path, "file:///C:/ok");
        assert_eq!(decorations[0].color.as_deref(), Some("blue"));
    }

    /// Whether to remember the last cursor position per folder (#1405) is **enabled when
    /// unset**. Without this, restoration stops working for users who left everything at the
    /// default and set nothing.
    #[test]
    fn remember_cursor_positions_defaults_true() {
        assert!(AppConfig::default().remember_cursor_positions());
        let config = AppConfig {
            navigation: Some(NavigationConfig {
                blank_double_click_go_up: None,
                remember_drive_dirs: None,
                double_click: None,
                remember_cursor_positions: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(!config.remember_cursor_positions());
    }

    /// An old `[history]` section without `cursor_positions` can also be read (the same
    /// convention as #1289). Without this, the whole `[history]` section of a settings file
    /// written before #1405 falls back to its defaults.
    #[test]
    fn history_without_cursor_positions_is_readable() {
        let toml_str = r#"
[history]
history = ["C:\\nav"]
current_index = 0
input_history = ["C:\\old"]
"#;
        let loaded: AppConfig = toml::from_str(toml_str)
            .expect("an existing config without cursor_positions should be readable");
        let history = loaded.history.expect("history should be present");
        assert_eq!(history.input_history, vec!["C:\\old".to_string()]);
        assert!(history.cursor_positions.is_empty());
    }

    #[test]
    fn network_reachability_timeout_default_zero_and_clamp() {
        let with = |ms: Option<u32>| AppConfig {
            network: Some(NetworkConfig {
                reachability_timeout_ms: ms,
            }),
            ..AppConfig::default()
        };
        // No section at all, or no value, gives the default.
        assert_eq!(AppConfig::default().network_reachability_timeout_ms(), 2500);
        assert_eq!(with(None).network_reachability_timeout_ms(), 2500);
        // 0 is disabled (not rounded).
        assert_eq!(with(Some(0)).network_reachability_timeout_ms(), 0);
        // Everything else is clamped to 100..=10000.
        assert_eq!(with(Some(1)).network_reachability_timeout_ms(), 100);
        assert_eq!(with(Some(2500)).network_reachability_timeout_ms(), 2500);
        assert_eq!(with(Some(99_999)).network_reachability_timeout_ms(), 10_000);
        // It can be read from TOML.
        let c: AppConfig = toml::from_str(
            "[network]
reachability_timeout_ms = 0
",
        )
        .unwrap();
        assert_eq!(c.network_reachability_timeout_ms(), 0);
    }
}
