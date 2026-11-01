use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_PASSWORD, GetWindowTextLengthW, GetWindowTextW, WINDOW_STYLE, WS_BORDER,
    WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::infrastructure::auth::dpapi_secret_store::{
    DpapiSecretStore, SECRET_KEY_BOX_CLIENT_SECRET,
};
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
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

/// The panel of the Box credentials (BYO credentials) category.
///
/// `client_id` is saved to config.toml and `client_secret` to the DPAPI store (the secret is not
/// left in the toml).
pub struct BoxPanel {
    container: HWND,
    client_id: HWND,
    client_secret: HWND,
}

/// Creates the controls of the Box credentials panel.
///
/// `client_id` is read from config.toml and `client_secret` from the DPAPI store as the initial
/// values.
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
    let secret_init = DpapiSecretStore::with_key(SECRET_KEY_BOX_CLIENT_SECRET)
        .load()
        .ok()
        .flatten()
        .unwrap_or_default();

    // The description (guidance on bring-your-own credentials)
    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-box-description"))
        .rect(16, 12, 460, 56)
        .id(ID_BOX_DESC_LABEL)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-box-client-id-label"))
        .rect(16, 80, 200, 20)
        .id(ID_BOX_CLIENT_ID_LABEL)
        .build()?;

    let client_id = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&client_id_init)
        // ES_AUTOHSCROLL: lets a long client_id be typed and shown with horizontal scrolling
        .style(WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
        .rect(16, 104, 460, 24)
        .id(ID_BOX_CLIENT_ID_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-box-client-secret-label"))
        .rect(16, 140, 200, 20)
        .id(ID_BOX_CLIENT_SECRET_LABEL)
        .build()?;

    let client_secret = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&secret_init)
        .style(
            WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE((ES_PASSWORD | ES_AUTOHSCROLL) as u32),
        )
        .rect(16, 164, 460, 24)
        .id(ID_BOX_CLIENT_SECRET_EDIT)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(BoxPanel {
        container: parent,
        client_id,
        client_secret,
    }))
}

impl SettingsPanel for BoxPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        let client_id = read_edit(self.client_id);
        let client_secret = read_edit(self.client_secret);

        let mut box_cfg = config.box_storage.clone().unwrap_or_default();
        box_cfg.client_id = client_id;
        box_cfg.client_secret = None; // do not leave the secret in the toml
        config.box_storage = Some(box_cfg);

        // client_secret is saved to the DPAPI store (it is not written to the toml).
        let store = DpapiSecretStore::with_key(SECRET_KEY_BOX_CLIENT_SECRET);
        let result = match &client_secret {
            Some(secret) => store.save(secret),
            None => store.clear(),
        };
        if let Err(e) = result {
            log::error!("Failed to persist Box client_secret: {e}");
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
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_BOX_DESC_LABEL) {
                place(ctrl, 16, 12, 460, 56);
            }
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_BOX_CLIENT_ID_LABEL) {
                place(ctrl, 16, 80, 200, 20);
            }
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_BOX_CLIENT_SECRET_LABEL) {
                place(ctrl, 16, 140, 200, 20);
            }
        }
        place(self.client_id, 16, 104, 460, 24);
        place(self.client_secret, 16, 164, 460, 24);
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
