//! The "Jobs > Attention" panel (#2669). It chooses whether to draw the user's attention to the
//! window when a job completes, or when an operation stops partway to wait for a response (an
//! overwrite confirmation, an archive password and so on).
//!
//! - Flash the taskbar button (only when the window is not in the foreground)
//! - Restore the window to its original size if it was minimized
//!
//! It is the fifth page that touches the **same `[file_operations]` section** as
//! [`panel_file_operations`](super::panel_file_operations) /
//! [`panel_timestamps`](super::panel_timestamps) /
//! [`panel_parallel`](super::panel_parallel) / [`panel_verify`](super::panel_verify), so the
//! write-back is clone-modify-write (the convention of [`SettingsPanel::write_to_config`]) and
//! rewrites only the 2 keys this panel owns.
//!
//! # Why both defaults are off
//!
//! To keep the current behavior, which does not draw the attention of a user who is doing other
//! work without being asked. It acts only when the user chooses it.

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

// Control ids are split into a band of one hundred per panel (up to the 3300s is used).
pub const ID_ATTENTION_FLASH_CHECK: i32 = 3400;
pub const ID_ATTENTION_RESTORE_CHECK: i32 = 3401;
pub const ID_ATTENTION_DESC: i32 = 3402;

// The `windows` crate does not expose the button style and message constants, so they are
// defined here as in the other panels (the values are from winuser.h).
const BS_AUTOCHECKBOX: u32 = 0x0003;
// A check box that may wrap: `BS_MULTILINE` lets the text take a second line, and `BS_TOP` keeps
// the first line at the top of the rectangle, so every check box starts at the same place.
const BS_MULTILINE: u32 = 0x2000;
const BS_TOP: u32 = 0x0400;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

// 96dpi-based (the panel area ends at `CONTENT_BOTTOM`).
// The first check box is two rows high: its text wraps in German.
const FLASH_CHECK: (i32, i32, i32, i32) = (CONTENT_X, 12, CONTENT_W, 44);
const RESTORE_CHECK: (i32, i32, i32, i32) = (CONTENT_X, 62, CONTENT_W, 20);
const DESC: (i32, i32, i32, i32) = (34, 94, CONTENT_RIGHT - 34, 200);

const ALL_IDS: [i32; 3] = [
    ID_ATTENTION_FLASH_CHECK,
    ID_ATTENTION_RESTORE_CHECK,
    ID_ATTENTION_DESC,
];

/// The panel of the Attention category.
pub struct AttentionPanel {
    container: HWND,
    flash: HWND,
    restore: HWND,
}

/// Whether the check box is checked.
fn is_checked(ctrl: HWND) -> bool {
    // SAFETY: `ctrl` is the valid check box this panel holds.
    let state =
        unsafe { SendMessageW(ctrl, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
    state == BST_CHECKED
}

/// The initial check state on load. `None`/`Some(false)` is unchecked (default = the current
/// behavior).
fn initial_check(value: Option<bool>) -> bool {
    value.unwrap_or(false)
}

/// Creates one check box and sets its initial state.
fn build_check(
    parent: HWND,
    dpi: u32,
    text: &str,
    rect: (i32, i32, i32, i32),
    id: i32,
    checked: bool,
) -> anyhow::Result<HWND> {
    let check = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(text)
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WINDOW_STYLE(BS_AUTOCHECKBOX)
                | WINDOW_STYLE(BS_MULTILINE)
                | WINDOW_STYLE(BS_TOP),
        )
        .rect(rect.0, rect.1, rect.2, rect.3)
        .id(id)
        .build()?;
    // SAFETY: `check` is the valid check box created just above.
    unsafe {
        let state = if checked { BST_CHECKED } else { BST_UNCHECKED };
        SendMessageW(check, BM_SETCHECK, Some(WPARAM(state)), Some(LPARAM(0)));
    }
    Ok(check)
}

/// Creates the controls of the Attention panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let file_operations = config.file_operations.clone().unwrap_or_default();

    let flash = build_check(
        parent,
        dpi,
        &crate::fl!("settings-attention-flash-check"),
        FLASH_CHECK,
        ID_ATTENTION_FLASH_CHECK,
        initial_check(file_operations.attention_flash_taskbar),
    )?;
    let restore = build_check(
        parent,
        dpi,
        &crate::fl!("settings-attention-restore-check"),
        RESTORE_CHECK,
        ID_ATTENTION_RESTORE_CHECK,
        initial_check(file_operations.attention_restore_minimized),
    )?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-attention-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_ATTENTION_DESC)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(AttentionPanel {
        container: parent,
        flash,
        restore,
    }))
}

impl SettingsPanel for AttentionPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write (the convention of `SettingsPanel::write_to_config`). The other keys
        // belong to other panels, so only this panel's 2 keys are touched here.
        let mut file_operations = config.file_operations.clone().unwrap_or_default();
        file_operations.attention_flash_taskbar = Some(is_checked(self.flash));
        file_operations.attention_restore_minimized = Some(is_checked(self.restore));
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
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_ATTENTION_DESC) {
                place(ctrl, DESC);
            }
        }
        place(self.flash, FLASH_CHECK);
        place(self.restore, RESTORE_CHECK);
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

        lc::assert_wrapping_check_fits_in_every_catalog(
            "settings-attention-flash-check",
            FLASH_CHECK.2,
            FLASH_CHECK.3,
        );
        lc::assert_check_fits_in_every_catalog("settings-attention-restore-check", RESTORE_CHECK.2);
        lc::assert_label_fits_in_every_catalog("settings-attention-description", DESC.2, DESC.3);
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            FLASH_CHECK,
            RESTORE_CHECK,
            DESC,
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
