//! 「詳細設定 › 設定一覧」（#2809）に出す `config.toml` のキーのカタログ。
//!
//! [`AppConfig`] の葉はほぼ全部 `Option<T>` で、未設定は `None`・既定値はアクセサー関数が持つ。
//! 列挙値も `Option<String>` で持つものが多い（`file_operations.copy_acl` など）。そのため
//! `Serialize` を汎用に平坦化しても、未設定のキー・型・候補は拾えない。そこで**手書きの
//! ホワイトリスト**にする。
//!
//! 手書きは「足し忘れ」が静かに起きる。それを塞ぐのがテスト
//! `every_config_field_is_cataloged_or_excluded`——[`AppConfig`] と各節の全フィールドを
//! **`..` なしの分解パターン**で列挙するので、フィールドを足すとコンパイルが落ち、足した
//! 後は [`CATALOG`] か [`EXCLUDED`] のどちらかに入れるまでテストが落ちる。
//!
//! # 読み取り専用になるキー
//!
//! 一覧は、専用パネルを持つキー（[`ConfigKeySpec::owner`] が `Some`）を**読み取り専用**にする。
//! 一覧から書いても、OK を押したときに専用パネルが自分の値で上書きして消すため。したがって
//! `owner` の正しさがそのまま書き戻しの正しさになり、`panel_owned_keys_match_what_panels_write`
//! が実際のパネルの `write_to_config` を動かして裏を取る。

use crate::domain::config::{
    AppConfig, MAX_LAUNCH_CONFIRM_THRESHOLD, MAX_OPERATION_LOG_MAX_ENTRIES,
    MAX_SLIDESHOW_INTERVAL_SECS, MAX_VIRTUAL_TRASH_DAYS, MAX_VIRTUAL_TRASH_MAX_MB,
    MIN_INACTIVE_PANE_OPACITY, MIN_SLIDESHOW_INTERVAL_SECS, NETWORK_REACHABILITY_TIMEOUT_MAX_MS,
};

/// 一覧での編集の仕方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    /// 真偽値。
    Bool,
    /// 整数。範囲は、その値を解釈するコード（`clamp` やバリデーション）に合わせる。無ければ型の範囲。
    Int { min: i64, max: i64 },
    /// 自由な文字列。
    Str,
    /// 決まった綴りのどれか。綴りを誤ると解決側が黙って既定へ落ちるので、候補から選ばせる。
    Enum(&'static [&'static str]),
    /// スカラーの配列（例 `preview.excludes`）や動的キーの表（例 `mouse_gestures.bindings`）。
    /// 一覧では TOML のインラインリテラルとして 1 行で編集する。
    Literal,
    /// 表の配列（`open_rules` など）。一覧では読み取り専用で件数だけ出す。
    TableArray,
}

/// 一覧に出すキー 1 件。
pub struct ConfigKeySpec {
    /// ドット区切りのキー。serde 上の名前（`box_storage` は `box`）。
    pub key: &'static str,
    pub kind: KeyKind,
    /// このキーを書く専用パネルのカテゴリ id（[`CATEGORIES`](super::CATEGORIES) の `id`）。
    /// 専用パネルが無ければ `None`。
    pub owner: Option<&'static str>,
    /// 実効値（未設定なら既定）の正規の文字列。既存のアクセサーがあるものだけが持つ
    /// （既定値を二重に書かない）。Bool は `true` / `false`、数値は 10 進、列挙は正規の綴り、
    /// 文字列は未設定を空文字で返す。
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

/// 一覧に出すキーの全件。並びは `config.toml` の節の並び。
pub const CATALOG: &[ConfigKeySpec] = &[
    // ── トップレベル ──
    choice("language", &["ja", "en"]).owner("language"),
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
    // ── [window]（状態でなく設定のもの。状態は EXCLUDED） ──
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
    // ── クラウド ──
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
    // ── 起動・常駐・更新 ──
    boolean("update_check.enabled").effective(|c| c.update_check_enabled().to_string()),
    boolean("resident.tray")
        .effective(|c| c.tray_enabled().to_string())
        .owner("startup"),
    text("resident.hotkey")
        .effective(|c| c.global_hotkey().unwrap_or_default().to_string())
        .owner("startup"),
    boolean("jump_list.recent_enabled").effective(|c| c.jump_list_recent_enabled().to_string()),
    // ── 外部アプリ ──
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
    // ── 色・表示 ──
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
    // ── フィルター・検索 ──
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
    // ── 移動・入力 ──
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
    // ── ファイル操作 ──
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
    choice("file_operations.move_acl", &["keep", "reinherit"])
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
    // ── 確認 ──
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
    // ── 監視・ネットワーク ──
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

/// 一覧に出さないキー（またはその節）と、その理由。キーはドット区切りで、`a.b` は `a.b` 自身と
/// `a.b.` 以下の全部を指す。
pub const EXCLUDED: &[(&str, &str)] = &[
    (
        "version",
        "スキーマの版。保存のたびに現行の版へ書き直される",
    ),
    (
        "history",
        "状態の保存（履歴・カーソル位置・ドライブごとの最後のフォルダー）",
    ),
    ("folder_views", "状態の保存（フォルダーごとのソート・表示）"),
    (
        "view_defaults",
        "状態の保存（表示メニューで選んだビューの既定）",
    ),
    ("pinned_folders", "状態の保存（ピン留め）"),
    (
        "registered_folders",
        "ブックマークのパネルが RegisteredFolderManager 経由で扱う",
    ),
    ("keybindings", "キーバインドのパネルが扱う"),
    ("last_compress_format", "状態の保存（前回選んだ形式）"),
    ("last_compress_level", "状態の保存（前回選んだ圧縮レベル）"),
    (
        "last_extract_skip_single_root",
        "状態の保存（前回のダイアログの選択）",
    ),
    (
        "last_create_dir_enter_created",
        "状態の保存（前回のダイアログの選択）",
    ),
    (
        "update_check.last_checked",
        "状態の保存（最後に確認した時刻）",
    ),
    (
        "google_drive.client_secret",
        "旧形式の移行用。DPAPI で保護して toml へは書き出さない",
    ),
    (
        "box.client_secret",
        "旧形式の移行用。DPAPI で保護して toml へは書き出さない",
    ),
    ("window.x", "状態の保存（ウィンドウ位置）"),
    ("window.y", "状態の保存（ウィンドウ位置）"),
    ("window.width", "状態の保存（ウィンドウ幅）"),
    ("window.height", "状態の保存（ウィンドウ高さ）"),
    ("window.is_maximized", "状態の保存（最大化）"),
    ("window.is_dual_pane", "状態の保存（2 画面）"),
    ("window.show_tree_view", "状態の保存（ツリーの表示）"),
    ("window.show_toolbar", "状態の保存（ツールバーの表示）"),
    (
        "window.show_folder_bar",
        "状態の保存（フォルダーバーの表示）",
    ),
    (
        "window.show_status_bar",
        "状態の保存（ステータスバーの表示）",
    ),
    ("window.splitter_pos", "状態の保存（分割位置）"),
    ("window.tree_splitter_pos", "状態の保存（ツリーの分割位置）"),
    ("window.left_pane_path", "状態の保存（ペインのパス）"),
    ("window.right_pane_path", "状態の保存（ペインのパス）"),
    ("window.left_tabs", "状態の保存（タブのセッション）"),
    (
        "window.left_active_tab_index",
        "状態の保存（タブのセッション）",
    ),
    ("window.left_locked_tabs", "状態の保存（タブのセッション）"),
    ("window.right_tabs", "状態の保存（タブのセッション）"),
    (
        "window.right_active_tab_index",
        "状態の保存（タブのセッション）",
    ),
    ("window.right_locked_tabs", "状態の保存（タブのセッション）"),
    ("window.preview_visible", "状態の保存（プレビューの表示）"),
    ("window.preview_width", "状態の保存（プレビューの幅）"),
    ("window.side_pane_tab", "状態の保存（サイドペインのタブ）"),
    (
        "window.preview_floating",
        "状態の保存（プレビューの別窓化）",
    ),
    (
        "window.preview_window_topmost",
        "状態の保存（別窓の最前面。メニューで切り替える）",
    ),
    (
        "window.preview_window_bounds",
        "状態の保存（別窓の位置・大きさ）",
    ),
    (
        "window.collapsed_tree_sections",
        "状態の保存（ツリーの折りたたみ）",
    ),
    ("window.expanded_tree_nodes", "状態の保存（ツリーの展開）"),
];

/// `prefix` が `key` 自身か、その祖先（`a.b` に対する `a`）か。
fn covers(prefix: &str, key: &str) -> bool {
    key == prefix
        || key
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('.'))
}

/// `key` のカタログ項目。
pub fn find(key: &str) -> Option<&'static ConfigKeySpec> {
    CATALOG.iter().find(|spec| spec.key == key)
}

/// `key` が除外されているときの理由。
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

    /// `prefix` + `.` + `name`（`prefix` が空ならそのまま）。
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

    /// `$ty` の**全フィールド**を列挙する。
    ///
    /// 呼ばれないクロージャで `$ty { a: _, b: _, .. }` ではなく**`..` なし**の分解パターンを
    /// 作るので、フィールドを足す・消すとここがコンパイルエラーになる。`leaves` は一覧の
    /// キーになるフィールド（serde の別名があれば `=> "名前"`）、`sections` は別に展開する節
    /// （この関数の戻り値には入れない）。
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

    /// 節の中身が全部葉のとき。
    macro_rules! leaves_only {
        ($ty:ident, $prefix:expr, [ $( $f:ident ),* $(,)? ]) => {
            fields!($ty, $prefix, leaves [ $( $f ),* ], sections [])
        };
    }

    /// 設定の全キー（葉）。節は再帰して展開する。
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

    /// 網羅の要。設定のフィールドは**カタログか除外のどちらかに必ずある**（足し忘れを許さない）。
    /// 逆に、カタログにあるキーは実在するフィールドでなければならない（綴りの誤り・消えた
    /// フィールドを許さない）。除外の項目も、何かを指していなければならない。
    #[test]
    fn every_config_field_is_cataloged_or_excluded() {
        let fields = every_field();

        let unaccounted: Vec<&String> = fields
            .iter()
            .filter(|key| find(key).is_none() && excluded_reason(key).is_none())
            .collect();
        assert!(
            unaccounted.is_empty(),
            "CATALOG にも EXCLUDED にも無い設定のキー: {unaccounted:?}"
        );

        let known: BTreeSet<&str> = fields.iter().map(String::as_str).collect();
        let dangling: Vec<&str> = CATALOG
            .iter()
            .map(|spec| spec.key)
            .filter(|key| !known.contains(key))
            .collect();
        assert!(
            dangling.is_empty(),
            "CATALOG にあるが設定に存在しないキー: {dangling:?}"
        );

        let stale: Vec<&str> = EXCLUDED
            .iter()
            .map(|(prefix, _)| *prefix)
            .filter(|prefix| !fields.iter().any(|key| covers(prefix, key)))
            .collect();
        assert!(
            stale.is_empty(),
            "EXCLUDED にあるが何も指していない項目: {stale:?}"
        );
    }

    #[test]
    fn no_key_is_both_cataloged_and_excluded() {
        for spec in CATALOG {
            assert_eq!(
                excluded_reason(spec.key),
                None,
                "'{}' が CATALOG と EXCLUDED の両方にある",
                spec.key
            );
        }
    }

    #[test]
    fn catalog_keys_are_unique() {
        let mut seen = BTreeSet::new();
        for spec in CATALOG {
            assert!(seen.insert(spec.key), "'{}' が重複している", spec.key);
        }
    }

    /// `Literal` の見本（TOML のインラインリテラル）。キーに合う型でなければ `set` が弾く。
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
            | "watch.excludes" => r#"["a", "b"]"#,
            other => panic!("'{other}' の Literal 見本が無い（テストの表へ足す）"),
        }
    }

    /// 種類ごとの見本値。`variant` が 0 と 1 で値を変える（同じ値だと「パネルが書いた値と
    /// たまたま同じ」を変化なしと見分けられない）。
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
                .expect("候補が空")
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

    /// `AppConfig::default()` へ、`variant` の見本を全キーに入れた設定。
    fn config_with_samples(variant: usize) -> AppConfig {
        let mut config = AppConfig::default();
        for spec in CATALOG {
            let Some(value) = sample(spec, variant) else {
                continue;
            };
            config = crate::domain::config::key_value::set(&config, spec.key, Some(value))
                .unwrap_or_else(|e| panic!("'{}' の見本を set できない: {e}", spec.key));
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
                    .unwrap_or_else(|e| panic!("'{}' を set できない: {e}", spec.key));
            let written = crate::domain::config::key_value::to_value(&updated).unwrap();
            assert_eq!(
                crate::domain::config::key_value::get(&written, spec.key),
                Some(&value),
                "'{}' に書いた値が読み戻せない",
                spec.key
            );
        }
    }

    /// 候補の綴りは、解決側が実際に受け付ける綴りでなければならない。誤っていると解決側が
    /// 黙って既定へ落ち、一覧で選んだ値が効かない。
    #[test]
    fn enum_variants_survive_effective() {
        for spec in CATALOG {
            let (KeyKind::Enum(variants), Some(effective)) = (spec.kind, spec.effective) else {
                continue;
            };
            for variant in variants {
                let mut config = AppConfig::default();
                // `startup_location = "folder"` は行き先が空だと「復元」へ倒れる。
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
                .unwrap_or_else(|e| panic!("'{}' = {variant} を set できない: {e}", spec.key));
                assert_eq!(
                    effective(&config),
                    *variant,
                    "'{}' の候補 '{variant}' が実効値に届かない（綴りの誤り？）",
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
                    panic!("'{}' の owner '{owner}' が CATEGORIES に無い", spec.key)
                });
            assert!(
                category.make_panel.is_some(),
                "'{}' の owner '{owner}' はパネルを持たない",
                spec.key
            );
        }
    }

    /// `owner` を実測で裏付ける。各パネルを作り、見本を入れた設定へ `write_to_config` して、
    /// 値が変わったキー＝そのパネルが書くキーとする。それが `owner` の一覧と一致する。
    ///
    /// 見本は 2 通り（真偽・最小/最大・先頭/末尾の候補）で試す。1 通りだと、パネルが書いた
    /// 値とたまたま同じ見本のキーが「書かない」に見える。
    /// 編集したときだけ自分のキーを書くパネル。何も触らずに `write_to_config` しても値が
    /// 変わらないので、実測では「書かない」に見える。書くキーを別のパネルが持つこと
    /// （上の向きの検査）はこの表に関係なく測る。
    ///
    /// - `command-bar`（#2605）: 無変更なら `[command_bar]` を書かない（`panel_command_bar.rs`）。
    const WRITES_ONLY_WHEN_EDITED: &[&str] = &["command-bar"];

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
                .unwrap_or_else(|e| panic!("'{}' のパネルを作れない: {e}", category.id));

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
            // 表の配列は測っていない（上の `changed`）ので、宣言の側からも外す。
            let declared: BTreeSet<&str> = CATALOG
                .iter()
                .filter(|spec| spec.owner == Some(*id) && spec.kind != KeyKind::TableArray)
                .map(|spec| spec.key)
                .collect();
            for key in written.difference(&declared) {
                problems.push(format!("'{id}' のパネルは '{key}' を書くが owner が違う"));
            }
            if WRITES_ONLY_WHEN_EDITED.contains(id) {
                continue;
            }
            for key in declared.difference(written) {
                problems.push(format!("'{key}' の owner は '{id}' だがパネルは書かない"));
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }
}
