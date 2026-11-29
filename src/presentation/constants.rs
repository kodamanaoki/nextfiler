/// The product name. Not subject to i18n (a proper name, not something to translate).
///
/// **The single source of the spelling** (#1662). That the catalog's display strings match it is
/// pinned by `the_catalog_spells_the_product_name_the_same_way_everywhere`
/// (`infrastructure::i18n`), and the spelling across the whole repository by
/// `tests/product_name_test.rs`.
pub const APP_NAME: &str = "NextFiler";

pub mod layout {
    // Aligned to the 4px grid (#673). TOP/SIDE_MARGIN=2 stays as is because it is the hairline
    // around the outer edge of the surface.
    pub const TOP_MARGIN: i32 = 2;
    pub const SIDE_MARGIN: i32 = 2;
    pub const ADDRESS_BAR_HEIGHT: i32 = 32;
    pub const BRIDGE_MARGIN: i32 = 8;
    pub const TOOLBAR_HEIGHT: i32 = 40;
    pub const BOTTOM_MARGIN: i32 = 8;
    pub const STATUS_BAR_HEIGHT: i32 = 32;

    // Dimensions of the header band (address bar row + toolbar row). With the Mica band of
    // #674/#822 the frame is extended by the height of the band (`DwmExtendFrameIntoClientArea`),
    // so the layout (`layout_header`) and the extension amount share a single formula
    // (`header_band_height`).
    /// Inner trim of the address bar row (shaves the frame a little so it hugs its content).
    pub const ADDRESS_BAR_INNER_TRIM: i32 = 6;
    /// Inner trim of the toolbar row.
    pub const TOOLBAR_INNER_TRIM: i32 = 4;
    /// Gap between the address bar row and the toolbar row.
    pub const HEADER_ROW_GAP: i32 = 2;
    /// Bottom margin of the band.
    pub const HEADER_BOTTOM_GAP: i32 = 2;
    /// Height of the folder bar row (#1431) (96 DPI logical px). `INNER_TRIM` is not subtracted,
    /// i.e. this is the row height itself.
    pub const FOLDER_BAR_HEIGHT: i32 = 28;

    /// Total height of the header band (px, DPI applied). When `show_toolbar` is false the command
    /// bar row (#1505) is not stacked.
    ///
    /// It is summed with the same **per-term scaling** as the Y stacking in `layout_header`.
    /// Scaling the total in one go would be off by 1px from the per-term rounding and leave a seam
    /// at the boundary between the band and the body, so it is avoided.
    ///
    /// **This formula is read in 4 places** (the band height of the layout, the band clear of the
    /// parent `WM_PAINT`, the Mica frame extension amount, and the re-application in
    /// `apply_header_backdrop`). Hiding the toolbar shrinks the band, so if even one place keeps
    /// the old height, the band fill, the glass and the top edge of the content disagree. Callers
    /// must go through `WindowState::header_band_height` instead of calling this directly — the
    /// arguments were added so that whoever adds one cannot skip recounting all the callers (the
    /// same shape as "deriving twice from the same material makes you forget one side" in #1645).
    pub fn header_band_height(dpi: u32, show_toolbar: bool, show_folder_bar: bool) -> i32 {
        let s = |v: i32| (v * dpi as i32) / 96;
        // When the toolbar is hidden, drop not only the row height but **also the row gap**.
        // Leaving the gap would leave a useless gap one row tall under the address bar.
        let toolbar_row = if show_toolbar {
            s(HEADER_ROW_GAP) + s(TOOLBAR_HEIGHT - TOOLBAR_INNER_TRIM)
        } else {
            0
        };
        // Like the toolbar, the folder bar row (#1431) is dropped together with its gap when
        // hidden.
        let folder_bar_row = if show_folder_bar {
            s(HEADER_ROW_GAP) + s(FOLDER_BAR_HEIGHT)
        } else {
            0
        };
        s(TOP_MARGIN)
            + s(ADDRESS_BAR_HEIGHT - ADDRESS_BAR_INNER_TRIM)
            + toolbar_row
            + folder_bar_row
            + s(HEADER_BOTTOM_GAP)
    }

    /// Height the status bar band occupies (96 DPI logical px). 0 when hidden (#1505).
    ///
    /// **The decision "0 when hidden" is made in this one place.** The readers differ in unit —
    /// the layout (content bottom edge, physical px) and the toast's bottom margin (logical px) —
    /// so the decision and the unit conversion are kept apart. Writing `if visible` separately in
    /// each would leave only the toast floating one bar's height above the bottom after hiding.
    pub fn status_bar_band_height_dip(visible: bool) -> i32 {
        if visible { STATUS_BAR_HEIGHT } else { 0 }
    }

    /// Height the status bar band occupies (px, DPI applied).
    pub fn status_bar_band_height(dpi: u32, visible: bool) -> i32 {
        (status_bar_band_height_dip(visible) * dpi as i32) / 96
    }
    pub const TAB_CONTROL_HEIGHT: i32 = 32;
    pub const SPLITTER_HIT_TEST_TOLERANCE: i32 = 5;

    // The range the splitter's split ratio can take. It lives here so that **the clamp during a
    // drag and the restore from the config see the same values** (#1420). Held separately, moving
    // only one of them would quietly create the state where "hand-editing the config can produce
    // a ratio that dragging cannot".
    /// Lower bound of the tree width (ratio to the work width).
    pub const TREE_SPLITTER_MIN: f32 = 0.1;
    /// Upper bound of the tree width. Stops at half so that the tree does not crush the list.
    pub const TREE_SPLITTER_MAX: f32 = 0.5;
    /// Lower bound of the dual-pane split ratio (ratio to the content width).
    pub const PANE_SPLITTER_MIN: f32 = 0.1;
    /// Upper bound of the dual-pane split ratio.
    pub const PANE_SPLITTER_MAX: f32 = 0.9;

    pub const MIN_WINDOW_WIDTH: i32 = 640;
    pub const MIN_WINDOW_HEIGHT: i32 = 480;

    // Tab Close Button
    pub const TAB_CLOSE_BUTTON_SIZE: i32 = 16;

    // Tab Corner
    pub const TAB_CORNER_RADIUS: i32 = 4;

    // Command Bar (#677) — based on 96dpi. Follows WinUI's CommandBar / AppBarButton.
    /// One side of a button (a square). A 4px-grid value that fits the bar height
    /// (TOOLBAR_HEIGHT - 4 = 36).
    pub const COMMAND_BAR_BUTTON_SIZE: i32 = 32;
    /// Glyph canvas size inside a button.
    pub const COMMAND_BAR_ICON_SIZE: i32 = 16;
    /// Gap between buttons.
    pub const COMMAND_BAR_BUTTON_GAP: i32 = 4;
    /// Corner radius of the hover / pressed backplate.
    pub const COMMAND_BAR_CORNER_RADIUS: i32 = 4;
    /// Left and right margin of the separator line.
    pub const COMMAND_BAR_SEPARATOR_MARGIN: i32 = 4;
    /// Height of the separator line (shorter than the buttons so that it blends into the band).
    pub const COMMAND_BAR_SEPARATOR_HEIGHT: i32 = 16;
    /// Width of the drive bar.
    pub const COMMAND_BAR_DRIVE_WIDTH: i32 = 200;

    // DriveBar (#832) — an opaque island on the Mica band (self-drawn). Based on 96dpi.
    /// Corner radius of the island (field). Matches the command bar's backplate (#677).
    pub const DRIVE_BAR_CORNER_RADIUS: i32 = 4;
    /// Left-edge inset of the drive name text.
    pub const DRIVE_BAR_TEXT_PADDING: i32 = 10;
    /// Cell width of the dropdown chevron (Fluent E70D) at the right edge.
    pub const DRIVE_BAR_CHEVRON_SIZE: i32 = 16;
    /// Inner inset for drawing the island's 1px border (reserved so that the border is not cut
    /// off at the client edge).
    pub const DRIVE_BAR_FIELD_INSET: i32 = 1;

    // Tab Layout
    pub const TAB_MIN_WIDTH: i32 = 60;
    pub const TAB_LEFT_PADDING: i32 = 8;
    pub const TAB_RIGHT_PADDING: i32 = 4;
    pub const TAB_ICON_SIZE: i32 = 16;
    pub const TAB_ICON_GAP: i32 = 4;
    pub const TAB_CLOSE_GAP: i32 = 4;

    // New tab (+) button (#679) — a square button placed at the right end of the tab strip.
    // Based on 96dpi.
    /// One side of the button (a square). A 4px-grid value that fits the bar height of 32.
    pub const TAB_NEW_BUTTON_SIZE: i32 = 24;
    /// Gap from the right edge of the last tab to the left edge of the button.
    pub const TAB_NEW_BUTTON_GAP: i32 = 2;
    /// Margin from the right edge of the button to the right edge of the bar. It is also the clamp
    /// position when the tab strip exceeds the bar.
    pub const TAB_NEW_BUTTON_MARGIN: i32 = 4;
    /// Glyph canvas size inside the button.
    pub const TAB_NEW_BUTTON_GLYPH_SIZE: i32 = 16;

    // Horizontal scrolling of the tab bar (#1257) — the left and right chevrons that appear when
    // there are so many tabs that they do not fit even at the minimum width. Based on 96dpi.
    /// One side of one chevron (a square). The same size as the + button, fitting the bar height.
    pub const TAB_SCROLL_BUTTON_SIZE: i32 = 24;
    /// Gap between a chevron and the tab strip.
    pub const TAB_SCROLL_BUTTON_GAP: i32 = 2;
    /// Margin from the left edge of the left chevron to the left edge of the bar (symmetric to
    /// the right-edge side of the + button).
    pub const TAB_SCROLL_BUTTON_MARGIN: i32 = 4;
    /// Glyph canvas size inside a chevron. It is a smaller symbol than the `Add` of the +, so it
    /// goes one step down.
    pub const TAB_SCROLL_GLYPH_SIZE: i32 = 12;
    /// Distance scrolled per wheel notch. One tab of the minimum width.
    pub const TAB_SCROLL_WHEEL_STEP: i32 = 60;
    /// Distance scrolled per frame at the edge of the bar during a drag reorder (merging with
    /// #901).
    pub const TAB_DRAG_SCROLL_STEP: i32 = 12;
    /// Interval of continued scrolling at the edge (milliseconds). Together with `STEP` it is
    /// 400px per second at 96dpi.
    pub const TAB_DRAG_SCROLL_INTERVAL_MS: u32 = 30;

    // Loading spinner (#679) — the progress ring drawn in the tab's icon area. Based on 96dpi.
    /// Line width of the ring.
    pub const TAB_SPINNER_THICKNESS: i32 = 2;
    /// Inset from the icon rectangle to the outer edge of the ring (reserved so that the line
    /// width does not stick out of the rectangle).
    pub const TAB_SPINNER_INSET: i32 = 1;
    /// Interval of one rotation frame (milliseconds).
    pub const TAB_SPINNER_INTERVAL_MS: u32 = 100;

    // Breadcrumb (#676)
    /// Margin at the left and right edges of the bar.
    pub const BREADCRUMB_SIDE_PADDING: i32 = 4;
    /// Left and right padding of one segment (the overhang of the hover backplate).
    pub const BREADCRUMB_SEGMENT_PADDING: i32 = 8;
    /// Cell width of the chevron between segments (Fluent E76C).
    pub const BREADCRUMB_CHEVRON_SIZE: i32 = 16;
    /// Corner radius of the hover backplate. 2px, the same as the list/tree selection (#675).
    pub const BREADCRUMB_CORNER_RADIUS: i32 = 2;
    /// Corner radius of the input field's island (#2609). The same value as the DriveBar island
    /// (`DRIVE_BAR_CORNER_RADIUS`).
    pub const BREADCRUMB_FIELD_RADIUS: i32 = 4;
    /// The island's 1px border + 1px margin. Logical px by which the segments are moved inward in
    /// the vertical direction.
    pub const BREADCRUMB_FIELD_INSET: i32 = 2;

    // Tree View
    pub const MAX_PATH_BUFFER_SIZE: usize = windows::Win32::Foundation::MAX_PATH as usize;

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn header_band_height_at_96dpi_sums_components() {
            // 2 + (32-6) + 2 + (40-4) + 2 = 68
            assert_eq!(header_band_height(96, true, false), 68);
        }

        #[test]
        fn header_band_height_scales_with_dpi() {
            // At 200% every term becomes exactly 2x, so the sum does too.
            assert_eq!(header_band_height(192, true, false), 136);
            // 150% is the per-term scaled stacking: 3 + 39 + 3 + 54 + 3 = 102.
            assert_eq!(header_band_height(144, true, false), 102);
        }

        /// Hiding the toolbar drops two terms from the band together: the command bar row **and
        /// the row gap** (#1505).
        ///
        /// The difference is recomputed per DPI (dividing back from the sum would be off at 150%
        /// because of the per-term scaling rounding).
        #[test]
        fn hiding_the_toolbar_drops_the_command_bar_row_and_its_gap() {
            let s = |v: i32, dpi: i32| (v * dpi) / 96;
            for dpi in [96u32, 120, 144, 192] {
                let d = dpi as i32;
                let row = s(HEADER_ROW_GAP, d) + s(TOOLBAR_HEIGHT - TOOLBAR_INNER_TRIM, d);
                assert_eq!(
                    header_band_height(dpi, false, false),
                    header_band_height(dpi, true, false) - row,
                    "{dpi} DPI: shrinks by exactly the toolbar row and the row gap"
                );
            }
            // Actual value at 96 DPI: 2 + (32-6) + 2 = 30. Only the address bar row and the top and
            // bottom margins remain.
            assert_eq!(header_band_height(96, false, false), 30);
        }

        /// The folder bar row (#1431) adds two terms together: the row gap and the row height.
        #[test]
        fn header_band_height_adds_folder_bar_row() {
            // 96 DPI: both 98 / toolbar only 68 / folder bar only 60 / neither 30.
            assert_eq!(header_band_height(96, true, true), 98);
            assert_eq!(header_band_height(96, true, false), 68);
            assert_eq!(header_band_height(96, false, true), 60);
            assert_eq!(header_band_height(96, false, false), 30);
            // 144 DPI (per-term scaling): 3+39+3+54+3+3+42 = 147 / 102 / 3+39+3+42+3 = 90 / 45.
            assert_eq!(header_band_height(144, true, true), 147);
            assert_eq!(header_band_height(144, true, false), 102);
            assert_eq!(header_band_height(144, false, true), 90);
            assert_eq!(header_band_height(144, false, false), 45);
        }

        /// The status bar band takes space only while it is shown (#1505).
        #[test]
        fn status_bar_band_height_is_zero_when_hidden() {
            assert_eq!(status_bar_band_height(96, true), 32);
            assert_eq!(status_bar_band_height(144, true), 48);
            for dpi in [96u32, 120, 144, 192] {
                assert_eq!(
                    status_bar_band_height(dpi, false),
                    0,
                    "{dpi} DPI: 0 when hidden"
                );
            }
        }

        /// The logical px version and the physical px version return the same "0 when hidden"
        /// (#1505).
        ///
        /// If two functions that differ only in unit are written separately, dropping the
        /// `if visible` from just one goes unnoticed (it shows up as the toast's bottom margin
        /// floating one bar's height above the bottom).
        #[test]
        fn status_bar_band_height_units_agree() {
            assert_eq!(status_bar_band_height_dip(true), STATUS_BAR_HEIGHT);
            assert_eq!(status_bar_band_height_dip(false), 0);
            for visible in [true, false] {
                for dpi in [96u32, 120, 144, 192] {
                    assert_eq!(
                        status_bar_band_height(dpi, visible),
                        (status_bar_band_height_dip(visible) * dpi as i32) / 96,
                        "{dpi} DPI / visible={visible}"
                    );
                }
            }
        }
    }
}

pub mod id {
    // Main Window Controls
    pub const ADDRESS_BAR: i32 = 1;
    pub const DRIVE_BAR: i32 = 2;
    pub const STATUS_BAR: i32 = 3;
    pub const TREE_VIEW: i32 = 4;
    pub const LIST_VIEW: i32 = 5;
    pub const LIST_VIEW_2: i32 = 6;
    pub const TAB_CONTROL_1: i32 = 7;
    pub const TAB_CONTROL_2: i32 = 8;
    /// The breadcrumb bar (#676). Overlaid on the same rectangle as the address bar (COMBOBOX),
    /// and its visibility is swapped between breadcrumb mode and edit mode.
    pub const BREADCRUMB_BAR: i32 = 9;
    /// The Home view (#681). There is one per pane, overlaid on the same rectangle as the list
    /// view and made visible only while `home://` is shown.
    pub const HOME_VIEW_1: i32 = 10;
    pub const HOME_VIEW_2: i32 = 11;
    /// The permanent bar of bookmarks (#1431).
    pub const FOLDER_BAR: i32 = 12;

    // Dialog Controls (Common)
    pub const ID_OK: i32 = 1;
    pub const ID_CANCEL: i32 = 2;

    // Property Dialog Specific
    pub const PROP_READONLY: isize = 101;
    pub const PROP_HIDDEN: isize = 102;
    pub const PROP_SYSTEM: isize = 103;
    pub const PROP_ARCHIVE: isize = 104;
}

// The group of WM_APP custom message offset constants was removed entirely in #685. All messages
// are consolidated into the `AppMessage` enum of `presentation::windows::main_window::app_message`
// plus the single `WM_APP_DISPATCH`, and the assembly of values is centralized in that module.

// The operation kind constants (`file_op`) were moved in #694 to their defining module,
// `application::job_manager::file_op`.

pub mod time {
    use std::time::Duration;

    pub const SEARCH_INPUT_TIMEOUT: Duration = Duration::from_secs(1);
    pub const SEARCH_RESET_TIMEOUT: Duration = Duration::from_secs(3);

    // Token refresh interval: 5 minutes (against the 60-minute SharePoint expiry). Every service
    // is checked on the same tick (#3142).
    pub const TOKEN_REFRESH_INTERVAL: Duration = Duration::from_secs(300);
}

pub mod drag {
    /// Wait (milliseconds) from when a drag dwells until "moving there".
    ///
    /// The spring-loaded navigation of the list and the tree (#590 tree expansion / #902 list
    /// transition) and the tab bar's automatic switch (#1498) **share the same value**. All of
    /// them are the same operation — "when the drag dwells, swap the destination" — so if the
    /// duration differed by place, the same gesture would give a different result.
    pub const SPRING_DELAY_MS: u32 = 700;
}

pub mod timer {
    pub const SEARCH_TIMER_ID: usize = 1;
    /// The background token refresh of **every** cloud service (#3142). Every main window sets it
    /// at creation and keeps it until destroyed; only the primary window acts on a tick (#798),
    /// refreshing each authentication instance that holds a session. A pCloud token has no
    /// refresh token (#2534): until its storage expiry (1 year) the refresh exits with
    /// `Ok(false)`, and on the first tick after it the token is dropped and the refresh fails once
    /// with `error-detail-no-refresh-token`, prompting a new sign-in.
    pub const TOKEN_REFRESH_TIMER_ID: usize = 2;
    /// Existence check of the local folder being shown (#552). An external deletion at a level
    /// above the parent cannot be detected by watching, so existence is checked periodically, and
    /// if the folder is gone the view falls back to the nearest ancestor.
    pub const FOLDER_EXISTENCE_TIMER_ID: usize = 7;
    /// Automatic advance of the preview slideshow (#2015). Set on the main window, and received by
    /// `SlideshowController::on_tick`.
    pub const SLIDESHOW_TIMER_ID: usize = 9;
    /// The grace period before the tab of a WPD device that went away is re-read (#3324). A phone
    /// switched from charge-only to File transfer is removed and re-added within a second, so the
    /// re-read waits and is dropped if the device comes back. Set on the main window by
    /// `WpdDeviceController`, and received by `WpdDeviceController::on_unplug_grace_timer`.
    pub const WPD_UNPLUG_GRACE_TIMER_ID: usize = 10;
}

pub mod shell {
    pub const GUID_THIS_PC: &str = "shell:::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
}
