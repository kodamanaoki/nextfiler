// レイアウト定数（96 DPI 基準）
pub const DIALOG_CLIENT_WIDTH: i32 = 700;
pub const DIALOG_CLIENT_HEIGHT: i32 = 500;
pub const LEFT_PANE_WIDTH: i32 = 180;
pub const BUTTON_H: i32 = 30;
pub const BUTTON_MARGIN: i32 = 12;
pub const BUTTON_AREA_TOP: i32 = DIALOG_CLIENT_HEIGHT - BUTTON_H - BUTTON_MARGIN * 2; // 446
pub const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_MARGIN; // 458

pub const ID_SETTINGS_TREE: i32 = 100;

/// カテゴリパネルのコンテナ ID の基点。`ID_PANEL_BASE + index`（index は
/// [`CATEGORIES`](super::category::CATEGORIES) の並び順）が各コンテナの ID になる。
pub const ID_PANEL_BASE: i32 = 200;

pub use crate::presentation::dialogs::dialog_helper::scale_to_dpi;
