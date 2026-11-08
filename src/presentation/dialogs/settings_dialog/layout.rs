// Layout constants (at the 96 DPI baseline)
//
// The frame (#3004): the tree and the panel content keep [`OUTER_MARGIN`] from the left, top and
// right edges of the client area, and the OK / Cancel / Apply row keeps it from the right edge.
// Vertically the button band uses the smaller [`BUTTON_MARGIN`] — above and below the buttons,
// and between the content and the band — because the height cannot grow (#2601: about 545 is
// what fits a 1366×768 work area at 125%): every pixel of margin comes out of the panels' own
// room, which is why every panel is bounded by [`CONTENT_BOTTOM`].

/// The margin between the client edges and the tree, the panel content and the button row.
pub const OUTER_MARGIN: i32 = 20;

pub const DIALOG_CLIENT_HEIGHT: i32 = 540;
pub const LEFT_PANE_WIDTH: i32 = 220;
pub const BUTTON_H: i32 = 30;
/// The space above and below the buttons inside the band, and between the content and the band.
pub const BUTTON_MARGIN: i32 = 16;
pub const BUTTON_AREA_TOP: i32 = DIALOG_CLIENT_HEIGHT - BUTTON_H - BUTTON_MARGIN * 2; // 478
pub const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_MARGIN; // 494

/// The tree: [`OUTER_MARGIN`] from the left and top, ending where the panel content ends.
pub const TREE_RECT: (i32, i32, i32, i32) = (
    OUTER_MARGIN,
    OUTER_MARGIN,
    LEFT_PANE_WIDTH,
    BUTTON_AREA_TOP - BUTTON_MARGIN - OUTER_MARGIN,
); // (20, 20, 220, 442)
/// The gap between the tree and the panel content.
pub const TREE_GAP: i32 = 20;

/// The width of a panel container. Panels lay out their controls in this coordinate system.
pub const PANEL_W: i32 = 600;
/// The left edge of a panel's content.
pub const CONTENT_X: i32 = 16;
/// The top of a panel's first row. Every panel starts here, so the content of every page starts
/// at the same [`OUTER_MARGIN`] from the top of the dialog.
pub const PANEL_TOP: i32 = 12;
/// The width of a row that spans a panel. It leaves the same margin on both sides.
pub const CONTENT_W: i32 = PANEL_W - CONTENT_X * 2; // 568
/// The right edge of a panel's content.
pub const CONTENT_RIGHT: i32 = CONTENT_X + CONTENT_W; // 584

/// Where a panel container sits in the dialog. It is placed so that its content
/// ([`CONTENT_X`], [`PANEL_TOP`]) lands [`TREE_GAP`] right of the tree and [`OUTER_MARGIN`] below
/// the top.
pub const PANEL_X: i32 = OUTER_MARGIN + LEFT_PANE_WIDTH + TREE_GAP - CONTENT_X; // 244
pub const PANEL_Y: i32 = OUTER_MARGIN - PANEL_TOP; // 8
/// The height of a panel container: down to the button band.
pub const PANEL_H: i32 = BUTTON_AREA_TOP - PANEL_Y; // 470
/// The lowest a control in a panel may reach (in panel coordinates): [`BUTTON_MARGIN`] above the
/// button band, level with the bottom of the tree.
pub const CONTENT_BOTTOM: i32 = PANEL_H - BUTTON_MARGIN; // 454

/// The client width: the panel content ends [`OUTER_MARGIN`] from the right edge.
pub const DIALOG_CLIENT_WIDTH: i32 = PANEL_X + CONTENT_RIGHT + OUTER_MARGIN; // 848

/// The width handed to `DialogHelper::calc_right_aligned_buttons`. The helper keeps its own
/// `MARGIN_RIGHT` from the width it is given, so this width is shortened by the rest of
/// [`OUTER_MARGIN`].
pub const BUTTON_ROW_WIDTH: i32 = DIALOG_CLIENT_WIDTH
    - (OUTER_MARGIN - crate::presentation::dialogs::dialog_helper::MARGIN_RIGHT);

/// The width of a "Browse..." button at the right end of a row. German needs the most.
pub const BROWSE_W: i32 = 128;
/// The left edge of that button.
pub const BROWSE_X: i32 = CONTENT_RIGHT - BROWSE_W; // 456
/// The width of the input field to the left of that button, 8 px from it.
pub const BROWSE_FIELD_W: i32 = BROWSE_X - 8 - CONTENT_X; // 432

pub const ID_SETTINGS_TREE: i32 = 100;

/// The Apply button (#3003). It sits in the button row with `ID_OK` (1) and `ID_CANCEL` (2), below
/// the panels' range (100 and up): a panel's `WM_COMMAND` is forwarded to the dialog with its own
/// id, so an id shared with a panel control would press Apply
/// (`no_panel_control_uses_the_button_row_ids` in `category.rs`).
pub const ID_SETTINGS_APPLY: i32 = 3;

/// The width of Apply. German "Übernehmen" needs 101 px in Meiryo UI at 96 DPI, more than the
/// common `BUTTON_WIDTH` (96) of OK / Cancel.
pub const APPLY_BUTTON_W: i32 = 112;

/// The widths of the row's buttons, from the left: OK, Cancel, Apply.
pub const BUTTON_WIDTHS: [i32; 3] = [
    crate::presentation::dialogs::dialog_helper::BUTTON_WIDTH,
    crate::presentation::dialogs::dialog_helper::BUTTON_WIDTH,
    APPLY_BUTTON_W,
];

/// The base of the category panel container IDs. `ID_PANEL_BASE + index` (index is the position in
/// [`CATEGORIES`](super::category::CATEGORIES)) is the ID of each container.
pub const ID_PANEL_BASE: i32 = 200;

pub use crate::presentation::dialogs::dialog_helper::scale_to_dpi;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::dialogs::dialog_helper::{BUTTON_GAP, BUTTON_WIDTH, DialogHelper};

    /// The tree, the panel content and the OK / Cancel row keep one outer margin, and the content
    /// and the tree end at the same distance above the button band (#3004).
    #[test]
    fn the_settings_frame_keeps_one_outer_margin() {
        let (tree_x, tree_y, tree_w, tree_h) = TREE_RECT;
        assert_eq!(tree_x, OUTER_MARGIN, "tree left");
        assert_eq!(tree_y, OUTER_MARGIN, "tree top");
        assert_eq!(
            PANEL_X + CONTENT_X - (tree_x + tree_w),
            TREE_GAP,
            "tree to content"
        );
        assert_eq!(PANEL_Y + PANEL_TOP, OUTER_MARGIN, "content top");
        assert_eq!(
            DIALOG_CLIENT_WIDTH - (PANEL_X + CONTENT_RIGHT),
            OUTER_MARGIN,
            "content right"
        );
        const {
            assert!(
                PANEL_X + PANEL_W <= DIALOG_CLIENT_WIDTH,
                "container inside the client"
            )
        };
        assert_eq!(
            tree_y + tree_h,
            PANEL_Y + CONTENT_BOTTOM,
            "the tree and the content end level"
        );
        assert_eq!(
            BUTTON_AREA_TOP - (PANEL_Y + CONTENT_BOTTOM),
            BUTTON_MARGIN,
            "content to band"
        );
        assert_eq!(
            DIALOG_CLIENT_HEIGHT - (BUTTON_Y + BUTTON_H),
            BUTTON_MARGIN,
            "button bottom"
        );

        let xs = DialogHelper::right_aligned_button_xs(BUTTON_ROW_WIDTH, &BUTTON_WIDTHS, 96);
        assert_eq!(xs.len(), 3, "OK, Cancel and Apply");
        assert_eq!(
            DIALOG_CLIENT_WIDTH - (xs[2] + APPLY_BUTTON_W),
            OUTER_MARGIN,
            "button right"
        );
        assert_eq!(xs[1] - (xs[0] + BUTTON_WIDTH), BUTTON_GAP, "button gap");
        assert_eq!(xs[2] - (xs[1] + BUTTON_WIDTH), BUTTON_GAP, "button gap");
        assert!(
            xs[0] >= PANEL_X + CONTENT_X,
            "the row starts right of the tree"
        );
    }

    /// The labels of the button row fit its buttons in every catalog (#3003).
    #[test]
    fn the_button_row_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants::assert_button_fits_in_every_catalog;
        for (key, width) in ["common-ok", "common-cancel", "settings-apply"]
            .into_iter()
            .zip(BUTTON_WIDTHS)
        {
            assert_button_fits_in_every_catalog(key, width);
        }
    }
}
