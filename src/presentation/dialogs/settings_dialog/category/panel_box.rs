use std::cell::RefCell;

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_PASSWORD, GetWindowTextLengthW, GetWindowTextW, WINDOW_STYLE, WS_BORDER,
    WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::infrastructure::auth::dpapi_secret_store::{
    DpapiSecretStore, SECRET_KEY_BOX_CLIENT_SECRET, legacy_secret_to_keep, load_or_legacy,
};
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

pub const ID_BOX_DESC_LABEL: i32 = 810;
pub const ID_BOX_CLIENT_ID_LABEL: i32 = 811;
pub const ID_BOX_CLIENT_ID_EDIT: i32 = 812;
pub const ID_BOX_CLIENT_SECRET_LABEL: i32 = 813;
pub const ID_BOX_CLIENT_SECRET_EDIT: i32 = 814;

const ALL_IDS: [i32; 5] = [
    ID_BOX_DESC_LABEL,
    ID_BOX_CLIENT_ID_LABEL,
    ID_BOX_CLIENT_ID_EDIT,
    ID_BOX_CLIENT_SECRET_LABEL,
    ID_BOX_CLIENT_SECRET_EDIT,
];

// The 96 DPI-based placement as (x, y, w, h), shared by creation and re-layout. The description
// takes 4 lines: ja and de need all of them (`the_description_fits_in_every_catalog`).
const DESC: (i32, i32, i32, i32) = (CONTENT_X, 12, CONTENT_W, 80);
const CLIENT_ID_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 104, 200, 20);
const CLIENT_ID_EDIT: (i32, i32, i32, i32) = (CONTENT_X, 128, CONTENT_W, 24);
const CLIENT_SECRET_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 164, 200, 20);
const CLIENT_SECRET_EDIT: (i32, i32, i32, i32) = (CONTENT_X, 188, CONTENT_W, 24);

/// The panel of the Box credentials (BYO credentials) category.
///
/// `client_id` is saved to config.toml and `client_secret` to the DPAPI store (an unmigrated
/// plain-text secret in the toml is kept until the DPAPI store holds a copy).
pub struct BoxPanel {
    container: HWND,
    client_id: HWND,
    client_secret: HWND,
    /// The secret in the DPAPI store as of opening, or as of the last `after_save` (the baseline
    /// of `has_unsaved_changes`), normalized as `read_edit` returns it.
    saved_secret: RefCell<Option<String>>,
}

/// Creates the controls of the Box credentials panel.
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
        .box_storage
        .as_ref()
        .and_then(|c| c.client_id.clone())
        .unwrap_or_default();
    // DPAPI first; the plain text left in config.toml when the move to DPAPI failed (#3107).
    let secret_init = load_or_legacy(
        &DpapiSecretStore::with_key(SECRET_KEY_BOX_CLIENT_SECRET),
        config
            .box_storage
            .as_ref()
            .and_then(|c| c.client_secret.as_deref()),
    )
    .unwrap_or_default();

    // The description (guidance on bring-your-own credentials)
    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-box-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_BOX_DESC_LABEL)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-box-client-id-label"))
        .rect(
            CLIENT_ID_LABEL.0,
            CLIENT_ID_LABEL.1,
            CLIENT_ID_LABEL.2,
            CLIENT_ID_LABEL.3,
        )
        .id(ID_BOX_CLIENT_ID_LABEL)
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
        .id(ID_BOX_CLIENT_ID_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-box-client-secret-label"))
        .rect(
            CLIENT_SECRET_LABEL.0,
            CLIENT_SECRET_LABEL.1,
            CLIENT_SECRET_LABEL.2,
            CLIENT_SECRET_LABEL.3,
        )
        .id(ID_BOX_CLIENT_SECRET_LABEL)
        .build()?;

    let client_secret = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&secret_init)
        .style(
            WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE((ES_PASSWORD | ES_AUTOHSCROLL) as u32),
        )
        .rect(
            CLIENT_SECRET_EDIT.0,
            CLIENT_SECRET_EDIT.1,
            CLIENT_SECRET_EDIT.2,
            CLIENT_SECRET_EDIT.3,
        )
        .id(ID_BOX_CLIENT_SECRET_EDIT)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    let saved_secret = RefCell::new(read_edit(client_secret));
    Ok(Box::new(BoxPanel {
        container: parent,
        client_id,
        client_secret,
        saved_secret,
    }))
}

impl SettingsPanel for BoxPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        let client_id = read_edit(self.client_id);
        let mut box_cfg = config.box_storage.clone().unwrap_or_default();
        box_cfg.client_id = client_id;
        // Keep the plain text only while the field is unedited; it is dropped from the toml once
        // DPAPI holds a copy at the next startup (#3107). Side-effect free (no DPAPI access).
        box_cfg.client_secret = legacy_secret_to_keep(
            read_edit(self.client_secret).as_deref(),
            box_cfg.client_secret.as_deref(),
        );
        config.box_storage = Some(box_cfg);
    }

    fn has_unsaved_changes(&self) -> bool {
        read_edit(self.client_secret) != *self.saved_secret.borrow()
    }

    fn after_save(&self, _saved: &Config) {
        // client_secret is saved to the DPAPI store (`write_to_config` keeps the toml's plain text
        // only while the field is unedited).
        let client_secret = read_edit(self.client_secret);
        let store = DpapiSecretStore::with_key(SECRET_KEY_BOX_CLIENT_SECRET);
        let result = match &client_secret {
            Some(secret) => store.save(secret),
            None => store.clear(),
        };
        match result {
            Ok(()) => *self.saved_secret.borrow_mut() = client_secret,
            Err(e) => log::error!("Failed to persist Box client_secret: {e}"),
        }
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
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_BOX_DESC_LABEL) {
                place(ctrl, DESC);
            }
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_BOX_CLIENT_ID_LABEL) {
                place(ctrl, CLIENT_ID_LABEL);
            }
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_BOX_CLIENT_SECRET_LABEL) {
                place(ctrl, CLIENT_SECRET_LABEL);
            }
        }
        place(self.client_id, CLIENT_ID_EDIT);
        place(self.client_secret, CLIENT_SECRET_EDIT);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }
}

/// Reads the trimmed text from the edit. A blank is `None`.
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
    use crate::presentation::dialogs::settings_dialog::layout::CONTENT_BOTTOM;

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_label_fits_in_every_catalog("settings-box-description", DESC.2, DESC.3);
        lc::assert_line_fits_in_every_catalog("settings-box-client-id-label", CLIENT_ID_LABEL.2, 0);
        lc::assert_line_fits_in_every_catalog(
            "settings-box-client-secret-label",
            CLIENT_SECRET_LABEL.2,
            0,
        );
    }

    /// The controls run top to bottom without overlapping and stay above the button area, so growing
    /// the description cannot cover a field.
    #[test]
    fn the_controls_do_not_overlap() {
        let rows = [
            DESC,
            CLIENT_ID_LABEL,
            CLIENT_ID_EDIT,
            CLIENT_SECRET_LABEL,
            CLIENT_SECRET_EDIT,
        ];
        for pair in rows.windows(2) {
            assert!(
                pair[0].1 + pair[0].3 <= pair[1].1,
                "{:?} overlaps {:?}",
                pair[0],
                pair[1]
            );
        }
        assert!(CLIENT_SECRET_EDIT.1 + CLIENT_SECRET_EDIT.3 <= CONTENT_BOTTOM);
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
        let secret_edit = host.control(ID_BOX_CLIENT_SECRET_EDIT);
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
