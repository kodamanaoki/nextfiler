//! The "Navigation > Cursor" panel (#1482). It switches the default behaviors of movement by
//! cursor and mouse (`[navigation]`) with check boxes.
//!
//! It holds 4 (all off by default), plus the 2 moved from other panels in #2589 and added at the
//! end, making 6:
//!
//! - Pressing ↑↓ at the edge of the list wraps around to the opposite edge (`wrap_cursor`)
//! - When groups are not shown, ← in the left pane / → in the right pane moves to the parent
//!   folder (`side_arrow_go_up`)
//! - Pressing Backspace at a place without a parent moves to the drive list
//!   (`root_backspace_drives`)
//! - Double-clicking the blank area of the list moves to the parent folder
//!   (`blank_double_click_go_up`, #1506)
//!
//! The last of these was in the "View" panel until #1482. "View" had little remaining height in
//! 96dpi units and no room to add movement settings, so the 4 that write the same `[navigation]`
//! section were gathered here. The config keys are unchanged, so an existing `config.toml` is read
//! as it is.
//!
//! The last 2 were moved in #2589:
//!
//! - Switching drives returns to the previous folder (`remember_drive_dirs`, #1350, on by
//!   default). It was in the "Tabs" panel.
//! - "Up" during an instant filter first clears the filter (`filter.clear_on_go_up`, #1442, off by
//!   default). It was in the "View" panel. What it writes to is `[filter]`, not `[navigation]`.

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// Control ids are split into one band of 100 per panel (in use up to the 3000s).
pub const ID_CHECK_WRAP_CURSOR: i32 = 3100;
pub const ID_CHECK_SIDE_ARROW_GO_UP: i32 = 3101;
pub const ID_CHECK_ROOT_BACKSPACE_DRIVES: i32 = 3102;
pub const ID_CHECK_BLANK_DBLCLICK_GO_UP: i32 = 3103;
pub const ID_CHECK_REMEMBER_DRIVE_DIRS: i32 = 3104;
pub const ID_CHECK_FILTER_CLEAR_ON_GO_UP: i32 = 3105;

// The rectangle of each row (in 96 dpi units, `(x, y, width, height)`). **`create` and
// `reposition` look only at this table** (the same convention as `panel_layout.rs`).
const ROW_WRAP_CURSOR: (i32, i32, i32, i32) = (CONTENT_X, 12, CONTENT_W, 24);
// The four rows that wrap in German are two lines high.
const ROW_SIDE_ARROW_GO_UP: (i32, i32, i32, i32) = (CONTENT_X, 44, CONTENT_W, 44);
const ROW_ROOT_BACKSPACE_DRIVES: (i32, i32, i32, i32) = (CONTENT_X, 96, CONTENT_W, 44);
const ROW_BLANK_DBLCLICK_GO_UP: (i32, i32, i32, i32) = (CONTENT_X, 148, CONTENT_W, 44);
const ROW_REMEMBER_DRIVE_DIRS: (i32, i32, i32, i32) = (CONTENT_X, 200, CONTENT_W, 44);
const ROW_FILTER_CLEAR_ON_GO_UP: (i32, i32, i32, i32) = (CONTENT_X, 252, CONTENT_W, 24);

/// The rectangles of the rows in creation order. `reposition` pairs them with
/// [`NavigationPanel::controls_in_row_order`] as an **array of the same length**, so growing only
/// one of them does not compile.
const ROWS: [(i32, i32, i32, i32); 6] = [
    ROW_WRAP_CURSOR,
    ROW_SIDE_ARROW_GO_UP,
    ROW_ROOT_BACKSPACE_DRIVES,
    ROW_BLANK_DBLCLICK_GO_UP,
    ROW_REMEMBER_DRIVE_DIRS,
    ROW_FILTER_CLEAR_ON_GO_UP,
];

/// The controls the font is applied to. The count is matched against `ROWS`.
const NAVIGATION_IDS: [i32; ROWS.len()] = [
    ID_CHECK_WRAP_CURSOR,
    ID_CHECK_SIDE_ARROW_GO_UP,
    ID_CHECK_ROOT_BACKSPACE_DRIVES,
    ID_CHECK_BLANK_DBLCLICK_GO_UP,
    ID_CHECK_REMEMBER_DRIVE_DIRS,
    ID_CHECK_FILTER_CLEAR_ON_GO_UP,
];

const BS_AUTOCHECKBOX: u32 = 0x0003;
// A check box that may wrap: `BS_MULTILINE` lets the text take a second line, and `BS_TOP` keeps
// the first line at the top of the rectangle, so every check box starts at the same place.
const BS_MULTILINE: u32 = 0x2000;
const BS_TOP: u32 = 0x0400;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// The panel of the Navigation category.
pub struct NavigationPanel {
    container: HWND,
    wrap_cursor: HWND,
    side_arrow_go_up: HWND,
    root_backspace_drives: HWND,
    blank_dblclick_go_up: HWND,
    remember_drive_dirs: HWND,
    filter_clear_on_go_up: HWND,
}

/// Creates the controls of the navigation panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let check_style = WS_CHILD
        | WS_VISIBLE
        | WINDOW_STYLE(BS_AUTOCHECKBOX)
        | WINDOW_STYLE(BS_MULTILINE)
        | WINDOW_STYLE(BS_TOP);

    // The creation order is the Tab order as it is (the main loop has no `IsDialogMessage`, and
    // the order is the z-order).
    let make = |text: String, row: (i32, i32, i32, i32), id: i32, on: bool| {
        let hwnd = ControlBuilder::new(parent, dpi)
            .class(w!("BUTTON"))
            .text(&text)
            .style(check_style)
            .rect(row.0, row.1, row.2, row.3)
            .id(id)
            .build()?;
        // Off by default. An old config without a `[navigation]` section also opens unchecked.
        let check = if on { BST_CHECKED } else { BST_UNCHECKED };
        unsafe {
            SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(check)), Some(LPARAM(0)));
        }
        anyhow::Ok(hwnd)
    };

    let wrap_cursor = make(
        crate::fl!("settings-navigation-wrap-cursor"),
        ROW_WRAP_CURSOR,
        ID_CHECK_WRAP_CURSOR,
        config.wrap_cursor(),
    )?;
    let side_arrow_go_up = make(
        crate::fl!("settings-navigation-side-arrow-go-up"),
        ROW_SIDE_ARROW_GO_UP,
        ID_CHECK_SIDE_ARROW_GO_UP,
        config.side_arrow_goes_up(),
    )?;
    let root_backspace_drives = make(
        crate::fl!("settings-navigation-root-backspace-drives"),
        ROW_ROOT_BACKSPACE_DRIVES,
        ID_CHECK_ROOT_BACKSPACE_DRIVES,
        config.root_backspace_opens_drives(),
    )?;
    let blank_dblclick_go_up = make(
        crate::fl!("settings-navigation-blank-dblclick-go-up"),
        ROW_BLANK_DBLCLICK_GO_UP,
        ID_CHECK_BLANK_DBLCLICK_GO_UP,
        config.blank_double_click_goes_up(),
    )?;
    // Remembering the last visited directory of each drive (#1350). **On by default**, so an old
    // config without `[navigation]` also opens checked.
    let remember_drive_dirs = make(
        crate::fl!("settings-tab-remember-drive-dirs"),
        ROW_REMEMBER_DRIVE_DIRS,
        ID_CHECK_REMEMBER_DRIVE_DIRS,
        config.remember_drive_dirs(),
    )?;
    // "Up" during an instant filter (#1442). Off by default.
    let filter_clear_on_go_up = make(
        crate::fl!("settings-display-filter-clear-on-go-up"),
        ROW_FILTER_CLEAR_ON_GO_UP,
        ID_CHECK_FILTER_CLEAR_ON_GO_UP,
        config.filter_clear_on_go_up(),
    )?;

    DialogHelper::apply_font_to_controls(parent, &NAVIGATION_IDS, h_font);

    Ok(Box::new(NavigationPanel {
        container: parent,
        wrap_cursor,
        side_arrow_go_up,
        root_backspace_drives,
        blank_dblclick_go_up,
        remember_drive_dirs,
        filter_clear_on_go_up,
    }))
}

impl NavigationPanel {
    /// The controls in creation order, in 1:1 correspondence with `ROWS`.
    fn controls_in_row_order(&self) -> [HWND; ROWS.len()] {
        [
            self.wrap_cursor,
            self.side_arrow_go_up,
            self.root_backspace_drives,
            self.blank_dblclick_go_up,
            self.remember_drive_dirs,
            self.filter_clear_on_go_up,
        ]
    }

    fn is_checked(hwnd: HWND) -> bool {
        let r =
            unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
        r == BST_CHECKED
    }
}

impl SettingsPanel for NavigationPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        write_navigation(
            config,
            NavigationChecks {
                wrap_cursor: Self::is_checked(self.wrap_cursor),
                side_arrow_go_up: Self::is_checked(self.side_arrow_go_up),
                root_backspace_drives: Self::is_checked(self.root_backspace_drives),
                blank_dblclick_go_up: Self::is_checked(self.blank_dblclick_go_up),
            },
        );
        write_remember_drive_dirs(config, Self::is_checked(self.remember_drive_dirs));
        write_filter_clear_on_go_up(config, Self::is_checked(self.filter_clear_on_go_up));
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
        unsafe {
            for (hwnd, r) in self.controls_in_row_order().into_iter().zip(ROWS) {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    s(r.0, dpi),
                    s(r.1, dpi),
                    s(r.2, dpi),
                    s(r.3, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &NAVIGATION_IDS, font);
    }
}

/// The states of the 4 check boxes.
#[derive(Clone, Copy, Debug)]
struct NavigationChecks {
    wrap_cursor: bool,
    side_arrow_go_up: bool,
    root_backspace_drives: bool,
    blank_dblclick_go_up: bool,
}

/// Writes the check states to `[navigation]`.
///
/// **The default side (off) is written explicitly as `Some(false)` too.** Otherwise, after turning
/// it on and then back off, `= true` would remain, and the behavior would continue even though the
/// setting was turned off (the same shape as #1429 / #1442 / #1506). The other keys of the same
/// section (`double_click` / `remember_*`) are handled with `get_or_insert_with`, so they are not
/// collateral damage.
///
/// It is split out of `write_to_config` so that this rule can be pinned without creating controls.
fn write_navigation(config: &mut Config, checks: NavigationChecks) {
    let nav = config.navigation.get_or_insert_with(Default::default);
    nav.wrap_cursor = Some(checks.wrap_cursor);
    nav.side_arrow_go_up = Some(checks.side_arrow_go_up);
    nav.root_backspace_drives = Some(checks.root_backspace_drives);
    nav.blank_double_click_go_up = Some(checks.blank_dblclick_go_up);
}

/// Writes the check state of remembering the last visited directory of each drive (#1350) to
/// `[navigation]`.
///
/// As with the blank-area double-click (#1506, `write_navigation`), the **default side (on) is
/// written explicitly too**. Otherwise, after turning it off and then back on,
/// `remember_drive_dirs = false` would remain, and the memory would stay inactive even though the
/// setting was turned back on.
fn write_remember_drive_dirs(config: &mut Config, checked: bool) {
    config
        .navigation
        .get_or_insert_with(Default::default)
        .remember_drive_dirs = Some(checked);
}

/// Writes the check state of whether "Up" during an instant filter first clears the filter (#1442)
/// to `[filter]`.
///
/// As with dimming (#1429), the **default side (off) is written explicitly too**. Otherwise, after
/// turning it on and then back off, `clear_on_go_up = true` would remain, and it would stay a
/// two-step operation even though the setting was turned off.
///
/// It is split out of `write_to_config` so that this rule can be pinned without creating controls.
fn write_filter_clear_on_go_up(config: &mut Config, checked: bool) {
    config
        .filter
        .get_or_insert_with(Default::default)
        .clear_on_go_up = Some(checked);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;
    use std::collections::BTreeMap;

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_check_fits_in_every_catalog(
            "settings-navigation-wrap-cursor",
            ROW_WRAP_CURSOR.2,
        );
        lc::assert_wrapping_check_fits_in_every_catalog(
            "settings-navigation-side-arrow-go-up",
            ROW_SIDE_ARROW_GO_UP.2,
            ROW_SIDE_ARROW_GO_UP.3,
        );
        lc::assert_wrapping_check_fits_in_every_catalog(
            "settings-navigation-root-backspace-drives",
            ROW_ROOT_BACKSPACE_DRIVES.2,
            ROW_ROOT_BACKSPACE_DRIVES.3,
        );
        lc::assert_wrapping_check_fits_in_every_catalog(
            "settings-navigation-blank-dblclick-go-up",
            ROW_BLANK_DBLCLICK_GO_UP.2,
            ROW_BLANK_DBLCLICK_GO_UP.3,
        );
        lc::assert_wrapping_check_fits_in_every_catalog(
            "settings-tab-remember-drive-dirs",
            ROW_REMEMBER_DRIVE_DIRS.2,
            ROW_REMEMBER_DRIVE_DIRS.3,
        );
        lc::assert_check_fits_in_every_catalog(
            "settings-display-filter-clear-on-go-up",
            ROW_FILTER_CLEAR_ON_GO_UP.2,
        );
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            ROW_WRAP_CURSOR,
            ROW_SIDE_ARROW_GO_UP,
            ROW_ROOT_BACKSPACE_DRIVES,
            ROW_BLANK_DBLCLICK_GO_UP,
            ROW_REMEMBER_DRIVE_DIRS,
            ROW_FILTER_CLEAR_ON_GO_UP,
        ]);
    }
    use crate::domain::config::{FilterConfig, NavigationConfig};

    /// The rows do not overlap, are stacked from top to bottom in creation order, and fit inside
    /// the panel. The count is matched against `NAVIGATION_IDS`, so this also fails when a control
    /// is added and forgotten in `ROWS`.
    #[test]
    fn the_rows_stack_without_overlapping_inside_the_panel() {
        use crate::presentation::dialogs::settings_dialog::layout::CONTENT_BOTTOM;

        assert_eq!(ROWS.len(), NAVIGATION_IDS.len());
        let mut previous_bottom = 0;
        for (index, &(x, y, width, height)) in ROWS.iter().enumerate() {
            assert_eq!(x, 16, "row {index}: the left edge is aligned");
            assert!(width > 0 && height > 0, "row {index}: the size is 0");
            assert!(
                y >= previous_bottom,
                "row {index}: y={y} overlaps the bottom edge {previous_bottom} of the previous row"
            );
            previous_bottom = y + height;
        }
        assert!(
            previous_bottom <= CONTENT_BOTTOM,
            "the bottom edge {previous_bottom} exceeds the panel height {CONTENT_BOTTOM}"
        );
    }

    /// The control ids do not overlap and do not collide with the bands of other panels (the
    /// 3100s).
    #[test]
    fn the_ids_are_distinct_and_in_this_panels_band() {
        let mut ids = NAVIGATION_IDS.to_vec();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), NAVIGATION_IDS.len(), "ids are duplicated");
        assert!(NAVIGATION_IDS.iter().all(|id| (3100..3200).contains(id)));
    }

    /// The 6 check boxes are in the Tab cycle, and each closes as one control per group.
    #[test]
    fn the_checkboxes_are_reachable_by_tab_and_each_closes_its_group() {
        let host = PanelHost::visible();
        create(host.container(), HFONT::default(), 96, &Config::default())
            .expect("cannot create the navigation panel");

        let first = host.control(ID_CHECK_WRAP_CURSOR);
        assert_eq!(host.next_tab_item(host.start()), first);
        assert_eq!(
            host.next_tab_item(first),
            host.control(ID_CHECK_SIDE_ARROW_GO_UP)
        );
        for id in NAVIGATION_IDS {
            let hwnd = host.control(id);
            assert_eq!(
                host.next_group_item(hwnd),
                hwnd,
                "the group of id={id} extends to its neighbor"
            );
        }
    }

    /// The initial state mirrors the config. By default only "the previous folder when switching
    /// drives" (#1350) is on, and the rest are off. Only the items turned on open checked.
    #[test]
    fn the_panel_opens_with_the_config_state() {
        let state = |config: &Config| {
            let host = PanelHost::visible();
            create(host.container(), HFONT::default(), 96, config)
                .expect("cannot create the panel");
            NAVIGATION_IDS.map(|id| NavigationPanel::is_checked(host.control(id)))
        };
        assert_eq!(
            state(&Config::default()),
            [false, false, false, false, true, false]
        );

        let config = Config {
            navigation: Some(NavigationConfig {
                wrap_cursor: Some(true),
                root_backspace_drives: Some(true),
                remember_drive_dirs: Some(false),
                ..Default::default()
            }),
            filter: Some(FilterConfig {
                clear_on_go_up: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(state(&config), [true, false, true, false, false, true]);
    }

    /// A setting turned back off is written out as `Some(false)`. If the key were removed, the old
    /// `true` would survive. The hand-written keys of the same section (`double_click` /
    /// `remember_*`) are not erased as collateral damage.
    #[test]
    fn turning_everything_off_writes_false_and_keeps_the_other_keys() {
        let mut double_click = BTreeMap::new();
        double_click.insert("Ctrl".to_string(), "open-in-new-tab".to_string());
        let mut config = Config {
            navigation: Some(NavigationConfig {
                wrap_cursor: Some(true),
                side_arrow_go_up: Some(true),
                root_backspace_drives: Some(true),
                blank_double_click_go_up: Some(true),
                double_click: Some(double_click.clone()),
                remember_drive_dirs: Some(false),
                remember_cursor_positions: Some(false),
            }),
            ..Default::default()
        };

        write_navigation(
            &mut config,
            NavigationChecks {
                wrap_cursor: false,
                side_arrow_go_up: false,
                root_backspace_drives: false,
                blank_dblclick_go_up: false,
            },
        );

        let nav = config.navigation.as_ref().expect("[navigation] remains");
        assert_eq!(nav.wrap_cursor, Some(false));
        assert_eq!(nav.side_arrow_go_up, Some(false));
        assert_eq!(nav.root_backspace_drives, Some(false));
        assert_eq!(nav.blank_double_click_go_up, Some(false));
        assert!(!config.wrap_cursor());
        assert!(!config.side_arrow_goes_up());
        assert!(!config.root_backspace_opens_drives());
        assert!(!config.blank_double_click_goes_up());
        assert_eq!(nav.double_click, Some(double_click));
        assert_eq!(nav.remember_drive_dirs, Some(false));
        assert_eq!(nav.remember_cursor_positions, Some(false));
    }

    /// Even for an old config without `[navigation]`, turning an item on creates the section along
    /// with it, and each item takes effect independently.
    #[test]
    fn turning_items_on_creates_the_section_and_each_is_independent() {
        let mut config = Config::default();
        write_navigation(
            &mut config,
            NavigationChecks {
                wrap_cursor: false,
                side_arrow_go_up: true,
                root_backspace_drives: false,
                blank_dblclick_go_up: true,
            },
        );
        assert!(!config.wrap_cursor());
        assert!(config.side_arrow_goes_up());
        assert!(!config.root_backspace_opens_drives());
        assert!(config.blank_double_click_goes_up());
    }

    /// #1350: A setting turned back off is written out as `Some(false)`. If the key were removed,
    /// the old `true` would survive and the drive memory would keep working even though the setting
    /// was turned off.
    #[test]
    fn turning_the_remember_drive_dirs_off_writes_false_instead_of_dropping_the_key() {
        let mut config = Config {
            navigation: Some(NavigationConfig {
                remember_drive_dirs: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };

        write_remember_drive_dirs(&mut config, false);

        assert_eq!(
            config
                .navigation
                .as_ref()
                .expect("[navigation] remains")
                .remember_drive_dirs,
            Some(false)
        );
        assert!(!config.remember_drive_dirs());
    }

    /// #1350: Even for an old config without a `[navigation]` section, turning it on creates the
    /// section along with it.
    #[test]
    fn turning_the_remember_drive_dirs_on_creates_the_section() {
        let mut config = Config::default();

        write_remember_drive_dirs(&mut config, true);

        assert!(config.remember_drive_dirs());
    }

    /// #1442: A setting turned back off is written out as `Some(false)`. If the key were removed,
    /// the old `true` would survive and "Up" would stay a two-step operation even though the
    /// setting was turned off.
    #[test]
    fn turning_the_filter_clear_off_writes_false_instead_of_dropping_the_key() {
        let mut config = Config {
            filter: Some(FilterConfig {
                clear_on_go_up: Some(true),
                hide_patterns: None,
                held_scopes_operations: None,
            }),
            ..Default::default()
        };

        write_filter_clear_on_go_up(&mut config, false);

        assert_eq!(
            config
                .filter
                .as_ref()
                .expect("[filter] remains")
                .clear_on_go_up,
            Some(false)
        );
        assert!(!config.filter_clear_on_go_up());
    }

    /// #1442: Even for an old config without a `[filter]` section, turning it on creates the
    /// section along with it.
    #[test]
    fn turning_the_filter_clear_on_creates_the_section() {
        let mut config = Config::default();

        write_filter_clear_on_go_up(&mut config, true);

        assert!(config.filter_clear_on_go_up());
    }
}
