use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, ES_AUTOHSCROLL, ES_PASSWORD,
    GetDlgItem, GetWindowTextLengthW, GetWindowTextW, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW,
    SetWindowPos, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};

/// BST_CHECKED: the checked state
const BST_CHECKED: isize = 1;
use windows::core::w;

use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::BUTTON_AREA_TOP_MARGIN;

// Control IDs
const ID_SERVER_LABEL: i32 = 101;
const ID_SERVER_EDIT: i32 = 102;
const ID_SHARE_LABEL: i32 = 103;
const ID_SHARE_EDIT: i32 = 104;
const ID_USE_CREDS: i32 = 105;
const ID_USER_LABEL: i32 = 106;
const ID_USER_EDIT: i32 = 107;
const ID_PASS_LABEL: i32 = 108;
const ID_PASS_EDIT: i32 = 109;
const ID_DOMAIN_LABEL: i32 = 110;
const ID_DOMAIN_EDIT: i32 = 111;
const ID_SAVE_CREDS: i32 = 112;
const ID_CONNECT: i32 = id::ID_OK;
const ID_CANCEL_BTN: i32 = id::ID_CANCEL;

// Layout constants (based on 96 DPI)
const MARGIN_LEFT: i32 = 20;
const MARGIN_LEFT_CRED: i32 = 40; // The indent of the credentials labels
const LABEL_WIDTH: i32 = 100;
/// The width of the credentials labels. The username label of ko needs 112 (#2988); pinned by
/// `smb_connect_text_fits_every_catalog`.
const CRED_LABEL_W: i32 = 116;
const EDIT_X: i32 = MARGIN_LEFT_CRED + CRED_LABEL_W + 8; // 164
/// This window's own client width: the shared one (400) plus the room the wider label column took,
/// so the edit fields keep their 258 (#2988).
const DIALOG_WIDTH: i32 = EDIT_X + 258 + 12; // 434
const EDIT_WIDTH: i32 = DIALOG_WIDTH - 12 - EDIT_X; // 258: edit right edge = button right edge
const EDIT_HEIGHT: i32 = 22;
const CHECKBOX_WIDTH: i32 = DIALOG_WIDTH - 12 - MARGIN_LEFT; // 402
const SERVER_Y: i32 = 20;
const SHARE_Y: i32 = 55;
const USE_CREDS_Y: i32 = 90;
const USER_Y: i32 = 124; // USE_CREDS_Y(90) + EDIT_HEIGHT(22) + 12
const PASS_Y: i32 = 156; // USER_Y(124) + EDIT_HEIGHT(22) + 10
const DOMAIN_Y: i32 = 188; // PASS_Y(156) + EDIT_HEIGHT(22) + 10
const SAVE_CREDS_Y: i32 = 222; // DOMAIN_Y(188) + EDIT_HEIGHT(22) + 12
const BUTTON_Y: i32 = 268; // SAVE_CREDS_Y(222) + EDIT_HEIGHT(22) + 12 + BUTTON_AREA_TOP_MARGIN(12)
const BUTTON_AREA_TOP: i32 = BUTTON_Y - BUTTON_AREA_TOP_MARGIN; // 256
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12; // 310

const ALL_CONTROL_IDS: [i32; 14] = [
    ID_SERVER_LABEL,
    ID_SERVER_EDIT,
    ID_SHARE_LABEL,
    ID_SHARE_EDIT,
    ID_USE_CREDS,
    ID_USER_LABEL,
    ID_USER_EDIT,
    ID_PASS_LABEL,
    ID_PASS_EDIT,
    ID_DOMAIN_LABEL,
    ID_DOMAIN_EDIT,
    ID_SAVE_CREDS,
    ID_CONNECT,
    ID_CANCEL_BTN,
];

pub use crate::application::smb_connection_service::SmbConnectResult;
use crate::domain::connection_profile::ConnectionProfile;

/// The initial values passed to the connection dialog. It holds no password (the user is made to
/// enter it again).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SmbConnectInitial {
    pub server: String,
    pub share: String,
    pub username: Option<String>,
    pub domain: Option<String>,
    /// The initial check of "Save credentials". So that a connection for which the user had chosen
    /// to save is not silently changed to "do not save" by the default while re-entering (the old
    /// credentials of a connection that is not saved are erased; #2480).
    pub save_credentials: bool,
}

impl SmbConnectInitial {
    /// Builds the initial values from a saved profile (for re-entry after [Reconnect] failed with
    /// authentication). `has_saved_credential` is whether credentials are saved for that
    /// destination.
    pub fn from_profile(p: &ConnectionProfile, has_saved_credential: bool) -> Self {
        Self {
            server: p.host.clone(),
            share: p.path.clone().unwrap_or_default(),
            username: p.username.clone(),
            domain: p.domain.clone(),
            save_credentials: has_saved_credential,
        }
    }

    /// Builds the initial values from the previous input result (for re-entry after an
    /// authentication failure).
    pub fn from_result(r: &SmbConnectResult) -> Self {
        let (username, domain) = match &r.credential {
            Some(Credential::UsernamePassword {
                username, domain, ..
            }) => (Some(username.clone()), domain.clone()),
            _ => (None, None),
        };
        Self {
            server: r.server.clone(),
            share: r.share.clone(),
            username,
            domain,
            save_credentials: r.save_credentials,
        }
    }

    /// When a connection sent from the dialog failed with `e`, the initial values if the dialog is
    /// to be reopened (the edited server / share, username / domain and "Save credentials" are
    /// carried over). If `None`, the dialog closes.
    ///
    /// The classification is the same [`needs_connect_dialog`] as for the automatic connection of
    /// a UNC path (in addition to the authentication errors, 67 / 1244 / 31; #2503). The input sent
    /// from the dialog can be fixed by the user on the spot, so it reopens even for a wrong share
    /// name. The failure of the [Reconnect] button itself for a saved destination is classified not
    /// here but by `is_smb_auth_failure`.
    ///
    /// [`needs_connect_dialog`]: crate::application::smb_connection_service::needs_connect_dialog
    pub fn retry_after(e: &AppError, r: &SmbConnectResult) -> Option<Self> {
        crate::application::smb_connection_service::needs_connect_dialog(e)
            .then(|| Self::from_result(r))
    }
}

struct DialogState {
    result: Option<SmbConnectResult>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    initial: SmbConnectInitial,
}

impl DialogState {
    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<()> {
        // ES_AUTOHSCROLL: without it a single-line EDIT discards key input at the right edge of the
        // visible width (the Win32 default). Required because a server name, a share name or a
        // user name can be longer than the visible width (#985).
        let edit_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32);
        let checkbox_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX as u32);

        // The server row
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("smb-connect-dialog-server"))
            .rect(MARGIN_LEFT, SERVER_Y + 2, LABEL_WIDTH, 20)
            .id(ID_SERVER_LABEL)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(edit_style)
            .rect(EDIT_X, SERVER_Y, EDIT_WIDTH, EDIT_HEIGHT)
            .id(ID_SERVER_EDIT)
            .build()?;

        // The share name row
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("smb-connect-dialog-share"))
            .rect(MARGIN_LEFT, SHARE_Y + 2, LABEL_WIDTH, 20)
            .id(ID_SHARE_LABEL)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(edit_style)
            .rect(EDIT_X, SHARE_Y, EDIT_WIDTH, EDIT_HEIGHT)
            .id(ID_SHARE_EDIT)
            .build()?;

        // The "Specify credentials" check box
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("smb-connect-dialog-use-credentials"))
            .style(checkbox_style)
            .rect(MARGIN_LEFT, USE_CREDS_Y, CHECKBOX_WIDTH, EDIT_HEIGHT)
            .id(ID_USE_CREDS)
            .build()?;

        // The credentials fields — disabled in the initial state
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("smb-connect-dialog-username"))
            .rect(MARGIN_LEFT_CRED, USER_Y + 2, CRED_LABEL_W, 20)
            .id(ID_USER_LABEL)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(edit_style)
            .rect(EDIT_X, USER_Y, EDIT_WIDTH, EDIT_HEIGHT)
            .id(ID_USER_EDIT)
            .build()?;

        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("smb-connect-dialog-password"))
            .rect(MARGIN_LEFT_CRED, PASS_Y + 2, CRED_LABEL_W, 20)
            .id(ID_PASS_LABEL)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(edit_style | WINDOW_STYLE(ES_PASSWORD as u32))
            .rect(EDIT_X, PASS_Y, EDIT_WIDTH, EDIT_HEIGHT)
            .id(ID_PASS_EDIT)
            .build()?;

        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("smb-connect-dialog-domain"))
            .rect(MARGIN_LEFT_CRED, DOMAIN_Y + 2, CRED_LABEL_W, 20)
            .id(ID_DOMAIN_LABEL)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(edit_style)
            .rect(EDIT_X, DOMAIN_Y, EDIT_WIDTH, EDIT_HEIGHT)
            .id(ID_DOMAIN_EDIT)
            .build()?;

        // The "Save credentials" check box
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("smb-connect-dialog-save-credentials"))
            .style(checkbox_style)
            .rect(MARGIN_LEFT, SAVE_CREDS_Y, CHECKBOX_WIDTH, EDIT_HEIGHT)
            .id(ID_SAVE_CREDS)
            .build()?;

        // The Connect button / Cancel button (aligned to the right margin of 12px)
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        let (x_connect, x_cancel) = (btn_xs[0], btn_xs[1]);

        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("smb-connect-dialog-connect"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            .rect_raw(x_connect, s(BUTTON_Y, dpi), s(96, dpi), s(30, dpi))
            .id(ID_CONNECT)
            .build()?;

        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-cancel"))
            // The second one of the button band. Keeps the Win32 convention that arrow keys move to
            // the neighboring button (#1697).
            .group_member(GroupMember::Button)
            .style(WS_CHILD | WS_VISIBLE)
            .rect_raw(x_cancel, s(BUTTON_Y, dpi), s(96, dpi), s(30, dpi))
            .id(ID_CANCEL_BTN)
            .build()?;

        // Apply the font
        DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, h_font);

        // Initially disable the credentials fields
        Self::set_cred_fields_enabled(window, false);

        Ok(())
    }

    fn set_cred_fields_enabled(window: HWND, enabled: bool) {
        let cred_ids = [
            ID_USER_LABEL,
            ID_USER_EDIT,
            ID_PASS_LABEL,
            ID_PASS_EDIT,
            ID_DOMAIN_LABEL,
            ID_DOMAIN_EDIT,
            ID_SAVE_CREDS,
        ];
        for id in cred_ids {
            unsafe {
                if let Ok(ctrl) = GetDlgItem(Some(window), id) {
                    let _ = EnableWindow(ctrl, enabled);
                }
            }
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

    fn is_checked(window: HWND, ctrl_id: i32) -> bool {
        unsafe {
            let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) else {
                return false;
            };
            SendMessageW(ctrl, BM_GETCHECK, None, None).0 == BST_CHECKED
        }
    }

    fn validate_and_collect(&self, window: HWND) -> Option<SmbConnectResult> {
        let input = SmbConnectInput {
            server: Self::get_edit_text(window, ID_SERVER_EDIT),
            share: Self::get_edit_text(window, ID_SHARE_EDIT),
            use_creds: Self::is_checked(window, ID_USE_CREDS),
            username: Self::get_edit_text(window, ID_USER_EDIT),
            password: Self::get_edit_text(window, ID_PASS_EDIT),
            domain: Self::get_edit_text(window, ID_DOMAIN_EDIT),
            save_creds: Self::is_checked(window, ID_SAVE_CREDS),
        };
        match collect_result(input) {
            Ok(result) => Some(result),
            Err(field) => {
                let (ctrl_id, message) = match field {
                    SmbConnectField::Server => (
                        ID_SERVER_EDIT,
                        crate::fl!("smb-connect-dialog-error-empty-server"),
                    ),
                    SmbConnectField::Share => (
                        ID_SHARE_EDIT,
                        crate::fl!("smb-connect-dialog-error-empty-share"),
                    ),
                    SmbConnectField::Username => (
                        ID_USER_EDIT,
                        crate::fl!("smb-connect-dialog-error-empty-username"),
                    ),
                    SmbConnectField::Password => (
                        ID_PASS_EDIT,
                        crate::fl!("smb-connect-dialog-error-empty-password"),
                    ),
                };
                DialogHelper::show_error_message(
                    window,
                    &crate::fl!("smb-connect-dialog-title"),
                    &message,
                );
                unsafe {
                    if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                        let _ = SetFocus(Some(ctrl));
                    }
                }
                None
            }
        }
    }
}

/// The raw input of each field of the dialog.
struct SmbConnectInput {
    server: String,
    share: String,
    use_creds: bool,
    username: String,
    password: String,
    domain: String,
    save_creds: bool,
}

/// A field whose input is missing (listed in the order of the checks).
#[derive(Debug, PartialEq, Eq)]
enum SmbConnectField {
    Server,
    Share,
    Username,
    Password,
}

/// Validates the input and builds the connection result. If a field is empty, that field is
/// returned.
///
/// server / share / username / domain take the value with leading and trailing whitespace
/// (including tabs and full-width spaces) removed. If it were kept, the whitespace would flow as
/// it is into the UNC path, the profile of `connections/smb.json`, the key of the credentials
/// .dat and the decision of the destination to navigate to after connecting
/// (`smb_connect_target`), and the same share would become a different destination (#2506;
/// aligned with #1894, which drops the leading and trailing whitespace of a value resolved as a
/// location in the address bar). password keeps its whitespace, because whitespace is part of the
/// characters.
fn collect_result(input: SmbConnectInput) -> Result<SmbConnectResult, SmbConnectField> {
    let server = input.server.trim();
    if server.is_empty() {
        return Err(SmbConnectField::Server);
    }
    let share = input.share.trim();
    if share.is_empty() {
        return Err(SmbConnectField::Share);
    }

    let credential = if input.use_creds {
        let username = input.username.trim();
        if username.is_empty() {
            return Err(SmbConnectField::Username);
        }
        if input.password.is_empty() {
            return Err(SmbConnectField::Password);
        }
        let domain = input.domain.trim();
        Some(Credential::UsernamePassword {
            username: username.to_string(),
            domain: (!domain.is_empty()).then(|| domain.to_string()),
            password: input.password,
        })
    } else {
        None
    };

    Ok(SmbConnectResult {
        server: server.to_string(),
        share: share.to_string(),
        credential,
        save_credentials: input.use_creds && input.save_creds,
    })
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = Self::create_controls(window, self.h_font, self.dpi) {
            log::error!("SmbConnectDialog: failed to create controls: {}", e);
            DialogHelper::restore_parent_and_close(window);
            return LRESULT(0);
        }
        // Set the initial values in the edit controls
        if !self.initial.server.is_empty() {
            Self::set_edit_text(window, ID_SERVER_EDIT, &self.initial.server);
        }
        if !self.initial.share.is_empty() {
            Self::set_edit_text(window, ID_SHARE_EDIT, &self.initial.share);
        }
        // If there is a username, open and fill the credentials fields and focus the password.
        // The password is always empty so that it is entered again. "Save credentials" follows the
        // initial value (whether it had been saved).
        if let Some(username) = &self.initial.username {
            let mut checks = vec![ID_USE_CREDS];
            if self.initial.save_credentials {
                checks.push(ID_SAVE_CREDS);
            }
            for id in checks {
                unsafe {
                    if let Ok(ctrl) = GetDlgItem(Some(window), id) {
                        SendMessageW(ctrl, BM_SETCHECK, Some(WPARAM(BST_CHECKED as usize)), None);
                    }
                }
            }
            Self::set_cred_fields_enabled(window, true);
            Self::set_edit_text(window, ID_USER_EDIT, username);
            if let Some(domain) = &self.initial.domain {
                Self::set_edit_text(window, ID_DOMAIN_EDIT, domain);
            }
            unsafe {
                if let Ok(ctrl) = GetDlgItem(Some(window), ID_PASS_EDIT) {
                    let _ = SetFocus(Some(ctrl));
                }
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        match id {
            ID_USE_CREDS => {
                let enabled = Self::is_checked(window, ID_USE_CREDS);
                Self::set_cred_fields_enabled(window, enabled);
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

        // Recreate the font for the new DPI and apply it
        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, new_font);
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

        // Move the window to the size and position recommended by Windows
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

        // Rearrange all child controls to fit the new DPI
        let dpi = new_dpi;
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        let (x_connect, x_cancel) = (btn_xs[0], btn_xs[1]);

        let controls: &[(i32, i32, i32, i32, i32)] = &[
            (ID_SERVER_LABEL, MARGIN_LEFT, SERVER_Y + 2, LABEL_WIDTH, 20),
            (ID_SERVER_EDIT, EDIT_X, SERVER_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_SHARE_LABEL, MARGIN_LEFT, SHARE_Y + 2, LABEL_WIDTH, 20),
            (ID_SHARE_EDIT, EDIT_X, SHARE_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (
                ID_USE_CREDS,
                MARGIN_LEFT,
                USE_CREDS_Y,
                CHECKBOX_WIDTH,
                EDIT_HEIGHT,
            ),
            (
                ID_USER_LABEL,
                MARGIN_LEFT_CRED,
                USER_Y + 2,
                CRED_LABEL_W,
                20,
            ),
            (ID_USER_EDIT, EDIT_X, USER_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (
                ID_PASS_LABEL,
                MARGIN_LEFT_CRED,
                PASS_Y + 2,
                CRED_LABEL_W,
                20,
            ),
            (ID_PASS_EDIT, EDIT_X, PASS_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (
                ID_DOMAIN_LABEL,
                MARGIN_LEFT_CRED,
                DOMAIN_Y + 2,
                CRED_LABEL_W,
                20,
            ),
            (ID_DOMAIN_EDIT, EDIT_X, DOMAIN_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (
                ID_SAVE_CREDS,
                MARGIN_LEFT,
                SAVE_CREDS_Y,
                CHECKBOX_WIDTH,
                EDIT_HEIGHT,
            ),
        ];

        unsafe {
            for &(id, x, y, w, h) in controls {
                if let Ok(ctrl) = GetDlgItem(Some(window), id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        s(x, dpi),
                        s(y, dpi),
                        s(w, dpi),
                        s(h, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            // The buttons use the values of calc_right_aligned_buttons
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_CONNECT) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    x_connect,
                    s(BUTTON_Y, dpi),
                    s(96, dpi),
                    s(30, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_CANCEL_BTN) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    x_cancel,
                    s(BUTTON_Y, dpi),
                    s(96, dpi),
                    s(30, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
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

pub struct SmbConnectDialog;

impl SmbConnectDialog {
    /// Shows the modal dialog.
    /// `Some(result)` if OK is pressed and the validation succeeds, `None` otherwise.
    /// Each field of `initial` becomes the initial value of the corresponding input field. If
    /// `username` is `Some`, the credentials fields are opened and filled and the focus goes to
    /// the password field (the password is always empty).
    pub fn show(
        parent: HWND,
        h_font: HFONT,
        initial: &SmbConnectInitial,
    ) -> Option<SmbConnectResult> {
        // Get the DPI of the parent window and scale the controls and the window size
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            result: None,
            h_font,
            owned_font: None,
            dpi,
            initial: initial.clone(),
        }));

        let state_ptr = Rc::into_raw(state.clone());
        let title = crate::fl!("smb-connect-dialog-title");

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerSmbConnectDialog"),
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
                log::error!("SmbConnectDialog: failed to create window: {}", e);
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

    /// Every caption fits the control that shows it, in every catalog (#2988). The username label
    /// of ko wrapped to a second line the row did not have.
    #[test]
    fn smb_connect_text_fits_every_catalog() {
        use crate::presentation::dialogs::layout_constants::{
            assert_button_fits_in_every_catalog, assert_check_fits_in_every_catalog,
            assert_label_fits_in_every_catalog,
        };

        for key in ["smb-connect-dialog-server", "smb-connect-dialog-share"] {
            assert_label_fits_in_every_catalog(key, LABEL_WIDTH, 20);
        }
        for key in [
            "smb-connect-dialog-username",
            "smb-connect-dialog-password",
            "smb-connect-dialog-domain",
        ] {
            assert_label_fits_in_every_catalog(key, CRED_LABEL_W, 20);
        }
        for key in [
            "smb-connect-dialog-use-credentials",
            "smb-connect-dialog-save-credentials",
        ] {
            assert_check_fits_in_every_catalog(key, CHECKBOX_WIDTH);
        }
        assert_button_fits_in_every_catalog("smb-connect-dialog-connect", 96);
        assert_button_fits_in_every_catalog("common-cancel", 96);
    }

    fn profile(username: Option<&str>, domain: Option<&str>) -> ConnectionProfile {
        ConnectionProfile {
            scheme: "smb".to_string(),
            host: "srv".to_string(),
            port: None,
            path: Some("share".to_string()),
            username: username.map(str::to_string),
            domain: domain.map(str::to_string),
            display_name: None,
            credential_kind: None,
        }
    }

    /// Copies the server / share / username / domain of the profile as they are. None if there are
    /// no credentials
    #[test]
    fn smb_connect_initial_from_profile_copies_identity() {
        let got = SmbConnectInitial::from_profile(&profile(Some("alice"), Some("CORP")), true);
        assert_eq!(
            got,
            SmbConnectInitial {
                server: "srv".into(),
                share: "share".into(),
                username: Some("alice".into()),
                domain: Some("CORP".into()),
                save_credentials: true,
            }
        );

        let anon = SmbConnectInitial::from_profile(&profile(None, None), false);
        assert!(!anon.save_credentials);
        assert_eq!(anon.username, None);
        assert_eq!(anon.domain, None);
        assert_eq!(anon.server, "srv");
        assert_eq!(anon.share, "share");
    }

    /// From the input result, the username / domain of the credentials and "Save credentials" are
    /// carried over (it holds no password)
    #[test]
    fn smb_connect_initial_from_result_copies_username_and_domain() {
        let r = SmbConnectResult {
            server: "srv".into(),
            share: "share".into(),
            credential: Some(Credential::UsernamePassword {
                username: "bob".into(),
                domain: Some("D".into()),
                password: "pw".into(),
            }),
            save_credentials: true,
        };
        let got = SmbConnectInitial::from_result(&r);
        assert_eq!(got.username.as_deref(), Some("bob"));
        assert_eq!(got.domain.as_deref(), Some("D"));
        assert!(got.save_credentials);

        let anon = SmbConnectResult {
            credential: None,
            save_credentials: false,
            ..r
        };
        let anon = SmbConnectInitial::from_result(&anon);
        assert_eq!(anon.username, None);
        assert!(!anon.save_credentials);
    }

    fn conn(code: Option<u32>) -> AppError {
        AppError::SmbConnectionError {
            message: "m".into(),
            win32_code: code,
        }
    }

    /// The input after editing (not the value that was passed first)
    fn edited_result() -> SmbConnectResult {
        SmbConnectResult {
            server: "srv2".into(),
            share: "typo2".into(),
            credential: Some(Credential::UsernamePassword {
                username: "carol".into(),
                domain: Some("D".into()),
                password: "pw".into(),
            }),
            save_credentials: true,
        }
    }

    /// retry_after(): reopens also for a wrong share name (67 / 1244) and the remainder of the
    /// previous failure (31), in addition to the authentication errors, and the initial values
    /// are the input after editing (#2503)
    #[test]
    fn retry_after_reopens_on_dialog_failures_with_edited_input() {
        let r = edited_result();
        let expected = SmbConnectInitial {
            server: "srv2".into(),
            share: "typo2".into(),
            username: Some("carol".into()),
            domain: Some("D".into()),
            save_credentials: true,
        };
        for code in [5, 31, 67, 1244] {
            assert_eq!(
                SmbConnectInitial::retry_after(&conn(Some(code)), &r),
                Some(expected.clone()),
                "{code}"
            );
        }
        assert_eq!(
            SmbConnectInitial::retry_after(&AppError::SmbAuthError { server: "s".into() }, &r),
            Some(expected)
        );
    }

    fn input() -> SmbConnectInput {
        SmbConnectInput {
            server: "srv".into(),
            share: "share".into(),
            use_creds: true,
            username: "user".into(),
            password: "pw".into(),
            domain: "dom".into(),
            save_creds: true,
        }
    }

    /// collect_result(): drops the leading and trailing whitespace (including tabs and full-width
    /// spaces) of server / share / username / domain (#2506)
    #[test]
    fn collect_result_trims_server_share_username_domain() {
        let got = collect_result(SmbConnectInput {
            server: " srv\t".into(),
            share: "\u{3000}share ".into(),
            username: "  user ".into(),
            domain: "\tdom\u{3000}".into(),
            ..input()
        })
        .unwrap();
        assert_eq!(got.server, "srv");
        assert_eq!(got.share, "share");
        assert_eq!(
            got.credential,
            Some(Credential::UsernamePassword {
                username: "user".into(),
                domain: Some("dom".into()),
                password: "pw".into(),
            })
        );
        assert!(got.save_credentials);
    }

    /// collect_result(): the whitespace of password is part of the characters, so it is not
    /// dropped
    #[test]
    fn collect_result_keeps_password_whitespace() {
        let got = collect_result(SmbConnectInput {
            password: " pa ss ".into(),
            ..input()
        })
        .unwrap();
        let Some(Credential::UsernamePassword { password, .. }) = got.credential else {
            panic!("credential missing");
        };
        assert_eq!(password, " pa ss ");
    }

    /// collect_result(): a whitespace-only domain means none specified
    #[test]
    fn collect_result_blank_domain_is_none() {
        let got = collect_result(SmbConnectInput {
            domain: " \u{3000} ".into(),
            ..input()
        })
        .unwrap();
        let Some(Credential::UsernamePassword { domain, .. }) = got.credential else {
            panic!("credential missing");
        };
        assert_eq!(domain, None);
    }

    /// collect_result(): a whitespace-only server / share / username and an empty password return
    /// that field (checked in order from the top field)
    #[test]
    fn collect_result_rejects_blank_fields_in_order() {
        let all_blank = SmbConnectInput {
            server: " ".into(),
            share: "\t".into(),
            username: "\u{3000}".into(),
            password: String::new(),
            ..input()
        };
        assert_eq!(
            collect_result(all_blank).err(),
            Some(SmbConnectField::Server)
        );
        let cases = [
            (
                SmbConnectInput {
                    share: " \t ".into(),
                    username: " ".into(),
                    password: String::new(),
                    ..input()
                },
                SmbConnectField::Share,
            ),
            (
                SmbConnectInput {
                    username: " \u{3000} ".into(),
                    password: String::new(),
                    ..input()
                },
                SmbConnectField::Username,
            ),
            (
                SmbConnectInput {
                    password: String::new(),
                    ..input()
                },
                SmbConnectField::Password,
            ),
        ];
        for (inp, expected) in cases {
            assert_eq!(collect_result(inp).err(), Some(expected));
        }
    }

    /// collect_result(): if credentials are not used, the authentication fields are not looked at,
    /// and there are no credentials and nothing is saved
    #[test]
    fn collect_result_without_creds_ignores_cred_fields() {
        let got = collect_result(SmbConnectInput {
            use_creds: false,
            username: " ".into(),
            password: String::new(),
            save_creds: true,
            ..input()
        })
        .unwrap();
        assert_eq!(got.credential, None);
        assert!(!got.save_credentials);
    }

    /// retry_after(): for a failure that does not change even if the input is fixed, such as
    /// unreachable or a timeout, the dialog closes
    #[test]
    fn retry_after_closes_on_other_failures() {
        let r = edited_result();
        for code in [53, 64, 1219, 1231] {
            assert_eq!(
                SmbConnectInitial::retry_after(&conn(Some(code)), &r),
                None,
                "{code}"
            );
        }
        assert_eq!(SmbConnectInitial::retry_after(&conn(None), &r), None);
        assert_eq!(
            SmbConnectInitial::retry_after(&AppError::SmbTimeout { server: "s".into() }, &r),
            None
        );
    }
}
