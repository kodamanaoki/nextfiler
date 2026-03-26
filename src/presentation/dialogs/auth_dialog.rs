use crate::presentation::dialogs::dialog_helper::{DialogHelper, WindowCreateParams};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_WINDOW, GetSysColorBrush, HDC, HFONT, SetBkMode, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const AUTH_TIMEOUT_TIMER: usize = 10;
const AUTH_TIMEOUT_MS: u32 = 120_000; // 120秒
pub const WM_APP_AUTHORIZATION_COMPLETE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 99;

const ID_MESSAGE: i32 = 101;
const ID_DESCRIPTION: i32 = 102;
const ID_CANCEL: i32 = 2;

struct AuthDialogState {
    window: HWND,
    _parent: HWND,
    h_font: HFONT,
    cancelled: bool,
}

impl DialogHandler for AuthDialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        self.window = window;
        let instance = unsafe { GetModuleHandleW(None).unwrap_or_default() };

        // メッセージテキスト
        let msg = crate::fl!("auth-dialog-message");
        let msg_w: Vec<u16> = msg.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                PCWSTR(msg_w.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                30,
                20,
                340,
                25,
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
                30,
                55,
                340,
                80,
                Some(window),
                Some(HMENU(ID_DESCRIPTION as isize as *mut _)),
                Some(instance.into()),
                None,
            )
            .unwrap_or_default();

            // キャンセルボタン (IDCANCEL = 2)
            let cancel = crate::fl!("common-cancel");
            let cancel_w: Vec<u16> = cancel.encode_utf16().chain(std::iter::once(0)).collect();
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                PCWSTR(cancel_w.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                150,
                145,
                100,
                30,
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
            // IDCANCEL
            self.cancelled = true;
            DialogHelper::restore_parent_and_close(self.window);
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
            WM_CTLCOLORSTATIC => {
                let hdc = HDC(wparam.0 as _);
                unsafe {
                    SetBkMode(hdc, TRANSPARENT);
                    Some(LRESULT(GetSysColorBrush(COLOR_WINDOW).0 as isize))
                }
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
        let state = Rc::new(RefCell::new(AuthDialogState {
            window: HWND::default(),
            _parent: parent,
            h_font,
            cancelled: false,
        }));

        let state_ptr = Rc::into_raw(state.clone());
        let title = crate::fl!("auth-dialog-title");

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerAuthDialog"),
            title: &title,
            width: 400,
            height: 205,
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<AuthDialogState>,
            state_ptr: state_ptr as *mut _,
            dpi: 0,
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
