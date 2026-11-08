//! The "View > Layout" panel (#2589). It switches the display of the parts shown in the window
//! (panes, tree, toolbar, status bar, folder bar).
//!
//! To the four that were in the "View" panel (`panel_display.rs`) until #2589 (dual pane, tree,
//! toolbar, status bar), it adds the folder bar (#1431) that was in the Bookmarks panel. All are
//! keys of the `[window]` section, and the config keys are unchanged. They write the same values
//! as the View menu's toggles.
//!
//! It also holds the visibility of each folder-tree section (#2999, `window.hidden_tree_sections`).

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::{CONTENT_X, scale_to_dpi as s};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// The 400s were taken over from the "View" panel along with the id values (the vacant numbers are
// not renumbered). The folder bar does not reuse the Bookmarks panel's 708 and was taken from this
// panel's 3600s.
pub const ID_CHECK_DUAL_PANE: i32 = 400;
pub const ID_CHECK_TREE_VIEW: i32 = 401;
pub const ID_CHECK_TOOLBAR: i32 = 410;
pub const ID_CHECK_STATUS_BAR: i32 = 411;
pub const ID_CHECK_FOLDER_BAR: i32 = 3600;

// The row rectangles (96dpi-based, `(x, y, width, height)`). **`create` and `reposition` look only
// at this table** (if the coordinates were written in both, whoever adds a row would fix only one
// of them and the panel would break on a DPI change; #1505).
const ROW_DUAL_PANE: (i32, i32, i32, i32) = (CONTENT_X, 12, 300, 24);
const ROW_TREE_VIEW: (i32, i32, i32, i32) = (CONTENT_X, 44, 300, 24);
const ROW_TOOLBAR: (i32, i32, i32, i32) = (CONTENT_X, 76, 300, 24);
const ROW_STATUS_BAR: (i32, i32, i32, i32) = (CONTENT_X, 108, 300, 24);
const ROW_FOLDER_BAR: (i32, i32, i32, i32) = (CONTENT_X, 140, 300, 24);

/// The row rectangles in creation order. `reposition` pairs them with
/// [`LayoutPanel::controls_in_row_order`] as an **array of the same length**, so growing only one
/// of them does not compile.
///
/// The count is also checked against `LAYOUT_IDS`
/// (`the_rows_stack_without_overlapping_inside_the_panel`).
const ROWS: [(i32, i32, i32, i32); 5] = [
    ROW_DUAL_PANE,
    ROW_TREE_VIEW,
    ROW_TOOLBAR,
    ROW_STATUS_BAR,
    ROW_FOLDER_BAR,
];

/// The heading of the folder-tree section check boxes (#2999).
pub const ID_LABEL_TREE_SECTIONS: i32 = 3601;
/// The first id of the section check boxes. The i-th entry of `section_specs()` has
/// `ID_CHECK_TREE_SECTION_BASE + i`.
pub const ID_CHECK_TREE_SECTION_BASE: i32 = 3602;

const ROW_TREE_SECTIONS_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 180, 420, 20);

/// The rectangle of the i-th section check box (two columns, filled left then right per row).
/// **`create` and `reposition` both read this** (see the comment above `ROWS`).
const fn section_row(i: usize) -> (i32, i32, i32, i32) {
    let x = if i.is_multiple_of(2) {
        CONTENT_X + 16
    } else {
        CONTENT_X + 216
    };
    (x, 204 + 32 * (i / 2) as i32, 190, 24)
}

const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// The targets of font application. Labels are included too (if they were not, the dialog's font
/// would not be applied and they would keep the system default look).
const LAYOUT_IDS: [i32; ROWS.len()] = [
    ID_CHECK_DUAL_PANE,
    ID_CHECK_TREE_VIEW,
    ID_CHECK_TOOLBAR,
    ID_CHECK_STATUS_BAR,
    ID_CHECK_FOLDER_BAR,
];

/// The panel of the Layout category. It holds the check boxes for showing the dual pane / tree /
/// toolbar / status bar / folder bar.
pub struct LayoutPanel {
    container: HWND,
    dual_pane: HWND,
    tree_view: HWND,
    toolbar: HWND,
    status_bar: HWND,
    folder_bar: HWND,
    tree_sections_label: HWND,
    /// `(root_path, check box)` in `section_specs()` order. Checked = shown.
    tree_sections: Vec<(&'static str, HWND)>,
    /// Entries of the original `hidden_tree_sections` that are not a section root of this build.
    /// Kept so that a hand-written or future entry is not erased on OK.
    unknown_hidden: Vec<String>,
}

/// Creates the controls of the Layout panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let check_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX);

    // The creation order is the Tab order as it is (the main loop has no `IsDialogMessage`, and the
    // order is the z-order). The defaults are filled from `WindowConfig::default`, so an old config
    // without the field follows it too.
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

    let dual_pane = make(
        crate::fl!("settings-display-dual-pane"),
        ROW_DUAL_PANE,
        ID_CHECK_DUAL_PANE,
        config.window.is_dual_pane,
    )?;
    let tree_view = make(
        crate::fl!("settings-display-tree-view"),
        ROW_TREE_VIEW,
        ID_CHECK_TREE_VIEW,
        config.window.show_tree_view,
    )?;
    // Showing the toolbar / status bar (#1505). It writes the same value as the View menu's toggle.
    let toolbar = make(
        crate::fl!("settings-display-toolbar"),
        ROW_TOOLBAR,
        ID_CHECK_TOOLBAR,
        config.window.show_toolbar,
    )?;
    let status_bar = make(
        crate::fl!("settings-display-status-bar"),
        ROW_STATUS_BAR,
        ID_CHECK_STATUS_BAR,
        config.window.show_status_bar,
    )?;
    // The folder bar (#1431). It was in the Bookmarks panel until #2589.
    let folder_bar = make(
        crate::fl!("settings-bookmark-show-folder-bar"),
        ROW_FOLDER_BAR,
        ID_CHECK_FOLDER_BAR,
        config.window.show_folder_bar,
    )?;

    let tree_sections_label = ControlBuilder::new(parent, dpi)
        .class(w!("STATIC"))
        .text(&crate::fl!("settings-display-tree-sections"))
        .style(WS_CHILD | WS_VISIBLE)
        .rect(
            ROW_TREE_SECTIONS_LABEL.0,
            ROW_TREE_SECTIONS_LABEL.1,
            ROW_TREE_SECTIONS_LABEL.2,
            ROW_TREE_SECTIONS_LABEL.3,
        )
        .id(ID_LABEL_TREE_SECTIONS)
        .build()?;

    let specs = crate::application::navigator::section_specs();
    let mut tree_sections = Vec::with_capacity(specs.len());
    for (i, spec) in specs.iter().enumerate() {
        let hwnd = make(
            (spec.display_name)(),
            section_row(i),
            ID_CHECK_TREE_SECTION_BASE + i as i32,
            !config.window.is_tree_section_hidden(spec.root_path),
        )?;
        tree_sections.push((spec.root_path, hwnd));
    }
    let unknown_hidden = config
        .window
        .hidden_tree_sections
        .iter()
        .flatten()
        .filter(|entry| !specs.iter().any(|spec| spec.root_path == entry.as_str()))
        .cloned()
        .collect();

    DialogHelper::apply_font_to_controls(parent, &LAYOUT_IDS, h_font);
    DialogHelper::apply_font_to_controls(parent, &tree_section_ids(tree_sections.len()), h_font);

    Ok(Box::new(LayoutPanel {
        container: parent,
        dual_pane,
        tree_view,
        toolbar,
        status_bar,
        folder_bar,
        tree_sections_label,
        tree_sections,
        unknown_hidden,
    }))
}

/// The ids of the section heading and check boxes (the font targets besides `LAYOUT_IDS`).
fn tree_section_ids(count: usize) -> Vec<i32> {
    std::iter::once(ID_LABEL_TREE_SECTIONS)
        .chain((0..count).map(|i| ID_CHECK_TREE_SECTION_BASE + i as i32))
        .collect()
}

impl LayoutPanel {
    /// The controls in creation order, corresponding 1:1 to `ROWS`.
    ///
    /// The length is fixed to be the same as `ROWS`, so adding a row and fixing only one of them
    /// does not compile (if built with `zip`, the tail would be silently dropped).
    fn controls_in_row_order(&self) -> [HWND; ROWS.len()] {
        [
            self.dual_pane,
            self.tree_view,
            self.toolbar,
            self.status_bar,
            self.folder_bar,
        ]
    }

    fn is_checked(hwnd: HWND) -> bool {
        let r =
            unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
        r == BST_CHECKED
    }
}

impl SettingsPanel for LayoutPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        config.window.is_dual_pane = Self::is_checked(self.dual_pane);
        config.window.show_tree_view = Self::is_checked(self.tree_view);
        config.window.show_toolbar = Self::is_checked(self.toolbar);
        config.window.show_status_bar = Self::is_checked(self.status_bar);
        // The initial value is the config on disk. The View menu's toggle (`IDM_VIEW_FOLDER_BAR`)
        // saves the config on the spot, so writing unconditionally here does not revert the
        // window's current display state to an old value.
        config.window.show_folder_bar = Self::is_checked(self.folder_bar);

        // Unchecked = hidden. Unknown entries come first and are kept as they were. An empty list
        // is written as `None` so that the default config stays without the key in the TOML.
        let mut hidden = self.unknown_hidden.clone();
        hidden.extend(
            self.tree_sections
                .iter()
                .filter(|(_, hwnd)| !Self::is_checked(*hwnd))
                .map(|(root, _)| root.to_string()),
        );
        config.window.hidden_tree_sections = if hidden.is_empty() {
            None
        } else {
            Some(hidden)
        };
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
        unsafe {
            // The coordinates are taken from the same table as `create` (`ROWS`). If the numbers
            // were copied here, whoever adds a row would fix only one of them and the panel would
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
            let r = ROW_TREE_SECTIONS_LABEL;
            let _ = SetWindowPos(
                self.tree_sections_label,
                None,
                s(r.0, dpi),
                s(r.1, dpi),
                s(r.2, dpi),
                s(r.3, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            for (i, (_, hwnd)) in self.tree_sections.iter().enumerate() {
                let r = section_row(i);
                let _ = SetWindowPos(
                    *hwnd,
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
        DialogHelper::apply_font_to_controls(self.container, &LAYOUT_IDS, font);
        DialogHelper::apply_font_to_controls(
            self.container,
            &tree_section_ids(self.tree_sections.len()),
            font,
        );
    }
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

        lc::assert_check_fits_in_every_catalog("settings-display-dual-pane", ROW_DUAL_PANE.2);
        lc::assert_check_fits_in_every_catalog("settings-display-tree-view", ROW_TREE_VIEW.2);
        lc::assert_check_fits_in_every_catalog("settings-display-toolbar", ROW_TOOLBAR.2);
        lc::assert_check_fits_in_every_catalog("settings-display-status-bar", ROW_STATUS_BAR.2);
        lc::assert_check_fits_in_every_catalog(
            "settings-bookmark-show-folder-bar",
            ROW_FOLDER_BAR.2,
        );

        lc::assert_label_fits_in_every_catalog(
            "settings-display-tree-sections",
            ROW_TREE_SECTIONS_LABEL.2,
            ROW_TREE_SECTIONS_LABEL.3,
        );
        // The display names of `section_specs()`, in order. The count is asserted so that a new
        // section forces this list (and the column width) to be looked at.
        const SECTION_KEYS: [&str; 8] = [
            "tree-home",
            "tree-section-pinned",
            "tree-section-tags",
            "tree-section-drives",
            "tree-section-cloud",
            "tree-section-synced",
            "tree-section-wsl",
            "tree-section-devices",
        ];
        assert_eq!(
            crate::application::navigator::section_specs().len(),
            SECTION_KEYS.len(),
            "a section was added or removed: update SECTION_KEYS"
        );
        for (i, key) in SECTION_KEYS.iter().enumerate() {
            lc::assert_check_fits_in_every_catalog(key, section_row(i).2);
        }
    }

    /// The rows do not overlap, are stacked from top to bottom in creation order, and fit inside
    /// the panel (#1505).
    ///
    /// The creation order is the Tab order as it is (the main loop has no `IsDialogMessage`, and
    /// the order is the z-order), so **unless y increases monotonically, Tab jumps up and down the
    /// screen**. The count is checked against `LAYOUT_IDS`, so it also fails when a control is
    /// added but forgotten in `ROWS`.
    #[test]
    fn the_rows_stack_without_overlapping_inside_the_panel() {
        use crate::presentation::dialogs::settings_dialog::layout::CONTENT_BOTTOM;

        assert_eq!(
            ROWS.len(),
            LAYOUT_IDS.len(),
            "the row table and the font targets disagree (a control was added but left out of one)"
        );

        let mut previous_bottom = 0;
        for (index, &(x, y, width, height)) in ROWS.iter().enumerate() {
            assert_eq!(x, 16, "row {index}: the left edge must be aligned");
            assert!(width > 0 && height > 0, "row {index}: the size is 0");
            assert!(
                y >= previous_bottom,
                "row {index}: y={y} overlaps the bottom edge {previous_bottom} of the previous row \
                 (creation order = Tab order, so when inserting, move the following ones down)"
            );
            previous_bottom = y + height;
        }
        assert!(
            previous_bottom <= CONTENT_BOTTOM,
            "the bottom edge {previous_bottom} exceeds the panel height {CONTENT_BOTTOM}"
        );
    }

    /// The section heading and the 8 section rows sit below the five rows, overlap nothing, and
    /// fit inside the panel (#2999).
    #[test]
    fn the_tree_section_rows_do_not_overlap_anything() {
        use crate::presentation::dialogs::settings_dialog::layout::{
            CONTENT_BOTTOM, CONTENT_RIGHT,
        };

        let count = crate::application::navigator::section_specs().len();
        let mut rects: Vec<(i32, i32, i32, i32)> = ROWS.to_vec();
        rects.push(ROW_TREE_SECTIONS_LABEL);
        rects.extend((0..count).map(section_row));
        for (a, ra) in rects.iter().enumerate() {
            assert!(ra.2 > 0 && ra.3 > 0, "rect {a}: the size is 0");
            assert!(
                ra.1 + ra.3 <= CONTENT_BOTTOM,
                "rect {a} exceeds the panel height"
            );
            assert!(
                ra.0 + ra.2 <= CONTENT_RIGHT,
                "rect {a} {ra:?} exceeds the panel's right edge"
            );
            for (b, rb) in rects.iter().enumerate().skip(a + 1) {
                let apart = ra.0 + ra.2 <= rb.0
                    || rb.0 + rb.2 <= ra.0
                    || ra.1 + ra.3 <= rb.1
                    || rb.1 + rb.3 <= ra.1;
                assert!(apart, "rect {a} {ra:?} overlaps rect {b} {rb:?}");
            }
        }
    }

    #[test]
    fn unchecking_a_section_writes_it_hidden_and_keeps_unknown_entries() {
        let host = PanelHost::visible();
        let mut config = Config::default();
        config.window.hidden_tree_sections = Some(vec!["nosuch://".to_string()]);
        let panel = create(host.container(), HFONT::default(), 96, &config)
            .expect("cannot create the layout panel");

        let specs = crate::application::navigator::section_specs();
        let wsl = specs
            .iter()
            .position(|s| s.root_path == "wsl://")
            .expect("no wsl section");
        let hwnd = host.control(ID_CHECK_TREE_SECTION_BASE + wsl as i32);
        unsafe {
            SendMessageW(
                hwnd,
                BM_SETCHECK,
                Some(WPARAM(BST_UNCHECKED)),
                Some(LPARAM(0)),
            );
        }

        let mut written = Config::default();
        panel.write_to_config(&mut written);
        assert_eq!(
            written.window.hidden_tree_sections,
            Some(vec!["nosuch://".to_string(), "wsl://".to_string()])
        );
    }

    #[test]
    fn default_config_writes_no_hidden_sections() {
        let host = PanelHost::visible();
        let panel = create(host.container(), HFONT::default(), 96, &Config::default())
            .expect("cannot create the layout panel");

        let mut written = Config::default();
        panel.write_to_config(&mut written);
        for spec in crate::application::navigator::section_specs() {
            assert!(
                !written.window.is_tree_section_hidden(spec.root_path),
                "{} is hidden by default",
                spec.root_path
            );
        }
        assert_eq!(written.window.hidden_tree_sections, None);
    }

    /// The controls in the panel take part in the Tab cycle, and each check box closes its own
    /// group (#1681).
    ///
    /// What is measured is the same 2 functions that `IsDialogMessageW` uses to decide where Tab /
    /// the arrow keys go. The panel sits inside a container (`WS_EX_CONTROLPARENT`), so this also
    /// checks that **the group determination works across the container**.
    #[test]
    fn the_checkboxes_are_reachable_by_tab_and_each_closes_its_group() {
        let host = PanelHost::visible();
        create(host.container(), HFONT::default(), 96, &Config::default())
            .expect("cannot create the layout panel");

        let dual = host.control(ID_CHECK_DUAL_PANE);
        assert_eq!(
            host.next_tab_item(host.start()),
            dual,
            "Tab does not reach the first check box of the panel"
        );
        assert_eq!(
            host.next_tab_item(dual),
            host.control(ID_CHECK_TREE_VIEW),
            "Tab does not advance to the next check box"
        );

        // One control per group. **A STATIC also becomes a member of a group**
        // (`GetNextDlgGroupItem` does not look at `WS_TABSTOP`), so unless it is closed, the arrow
        // keys land on the neighbor (#1697).
        // The section heading and check boxes (#2999) follow the same rule.
        let section_ids = tree_section_ids(crate::application::navigator::section_specs().len());
        for id in LAYOUT_IDS.into_iter().chain(section_ids.iter().copied()) {
            let hwnd = host.control(id);
            assert_eq!(
                host.next_group_item(hwnd),
                hwnd,
                "the group of the check box id={id} extends to the neighbor"
            );
        }
        // Tab goes from the folder bar to the first section check box (the STATIC heading is
        // skipped), then through the sections in order.
        let mut current = host.control(ID_CHECK_FOLDER_BAR);
        for &id in &section_ids[1..] {
            let next = host.next_tab_item(current);
            assert_eq!(next, host.control(id), "Tab does not reach id={id}");
            current = next;
        }
    }

    /// The initial state mirrors the config, and a write-back delivers all five to `[window]` (the
    /// folder bar was moved from the Bookmarks panel, so if this fails it stops being saved).
    #[test]
    fn the_panel_round_trips_all_five_window_flags() {
        let host = PanelHost::visible();
        let mut config = Config::default();
        config.window.is_dual_pane = false;
        config.window.show_tree_view = true;
        config.window.show_toolbar = false;
        config.window.show_status_bar = true;
        config.window.show_folder_bar = true;
        let panel = create(host.container(), HFONT::default(), 96, &config)
            .expect("cannot create the layout panel");

        let state = LAYOUT_IDS.map(|id| LayoutPanel::is_checked(host.control(id)));
        assert_eq!(state, [false, true, false, true, true]);

        let mut written = Config::default();
        written.window.is_dual_pane = true;
        written.window.show_tree_view = false;
        written.window.show_toolbar = true;
        written.window.show_status_bar = false;
        written.window.show_folder_bar = false;
        panel.write_to_config(&mut written);
        assert!(!written.window.is_dual_pane);
        assert!(written.window.show_tree_view);
        assert!(!written.window.show_toolbar);
        assert!(written.window.show_status_bar);
        assert!(written.window.show_folder_bar);
    }
}
