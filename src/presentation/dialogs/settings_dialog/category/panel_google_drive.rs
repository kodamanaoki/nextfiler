//! The panel of the Google Drive category.
//!
//! It puts the credentials (BYO credentials) and the **export formats of the native formats**
//! (#1885) on one page. Both write to the `[google_drive]` section, so splitting the panel would
//! make two places clone-modify-write the same table (the convention of
//! [`SettingsPanel::write_to_config`]).
//!
//! The order, the stored strings and the display names of the format combos all come from the one
//! declaration in `domain::google_export` ([`ExportFormatChoice`]). **The index of the order is
//! not copied** — the stored value would drift the moment one entry was inserted into the order
//! (the same shape as #1344). The 4 combos differ only in kind and are built the same way, so the
//! single [`format_combo`] / [`selected_format`] is run with a type argument.

use std::cell::RefCell;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_PASSWORD, GetWindowTextLengthW, GetWindowTextW, SendMessageW, WINDOW_STYLE,
    WS_BORDER, WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::domain::google_export::{
    DocumentFormat, DrawingFormat, ExportFormatChoice, PresentationFormat, SpreadsheetFormat,
};
use crate::infrastructure::auth::dpapi_secret_store::{
    DpapiSecretStore, SECRET_KEY_GOOGLE_DRIVE_CLIENT_SECRET, legacy_secret_to_keep, load_or_legacy,
};
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

pub const ID_GD_DESC_LABEL: i32 = 800;
pub const ID_GD_CLIENT_ID_LABEL: i32 = 801;
pub const ID_GD_CLIENT_ID_EDIT: i32 = 802;
pub const ID_GD_CLIENT_SECRET_LABEL: i32 = 803;
pub const ID_GD_CLIENT_SECRET_EDIT: i32 = 804;
// The export formats (#1885) start **from 820**. Adding them as a continuation of the credentials
// (805 onward) would cut into the Box panel at 810–814 — the "split bands per panel" convention
// looks like a 100-number split, but in fact Google Drive is at 800 and Box at 810, **adjacent at
// 10-number steps**. This was noticed only after running `EnumChildWindows` on a real machine (a
// STATIC and a COMBOBOX with the same id were lined up in one dialog). The duplication itself is
// pinned by `panel_control_ids_are_unique` in `settings_category_doc_test`.
pub const ID_GD_EXPORT_DESC_LABEL: i32 = 820;
pub const ID_GD_EXPORT_DOCUMENT_LABEL: i32 = 821;
pub const ID_GD_EXPORT_DOCUMENT_COMBO: i32 = 822;
pub const ID_GD_EXPORT_SPREADSHEET_LABEL: i32 = 823;
pub const ID_GD_EXPORT_SPREADSHEET_COMBO: i32 = 824;
pub const ID_GD_EXPORT_PRESENTATION_LABEL: i32 = 825;
pub const ID_GD_EXPORT_PRESENTATION_COMBO: i32 = 826;
pub const ID_GD_EXPORT_DRAWING_LABEL: i32 = 827;
pub const ID_GD_EXPORT_DRAWING_COMBO: i32 = 828;

const ALL_IDS: [i32; 14] = [
    ID_GD_DESC_LABEL,
    ID_GD_CLIENT_ID_LABEL,
    ID_GD_CLIENT_ID_EDIT,
    ID_GD_CLIENT_SECRET_LABEL,
    ID_GD_CLIENT_SECRET_EDIT,
    ID_GD_EXPORT_DESC_LABEL,
    ID_GD_EXPORT_DOCUMENT_LABEL,
    ID_GD_EXPORT_DOCUMENT_COMBO,
    ID_GD_EXPORT_SPREADSHEET_LABEL,
    ID_GD_EXPORT_SPREADSHEET_COMBO,
    ID_GD_EXPORT_PRESENTATION_LABEL,
    ID_GD_EXPORT_PRESENTATION_COMBO,
    ID_GD_EXPORT_DRAWING_LABEL,
    ID_GD_EXPORT_DRAWING_COMBO,
];

const CBS_DROPDOWNLIST: u32 = 0x0003;
const CB_ADDSTRING: u32 = 0x0143;
const CB_SETCURSEL: u32 = 0x014E;
const CB_GETCURSEL: u32 = 0x0147;

// The rectangles of the credential rows (at 96 DPI, `(x, y, width, height)`). **`create` and
// `reposition` both look at these constants**, so one of them cannot be fixed without the other.
const DESC: (i32, i32, i32, i32) = (CONTENT_X, 12, CONTENT_W, 56);
const CLIENT_ID_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 80, 200, 20);
const CLIENT_ID_EDIT: (i32, i32, i32, i32) = (CONTENT_X, 104, CONTENT_W, 24);
const SECRET_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 140, 200, 20);
const SECRET_EDIT: (i32, i32, i32, i32) = (CONTENT_X, 164, CONTENT_W, 24);

/// The description label of the export formats (based on 96 DPI). It starts below the credential
/// input fields.
///
/// **It takes the height of 3 lines.** A `STATIC` wraps (#967) but a line that sticks out is not
/// drawn, so if it falls short the end of the description — the **caveat worth knowing before
/// choosing**, that CSV / TSV become only the first sheet — silently vanishes. The leftover height
/// is just blank and harmless (the same idea as the general cloud description taking 56px for 2
/// lines).
const EXPORT_DESC: (i32, i32, i32, i32) = (CONTENT_X, 200, CONTENT_W, 66);
/// The y coordinate of one format row (based on 96 DPI). Document / Spreadsheet / Slides /
/// Drawing.
///
/// The bottom edge of the closed combo in the last row (368 + 24) fits short of the bottom of the
/// content frame (`CONTENT_BOTTOM`).
const EXPORT_ROW_Y: [i32; 4] = [272, 304, 336, 368];
/// The rectangle of a label (x, width, height). y is [`EXPORT_ROW_Y`].
const EXPORT_LABEL: (i32, i32, i32) = (CONTENT_X, 190, 20);
/// The rectangle of a combo (x, width, height). **The height includes the dropdown part** (the
/// `CBS_DROPDOWNLIST` convention; the closed height is automatic). y is raised 2px from
/// [`EXPORT_ROW_Y`] (to align with the glyphs of the label).
const EXPORT_COMBO: (i32, i32, i32) = (212, 264, 200);

/// The panel of the Google Drive category.
///
/// `client_id` is saved in config.toml and `client_secret` in the DPAPI store (an unmigrated
/// plain-text secret in the toml is kept until the DPAPI store holds a copy). The export formats (#1885) are written in `[google_drive]` of config.toml with the
/// same spelling as the extension.
pub struct GoogleDrivePanel {
    container: HWND,
    client_id: HWND,
    client_secret: HWND,
    /// The secret in the DPAPI store as of opening, or as of the last `after_save` (the baseline
    /// of `has_unsaved_changes`), normalized as `read_edit` returns it.
    saved_secret: RefCell<Option<String>>,
    export_document: HWND,
    export_spreadsheet: HWND,
    export_presentation: HWND,
    export_drawing: HWND,
}

/// Decides the combo's initial selection index from the saved spelling.
///
/// **Unknown and unset values fall to the default position** (the resolution is held solely by
/// `from_config_key`).
///
/// It is put in a function instead of being written directly inside `create` because `create`
/// requires an HWND and cannot be called from a test. If left inside, the test would have to copy
/// how it falls, and **the copy would stay green even with the implementation's handling
/// removed** (it actually slipped through in `clamp_timeout` of #1374).
fn format_index<F: ExportFormatChoice>(saved: Option<&str>) -> usize {
    let resolved = F::from_config_key(saved.unwrap_or_default());
    F::all().iter().position(|f| *f == resolved).unwrap_or(0)
}

/// Creates one row's worth of label and combo, and returns the combo with the saved value
/// selected.
fn format_combo<F: ExportFormatChoice>(
    parent: HWND,
    dpi: u32,
    label: &str,
    id_label: i32,
    id_combo: i32,
    y: i32,
    saved: Option<&String>,
) -> anyhow::Result<HWND> {
    ControlBuilder::new(parent, dpi)
        .text(label)
        .rect(EXPORT_LABEL.0, y, EXPORT_LABEL.1, EXPORT_LABEL.2)
        .id(id_label)
        .build()?;

    let combo = ControlBuilder::new(parent, dpi)
        .class(w!("COMBOBOX"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(CBS_DROPDOWNLIST))
        .rect(EXPORT_COMBO.0, y - 2, EXPORT_COMBO.1, EXPORT_COMBO.2)
        .id(id_combo)
        .build()?;

    // The display names are added in the order of `F::all()` (`write_to_config` looks them up again
    // by index).
    for format in F::all() {
        let wide: Vec<u16> = format
            .label()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            SendMessageW(
                combo,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
        }
    }
    unsafe {
        SendMessageW(
            combo,
            CB_SETCURSEL,
            Some(WPARAM(format_index::<F>(saved.map(String::as_str)))),
            Some(LPARAM(0)),
        );
    }
    Ok(combo)
}

/// Turns the combo's selection back into a format. **No selection or out of range is the
/// default.**
fn selected_format<F: ExportFormatChoice>(combo: HWND) -> F {
    let index = unsafe { SendMessageW(combo, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 };
    usize::try_from(index)
        .ok()
        .and_then(|i| F::all().get(i))
        .copied()
        .unwrap_or_default()
}

/// Creates the controls of the Google Drive credentials panel.
///
/// `client_id` is read from config.toml and `client_secret` from the DPAPI store (falling back to
/// the plain-text value in the toml) as the initial values.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let client_id_init = config
        .google_drive
        .as_ref()
        .and_then(|c| c.client_id.clone())
        .unwrap_or_default();
    // DPAPI first; the plain text left in config.toml when the move to DPAPI failed (#3107).
    let secret_init = load_or_legacy(
        &DpapiSecretStore::with_key(SECRET_KEY_GOOGLE_DRIVE_CLIENT_SECRET),
        config
            .google_drive
            .as_ref()
            .and_then(|c| c.client_secret.as_deref()),
    )
    .unwrap_or_default();

    // Description (guidance on Bring-your-own credentials)
    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-google-drive-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_GD_DESC_LABEL)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-google-drive-client-id-label"))
        .rect(
            CLIENT_ID_LABEL.0,
            CLIENT_ID_LABEL.1,
            CLIENT_ID_LABEL.2,
            CLIENT_ID_LABEL.3,
        )
        .id(ID_GD_CLIENT_ID_LABEL)
        .build()?;

    let client_id = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&client_id_init)
        // ES_AUTOHSCROLL: lets a long client_id be typed and shown with horizontal scrolling
        .style(WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
        .rect(
            CLIENT_ID_EDIT.0,
            CLIENT_ID_EDIT.1,
            CLIENT_ID_EDIT.2,
            CLIENT_ID_EDIT.3,
        )
        .id(ID_GD_CLIENT_ID_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-google-drive-client-secret-label"))
        .rect(
            SECRET_LABEL.0,
            SECRET_LABEL.1,
            SECRET_LABEL.2,
            SECRET_LABEL.3,
        )
        .id(ID_GD_CLIENT_SECRET_LABEL)
        .build()?;

    let client_secret = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&secret_init)
        .style(
            WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE((ES_PASSWORD | ES_AUTOHSCROLL) as u32),
        )
        .rect(SECRET_EDIT.0, SECRET_EDIT.1, SECRET_EDIT.2, SECRET_EDIT.3)
        .id(ID_GD_CLIENT_SECRET_EDIT)
        .build()?;

    // ── Export formats (#1885) ──────────────────────────────────────────────
    let gd = config.google_drive.as_ref();
    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-google-drive-export-description"))
        .rect(EXPORT_DESC.0, EXPORT_DESC.1, EXPORT_DESC.2, EXPORT_DESC.3)
        .id(ID_GD_EXPORT_DESC_LABEL)
        .build()?;

    let export_document = format_combo::<DocumentFormat>(
        parent,
        dpi,
        &crate::fl!("settings-google-drive-export-document-label"),
        ID_GD_EXPORT_DOCUMENT_LABEL,
        ID_GD_EXPORT_DOCUMENT_COMBO,
        EXPORT_ROW_Y[0],
        gd.and_then(|c| c.export_document.as_ref()),
    )?;
    let export_spreadsheet = format_combo::<SpreadsheetFormat>(
        parent,
        dpi,
        &crate::fl!("settings-google-drive-export-spreadsheet-label"),
        ID_GD_EXPORT_SPREADSHEET_LABEL,
        ID_GD_EXPORT_SPREADSHEET_COMBO,
        EXPORT_ROW_Y[1],
        gd.and_then(|c| c.export_spreadsheet.as_ref()),
    )?;
    let export_presentation = format_combo::<PresentationFormat>(
        parent,
        dpi,
        &crate::fl!("settings-google-drive-export-presentation-label"),
        ID_GD_EXPORT_PRESENTATION_LABEL,
        ID_GD_EXPORT_PRESENTATION_COMBO,
        EXPORT_ROW_Y[2],
        gd.and_then(|c| c.export_presentation.as_ref()),
    )?;
    let export_drawing = format_combo::<DrawingFormat>(
        parent,
        dpi,
        &crate::fl!("settings-google-drive-export-drawing-label"),
        ID_GD_EXPORT_DRAWING_LABEL,
        ID_GD_EXPORT_DRAWING_COMBO,
        EXPORT_ROW_Y[3],
        gd.and_then(|c| c.export_drawing.as_ref()),
    )?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    let saved_secret = RefCell::new(read_edit(client_secret));
    Ok(Box::new(GoogleDrivePanel {
        container: parent,
        client_id,
        client_secret,
        saved_secret,
        export_document,
        export_spreadsheet,
        export_presentation,
        export_drawing,
    }))
}

impl SettingsPanel for GoogleDrivePanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        let client_id = read_edit(self.client_id);
        let mut gd = config.google_drive.clone().unwrap_or_default();
        gd.client_id = client_id;
        // Keep the plain text only while the field is unedited; it is dropped from the toml once
        // DPAPI holds a copy at the next startup (#3107). Side-effect free (no DPAPI access).
        gd.client_secret = legacy_secret_to_keep(
            read_edit(self.client_secret).as_deref(),
            gd.client_secret.as_deref(),
        );
        // The export formats (#1885). **Written out even when default** — if omitted, whether "it
        // was returned to the default" or "never touched" can no longer be read from the config
        // (the same convention as the icons' exclusion).
        gd.export_document = Some(
            selected_format::<DocumentFormat>(self.export_document)
                .config_key()
                .to_string(),
        );
        gd.export_spreadsheet = Some(
            selected_format::<SpreadsheetFormat>(self.export_spreadsheet)
                .config_key()
                .to_string(),
        );
        gd.export_presentation = Some(
            selected_format::<PresentationFormat>(self.export_presentation)
                .config_key()
                .to_string(),
        );
        gd.export_drawing = Some(
            selected_format::<DrawingFormat>(self.export_drawing)
                .config_key()
                .to_string(),
        );
        config.google_drive = Some(gd);
    }

    fn has_unsaved_changes(&self) -> bool {
        read_edit(self.client_secret) != *self.saved_secret.borrow()
    }

    fn after_save(&self, _saved: &Config) {
        // client_secret is saved to the DPAPI store (`write_to_config` keeps the toml's plain text
        // only while the field is unedited).
        let client_secret = read_edit(self.client_secret);
        let store = DpapiSecretStore::with_key(SECRET_KEY_GOOGLE_DRIVE_CLIENT_SECRET);
        let result = match &client_secret {
            Some(secret) => store.save(secret),
            None => store.clear(),
        };
        match result {
            Ok(()) => *self.saved_secret.borrow_mut() = client_secret,
            Err(e) => log::error!("Failed to persist Google Drive client_secret: {e}"),
        }
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };
        let place = |ctrl: HWND, x: i32, y: i32, w: i32, h: i32| unsafe {
            let _ = SetWindowPos(
                ctrl,
                None,
                s(x, dpi),
                s(y, dpi),
                s(w, dpi),
                s(h, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        };
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_GD_DESC_LABEL) {
                place(ctrl, DESC.0, DESC.1, DESC.2, DESC.3);
            }
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_GD_CLIENT_ID_LABEL) {
                place(
                    ctrl,
                    CLIENT_ID_LABEL.0,
                    CLIENT_ID_LABEL.1,
                    CLIENT_ID_LABEL.2,
                    CLIENT_ID_LABEL.3,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_GD_CLIENT_SECRET_LABEL) {
                place(
                    ctrl,
                    SECRET_LABEL.0,
                    SECRET_LABEL.1,
                    SECRET_LABEL.2,
                    SECRET_LABEL.3,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_GD_EXPORT_DESC_LABEL) {
                place(
                    ctrl,
                    EXPORT_DESC.0,
                    EXPORT_DESC.1,
                    EXPORT_DESC.2,
                    EXPORT_DESC.3,
                );
            }
            // The format labels are looked up from the order of the rows (looking at the same one
            // table as `create`).
            for (id, y) in [
                ID_GD_EXPORT_DOCUMENT_LABEL,
                ID_GD_EXPORT_SPREADSHEET_LABEL,
                ID_GD_EXPORT_PRESENTATION_LABEL,
                ID_GD_EXPORT_DRAWING_LABEL,
            ]
            .into_iter()
            .zip(EXPORT_ROW_Y)
            {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, EXPORT_LABEL.0, y, EXPORT_LABEL.1, EXPORT_LABEL.2);
                }
            }
        }
        place(
            self.client_id,
            CLIENT_ID_EDIT.0,
            CLIENT_ID_EDIT.1,
            CLIENT_ID_EDIT.2,
            CLIENT_ID_EDIT.3,
        );
        place(
            self.client_secret,
            SECRET_EDIT.0,
            SECRET_EDIT.1,
            SECRET_EDIT.2,
            SECRET_EDIT.3,
        );
        for (combo, y) in [
            self.export_document,
            self.export_spreadsheet,
            self.export_presentation,
            self.export_drawing,
        ]
        .into_iter()
        .zip(EXPORT_ROW_Y)
        {
            place(combo, EXPORT_COMBO.0, y - 2, EXPORT_COMBO.1, EXPORT_COMBO.2);
        }
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }
}

/// Reads the trimmed text from an edit control. A blank is `None`.
fn read_edit(hwnd: HWND) -> Option<String> {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return None;
        }
        let mut buf: Vec<u16> = vec![0u16; (len + 1) as usize];
        GetWindowTextW(hwnd, &mut buf);
        let text = String::from_utf16_lossy(&buf[..len as usize]);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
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

        lc::assert_label_fits_in_every_catalog("settings-google-drive-description", DESC.2, DESC.3);
        lc::assert_line_fits_in_every_catalog(
            "settings-google-drive-client-id-label",
            CLIENT_ID_LABEL.2,
            0,
        );
        lc::assert_line_fits_in_every_catalog(
            "settings-google-drive-client-secret-label",
            SECRET_LABEL.2,
            0,
        );
        lc::assert_label_fits_in_every_catalog(
            "settings-google-drive-export-description",
            EXPORT_DESC.2,
            EXPORT_DESC.3,
        );
        lc::assert_line_fits_in_every_catalog(
            "settings-google-drive-export-document-label",
            EXPORT_LABEL.1,
            0,
        );
        lc::assert_line_fits_in_every_catalog(
            "settings-google-drive-export-spreadsheet-label",
            EXPORT_LABEL.1,
            0,
        );
        lc::assert_line_fits_in_every_catalog(
            "settings-google-drive-export-presentation-label",
            EXPORT_LABEL.1,
            0,
        );
        lc::assert_line_fits_in_every_catalog(
            "settings-google-drive-export-drawing-label",
            EXPORT_LABEL.1,
            0,
        );
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            DESC,
            CLIENT_ID_LABEL,
            CLIENT_ID_EDIT,
            SECRET_LABEL,
            SECRET_EDIT,
            EXPORT_DESC,
            (
                EXPORT_LABEL.0,
                EXPORT_ROW_Y[0],
                EXPORT_LABEL.1,
                EXPORT_LABEL.2,
            ),
            (
                EXPORT_LABEL.0,
                EXPORT_ROW_Y[1],
                EXPORT_LABEL.1,
                EXPORT_LABEL.2,
            ),
            (
                EXPORT_LABEL.0,
                EXPORT_ROW_Y[2],
                EXPORT_LABEL.1,
                EXPORT_LABEL.2,
            ),
            (
                EXPORT_LABEL.0,
                EXPORT_ROW_Y[3],
                EXPORT_LABEL.1,
                EXPORT_LABEL.2,
            ),
            (EXPORT_COMBO.0, EXPORT_ROW_Y[0] - 2, EXPORT_COMBO.1, 24),
            (EXPORT_COMBO.0, EXPORT_ROW_Y[1] - 2, EXPORT_COMBO.1, 24),
            (EXPORT_COMBO.0, EXPORT_ROW_Y[2] - 2, EXPORT_COMBO.1, 24),
            (EXPORT_COMBO.0, EXPORT_ROW_Y[3] - 2, EXPORT_COMBO.1, 24),
        ]);
    }

    /// **A saved spelling selects the position of that format.** With an implementation that copies
    /// the index, the moment one choice was inserted "something different from the saved format
    /// would be initially selected" — and since saving is done from that selection, merely opening
    /// the settings dialog and pressing OK would change the format.
    #[test]
    fn a_saved_key_selects_that_format() {
        assert_eq!(format_index::<DocumentFormat>(Some("pdf")), 3);
        assert_eq!(format_index::<DocumentFormat>(Some("md")), 6);
        assert_eq!(format_index::<SpreadsheetFormat>(Some("csv")), 3);
        assert_eq!(format_index::<PresentationFormat>(Some("odp")), 1);
        assert_eq!(format_index::<DrawingFormat>(Some("svg")), 3);
    }

    /// **An unset or unknown spelling goes to the default position (the first).** If this falls to
    /// anything other than 0, a user who has written no settings would see the format change just
    /// by opening the dialog and pressing OK.
    #[test]
    fn an_unset_or_unknown_key_selects_the_default_position() {
        assert_eq!(format_index::<DocumentFormat>(None), 0);
        assert_eq!(format_index::<DocumentFormat>(Some("")), 0);
        assert_eq!(format_index::<DocumentFormat>(Some("word")), 0);
        assert_eq!(
            format_index::<SpreadsheetFormat>(Some("epub")),
            0,
            "a spelling that can be chosen only for another kind also falls to the default"
        );
    }

    /// **The round trip from index to spelling holds for every format.** It confirms that
    /// `format_index` and `ExportFormatChoice::all()` look at the same order, and catches here a
    /// mutation that reordered only one of them.
    #[test]
    fn every_format_round_trips_through_its_combo_position() {
        fn check<F: ExportFormatChoice + std::fmt::Debug>() {
            for (i, format) in F::all().iter().copied().enumerate() {
                assert_eq!(
                    format_index::<F>(Some(format.config_key())),
                    i,
                    "position of {format:?}"
                );
                assert_eq!(
                    F::all()[format_index::<F>(Some(format.config_key()))],
                    format,
                    "{format:?} round-trips"
                );
            }
        }
        check::<DocumentFormat>();
        check::<SpreadsheetFormat>();
        check::<PresentationFormat>();
        check::<DrawingFormat>();
    }

    /// Typing into the secret field is an unsaved change, and restoring the text clears it. The
    /// real DPAPI store is only read (at creation); `after_save` is never called here.
    #[test]
    fn typing_a_secret_is_an_unsaved_change() {
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;
        use windows::Win32::UI::WindowsAndMessaging::SetWindowTextW;
        use windows::core::HSTRING;

        let host = PanelHost::visible();
        let panel = create(host.container(), HFONT::default(), 96, &Config::default()).unwrap();
        let secret_edit = host.control(ID_GD_CLIENT_SECRET_EDIT);
        let original = unsafe {
            let len = GetWindowTextLengthW(secret_edit);
            let mut buf = vec![0u16; (len + 1) as usize];
            GetWindowTextW(secret_edit, &mut buf);
            String::from_utf16_lossy(&buf[..len as usize])
        };
        assert!(!panel.has_unsaved_changes());
        unsafe {
            let _ = SetWindowTextW(secret_edit, &HSTRING::from(format!("{original}-typed")));
        }
        assert!(panel.has_unsaved_changes());
        unsafe {
            let _ = SetWindowTextW(secret_edit, &HSTRING::from(original.as_str()));
        }
        assert!(!panel.has_unsaved_changes());
    }
}
