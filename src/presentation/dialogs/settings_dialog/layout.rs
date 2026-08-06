// レイアウト定数（96 DPI 基準）
pub const DIALOG_CLIENT_WIDTH: i32 = 700;
pub const DIALOG_CLIENT_HEIGHT: i32 = 500;
pub const LEFT_PANE_WIDTH: i32 = 180;
pub const BUTTON_H: i32 = 30;
pub const BUTTON_MARGIN: i32 = 12;
pub const BUTTON_AREA_TOP: i32 = DIALOG_CLIENT_HEIGHT - BUTTON_H - BUTTON_MARGIN * 2; // 446
pub const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_MARGIN; // 458

pub const ID_SETTINGS_TREE: i32 = 100;
pub const ID_PANEL_BASE: i32 = 200;

/// カテゴリパネルの総数（カテゴリ一覧のエントリ数と一致）
pub const PANEL_COUNT: usize = 13;

/// カテゴリの i18n キー一覧（インデックスがパネル ID に対応）
pub const CATEGORY_KEYS: [&str; PANEL_COUNT] = [
    "dialog-settings-category-general",       // 0
    "dialog-settings-category-language",      // 1
    "dialog-settings-category-display",       // 2
    "dialog-settings-category-appearance",    // 3
    "dialog-settings-category-theme",         // 4
    "dialog-settings-category-font",          // 5
    "dialog-settings-category-bookmarks",     // 6
    "dialog-settings-category-google-drive",  // 7（クラウドの子）
    "dialog-settings-category-box",           // 8（クラウドの子）
    "dialog-settings-category-cloud",         // 9（親・グルーピング）
    "dialog-settings-category-cloud-general", // 10（クラウドの子・全般/有効無効トグル）
    "dialog-settings-category-viewer",        // 11（一般の子・#855）
    "dialog-settings-category-user-commands", // 12（一般の子・#867）
];

pub use crate::presentation::dialogs::dialog_helper::scale_to_dpi;
