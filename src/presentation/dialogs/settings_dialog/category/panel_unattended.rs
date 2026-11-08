//! The "Confirmations > Unattended" panel (#1448).
//!
//! It decides in advance what to do when a copy / move runs into an item with the same name, and
//! lets the job run without showing a confirmation dialog. It is kept apart from the "File
//! operations" panel because that one holds the settings for "what to preserve while carrying"
//! (permissions, folder modification times), while this one is about "where to stop and ask".
//!
//! **"Confirmations" is a group**, and under it the side that **adds** confirmations
//! ([`panel_confirm_before`](super::panel_confirm_before), #1484) and the side that **removes**
//! them (this one) sit next to each other. It was not fit into a single panel because the height
//! was not enough (the panel area is `PANEL_H` high, controls end at `CONTENT_BOTTOM`, and the
//! unattended mode alone uses 378px);
//! putting them **under the same branch** keeps #1448's point that "if the settings that add and
//! the settings that remove confirmations are in different places, the user finds only one of
//! them".
//!
//! The order of the choices has a single source in [`UnattendedPolicy::CHOICES`] (shared with the
//! "Conflict" combo of the destination input dialog, #2017); the display name is looked up from
//! the type itself with `match`, and the saved value is written by `as_config_str` (the same
//! convention as the "File operations" panel. If the order and the spelling were written side by
//! side separately, the moment one choice is inserted the labels and the saved values would be
//! swapped, and yet the "index <-> config string round trip" test would stay green because both
//! come from the same array).
//!
//! **The default is "Ask (default)" = the current behavior.** If this fell to overwrite, the copies
//! of a user who never touched the settings would silently destroy existing items.

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::domain::job_ui::UnattendedPolicy;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// Control ids are split into a band per panel (the 1600s are file operations, the 1800s the
// editor).
pub const ID_CONFIRM_DESC_LABEL: i32 = 1900;
pub const ID_CONFIRM_UNATTENDED_LABEL: i32 = 1901;
pub const ID_CONFIRM_UNATTENDED_COMBO: i32 = 1902;
pub const ID_CONFIRM_UNATTENDED_DESC: i32 = 1903;

const CBS_DROPDOWNLIST: u32 = 0x0003;
const CB_ADDSTRING: u32 = 0x0143;
const CB_SETCURSEL: u32 = 0x014E;
const CB_GETCURSEL: u32 = 0x0147;

/// The display name of one choice. It is looked up from the choice itself, independent of the
/// order.
fn choice_label(choice: Option<UnattendedPolicy>) -> String {
    match choice {
        None => crate::fl!("settings-confirm-automation-unattended-off"),
        Some(UnattendedPolicy::Overwrite) => {
            crate::fl!("settings-confirm-automation-unattended-overwrite")
        }
        Some(UnattendedPolicy::Skip) => crate::fl!("settings-confirm-automation-unattended-skip"),
        Some(UnattendedPolicy::KeepBoth) => {
            crate::fl!("settings-confirm-automation-unattended-keep-both")
        }
        Some(UnattendedPolicy::KeepNewer) => {
            crate::fl!("settings-confirm-automation-unattended-newer")
        }
    }
}

// The line pitch is 20px at 96dpi. The heights below are the smallest multiples of it that hold
// every catalog: `the_labels_fit_in_every_catalog` measures the text with the real fonts at every
// common DPI, so a longer text fails there instead of being cut off on a real machine.
const DESC: (i32, i32, i32, i32) = (CONTENT_X, 12, CONTENT_W, 100);
// **Room for 2 lines.** The en text (`Unattended mode (what to do when an item has the same name)`)
// is the longest in this panel, and in the measurement (144DPI / Yu Gothic UI) it fit in exactly 1
// line in width but with **0px of slack**. If a few characters are added to the text, or on a
// setup where the UI font is one size larger, it becomes 2 lines, and STATIC silently clips the
// overflowing line.
const UNATTENDED_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 120, CONTENT_W, 40);
// The combo's height includes the drop-down part (the `CBS_DROPDOWNLIST` convention; the closed
// height is automatic).
const UNATTENDED_COMBO: (i32, i32, i32, i32) = (CONTENT_X, 164, CONTENT_W, 200);
// The description sits below the combo, leaving room for its **closed** height. It gets room for
// **9 lines** — the en text measured 8 lines (144DPI / Yu Gothic UI), and with room for 7 lines
// (=140) the last word was cut off. ja is 6 lines, so **you cannot notice it by looking only at
// Japanese**. STATIC does not draw the leftover height, but it silently cuts lines that do not fit.
const UNATTENDED_DESC: (i32, i32, i32, i32) = (CONTENT_X, 198, CONTENT_W, 180);

const ALL_IDS: [i32; 4] = [
    ID_CONFIRM_DESC_LABEL,
    ID_CONFIRM_UNATTENDED_LABEL,
    ID_CONFIRM_UNATTENDED_COMBO,
    ID_CONFIRM_UNATTENDED_DESC,
];

/// The panel of the Unattended category.
pub struct UnattendedPanel {
    container: HWND,
    unattended: HWND,
}

/// Turns the saved spelling into the combo's selected index. An unknown string falls to the first
/// entry (Ask) (the same handling as [`UnattendedPolicy::from_config_str`]).
fn unattended_index(value: Option<&str>) -> usize {
    let resolved = UnattendedPolicy::from_config_str(value);
    UnattendedPolicy::CHOICES
        .iter()
        .position(|c| *c == resolved)
        .unwrap_or(0)
}

/// Creates the controls of the Unattended panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let file_operations = config.file_operations.clone().unwrap_or_default();

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-confirm-automation-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_CONFIRM_DESC_LABEL)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-confirm-automation-unattended-label"))
        .rect(
            UNATTENDED_LABEL.0,
            UNATTENDED_LABEL.1,
            UNATTENDED_LABEL.2,
            UNATTENDED_LABEL.3,
        )
        .id(ID_CONFIRM_UNATTENDED_LABEL)
        .build()?;

    let unattended = ControlBuilder::new(parent, dpi)
        .class(w!("COMBOBOX"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(CBS_DROPDOWNLIST))
        .rect(
            UNATTENDED_COMBO.0,
            UNATTENDED_COMBO.1,
            UNATTENDED_COMBO.2,
            UNATTENDED_COMBO.3,
        )
        .id(ID_CONFIRM_UNATTENDED_COMBO)
        .build()?;
    for choice in UnattendedPolicy::CHOICES {
        let wide: Vec<u16> = choice_label(choice)
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` is NUL-terminated and stays alive during the `SendMessageW` call.
        unsafe {
            SendMessageW(
                unattended,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
        }
    }
    // SAFETY: `unattended` is the valid combo box created just above.
    unsafe {
        SendMessageW(
            unattended,
            CB_SETCURSEL,
            Some(WPARAM(unattended_index(
                file_operations.unattended.as_deref(),
            ))),
            Some(LPARAM(0)),
        );
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!(
            "settings-confirm-automation-unattended-description"
        ))
        .rect(
            UNATTENDED_DESC.0,
            UNATTENDED_DESC.1,
            UNATTENDED_DESC.2,
            UNATTENDED_DESC.3,
        )
        .id(ID_CONFIRM_UNATTENDED_DESC)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(UnattendedPanel {
        container: parent,
        unattended,
    }))
}

impl SettingsPanel for UnattendedPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write (the convention of `SettingsPanel::write_to_config`). The "File
        // operations" panel also touches the same `[file_operations]`, so this does not depend on
        // the scan order.
        let mut file_operations = config.file_operations.clone().unwrap_or_default();
        // SAFETY: `self.unattended` is the valid combo box this panel holds.
        let index = unsafe {
            SendMessageW(
                self.unattended,
                CB_GETCURSEL,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            )
            .0
        };
        // Out of range (including -1 for no selection) falls to the first entry = Ask.
        let choice = usize::try_from(index)
            .ok()
            .and_then(|i| UnattendedPolicy::CHOICES.get(i))
            .copied()
            .unwrap_or(None);
        file_operations.unattended = Some(
            choice
                .map(UnattendedPolicy::as_config_str)
                .unwrap_or(UnattendedPolicy::OFF)
                .to_string(),
        );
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
            for (id, rect) in [
                (ID_CONFIRM_DESC_LABEL, DESC),
                (ID_CONFIRM_UNATTENDED_LABEL, UNATTENDED_LABEL),
                (ID_CONFIRM_UNATTENDED_DESC, UNATTENDED_DESC),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        place(self.unattended, UNATTENDED_COMBO);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::FileOperationsConfig;

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_label_fits_in_every_catalog(
            "settings-confirm-automation-description",
            DESC.2,
            DESC.3,
        );
        lc::assert_label_fits_in_every_catalog(
            "settings-confirm-automation-unattended-label",
            UNATTENDED_LABEL.2,
            UNATTENDED_LABEL.3,
        );
        lc::assert_label_fits_in_every_catalog(
            "settings-confirm-automation-unattended-description",
            UNATTENDED_DESC.2,
            UNATTENDED_DESC.3,
        );
        lc::assert_combo_item_fits_in_every_catalog(
            "settings-confirm-automation-unattended-off",
            UNATTENDED_COMBO.2,
        );
        lc::assert_combo_item_fits_in_every_catalog(
            "settings-confirm-automation-unattended-overwrite",
            UNATTENDED_COMBO.2,
        );
        lc::assert_combo_item_fits_in_every_catalog(
            "settings-confirm-automation-unattended-skip",
            UNATTENDED_COMBO.2,
        );
        lc::assert_combo_item_fits_in_every_catalog(
            "settings-confirm-automation-unattended-keep-both",
            UNATTENDED_COMBO.2,
        );
        lc::assert_combo_item_fits_in_every_catalog(
            "settings-confirm-automation-unattended-newer",
            UNATTENDED_COMBO.2,
        );
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            DESC,
            UNATTENDED_LABEL,
            (
                UNATTENDED_COMBO.0,
                UNATTENDED_COMBO.1,
                UNATTENDED_COMBO.2,
                24,
            ),
            UNATTENDED_DESC,
        ]);
    }

    /// The combo's order and the config string round-trip one to one. If the order and the saved
    /// value were written separately, the moment one choice is inserted a different policy would
    /// be saved.
    #[test]
    fn choice_index_and_config_string_round_trip() {
        for (index, choice) in UnattendedPolicy::CHOICES.iter().enumerate() {
            let spelling = choice
                .map(UnattendedPolicy::as_config_str)
                .unwrap_or(UnattendedPolicy::OFF);
            assert_eq!(unattended_index(Some(spelling)), index, "{choice:?}");
        }
    }

    /// An unset or unknown spelling selects the first entry (= Ask). This pins **the fact that the
    /// first entry is the current behavior** — if the order is swapped, the copies of a user who
    /// never touched the settings start silently overwriting.
    #[test]
    fn the_first_choice_is_the_current_behaviour() {
        assert_eq!(unattended_index(None), 0);
        assert_eq!(unattended_index(Some("bogus")), 0);
        assert_eq!(
            UnattendedPolicy::CHOICES[0],
            None,
            "the first entry must be \"Ask\""
        );
    }

    /// A value already in the settings becomes the combo's initial selection.
    #[test]
    fn saved_values_select_their_own_entry() {
        let saved = FileOperationsConfig {
            flatten_separator: None,
            copy_acl: None,
            move_acl: None,
            preserve_dir_timestamps: None,
            parallel_transfers: None,
            verify_after_copy: None,
            verify_after_move: None,
            attention_flash_taskbar: None,
            attention_restore_minimized: None,
            paste_name_format: None,
            clipboard_history_size: None,
            unattended: Some(UnattendedPolicy::KeepNewer.as_config_str().to_string()),
            timestamp_tolerance_secs: None,
            virtual_trash_days: None,
            virtual_trash_max_mb: None,
            operation_log_max_entries: None,
        };
        assert_eq!(
            unattended_index(saved.unattended.as_deref()),
            UnattendedPolicy::CHOICES.len() - 1
        );
    }

    /// Each choice has its own display name. If the same text appears twice, the user saves the
    /// settings without knowing which one they chose (a mis-copied i18n key shows up in this
    /// form).
    #[test]
    fn every_choice_has_its_own_label() {
        let labels: Vec<String> = UnattendedPolicy::CHOICES
            .iter()
            .map(|c| choice_label(*c))
            .collect();
        let unique: std::collections::BTreeSet<&String> = labels.iter().collect();
        assert_eq!(unique.len(), labels.len(), "{labels:?}");
    }
}
