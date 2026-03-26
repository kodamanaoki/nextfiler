use crate::application::file_service::WM_APP_FILE_OP_CANCEL;
use crate::domain::file_system::ProgressInfo;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::service::ProgressDialog;
use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, WPARAM};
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
const DIALOG_WIDTH: i32 = 400;
const DIALOG_MARGIN_X: i32 = 30;
const CONTROL_WIDTH: i32 = 340; // DIALOG_WIDTH - 2 * DIALOG_MARGIN_X
const ITEM_TEXT_Y: i32 = 15;
const ITEM_TEXT_H: i32 = 30;
const PROGRESS_BAR_H: i32 = 20;
const CANCEL_BUTTON_W: i32 = 100;
const CANCEL_BUTTON_H: i32 = 30;
const CANCEL_BUTTON_ID: i32 = 2; // IDCANCEL

// 1ファイル用ダイアログのレイアウト定数（ファイル数バーなし）
const SINGLE_FILE_DIALOG_HEIGHT: i32 = 145;
const SINGLE_FILE_BYTES_BAR_Y: i32 = 55;
const SINGLE_FILE_CANCEL_Y: i32 = 90;

// 複数ファイル用ダイアログのレイアウト定数（ファイル数バー + バイトバー）
const MULTI_FILE_DIALOG_HEIGHT: i32 = 175;
const MULTI_FILE_COUNT_BAR_Y: i32 = 55;
const MULTI_FILE_BYTES_BAR_Y: i32 = 85;
const MULTI_FILE_CANCEL_Y: i32 = 120;

// ── 共通ヘルパー ─────────────────────────────────────────────────────────────

fn create_item_text(window: HWND, instance: HMODULE) -> HWND {
    let ss_pathellipsis = 0x00008000u32;
    let h = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("STATIC"),
            w!(""),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ss_pathellipsis),
            DIALOG_MARGIN_X,
            ITEM_TEXT_Y,
            CONTROL_WIDTH,
            ITEM_TEXT_H,
            Some(window),
            None,
            Some(instance.into()),
            None,
        )
        .unwrap_or_default()
    };
    unsafe {
        let _ = SetWindowLongPtrW(h, GWLP_ID, 101);
    }
    h
}

fn create_progress_bar_control(window: HWND, instance: HMODULE, id: i32, y: i32) -> HWND {
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("msctls_progress32"),
            w!(""),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(1), // PBS_SMOOTH
            DIALOG_MARGIN_X,
            y,
            CONTROL_WIDTH,
            PROGRESS_BAR_H,
            Some(window),
            Some(windows::Win32::UI::WindowsAndMessaging::HMENU(id as *mut _)),
            Some(instance.into()),
            None,
        )
        .unwrap_or_default()
    }
}

fn create_cancel_button(window: HWND, instance: HMODULE, y: i32) -> HWND {
    let cancel_text = crate::fl!("common-cancel");
    let cancel_text_wide: Vec<u16> = cancel_text
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let x = DIALOG_WIDTH - DIALOG_MARGIN_X - CANCEL_BUTTON_W;
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("BUTTON"),
            PCWSTR(cancel_text_wide.as_ptr()),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(0), // BS_PUSHBUTTON
            x,
            y,
            CANCEL_BUTTON_W,
            CANCEL_BUTTON_H,
            Some(window),
            Some(windows::Win32::UI::WindowsAndMessaging::HMENU(
                CANCEL_BUTTON_ID as *mut _,
            )),
            Some(instance.into()),
            None,
        )
        .unwrap_or_default()
    }
}

fn handle_cancel_click(item_text: HWND, parent: HWND) {
    unsafe {
        let _ = PostMessageW(Some(parent), WM_APP_FILE_OP_CANCEL, WPARAM(0), LPARAM(0));
        let text = crate::fl!("progress-dialog-cancelling");
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let _ = SetWindowTextW(item_text, PCWSTR(wide.as_ptr()));
    }
}

fn handle_timer_show(window: HWND, wparam: WPARAM) -> Option<LRESULT> {
    if wparam.0 == TIMER_ID {
        unsafe {
            let _ = KillTimer(Some(window), TIMER_ID);
            let _ = ShowWindow(window, SW_SHOW);
            let _ = UpdateWindow(window);
        }
        Some(LRESULT(0))
    } else {
        None
    }
}

fn handle_ctlcolorstatic(wparam: WPARAM) -> LRESULT {
    let hdc = HDC(wparam.0 as _);
    unsafe {
        SetBkMode(hdc, TRANSPARENT);
        let hbrush = GetSysColorBrush(COLOR_WINDOW);
        LRESULT(hbrush.0 as isize)
    }
}

fn update_bytes_bar(bar: HWND, info: &ProgressInfo) {
    if bar.0.is_null() {
        return;
    }
    let (range, pos) = if info.total_bytes > 0 {
        let pos = (info.processed_bytes.min(info.total_bytes) * 1000 / info.total_bytes) as usize;
        (1000usize, pos)
    } else {
        (0, 0)
    };
    unsafe {
        let _ = SendMessageW(
            bar,
            PBM_SETRANGE32,
            Some(WPARAM(0)),
            Some(LPARAM(range as isize)),
        );
        let _ = SendMessageW(bar, PBM_SETPOS, Some(WPARAM(pos)), None);
    }
}

fn update_count_bar(bar: HWND, info: &ProgressInfo) {
    if bar.0.is_null() {
        return;
    }
    unsafe {
        let _ = SendMessageW(
            bar,
            PBM_SETRANGE32,
            Some(WPARAM(0)),
            Some(LPARAM(info.total_items as isize)),
        );
        let _ = SendMessageW(bar, PBM_SETPOS, Some(WPARAM(info.processed_items)), None);
    }
}

fn set_item_text(item_text: HWND, text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = SetWindowTextW(item_text, PCWSTR(wide.as_ptr()));
    }
}

// ── 1ファイル用ダイアログ ────────────────────────────────────────────────────

struct SingleFileDialogState {
    window: HWND,
    bytes_progress_bar: HWND,
    item_text: HWND,
    _cancel_button: HWND,
    parent: HWND,
    h_font: HFONT,
}

impl DialogHandler for SingleFileDialogState {
    fn is_modal(&self) -> bool {
        false
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        self.window = window;
        let instance = unsafe { GetModuleHandleW(None).unwrap_or_default() };

        self.item_text = create_item_text(window, instance);
        self.bytes_progress_bar =
            create_progress_bar_control(window, instance, 103, SINGLE_FILE_BYTES_BAR_Y);
        self._cancel_button = create_cancel_button(window, instance, SINGLE_FILE_CANCEL_Y);

        DialogHelper::apply_font_to_controls(window, &[101, 103, CANCEL_BUTTON_ID], self.h_font);
        LRESULT(0)
    }

    fn on_command(&mut self, _window: HWND, id: i32) -> LRESULT {
        if id == CANCEL_BUTTON_ID {
            handle_cancel_click(self.item_text, self.parent);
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
            WM_TIMER => handle_timer_show(window, wparam),
            WM_CTLCOLORSTATIC => Some(handle_ctlcolorstatic(wparam)),
            _ => None,
        }
    }
}

pub struct SingleFileProgressDialog {
    parent: HWND,
    state_ptr: *const RefCell<SingleFileDialogState>,
    pub hwnd: HWND,
}

impl SingleFileProgressDialog {
    pub fn new(parent: HWND) -> Self {
        Self {
            parent,
            state_ptr: std::ptr::null(),
            hwnd: HWND::default(),
        }
    }

    pub fn show(&mut self, title: &str, h_font: HFONT) -> anyhow::Result<()> {
        let class_name = w!("NextFilerSingleFileProgressDialog");

        let state = Rc::new(RefCell::new(SingleFileDialogState {
            window: HWND::default(),
            bytes_progress_bar: HWND::default(),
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
                width: DIALOG_WIDTH,
                height: SINGLE_FILE_DIALOG_HEIGHT,
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<SingleFileDialogState>,
                state_ptr: state_ptr as *mut _,
                dpi: 0,
            },
        )
        .inspect_err(|_e| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        self.hwnd = handle;
        self.state_ptr = state_ptr;

        unsafe {
            let _ = SetTimer(Some(handle), TIMER_ID, 500, None);
        }
        Ok(())
    }

    pub fn set_progress(&self, info: &ProgressInfo) {
        if self.state_ptr.is_null() {
            return;
        }
        let state = unsafe { (*self.state_ptr).borrow() };
        if state.item_text.0.is_null() {
            return;
        }
        update_bytes_bar(state.bytes_progress_bar, info);
        set_item_text(state.item_text, &info.current_item_name);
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

impl ProgressDialog for SingleFileProgressDialog {
    fn show(&mut self, title: &str, h_font: HFONT) -> anyhow::Result<()> {
        self.show(title, h_font)
    }
    fn set_progress(&self, info: &ProgressInfo) {
        self.set_progress(info)
    }
    fn close(&mut self) {
        self.close()
    }
}

unsafe impl Send for SingleFileProgressDialog {}
unsafe impl Sync for SingleFileProgressDialog {}

// ── 複数ファイル用ダイアログ ─────────────────────────────────────────────────

struct MultiFileDialogState {
    window: HWND,
    count_progress_bar: HWND,
    bytes_progress_bar: HWND,
    item_text: HWND,
    _cancel_button: HWND,
    parent: HWND,
    h_font: HFONT,
}

impl DialogHandler for MultiFileDialogState {
    fn is_modal(&self) -> bool {
        false
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        self.window = window;
        let instance = unsafe { GetModuleHandleW(None).unwrap_or_default() };

        self.item_text = create_item_text(window, instance);
        self.count_progress_bar =
            create_progress_bar_control(window, instance, 102, MULTI_FILE_COUNT_BAR_Y);
        self.bytes_progress_bar =
            create_progress_bar_control(window, instance, 103, MULTI_FILE_BYTES_BAR_Y);
        self._cancel_button = create_cancel_button(window, instance, MULTI_FILE_CANCEL_Y);

        DialogHelper::apply_font_to_controls(
            window,
            &[101, 102, 103, CANCEL_BUTTON_ID],
            self.h_font,
        );
        LRESULT(0)
    }

    fn on_command(&mut self, _window: HWND, id: i32) -> LRESULT {
        if id == CANCEL_BUTTON_ID {
            handle_cancel_click(self.item_text, self.parent);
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
            WM_TIMER => handle_timer_show(window, wparam),
            WM_CTLCOLORSTATIC => Some(handle_ctlcolorstatic(wparam)),
            _ => None,
        }
    }
}

pub struct MultiFileProgressDialog {
    parent: HWND,
    state_ptr: *const RefCell<MultiFileDialogState>,
    pub hwnd: HWND,
}

impl MultiFileProgressDialog {
    pub fn new(parent: HWND) -> Self {
        Self {
            parent,
            state_ptr: std::ptr::null(),
            hwnd: HWND::default(),
        }
    }

    pub fn show(&mut self, title: &str, h_font: HFONT) -> anyhow::Result<()> {
        let class_name = w!("NextFilerMultiFileProgressDialog");

        let state = Rc::new(RefCell::new(MultiFileDialogState {
            window: HWND::default(),
            count_progress_bar: HWND::default(),
            bytes_progress_bar: HWND::default(),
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
                width: DIALOG_WIDTH,
                height: MULTI_FILE_DIALOG_HEIGHT,
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<MultiFileDialogState>,
                state_ptr: state_ptr as *mut _,
                dpi: 0,
            },
        )
        .inspect_err(|_e| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        self.hwnd = handle;
        self.state_ptr = state_ptr;

        unsafe {
            let _ = SetTimer(Some(handle), TIMER_ID, 500, None);
        }
        Ok(())
    }

    pub fn set_progress(&self, info: &ProgressInfo) {
        if self.state_ptr.is_null() {
            return;
        }
        let state = unsafe { (*self.state_ptr).borrow() };
        if state.item_text.0.is_null() {
            return;
        }
        update_count_bar(state.count_progress_bar, info);
        update_bytes_bar(state.bytes_progress_bar, info);
        set_item_text(state.item_text, &info.current_item_name);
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

impl ProgressDialog for MultiFileProgressDialog {
    fn show(&mut self, title: &str, h_font: HFONT) -> anyhow::Result<()> {
        self.show(title, h_font)
    }
    fn set_progress(&self, info: &ProgressInfo) {
        self.set_progress(info)
    }
    fn close(&mut self) {
        self.close()
    }
}

unsafe impl Send for MultiFileProgressDialog {}
unsafe impl Sync for MultiFileProgressDialog {}
