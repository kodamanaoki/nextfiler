use crate::application::file_service::WM_APP_FILE_OP_CANCEL;
use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{PBM_SETPOS, PBM_SETRANGE32};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, GWLP_USERDATA, GetWindowLongPtrW, KillTimer,
    PostMessageW, SW_SHOW, SendMessageW, SetTimer, SetWindowLongPtrW, SetWindowTextW, ShowWindow,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_DESTROY, WM_SETFONT,
    WM_TIMER, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::presentation::dialogs::dialog_helper::{DialogHelper, WindowCreateParams};

const TIMER_ID: usize = 1;

pub struct FileProgressDialog {
    parent: HWND,
    state_ptr: *const RefCell<ProgressDialogState>,
    pub hwnd: HWND,
}

struct ProgressDialogState {
    window: HWND,
    progress_bar: HWND,
    item_text: HWND,
    _cancel_button: HWND,
    parent: HWND,
    h_font: HFONT,
}

impl FileProgressDialog {
    pub fn new(parent: HWND) -> Self {
        Self {
            parent,
            state_ptr: std::ptr::null(),
            hwnd: HWND::default(),
        }
    }

    pub fn show(&mut self, title: &str, h_font: HFONT) -> anyhow::Result<()> {
        let class_name = w!("NextFilerProgressDialog");

        let state = Rc::new(RefCell::new(ProgressDialogState {
            window: HWND::default(),
            progress_bar: HWND::default(),
            item_text: HWND::default(),
            _cancel_button: HWND::default(),
            parent: self.parent,
            h_font,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name,
            title,
            width: 400,
            height: 150,
            // 最初は WS_VISIBLE なしとして遅延表示する
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_BORDER,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: Self::wnd_proc,
            state_ptr: state_ptr as *mut _,
        })
        .inspect_err(|_e| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        self.hwnd = handle;
        self.state_ptr = state_ptr;

        // 500ミリ秒後に表示させるタイマーを設定
        unsafe {
            let _ = SetTimer(Some(handle), TIMER_ID, 500, None);
        }

        Ok(())
    }

    pub fn set_progress(&self, total: usize, processed: usize, item_name: &str) {
        if self.state_ptr.is_null() {
            return;
        }
        let state = unsafe { (*self.state_ptr).borrow() };
        if state.progress_bar.0.is_null() || state.item_text.0.is_null() {
            return;
        }

        unsafe {
            // プログレスバーの範囲設定
            let _ = SendMessageW(
                state.progress_bar,
                PBM_SETRANGE32,
                Some(WPARAM(0)),
                Some(LPARAM(total as isize)),
            );
            // 現在位置設定
            let _ = SendMessageW(
                state.progress_bar,
                PBM_SETPOS,
                Some(WPARAM(processed)),
                None,
            );

            // テキスト設定
            let text_wide: Vec<u16> = item_name.encode_utf16().chain(std::iter::once(0)).collect();
            let _ = SetWindowTextW(state.item_text, PCWSTR(text_wide.as_ptr()));
        }
    }

    pub fn close(&mut self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = SendMessageW(self.hwnd, WM_CLOSE, None, None);
            }
            self.hwnd = HWND::default();
        }
    }

    unsafe extern "system" fn wnd_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe {
            match message {
                WM_CREATE => Self::on_create(window, lparam),
                WM_TIMER => {
                    if wparam.0 == TIMER_ID {
                        let _ = KillTimer(Some(window), TIMER_ID);
                        let _ = ShowWindow(window, SW_SHOW);
                        let _ = windows::Win32::Graphics::Gdi::UpdateWindow(window);
                    }
                    LRESULT(0)
                }
                WM_COMMAND => Self::on_command(window, wparam),
                WM_CLOSE => DefWindowProcW(window, message, wparam, lparam),
                WM_DESTROY => {
                    let state_ptr = GetWindowLongPtrW(window, GWLP_USERDATA)
                        as *const RefCell<ProgressDialogState>;
                    if !state_ptr.is_null() {
                        let _ = Rc::from_raw(state_ptr);
                    }
                    LRESULT(0)
                }
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
        }
    }

    unsafe fn on_create(window: HWND, lparam: LPARAM) -> LRESULT {
        unsafe {
            let create_struct = lparam.0 as *mut CREATESTRUCTW;
            let state_ptr = (*create_struct).lpCreateParams as *const RefCell<ProgressDialogState>;
            SetWindowLongPtrW(window, GWLP_USERDATA, state_ptr as isize);

            let h_font = { (*state_ptr).borrow().h_font };

            // コントロール作成
            let instance = GetModuleHandleW(None).unwrap_or_default();

            // テキスト (Item Name)
            let item_text_h = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WS_CHILD | WS_VISIBLE,
                20,
                20,
                340,
                20,
                Some(window),
                None,
                Some(instance.into()),
                None,
            )
            .unwrap_or_default();

            let _ = SendMessageW(
                item_text_h,
                WM_SETFONT,
                Some(WPARAM(h_font.0 as usize)),
                Some(LPARAM(1)),
            );

            // プログレスバー
            let progress_bar_h = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("msctls_progress32"),
                w!(""),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(1), // PBS_SMOOTH
                20,
                50,
                340,
                20,
                Some(window),
                None,
                Some(instance.into()),
                None,
            )
            .unwrap_or_default();

            // ボタン (ID_CANCEL = 2)
            let cancel_text = crate::fl!("dialog-property-cancel");
            let cancel_text_wide: Vec<u16> = cancel_text
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();

            let cancel_button_h = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                PCWSTR(cancel_text_wide.as_ptr()),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(0), // BS_PUSHBUTTON
                150,
                80,
                80,
                25,
                Some(window),
                Some(windows::Win32::UI::WindowsAndMessaging::HMENU(2 as *mut _)),
                Some(instance.into()),
                None,
            )
            .unwrap_or_default();

            let _ = SendMessageW(
                cancel_button_h,
                WM_SETFONT,
                Some(WPARAM(h_font.0 as usize)),
                Some(LPARAM(1)),
            );

            {
                let mut state = (*state_ptr).borrow_mut();
                state.window = window;
                state.item_text = item_text_h;
                state.progress_bar = progress_bar_h;
                state._cancel_button = cancel_button_h;
            }

            LRESULT(0)
        }
    }

    unsafe fn on_command(window: HWND, wparam: WPARAM) -> LRESULT {
        unsafe {
            let id_cmd = (wparam.0 & 0xFFFF) as u16;
            if id_cmd == 2 {
                // IDCANCEL
                let state_ptr =
                    GetWindowLongPtrW(window, GWLP_USERDATA) as *const RefCell<ProgressDialogState>;
                if !state_ptr.is_null() {
                    let state = (*state_ptr).borrow();
                    let _ = PostMessageW(
                        Some(state.parent),
                        WM_APP_FILE_OP_CANCEL,
                        WPARAM(0),
                        LPARAM(0),
                    );
                    let cancelling_text = crate::fl!("progress-dialog-cancelling");
                    let cancelling_text_wide: Vec<u16> = cancelling_text
                        .encode_utf16()
                        .chain(std::iter::once(0))
                        .collect();
                    let _ = SetWindowTextW(state.item_text, PCWSTR(cancelling_text_wide.as_ptr()));
                }
            }
            LRESULT(0)
        }
    }
}
