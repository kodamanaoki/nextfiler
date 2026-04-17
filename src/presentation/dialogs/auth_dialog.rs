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
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const AUTH_TIMEOUT_TIMER: usize = 10;
const AUTH_TIMEOUT_MS: u32 = 120_000; // 120秒
pub const WM_APP_AUTHORIZATION_COMPLETE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 99;

const ID_MESSAGE: i32 = 101;
const ID_DESCRIPTION: i32 = 102;
const ID_CANCEL: i32 = 2;

// レイアウト定数（96 DPI 基準）
const TEXT_MARGIN_X: i32 = 30;
const TEXT_WIDTH: i32 = 340;
const MESSAGE_Y: i32 = 20;
const MESSAGE_H: i32 = 25;
const DESCRIPTION_Y: i32 = 55;
const DESCRIPTION_H: i32 = 60; // 2行テキスト分 + 余裕
const CANCEL_BUTTON_Y: i32 = 127; // DESCRIPTION_Y(55) + DESCRIPTION_H(60) + BUTTON_AREA_TOP_MARGIN(12)
const DIALOG_HEIGHT: i32 = 169; // CANCEL_BUTTON_Y(127) + BUTTON_H(30) + 下マージン(12)

struct AuthDialogState {
    window: HWND,
    _parent: HWND,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    cancelled: bool,
    dpi: u32,
}

impl DialogHandler for AuthDialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        self.window = window;
        let instance = unsafe { GetModuleHandleW(None).unwrap_or_default() };
        let dpi = self.dpi;

        // メッセージテキスト
        let msg = crate::fl!("auth-dialog-message");
        let msg_w: Vec<u16> = msg.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                PCWSTR(msg_w.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                s(TEXT_MARGIN_X, dpi),
                s(MESSAGE_Y, dpi),
                s(TEXT_WIDTH, dpi),
                s(MESSAGE_H, dpi),
                Some(window),
                Some(HMENU(ID_MESSAGE as isize as *mut _)),
                Some(instance.into()),
                None,
            )
            .unwrap_or_default();
        }

        // 説明テキスト
        let desc = crate::fl!("auth-dialog-description");
        let desc_w: Vec<u16> = desc.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                PCWSTR(desc_w.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                s(TEXT_MARGIN_X, dpi),
                s(DESCRIPTION_Y, dpi),
                s(TEXT_WIDTH, dpi),
                s(DESCRIPTION_H, dpi),
                Some(window),
                Some(HMENU(ID_DESCRIPTION as isize as *mut _)),
                Some(instance.into()),
                None,
            )
            .unwrap_or_default();

            // キャンセルボタン（右端マージン 12px に揃える）
            let x_cancel =
                DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 1, dpi)[0];
            let cancel = crate::fl!("common-cancel");
            let cancel_w: Vec<u16> = cancel.encode_utf16().chain(std::iter::once(0)).collect();
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                PCWSTR(cancel_w.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                x_cancel,
                s(CANCEL_BUTTON_Y, dpi),
                s(96, dpi),
                s(30, dpi),
                Some(window),
                Some(HMENU(ID_CANCEL as isize as *mut _)),
                Some(instance.into()),
                None,
            )
            .unwrap_or_default();

            // タイムアウトタイマー設定
            let _ = SetTimer(Some(window), AUTH_TIMEOUT_TIMER, AUTH_TIMEOUT_MS, None);
        }

        DialogHelper::apply_font_to_controls(
            window,
            &[ID_MESSAGE, ID_DESCRIPTION, ID_CANCEL],
            self.h_font,
        );
        LRESULT(0)
    }

    fn on_command(&mut self, _window: HWND, id: i32) -> LRESULT {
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

        // フォントを新しい DPI 用に再生成して適用する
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

        // ウィンドウを Windows 推奨サイズ・位置に移動する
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

        // 子コントロールを新しい DPI に合わせて再配置する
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
    /// 認証待機ダイアログを表示（モーダル）
    /// 戻り値: true=正常クローズ, false=キャンセル/タイムアウト
    pub fn show<F>(parent: HWND, h_font: HFONT, on_created: F) -> bool
    where
        F: FnOnce(HWND),
    {
        let dpi = unsafe {
            let d = GetDpiForWindow(parent);
            if d == 0 { BASE_DPI } else { d }
        };

        let state = Rc::new(RefCell::new(AuthDialogState {
            window: HWND::default(),
            _parent: parent,
            h_font,
            owned_font: None,
            cancelled: false,
            dpi,
        }));

        let state_ptr = Rc::into_raw(state.clone());
        let title = crate::fl!("auth-dialog-title");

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
