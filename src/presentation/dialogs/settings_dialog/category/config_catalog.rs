//! The catalog of the `config.toml` keys shown in "Advanced › All Settings" (#2809).
//!
//! Almost every leaf of [`AppConfig`] is an `Option<T>`; unset is `None`, and the default is held
//! by the accessor function. Many enumerated values are also held as `Option<String>` (such as
//! `file_operations.copy_acl`). Therefore, even if `Serialize` were flattened generically, the
//! unset keys, the types and the candidates could not be picked up. So this is a **hand-written
//! whitelist**.
//!
//! With a hand-written list, "forgetting to add one" happens silently. The test
//! `every_config_field_is_cataloged_or_excluded` closes that — it enumerates all the fields of
//! [`AppConfig`] and of each section with a **destructuring pattern without `..`**, so adding a
//! field breaks the compilation, and after it is added the test fails until the field is put into
//! either [`CATALOG`] or [`EXCLUDED`].
//!
//! # Keys that become read-only
//!
//! The list makes the keys that have a dedicated panel ([`ConfigKeySpec::owner`] is `Some`)
//! **read-only**. Even if a value were written from the list, the dedicated panel would overwrite
//! it with its own value and erase it when OK is pressed. Therefore the correctness of `owner` is
//! directly the correctness of the write-back, and `panel_owned_keys_match_what_panels_write`
//! checks it by running the `write_to_config` of the real panels.

use crate::domain::config::{
    AppConfig, MAX_LAUNCH_CONFIRM_THRESHOLD, MAX_OPERATION_LOG_MAX_ENTRIES,
    MAX_SLIDESHOW_INTERVAL_SECS, MAX_VIRTUAL_TRASH_DAYS, MAX_VIRTUAL_TRASH_MAX_MB,
    MIN_INACTIVE_PANE_OPACITY, MIN_SLIDESHOW_INTERVAL_SECS, NETWORK_REACHABILITY_TIMEOUT_MAX_MS,
};

/// How a key is edited in the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    /// A boolean.
    Bool,
    /// An integer. The range follows the code that interprets the value (`clamp` or validation).
    /// If there is none, the range of the type.
    Int { min: i64, max: i64 },
    /// A free string.
    Str,
    /// One of the fixed spellings. A wrong spelling makes the resolving side silently fall to the
    /// default, so the user is made to choose from the candidates.
    Enum(&'static [&'static str]),
    /// An array of scalars (e.g. `preview.excludes`) or a table with dynamic keys (e.g.
    /// `mouse_gestures.bindings`). In the list it is edited on one line as a TOML inline literal.
    Literal,
    /// An array of tables (such as `open_rules`). In the list it is read-only and only the count is
    /// shown.
    TableArray,
}

/// One key shown in the list.
pub struct ConfigKeySpec {
    /// The dot-separated key. The name in serde (`box_storage` is `box`).
    pub key: &'static str,
    pub kind: KeyKind,
    /// The category id of the dedicated panel that writes this key (the `id` of
    /// [`CATEGORIES`](super::CATEGORIES)). `None` if there is no dedicated panel.
    pub owner: Option<&'static str>,
    /// The canonical string of the effective value (the default if unset). Held only by keys that
    /// have an existing accessor (so the default is not written twice). Bool is `true` / `false`,
    /// numbers are decimal, enumerations are the canonical spelling, and strings return an empty
    /// string for unset.
    pub effective: Option<fn(&AppConfig) -> String>,
}

impl ConfigKeySpec {
    const fn new(key: &'static str, kind: KeyKind) -> Self {
        Self {
            key,
            kind,
            owner: None,
            effective: None,
        }
    }

    const fn owner(mut self, owner: &'static str) -> Self {
        self.owner = Some(owner);
        self
    }

    const fn effective(mut self, effective: fn(&AppConfig) -> String) -> Self {
        self.effective = Some(effective);
        self
    }
}

const fn boolean(key: &'static str) -> ConfigKeySpec {
    ConfigKeySpec::new(key, KeyKind::Bool)
}

const fn int(key: &'static str, min: i64, max: i64) -> ConfigKeySpec {
    ConfigKeySpec::new(key, KeyKind::Int { min, max })
}

const fn text(key: &'static str) -> ConfigKeySpec {
    ConfigKeySpec::new(key, KeyKind::Str)
}

const fn choice(key: &'static str, variants: &'static [&'static str]) -> ConfigKeySpec {
    ConfigKeySpec::new(key, KeyKind::Enum(variants))
}

const fn literal(key: &'static str) -> ConfigKeySpec {
    ConfigKeySpec::new(key, KeyKind::Literal)
}

const fn table_array(key: &'static str) -> ConfigKeySpec {
    ConfigKeySpec::new(key, KeyKind::TableArray)
}

const U32_MAX: i64 = u32::MAX as i64;

/// All the keys shown in the list. The order is the order of the sections of `config.toml`.
pub const CATALOG: &[ConfigKeySpec] = &[
    // ── Top level ──
    // A language tag, not an enumeration: the languages are the embedded catalogs (#2600).
    text("language").owner("language"),
    choice("keyboard_layout", &["jis", "us"]).effective(|c| {
        crate::domain::config::KeyboardLayout::from_config_value(c.keyboard_layout.as_deref())
            .as_config_value()
            .to_string()
    }),
    int("zip_filename_encoding", 0, U32_MAX),
    table_array("batch_rename_presets"),
    table_array("mark_pattern_presets").owner("mark-presets"),
    table_array("saved_filters").owner("saved-filters"),
    table_array("open_rules").owner("open"),
    table_array("user_commands").owner("user-commands"),
    table_array("tab_decorations"),
    // ── [window] (those that are settings, not state; the state is in EXCLUDED) ──
    choice("window.new_tab_location", &["current", "home"])
        .effective(|c| {
            if c.new_tab_opens_home() {
                "home"
            } else {
                "current"
            }
            .to_string()
        })
        .owner("tab"),
    choice("window.new_tab_find_existing", &["never", "pane"])
        .effective(|c| {
            if c.new_tab_finds_existing() {
                "pane"
            } else {
                "never"
            }
            .to_string()
        })
        .owner("tab"),
    choice("window.new_tab_position", &["end", "adjacent"])
        .effective(|c| {
            use crate::domain::config::NewTabPosition;
            match c.new_tab_position() {
                NewTabPosition::End => "end",
                NewTabPosition::Adjacent => "adjacent",
            }
            .to_string()
        })
        .owner("tab"),
    choice(
        "window.close_tab_focus",
        &["right", "left", "first", "last", "recent"],
    )
    .effective(|c| {
        use crate::domain::config::CloseTabFocus;
        match c.close_tab_focus() {
            CloseTabFocus::Right => "right",
            CloseTabFocus::Left => "left",
            CloseTabFocus::First => "first",
            CloseTabFocus::Last => "last",
            CloseTabFocus::Recent => "recent",
        }
        .to_string()
    })
    .owner("tab"),
    choice("window.startup_location", &["restore", "folder", "home"])
        .effective(|c| {
            use crate::domain::config::StartupLocation;
            match c.startup_location() {
                StartupLocation::Restore => "restore",
                StartupLocation::Folder(_) => "folder",
                StartupLocation::Home => "home",
            }
            .to_string()
        })
        .owner("startup"),
    text("window.startup_folder").owner("startup"),
    literal("window.hidden_tree_sections").owner("layout"),
    // ── [theme] ──
    choice("theme.mode", &["system", "light", "dark"]).owner("theme"),
    text("theme.font_family").owner("font"),
    int("theme.font_size", 6, 72).owner("font"),
    choice("theme.backdrop", &["auto", "off"])
        .effective(|c| {
            if c.theme.as_ref().is_none_or(|t| t.backdrop_allowed()) {
                "auto"
            } else {
                "off"
            }
            .to_string()
        })
        .owner("theme"),
    choice("theme.animations", &["auto", "off"])
        .effective(|c| {
            if c.theme.as_ref().is_none_or(|t| t.animations_allowed()) {
                "auto"
            } else {
                "off"
            }
            .to_string()
        })
        .owner("theme"),
    boolean("theme.alternating_rows").owner("list"),
    text("theme.alternating_row_light"),
    text("theme.alternating_row_dark"),
    // ── Cloud ──
    text("sharepoint.client_id"),
    text("sharepoint.tenant_id"),
    boolean("sharepoint.enabled")
        .effective(|c| c.sharepoint_enabled().to_string())
        .owner("cloud-general"),
    text("onedrive.client_id"),
    text("onedrive.tenant_id"),
    boolean("onedrive.enabled")
        .effective(|c| c.onedrive_enabled().to_string())
        .owner("cloud-general"),
    text("google_drive.client_id").owner("google-drive"),
    boolean("google_drive.enabled")
        .effective(|c| c.google_drive_enabled().to_string())
        .owner("cloud-general"),
    choice(
        "google_drive.export_document",
        &["docx", "odt", "rtf", "pdf", "txt", "epub", "md"],
    )
    .effective(|c| c.google_export_formats().document.config_key().to_string())
    .owner("google-drive"),
    choice(
        "google_drive.export_spreadsheet",
        &["xlsx", "ods", "pdf", "csv", "tsv"],
    )
    .effective(|c| {
        c.google_export_formats()
            .spreadsheet
            .config_key()
            .to_string()
    })
    .owner("google-drive"),
    choice(
        "google_drive.export_presentation",
        &["pptx", "odp", "pdf", "txt"],
    )
    .effective(|c| {
        c.google_export_formats()
            .presentation
            .config_key()
            .to_string()
    })
    .owner("google-drive"),
    choice("google_drive.export_drawing", &["png", "pdf", "jpg", "svg"])
        .effective(|c| c.google_export_formats().drawing.config_key().to_string())
        .owner("google-drive"),
    text("dropbox.client_id"),
    boolean("dropbox.enabled")
        .effective(|c| c.dropbox_enabled().to_string())
        .owner("cloud-general"),
    text("box.client_id").owner("box"),
    boolean("box.enabled")
        .effective(|c| c.box_enabled().to_string())
        .owner("cloud-general"),
    boolean("pcloud.enabled")
        .effective(|c| c.pcloud_enabled().to_string())
        .owner("cloud-general"),
    // ── Startup, resident operation, updates ──
    boolean("update_check.enabled").effective(|c| c.update_check_enabled().to_string()),
    boolean("resident.tray")
        .effective(|c| c.tray_enabled().to_string())
        .owner("startup"),
    text("resident.hotkey")
        .effective(|c| c.global_hotkey().unwrap_or_default().to_string())
        .owner("startup"),
    boolean("jump_list.recent_enabled").effective(|c| c.jump_list_recent_enabled().to_string()),
    // ── External apps ──
    text("viewer.command")
        .effective(|c| c.viewer_command().unwrap_or_default().to_string())
        .owner("viewer"),
    table_array("viewer.rules").owner("viewer"),
    text("editor.command")
        .effective(|c| c.editor_command().unwrap_or_default().to_string())
        .owner("editor"),
    choice("editor.multiple", &["focused", "together", "separate"])
        .effective(|c| c.editor_multiple().as_config_value().to_string())
        .owner("editor"),
    int("editor.confirm_threshold", 0, MAX_LAUNCH_CONFIRM_THRESHOLD)
        .effective(|c| c.editor_confirm_threshold().to_string())
        .owner("editor"),
    text("diff.command")
        .effective(|c| c.diff_command().unwrap_or_default().to_string())
        .owner("diff"),
    int(
        "user_command.confirm_threshold",
        0,
        MAX_LAUNCH_CONFIRM_THRESHOLD,
    )
    .effective(|c| c.user_command_confirm_threshold().to_string())
    .owner("user-commands"),
    // ── Colors and display ──
    boolean("file_colors.enabled").effective(|c| c.file_colors_enabled().to_string()),
    boolean("file_colors.dim_hidden").effective(|c| c.dim_hidden_files().to_string()),
    literal("file_colors.light"),
    literal("file_colors.dark"),
    boolean("file_colors.warn_suspicious_names")
        .effective(|c| c.warn_suspicious_names().to_string()),
    text("file_colors.suspicious_light").effective(|c| {
        c.suspicious_name_color(false)
            .unwrap_or_default()
            .to_string()
    }),
    text("file_colors.suspicious_dark").effective(|c| {
        c.suspicious_name_color(true)
            .unwrap_or_default()
            .to_string()
    }),
    boolean("file_colors.age_colors").effective(|c| c.modified_age_colors_enabled().to_string()),
    literal("file_colors.age_light"),
    literal("file_colors.age_dark"),
    boolean("file_colors.attribute_colors").effective(|c| c.attribute_colors_enabled().to_string()),
    table_array("file_colors.attribute_rules"),
    boolean("file_colors.created_age_colors")
        .effective(|c| c.created_age_colors_enabled().to_string()),
    boolean("overlays.enabled").effective(|c| c.overlays_enabled().to_string()),
    boolean("tags.enabled").effective(|c| c.tags_enabled().to_string()),
    boolean("panes.dim_inactive").owner("list"),
    int("panes.inactive_opacity", MIN_INACTIVE_PANE_OPACITY, 100),
    boolean("sort.natural")
        .effective(|c| c.natural_sort_enabled().to_string())
        .owner("list"),
    boolean("columns.auto_fit")
        .effective(|c| c.auto_fit_columns_enabled().to_string())
        .owner("list"),
    boolean("columns.auto_hide")
        .effective(|c| c.auto_hide_columns_enabled().to_string())
        .owner("list"),
    literal("command_bar.primary").owner("command-bar"),
    literal("command_bar.overflow").owner("command-bar"),
    boolean("preview.advance_across_folders")
        .effective(|c| c.preview_advance_across_folders().to_string())
        .owner("preview"),
    int(
        "preview.slideshow_interval_secs",
        MIN_SLIDESHOW_INTERVAL_SECS,
        MAX_SLIDESHOW_INTERVAL_SECS,
    )
    .effective(|c| c.preview_slideshow_interval_secs().to_string())
    .owner("preview"),
    literal("preview.excludes").owner("preview"),
    choice("icons.mode", &["normal", "network-simple", "simple"])
        .effective(|c| {
            c.icons
                .as_ref()
                .and_then(|i| i.mode.as_deref())
                .map(crate::application::icon_tuning::IconMode::from_config_str)
                .unwrap_or_default()
                .as_config_str()
                .to_string()
        })
        .owner("icons"),
    literal("icons.simple_extensions").owner("icons"),
    int(
        "icons.timeout_ms",
        0,
        crate::application::icon_tuning::MAX_TIMEOUT_MS as i64,
    )
    .owner("icons"),
    // ── Filter and search ──
    boolean("filter.clear_on_go_up")
        .effective(|c| c.filter_clear_on_go_up().to_string())
        .owner("navigation"),
    literal("filter.hide_patterns").owner("global-hide"),
    boolean("filter.held_scopes_operations")
        .effective(|c| c.held_filter_scopes_operations().to_string()),
    boolean("migemo.enabled")
        .effective(|c| {
            c.migemo
                .clone()
                .unwrap_or_default()
                .is_enabled()
                .to_string()
        })
        .owner("migemo"),
    text("migemo.dict_path").owner("migemo"),
    text("incremental_search.forward"),
    text("incremental_search.backward"),
    choice("incremental_search.match_mode", &["prefix", "substring"])
        .effective(|c| {
            use crate::application::incremental_matcher::IncrementalMatchMode;
            match IncrementalMatchMode::from_config(c.incremental_search.as_ref()) {
                IncrementalMatchMode::Prefix => "prefix",
                IncrementalMatchMode::Substring => "substring",
            }
            .to_string()
        })
        .owner("migemo"),
    boolean("search.everything")
        .effective(|c| c.everything_search_enabled().to_string())
        .owner("search"),
    // ── Navigation and input ──
    boolean("navigation.blank_double_click_go_up")
        .effective(|c| c.blank_double_click_goes_up().to_string())
        .owner("navigation"),
    boolean("navigation.wrap_cursor")
        .effective(|c| c.wrap_cursor().to_string())
        .owner("navigation"),
    boolean("navigation.side_arrow_go_up")
        .effective(|c| c.side_arrow_goes_up().to_string())
        .owner("navigation"),
    boolean("navigation.root_backspace_drives")
        .effective(|c| c.root_backspace_opens_drives().to_string())
        .owner("navigation"),
    literal("navigation.double_click"),
    boolean("navigation.remember_drive_dirs")
        .effective(|c| c.remember_drive_dirs().to_string())
        .owner("navigation"),
    boolean("navigation.remember_cursor_positions")
        .effective(|c| c.remember_cursor_positions().to_string()),
    boolean("mouse_gestures.enabled").effective(|c| c.mouse_gestures_enabled().to_string()),
    choice("mouse_gestures.on_items", &["drag", "gesture"]).effective(|c| {
        use crate::domain::config::GestureOnItems;
        match c.gesture_on_items() {
            GestureOnItems::Drag => "drag",
            GestureOnItems::Gesture => "gesture",
        }
        .to_string()
    }),
    literal("mouse_gestures.bindings"),
    // ── File operations ──
    choice("file_operations.copy_acl", &["inherit", "preserve"])
        .effective(|c| {
            crate::domain::acl::CopyAclChoice::from_config_str(
                c.file_operations
                    .as_ref()
                    .and_then(|f| f.copy_acl.as_deref()),
            )
            .as_config_str()
            .to_string()
        })
        .owner("file-operations-acl"),
    choice(
        "file_operations.move_acl",
        &["keep", "reinherit", "preserve"],
    )
    .effective(|c| {
        crate::domain::acl::MoveAclChoice::from_config_str(
            c.file_operations
                .as_ref()
                .and_then(|f| f.move_acl.as_deref()),
        )
        .as_config_str()
        .to_string()
    })
    .owner("file-operations-acl"),
    boolean("file_operations.preserve_dir_timestamps")
        .effective(|c| c.preserve_dir_timestamps().to_string())
        .owner("file-operations-timestamps"),
    text("file_operations.flatten_separator").effective(|c| c.flatten_separator().to_string()),
    choice(
        "file_operations.unattended",
        &["off", "overwrite", "skip", "keep-both", "newer"],
    )
    .effective(|c| {
        c.unattended_policy()
            .map_or(crate::domain::job_ui::UnattendedPolicy::OFF, |p| {
                p.as_config_str()
            })
            .to_string()
    })
    .owner("confirm-unattended"),
    int(
        "file_operations.timestamp_tolerance_secs",
        0,
        crate::domain::timestamp_tolerance::MAX_TOLERANCE_SECS as i64,
    )
    .effective(|c| c.timestamp_tolerance().as_secs().to_string())
    .owner("file-operations-timestamps"),
    boolean("file_operations.parallel_transfers")
        .effective(|c| c.parallel_transfers().to_string())
        .owner("file-operations-parallel"),
    boolean("file_operations.verify_after_copy")
        .effective(|c| c.verify_after_copy().to_string())
        .owner("file-operations-verify"),
    boolean("file_operations.verify_after_move")
        .effective(|c| c.verify_after_move().to_string())
        .owner("file-operations-verify"),
    boolean("file_operations.attention_flash_taskbar")
        .effective(|c| c.attention_flash_taskbar().to_string())
        .owner("file-operations-attention"),
    boolean("file_operations.attention_restore_minimized")
        .effective(|c| c.attention_restore_minimized().to_string())
        .owner("file-operations-attention"),
    int(
        "file_operations.virtual_trash_days",
        0,
        MAX_VIRTUAL_TRASH_DAYS as i64,
    )
    .effective(|c| c.virtual_trash_days().to_string())
    .owner("file-operations-virtual-trash"),
    int(
        "file_operations.virtual_trash_max_mb",
        1,
        MAX_VIRTUAL_TRASH_MAX_MB as i64,
    )
    .effective(|c| (c.virtual_trash_max_bytes() / (1024 * 1024)).to_string())
    .owner("file-operations-virtual-trash"),
    int(
        "file_operations.operation_log_max_entries",
        0,
        MAX_OPERATION_LOG_MAX_ENTRIES as i64,
    )
    .effective(|c| c.operation_log_max_entries().to_string()),
    text("file_operations.paste_name_format")
        .effective(|c| c.paste_name_format().unwrap_or_default().to_string()),
    int(
        "file_operations.clipboard_history_size",
        0,
        crate::domain::config::MAX_CLIPBOARD_HISTORY_SIZE as i64,
    )
    .effective(|c| c.clipboard_history_size().to_string()),
    // ── Confirmations ──
    boolean("confirmations.before_copy")
        .effective(|c| {
            c.confirmation_policy()
                .before(crate::domain::confirm_policy::ConfirmableOp::Copy)
                .to_string()
        })
        .owner("confirm-before"),
    boolean("confirmations.before_move")
        .effective(|c| {
            c.confirmation_policy()
                .before(crate::domain::confirm_policy::ConfirmableOp::Move)
                .to_string()
        })
        .owner("confirm-before"),
    boolean("confirmations.before_delete")
        .effective(|c| {
            c.confirmation_policy()
                .before(crate::domain::confirm_policy::ConfirmableOp::Delete)
                .to_string()
        })
        .owner("confirm-before"),
    boolean("confirmations.before_permanent_delete")
        .effective(|c| {
            c.confirmation_policy()
                .before(crate::domain::confirm_policy::ConfirmableOp::PermanentDelete)
                .to_string()
        })
        .owner("confirm-before"),
    choice(
        "confirmations.unmarked_action",
        &["operate", "mark", "nothing"],
    )
    .effective(|c| c.confirmation_policy().unmarked.as_config_str().to_string())
    .owner("unmarked"),
    boolean("confirmations.ask_transfer_destination")
        .effective(|c| {
            c.confirmation_policy()
                .asks_transfer_destination()
                .to_string()
        })
        .owner("confirm-before"),
    // ── Watching and network ──
    int(
        "watch.debounce_ms",
        crate::application::watch_tuning::MIN_DEBOUNCE_MS as i64,
        crate::application::watch_tuning::MAX_DEBOUNCE_MS as i64,
    )
    .effective(|c| {
        crate::application::watch_tuning::WatchTuning::from_config(c)
            .debounce()
            .as_millis()
            .to_string()
    })
    .owner("watch"),
    int("watch.max_items", 0, i64::MAX).owner("watch"),
    literal("watch.excludes").owner("watch"),
    choice("watch.on_folder_gone", &["ancestor", "close-tab"])
        .effective(|c| {
            if c.closes_tab_when_folder_gone() {
                "close-tab"
            } else {
                "ancestor"
            }
            .to_string()
        })
        .owner("watch"),
    int(
        "network.reachability_timeout_ms",
        0,
        NETWORK_REACHABILITY_TIMEOUT_MAX_MS as i64,
    )
    .effective(|c| c.network_reachability_timeout_ms().to_string()),
];

/// The keys (or their sections) that are not shown in the list, and the reason. The key is
/// dot-separated, and `a.b` means `a.b` itself and everything under `a.b.`.
pub const EXCLUDED: &[(&str, &str)] = &[
    (
        "version",
        "Schema version. It is rewritten to the current version on every save",
    ),
    (
        "history",
        "State storage (history, cursor positions, the last folder of each drive)",
    ),
    ("folder_views", "State storage (sort and view per folder)"),
    (
        "view_defaults",
        "Written by hand only (the view default for every folder; nothing in the app writes it)",
    ),
    ("pinned_folders", "State storage (pinned)"),
    (
        "registered_folders",
        "Handled by the bookmarks panel through RegisteredFolderManager",
    ),
    ("keybindings", "Handled by the key bindings panel"),
    ("last_compress_format", "State storage (last chosen format)"),
    ("last_compress_level", "State storage (last compress level)"),
    (
        "last_extract_skip_single_root",
        "State storage (last choice in the dialog)",
    ),
    (
        "last_create_dir_enter_created",
        "State storage (last choice in the dialog)",
    ),
    (
        "update_check.last_checked",
        "State storage (time of the last check)",
    ),
    (
        "google_drive.client_secret",
        "For migrating the old format. Protected with DPAPI; the plain text is kept in the toml only until moved",
    ),
    (
        "box.client_secret",
        "For migrating the old format. Protected with DPAPI; the plain text is kept in the toml only until moved",
    ),
    ("window.x", "State storage (window position)"),
    ("window.y", "State storage (window position)"),
    ("window.width", "State storage (window width)"),
    ("window.height", "State storage (window height)"),
    ("window.is_maximized", "State storage (maximized)"),
    ("window.is_dual_pane", "State storage (dual pane)"),
    ("window.show_tree_view", "State storage (tree visibility)"),
    ("window.show_toolbar", "State storage (toolbar visibility)"),
    (
        "window.show_folder_bar",
        "State storage (folder bar visibility)",
    ),
    (
        "window.show_status_bar",
        "State storage (status bar visibility)",
    ),
    ("window.splitter_pos", "State storage (splitter position)"),
    ("window.tree_splitter_pos", "State storage (tree splitter)"),
    ("window.left_pane_path", "State storage (pane path)"),
    ("window.right_pane_path", "State storage (pane path)"),
    ("window.left_tabs", "State storage (tab session)"),
    (
        "window.left_active_tab_index",
        "State storage (tab session)",
    ),
    ("window.left_locked_tabs", "State storage (tab session)"),
    ("window.right_tabs", "State storage (tab session)"),
    (
        "window.right_active_tab_index",
        "State storage (tab session)",
    ),
    ("window.right_locked_tabs", "State storage (tab session)"),
    ("window.preview_visible", "State storage (preview shown)"),
    ("window.preview_width", "State storage (preview width)"),
    ("window.side_pane_tab", "State storage (side pane tab)"),
    (
        "window.preview_floating",
        "State storage (preview in a separate window)",
    ),
    (
        "window.preview_window_topmost",
        "State storage (always-on-top of the separate window; toggled from the menu)",
    ),
    (
        "window.preview_window_bounds",
        "State storage (position and size of the separate window)",
    ),
    (
        "window.collapsed_tree_sections",
        "State storage (collapsed tree sections)",
    ),
    ("window.expanded_tree_nodes", "State storage (tree expand)"),
];

/// Whether `prefix` is `key` itself or its ancestor (`a` for `a.b`).
fn covers(prefix: &str, key: &str) -> bool {
    key == prefix
        || key
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('.'))
}

/// The catalog entry of `key`.
pub fn find(key: &str) -> Option<&'static ConfigKeySpec> {
    CATALOG.iter().find(|spec| spec.key == key)
}

/// The reason when `key` is excluded.
pub fn excluded_reason(key: &str) -> Option<&'static str> {
    EXCLUDED
        .iter()
        .find(|(prefix, _)| covers(prefix, key))
        .map(|(_, reason)| *reason)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::Arc;

    use windows::Win32::Graphics::Gdi::HFONT;

    use super::*;
    use crate::application::registered_folder_manager::RegisteredFolderManager;
    use crate::domain::config::{
        BoxConfig, ColumnsConfig, CommandBarConfig, ConfirmationsConfig, DiffConfig, DropboxConfig,
        EditorConfig, FileColorConfig, FileOperationsConfig, FilterConfig, GoogleDriveConfig,
        IconConfig, IncrementalSearchConfig, JumpListConfig, MigemoConfig, MouseGestureConfig,
        NavigationConfig, NetworkConfig, OneDriveConfig, OverlayConfig, PCloudConfig, PaneConfig,
        PreviewConfig, ResidentConfig, SearchConfig, SharePointConfig, SortConfig, TagConfig,
        ThemeConfig, UpdateCheckConfig, UserCommandOptionsConfig, ViewerConfig, WatchConfig,
        WindowConfig,
    };
    use crate::presentation::dialogs::settings_dialog::category::{CATEGORIES, PanelDeps};

    /// `prefix` + `.` + `name` (just `name` if `prefix` is empty).
    fn join(prefix: &str, name: &str) -> String {
        if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}.{name}")
        }
    }

    macro_rules! key_of {
        ($f:ident) => {
            stringify!($f)
        };
        ($f:ident, $name:literal) => {
            $name
        };
    }

    /// Enumerates **all the fields** of `$ty`.
    ///
    /// It builds a destructuring pattern **without `..`**, not `$ty { a: _, b: _, .. }`, in a
    /// closure that is never called, so adding or removing a field makes a compile error here.
    /// `leaves` are the fields that become keys of the list (`=> "name"` if there is a serde
    /// alias), and `sections` are the sections that are expanded separately (not included in the
    /// return value of this function).
    macro_rules! fields {
        ($ty:ident, $prefix:expr, leaves [ $( $f:ident $(=> $name:literal)? ),* $(,)? ],
         sections [ $( $s:ident ),* $(,)? ]) => {{
            let _ = |value: &$ty| {
                let $ty { $( $f: _, )* $( $s: _, )* } = value;
            };
            let prefix: &str = $prefix;
            vec![ $( join(prefix, key_of!($f $(, $name)?)) ),* ]
        }};
    }

    /// For when everything in the section is a leaf.
    macro_rules! leaves_only {
        ($ty:ident, $prefix:expr, [ $( $f:ident ),* $(,)? ]) => {
            fields!($ty, $prefix, leaves [ $( $f ),* ], sections [])
        };
    }

    /// All the keys (leaves) of the settings. Sections are expanded recursively.
    fn every_field() -> Vec<String> {
        use crate::domain::config::AppConfig;
        let mut keys = fields!(
            AppConfig, "",
            leaves [
                version, language, history, registered_folders, pinned_folders, folder_views,
                view_defaults, keybindings, keyboard_layout, zip_filename_encoding,
                last_compress_format, last_compress_level, last_extract_skip_single_root,
                last_create_dir_enter_created, batch_rename_presets, mark_pattern_presets,
                saved_filters, open_rules, user_commands, tab_decorations,
            ],
            sections [
                window, theme, sharepoint, onedrive, google_drive, dropbox, box_storage, pcloud,
                update_check, resident, jump_list, viewer, editor, diff, user_command,
                file_colors, overlays, tags, migemo, incremental_search, search, panes, sort,
                columns, filter, navigation, mouse_gestures, command_bar, preview,
                file_operations, confirmations, watch, icons, network,
            ]
        );
        keys.extend(leaves_only!(
            WindowConfig,
            "window",
            [
                x,
                y,
                width,
                height,
                is_maximized,
                is_dual_pane,
                show_tree_view,
                show_toolbar,
                show_folder_bar,
                show_status_bar,
                splitter_pos,
                tree_splitter_pos,
                left_pane_path,
                right_pane_path,
                left_tabs,
                left_active_tab_index,
                left_locked_tabs,
                right_tabs,
                right_active_tab_index,
                right_locked_tabs,
                preview_visible,
                preview_width,
                side_pane_tab,
                preview_floating,
                preview_window_topmost,
                preview_window_bounds,
                collapsed_tree_sections,
                hidden_tree_sections,
                expanded_tree_nodes,
                new_tab_location,
                new_tab_find_existing,
                new_tab_position,
                startup_location,
                startup_folder,
                close_tab_focus,
            ]
        ));
        keys.extend(leaves_only!(
            ThemeConfig,
            "theme",
            [
                mode,
                font_family,
                font_size,
                backdrop,
                animations,
                alternating_rows,
                alternating_row_light,
                alternating_row_dark,
            ]
        ));
        keys.extend(leaves_only!(
            SharePointConfig,
            "sharepoint",
            [client_id, tenant_id, enabled]
        ));
        keys.extend(leaves_only!(
            OneDriveConfig,
            "onedrive",
            [client_id, tenant_id, enabled]
        ));
        keys.extend(leaves_only!(
            GoogleDriveConfig,
            "google_drive",
            [
                client_id,
                client_secret,
                enabled,
                export_document,
                export_spreadsheet,
                export_presentation,
                export_drawing,
            ]
        ));
        keys.extend(leaves_only!(DropboxConfig, "dropbox", [client_id, enabled]));
        keys.extend(leaves_only!(
            BoxConfig,
            "box",
            [client_id, client_secret, enabled]
        ));
        keys.extend(leaves_only!(PCloudConfig, "pcloud", [enabled]));
        keys.extend(leaves_only!(
            UpdateCheckConfig,
            "update_check",
            [enabled, last_checked]
        ));
        keys.extend(leaves_only!(ResidentConfig, "resident", [tray, hotkey]));
        keys.extend(leaves_only!(JumpListConfig, "jump_list", [recent_enabled]));
        keys.extend(leaves_only!(ViewerConfig, "viewer", [command, rules]));
        keys.extend(leaves_only!(
            EditorConfig,
            "editor",
            [command, multiple, confirm_threshold]
        ));
        keys.extend(leaves_only!(DiffConfig, "diff", [command]));
        keys.extend(leaves_only!(
            UserCommandOptionsConfig,
            "user_command",
            [confirm_threshold]
        ));
        keys.extend(leaves_only!(
            FileColorConfig,
            "file_colors",
            [
                enabled,
                dim_hidden,
                light,
                dark,
                warn_suspicious_names,
                suspicious_light,
                suspicious_dark,
                age_colors,
                age_light,
                age_dark,
                attribute_colors,
                attribute_rules,
                created_age_colors,
            ]
        ));
        keys.extend(leaves_only!(OverlayConfig, "overlays", [enabled]));
        keys.extend(leaves_only!(TagConfig, "tags", [enabled]));
        keys.extend(leaves_only!(MigemoConfig, "migemo", [enabled, dict_path]));
        keys.extend(leaves_only!(
            IncrementalSearchConfig,
            "incremental_search",
            [forward, backward, match_mode]
        ));
        keys.extend(leaves_only!(SearchConfig, "search", [everything]));
        keys.extend(leaves_only!(
            PaneConfig,
            "panes",
            [dim_inactive, inactive_opacity]
        ));
        keys.extend(leaves_only!(SortConfig, "sort", [natural]));
        keys.extend(leaves_only!(
            ColumnsConfig,
            "columns",
            [auto_fit, auto_hide]
        ));
        keys.extend(leaves_only!(
            FilterConfig,
            "filter",
            [clear_on_go_up, hide_patterns, held_scopes_operations]
        ));
        keys.extend(leaves_only!(
            NavigationConfig,
            "navigation",
            [
                blank_double_click_go_up,
                wrap_cursor,
                side_arrow_go_up,
                root_backspace_drives,
                double_click,
                remember_drive_dirs,
                remember_cursor_positions,
            ]
        ));
        keys.extend(leaves_only!(
            MouseGestureConfig,
            "mouse_gestures",
            [enabled, on_items, bindings]
        ));
        keys.extend(leaves_only!(
            CommandBarConfig,
            "command_bar",
            [primary, overflow]
        ));
        keys.extend(leaves_only!(
            PreviewConfig,
            "preview",
            [advance_across_folders, slideshow_interval_secs, excludes]
        ));
        keys.extend(leaves_only!(
            FileOperationsConfig,
            "file_operations",
            [
                copy_acl,
                move_acl,
                preserve_dir_timestamps,
                flatten_separator,
                unattended,
                timestamp_tolerance_secs,
                parallel_transfers,
                verify_after_copy,
                verify_after_move,
                attention_flash_taskbar,
                attention_restore_minimized,
                virtual_trash_days,
                virtual_trash_max_mb,
                operation_log_max_entries,
                paste_name_format,
                clipboard_history_size,
            ]
        ));
        keys.extend(leaves_only!(
            ConfirmationsConfig,
            "confirmations",
            [
                before_copy,
                before_move,
                before_delete,
                before_permanent_delete,
                unmarked_action,
                ask_transfer_destination,
            ]
        ));
        keys.extend(leaves_only!(
            WatchConfig,
            "watch",
            [debounce_ms, max_items, excludes, on_folder_gone]
        ));
        keys.extend(leaves_only!(
            IconConfig,
            "icons",
            [mode, simple_extensions, timeout_ms]
        ));
        keys.extend(leaves_only!(
            NetworkConfig,
            "network",
            [reachability_timeout_ms]
        ));
        keys
    }

    /// The keystone of completeness. Every field of the settings is **always in either the catalog
    /// or the exclusions** (forgetting to add one is not allowed). Conversely, a key in the catalog
    /// must be a field that exists (a misspelling or a field that has disappeared is not allowed).
    /// An excluded item must also point at something.
    #[test]
    fn every_config_field_is_cataloged_or_excluded() {
        let fields = every_field();

        let unaccounted: Vec<&String> = fields
            .iter()
            .filter(|key| find(key).is_none() && excluded_reason(key).is_none())
            .collect();
        assert!(
            unaccounted.is_empty(),
            "setting keys that are in neither CATALOG nor EXCLUDED: {unaccounted:?}"
        );

        let known: BTreeSet<&str> = fields.iter().map(String::as_str).collect();
        let dangling: Vec<&str> = CATALOG
            .iter()
            .map(|spec| spec.key)
            .filter(|key| !known.contains(key))
            .collect();
        assert!(
            dangling.is_empty(),
            "keys that are in CATALOG but do not exist in the settings: {dangling:?}"
        );

        let stale: Vec<&str> = EXCLUDED
            .iter()
            .map(|(prefix, _)| *prefix)
            .filter(|prefix| !fields.iter().any(|key| covers(prefix, key)))
            .collect();
        assert!(
            stale.is_empty(),
            "items that are in EXCLUDED but point at nothing: {stale:?}"
        );
    }

    #[test]
    fn no_key_is_both_cataloged_and_excluded() {
        for spec in CATALOG {
            assert_eq!(
                excluded_reason(spec.key),
                None,
                "'{}' is in both CATALOG and EXCLUDED",
                spec.key
            );
        }
    }

    #[test]
    fn catalog_keys_are_unique() {
        let mut seen = BTreeSet::new();
        for spec in CATALOG {
            assert!(seen.insert(spec.key), "'{}' is duplicated", spec.key);
        }
    }

    /// The sample of a `Literal` (a TOML inline literal). `set` rejects it unless it is a type that
    /// fits the key.
    fn literal_sample(key: &str) -> &'static str {
        match key {
            "file_colors.light"
            | "file_colors.dark"
            | "file_colors.age_light"
            | "file_colors.age_dark"
            | "navigation.double_click"
            | "mouse_gestures.bindings" => r##"{ a = "b" }"##,
            "command_bar.primary"
            | "command_bar.overflow"
            | "filter.hide_patterns"
            | "icons.simple_extensions"
            | "preview.excludes"
            | "watch.excludes"
            | "window.hidden_tree_sections" => r#"["a", "b"]"#,
            other => panic!("no Literal sample for '{other}' (add it to the test's table)"),
        }
    }

    /// The sample value for each kind. `variant` changes the value between 0 and 1 (with the same
    /// value, "happens to be the same as the value the panel wrote" cannot be told apart from no
    /// change).
    fn sample(spec: &ConfigKeySpec, variant: usize) -> Option<toml::Value> {
        Some(match spec.kind {
            KeyKind::Bool => toml::Value::Boolean(variant == 0),
            KeyKind::Int { min, max } => toml::Value::Integer(if variant == 0 { min } else { max }),
            KeyKind::Str => toml::Value::String(if variant == 0 { "x" } else { "y" }.to_string()),
            KeyKind::Enum(variants) => toml::Value::String(
                if variant == 0 {
                    variants.first()
                } else {
                    variants.last()
                }
                .expect("no candidates")
                .to_string(),
            ),
            KeyKind::Literal => {
                let table: toml::Table =
                    toml::from_str(&format!("v = {}", literal_sample(spec.key))).unwrap();
                table["v"].clone()
            }
            KeyKind::TableArray => return None,
        })
    }

    /// The settings made by putting the `variant` samples for all keys into `AppConfig::default()`.
    fn config_with_samples(variant: usize) -> AppConfig {
        let mut config = AppConfig::default();
        for spec in CATALOG {
            let Some(value) = sample(spec, variant) else {
                continue;
            };
            config = crate::domain::config::key_value::set(&config, spec.key, Some(value))
                .unwrap_or_else(|e| panic!("cannot set the sample of '{}': {e}", spec.key));
        }
        config
    }

    #[test]
    fn every_catalog_key_round_trips() {
        let defaults = AppConfig::default();
        for spec in CATALOG {
            let Some(value) = sample(spec, 0) else {
                continue;
            };
            let updated =
                crate::domain::config::key_value::set(&defaults, spec.key, Some(value.clone()))
                    .unwrap_or_else(|e| panic!("cannot set '{}': {e}", spec.key));
            let written = crate::domain::config::key_value::to_value(&updated).unwrap();
            assert_eq!(
                crate::domain::config::key_value::get(&written, spec.key),
                Some(&value),
                "the value written to '{}' cannot be read back",
                spec.key
            );
        }
    }

    /// The spelling of a candidate must be a spelling that the resolving side actually accepts. If
    /// it is wrong, the resolving side silently falls to the default, and the value chosen in the
    /// list has no effect.
    #[test]
    fn enum_variants_survive_effective() {
        for spec in CATALOG {
            let (KeyKind::Enum(variants), Some(effective)) = (spec.kind, spec.effective) else {
                continue;
            };
            for variant in variants {
                let mut config = AppConfig::default();
                // `startup_location = "folder"` falls to "restore" when the destination is empty.
                if spec.key == "window.startup_location" {
                    config = crate::domain::config::key_value::set(
                        &config,
                        "window.startup_folder",
                        Some(toml::Value::String("C:/x".to_string())),
                    )
                    .unwrap();
                }
                let config = crate::domain::config::key_value::set(
                    &config,
                    spec.key,
                    Some(toml::Value::String(variant.to_string())),
                )
                .unwrap_or_else(|e| panic!("cannot set '{}' = {variant}: {e}", spec.key));
                assert_eq!(
                    effective(&config),
                    *variant,
                    "the candidate '{variant}' of '{}' does not reach the effective value (misspelled?)",
                    spec.key
                );
            }
        }
    }

    #[test]
    fn owners_exist_in_categories() {
        for spec in CATALOG {
            let Some(owner) = spec.owner else { continue };
            let category = CATEGORIES
                .iter()
                .find(|c| c.id == owner)
                .unwrap_or_else(|| {
                    panic!("owner '{owner}' of '{}' is not in CATEGORIES", spec.key)
                });
            assert!(
                category.make_panel.is_some(),
                "owner '{owner}' of '{}' has no panel",
                spec.key
            );
        }
    }

    /// Backs `owner` with a measurement. Each panel is created and `write_to_config` is run on the
    /// settings that hold the samples, and the keys whose value changed are taken to be the keys
    /// that panel writes. That agrees with the `owner` list.
    ///
    /// The samples are tried in two ways (true/false, min/max, first/last candidate). With one way,
    /// a key whose sample happens to be the same as the value the panel wrote looks like "not
    /// written".
    /// Panels that write their own key only when edited. Running `write_to_config` without touching
    /// anything does not change the value, so in the measurement they look like "not written". That
    /// another panel holds a key they write (the check in the upward direction above) is measured
    /// regardless of this table.
    ///
    /// - `command-bar` (#2605): writes no `[command_bar]` when unchanged (`panel_command_bar.rs`).
    /// - `language` (#2600): leaves `language` as it is when unchanged (`panel_language.rs`).
    const WRITES_ONLY_WHEN_EDITED: &[&str] = &["command-bar", "language"];

    #[test]
    fn panel_owned_keys_match_what_panels_write() {
        use crate::domain::config::key_value::{get, to_value};
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;
        use crate::presentation::windows::window_state::MigemoState;

        let defaults = AppConfig::default();
        let manager = Arc::new(RegisteredFolderManager::new());
        let migemo = MigemoState::default();
        let deps = PanelDeps {
            config: &defaults,
            registered_folder_manager: &manager,
            migemo: &migemo,
        };

        let mut written_by: Vec<(&str, BTreeSet<&str>)> = Vec::new();
        for category in CATEGORIES {
            let Some(make_panel) = category.make_panel else {
                continue;
            };
            let host = PanelHost::visible();
            let panel = make_panel(host.container(), HFONT::default(), 96, &deps)
                .unwrap_or_else(|e| panic!("cannot create the panel of '{}': {e}", category.id));

            let mut changed = BTreeSet::new();
            for variant in 0..2 {
                let before = config_with_samples(variant);
                let mut after = before.clone();
                panel.write_to_config(&mut after);
                let (before, after) = (to_value(&before).unwrap(), to_value(&after).unwrap());
                for spec in CATALOG {
                    if spec.kind != KeyKind::TableArray
                        && get(&before, spec.key) != get(&after, spec.key)
                    {
                        changed.insert(spec.key);
                    }
                }
            }
            written_by.push((category.id, changed));
        }

        let mut problems = Vec::new();
        for (id, written) in &written_by {
            // Arrays of tables are not measured (`changed` above), so they are also removed from
            // the declared side.
            let declared: BTreeSet<&str> = CATALOG
                .iter()
                .filter(|spec| spec.owner == Some(*id) && spec.kind != KeyKind::TableArray)
                .map(|spec| spec.key)
                .collect();
            for key in written.difference(&declared) {
                problems.push(format!("panel '{id}' writes '{key}', owner differs"));
            }
            if WRITES_ONLY_WHEN_EDITED.contains(id) {
                continue;
            }
            for key in declared.difference(written) {
                problems.push(format!("'{key}' owned by '{id}', which never writes it"));
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }
}
