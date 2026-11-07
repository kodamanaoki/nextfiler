//! The S3 connection dialog (#407).
//!
//! Collects the endpoint (host / port), the region, the access key ID, the secret access key, and
//! "Use HTTPS (recommended)" and "Save credentials". It has the same structure as
//! `webdav_connect_dialog`: `ControlBuilder` + `DialogHandler` + `dialog_wnd_proc`.
//!
//! Differences from the WebDAV version:
//!
//! - **There is no anonymous connection.** S3 accepts no unsigned request (except a GET on a
//!   public bucket) and cannot even list buckets, so an access key is required.
//! - **There is a region field.** It goes into the credential scope of the signature, so a wrong
//!   one makes every operation fail with `SignatureDoesNotMatch` /
//!   `AuthorizationHeaderMalformed`.
//! - **HTTPS is on by default, and plain text is `s3http://`.** The short scheme (`s3://`) is the
//!   HTTPS side.

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, ES_AUTOHSCROLL, ES_PASSWORD,
    GetDlgItem, GetWindowTextLengthW, GetWindowTextW, SW_HIDE, SW_SHOW, SWP_NOACTIVATE,
    SWP_NOZORDER, SendMessageW, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::credential::Credential;
use crate::infrastructure::s3_filesystem::default_port;
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::BUTTON_AREA_TOP_MARGIN;

/// BST_CHECKED / BST_UNCHECKED.
const BST_CHECKED: isize = 1;
const BST_UNCHECKED: isize = 0;

/// The default when no region is entered. A value that is widely accepted outside AWS too (MinIO
/// and others).
const DEFAULT_REGION: &str = "us-east-1";

// Control IDs
const ID_HOST_LABEL: i32 = 101;
const ID_HOST_EDIT: i32 = 102;
const ID_PORT_LABEL: i32 = 103;
const ID_PORT_EDIT: i32 = 104;
const ID_REGION_LABEL: i32 = 105;
const ID_REGION_EDIT: i32 = 106;
const ID_PATH_LABEL: i32 = 107;
const ID_PATH_EDIT: i32 = 108;
const ID_KEY_LABEL: i32 = 109;
const ID_KEY_EDIT: i32 = 110;
const ID_SECRET_LABEL: i32 = 111;
const ID_SECRET_EDIT: i32 = 112;
const ID_SECURE: i32 = 113;
const ID_WARN: i32 = 114;
const ID_SAVE_CREDS: i32 = 115;
const ID_CONNECT: i32 = id::ID_OK;
const ID_CANCEL_BTN: i32 = id::ID_CANCEL;

// Layout constants (based on 96 DPI)
const MARGIN_LEFT: i32 = 20;
/// The width of the label column. **The longest label is "Secret access key:"**, and neither the
/// 100 of the WebDAV version nor even 130 was enough: the end was cut off on a real machine (150%
/// DPI, Japanese) (adjusted by measurement).
const LABEL_WIDTH: i32 = 210;
const EDIT_X: i32 = MARGIN_LEFT + LABEL_WIDTH + 10; // 240
/// This window's own client width: the shared one (400) plus the room the wider label column took,
/// so the edit fields keep their 193 (#2988).
const DIALOG_WIDTH: i32 = EDIT_X + 193 + 12; // 445
const EDIT_WIDTH: i32 = DIALOG_WIDTH - 12 - EDIT_X;
const EDIT_HEIGHT: i32 = 22;
const CHECKBOX_WIDTH: i32 = DIALOG_WIDTH - 12 - MARGIN_LEFT;

const HOST_Y: i32 = 20;
const PORT_Y: i32 = 55;
const REGION_Y: i32 = 90;
const PATH_Y: i32 = 125;
const KEY_Y: i32 = 160;
const SECRET_Y: i32 = 195;
const SECURE_Y: i32 = 230;
const WARN_Y: i32 = 262;
const SAVE_CREDS_Y: i32 = 290;
const BUTTON_Y: i32 = 336;
const BUTTON_AREA_TOP: i32 = BUTTON_Y - BUTTON_AREA_TOP_MARGIN;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12;

const ALL_CONTROL_IDS: [i32; 17] = [
    ID_HOST_LABEL,
    ID_HOST_EDIT,
    ID_PORT_LABEL,
    ID_PORT_EDIT,
    ID_REGION_LABEL,
    ID_REGION_EDIT,
    ID_PATH_LABEL,
    ID_PATH_EDIT,
    ID_KEY_LABEL,
    ID_KEY_EDIT,
    ID_SECRET_LABEL,
    ID_SECRET_EDIT,
    ID_SECURE,
    ID_WARN,
    ID_SAVE_CREDS,
    ID_CONNECT,
    ID_CANCEL_BTN,
];

/// The result of the S3 connection dialog. The connection flow in the presentation layer receives
/// it and performs the persistence of the credentials and the resolution of the FS.
pub struct S3ConnectResult {
    pub host: String,
    pub port: u16,
    /// The path to open after connecting (`/bucket/key`; the default `/` = the bucket list).
    pub path: String,
    /// The access key ID (becomes the `user` of `VirtualPath::S3`).
    pub access_key_id: String,
    /// Whether to use HTTPS (`s3://`). If false, plain HTTP (`s3http://`).
    pub secure: bool,
    pub credential: Credential,
    pub save_credentials: bool,
}

/// Extracts only the host name from the entered endpoint.
///
/// So that a URL such as `https://s3.ap-northeast-1.amazonaws.com` pasted whole from the AWS
/// console is accepted, the scheme and the trailing path are dropped. Even if a port is attached,
/// it is discarded on the host side (because there is a separate port field; it is picked up by
/// [`extract_port`]).
fn normalize_host(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_scheme = match trimmed.find("://") {
        Some(pos) => &trimmed[pos + 3..],
        None => trimmed,
    };
    let authority = without_scheme.split('/').next().unwrap_or(without_scheme);
    // Drop the port side of `host:port`. The bracketed IPv6 notation is not supported (the same
    // on the client side).
    match authority.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) && !port.is_empty() => {
            host.to_string()
        }
        _ => authority.to_string(),
    }
}

/// Extracts the port if the entered endpoint contains one.
///
/// It exists so that, when `localhost:9000` is pasted, the port can be moved to the port field.
fn extract_port(raw: &str) -> Option<u16> {
    let trimmed = raw.trim();
    let without_scheme = match trimmed.find("://") {
        Some(pos) => &trimmed[pos + 3..],
        None => trimmed,
    };
    let authority = without_scheme.split('/').next().unwrap_or(without_scheme);
    let (_, port) = authority.rsplit_once(':')?;
    port.parse::<u16>().ok().filter(|p| *p > 0)
}

/// Normalizes the entered start path to `/bucket/key`.
///
/// If empty, `/` (the bucket list). A leading `/` is supplied and a trailing `/` is dropped
/// (except for the root). Even if a URL such as `s3://bucket/key` is pasted, only the path part
/// is taken.
fn normalize_start_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "/".to_string();
    }
    let path_part = match trimmed.find("://") {
        Some(scheme_end) => {
            let after = &trimmed[scheme_end + 3..];
            match after.find('/') {
                Some(slash) => &after[slash..],
                None => "/",
            }
        }
        None => trimmed,
    };
    let with_leading = if path_part.starts_with('/') {
        path_part.to_string()
    } else {
        format!("/{path_part}")
    };
    let trimmed_end = with_leading.trim_end_matches('/');
    if trimmed_end.is_empty() {
        "/".to_string()
    } else {
        trimmed_end.to_string()
    }
}

/// Normalizes the entered region. [`DEFAULT_REGION`] if empty.
fn normalize_region(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        DEFAULT_REGION.to_string()
    } else {
        trimmed.to_string()
    }
}

struct DialogState {
    result: Option<S3ConnectResult>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    initial_host: String,
    initial_port: u16,
    initial_path: String,
    initial_access_key_id: String,
    initial_secure: bool,
}

impl DialogState {
    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<()> {
        // Without ES_AUTOHSCROLL a single-line EDIT discards input at the right edge of the
        // visible width (#985). Required because both the secret access key (40 characters) and
        // the endpoint URL exceed the visible width.
        let edit_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32);
        let secret_style = edit_style | WINDOW_STYLE(ES_PASSWORD as u32);
        let checkbox_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX as u32);

        let text_edit = |y: i32, label_id: i32, edit_id: i32, label: &str| -> anyhow::Result<()> {
            ControlBuilder::new(window, dpi)
                .text(label)
                .rect(MARGIN_LEFT, y + 2, LABEL_WIDTH, 20)
                .id(label_id)
                .build()?;
            ControlBuilder::new(window, dpi)
                .class(w!("EDIT"))
                .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
                .style(edit_style)
                .rect(EDIT_X, y, EDIT_WIDTH, EDIT_HEIGHT)
                .id(edit_id)
                .build()?;
            Ok(())
        };
        text_edit(
            HOST_Y,
            ID_HOST_LABEL,
            ID_HOST_EDIT,
            &crate::fl!("s3-connect-dialog-endpoint"),
        )?;
        text_edit(
            PORT_Y,
            ID_PORT_LABEL,
            ID_PORT_EDIT,
            &crate::fl!("s3-connect-dialog-port"),
        )?;
        text_edit(
            REGION_Y,
            ID_REGION_LABEL,
            ID_REGION_EDIT,
            &crate::fl!("s3-connect-dialog-region"),
        )?;
        text_edit(
            PATH_Y,
            ID_PATH_LABEL,
            ID_PATH_EDIT,
            &crate::fl!("s3-connect-dialog-path"),
        )?;
        text_edit(
            KEY_Y,
            ID_KEY_LABEL,
            ID_KEY_EDIT,
            &crate::fl!("s3-connect-dialog-access-key"),
        )?;

        // The secret access key row (masked)
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("s3-connect-dialog-secret-key"))
            .rect(MARGIN_LEFT, SECRET_Y + 2, LABEL_WIDTH, 20)
            .id(ID_SECRET_LABEL)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(secret_style)
            .rect(EDIT_X, SECRET_Y, EDIT_WIDTH, EDIT_HEIGHT)
            .id(ID_SECRET_EDIT)
            .build()?;

        // The HTTPS check box
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("s3-connect-dialog-use-tls"))
            .style(checkbox_style)
            .rect(MARGIN_LEFT, SECURE_Y, CHECKBOX_WIDTH, EDIT_HEIGHT)
            .id(ID_SECURE)
            .build()?;

        // The plain-text warning label (shown only when HTTPS is off)
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("s3-connect-dialog-plain-warning"))
            .rect(MARGIN_LEFT, WARN_Y, CHECKBOX_WIDTH, 20)
            .id(ID_WARN)
            .build()?;

        // The "Save credentials" check box
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("s3-connect-dialog-save-credentials"))
            .style(checkbox_style)
            .rect(MARGIN_LEFT, SAVE_CREDS_Y, CHECKBOX_WIDTH, EDIT_HEIGHT)
            .id(ID_SAVE_CREDS)
            .build()?;

        // The Connect / Cancel buttons
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("s3-connect-dialog-connect"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            .rect_raw(btn_xs[0], s(BUTTON_Y, dpi), s(96, dpi), s(30, dpi))
            .id(ID_CONNECT)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-cancel"))
            // The second one of the button band. Keeps the Win32 convention that arrow keys move to
            // the neighboring button (#1697).
            .group_member(GroupMember::Button)
            .style(WS_CHILD | WS_VISIBLE)
            .rect_raw(btn_xs[1], s(BUTTON_Y, dpi), s(96, dpi), s(30, dpi))
            .id(ID_CANCEL_BTN)
            .build()?;

        DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, h_font);
        Ok(())
    }

    /// Shows or hides the plain-text warning label depending on the HTTPS check.
    fn update_plain_warning(window: HWND, secure: bool) {
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_WARN) {
                let _ = ShowWindow(ctrl, if secure { SW_HIDE } else { SW_SHOW });
            }
        }
    }

    /// Swaps the default value of the port field following a toggle of the HTTPS check.
    /// If the user has explicitly entered a different port, it is left alone.
    fn sync_default_port(window: HWND, secure: bool) {
        let current = Self::get_edit_text(window, ID_PORT_EDIT);
        let previous_default = default_port(!secure).to_string();
        if current.trim().is_empty() || current.trim() == previous_default {
            Self::set_edit_text(window, ID_PORT_EDIT, &default_port(secure).to_string());
        }
    }

    fn get_edit_text(window: HWND, ctrl_id: i32) -> String {
        unsafe {
            let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) else {
                return String::new();
            };
            let len = GetWindowTextLengthW(ctrl);
            if len == 0 {
                return String::new();
            }
            let mut buf = vec![0u16; (len + 1) as usize];
            GetWindowTextW(ctrl, &mut buf);
            String::from_utf16_lossy(&buf[..len as usize])
        }
    }

    fn set_edit_text(window: HWND, ctrl_id: i32, text: &str) {
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
                let _ = SetWindowTextW(ctrl, windows::core::PCWSTR(wide.as_ptr()));
            }
        }
    }

    fn is_checked(window: HWND, ctrl_id: i32) -> bool {
        unsafe {
            let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) else {
                return false;
            };
            SendMessageW(ctrl, BM_GETCHECK, None, None).0 == BST_CHECKED
        }
    }

    fn set_checked(window: HWND, ctrl_id: i32, checked: bool) {
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                let state = if checked { BST_CHECKED } else { BST_UNCHECKED };
                SendMessageW(ctrl, BM_SETCHECK, Some(WPARAM(state as usize)), None);
            }
        }
    }

    fn error(window: HWND, msg: &str, focus_id: i32) {
        DialogHelper::show_error_message(window, &crate::fl!("s3-connect-dialog-title"), msg);
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), focus_id) {
                let _ = SetFocus(Some(ctrl));
            }
        }
    }

    fn validate_and_collect(&self, window: HWND) -> Option<S3ConnectResult> {
        let host_raw = Self::get_edit_text(window, ID_HOST_EDIT);
        let host = normalize_host(&host_raw);
        if host.is_empty() {
            Self::error(
                window,
                &crate::fl!("s3-connect-dialog-error-empty-endpoint"),
                ID_HOST_EDIT,
            );
            return None;
        }

        let secure = Self::is_checked(window, ID_SECURE);

        // How the port is decided:
        //
        // 1. If the port field is empty, or **still at the default of the scheme**, the port
        //    written in the endpoint field takes priority. The port field is filled with the
        //    default at startup, so if this applied "only when empty", this route would be dead
        //    and pasting `localhost:9000` would still give 443 (found on a real machine).
        // 2. If the user typed a value different from the default, it is respected.
        let port_raw = Self::get_edit_text(window, ID_PORT_EDIT);
        let port_is_untouched =
            port_raw.trim().is_empty() || port_raw.trim() == default_port(secure).to_string();
        let port = if port_is_untouched {
            extract_port(&host_raw).unwrap_or_else(|| default_port(secure))
        } else {
            match port_raw.trim().parse::<u16>() {
                Ok(p) if p > 0 => p,
                _ => {
                    Self::error(
                        window,
                        &crate::fl!("s3-connect-dialog-error-invalid-port"),
                        ID_PORT_EDIT,
                    );
                    return None;
                }
            }
        };

        let region = normalize_region(&Self::get_edit_text(window, ID_REGION_EDIT));
        let path = normalize_start_path(&Self::get_edit_text(window, ID_PATH_EDIT));

        let access_key_id = Self::get_edit_text(window, ID_KEY_EDIT).trim().to_string();
        if access_key_id.is_empty() {
            Self::error(
                window,
                &crate::fl!("s3-connect-dialog-error-empty-access-key"),
                ID_KEY_EDIT,
            );
            return None;
        }
        // Leading and trailing whitespace can be valid characters of a secret, so do not trim.
        let secret_access_key = Self::get_edit_text(window, ID_SECRET_EDIT);
        if secret_access_key.is_empty() {
            Self::error(
                window,
                &crate::fl!("s3-connect-dialog-error-empty-secret-key"),
                ID_SECRET_EDIT,
            );
            return None;
        }

        let save_credentials = Self::is_checked(window, ID_SAVE_CREDS);
        Some(S3ConnectResult {
            host,
            port,
            path,
            access_key_id: access_key_id.clone(),
            secure,
            credential: Credential::AccessKey {
                access_key_id,
                secret_access_key,
                region,
            },
            save_credentials,
        })
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = Self::create_controls(window, self.h_font, self.dpi) {
            log::error!("S3ConnectDialog: failed to create controls: {}", e);
            DialogHelper::restore_parent_and_close(window);
            return LRESULT(0);
        }
        if !self.initial_host.is_empty() {
            Self::set_edit_text(window, ID_HOST_EDIT, &self.initial_host);
        }
        Self::set_edit_text(window, ID_PORT_EDIT, &self.initial_port.to_string());
        Self::set_edit_text(window, ID_REGION_EDIT, DEFAULT_REGION);
        Self::set_edit_text(window, ID_PATH_EDIT, &self.initial_path);
        if !self.initial_access_key_id.is_empty() {
            Self::set_edit_text(window, ID_KEY_EDIT, &self.initial_access_key_id);
        }
        Self::set_checked(window, ID_SECURE, self.initial_secure);
        Self::set_checked(window, ID_SAVE_CREDS, true);
        Self::update_plain_warning(window, self.initial_secure);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        match id {
            ID_SECURE => {
                let secure = Self::is_checked(window, ID_SECURE);
                Self::update_plain_warning(window, secure);
                Self::sync_default_port(window, secure);
            }
            ID_CONNECT => {
                if let Some(result) = self.validate_and_collect(window) {
                    self.result = Some(result);
                    DialogHelper::restore_parent_and_close(window);
                }
            }
            ID_CANCEL_BTN => {
                DialogHelper::restore_parent_and_close(window);
            }
            _ => {}
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;
        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, new_font);
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }
        let dpi = new_dpi;
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                window,
                None,
                suggested_rect.left,
                suggested_rect.top,
                suggested_rect.right - suggested_rect.left,
                suggested_rect.bottom - suggested_rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        let controls: &[(i32, i32, i32, i32, i32)] = &[
            (ID_HOST_LABEL, MARGIN_LEFT, HOST_Y + 2, LABEL_WIDTH, 20),
            (ID_HOST_EDIT, EDIT_X, HOST_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_PORT_LABEL, MARGIN_LEFT, PORT_Y + 2, LABEL_WIDTH, 20),
            (ID_PORT_EDIT, EDIT_X, PORT_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_REGION_LABEL, MARGIN_LEFT, REGION_Y + 2, LABEL_WIDTH, 20),
            (ID_REGION_EDIT, EDIT_X, REGION_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_PATH_LABEL, MARGIN_LEFT, PATH_Y + 2, LABEL_WIDTH, 20),
            (ID_PATH_EDIT, EDIT_X, PATH_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_KEY_LABEL, MARGIN_LEFT, KEY_Y + 2, LABEL_WIDTH, 20),
            (ID_KEY_EDIT, EDIT_X, KEY_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_SECRET_LABEL, MARGIN_LEFT, SECRET_Y + 2, LABEL_WIDTH, 20),
            (ID_SECRET_EDIT, EDIT_X, SECRET_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (
                ID_SECURE,
                MARGIN_LEFT,
                SECURE_Y,
                CHECKBOX_WIDTH,
                EDIT_HEIGHT,
            ),
            (ID_WARN, MARGIN_LEFT, WARN_Y, CHECKBOX_WIDTH, 20),
            (
                ID_SAVE_CREDS,
                MARGIN_LEFT,
                SAVE_CREDS_Y,
                CHECKBOX_WIDTH,
                EDIT_HEIGHT,
            ),
        ];
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        unsafe {
            for &(cid, x, y, wid, h) in controls {
                if let Ok(ctrl) = GetDlgItem(Some(window), cid) {
                    let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                        ctrl,
                        None,
                        s(x, dpi),
                        s(y, dpi),
                        s(wid, dpi),
                        s(h, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            for (bid, bx) in [(ID_CONNECT, btn_xs[0]), (ID_CANCEL_BTN, btn_xs[1])] {
                if let Ok(ctrl) = GetDlgItem(Some(window), bid) {
                    let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                        ctrl,
                        None,
                        bx,
                        s(BUTTON_Y, dpi),
                        s(96, dpi),
                        s(30, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            let _ = InvalidateRect(Some(window), None, true);
        }
        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        _window: HWND,
        _message: u32,
        _wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        None
    }
}

pub struct S3ConnectDialog;

impl S3ConnectDialog {
    /// Shows the modal dialog. `Some(result)` if Connect is pressed and the validation succeeds.
    /// Specifying `initial_*` makes them the initial values of the fields (for example when it is
    /// opened as a fallback from the address bar `s3://KEY@host:port/bucket`).
    pub fn show(
        parent: HWND,
        h_font: HFONT,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_path: Option<&str>,
        initial_access_key_id: Option<&str>,
        initial_secure: Option<bool>,
    ) -> Option<S3ConnectResult> {
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        // The default is HTTPS (on). Plain text is the default only when opened from the address
        // bar with `s3http://`.
        let secure = initial_secure.unwrap_or(true);
        let state = Rc::new(RefCell::new(DialogState {
            result: None,
            h_font,
            owned_font: None,
            dpi,
            initial_host: initial_host.unwrap_or("").to_string(),
            initial_port: initial_port.unwrap_or_else(|| default_port(secure)),
            initial_path: normalize_start_path(initial_path.unwrap_or("/")),
            initial_access_key_id: initial_access_key_id.unwrap_or("").to_string(),
            initial_secure: secure,
        }));

        let state_ptr = Rc::into_raw(state.clone());
        let title = crate::fl!("s3-connect-dialog-title");

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerS3ConnectDialog"),
            title: &title,
            width: s(DIALOG_WIDTH, dpi),
            height: s(DIALOG_CLIENT_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        });

        match handle {
            Ok(hwnd) => {
                DialogHelper::run_modal_loop(parent, hwnd);
                state.borrow_mut().result.take()
            }
            Err(e) => {
                log::error!("S3ConnectDialog: failed to create window: {}", e);
                unsafe {
                    let _ = Rc::from_raw(state_ptr);
                }
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every caption fits the control that shows it, in every catalog (#2988). The secret key
    /// label wrapped to a second line the row did not have.
    #[test]
    fn s3_connect_text_fits_every_catalog() {
        use crate::presentation::dialogs::layout_constants::{
            assert_button_fits_in_every_catalog, assert_check_fits_in_every_catalog,
            assert_label_fits_in_every_catalog,
        };

        for key in [
            "s3-connect-dialog-endpoint",
            "s3-connect-dialog-port",
            "s3-connect-dialog-region",
            "s3-connect-dialog-path",
            "s3-connect-dialog-access-key",
            "s3-connect-dialog-secret-key",
        ] {
            assert_label_fits_in_every_catalog(key, LABEL_WIDTH, 20);
        }
        assert_label_fits_in_every_catalog("s3-connect-dialog-plain-warning", CHECKBOX_WIDTH, 20);
        for key in [
            "s3-connect-dialog-use-tls",
            "s3-connect-dialog-save-credentials",
        ] {
            assert_check_fits_in_every_catalog(key, CHECKBOX_WIDTH);
        }
        assert_button_fits_in_every_catalog("s3-connect-dialog-connect", 96);
        assert_button_fits_in_every_catalog("common-cancel", 96);
    }

    #[test]
    fn test_normalize_host_strips_scheme_and_path() {
        // An endpoint URL pasted whole from the AWS console is accepted.
        assert_eq!(
            normalize_host("https://s3.ap-northeast-1.amazonaws.com"),
            "s3.ap-northeast-1.amazonaws.com"
        );
        assert_eq!(
            normalize_host("https://s3.example.com/some/path"),
            "s3.example.com"
        );
        assert_eq!(normalize_host("  s3.example.com  "), "s3.example.com");
    }

    /// The port is dropped from the host (because there is a separate port field). Otherwise
    /// `localhost:9000` would enter the signature as the host name and give
    /// `SignatureDoesNotMatch`.
    #[test]
    fn test_normalize_host_drops_the_port() {
        assert_eq!(normalize_host("localhost:9000"), "localhost");
        assert_eq!(normalize_host("http://localhost:9000"), "localhost");
        // A part that is not digits is not a port (it remains as part of the host name).
        assert_eq!(normalize_host("host:notaport"), "host:notaport");
    }

    #[test]
    fn test_extract_port_from_pasted_endpoint() {
        assert_eq!(extract_port("localhost:9000"), Some(9000));
        assert_eq!(extract_port("http://localhost:9000/"), Some(9000));
        assert_eq!(extract_port("s3.example.com"), None);
        assert_eq!(extract_port("host:0"), None);
        assert_eq!(extract_port("host:99999"), None);
    }

    /// If the port field is **still at the default**, the port written in the endpoint field must
    /// take priority.
    ///
    /// The port field is filled with the default at startup, so with a rule that picks it up
    /// "only when empty", [`extract_port`] is effectively dead and pasting `localhost:9000` still
    /// connects with 443. `validate_and_collect` needs a window, so the decision expression itself
    /// is pinned here.
    fn resolve_port(host_raw: &str, port_field: &str, secure: bool) -> u16 {
        let untouched =
            port_field.trim().is_empty() || port_field.trim() == default_port(secure).to_string();
        if untouched {
            extract_port(host_raw).unwrap_or_else(|| default_port(secure))
        } else {
            port_field.trim().parse::<u16>().unwrap()
        }
    }

    #[test]
    fn test_pasted_endpoint_port_wins_over_the_untouched_default() {
        // Still at the default → take the pasted port.
        assert_eq!(resolve_port("localhost:9000", "443", true), 9000);
        assert_eq!(resolve_port("localhost:9000", "80", false), 9000);
        // The same when the field is empty.
        assert_eq!(resolve_port("localhost:9000", "", true), 9000);
        // If the user typed a value different from the default, that is respected.
        assert_eq!(resolve_port("localhost:9000", "9443", true), 9443);
        // If the endpoint has no port, the default of the scheme.
        assert_eq!(resolve_port("s3.example.com", "443", true), 443);
        assert_eq!(resolve_port("s3.example.com", "", false), 80);
    }

    #[test]
    fn test_normalize_start_path_defaults_to_bucket_list() {
        assert_eq!(normalize_start_path(""), "/");
        assert_eq!(normalize_start_path("   "), "/");
        assert_eq!(normalize_start_path("/"), "/");
    }

    #[test]
    fn test_normalize_start_path_adds_leading_and_trims_trailing_slash() {
        assert_eq!(normalize_start_path("my-bucket"), "/my-bucket");
        assert_eq!(normalize_start_path("/my-bucket/"), "/my-bucket");
        assert_eq!(
            normalize_start_path("  my-bucket/photos  "),
            "/my-bucket/photos"
        );
    }

    #[test]
    fn test_normalize_start_path_accepts_pasted_url() {
        assert_eq!(
            normalize_start_path("s3://s3.example.com/my-bucket/photos"),
            "/my-bucket/photos"
        );
        assert_eq!(normalize_start_path("s3://s3.example.com"), "/");
    }

    /// An empty region becomes `us-east-1` (also the default of MinIO). Signing with it left
    /// empty breaks the credential scope and makes every operation fail.
    #[test]
    fn test_normalize_region_defaults() {
        assert_eq!(normalize_region(""), "us-east-1");
        assert_eq!(normalize_region("   "), "us-east-1");
        assert_eq!(normalize_region(" ap-northeast-1 "), "ap-northeast-1");
        assert_eq!(normalize_region("auto"), "auto");
    }

    #[test]
    fn test_default_port_follows_scheme() {
        assert_eq!(default_port(true), 443);
        assert_eq!(default_port(false), 80);
    }
}
