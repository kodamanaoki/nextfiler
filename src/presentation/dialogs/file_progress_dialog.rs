use crate::application::file_service::WM_APP_FILE_OP_CANCEL;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::service::ProgressDialog;
use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_WINDOW, GetSysColorBrush, HDC, HFONT, SetBkMode, TRANSPARENT, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{PBM_SETPOS, PBM_SETRANGE32};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, GWLP_ID, KillTimer, PostMessageW, SW_SHOW, SendMessageW, SetTimer,
    SetWindowLongPtrW, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE,
    WM_CTLCOLORSTATIC, WM_TIMER, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

const TIMER_ID: usize = 1;

pub struct FileProgressDialog {
    parent: HWND,
    state_ptr: *const RefCell<ProgressDialogState>,
    pub hwnd: HWND,
}

struct ProgressDialogState {
    window: HWND,
    progress_bar: HWND,
    size_progress_bar: HWND,
    item_text: HWND,
    _cancel_button: HWND,
    parent: HWND,
    h_font: HFONT,
}

impl DialogHandler for ProgressDialogState {
    fn is_modal(&self) -> bool {
        false
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        self.window = window;
        let h_font = self.h_font;

        // コントロール作成
        let instance = unsafe { GetModuleHandleW(None).unwrap_or_default() };

        // テキスト (Item Name)
        let ss_pathellipsis = 0x00008000u32;
        let item_text_h = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ss_pathellipsis),
                30,
                15,
                340,
                30,
                Some(window),
                None,
                Some(instance.into()),
                None,
            )
            .unwrap_or_default()
        };

        // ファイル数単位の進捗バー (ID=102)
        let progress_bar_h = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("msctls_progress32"),
                w!(""),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(1), // PBS_SMOOTH
                30,
                55,
                340,
                20,
                Some(window),
                Some(windows::Win32::UI::WindowsAndMessaging::HMENU(
                    102 as *mut _,
                )),
                Some(instance.into()),
                None,
            )
            .unwrap_or_default()
        };

        // ファイルサイズ単位の進捗バー (ID=103)
        let size_progress_bar_h = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("msctls_progress32"),
                w!(""),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(1), // PBS_SMOOTH
                30,
                85,
                340,
                20,
                Some(window),
                Some(windows::Win32::UI::WindowsAndMessaging::HMENU(
                    103 as *mut _,
                )),
                Some(instance.into()),
                None,
            )
            .unwrap_or_default()
        };

        // Item Text の ID 設定
        unsafe {
            let _ = SetWindowLongPtrW(item_text_h, GWLP_ID, 101);
        }

        // ボタン (ID_CANCEL = 2)
        let cancel_text = crate::fl!("common-cancel");
        let cancel_text_wide: Vec<u16> = cancel_text
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        let cancel_button_h = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                PCWSTR(cancel_text_wide.as_ptr()),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(0), // BS_PUSHBUTTON
                270,
                120,
                100,
                30,
                Some(window),
                Some(windows::Win32::UI::WindowsAndMessaging::HMENU(2 as *mut _)), // IDCANCEL
                Some(instance.into()),
                None,
            )
            .unwrap_or_default()
        };

        DialogHelper::apply_font_to_controls(window, &[101, 102, 103, 2], h_font);

        self.item_text = item_text_h;
        self.progress_bar = progress_bar_h;
        self.size_progress_bar = size_progress_bar_h;
        self._cancel_button = cancel_button_h;

        LRESULT(0)
    }

    fn on_command(&mut self, _window: HWND, id: i32) -> LRESULT {
        if id == 2 {
            // IDCANCEL
            unsafe {
                let _ = PostMessageW(
                    Some(self.parent),
                    WM_APP_FILE_OP_CANCEL,
                    WPARAM(0),
                    LPARAM(0),
                );
                let cancelling_text = crate::fl!("progress-dialog-cancelling");
                let cancelling_text_wide: Vec<u16> = cancelling_text
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let _ = SetWindowTextW(self.item_text, PCWSTR(cancelling_text_wide.as_ptr()));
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
            WM_TIMER => {
                if wparam.0 == TIMER_ID {
                    unsafe {
                        let _ = KillTimer(Some(window), TIMER_ID);
                        let _ = ShowWindow(window, SW_SHOW);
                        let _ = UpdateWindow(window);
                    }
                }
                Some(LRESULT(0))
            }
            WM_CTLCOLORSTATIC => {
                let hdc = HDC(wparam.0 as _);
                unsafe {
                    SetBkMode(hdc, TRANSPARENT);
                    let hbrush = GetSysColorBrush(COLOR_WINDOW);
                    Some(LRESULT(hbrush.0 as isize))
                }
            }
            _ => None,
        }
    }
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
            size_progress_bar: HWND::default(),
            item_text: HWND::default(),
            _cancel_button: HWND::default(),
            parent: self.parent,
            h_font,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title,
                width: 400,
                height: 175,
                // 最初は WS_VISIBLE なしとして遅延表示する
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<ProgressDialogState>,
                state_ptr: state_ptr as *mut _,
            },
        )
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

    pub fn set_progress(&self, info: &crate::domain::file_system::ProgressInfo) {
        if self.state_ptr.is_null() {
            return;
        }
        let state = unsafe { (*self.state_ptr).borrow() };
        if state.progress_bar.0.is_null() || state.item_text.0.is_null() {
            return;
        }

        unsafe {
            // ファイル数バー: 範囲・現在位置設定
            let _ = SendMessageW(
                state.progress_bar,
                PBM_SETRANGE32,
                Some(WPARAM(0)),
                Some(LPARAM(info.total_items as isize)),
            );
            let _ = SendMessageW(
                state.progress_bar,
                PBM_SETPOS,
                Some(WPARAM(info.processed_items)),
                None,
            );

            // ファイルサイズバー: 0〜1000 にスケーリングして設定
            // total_bytes == 0 の場合は範囲(0,0)のまま（空表示）
            if !state.size_progress_bar.0.is_null() {
                let (range, pos) = if info.total_bytes > 0 {
                    let scaled_total = 1000usize;
                    let scaled_pos = (info.processed_bytes.min(info.total_bytes) * 1000
                        / info.total_bytes) as usize;
                    (scaled_total, scaled_pos)
                } else {
                    (0, 0)
                };
                let _ = SendMessageW(
                    state.size_progress_bar,
                    PBM_SETRANGE32,
                    Some(WPARAM(0)),
                    Some(LPARAM(range as isize)),
                );
                let _ = SendMessageW(state.size_progress_bar, PBM_SETPOS, Some(WPARAM(pos)), None);
            }

            // テキスト設定
            let text_wide: Vec<u16> = info
                .current_item_name
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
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
}

// ProgressDialog trait 実装
impl ProgressDialog for FileProgressDialog {
    fn show(&mut self, title: &str, h_font: HFONT) -> anyhow::Result<()> {
        self.show(title, h_font)
    }

    fn set_progress(&self, info: &crate::domain::file_system::ProgressInfo) {
        self.set_progress(info)
    }

    fn close(&mut self) {
        self.close()
    }
}

// Win32 ハンドルと制御されたポインタ操作のため、Send/Sync を許可
unsafe impl Send for FileProgressDialog {}
unsafe impl Sync for FileProgressDialog {}
