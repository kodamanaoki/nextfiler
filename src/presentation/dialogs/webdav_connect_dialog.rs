//! The WebDAV connection dialog (#870).
//!
//! Collects host / port / start path / user / password and "Use HTTPS (recommended)", "Connect
//! without credentials" and "Save credentials". It has the same structure as
//! `ftp_connect_dialog`: `ControlBuilder` + `DialogHandler` + `dialog_wnd_proc`.
//!
//! There are two differences from the FTP version:
//!
//! - **The start path field**: the base URL of Nextcloud/ownCloud is as deep as
//!   `/remote.php/dav/files/USER`, so the path can be specified at connection time (the server
//!   root `/` is the default).
//! - **The meaning of anonymous**: unlike the `anonymous` sign-in of FTP, in WebDAV it means that
//!   no `Authorization` header is sent (no authentication).

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, ES_AUTOHSCROLL, ES_PASSWORD,
    GetDlgItem, GetWindowTextLengthW, GetWindowTextW, SW_HIDE, SW_SHOW, SWP_NOACTIVATE,
    SWP_NOZORDER, SendMessageW, SetWindowPos, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE,
    WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU,
    WS_VISIBLE,
};
use windows::core::w;

use crate::domain::credential::Credential;
use crate::infrastructure::webdav_filesystem::{
    WEBDAV_DEFAULT_PORT_HTTP, WEBDAV_DEFAULT_PORT_HTTPS,
};
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::{BUTTON_AREA_TOP_MARGIN, DIALOG_WIDTH};

/// BST_CHECKED / BST_UNCHECKED.
const BST_CHECKED: isize = 1;
const BST_UNCHECKED: isize = 0;

// Control IDs
const ID_HOST_LABEL: i32 = 101;
const ID_HOST_EDIT: i32 = 102;
const ID_PORT_LABEL: i32 = 103;
const ID_PORT_EDIT: i32 = 104;
const ID_PATH_LABEL: i32 = 105;
const ID_PATH_EDIT: i32 = 106;
const ID_USER_LABEL: i32 = 107;
const ID_USER_EDIT: i32 = 108;
const ID_PASS_LABEL: i32 = 109;
const ID_PASS_EDIT: i32 = 110;
const ID_ANON: i32 = 111;
const ID_SECURE: i32 = 112;
const ID_WARN: i32 = 113;
const ID_SAVE_CREDS: i32 = 114;
const ID_CONNECT: i32 = id::ID_OK;
const ID_CANCEL_BTN: i32 = id::ID_CANCEL;

// Layout constants (based on 96 DPI)
const MARGIN_LEFT: i32 = 20;
const LABEL_WIDTH: i32 = 100;
const EDIT_X: i32 = 130;
const EDIT_WIDTH: i32 = DIALOG_WIDTH - 12 - EDIT_X;
const EDIT_HEIGHT: i32 = 22;
const CHECKBOX_WIDTH: i32 = DIALOG_WIDTH - 12 - MARGIN_LEFT;

const HOST_Y: i32 = 20;
const PORT_Y: i32 = 55;
const PATH_Y: i32 = 90;
const USER_Y: i32 = 125;
const PASS_Y: i32 = 160;
const ANON_Y: i32 = 195;
const SECURE_Y: i32 = 227;
const WARN_Y: i32 = 259;
const SAVE_CREDS_Y: i32 = 287;
const BUTTON_Y: i32 = 333;
const BUTTON_AREA_TOP: i32 = BUTTON_Y - BUTTON_AREA_TOP_MARGIN;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12;

const ALL_CONTROL_IDS: [i32; 16] = [
    ID_HOST_LABEL,
    ID_HOST_EDIT,
    ID_PORT_LABEL,
    ID_PORT_EDIT,
    ID_PATH_LABEL,
    ID_PATH_EDIT,
    ID_USER_LABEL,
    ID_USER_EDIT,
    ID_PASS_LABEL,
    ID_PASS_EDIT,
    ID_ANON,
    ID_SECURE,
    ID_WARN,
    ID_SAVE_CREDS,
    ID_CONNECT,
    ID_CANCEL_BTN,
];

/// The result of the WebDAV connection dialog. The connection flow in the presentation layer
/// receives it and performs the certificate TOFU, the persistence of the credentials and the
/// resolution of the FS.
pub struct WebDavConnectResult {
    pub host: String,
    pub port: u16,
    /// The absolute path on the server to open after connecting (default `/`).
    pub path: String,
    pub user: String,
    /// Whether to use HTTPS (`davs://`). If false, plain HTTP (`webdav://`).
    pub secure: bool,
    /// User name / password. `None` when connecting without credentials.
    pub credential: Option<Credential>,
    pub save_credentials: bool,
}

/// Normalizes the entered path to an absolute path on the server.
///
/// `/` if empty. A leading `/` is supplied and a trailing `/` is dropped (except for the root).
/// To survive a user pasting the whole base URL (`https://host/remote.php/dav`), the scheme plus
/// authority is removed if present.
fn normalize_start_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "/".to_string();
    }
    // If an absolute URL is pasted, take only the path part.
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

/// The default port according to `secure`.
fn default_port(secure: bool) -> u16 {
    if secure {
        WEBDAV_DEFAULT_PORT_HTTPS
    } else {
        WEBDAV_DEFAULT_PORT_HTTP
    }
}

struct DialogState {
    result: Option<WebDavConnectResult>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    initial_host: String,
    initial_port: u16,
    initial_path: String,
    initial_user: String,
    initial_secure: bool,
}

impl DialogState {
    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<()> {
        // ES_AUTOHSCROLL: without it a single-line EDIT discards key input at the right edge of the
        // visible width (the Win32 default). Required because the base path
        // (`/remote.php/dav/files/<user>/` and so on) can be longer than the visible width (#985).
        let edit_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32);
        let pass_style = edit_style | WINDOW_STYLE(ES_PASSWORD as u32);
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
            &crate::fl!("webdav-connect-dialog-host"),
        )?;
        text_edit(
            PORT_Y,
            ID_PORT_LABEL,
            ID_PORT_EDIT,
            &crate::fl!("webdav-connect-dialog-port"),
        )?;
        text_edit(
            PATH_Y,
            ID_PATH_LABEL,
            ID_PATH_EDIT,
            &crate::fl!("webdav-connect-dialog-path"),
        )?;
        text_edit(
            USER_Y,
            ID_USER_LABEL,
            ID_USER_EDIT,
            &crate::fl!("webdav-connect-dialog-user"),
        )?;

        // The password row
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("webdav-connect-dialog-password"))
            .rect(MARGIN_LEFT, PASS_Y + 2, LABEL_WIDTH, 20)
            .id(ID_PASS_LABEL)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(pass_style)
            .rect(EDIT_X, PASS_Y, EDIT_WIDTH, EDIT_HEIGHT)
            .id(ID_PASS_EDIT)
            .build()?;

        // The "Connect without credentials" check box
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("webdav-connect-dialog-anonymous"))
            .style(checkbox_style)
            .rect(MARGIN_LEFT, ANON_Y, CHECKBOX_WIDTH, EDIT_HEIGHT)
            .id(ID_ANON)
            .build()?;

        // The HTTPS check box
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("webdav-connect-dialog-use-tls"))
            .style(checkbox_style)
            .rect(MARGIN_LEFT, SECURE_Y, CHECKBOX_WIDTH, EDIT_HEIGHT)
            .id(ID_SECURE)
            .build()?;

        // The plain-text warning label (shown only when HTTPS is off)
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("webdav-connect-dialog-plain-warning"))
            .rect(MARGIN_LEFT, WARN_Y, CHECKBOX_WIDTH, 20)
            .id(ID_WARN)
            .build()?;

        // The "Save credentials" check box
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("webdav-connect-dialog-save-credentials"))
            .style(checkbox_style)
            .rect(MARGIN_LEFT, SAVE_CREDS_Y, CHECKBOX_WIDTH, EDIT_HEIGHT)
            .id(ID_SAVE_CREDS)
            .build()?;

        // The Connect / Cancel buttons
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("webdav-connect-dialog-connect"))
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

    /// Enables / disables the user/password fields depending on the "Connect without credentials"
    /// check.
    fn set_anon_fields_enabled(window: HWND, anon: bool) {
        let set = |ctrl_id: i32, enabled: bool| unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                let _ = EnableWindow(ctrl, enabled);
            }
        };
        set(ID_USER_LABEL, !anon);
        set(ID_USER_EDIT, !anon);
        set(ID_PASS_LABEL, !anon);
        set(ID_PASS_EDIT, !anon);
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
    ///
    /// If the user has explicitly entered a different port, it is left alone (it is moved only
    /// while it is still the default value).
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
        DialogHelper::show_error_message(window, &crate::fl!("webdav-connect-dialog-title"), msg);
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), focus_id) {
                let _ = SetFocus(Some(ctrl));
            }
        }
    }

    fn validate_and_collect(&self, window: HWND) -> Option<WebDavConnectResult> {
        let input = WebDavConnectInput {
            host: Self::get_edit_text(window, ID_HOST_EDIT),
            port: Self::get_edit_text(window, ID_PORT_EDIT),
            path: Self::get_edit_text(window, ID_PATH_EDIT),
            user: Self::get_edit_text(window, ID_USER_EDIT),
            password: Self::get_edit_text(window, ID_PASS_EDIT),
            secure: Self::is_checked(window, ID_SECURE),
            anon: Self::is_checked(window, ID_ANON),
            save_creds: Self::is_checked(window, ID_SAVE_CREDS),
        };
        match collect_result(input) {
            Ok(result) => Some(result),
            Err(field) => {
                let (ctrl_id, message) = match field {
                    WebDavConnectField::Host => (
                        ID_HOST_EDIT,
                        crate::fl!("webdav-connect-dialog-error-empty-host"),
                    ),
                    WebDavConnectField::Port => (
                        ID_PORT_EDIT,
                        crate::fl!("webdav-connect-dialog-error-invalid-port"),
                    ),
                    WebDavConnectField::User => (
                        ID_USER_EDIT,
                        crate::fl!("webdav-connect-dialog-error-empty-user"),
                    ),
                    WebDavConnectField::Password => (
                        ID_PASS_EDIT,
                        crate::fl!("webdav-connect-dialog-error-empty-password"),
                    ),
                };
                Self::error(window, &message, ctrl_id);
                None
            }
        }
    }
}

/// The raw input of each field of the dialog.
struct WebDavConnectInput {
    host: String,
    port: String,
    path: String,
    user: String,
    password: String,
    secure: bool,
    anon: bool,
    save_creds: bool,
}

/// A field whose input is missing or invalid (listed in the order of the checks).
#[derive(Debug, PartialEq, Eq)]
enum WebDavConnectField {
    Host,
    Port,
    User,
    Password,
}

/// Validates the input and builds the connection result. If a field is empty or invalid, that
/// field is returned.
///
/// host / user take the value with leading and trailing whitespace (including tabs and full-width
/// spaces) removed (#2510; aligned with SMB in #2506). If it were kept, the whitespace would flow
/// as it is into the certificate TOFU record, the saved credentials, the profile and the
/// VirtualPath, and the same destination would become a different entry. password keeps its
/// whitespace, because whitespace is part of the characters.
/// Without authentication (anon) the user / password fields are not looked at.
fn collect_result(input: WebDavConnectInput) -> Result<WebDavConnectResult, WebDavConnectField> {
    let host = input.host.trim();
    if host.is_empty() {
        return Err(WebDavConnectField::Host);
    }

    // Port: the default of the scheme if empty (HTTPS 443 / HTTP 80); if not empty it must be
    // valid as a u16.
    let port_raw = input.port.trim();
    let port = if port_raw.is_empty() {
        default_port(input.secure)
    } else {
        match port_raw.parse::<u16>() {
            Ok(p) if p > 0 => p,
            _ => return Err(WebDavConnectField::Port),
        }
    };

    let path = normalize_start_path(&input.path);

    let (user, credential) = if input.anon {
        // WebDAV's "no authentication" means not sending the Authorization header.
        (String::new(), None)
    } else {
        let user = input.user.trim();
        if user.is_empty() {
            return Err(WebDavConnectField::User);
        }
        if input.password.is_empty() {
            return Err(WebDavConnectField::Password);
        }
        (
            user.to_string(),
            Some(Credential::UsernamePassword {
                username: user.to_string(),
                domain: None,
                password: input.password,
            }),
        )
    };

    Ok(WebDavConnectResult {
        host: host.to_string(),
        port,
        path,
        user,
        secure: input.secure,
        credential,
        save_credentials: input.save_creds,
    })
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = Self::create_controls(window, self.h_font, self.dpi) {
            log::error!("WebDavConnectDialog: failed to create controls: {}", e);
            DialogHelper::restore_parent_and_close(window);
            return LRESULT(0);
        }
        if !self.initial_host.is_empty() {
            Self::set_edit_text(window, ID_HOST_EDIT, &self.initial_host);
        }
        Self::set_edit_text(window, ID_PORT_EDIT, &self.initial_port.to_string());
        Self::set_edit_text(window, ID_PATH_EDIT, &self.initial_path);
        if !self.initial_user.is_empty() {
            Self::set_edit_text(window, ID_USER_EDIT, &self.initial_user);
        }
        // HTTPS is on by default. The warning label is shown or hidden to match the initial state.
        Self::set_checked(window, ID_SECURE, self.initial_secure);
        Self::set_checked(window, ID_SAVE_CREDS, true);
        Self::set_anon_fields_enabled(window, false);
        Self::update_plain_warning(window, self.initial_secure);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        match id {
            ID_ANON => {
                let anon = Self::is_checked(window, ID_ANON);
                Self::set_anon_fields_enabled(window, anon);
            }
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
            let _ = SetWindowPos(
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
            (ID_PATH_LABEL, MARGIN_LEFT, PATH_Y + 2, LABEL_WIDTH, 20),
            (ID_PATH_EDIT, EDIT_X, PATH_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_USER_LABEL, MARGIN_LEFT, USER_Y + 2, LABEL_WIDTH, 20),
            (ID_USER_EDIT, EDIT_X, USER_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_PASS_LABEL, MARGIN_LEFT, PASS_Y + 2, LABEL_WIDTH, 20),
            (ID_PASS_EDIT, EDIT_X, PASS_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_ANON, MARGIN_LEFT, ANON_Y, CHECKBOX_WIDTH, EDIT_HEIGHT),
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
                    let _ = SetWindowPos(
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
                    let _ = SetWindowPos(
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

pub struct WebDavConnectDialog;

impl WebDavConnectDialog {
    /// Shows the modal dialog. `Some(result)` if Connect is pressed and the validation succeeds.
    /// Specifying `initial_*` makes them the initial values of the fields (for example when it is
    /// opened as a fallback from the address bar `davs://user@host:port/path`).
    pub fn show(
        parent: HWND,
        h_font: HFONT,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_path: Option<&str>,
        initial_user: Option<&str>,
        initial_secure: Option<bool>,
    ) -> Option<WebDavConnectResult> {
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        // The default is HTTPS, recommended (on). Plain text is the default only when opened from
        // the address bar with webdav://.
        let secure = initial_secure.unwrap_or(true);
        let state = Rc::new(RefCell::new(DialogState {
            result: None,
            h_font,
            owned_font: None,
            dpi,
            initial_host: initial_host.unwrap_or("").to_string(),
            initial_port: initial_port.unwrap_or_else(|| default_port(secure)),
            initial_path: normalize_start_path(initial_path.unwrap_or("/")),
            initial_user: initial_user.unwrap_or("").to_string(),
            initial_secure: secure,
        }));

        let state_ptr = Rc::into_raw(state.clone());
        let title = crate::fl!("webdav-connect-dialog-title");

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerWebDavConnectDialog"),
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
                log::error!("WebDavConnectDialog: failed to create window: {}", e);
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

    #[test]
    fn test_normalize_start_path_defaults_to_root() {
        assert_eq!(normalize_start_path(""), "/");
        assert_eq!(normalize_start_path("   "), "/");
        assert_eq!(normalize_start_path("/"), "/");
    }

    #[test]
    fn test_normalize_start_path_adds_leading_and_trims_trailing_slash() {
        assert_eq!(normalize_start_path("dav/files"), "/dav/files");
        assert_eq!(normalize_start_path("/dav/files/"), "/dav/files");
        assert_eq!(normalize_start_path("  /dav/files  "), "/dav/files");
    }

    #[test]
    fn test_normalize_start_path_accepts_pasted_full_url() {
        // Make it work even when the whole base URL is pasted from the settings screen of
        // Nextcloud.
        assert_eq!(
            normalize_start_path("https://cloud.example.com/remote.php/dav/files/alice"),
            "/remote.php/dav/files/alice"
        );
        assert_eq!(
            normalize_start_path("https://cloud.example.com/remote.php/dav/files/alice/"),
            "/remote.php/dav/files/alice"
        );
        // A URL without a path is treated as the root.
        assert_eq!(normalize_start_path("https://cloud.example.com"), "/");
    }

    #[test]
    fn test_default_port_follows_scheme() {
        assert_eq!(default_port(true), 443);
        assert_eq!(default_port(false), 80);
    }

    fn input() -> WebDavConnectInput {
        WebDavConnectInput {
            host: "example.com".into(),
            port: "8443".into(),
            path: "".into(),
            user: "alice".into(),
            password: "pw".into(),
            secure: true,
            anon: false,
            save_creds: true,
        }
    }

    /// collect_result(): drops the leading and trailing whitespace (including tabs and full-width
    /// spaces) of host / user (#2510)
    #[test]
    fn collect_result_trims_host_and_user() {
        let got = collect_result(WebDavConnectInput {
            host: " \texample.com\u{3000}".into(),
            user: "  alice ".into(),
            path: " dav/ ".into(),
            ..input()
        })
        .unwrap();
        assert_eq!(got.host, "example.com");
        assert_eq!(got.user, "alice");
        assert_eq!(got.path, "/dav");
        assert_eq!(got.port, 8443);
        assert_eq!(
            got.credential,
            Some(Credential::UsernamePassword {
                username: "alice".into(),
                domain: None,
                password: "pw".into(),
            })
        );
        assert!(got.save_credentials);
    }

    /// collect_result(): the whitespace of password is part of the characters, so it is not
    /// dropped
    #[test]
    fn collect_result_keeps_password_whitespace() {
        let got = collect_result(WebDavConnectInput {
            password: " p w ".into(),
            ..input()
        })
        .unwrap();
        let Some(Credential::UsernamePassword { password, .. }) = got.credential else {
            panic!("credential missing");
        };
        assert_eq!(password, " p w ");
    }

    /// collect_result(): a whitespace-only host / an invalid port / a whitespace-only user / an
    /// empty password returns that field (checked in order from the top field)
    #[test]
    fn collect_result_rejects_blank_fields_in_order() {
        let err = |i: WebDavConnectInput| collect_result(i).err();
        assert_eq!(
            err(WebDavConnectInput {
                host: " \u{3000}".into(),
                port: "abc".into(),
                user: "".into(),
                password: "".into(),
                ..input()
            }),
            Some(WebDavConnectField::Host)
        );
        for port in ["0", "abc", "70000"] {
            assert_eq!(
                err(WebDavConnectInput {
                    port: port.into(),
                    user: "".into(),
                    password: "".into(),
                    ..input()
                }),
                Some(WebDavConnectField::Port),
                "port {port:?}"
            );
        }
        assert_eq!(
            err(WebDavConnectInput {
                user: " \t".into(),
                password: "".into(),
                ..input()
            }),
            Some(WebDavConnectField::User)
        );
        assert_eq!(
            err(WebDavConnectInput {
                password: "".into(),
                ..input()
            }),
            Some(WebDavConnectField::Password)
        );
    }

    /// collect_result(): without authentication the user / password fields are not looked at, and
    /// the credential is None
    #[test]
    fn collect_result_anonymous_ignores_user_fields() {
        let got = collect_result(WebDavConnectInput {
            anon: true,
            user: "".into(),
            password: "".into(),
            ..input()
        })
        .unwrap();
        assert_eq!(got.user, "");
        assert_eq!(got.credential, None);
    }

    /// collect_result(): if the port field is whitespace only, the default of the scheme (HTTPS
    /// 443 / HTTP 80)
    #[test]
    fn collect_result_default_port() {
        for (secure, expected) in [(true, 443), (false, 80)] {
            let got = collect_result(WebDavConnectInput {
                port: " \u{3000}".into(),
                secure,
                ..input()
            })
            .unwrap();
            assert_eq!(got.port, expected);
        }
    }
}
