// Layout constants (at the 96 DPI baseline)
pub const DIALOG_CLIENT_WIDTH: i32 = 820;
pub const DIALOG_CLIENT_HEIGHT: i32 = 560;
pub const LEFT_PANE_WIDTH: i32 = 220;
pub const BUTTON_H: i32 = 30;
pub const BUTTON_MARGIN: i32 = 12;
pub const BUTTON_AREA_TOP: i32 = DIALOG_CLIENT_HEIGHT - BUTTON_H - BUTTON_MARGIN * 2; // 506
pub const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_MARGIN; // 518

/// The width of the panel area to the right of the tree.
pub const PANEL_W: i32 = DIALOG_CLIENT_WIDTH - LEFT_PANE_WIDTH; // 600
/// The left edge of a panel's content.
pub const CONTENT_X: i32 = 16;
/// The width of a row that spans a panel. It leaves the same margin on both sides.
pub const CONTENT_W: i32 = PANEL_W - CONTENT_X * 2; // 568
/// The right edge of a panel's content.
pub const CONTENT_RIGHT: i32 = CONTENT_X + CONTENT_W; // 584
/// The width of a "Browse..." button at the right end of a row. German needs the most.
pub const BROWSE_W: i32 = 128;
/// The left edge of that button.
pub const BROWSE_X: i32 = CONTENT_RIGHT - BROWSE_W; // 456
/// The width of the input field to the left of that button, 8 px from it.
pub const BROWSE_FIELD_W: i32 = BROWSE_X - 8 - CONTENT_X; // 432

pub const ID_SETTINGS_TREE: i32 = 100;

/// The base of the category panel container IDs. `ID_PANEL_BASE + index` (index is the position in
/// [`CATEGORIES`](super::category::CATEGORIES)) is the ID of each container.
pub const ID_PANEL_BASE: i32 = 200;

pub use crate::presentation::dialogs::dialog_helper::scale_to_dpi;
