//! The "Navigation > Tabs" panel (#1992). Gathers the defaults for when a tab is **opened** and
//! after it is **closed**.
//!
//! It holds four:
//!
//! - Where a new tab opens (#1261; `window.new_tab_location`)
//! - Switching to the tab of the same folder if there is one (#1712;
//!   `window.new_tab_find_existing`)
//! - The insertion position of a new tab (#1994; `window.new_tab_position`)
//! - The tab to activate after a tab is closed (#1992; `window.close_tab_focus`)
//!
//! The first two were in the "View" panel until #1992. They were moved because that panel was
//! filled with **the look of the list and the panes**, the remaining height at 96 dpi was only
//! 2px, and there was no room to add the tab settings. The config keys are unchanged, so an
//! existing `config.toml` is read as it is.
//!
//! The meaning of the values and how the default is fallen back to are held solely by
//! [`AppConfig::new_tab_opens_home`](crate::domain::config::AppConfig::new_tab_opens_home) /
//! [`AppConfig::new_tab_finds_existing`](crate::domain::config::AppConfig::new_tab_finds_existing) /
//! [`AppConfig::new_tab_position`](crate::domain::config::AppConfig::new_tab_position) /
//! [`AppConfig::close_tab_focus`](crate::domain::config::AppConfig::close_tab_focus); this is only
//! a gateway that writes out the spelling.

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::{
    AppConfig as Config, CLOSE_TAB_FOCUS_FIRST, CLOSE_TAB_FOCUS_LAST, CLOSE_TAB_FOCUS_LEFT,
    CLOSE_TAB_FOCUS_RECENT, CLOSE_TAB_FOCUS_RIGHT, CloseTabFocus, NEW_TAB_FIND_EXISTING_NEVER,
    NEW_TAB_FIND_EXISTING_PANE, NEW_TAB_LOCATION_CURRENT, NEW_TAB_LOCATION_HOME,
    NEW_TAB_POSITION_ADJACENT, NEW_TAB_POSITION_END, NewTabPosition,
};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// The control ids are divided into a band of 100 per panel (the 2300s are in use).
pub const ID_LABEL_NEW_TAB: i32 = 2400;
pub const ID_RADIO_NEW_TAB_CURRENT: i32 = 2401;
pub const ID_RADIO_NEW_TAB_HOME: i32 = 2402;
pub const ID_CHECK_NEW_TAB_FIND_EXISTING: i32 = 2403;
pub const ID_LABEL_CLOSE_FOCUS: i32 = 2404;
pub const ID_RADIO_CLOSE_FOCUS_RIGHT: i32 = 2405;
pub const ID_RADIO_CLOSE_FOCUS_LEFT: i32 = 2406;
pub const ID_RADIO_CLOSE_FOCUS_FIRST: i32 = 2407;
pub const ID_RADIO_CLOSE_FOCUS_LAST: i32 = 2408;
pub const ID_RADIO_CLOSE_FOCUS_RECENT: i32 = 2409;
pub const ID_LABEL_NEW_TAB_POSITION: i32 = 2410;
pub const ID_RADIO_NEW_TAB_POSITION_END: i32 = 2411;
pub const ID_RADIO_NEW_TAB_POSITION_ADJACENT: i32 = 2412;

// The rectangles of the rows (at 96 dpi, `(x, y, width, height)`). **`create` and `reposition`
// look only at this table** (the same style as `panel_layout.rs` / `panel_startup.rs`; if the
// coordinates were written in both, whoever added a row would fix only one of them and the panel
// would break on a DPI change).
const ROW_NEW_TAB_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 12, CONTENT_W, 20);
const ROW_NEW_TAB_CURRENT: (i32, i32, i32, i32) = (CONTENT_X, 36, CONTENT_W, 24);
const ROW_NEW_TAB_HOME: (i32, i32, i32, i32) = (CONTENT_X, 64, CONTENT_W, 24);
const ROW_NEW_TAB_FIND_EXISTING: (i32, i32, i32, i32) = (CONTENT_X, 96, CONTENT_W, 24);
// The group for the insertion position (#1994). Put between the group of new tabs and the group of
// "after closing a tab".
const ROW_NEW_TAB_POSITION_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 136, CONTENT_W, 20);
const ROW_NEW_TAB_POSITION_END: (i32, i32, i32, i32) = (CONTENT_X, 160, CONTENT_W, 24);
const ROW_NEW_TAB_POSITION_ADJACENT: (i32, i32, i32, i32) = (CONTENT_X, 188, CONTENT_W, 24);
// The separation of the groups is handled by the label row of "after closing a tab" (the same
// style as `panel_layout.rs`).
const ROW_CLOSE_FOCUS_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 228, CONTENT_W, 20);
const ROW_CLOSE_FOCUS_RIGHT: (i32, i32, i32, i32) = (CONTENT_X, 252, CONTENT_W, 24);
const ROW_CLOSE_FOCUS_LEFT: (i32, i32, i32, i32) = (CONTENT_X, 280, CONTENT_W, 24);
const ROW_CLOSE_FOCUS_FIRST: (i32, i32, i32, i32) = (CONTENT_X, 308, CONTENT_W, 24);
const ROW_CLOSE_FOCUS_LAST: (i32, i32, i32, i32) = (CONTENT_X, 336, CONTENT_W, 24);
const ROW_CLOSE_FOCUS_RECENT: (i32, i32, i32, i32) = (CONTENT_X, 364, CONTENT_W, 24);

/// The rectangles of the rows in creation order. `reposition` pairs it with
/// [`TabPanel::controls_in_row_order`] as an **array of the same length**, so adding to only one of
/// them does not compile.
const ROWS: [(i32, i32, i32, i32); 13] = [
    ROW_NEW_TAB_LABEL,
    ROW_NEW_TAB_CURRENT,
    ROW_NEW_TAB_HOME,
    ROW_NEW_TAB_FIND_EXISTING,
    ROW_NEW_TAB_POSITION_LABEL,
    ROW_NEW_TAB_POSITION_END,
    ROW_NEW_TAB_POSITION_ADJACENT,
    ROW_CLOSE_FOCUS_LABEL,
    ROW_CLOSE_FOCUS_RIGHT,
    ROW_CLOSE_FOCUS_LEFT,
    ROW_CLOSE_FOCUS_FIRST,
    ROW_CLOSE_FOCUS_LAST,
    ROW_CLOSE_FOCUS_RECENT,
];

/// The targets for applying the font. Labels are included (otherwise the dialog's font is not
/// applied and they stay in the system default look). The count is matched against `ROWS`.
const TAB_IDS: [i32; ROWS.len()] = [
    ID_LABEL_NEW_TAB,
    ID_RADIO_NEW_TAB_CURRENT,
    ID_RADIO_NEW_TAB_HOME,
    ID_CHECK_NEW_TAB_FIND_EXISTING,
    ID_LABEL_NEW_TAB_POSITION,
    ID_RADIO_NEW_TAB_POSITION_END,
    ID_RADIO_NEW_TAB_POSITION_ADJACENT,
    ID_LABEL_CLOSE_FOCUS,
    ID_RADIO_CLOSE_FOCUS_RIGHT,
    ID_RADIO_CLOSE_FOCUS_LEFT,
    ID_RADIO_CLOSE_FOCUS_FIRST,
    ID_RADIO_CLOSE_FOCUS_LAST,
    ID_RADIO_CLOSE_FOCUS_RECENT,
];

const BS_AUTOCHECKBOX: u32 = 0x0003;
const BS_AUTORADIOBUTTON: u32 = 0x0009;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// The panel of the Tabs category. Remembering the last visited directory of each drive (#1350) was
/// moved to the "Navigation" panel (`panel_navigation.rs`) in #2589.
pub struct TabPanel {
    container: HWND,
    new_tab_label: HWND,
    new_tab_current: HWND,
    new_tab_home: HWND,
    new_tab_find_existing: HWND,
    new_tab_position_label: HWND,
    new_tab_position_end: HWND,
    new_tab_position_adjacent: HWND,
    close_focus_label: HWND,
    close_focus_right: HWND,
    close_focus_left: HWND,
    close_focus_first: HWND,
    close_focus_last: HWND,
    close_focus_recent: HWND,
}

/// Creates the controls of the Tabs panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let radio_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON);

    // The initial display of a new tab (#1261).
    let new_tab_label = ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-tab-new-tab-label"))
        .style(WS_CHILD | WS_VISIBLE)
        .rect(
            ROW_NEW_TAB_LABEL.0,
            ROW_NEW_TAB_LABEL.1,
            ROW_NEW_TAB_LABEL.2,
            ROW_NEW_TAB_LABEL.3,
        )
        .id(ID_LABEL_NEW_TAB)
        .build()?;

    // The radios must be **contiguous in the z order** (`GetNextDlgGroupItem` walks the z order).
    // If a control of another group were put in between, the group would be cut there.
    let new_tab_current = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-tab-new-tab-current"))
        .style(radio_style)
        .rect(
            ROW_NEW_TAB_CURRENT.0,
            ROW_NEW_TAB_CURRENT.1,
            ROW_NEW_TAB_CURRENT.2,
            ROW_NEW_TAB_CURRENT.3,
        )
        .id(ID_RADIO_NEW_TAB_CURRENT)
        .build()?;

    let new_tab_home = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-tab-new-tab-home"))
        .group_member(GroupMember::Radio)
        .style(radio_style)
        .rect(
            ROW_NEW_TAB_HOME.0,
            ROW_NEW_TAB_HOME.1,
            ROW_NEW_TAB_HOME.2,
            ROW_NEW_TAB_HOME.3,
        )
        .id(ID_RADIO_NEW_TAB_HOME)
        .build()?;

    // Merging into an existing tab (#1712). The radio group is closed here — `ControlBuilder` adds
    // `WS_GROUP` by default, so there is nothing to write in order to close it (#1697).
    let new_tab_find_existing = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-tab-new-tab-find-existing"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(
            ROW_NEW_TAB_FIND_EXISTING.0,
            ROW_NEW_TAB_FIND_EXISTING.1,
            ROW_NEW_TAB_FIND_EXISTING.2,
            ROW_NEW_TAB_FIND_EXISTING.3,
        )
        .id(ID_CHECK_NEW_TAB_FIND_EXISTING)
        .build()?;

    // The insertion position of a new tab (#1994). The radio group is closed here and a new group
    // starts from here (left to the default `WS_GROUP` of `ControlBuilder`; #1697).
    let new_tab_position_label = ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-tab-new-tab-position-label"))
        .style(WS_CHILD | WS_VISIBLE)
        .rect(
            ROW_NEW_TAB_POSITION_LABEL.0,
            ROW_NEW_TAB_POSITION_LABEL.1,
            ROW_NEW_TAB_POSITION_LABEL.2,
            ROW_NEW_TAB_POSITION_LABEL.3,
        )
        .id(ID_LABEL_NEW_TAB_POSITION)
        .build()?;

    let new_tab_position_end = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-tab-new-tab-position-end"))
        .style(radio_style)
        .rect(
            ROW_NEW_TAB_POSITION_END.0,
            ROW_NEW_TAB_POSITION_END.1,
            ROW_NEW_TAB_POSITION_END.2,
            ROW_NEW_TAB_POSITION_END.3,
        )
        .id(ID_RADIO_NEW_TAB_POSITION_END)
        .build()?;

    let new_tab_position_adjacent = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-tab-new-tab-position-adjacent"))
        .group_member(GroupMember::Radio)
        .style(radio_style)
        .rect(
            ROW_NEW_TAB_POSITION_ADJACENT.0,
            ROW_NEW_TAB_POSITION_ADJACENT.1,
            ROW_NEW_TAB_POSITION_ADJACENT.2,
            ROW_NEW_TAB_POSITION_ADJACENT.3,
        )
        .id(ID_RADIO_NEW_TAB_POSITION_ADJACENT)
        .build()?;

    // Where focus lands after a tab is closed (#1992).
    let close_focus_label = ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-tab-close-focus-label"))
        .style(WS_CHILD | WS_VISIBLE)
        .rect(
            ROW_CLOSE_FOCUS_LABEL.0,
            ROW_CLOSE_FOCUS_LABEL.1,
            ROW_CLOSE_FOCUS_LABEL.2,
            ROW_CLOSE_FOCUS_LABEL.3,
        )
        .id(ID_LABEL_CLOSE_FOCUS)
        .build()?;

    let close_focus_right = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-tab-close-focus-right"))
        .style(radio_style)
        .rect(
            ROW_CLOSE_FOCUS_RIGHT.0,
            ROW_CLOSE_FOCUS_RIGHT.1,
            ROW_CLOSE_FOCUS_RIGHT.2,
            ROW_CLOSE_FOCUS_RIGHT.3,
        )
        .id(ID_RADIO_CLOSE_FOCUS_RIGHT)
        .build()?;

    let close_focus_left = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-tab-close-focus-left"))
        .group_member(GroupMember::Radio)
        .style(radio_style)
        .rect(
            ROW_CLOSE_FOCUS_LEFT.0,
            ROW_CLOSE_FOCUS_LEFT.1,
            ROW_CLOSE_FOCUS_LEFT.2,
            ROW_CLOSE_FOCUS_LEFT.3,
        )
        .id(ID_RADIO_CLOSE_FOCUS_LEFT)
        .build()?;

    let close_focus_first = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-tab-close-focus-first"))
        .group_member(GroupMember::Radio)
        .style(radio_style)
        .rect(
            ROW_CLOSE_FOCUS_FIRST.0,
            ROW_CLOSE_FOCUS_FIRST.1,
            ROW_CLOSE_FOCUS_FIRST.2,
            ROW_CLOSE_FOCUS_FIRST.3,
        )
        .id(ID_RADIO_CLOSE_FOCUS_FIRST)
        .build()?;

    let close_focus_last = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-tab-close-focus-last"))
        .group_member(GroupMember::Radio)
        .style(radio_style)
        .rect(
            ROW_CLOSE_FOCUS_LAST.0,
            ROW_CLOSE_FOCUS_LAST.1,
            ROW_CLOSE_FOCUS_LAST.2,
            ROW_CLOSE_FOCUS_LAST.3,
        )
        .id(ID_RADIO_CLOSE_FOCUS_LAST)
        .build()?;

    let close_focus_recent = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-tab-close-focus-recent"))
        .group_member(GroupMember::Radio)
        .style(radio_style)
        .rect(
            ROW_CLOSE_FOCUS_RECENT.0,
            ROW_CLOSE_FOCUS_RECENT.1,
            ROW_CLOSE_FOCUS_RECENT.2,
            ROW_CLOSE_FOCUS_RECENT.3,
        )
        .id(ID_RADIO_CLOSE_FOCUS_RECENT)
        .build()?;

    unsafe {
        // Unset and unknown values both select the default (current path) side (#1261).
        let home = config.new_tab_opens_home();
        SendMessageW(
            new_tab_current,
            BM_SETCHECK,
            Some(WPARAM(if home { BST_UNCHECKED } else { BST_CHECKED })),
            Some(LPARAM(0)),
        );
        SendMessageW(
            new_tab_home,
            BM_SETCHECK,
            Some(WPARAM(if home { BST_CHECKED } else { BST_UNCHECKED })),
            Some(LPARAM(0)),
        );

        // #1712: The default is off. Unset and unknown values both open "always in a new tab".
        let find_existing_check = if config.new_tab_finds_existing() {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(
            new_tab_find_existing,
            BM_SETCHECK,
            Some(WPARAM(find_existing_check)),
            Some(LPARAM(0)),
        );

        // #1994: The initial selection is looked up from `new_tab_position()`. Unset and unknown
        // values all fall to the end (the previous behavior), and how they fall is held in one
        // place, the accessor.
        let (position_end_check, position_adjacent_check) = match config.new_tab_position() {
            NewTabPosition::End => (BST_CHECKED, BST_UNCHECKED),
            NewTabPosition::Adjacent => (BST_UNCHECKED, BST_CHECKED),
        };
        SendMessageW(
            new_tab_position_end,
            BM_SETCHECK,
            Some(WPARAM(position_end_check)),
            Some(LPARAM(0)),
        );
        SendMessageW(
            new_tab_position_adjacent,
            BM_SETCHECK,
            Some(WPARAM(position_adjacent_check)),
            Some(LPARAM(0)),
        );

        // #1992: The initial selection is looked up from `close_tab_focus()`. Unset and unknown
        // values all fall to "The tab on the right" (the previous behavior), and how they fall is
        // held in one place, the accessor.
        let selected = config.close_tab_focus();
        for (hwnd, focus) in close_focus_controls(
            close_focus_right,
            close_focus_left,
            close_focus_first,
            close_focus_last,
            close_focus_recent,
        ) {
            let check = if focus == selected {
                BST_CHECKED
            } else {
                BST_UNCHECKED
            };
            SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(check)), Some(LPARAM(0)));
        }
    }

    DialogHelper::apply_font_to_controls(parent, &TAB_IDS, h_font);

    Ok(Box::new(TabPanel {
        container: parent,
        new_tab_label,
        new_tab_current,
        new_tab_home,
        new_tab_find_existing,
        new_tab_position_label,
        new_tab_position_end,
        new_tab_position_adjacent,
        close_focus_label,
        close_focus_right,
        close_focus_left,
        close_focus_first,
        close_focus_last,
        close_focus_recent,
    }))
}

/// The correspondence between the radios and [`CloseTabFocus`] (#1992). **Both the initial
/// selection and the write-back look at this table**, so the spelling never ends up written on
/// only one side.
fn close_focus_controls(
    right: HWND,
    left: HWND,
    first: HWND,
    last: HWND,
    recent: HWND,
) -> [(HWND, CloseTabFocus); 5] {
    [
        (right, CloseTabFocus::Right),
        (left, CloseTabFocus::Left),
        (first, CloseTabFocus::First),
        (last, CloseTabFocus::Last),
        (recent, CloseTabFocus::Recent),
    ]
}

/// Turns a [`CloseTabFocus`] into the spelling written to the config. The only conversion paired
/// with the interpreting side (`AppConfig::close_tab_focus`); no place that writes the spelling
/// without going through here is created.
pub(crate) fn close_tab_focus_value(focus: CloseTabFocus) -> &'static str {
    match focus {
        CloseTabFocus::Right => CLOSE_TAB_FOCUS_RIGHT,
        CloseTabFocus::Left => CLOSE_TAB_FOCUS_LEFT,
        CloseTabFocus::First => CLOSE_TAB_FOCUS_FIRST,
        CloseTabFocus::Last => CLOSE_TAB_FOCUS_LAST,
        CloseTabFocus::Recent => CLOSE_TAB_FOCUS_RECENT,
    }
}

impl TabPanel {
    /// The controls in creation order, in 1:1 correspondence with `ROWS`.
    ///
    /// The length is fixed to be the same as `ROWS`, so adding a row and fixing only one of them
    /// does not compile (with a `zip`, the tail would silently be dropped).
    fn controls_in_row_order(&self) -> [HWND; ROWS.len()] {
        [
            self.new_tab_label,
            self.new_tab_current,
            self.new_tab_home,
            self.new_tab_find_existing,
            self.new_tab_position_label,
            self.new_tab_position_end,
            self.new_tab_position_adjacent,
            self.close_focus_label,
            self.close_focus_right,
            self.close_focus_left,
            self.close_focus_first,
            self.close_focus_last,
            self.close_focus_recent,
        ]
    }

    fn is_checked(hwnd: HWND) -> bool {
        let r =
            unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
        r == BST_CHECKED
    }

    /// Returns the selected radio as a [`CloseTabFocus`]. If none is pressed, the default
    /// ([`CloseTabFocus::Right`]) — a situation where `BM_GETCHECK` returns 0 for all of them does
    /// not occur right after creation, but returning the default keeps "none of them" from leaking
    /// downstream.
    fn selected_close_focus(&self) -> CloseTabFocus {
        close_focus_controls(
            self.close_focus_right,
            self.close_focus_left,
            self.close_focus_first,
            self.close_focus_last,
            self.close_focus_recent,
        )
        .into_iter()
        .find(|&(hwnd, _)| Self::is_checked(hwnd))
        .map_or(CloseTabFocus::Right, |(_, focus)| focus)
    }
}

impl SettingsPanel for TabPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // The default side is also written out explicitly. If it were not, the old value would
        // remain when going back from Home (#1261).
        config.window.new_tab_location = Some(
            if Self::is_checked(self.new_tab_home) {
                NEW_TAB_LOCATION_HOME
            } else {
                NEW_TAB_LOCATION_CURRENT
            }
            .to_string(),
        );
        // The default side is also written out explicitly (#1712). If it were not, turning the
        // merging off would not return to `None` and the old value would remain (the same reason
        // as #1261).
        config.window.new_tab_find_existing = Some(
            if Self::is_checked(self.new_tab_find_existing) {
                NEW_TAB_FIND_EXISTING_PANE
            } else {
                NEW_TAB_FIND_EXISTING_NEVER
            }
            .to_string(),
        );
        // The default side (the end) is also written out explicitly (#1994; the same reason as
        // #1261 / #1712).
        config.window.new_tab_position = Some(
            if Self::is_checked(self.new_tab_position_adjacent) {
                NEW_TAB_POSITION_ADJACENT
            } else {
                NEW_TAB_POSITION_END
            }
            .to_string(),
        );
        // The default (the tab on the right) is also written out explicitly (#1992; the same reason
        // as #1261 / #1712).
        config.window.close_tab_focus =
            Some(close_tab_focus_value(self.selected_close_focus()).to_string());
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
        unsafe {
            // The coordinates come from the same table as `create` (`ROWS`).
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
        DialogHelper::apply_font_to_controls(self.container, &TAB_IDS, font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::dialogs::settings_dialog::layout::CONTENT_BOTTOM;
    use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_line_fits_in_every_catalog("settings-tab-new-tab-label", ROW_NEW_TAB_LABEL.2, 0);
        lc::assert_check_fits_in_every_catalog(
            "settings-tab-new-tab-current",
            ROW_NEW_TAB_CURRENT.2,
        );
        lc::assert_check_fits_in_every_catalog("settings-tab-new-tab-home", ROW_NEW_TAB_HOME.2);
        lc::assert_check_fits_in_every_catalog(
            "settings-tab-new-tab-find-existing",
            ROW_NEW_TAB_FIND_EXISTING.2,
        );
        lc::assert_line_fits_in_every_catalog(
            "settings-tab-new-tab-position-label",
            ROW_NEW_TAB_POSITION_LABEL.2,
            0,
        );
        lc::assert_check_fits_in_every_catalog(
            "settings-tab-new-tab-position-end",
            ROW_NEW_TAB_POSITION_END.2,
        );
        lc::assert_check_fits_in_every_catalog(
            "settings-tab-new-tab-position-adjacent",
            ROW_NEW_TAB_POSITION_ADJACENT.2,
        );
        lc::assert_line_fits_in_every_catalog(
            "settings-tab-close-focus-label",
            ROW_CLOSE_FOCUS_LABEL.2,
            0,
        );
        lc::assert_check_fits_in_every_catalog(
            "settings-tab-close-focus-right",
            ROW_CLOSE_FOCUS_RIGHT.2,
        );
        lc::assert_check_fits_in_every_catalog(
            "settings-tab-close-focus-left",
            ROW_CLOSE_FOCUS_LEFT.2,
        );
        lc::assert_check_fits_in_every_catalog(
            "settings-tab-close-focus-first",
            ROW_CLOSE_FOCUS_FIRST.2,
        );
        lc::assert_check_fits_in_every_catalog(
            "settings-tab-close-focus-last",
            ROW_CLOSE_FOCUS_LAST.2,
        );
        lc::assert_check_fits_in_every_catalog(
            "settings-tab-close-focus-recent",
            ROW_CLOSE_FOCUS_RECENT.2,
        );
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            ROW_NEW_TAB_LABEL,
            ROW_NEW_TAB_CURRENT,
            ROW_NEW_TAB_HOME,
            ROW_NEW_TAB_FIND_EXISTING,
            ROW_NEW_TAB_POSITION_LABEL,
            ROW_NEW_TAB_POSITION_END,
            ROW_NEW_TAB_POSITION_ADJACENT,
            ROW_CLOSE_FOCUS_LABEL,
            ROW_CLOSE_FOCUS_RIGHT,
            ROW_CLOSE_FOCUS_LEFT,
            ROW_CLOSE_FOCUS_FIRST,
            ROW_CLOSE_FOCUS_LAST,
            ROW_CLOSE_FOCUS_RECENT,
        ]);
    }

    /// #1681 / #1992 / #1994: **The three radio groups are closed against each other.**
    ///
    /// What it measures is the same two functions that `IsDialogMessageW` uses to decide where Tab
    /// and the arrow keys go. This panel has three radio groups, so the point is that **the arrow
    /// keys of no group flow into another group** — the groups are closed by the check box of
    /// #1712 (right after the group of new tabs), the label of the insertion position (right before
    /// the group of the insertion position) and the label of "Tab to activate after closing a tab"
    /// (right before the group of the landing), all of which are left to the default `WS_GROUP` of
    /// `ControlBuilder` (#1697).
    #[test]
    fn the_three_radio_groups_are_closed_against_each_other() {
        let host = PanelHost::visible();
        create(host.container(), HFONT::default(), 96, &Config::default())
            .expect("cannot create the tab panel");

        let current = host.control(ID_RADIO_NEW_TAB_CURRENT);
        let home = host.control(ID_RADIO_NEW_TAB_HOME);
        let find_existing = host.control(ID_CHECK_NEW_TAB_FIND_EXISTING);
        let position_end = host.control(ID_RADIO_NEW_TAB_POSITION_END);
        let position_adjacent = host.control(ID_RADIO_NEW_TAB_POSITION_ADJACENT);
        let right = host.control(ID_RADIO_CLOSE_FOCUS_RIGHT);
        let recent = host.control(ID_RADIO_CLOSE_FOCUS_RECENT);

        assert_eq!(
            host.next_tab_item(host.start()),
            current,
            "Tab does not reach the radio at the top of the panel"
        );
        assert_eq!(
            host.next_tab_item(current),
            find_existing,
            "Tab crosses the radio group to the next control (the group's second is skipped)"
        );
        assert_eq!(
            host.next_tab_item(find_existing),
            position_end,
            "Tab does not advance to the radio group of the insertion position"
        );
        assert_eq!(
            host.next_tab_item(position_end),
            right,
            "Tab does not advance to the radio group of \"Tab to activate after closing a tab\" \
             (the second of the insertion position group is skipped)"
        );

        assert_eq!(
            host.next_group_item(current),
            home,
            "the arrow key does not move to the next radio inside the group"
        );
        assert_eq!(
            host.next_group_item(home),
            current,
            "the group of new tabs does not wrap (it extends to the merge check box)"
        );
        assert_eq!(
            host.next_group_item(find_existing),
            find_existing,
            "the merge check box (#1712) does not close the radio group"
        );
        assert_eq!(
            host.next_group_item(position_end),
            position_adjacent,
            "the arrow key does not move to the next radio in the insertion position group"
        );
        assert_eq!(
            host.next_group_item(position_adjacent),
            position_end,
            "the insertion position group does not wrap (it extends to the label of the landing)"
        );
        assert_eq!(
            host.next_group_item(recent),
            right,
            "the group of the landing does not wrap (it is not closed at five)"
        );
    }

    /// The rows do not overlap and do not exceed the bottom of the panel (the top edge of the
    /// button area). Same intent as the test of the same name in `panel_layout.rs`: stops a row
    /// from silently overflowing when one is added.
    #[test]
    fn the_rows_stack_without_overlapping_inside_the_panel() {
        let mut bottom = 0;
        for (index, row) in ROWS.iter().enumerate() {
            assert!(
                row.1 >= bottom,
                "the top edge {} of row {index} is above the bottom edge {bottom} of the previous row",
                row.1
            );
            bottom = row.1 + row.3;
        }
        assert!(
            bottom <= CONTENT_BOTTOM,
            "the bottom edge {bottom} exceeds the bottom of the content frame ({CONTENT_BOTTOM})"
        );
    }

    /// The correspondence between the radio ids and [`CloseTabFocus`] (in display order). **The
    /// test does not hold the table itself, and looks only at this one sequence** — written in the
    /// same order as the correspondence table of `close_focus_controls`, it makes both the initial
    /// selection and the write-back fail when two entries of the table are swapped.
    const CLOSE_FOCUS_RADIOS: [(i32, CloseTabFocus); 5] = [
        (ID_RADIO_CLOSE_FOCUS_RIGHT, CloseTabFocus::Right),
        (ID_RADIO_CLOSE_FOCUS_LEFT, CloseTabFocus::Left),
        (ID_RADIO_CLOSE_FOCUS_FIRST, CloseTabFocus::First),
        (ID_RADIO_CLOSE_FOCUS_LAST, CloseTabFocus::Last),
        (ID_RADIO_CLOSE_FOCUS_RECENT, CloseTabFocus::Recent),
    ];

    fn config_with_close_focus(value: Option<&str>) -> Config {
        Config {
            window: crate::domain::config::WindowConfig {
                close_tab_focus: value.map(str::to_string),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    /// The saved spelling **decides the initial selection of the radios on the screen** (#1992).
    ///
    /// Even if the correspondence table of `close_focus_controls` were swapped, the initial
    /// selection and the write-back look at the same table, so they would stay self-consistent and
    /// green — **looking by id** makes that mix-up fail. That an unset or unknown spelling selects
    /// the default (right) side is also checked with the same table.
    #[test]
    fn the_saved_value_decides_which_radio_is_checked() {
        let cases = [
            (None, CloseTabFocus::Right),
            (Some(CLOSE_TAB_FOCUS_RIGHT), CloseTabFocus::Right),
            (Some(CLOSE_TAB_FOCUS_LEFT), CloseTabFocus::Left),
            (Some(CLOSE_TAB_FOCUS_FIRST), CloseTabFocus::First),
            (Some(CLOSE_TAB_FOCUS_LAST), CloseTabFocus::Last),
            (Some(CLOSE_TAB_FOCUS_RECENT), CloseTabFocus::Recent),
            (Some("bogus"), CloseTabFocus::Right),
        ];
        for (value, expected) in cases {
            let host = PanelHost::visible();
            create(
                host.container(),
                HFONT::default(),
                96,
                &config_with_close_focus(value),
            )
            .expect("cannot create the tab panel");

            for (id, focus) in CLOSE_FOCUS_RADIOS {
                assert_eq!(
                    TabPanel::is_checked(host.control(id)),
                    focus == expected,
                    "{value:?}: selection state of id={id}"
                );
            }
        }
    }

    /// On OK, **the spelling of the selected radio is always written out** (#1992). If the default
    /// (right) side were not written either, the old value would remain when going back from
    /// another policy and the switch would have no effect (the same form as #1261 / #1712).
    ///
    /// What is pressed is the radio's id side, and the expectation is checked against the result
    /// of interpreting with `AppConfig::close_tab_focus()` — it also fails if `write_to_config`
    /// ignores the selection and writes a fixed default.
    #[test]
    fn writing_back_records_the_selected_radio() {
        for (id, expected) in CLOSE_FOCUS_RADIOS {
            let host = PanelHost::visible();
            let panel = create(
                host.container(),
                HFONT::default(),
                96,
                // Open with a value different from the default, to also confirm that the write-back
                // looks at **the screen, not the value at the time of opening** (only the `Recent`
                // round matches the initial value, so pressing again below changes nothing).
                &config_with_close_focus(Some(CLOSE_TAB_FOCUS_RECENT)),
            )
            .expect("cannot create the tab panel");

            unsafe {
                for (other, _) in CLOSE_FOCUS_RADIOS {
                    let check = if other == id {
                        BST_CHECKED
                    } else {
                        BST_UNCHECKED
                    };
                    SendMessageW(
                        host.control(other),
                        BM_SETCHECK,
                        Some(WPARAM(check)),
                        Some(LPARAM(0)),
                    );
                }
            }

            let mut config = config_with_close_focus(Some(CLOSE_TAB_FOCUS_RECENT));
            panel.write_to_config(&mut config);
            assert_eq!(config.close_tab_focus(), expected, "id={id}");
            assert!(
                config.window.close_tab_focus.is_some(),
                "id={id}: the key must not be erased even on the default side"
            );
        }
    }

    /// The correspondence between the radios and the spellings is exhaustive. If a value is added
    /// to `CloseTabFocus` and [`close_tab_focus_value`] is forgotten, the write-back falls to a
    /// different spelling.
    #[test]
    fn every_close_tab_focus_round_trips_through_its_config_value() {
        for focus in [
            CloseTabFocus::Right,
            CloseTabFocus::Left,
            CloseTabFocus::First,
            CloseTabFocus::Last,
            CloseTabFocus::Recent,
        ] {
            let config = Config {
                window: crate::domain::config::WindowConfig {
                    close_tab_focus: Some(close_tab_focus_value(focus).to_string()),
                    ..Default::default()
                },
                ..Default::default()
            };
            assert_eq!(config.close_tab_focus(), focus);
        }
    }

    /// The correspondence between the radio ids and [`NewTabPosition`] (in display order). #1994.
    const NEW_TAB_POSITION_RADIOS: [(i32, NewTabPosition); 2] = [
        (ID_RADIO_NEW_TAB_POSITION_END, NewTabPosition::End),
        (ID_RADIO_NEW_TAB_POSITION_ADJACENT, NewTabPosition::Adjacent),
    ];

    fn config_with_new_tab_position(value: Option<&str>) -> Config {
        Config {
            window: crate::domain::config::WindowConfig {
                new_tab_position: value.map(str::to_string),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    /// The saved spelling **decides the initial selection of the radios on the screen** (#1994).
    /// An unset or unknown spelling both select the default (end) side.
    #[test]
    fn the_saved_value_decides_which_new_tab_position_radio_is_checked() {
        let cases = [
            (None, NewTabPosition::End),
            (Some(NEW_TAB_POSITION_END), NewTabPosition::End),
            (Some(NEW_TAB_POSITION_ADJACENT), NewTabPosition::Adjacent),
            (Some("bogus"), NewTabPosition::End),
        ];
        for (value, expected) in cases {
            let host = PanelHost::visible();
            create(
                host.container(),
                HFONT::default(),
                96,
                &config_with_new_tab_position(value),
            )
            .expect("cannot create the tab panel");

            for (id, position) in NEW_TAB_POSITION_RADIOS {
                assert_eq!(
                    TabPanel::is_checked(host.control(id)),
                    position == expected,
                    "{value:?}: selection state of id={id}"
                );
            }
        }
    }

    /// The correspondence between the radios and the spellings is exhaustive (#1994). What is
    /// pressed is the radio's id side, and the expectation is checked against the result of
    /// interpreting with `AppConfig::new_tab_position()` — it also fails if `write_to_config`
    /// ignores the selection and writes a fixed default. It opens with a value different from the
    /// default, to also confirm that the write-back looks at **the screen, not the value at the
    /// time of opening** (only the `Adjacent` round matches the initial value, so pressing again
    /// below changes nothing).
    #[test]
    fn every_new_tab_position_round_trips_through_its_config_value() {
        for (id, expected) in NEW_TAB_POSITION_RADIOS {
            let host = PanelHost::visible();
            let panel = create(
                host.container(),
                HFONT::default(),
                96,
                &config_with_new_tab_position(Some(NEW_TAB_POSITION_ADJACENT)),
            )
            .expect("cannot create the tab panel");

            unsafe {
                for (other, _) in NEW_TAB_POSITION_RADIOS {
                    let check = if other == id {
                        BST_CHECKED
                    } else {
                        BST_UNCHECKED
                    };
                    SendMessageW(
                        host.control(other),
                        BM_SETCHECK,
                        Some(WPARAM(check)),
                        Some(LPARAM(0)),
                    );
                }
            }

            let mut config = config_with_new_tab_position(Some(NEW_TAB_POSITION_ADJACENT));
            panel.write_to_config(&mut config);
            assert_eq!(config.new_tab_position(), expected, "id={id}");
            assert!(
                config.window.new_tab_position.is_some(),
                "id={id}: the key must not be erased even on the default side"
            );
        }
    }
}
