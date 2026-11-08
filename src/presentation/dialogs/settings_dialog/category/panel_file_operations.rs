//! The "File operations > Permissions" panel (#1583). It chooses how copy / move treat the
//! permissions (ACL).
//!
//! The choices have a single source in [`CopyAclChoice`] / [`MoveAclChoice`], not in the display
//! order; the display name is looked up from the type itself with `match`, and the saved value is
//! written by `as_config_str` — if the order and the spelling were written side by side
//! separately, the moment one choice is inserted the labels and the saved values would be swapped,
//! and yet the "index <-> config string round trip" test would stay green because both come from
//! the same array (the shape that actually slipped through in the Icons panel, #1374).
//!
//! **Both defaults are the current behavior.** Permissions have a direction of accident in either
//! choice, so they are rewritten only when the user chooses it (see the documentation of
//! [`crate::domain::acl`]).
//!
//! The timestamp side (preserving folder modification times, #1486, and the comparison tolerance,
//! #1485) is held by [`panel_timestamps`](super::panel_timestamps). Since this makes **two pages
//! that touch the same `[file_operations]`**, both write back with clone-modify-write (the
//! convention of [`SettingsPanel::write_to_config`]) — never stepping on a key they do not own.
//!
//! It was not fit into a single page because the panel area's height was not enough. Against the
//! panel area (`CONTENT_BOTTOM` at 96dpi), the two ACL combos plus the description already use
//! 394px, and the tolerance row
//! (label + numeric input + description) does not fit. This is the same reason and the same shape
//! as #1448 splitting "Confirmations" into two pages.

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::acl::{CopyAclChoice, MoveAclChoice};
use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// Control ids are split into a band of one hundred per panel (the 1500s are icons).
pub const ID_FILEOPS_DESC_LABEL: i32 = 1600;
pub const ID_FILEOPS_COPY_LABEL: i32 = 1601;
pub const ID_FILEOPS_COPY_COMBO: i32 = 1602;
pub const ID_FILEOPS_MOVE_LABEL: i32 = 1603;
pub const ID_FILEOPS_MOVE_COMBO: i32 = 1604;

const CBS_DROPDOWNLIST: u32 = 0x0003;
const CB_ADDSTRING: u32 = 0x0143;
const CB_SETCURSEL: u32 = 0x014E;
const CB_GETCURSEL: u32 = 0x0147;

/// The order of the copy-side combo (the **single source**).
const COPY_CHOICES: [CopyAclChoice; 2] = [CopyAclChoice::Inherit, CopyAclChoice::Preserve];
/// The order of the move-side combo (the **single source**).
const MOVE_CHOICES: [MoveAclChoice; 3] = [
    MoveAclChoice::Keep,
    MoveAclChoice::Reinherit,
    MoveAclChoice::Preserve,
];

/// The display name of one copy-side choice. It is looked up from the choice itself, independent
/// of the order.
fn copy_label(choice: CopyAclChoice) -> String {
    match choice {
        CopyAclChoice::Inherit => crate::fl!("settings-file-operations-copy-acl-inherit"),
        CopyAclChoice::Preserve => crate::fl!("settings-file-operations-copy-acl-preserve"),
    }
}

/// The display name of one move-side choice. The convention is the same as [`copy_label`].
fn move_label(choice: MoveAclChoice) -> String {
    match choice {
        MoveAclChoice::Keep => crate::fl!("settings-file-operations-move-acl-keep"),
        MoveAclChoice::Reinherit => crate::fl!("settings-file-operations-move-acl-reinherit"),
        MoveAclChoice::Preserve => crate::fl!("settings-file-operations-move-acl-preserve"),
    }
}

// The line pitch is 20px at 96dpi. The heights below are the smallest multiples of it that hold
// every catalog: `the_labels_fit_in_every_catalog` measures the text with the real fonts at every
// common DPI, so a longer text fails there instead of being cut off on a real machine.
const DESC: (i32, i32, i32, i32) = (CONTENT_X, 12, CONTENT_W, 160);
const COPY_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 180, CONTENT_W, 20);
// The combo's height includes the drop-down part (the `CBS_DROPDOWNLIST` convention; the closed
// height is automatic).
const COPY_COMBO: (i32, i32, i32, i32) = (CONTENT_X, 202, CONTENT_W, 200);
const MOVE_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 234, CONTENT_W, 20);
const MOVE_COMBO: (i32, i32, i32, i32) = (CONTENT_X, 256, CONTENT_W, 200);

const ALL_IDS: [i32; 5] = [
    ID_FILEOPS_DESC_LABEL,
    ID_FILEOPS_COPY_LABEL,
    ID_FILEOPS_COPY_COMBO,
    ID_FILEOPS_MOVE_LABEL,
    ID_FILEOPS_MOVE_COMBO,
];

/// The Permissions panel.
pub struct FileOperationsPanel {
    container: HWND,
    copy: HWND,
    r#move: HWND,
}

/// Turns the saved spelling into the combo's selected index. An unknown string falls to the
/// default (the same handling as [`CopyAclChoice::from_config_str`]).
fn copy_index(value: Option<&str>) -> usize {
    let resolved = CopyAclChoice::from_config_str(value);
    COPY_CHOICES
        .iter()
        .position(|c| *c == resolved)
        .unwrap_or(0)
}

/// The same thing for the move side.
fn move_index(value: Option<&str>) -> usize {
    let resolved = MoveAclChoice::from_config_str(value);
    MOVE_CHOICES
        .iter()
        .position(|c| *c == resolved)
        .unwrap_or(0)
}

/// Creates one combo, puts `labels` in in order, and selects `selected`.
fn make_combo(
    parent: HWND,
    dpi: u32,
    id: i32,
    rect: (i32, i32, i32, i32),
    labels: impl IntoIterator<Item = String>,
    selected: usize,
) -> anyhow::Result<HWND> {
    let combo = ControlBuilder::new(parent, dpi)
        .class(w!("COMBOBOX"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(CBS_DROPDOWNLIST))
        .rect(rect.0, rect.1, rect.2, rect.3)
        .id(id)
        .build()?;
    for label in labels {
        let wide: Vec<u16> = label.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is NUL-terminated and stays alive during the `SendMessageW` call.
        unsafe {
            SendMessageW(
                combo,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
        }
    }
    // SAFETY: `combo` is the valid combo box created just above.
    unsafe {
        SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(selected)), Some(LPARAM(0)));
    }
    Ok(combo)
}

/// Turns the combo's selected index back into a choice. Out of range (including -1 for no
/// selection) falls to the default.
fn selected<T: Copy + Default>(combo: HWND, choices: &[T]) -> T {
    // SAFETY: `combo` is the valid combo box this panel holds.
    let index = unsafe { SendMessageW(combo, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 };
    usize::try_from(index)
        .ok()
        .and_then(|i| choices.get(i))
        .copied()
        .unwrap_or_default()
}

/// Creates the controls of the Permissions panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let file_operations = config.file_operations.clone().unwrap_or_default();

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-file-operations-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_FILEOPS_DESC_LABEL)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-file-operations-copy-acl-label"))
        .rect(COPY_LABEL.0, COPY_LABEL.1, COPY_LABEL.2, COPY_LABEL.3)
        .id(ID_FILEOPS_COPY_LABEL)
        .build()?;

    let copy = make_combo(
        parent,
        dpi,
        ID_FILEOPS_COPY_COMBO,
        COPY_COMBO,
        COPY_CHOICES.map(copy_label),
        copy_index(file_operations.copy_acl.as_deref()),
    )?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-file-operations-move-acl-label"))
        .rect(MOVE_LABEL.0, MOVE_LABEL.1, MOVE_LABEL.2, MOVE_LABEL.3)
        .id(ID_FILEOPS_MOVE_LABEL)
        .build()?;

    let r#move = make_combo(
        parent,
        dpi,
        ID_FILEOPS_MOVE_COMBO,
        MOVE_COMBO,
        MOVE_CHOICES.map(move_label),
        move_index(file_operations.move_acl.as_deref()),
    )?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(FileOperationsPanel {
        container: parent,
        copy,
        r#move,
    }))
}

impl SettingsPanel for FileOperationsPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write (the convention of `SettingsPanel::write_to_config`).
        // `panel_timestamps` also touches the same section, so **only the keys this panel owns**
        // are rewritten.
        let mut file_operations = config.file_operations.clone().unwrap_or_default();
        file_operations.copy_acl = Some(
            selected::<CopyAclChoice>(self.copy, &COPY_CHOICES)
                .as_config_str()
                .to_string(),
        );
        file_operations.move_acl = Some(
            selected::<MoveAclChoice>(self.r#move, &MOVE_CHOICES)
                .as_config_str()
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
                (ID_FILEOPS_DESC_LABEL, DESC),
                (ID_FILEOPS_COPY_LABEL, COPY_LABEL),
                (ID_FILEOPS_MOVE_LABEL, MOVE_LABEL),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        place(self.copy, COPY_COMBO);
        place(self.r#move, MOVE_COMBO);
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
            "settings-file-operations-description",
            DESC.2,
            DESC.3,
        );
        lc::assert_line_fits_in_every_catalog(
            "settings-file-operations-copy-acl-label",
            COPY_LABEL.2,
            0,
        );
        lc::assert_line_fits_in_every_catalog(
            "settings-file-operations-move-acl-label",
            MOVE_LABEL.2,
            0,
        );
        lc::assert_combo_item_fits_in_every_catalog(
            "settings-file-operations-copy-acl-inherit",
            COPY_COMBO.2,
        );
        lc::assert_combo_item_fits_in_every_catalog(
            "settings-file-operations-copy-acl-preserve",
            COPY_COMBO.2,
        );
        lc::assert_combo_item_fits_in_every_catalog(
            "settings-file-operations-move-acl-keep",
            COPY_COMBO.2,
        );
        lc::assert_combo_item_fits_in_every_catalog(
            "settings-file-operations-move-acl-reinherit",
            COPY_COMBO.2,
        );
        lc::assert_combo_item_fits_in_every_catalog(
            "settings-file-operations-move-acl-preserve",
            COPY_COMBO.2,
        );
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            DESC,
            COPY_LABEL,
            (COPY_COMBO.0, COPY_COMBO.1, COPY_COMBO.2, 24),
            MOVE_LABEL,
            (MOVE_COMBO.0, MOVE_COMBO.1, MOVE_COMBO.2, 24),
        ]);
    }

    /// The combo's order and the config string round-trip one to one. If the order and the saved
    /// value were written separately, the moment one choice is inserted a different setting would
    /// be saved.
    #[test]
    fn choice_index_and_config_string_round_trip() {
        for (index, choice) in COPY_CHOICES.iter().enumerate() {
            assert_eq!(
                copy_index(Some(choice.as_config_str())),
                index,
                "{choice:?}"
            );
        }
        for (index, choice) in MOVE_CHOICES.iter().enumerate() {
            assert_eq!(
                move_index(Some(choice.as_config_str())),
                index,
                "{choice:?}"
            );
        }
    }

    /// An unset or unknown spelling selects the first entry (= the current behavior). This pins
    /// **the fact that the first entry is the current behavior** — if the order is swapped, the
    /// transfers of a user who never touched the settings start rewriting permissions.
    #[test]
    fn the_first_choice_is_the_current_behaviour() {
        assert_eq!(copy_index(None), 0);
        assert_eq!(copy_index(Some("bogus")), 0);
        assert_eq!(move_index(None), 0);
        assert_eq!(move_index(Some("bogus")), 0);
        assert_eq!(COPY_CHOICES[0], CopyAclChoice::Inherit);
        assert_eq!(MOVE_CHOICES[0], MoveAclChoice::Keep);
        assert!(COPY_CHOICES[0].action().is_noop());
        assert!(MOVE_CHOICES[0].action().is_noop());
    }

    /// A value already in the settings becomes the combo's initial selection.
    #[test]
    fn saved_values_select_their_own_entry() {
        let saved = FileOperationsConfig {
            flatten_separator: None,
            copy_acl: Some(CopyAclChoice::Preserve.as_config_str().to_string()),
            move_acl: Some(MoveAclChoice::Reinherit.as_config_str().to_string()),
            preserve_dir_timestamps: None,
            parallel_transfers: None,
            verify_after_copy: None,
            verify_after_move: None,
            attention_flash_taskbar: None,
            attention_restore_minimized: None,
            paste_name_format: None,
            clipboard_history_size: None,
            unattended: None,
            timestamp_tolerance_secs: None,
            virtual_trash_days: None,
            virtual_trash_max_mb: None,
            operation_log_max_entries: None,
        };
        assert_eq!(copy_index(saved.copy_acl.as_deref()), 1);
        assert_eq!(move_index(saved.move_acl.as_deref()), 1);
    }

    /// `"preserve"` is the third entry of the move combo: reading it selects index 2, and the
    /// entry at index 2 saves as `"preserve"`.
    #[test]
    fn move_preserve_is_the_third_entry() {
        assert_eq!(move_index(Some("preserve")), 2);
        assert_eq!(MOVE_CHOICES[2], MoveAclChoice::Preserve);
        assert_eq!(MOVE_CHOICES[2].as_config_str(), "preserve");
    }
}
