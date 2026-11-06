//! The "File operations > Verification" panel (#1387 / #2621). It chooses the **default** for
//! whether to read back the source and the destination and check them, after a copy and before a
//! move deletes the source.
//!
//! It is a page that touches the **same `[file_operations]` section** as
//! [`panel_parallel`](super::panel_parallel) and others, so the write-back is clone-modify-write
//! (the convention of [`SettingsPanel::write_to_config`]) and rewrites only the keys this panel
//! owns.
//!
//! # Why the default is off
//!
//! Verification adds to the transfer time by the amount of the read-back. It is enabled only when
//! the user chooses it, and it can be switched per operation in the destination input dialog.

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_RIGHT, CONTENT_W, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// Control ids are split into a band of one hundred per panel (up to the 3200s is used).
pub const ID_VERIFY_CHECK: i32 = 3300;
pub const ID_VERIFY_DESC: i32 = 3301;
pub const ID_VERIFY_MOVE_CHECK: i32 = 3302;

// The `windows` crate does not expose the button style and message constants, so they are
// defined here as in the other panels (the values are from winuser.h).
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

// 96dpi-based. The description is expected to take around 8 lines in en (see the calibration note
// "about 63 en characters per line" in `panel_timestamps.rs`).
const CHECK: (i32, i32, i32, i32) = (16, 12, CONTENT_W, 20);
const MOVE_CHECK: (i32, i32, i32, i32) = (16, 36, CONTENT_W, 20);
const DESC: (i32, i32, i32, i32) = (34, 62, CONTENT_RIGHT - 34, 220);

const ALL_IDS: [i32; 3] = [ID_VERIFY_CHECK, ID_VERIFY_DESC, ID_VERIFY_MOVE_CHECK];

/// The panel of the Verification category.
pub struct VerifyPanel {
    container: HWND,
    check: HWND,
    move_check: HWND,
}

/// Whether the check box is checked.
fn is_checked(ctrl: HWND) -> bool {
    // SAFETY: `ctrl` is the valid check box this panel holds.
    let state =
        unsafe { SendMessageW(ctrl, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
    state == BST_CHECKED
}

/// The initial check state on load. `None`/`Some(false)` is unchecked (default = no verification).
fn initial_check(value: Option<bool>) -> bool {
    value.unwrap_or(false)
}

/// Writes the check state to `[file_operations] verify_after_copy` (clone-modify-write). Other
/// keys are kept as they are. It is split out of `write_to_config` so that it can be measured
/// without a window.
fn apply_check(config: &mut Config, checked: bool) {
    let mut file_operations = config.file_operations.clone().unwrap_or_default();
    file_operations.verify_after_copy = Some(checked);
    config.file_operations = Some(file_operations);
}

/// Writes the check state to `[file_operations] verify_after_move` (#2621, the same
/// clone-modify-write as `apply_check`).
fn apply_move_check(config: &mut Config, checked: bool) {
    let mut file_operations = config.file_operations.clone().unwrap_or_default();
    file_operations.verify_after_move = Some(checked);
    config.file_operations = Some(file_operations);
}

/// Creates the controls of the Verification panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let file_operations = config.file_operations.clone().unwrap_or_default();

    let check = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-verify-check"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(CHECK.0, CHECK.1, CHECK.2, CHECK.3)
        .id(ID_VERIFY_CHECK)
        .build()?;
    // SAFETY: `check` is the valid check box created just above.
    unsafe {
        let state = if initial_check(file_operations.verify_after_copy) {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(check, BM_SETCHECK, Some(WPARAM(state)), Some(LPARAM(0)));
    }

    let move_check = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-verify-move-check"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(MOVE_CHECK.0, MOVE_CHECK.1, MOVE_CHECK.2, MOVE_CHECK.3)
        .id(ID_VERIFY_MOVE_CHECK)
        .build()?;
    // SAFETY: `move_check` is the valid check box created just above.
    unsafe {
        let state = if initial_check(file_operations.verify_after_move) {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(
            move_check,
            BM_SETCHECK,
            Some(WPARAM(state)),
            Some(LPARAM(0)),
        );
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-verify-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_VERIFY_DESC)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(VerifyPanel {
        container: parent,
        check,
        move_check,
    }))
}

impl SettingsPanel for VerifyPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write (the convention of `SettingsPanel::write_to_config`). The other keys
        // (permissions, timestamps, parallel execution) belong to their own panels, so they are
        // not touched here.
        apply_check(config, is_checked(self.check));
        apply_move_check(config, is_checked(self.move_check));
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
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_VERIFY_DESC) {
                place(ctrl, DESC);
            }
        }
        place(self.check, CHECK);
        place(self.move_check, MOVE_CHECK);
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

        lc::assert_check_fits_in_every_catalog("settings-verify-check", CHECK.2);
        lc::assert_check_fits_in_every_catalog("settings-verify-move-check", MOVE_CHECK.2);
        lc::assert_label_fits_in_every_catalog("settings-verify-description", DESC.2, DESC.3);
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            CHECK, MOVE_CHECK, DESC,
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

    /// The write-back changes only its own key. Both true and false come out as the saved value,
    /// and the fields held by the neighboring pages (parallel execution and so on) are not erased.
    #[test]
    fn apply_check_writes_only_its_own_key() {
        use crate::domain::config::FileOperationsConfig;
        let mut config = Config {
            file_operations: Some(FileOperationsConfig {
                parallel_transfers: Some(true),
                copy_acl: Some("preserve".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        apply_check(&mut config, true);
        let saved = config.file_operations.clone().unwrap();
        assert_eq!(saved.verify_after_copy, Some(true));
        assert_eq!(saved.parallel_transfers, Some(true));
        assert_eq!(saved.copy_acl.as_deref(), Some("preserve"));

        apply_check(&mut config, false);
        let saved = config.file_operations.unwrap();
        assert_eq!(saved.verify_after_copy, Some(false));
        assert_eq!(saved.parallel_transfers, Some(true));
    }

    /// The move's write-back (#2621) also changes only its own key. The copy side's value and the
    /// neighboring pages' fields are not erased, and the copy side's write-back does not drag the
    /// move side along either.
    #[test]
    fn apply_move_check_writes_only_its_own_key() {
        use crate::domain::config::FileOperationsConfig;
        let mut config = Config {
            file_operations: Some(FileOperationsConfig {
                parallel_transfers: Some(true),
                verify_after_copy: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        apply_move_check(&mut config, true);
        let saved = config.file_operations.clone().unwrap();
        assert_eq!(saved.verify_after_move, Some(true));
        assert_eq!(saved.verify_after_copy, Some(true));
        assert_eq!(saved.parallel_transfers, Some(true));

        apply_move_check(&mut config, false);
        let saved = config.file_operations.clone().unwrap();
        assert_eq!(saved.verify_after_move, Some(false));
        assert_eq!(saved.verify_after_copy, Some(true));

        apply_check(&mut config, false);
        let saved = config.file_operations.unwrap();
        assert_eq!(saved.verify_after_copy, Some(false));
        assert_eq!(saved.verify_after_move, Some(false));
    }
}
