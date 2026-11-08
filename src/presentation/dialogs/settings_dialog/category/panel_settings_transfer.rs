//! The "Backup" panel (#1504). It exports the whole set of settings to an archive /
//! imports it from one.
//!
//! It holds two **operations that run on the spot**, not a panel that edits values. Therefore
//! [`SettingsPanel::write_to_config`] does nothing — the operations here take effect on the files
//! at the moment the button is pressed.
//!
//! # Close the dialog after importing
//!
//! Each panel holds in its controls the values from when the dialog was opened, and OK runs in the
//! order "reload the settings → run `write_to_config` of every panel → save". If OK is pressed as
//! it is after an import, **the values from before the import are written back over it** (the
//! theme, the font and the cloud — what the panels hold is the old side). When an
//! import succeeds, the dialog is closed on the spot so that no state is left in which OK can be
//! pressed.
//!
//! # What is exported is the settings on disk
//!
//! The export reads `config.toml` / `tags.toml` as they are. Therefore changes made in this dialog
//! and not yet confirmed with OK are not included. The description text says so.
//!
//! The operations themselves (file selection, confirmation, result display) are placed in
//! [`settings_transfer`](crate::presentation::dialogs::settings_transfer) — to share the same flow
//! as the commands from the menu / the command palette.

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_READONLY, GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
    WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

use crate::infrastructure::app_paths;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;
use crate::presentation::dialogs::settings_transfer;

// Control ids are split into a band of one hundred per panel (the 1200s are in use by migemo).
pub const ID_ST_DESC_LABEL: i32 = 1300;
pub const ID_ST_BTN_EXPORT: i32 = 1301;
pub const ID_ST_BTN_IMPORT: i32 = 1302;
pub const ID_ST_LOCATION_LABEL: i32 = 1303;
pub const ID_ST_LOCATION_EDIT: i32 = 1304;

// The height is decided by **the language whose text takes the most space**. The line pitch is
// 20px at 96dpi (the same as #867 / #864). The description takes 5 lines in Japanese, so room for
// 5 lines plus a margin is reserved.
const DESC: (i32, i32, i32, i32) = (CONTENT_X, 12, CONTENT_W, 140);
const BTN_EXPORT: (i32, i32, i32, i32) = (CONTENT_X, 160, 140, 30);
const BTN_IMPORT: (i32, i32, i32, i32) = (164, 160, 140, 30);
const LOCATION_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 204, CONTENT_W, 20);
const LOCATION_EDIT: (i32, i32, i32, i32) = (CONTENT_X, 228, CONTENT_W, 24);

const ALL_IDS: [i32; 5] = [
    ID_ST_DESC_LABEL,
    ID_ST_BTN_EXPORT,
    ID_ST_BTN_IMPORT,
    ID_ST_LOCATION_LABEL,
    ID_ST_LOCATION_EDIT,
];

/// The panel of the "Backup" category.
pub struct SettingsTransferPanel {
    container: HWND,
}

/// Creates the controls of the panel.
pub fn create(parent: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<Box<dyn SettingsPanel>> {
    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-transfer-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_ST_DESC_LABEL)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-transfer-export-button"))
        .rect(BTN_EXPORT.0, BTN_EXPORT.1, BTN_EXPORT.2, BTN_EXPORT.3)
        .id(ID_ST_BTN_EXPORT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-transfer-import-button"))
        // The second in the band. This keeps the Win32 convention that lets the arrow keys move to
        // the neighboring button (#1697).
        .group_member(GroupMember::Button)
        .rect(BTN_IMPORT.0, BTN_IMPORT.1, BTN_IMPORT.2, BTN_IMPORT.3)
        .id(ID_ST_BTN_IMPORT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-transfer-location-label"))
        .rect(
            LOCATION_LABEL.0,
            LOCATION_LABEL.1,
            LOCATION_LABEL.2,
            LOCATION_LABEL.3,
        )
        .id(ID_ST_LOCATION_LABEL)
        .build()?;

    // The location is shown in a read-only EDIT. With a STATIC it could be neither selected nor
    // copied, and a user who "wants to open it in Explorer" would have to copy the path by hand.
    ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&app_paths::data_dir().display().to_string())
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WINDOW_STYLE(ES_AUTOHSCROLL as u32)
                | WINDOW_STYLE(ES_READONLY as u32),
        )
        .rect(
            LOCATION_EDIT.0,
            LOCATION_EDIT.1,
            LOCATION_EDIT.2,
            LOCATION_EDIT.3,
        )
        .id(ID_ST_LOCATION_EDIT)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(SettingsTransferPanel { container: parent }))
}

impl SettingsPanel for SettingsTransferPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn reposition(&self, dpi: u32) {
        for (id, r) in [
            (ID_ST_DESC_LABEL, DESC),
            (ID_ST_BTN_EXPORT, BTN_EXPORT),
            (ID_ST_BTN_IMPORT, BTN_IMPORT),
            (ID_ST_LOCATION_LABEL, LOCATION_LABEL),
            (ID_ST_LOCATION_EDIT, LOCATION_EDIT),
        ] {
            if let Ok(ctrl) = unsafe { GetDlgItem(Some(self.container), id) } {
                unsafe {
                    let _ = SetWindowPos(
                        ctrl,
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
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }

    fn forwards_commands(&self) -> bool {
        true
    }

    fn on_command(&self, window: HWND, id: i32, _code: u32) -> bool {
        match id {
            ID_ST_BTN_EXPORT => {
                settings_transfer::run_export(window);
                true
            }
            ID_ST_BTN_IMPORT => {
                if settings_transfer::run_import(window) {
                    // Once imported, close here. If a state in which OK can be pressed were left,
                    // the old values the panels hold would be written back over the imported
                    // settings (see the module documentation).
                    DialogHelper::restore_parent_and_close(window);
                    // Apply it after the dialog is closed. It includes rebuilding the tree and
                    // switching the pane configuration, so it is not run while a modal is up.
                    // To all windows (#798; the same reason as `SettingsChanged`).
                    crate::presentation::windows::window_registry::broadcast(|| {
                        crate::presentation::windows::main_window::app_message::AppMessage::SettingsImported
                    });
                }
                true
            }
            _ => false,
        }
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

        lc::assert_label_fits_in_every_catalog("settings-transfer-description", DESC.2, DESC.3);
        lc::assert_button_fits_in_every_catalog("settings-transfer-export-button", BTN_EXPORT.2);
        lc::assert_button_fits_in_every_catalog("settings-transfer-import-button", BTN_IMPORT.2);
        lc::assert_line_fits_in_every_catalog(
            "settings-transfer-location-label",
            LOCATION_LABEL.2,
            0,
        );
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            DESC,
            BTN_EXPORT,
            BTN_IMPORT,
            LOCATION_LABEL,
            LOCATION_EDIT,
        ]);
    }
}
