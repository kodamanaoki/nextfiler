use crate::application::navigator::service_display_label;
use crate::domain::auth::ServiceType;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::{
    BASE_DPI, BUTTON_AREA_TOP_MARGIN, DIALOG_WIDTH,
};
use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

const AUTH_TIMEOUT_TIMER: usize = 10;
const AUTH_TIMEOUT_MS: u32 = 120_000; // 120 seconds
pub const WM_APP_AUTHORIZATION_COMPLETE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 99;

const ID_MESSAGE: i32 = 101;
const ID_DESCRIPTION: i32 = 102;
const ID_CANCEL: i32 = 2;

// Layout constants (based on 96 DPI)
const TEXT_MARGIN_X: i32 = 30;
const TEXT_WIDTH: i32 = 340;
const MESSAGE_Y: i32 = 20;
const MESSAGE_H: i32 = 40; // two lines (de wraps, #2988)
const DESCRIPTION_Y: i32 = 70;
const DESCRIPTION_H: i32 = 80; // four lines: de wraps to four (#2988)
const CANCEL_BUTTON_Y: i32 = 162; // DESCRIPTION_Y(70) + DESCRIPTION_H(80) + BUTTON_AREA_TOP_MARGIN(12)
const DIALOG_HEIGHT: i32 = 204; // CANCEL_BUTTON_Y(162) + BUTTON_H(30) + bottom margin(12)

struct AuthDialogState {
    window: HWND,
    _parent: HWND,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    cancelled: bool,
    dpi: u32,
    /// The display label of the service being authenticated ("Google Drive" and so on). The title
    /// is resolved in the body of [`AuthWaitDialog::show`] and the description in
    /// [`DialogHandler::on_create`], so it is carried around as state.
    service_label: String,
}

impl DialogHandler for AuthDialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        self.window = window;
        let dpi = self.dpi;

        // The message text
        let _ = ControlBuilder::new(window, dpi)
            .text(&crate::fl!("auth-dialog-message"))
            .rect(TEXT_MARGIN_X, MESSAGE_Y, TEXT_WIDTH, MESSAGE_H)
            .id(ID_MESSAGE)
            .build();

        // The description text
        let _ = ControlBuilder::new(window, dpi)
            .text(&crate::fl!(
                "auth-dialog-description",
                service = self.service_label.clone()
            ))
            .rect(TEXT_MARGIN_X, DESCRIPTION_Y, TEXT_WIDTH, DESCRIPTION_H)
            .id(ID_DESCRIPTION)
            .build();

        // The Cancel button (aligned to the right margin of 12px)
        let x_cancel = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 1, dpi)[0];
        let _ = ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-cancel"))
            .style(WS_CHILD | WS_VISIBLE)
            .rect_raw(x_cancel, s(CANCEL_BUTTON_Y, dpi), s(96, dpi), s(30, dpi))
            .id(ID_CANCEL)
            .build();

        // Set the timeout timer
        unsafe {
            let _ = SetTimer(Some(window), AUTH_TIMEOUT_TIMER, AUTH_TIMEOUT_MS, None);
        }

        DialogHelper::apply_font_to_controls(
            window,
            &[ID_MESSAGE, ID_DESCRIPTION, ID_CANCEL],
            self.h_font,
        );
        LRESULT(0)
    }

    fn on_command(&mut self, _window: HWND, id: i32, _code: u32) -> LRESULT {
        if id == ID_CANCEL {
            self.cancelled = true;
            DialogHelper::restore_parent_and_close(self.window);
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(CANCEL_BUTTON_Y, self.dpi) - s(BUTTON_AREA_TOP_MARGIN, self.dpi))
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        use windows::Win32::Graphics::Gdi::{DeleteObject, InvalidateRect};
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };

        self.dpi = new_dpi;

        // Recreate the font for the new DPI and apply it
        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(
                window,
                &[ID_MESSAGE, ID_DESCRIPTION, ID_CANCEL],
                new_font,
            );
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

        // Rearrange the child controls to fit the new DPI
        let dpi = new_dpi;
        let x_cancel = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 1, dpi)[0];

        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_MESSAGE) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    s(TEXT_MARGIN_X, dpi),
                    s(MESSAGE_Y, dpi),
                    s(TEXT_WIDTH, dpi),
                    s(MESSAGE_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_DESCRIPTION) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    s(TEXT_MARGIN_X, dpi),
                    s(DESCRIPTION_Y, dpi),
                    s(TEXT_WIDTH, dpi),
                    s(DESCRIPTION_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_CANCEL) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    x_cancel,
                    s(CANCEL_BUTTON_Y, dpi),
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
        use windows::Win32::Graphics::Gdi::DeleteObject;
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        window: HWND,
        message: u32,
        wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        match message {
            WM_TIMER if wparam.0 == AUTH_TIMEOUT_TIMER => {
                unsafe {
                    let _ = KillTimer(Some(window), AUTH_TIMEOUT_TIMER);
                }
                self.cancelled = true;
                DialogHelper::restore_parent_and_close(window);
                Some(LRESULT(0))
            }
            WM_APP_AUTHORIZATION_COMPLETE => {
                self.cancelled = false;
                DialogHelper::restore_parent_and_close(window);
                Some(LRESULT(0))
            }
            _ => None,
        }
    }
}

pub struct AuthWaitDialog;

impl AuthWaitDialog {
    /// Shows the authentication wait dialog (modal).
    ///
    /// - `service`: the service being authenticated. The service name is inserted into the title
    ///   and the description (#1515. Before it was passed, the fixed SharePoint wording appeared
    ///   for every service). The display name is looked up from [`service_display_label`] of the
    ///   unified scheme registry (the single source for display).
    ///
    /// Return value: true = closed normally, false = canceled / timed out
    pub fn show<F>(parent: HWND, h_font: HFONT, service: ServiceType, on_created: F) -> bool
    where
        F: FnOnce(HWND),
    {
        let dpi = unsafe {
            let d = GetDpiForWindow(parent);
            if d == 0 { BASE_DPI } else { d }
        };

        // `service_display_label` gives `None` for anything but a cloud kind. Every variant of
        // `ServiceType` is a cloud kind, so at present this is always `Some`, but it falls to the
        // locale-independent `brand_name` so that the title is never empty.
        let service_label =
            service_display_label(service).unwrap_or_else(|| service.brand_name().to_string());

        let state = Rc::new(RefCell::new(AuthDialogState {
            window: HWND::default(),
            _parent: parent,
            h_font,
            owned_font: None,
            cancelled: false,
            dpi,
            service_label: service_label.clone(),
        }));

        let state_ptr = Rc::into_raw(state.clone());
        let title = crate::fl!("auth-dialog-title", service = service_label);

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerAuthDialog"),
            title: &title,
            width: s(DIALOG_WIDTH, dpi),
            height: s(DIALOG_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<AuthDialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        });

        match handle {
            Ok(hwnd) => {
                on_created(hwnd);
                DialogHelper::run_modal_loop(parent, hwnd);
                let cancelled = state.borrow().cancelled;
                !cancelled
            }
            Err(_) => {
                unsafe {
                    let _ = Rc::from_raw(state_ptr);
                }
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::PCWSTR;

    /// Every caption fits the control that shows it, in every catalog (#2988). This window cannot
    /// be opened on a real machine without an account, so the measurement is what guards it. The
    /// service name is the longest one the dialog is opened for.
    #[test]
    fn auth_dialog_text_fits_every_catalog() {
        use crate::presentation::dialogs::layout_constants::{
            assert_button_fits_in_every_catalog, assert_label_fits_in_every_catalog,
            assert_label_with_samples_fits_in_every_catalog,
        };

        assert_label_fits_in_every_catalog("auth-dialog-message", TEXT_WIDTH, MESSAGE_H);
        assert_label_with_samples_fits_in_every_catalog(
            "auth-dialog-description",
            &[("service", "Microsoft OneDrive")],
            TEXT_WIDTH,
            DESCRIPTION_H,
        );
        assert_button_fits_in_every_catalog("common-cancel", 96);

        // The rows stack without overlapping, and the dialog fits a small work area (545).
        const {
            assert!(MESSAGE_Y + MESSAGE_H <= DESCRIPTION_Y);
            assert!(DESCRIPTION_Y + DESCRIPTION_H <= CANCEL_BUTTON_Y);
            assert!(DIALOG_HEIGHT <= 545);
        }
    }

    /// A stand-in for the dialog, for verification. What `IsDialogMessageW` looks at is the style
    /// of the children, not the class, so a plain window that is not a registered class is enough.
    fn host() -> HWND {
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                400,
                200,
                None,
                None,
                None,
                None,
            )
        }
        .expect("cannot create the window for verification")
    }

    /// This dialog has only one operable element, Cancel. If `WS_TABSTOP` is dropped, there is no
    /// tab stop at all and **Tab dies completely** — this window appears while waiting for browser
    /// authentication, so it could no longer be canceled with the keyboard alone (#1682).
    ///
    /// What is measured is `GetNextDlgTabItem` (the function `IsDialogMessageW` uses to decide
    /// where Tab goes). Passing `None` returns the head of the tab order.
    #[test]
    fn the_only_control_is_reachable_by_tab() {
        let host = host();
        let mut state = AuthDialogState {
            window: HWND::default(),
            _parent: HWND::default(),
            h_font: HFONT::default(),
            owned_font: None,
            cancelled: false,
            dpi: BASE_DPI,
            service_label: "Google Drive".to_string(),
        };
        state.on_create(host);

        let cancel = unsafe { GetDlgItem(Some(host), ID_CANCEL) }.expect("Cancel not found");
        let first = unsafe { GetNextDlgTabItem(host, None, false) }
            .expect("no tab stop at all (Tab is dead)");

        assert_eq!(first, cancel, "the destination of Tab is not Cancel");

        unsafe {
            let _ = KillTimer(Some(host), AUTH_TIMEOUT_TIMER);
            let _ = DestroyWindow(host);
        }
    }
}
