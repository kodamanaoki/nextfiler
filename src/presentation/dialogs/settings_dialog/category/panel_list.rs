//! The "View > File list" panel (#2589). Switches how the file list is shown and the defaults of
//! sorting and columns.
//!
//! The five that were in the "View" panel (`panel_display.rs`) until #2589 (dimming of the inactive
//! pane #1429, alternating row color #1430, natural order sort #1357, always auto-fitting all
//! columns #1829, automatic hiding of columns #1422). The config keys are unchanged.

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// The id values were carried over from the "View" panel (the vacant numbers are not renumbered).
pub const ID_CHECK_DIM_INACTIVE_PANE: i32 = 405;
pub const ID_CHECK_NATURAL_SORT: i32 = 406;
pub const ID_CHECK_ALTERNATING_ROWS: i32 = 412;
pub const ID_CHECK_AUTO_FIT_COLUMNS: i32 = 413;
pub const ID_CHECK_AUTO_HIDE_COLUMNS: i32 = 414;

// The rectangles of the rows (at 96 dpi, `(x, y, width, height)`). **`create` and `reposition`
// look only at this table** (if the coordinates were written in both, whoever added a row would
// fix only one of them and the panel would break on a DPI change; #1505).
const ROW_DIM_INACTIVE_PANE: (i32, i32, i32, i32) = (CONTENT_X, 12, CONTENT_W, 24);
const ROW_ALTERNATING_ROWS: (i32, i32, i32, i32) = (CONTENT_X, 44, CONTENT_W, 24);
const ROW_NATURAL_SORT: (i32, i32, i32, i32) = (CONTENT_X, 76, CONTENT_W, 24);
const ROW_AUTO_FIT_COLUMNS: (i32, i32, i32, i32) = (CONTENT_X, 108, CONTENT_W, 24);
// Whether to automatically hide columns, starting from those of low priority, when the width is not
// enough (#1422). Right after auto-fit.
// Two rows high: the German text wraps.
const ROW_AUTO_HIDE_COLUMNS: (i32, i32, i32, i32) = (CONTENT_X, 140, CONTENT_W, 44);

/// The rectangles of the rows in creation order. `reposition` pairs it with
/// [`ListPanel::controls_in_row_order`] as an **array of the same length**, so adding to only one
/// of them does not compile.
///
/// The count is also matched against `LIST_IDS`
/// (`the_rows_stack_without_overlapping_inside_the_panel`).
const ROWS: [(i32, i32, i32, i32); 5] = [
    ROW_DIM_INACTIVE_PANE,
    ROW_ALTERNATING_ROWS,
    ROW_NATURAL_SORT,
    ROW_AUTO_FIT_COLUMNS,
    ROW_AUTO_HIDE_COLUMNS,
];

const BS_AUTOCHECKBOX: u32 = 0x0003;
// A check box that may wrap: `BS_MULTILINE` lets the text take a second line, and `BS_TOP` keeps
// the first line at the top of the rectangle, so every check box starts at the same place.
const BS_MULTILINE: u32 = 0x2000;
const BS_TOP: u32 = 0x0400;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// The targets for applying the font. Labels are included (otherwise the dialog's font is not
/// applied and they stay in the system default look).
const LIST_IDS: [i32; ROWS.len()] = [
    ID_CHECK_DIM_INACTIVE_PANE,
    ID_CHECK_ALTERNATING_ROWS,
    ID_CHECK_NATURAL_SORT,
    ID_CHECK_AUTO_FIT_COLUMNS,
    ID_CHECK_AUTO_HIDE_COLUMNS,
];

/// The panel of the File list category. Holds the check boxes for dimming the inactive pane,
/// alternating row color, natural order sort, always auto-fitting all columns, and automatically
/// hiding columns.
pub struct ListPanel {
    container: HWND,
    dim_inactive_pane: HWND,
    alternating_rows: HWND,
    natural_sort: HWND,
    auto_fit_columns: HWND,
    auto_hide_columns: HWND,
}

/// Creates the controls of the File list panel.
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

    // The creation order is the Tab order as it is (the main loop has no `IsDialogMessage`, and the
    // order is the z order).
    let make = |text: String, row: (i32, i32, i32, i32), id: i32, on: bool| {
        let hwnd = ControlBuilder::new(parent, dpi)
            .class(w!("BUTTON"))
            .text(&text)
            .style(check_style)
            .rect(row.0, row.1, row.2, row.3)
            .id(id)
            .build()?;
        let check = if on { BST_CHECKED } else { BST_UNCHECKED };
        unsafe {
            SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(check)), Some(LPARAM(0)));
        }
        anyhow::Ok(hwnd)
    };

    // Dimming of the inactive pane (#1429). The fine opacity is `[panes] inactive_opacity` in
    // `config.toml` (default 80%), and here only ON/OFF is shown.
    // The default is off. An old config without a `[panes]` section also opens unchecked.
    let dim_inactive_pane = make(
        crate::fl!("settings-display-dim-inactive-pane"),
        ROW_DIM_INACTIVE_PANE,
        ID_CHECK_DIM_INACTIVE_PANE,
        config
            .panes
            .as_ref()
            .and_then(|p| p.dim_inactive)
            .unwrap_or(false),
    )?;
    // Alternating row color (#1430). The color of the stripes is derived from the background of the
    // theme and can be overridden with `[theme] alternating_row_light` / `_dark` in `config.toml`.
    // Here only ON/OFF is shown. The default is off. An old config without a `[theme]` section also
    // opens unchecked.
    let alternating_rows = make(
        crate::fl!("settings-display-alternating-rows"),
        ROW_ALTERNATING_ROWS,
        ID_CHECK_ALTERNATING_ROWS,
        config.theme.as_ref().is_some_and(|t| t.alternating_rows),
    )?;
    // Natural order sort (#1357).
    let natural_sort = make(
        crate::fl!("settings-display-natural-sort"),
        ROW_NATURAL_SORT,
        ID_CHECK_NATURAL_SORT,
        config.natural_sort_enabled(),
    )?;
    // Always fit all columns to their contents (always auto-fit, #1829). The default is off. An old
    // config without a `[columns]` section also opens unchecked.
    let auto_fit_columns = make(
        crate::fl!("settings-display-auto-fit-columns"),
        ROW_AUTO_FIT_COLUMNS,
        ID_CHECK_AUTO_FIT_COLUMNS,
        config.auto_fit_columns_enabled(),
    )?;
    // Automatically hide columns, starting from those of low priority, when the width is not
    // enough (#1422). The default is on. An old config without a `[columns]` section also opens
    // checked.
    let auto_hide_columns = make(
        crate::fl!("settings-display-auto-hide-columns"),
        ROW_AUTO_HIDE_COLUMNS,
        ID_CHECK_AUTO_HIDE_COLUMNS,
        config.auto_hide_columns_enabled(),
    )?;

    DialogHelper::apply_font_to_controls(parent, &LIST_IDS, h_font);

    Ok(Box::new(ListPanel {
        container: parent,
        dim_inactive_pane,
        alternating_rows,
        natural_sort,
        auto_fit_columns,
        auto_hide_columns,
    }))
}

impl ListPanel {
    /// The controls in creation order, in 1:1 correspondence with `ROWS`.
    ///
    /// The length is fixed to be the same as `ROWS`, so adding a row and fixing only one of them
    /// does not compile (with a `zip`, the tail would silently be dropped).
    fn controls_in_row_order(&self) -> [HWND; ROWS.len()] {
        [
            self.dim_inactive_pane,
            self.alternating_rows,
            self.natural_sort,
            self.auto_fit_columns,
            self.auto_hide_columns,
        ]
    }

    fn is_checked(hwnd: HWND) -> bool {
        let r =
            unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
        r == BST_CHECKED
    }
}

impl SettingsPanel for ListPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        write_dim_inactive(config, Self::is_checked(self.dim_inactive_pane));
        write_alternating_rows(config, Self::is_checked(self.alternating_rows));
        // The default (ON) side is also written out explicitly. `natural_sort_enabled()` reads
        // unset as ON, so if it were not written, turning it OFF would go back to ON at the next
        // launch (#1357).
        config.sort.get_or_insert_with(Default::default).natural =
            Some(Self::is_checked(self.natural_sort));
        write_auto_fit_columns(config, Self::is_checked(self.auto_fit_columns));
        write_auto_hide_columns(config, Self::is_checked(self.auto_hide_columns));
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
        unsafe {
            // The coordinates come from the same table as `create` (`ROWS`). If the numbers were
            // copied here, whoever added a row would fix only one of them and the panel would
            // break on a DPI change (a review finding of #1505).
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
        DialogHelper::apply_font_to_controls(self.container, &LIST_IDS, font);
    }
}

/// Writes the check state of dimming the inactive pane (#1429) to the config.
///
/// **The default side (off) is also written explicitly.** If it were not, `dim_inactive = true`
/// would remain after turning it on once and then back (the same reason as the initial display of
/// a new tab, #1261). A hand-written `inactive_opacity` is carried along by handling the `[panes]`
/// section, so it is not erased as collateral.
///
/// It is split out of `write_to_config` in order to pin this rule without creating controls.
fn write_dim_inactive(config: &mut Config, checked: bool) {
    config
        .panes
        .get_or_insert_with(Default::default)
        .dim_inactive = Some(checked);
}

/// Writes the check state of always auto-fit (#1829) to the config.
///
/// As with dimming (#1429), **the default side (off) is also written explicitly**. If it were not,
/// `auto_fit = true` would remain after turning it on once and then back, and the columns would
/// keep being fitted even though it was turned off in the settings.
///
/// It is split out of `write_to_config` in order to pin this rule without creating controls.
fn write_auto_fit_columns(config: &mut Config, checked: bool) {
    config.columns.get_or_insert_with(Default::default).auto_fit = Some(checked);
}

/// Writes the check state of automatic hiding of columns (#1422) to the config.
///
/// As with always auto-fit (#1829), **the default side (on) is also written explicitly**.
/// `auto_hide_columns_enabled()` reads unset as on, so erasing the key would make turning it off
/// go back to on at the next launch.
///
/// It is split out of `write_to_config` in order to pin this rule without creating controls.
fn write_auto_hide_columns(config: &mut Config, checked: bool) {
    config
        .columns
        .get_or_insert_with(Default::default)
        .auto_hide = Some(checked);
}

/// Writes the check state of alternating row color (#1430) to the config.
///
/// [`ThemeConfig::alternating_rows`] is a plain `bool`, not an `Option<bool>`, so `false` is
/// **always written out** — the hole "going back to off erases the key and the old `true`
/// survives" (which #1429 avoids by explicitly writing `Some(false)`) cannot occur on the type
/// side.
///
/// In a config that already has `[theme]`, **the other keys of that section are not taken as
/// collateral**. `[theme]` is the only section written by **three** panels — the Theme panel (mode
/// and drawing effects), the Font panel (`font_family` / `font_size`) and this File list panel
/// (alternating row color) — and all three do clone-modify-write.
///
/// [`ThemeConfig::alternating_rows`]: crate::domain::config::ThemeConfig::alternating_rows
fn write_alternating_rows(config: &mut Config, checked: bool) {
    config
        .theme
        .get_or_insert_with(Default::default)
        .alternating_rows = checked;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_check_fits_in_every_catalog(
            "settings-display-dim-inactive-pane",
            ROW_DIM_INACTIVE_PANE.2,
        );
        lc::assert_check_fits_in_every_catalog(
            "settings-display-alternating-rows",
            ROW_ALTERNATING_ROWS.2,
        );
        lc::assert_check_fits_in_every_catalog("settings-display-natural-sort", ROW_NATURAL_SORT.2);
        lc::assert_check_fits_in_every_catalog(
            "settings-display-auto-fit-columns",
            ROW_AUTO_FIT_COLUMNS.2,
        );
        lc::assert_wrapping_check_fits_in_every_catalog(
            "settings-display-auto-hide-columns",
            ROW_AUTO_HIDE_COLUMNS.2,
            ROW_AUTO_HIDE_COLUMNS.3,
        );
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            ROW_DIM_INACTIVE_PANE,
            ROW_ALTERNATING_ROWS,
            ROW_NATURAL_SORT,
            ROW_AUTO_FIT_COLUMNS,
            ROW_AUTO_HIDE_COLUMNS,
        ]);
    }
    use crate::domain::config::{ColumnsConfig, PaneConfig, ThemeConfig};

    /// The rows do not overlap, are stacked from top to bottom in creation order, and fit inside
    /// the panel (#1505).
    ///
    /// The creation order is the Tab order as it is (the main loop has no `IsDialogMessage`, and
    /// the order is the z order), so **unless y increases monotonically, Tab jumps up and down the
    /// screen**. The count is matched against `LIST_IDS`, so it also fails if a control is added
    /// and forgotten in `ROWS`.
    #[test]
    fn the_rows_stack_without_overlapping_inside_the_panel() {
        use crate::presentation::dialogs::settings_dialog::layout::CONTENT_BOTTOM;

        assert_eq!(
            ROWS.len(),
            LIST_IDS.len(),
            "the row table and the font targets disagree (a control was added to only one)"
        );

        let mut previous_bottom = 0;
        for (index, &(x, y, width, height)) in ROWS.iter().enumerate() {
            assert_eq!(x, 16, "row {index}: left edges are aligned");
            assert!(width > 0 && height > 0, "row {index}: size is 0");
            assert!(
                y >= previous_bottom,
                "row {index}: y={y} overlaps the bottom edge {previous_bottom} of the previous row \
                 (creation order = Tab order, so when inserting, move the rest down)"
            );
            previous_bottom = y + height;
        }
        assert!(
            previous_bottom <= CONTENT_BOTTOM,
            "the bottom edge {previous_bottom} exceeds the panel height {CONTENT_BOTTOM}"
        );
    }

    /// The controls inside the panel join the Tab cycle, and each check box closes its group
    /// (#1681).
    ///
    /// What it measures is the same two functions that `IsDialogMessageW` uses to decide where Tab
    /// and the arrow keys go. The panel is inside a container (`WS_EX_CONTROLPARENT`), so it also
    /// confirms that **the group determination works through the container**.
    #[test]
    fn the_checkboxes_are_reachable_by_tab_and_each_closes_its_group() {
        let host = PanelHost::visible();
        create(host.container(), HFONT::default(), 96, &Config::default())
            .expect("cannot create the file list panel");

        let first = host.control(ID_CHECK_DIM_INACTIVE_PANE);
        assert_eq!(
            host.next_tab_item(host.start()),
            first,
            "Tab does not reach the check box at the top of the panel"
        );
        assert_eq!(
            host.next_tab_item(first),
            host.control(ID_CHECK_ALTERNATING_ROWS),
            "Tab does not advance to the next check box"
        );

        // One control, one group. **A STATIC also becomes a member of a group**
        // (`GetNextDlgGroupItem` does not look at `WS_TABSTOP`), so unless it is closed, the arrow
        // key lands on the neighbor (#1697).
        for id in LIST_IDS {
            let hwnd = host.control(id);
            assert_eq!(
                host.next_group_item(hwnd),
                hwnd,
                "the group of the check box id={id} extends to the neighbor"
            );
        }
    }

    /// #1429: A setting turned back off is written out as `Some(false)`. If the key were erased,
    /// the old `true` would survive and the dimming would continue even though it was turned off in
    /// the settings.
    #[test]
    fn turning_the_dim_off_writes_false_instead_of_dropping_the_key() {
        let mut config = Config {
            panes: Some(PaneConfig {
                dim_inactive: Some(true),
                inactive_opacity: Some(70),
            }),
            ..Default::default()
        };

        write_dim_inactive(&mut config, false);

        let panes = config.panes.as_ref().expect("[panes] remains");
        assert_eq!(panes.dim_inactive, Some(false));
        assert_eq!(
            panes.inactive_opacity,
            Some(70),
            "the hand-written opacity is not erased as collateral"
        );
        assert_eq!(config.inactive_pane_dim_alpha(), 0);
    }

    /// #1429: Even in an old config without a `[panes]` section, turning it on creates the whole
    /// section.
    #[test]
    fn turning_the_dim_on_creates_the_section() {
        let mut config = Config::default();

        write_dim_inactive(&mut config, true);

        assert_eq!(
            config.panes.as_ref().and_then(|p| p.dim_inactive),
            Some(true)
        );
        assert_eq!(
            config.inactive_pane_dim_alpha(),
            51,
            "the opacity is resolved with the default 80%"
        );
    }

    /// #1430: Turning it back off does not take the other keys of `[theme]` as collateral.
    ///
    /// `[theme]` is the only section **written by several panels**, the Theme panel (mode, font and
    /// drawing effects) and the File list panel (alternating row color). If one of them replaced
    /// the whole section, the settings of the other would vanish on every OK.
    #[test]
    fn toggling_the_stripe_leaves_the_rest_of_the_theme_section_alone() {
        let mut config = Config {
            theme: Some(ThemeConfig {
                mode: "dark".into(),
                font_family: Some("Meiryo UI".into()),
                font_size: Some(11),
                backdrop: "off".into(),
                animations: "off".into(),
                alternating_rows: true,
                alternating_row_light: Some("#123456".into()),
                alternating_row_dark: Some("#654321".into()),
            }),
            ..Default::default()
        };

        write_alternating_rows(&mut config, false);

        let theme = config.theme.as_ref().expect("[theme] remains");
        assert!(!theme.alternating_rows, "off was not written");
        assert_eq!(theme.mode, "dark");
        assert_eq!(theme.font_family.as_deref(), Some("Meiryo UI"));
        assert_eq!(theme.font_size, Some(11));
        assert_eq!(theme.backdrop, "off");
        assert_eq!(theme.animations, "off");
        assert_eq!(
            theme.alternating_row_light.as_deref(),
            Some("#123456"),
            "the hand-written color is not erased as collateral (it takes effect when turned back on)"
        );
        assert_eq!(theme.alternating_row_dark.as_deref(), Some("#654321"));
    }

    /// #1430: Even in an old config without a `[theme]` section, turning it on creates the whole
    /// section.
    #[test]
    fn turning_the_stripe_on_creates_the_theme_section() {
        let mut config = Config::default();

        write_alternating_rows(&mut config, true);

        assert!(
            config.theme.as_ref().is_some_and(|t| t.alternating_rows),
            "[theme] was not created and turned on"
        );
    }

    /// #1829: Even in an old config without a `[columns]` section, turning it on creates the whole
    /// section.
    #[test]
    fn turning_the_auto_fit_on_creates_the_section() {
        let mut config = Config::default();

        write_auto_fit_columns(&mut config, true);

        assert!(config.auto_fit_columns_enabled());
    }

    /// #1829: A setting turned back off is written out as `Some(false)`. If the key were erased,
    /// the old `true` would survive and the columns would keep being fitted even though it was
    /// turned off in the settings (the same form as #1429/#1442/#1506).
    #[test]
    fn turning_the_auto_fit_off_writes_false_instead_of_dropping_the_key() {
        let mut config = Config {
            columns: Some(ColumnsConfig {
                auto_fit: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };

        write_auto_fit_columns(&mut config, false);

        assert_eq!(
            config.columns.as_ref().expect("[columns] remains").auto_fit,
            Some(false)
        );
        assert!(!config.auto_fit_columns_enabled());
    }

    /// #1422: Even in an old config without a `[columns]` section, turning it off creates the whole
    /// section, and the value returned to the default (on) side also remains explicitly as
    /// `Some(true)` (the key is not erased).
    #[test]
    fn the_auto_hide_writes_both_values_explicitly() {
        let mut config = Config::default();

        write_auto_hide_columns(&mut config, false);
        assert_eq!(
            config
                .columns
                .as_ref()
                .expect("[columns] is created")
                .auto_hide,
            Some(false)
        );
        assert!(!config.auto_hide_columns_enabled());

        write_auto_hide_columns(&mut config, true);
        assert_eq!(
            config.columns.as_ref().expect("[columns] stays").auto_hide,
            Some(true)
        );
        assert!(config.auto_hide_columns_enabled());
    }
}
