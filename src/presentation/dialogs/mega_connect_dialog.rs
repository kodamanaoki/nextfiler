//! The MEGA connection dialog (#2536).
//!
//! Collects the email address, the password, the two-factor authentication code (optional) and
//! "Stay signed in (save the session)". It has the same structure as `seafile_connect_dialog`:
//! `ControlBuilder` + `DialogHandler` + `dialog_wnd_proc`, and since the destination is fixed to
//! `mega.nz`, **there are no fields for the server, the port or HTTPS**.
//!
//! - **The password is used only for the connection flow to exchange it for a session.** It is
//!   carried in the result of the dialog, but only the session is saved
//!   (`Credential::MegaSession`).
//! - **There is a two-factor authentication code field.** It is not sent when empty. When the
//!   server asks for it, the connection flow reopens this dialog keeping the input values (on a
//!   redisplay with `initial_password`, the focus is put on the code field).

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, ES_AUTOHSCROLL, ES_PASSWORD,
    GetDlgItem, GetWindowTextLengthW, GetWindowTextW, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW,
    SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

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
const ID_USER_LABEL: i32 = 101;
const ID_USER_EDIT: i32 = 102;
const ID_PASS_LABEL: i32 = 103;
const ID_PASS_EDIT: i32 = 104;
const ID_OTP_LABEL: i32 = 105;
const ID_OTP_EDIT: i32 = 106;
const ID_SAVE_CREDS: i32 = 107;
const ID_CONNECT: i32 = id::ID_OK;
const ID_CANCEL_BTN: i32 = id::ID_CANCEL;

// Layout constants (based on 96 DPI). The label column is 165 / 195, the same as the Seafile
// version (the longest, the Japanese `2 段階認証コード (任意):`, has a track record of fitting
// without being cut off on 150% DPI in Japanese).
const MARGIN_LEFT: i32 = 20;
const LABEL_WIDTH: i32 = 165;
const EDIT_X: i32 = 195;
const EDIT_WIDTH: i32 = DIALOG_WIDTH - 12 - EDIT_X;
const EDIT_HEIGHT: i32 = 22;
const CHECKBOX_WIDTH: i32 = DIALOG_WIDTH - 12 - MARGIN_LEFT;

const USER_Y: i32 = 20;
const PASS_Y: i32 = 55;
const OTP_Y: i32 = 90;
const SAVE_CREDS_Y: i32 = 125;
const BUTTON_Y: i32 = 171;
const BUTTON_AREA_TOP: i32 = BUTTON_Y - BUTTON_AREA_TOP_MARGIN;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12;

const ALL_CONTROL_IDS: [i32; 9] = [
    ID_USER_LABEL,
    ID_USER_EDIT,
    ID_PASS_LABEL,
    ID_PASS_EDIT,
    ID_OTP_LABEL,
    ID_OTP_EDIT,
    ID_SAVE_CREDS,
    ID_CONNECT,
    ID_CANCEL_BTN,
];

/// The result of the MEGA connection dialog. The connection flow receives it and performs the
/// sign-in (the exchange for a session), the persistence and the resolution of the FS.
pub struct MegaConnectResult {
    /// The sign-in name (an email address; becomes the `user` of `VirtualPath::Mega`).
    pub user: String,
    /// The password. **Used only for the exchange for a session, and not saved.**
    pub password: String,
    /// The two-factor authentication code. `None` if the field is blank.
    pub otp: Option<String>,
    pub save_credentials: bool,
}

struct DialogState {
    result: Option<MegaConnectResult>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    initial_user: String,
    /// `Some` only on a redisplay (after a request for a two-factor authentication code).
    initial_password: Option<String>,
    /// The initial state of "Stay signed in (save the session)". On reopening, the previous choice
    /// is kept.
    initial_save: bool,
}

impl DialogState {
    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<()> {
        // Without ES_AUTOHSCROLL a single-line EDIT discards input at the right edge of the
        // visible width (#985).
        let edit_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32);
        let secret_style = edit_style | WINDOW_STYLE(ES_PASSWORD as u32);
        let checkbox_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX as u32);

        let row = |y: i32,
                   label_id: i32,
                   edit_id: i32,
                   label: &str,
                   style: WINDOW_STYLE|
         -> anyhow::Result<()> {
            ControlBuilder::new(window, dpi)
                .text(label)
                .rect(MARGIN_LEFT, y + 2, LABEL_WIDTH, 20)
                .id(label_id)
                .build()?;
            ControlBuilder::new(window, dpi)
                .class(w!("EDIT"))
                .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
                .style(style)
                .rect(EDIT_X, y, EDIT_WIDTH, EDIT_HEIGHT)
                .id(edit_id)
                .build()?;
            Ok(())
        };
        row(
            USER_Y,
            ID_USER_LABEL,
            ID_USER_EDIT,
            &crate::fl!("mega-connect-dialog-email"),
            edit_style,
        )?;
        row(
            PASS_Y,
            ID_PASS_LABEL,
            ID_PASS_EDIT,
            &crate::fl!("mega-connect-dialog-password"),
            secret_style,
        )?;
        row(
            OTP_Y,
            ID_OTP_LABEL,
            ID_OTP_EDIT,
            &crate::fl!("mega-connect-dialog-otp"),
            edit_style,
        )?;

        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("mega-connect-dialog-save-credentials"))
            .style(checkbox_style)
            .rect(MARGIN_LEFT, SAVE_CREDS_Y, CHECKBOX_WIDTH, EDIT_HEIGHT)
            .id(ID_SAVE_CREDS)
            .build()?;

        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("mega-connect-dialog-connect"))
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

    fn focus(window: HWND, ctrl_id: i32) {
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                let _ = SetFocus(Some(ctrl));
            }
        }
    }

    fn error(window: HWND, msg: &str, focus_id: i32) {
        DialogHelper::show_error_message(window, &crate::fl!("mega-connect-dialog-title"), msg);
        Self::focus(window, focus_id);
    }

    fn validate_and_collect(&self, window: HWND) -> Option<MegaConnectResult> {
        let user = Self::get_edit_text(window, ID_USER_EDIT).trim().to_string();
        if user.is_empty() {
            Self::error(
                window,
                &crate::fl!("mega-connect-dialog-error-empty-email"),
                ID_USER_EDIT,
            );
            return None;
        }
        // Leading and trailing whitespace can be valid characters of a password, so do not trim.
        let password = Self::get_edit_text(window, ID_PASS_EDIT);
        if password.is_empty() {
            Self::error(
                window,
                &crate::fl!("mega-connect-dialog-error-empty-password"),
                ID_PASS_EDIT,
            );
            return None;
        }
        let otp = Self::get_edit_text(window, ID_OTP_EDIT).trim().to_string();

        Some(MegaConnectResult {
            user,
            password,
            otp: (!otp.is_empty()).then_some(otp),
            save_credentials: Self::is_checked(window, ID_SAVE_CREDS),
        })
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = Self::create_controls(window, self.h_font, self.dpi) {
            log::error!("MegaConnectDialog: failed to create controls: {}", e);
            DialogHelper::restore_parent_and_close(window);
            return LRESULT(0);
        }
        if !self.initial_user.is_empty() {
            Self::set_edit_text(window, ID_USER_EDIT, &self.initial_user);
        }
        Self::set_checked(window, ID_SAVE_CREDS, self.initial_save);
        // When reopened because of a request for a two-factor authentication code, restore the
        // password that was already entered so that the user can continue from the code field.
        if let Some(password) = &self.initial_password {
            Self::set_edit_text(window, ID_PASS_EDIT, password);
            Self::focus(window, ID_OTP_EDIT);
        } else if !self.initial_user.is_empty() {
            Self::focus(window, ID_PASS_EDIT);
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        match id {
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
            (ID_USER_LABEL, MARGIN_LEFT, USER_Y + 2, LABEL_WIDTH, 20),
            (ID_USER_EDIT, EDIT_X, USER_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_PASS_LABEL, MARGIN_LEFT, PASS_Y + 2, LABEL_WIDTH, 20),
            (ID_PASS_EDIT, EDIT_X, PASS_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_OTP_LABEL, MARGIN_LEFT, OTP_Y + 2, LABEL_WIDTH, 20),
            (ID_OTP_EDIT, EDIT_X, OTP_Y, EDIT_WIDTH, EDIT_HEIGHT),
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

pub struct MegaConnectDialog;

impl MegaConnectDialog {
    /// Shows the modal dialog. `Some(result)` if Connect is pressed and the validation succeeds.
    ///
    /// `initial_user` is the initial value of the email field (when opened as a fallback from the
    /// address bar `mega://alice@example.com`, or for editing). Passing `initial_password`
    /// restores the password that was already entered and puts the focus on the code field (for
    /// the redisplay after a request for a two-factor authentication code). `initial_save` is the
    /// initial state of "Stay signed in (save the session)" (`true` the first time; on reopening,
    /// the previous choice is passed).
    pub fn show(
        parent: HWND,
        h_font: HFONT,
        initial_user: Option<&str>,
        initial_password: Option<&str>,
        initial_save: bool,
    ) -> Option<MegaConnectResult> {
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            result: None,
            h_font,
            owned_font: None,
            dpi,
            initial_user: initial_user.unwrap_or("").to_string(),
            initial_password: initial_password.map(str::to_string),
            initial_save,
        }));

        let state_ptr = Rc::into_raw(state.clone());
        let title = crate::fl!("mega-connect-dialog-title");

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerMegaConnectDialog"),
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
                log::error!("MegaConnectDialog: failed to create window: {}", e);
                unsafe {
                    let _ = Rc::from_raw(state_ptr);
                }
                None
            }
        }
    }
}
