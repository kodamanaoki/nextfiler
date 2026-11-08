//! The "Jobs > Parallel execution" panel (#1475). It chooses whether to run copy / move /
//! duplicate / compress / extract operations with unrelated destinations at the same time.
//!
//! It is the third page that touches the **same `[file_operations]` section** as
//! [`panel_file_operations`](super::panel_file_operations) and
//! [`panel_timestamps`](super::panel_timestamps), so the write-back is clone-modify-write (the
//! convention of [`SettingsPanel::write_to_config`]) and rewrites only the keys this panel owns.
//!
//! # Why the default is off
//!
//! The kind of medium is not detected automatically. Running unrelated destinations in parallel
//! can be faster between SSDs or over a network, but on an HDD the head seeks compete and it
//! becomes slower instead — on a NAS or a virtual drive the app cannot tell whether there is a
//! seek penalty, so **the default is "the current behavior = serial", and it runs in parallel only
//! when the user chooses it**.
//!
//! # Why it is a separate page
//!
//! It was not merged with the "Timestamps" page because the two existing pages (Permissions 394px,
//! Timestamps 438px) no longer have the height to add this one setting row (the panel area is
//! `PANEL_H` high, controls end at `CONTENT_BOTTOM`).

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_RIGHT, CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// Control ids are split into a band of one hundred per panel (up to the 2400s is used).
pub const ID_PARALLEL_CHECK: i32 = 2500;
pub const ID_PARALLEL_DESC: i32 = 2501;

// The `windows` crate does not expose the button style and message constants, so they are
// defined here as in the other panels (the values are from winuser.h).
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

// 96dpi-based. The description height is checked against every catalog by
// `the_labels_fit_in_every_catalog`.
const CHECK: (i32, i32, i32, i32) = (CONTENT_X, 12, CONTENT_W, 20);
const DESC: (i32, i32, i32, i32) = (34, 34, CONTENT_RIGHT - 34, 200);

const ALL_IDS: [i32; 2] = [ID_PARALLEL_CHECK, ID_PARALLEL_DESC];

/// The panel of the Parallel execution category.
pub struct ParallelPanel {
    container: HWND,
    check: HWND,
}

/// Whether the check box is checked.
fn is_checked(ctrl: HWND) -> bool {
    // SAFETY: `ctrl` is the valid check box this panel holds.
    let state =
        unsafe { SendMessageW(ctrl, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
    state == BST_CHECKED
}

/// The initial check state on load. `None`/`Some(false)` is unchecked (default = serial).
fn initial_check(value: Option<bool>) -> bool {
    value.unwrap_or(false)
}

/// Creates the controls of the Parallel execution panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let file_operations = config.file_operations.clone().unwrap_or_default();

    let check = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-parallel-check"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(CHECK.0, CHECK.1, CHECK.2, CHECK.3)
        .id(ID_PARALLEL_CHECK)
        .build()?;
    // SAFETY: `check` is the valid check box created just above.
    unsafe {
        let state = if initial_check(file_operations.parallel_transfers) {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(check, BM_SETCHECK, Some(WPARAM(state)), Some(LPARAM(0)));
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-parallel-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_PARALLEL_DESC)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(ParallelPanel {
        container: parent,
        check,
    }))
}

impl SettingsPanel for ParallelPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write (the convention of `SettingsPanel::write_to_config`). The other keys
        // (permissions, timestamps) belong to their own panels, so they are not touched here.
        let mut file_operations = config.file_operations.clone().unwrap_or_default();
        file_operations.parallel_transfers = Some(is_checked(self.check));
        config.file_operations = Some(file_operations);
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };
        let place = |ctrl: HWND, r: (i32, i32, i32, i32)| unsafe {
            let _ = SetWindowPos(
                ctrl,
                None,
                s(r.0, dpi),
                s(r.1, dpi),
                s(r.2, dpi),
                s(r.3, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        };
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_PARALLEL_DESC) {
                place(ctrl, DESC);
            }
        }
        place(self.check, CHECK);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_check_fits_in_every_catalog("settings-parallel-check", CHECK.2);
        lc::assert_label_fits_in_every_catalog("settings-parallel-description", DESC.2, DESC.3);
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            CHECK, DESC,
        ]);
    }

    /// The initial display on load follows the saved value. `None`/`Some(false)` is unchecked and
    /// `Some(true)` is checked — if this drifts, merely opening and closing writes back a value
    /// different from the default.
    #[test]
    fn initial_check_follows_the_saved_value() {
        assert!(!initial_check(None));
        assert!(!initial_check(Some(false)));
        assert!(initial_check(Some(true)));
    }
}
