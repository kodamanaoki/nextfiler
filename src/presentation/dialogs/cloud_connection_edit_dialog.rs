use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::Controls::EM_SETSEL;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, ES_AUTOHSCROLL, GetDlgItem, GetWindowTextLengthW, GetWindowTextW,
    SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos, SetWindowTextW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU,
    WS_VISIBLE,
};
use windows::core::w;

use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::{BUTTON_AREA_TOP_MARGIN, DIALOG_WIDTH};

const ID_URL_LABEL: i32 = 101;
const ID_URL_EDIT: i32 = 102;
const ID_NAME_LABEL: i32 = 103;
const ID_NAME_EDIT: i32 = 104;
const ID_OK_BTN: i32 = id::ID_OK;
const ID_CANCEL_BTN: i32 = id::ID_CANCEL;

const MARGIN: i32 = 20;
/// The x coordinate and width shared by the labels and the edits
const FIELD_X: i32 = MARGIN;
const FIELD_W: i32 = DIALOG_WIDTH - MARGIN * 2;
const EDIT_H: i32 = 22;
const LABEL_H: i32 = 18;
/// The vertical gap between a label and an edit
const LABEL_EDIT_GAP: i32 = 4;

const URL_LABEL_Y: i32 = 12;
const URL_EDIT_Y: i32 = URL_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const NAME_LABEL_Y: i32 = URL_EDIT_Y + EDIT_H + 14;
const NAME_EDIT_Y: i32 = NAME_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const BUTTON_Y: i32 = NAME_EDIT_Y + EDIT_H + 14 + BUTTON_AREA_TOP_MARGIN;
const BUTTON_AREA_TOP: i32 = BUTTON_Y - BUTTON_AREA_TOP_MARGIN;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12;

const ALL_CONTROL_IDS: [i32; 6] = [
    ID_URL_LABEL,
    ID_URL_EDIT,
    ID_NAME_LABEL,
    ID_NAME_EDIT,
    ID_OK_BTN,
    ID_CANCEL_BTN,
];

/// Checks the trimmed, non-empty URL on OK: `Ok` carries the path to store, `Err` the message to
/// show while the form stays open. It owns what it reads, so nothing of the caller stays borrowed
/// across the form's modal loop.
pub type UrlValidator = Box<dyn Fn(&str) -> Result<String, String>>;

struct DialogState {
    result: Option<(String, Option<String>)>,
    /// The title of this form (Add or Edit), also used for its error messages.
    title: String,
    validate: UrlValidator,
    initial_url: String,
    initial_label: String,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<()> {
        // ES_AUTOHSCROLL: without it a single-line EDIT discards key input at the right edge of the
        // visible width (the Win32 default). Required because the URL field must accept a string
        // longer than the visible width (#985).
        let edit_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32);

        // The URL label (above the field)
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("cloud-connection-edit-label-url"))
            .rect(FIELD_X, URL_LABEL_Y, FIELD_W, LABEL_H)
            .id(ID_URL_LABEL)
            .build()?;
        // The URL edit
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(edit_style)
            .rect(FIELD_X, URL_EDIT_Y, FIELD_W, EDIT_H)
            .id(ID_URL_EDIT)
            .build()?;

        // The display name label (above the field)
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("cloud-connection-edit-label-name"))
            .rect(FIELD_X, NAME_LABEL_Y, FIELD_W, LABEL_H)
            .id(ID_NAME_LABEL)
            .build()?;
        // The display name edit
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(edit_style)
            .rect(FIELD_X, NAME_EDIT_Y, FIELD_W, EDIT_H)
            .id(ID_NAME_EDIT)
            .build()?;

        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        let (x_ok, x_cancel) = (btn_xs[0], btn_xs[1]);

        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-ok"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            .rect_raw(x_ok, s(BUTTON_Y, dpi), s(96, dpi), s(30, dpi))
            .id(ID_OK_BTN)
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

        DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, h_font);
        Ok(())
    }

    fn set_initial_text(window: HWND, initial_url: &str, initial_label: &str) {
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_URL_EDIT) {
                let encoded: Vec<u16> = initial_url
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let _ = SetWindowTextW(ctrl, windows::core::PCWSTR(encoded.as_ptr()));
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_NAME_EDIT) {
                let encoded: Vec<u16> = initial_label
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let _ = SetWindowTextW(ctrl, windows::core::PCWSTR(encoded.as_ptr()));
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

    /// Shows `message` and returns to the URL field with its text selected, so that the input is
    /// kept for correcting (#2948).
    fn reject_url(&self, window: HWND, message: &str) {
        DialogHelper::show_error_message(window, &self.title, message);
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_URL_EDIT) {
                let _ = SetFocus(Some(ctrl));
                SendMessageW(ctrl, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
            }
        }
    }

    fn validate_and_collect(&self, window: HWND) -> Option<(String, Option<String>)> {
        let url = Self::get_edit_text(window, ID_URL_EDIT);
        let url = url.trim();
        if url.is_empty() {
            self.reject_url(window, &crate::fl!("cloud-connection-edit-error-empty-url"));
            return None;
        }
        let path = match (self.validate)(url) {
            Ok(path) => path,
            Err(message) => {
                self.reject_url(window, &message);
                return None;
            }
        };
        let name = Self::get_edit_text(window, ID_NAME_EDIT);
        let name = name.trim().to_string();
        let label = if name.is_empty() { None } else { Some(name) };
        Some((path, label))
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = Self::create_controls(window, self.h_font, self.dpi) {
            log::error!(
                "CloudConnectionEditDialog: failed to create controls: {}",
                e
            );
            DialogHelper::restore_parent_and_close(window);
            return LRESULT(0);
        }
        let url = self.initial_url.clone();
        let label = self.initial_label.clone();
        Self::set_initial_text(window, &url, &label);
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_URL_EDIT) {
                let _ = SetFocus(Some(ctrl));
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        match id {
            ID_OK_BTN => {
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

        let dpi = new_dpi;
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        let (x_ok, x_cancel) = (btn_xs[0], btn_xs[1]);

        let controls: &[(i32, i32, i32, i32, i32)] = &[
            (ID_URL_LABEL, FIELD_X, URL_LABEL_Y, FIELD_W, LABEL_H),
            (ID_URL_EDIT, FIELD_X, URL_EDIT_Y, FIELD_W, EDIT_H),
            (ID_NAME_LABEL, FIELD_X, NAME_LABEL_Y, FIELD_W, LABEL_H),
            (ID_NAME_EDIT, FIELD_X, NAME_EDIT_Y, FIELD_W, EDIT_H),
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
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_OK_BTN) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    x_ok,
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

pub struct CloudConnectionEditDialog;

impl CloudConnectionEditDialog {
    /// Shows the modal dialog for adding or editing a destination.
    /// If `initial_url`/`initial_label` are Some, it is in edit mode (the initial values are set in
    /// the form). OK runs `validate` on the URL and keeps the form open while it fails, so a
    /// rejected input is not lost (#2948). It returns `Some((path, label))` with the path that
    /// `validate` returned (label is None if left blank). Cancel gives `None`.
    pub fn show(
        parent: HWND,
        h_font: HFONT,
        initial_url: Option<&str>,
        initial_label: Option<&str>,
        validate: UrlValidator,
    ) -> Option<(String, Option<String>)> {
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let is_edit = initial_url.is_some();
        let title = if is_edit {
            crate::fl!("cloud-connection-edit-title-edit")
        } else {
            crate::fl!("cloud-connection-edit-title-add")
        };

        let state = Rc::new(RefCell::new(DialogState {
            result: None,
            title: title.clone(),
            validate,
            initial_url: initial_url.unwrap_or("").to_string(),
            initial_label: initial_label.unwrap_or("").to_string(),
            h_font,
            owned_font: None,
            dpi,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerCloudConnectionEditDialog"),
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
                let state = unsafe { Rc::from_raw(state_ptr) };
                state.borrow_mut().result.take()
            }
            Err(e) => {
                log::error!("CloudConnectionEditDialog: failed to create window: {}", e);
                unsafe {
                    let _ = Rc::from_raw(state_ptr);
                }
                None
            }
        }
    }
}
