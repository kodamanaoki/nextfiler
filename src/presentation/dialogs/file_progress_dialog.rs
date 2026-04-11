use crate::application::file_service::WM_APP_FILE_OP_CANCEL;
use crate::domain::file_system::ProgressInfo;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::service::ProgressDialog;
use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{PBM_SETPOS, PBM_SETRANGE32};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, GWLP_ID, PostMessageW, SW_SHOW, SendMessageW, SetWindowLongPtrW,
    SetWindowTextW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

/// Windows の基準 DPI（スケール 100% 時の値）
const BASE_DPI: u32 = 96;

// レイアウト定数（96 DPI 基準）
const DIALOG_WIDTH: i32 = 400;
const DIALOG_MARGIN_X: i32 = 12;
const MARGIN_RIGHT: i32 = 12;
const OPERATION_LABEL_Y: i32 = 15;
const OPERATION_LABEL_H: i32 = 20;
const LABEL_TO_CONTENT_MARGIN: i32 = 8;
const LAYOUT_SHIFT: i32 = OPERATION_LABEL_H + LABEL_TO_CONTENT_MARGIN;
const ITEM_TEXT_Y: i32 = OPERATION_LABEL_Y + LAYOUT_SHIFT; // 43
const ITEM_TEXT_H: i32 = 20;
const PROGRESS_BAR_H: i32 = 20;
const CANCEL_BUTTON_W: i32 = 96;
const CANCEL_BUTTON_H: i32 = 30;
const CANCEL_BUTTON_ID: i32 = 2; // IDCANCEL
const BUTTON_AREA_TOP_MARGIN: i32 = 12; // ボタンエリア上端〜ボタン上端

// 1ファイル用ダイアログのレイアウト定数（ファイル数バーなし、96 DPI 基準）
// ギャップ: op_label→item_text=8px, item_text→bar=8px, bar→separator=12px, separator→button=12px
const SINGLE_FILE_BYTES_BAR_Y: i32 = 71; // ITEM_TEXT_Y(43) + ITEM_TEXT_H(20) + 8
const SINGLE_FILE_CANCEL_Y: i32 = 115; // SINGLE_FILE_BYTES_BAR_Y(71) + PROGRESS_BAR_H(20) + 12 + 12
const SINGLE_FILE_DIALOG_HEIGHT: i32 = 157; // SINGLE_FILE_CANCEL_Y(115) + CANCEL_BUTTON_H(30) + 12

// 複数ファイル用ダイアログのレイアウト定数（ファイル数バー + バイトバー、96 DPI 基準）
const MULTI_FILE_COUNT_BAR_Y: i32 = 71; // ITEM_TEXT_Y(43) + ITEM_TEXT_H(20) + 8
const MULTI_FILE_BYTES_BAR_Y: i32 = 99; // MULTI_FILE_COUNT_BAR_Y(71) + PROGRESS_BAR_H(20) + 8
const MULTI_FILE_CANCEL_Y: i32 = 143; // MULTI_FILE_BYTES_BAR_Y(99) + PROGRESS_BAR_H(20) + 12 + 12
const MULTI_FILE_DIALOG_HEIGHT: i32 = 185; // MULTI_FILE_CANCEL_Y(143) + CANCEL_BUTTON_H(30) + 12

// ── 共通ヘルパー ─────────────────────────────────────────────────────────────

/// 論理ピクセル値を現在の DPI に合わせて物理ピクセルに変換する
fn scale_to_dpi(value: i32, dpi: u32) -> i32 {
    value * dpi as i32 / BASE_DPI as i32
}

fn create_operation_label(window: HWND, instance: HMODULE, text: &str, dpi: u32) -> HWND {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let control_width = scale_to_dpi(DIALOG_WIDTH, dpi)
        - scale_to_dpi(DIALOG_MARGIN_X, dpi)
        - scale_to_dpi(MARGIN_RIGHT, dpi);
    let h = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("STATIC"),
            PCWSTR(wide.as_ptr()),
            WS_CHILD | WS_VISIBLE,
            scale_to_dpi(DIALOG_MARGIN_X, dpi),
            scale_to_dpi(OPERATION_LABEL_Y, dpi),
            control_width,
            scale_to_dpi(OPERATION_LABEL_H, dpi),
            Some(window),
            None,
            Some(instance.into()),
            None,
        )
        .unwrap_or_default()
    };
    unsafe {
        let _ = SetWindowLongPtrW(h, GWLP_ID, 100);
    }
    h
}

fn create_item_text(window: HWND, instance: HMODULE, dpi: u32) -> HWND {
    let ss_pathellipsis = 0x00008000u32;
    let control_width = scale_to_dpi(DIALOG_WIDTH, dpi)
        - scale_to_dpi(DIALOG_MARGIN_X, dpi)
        - scale_to_dpi(MARGIN_RIGHT, dpi);
    let h = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("STATIC"),
            w!(""),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ss_pathellipsis),
            scale_to_dpi(DIALOG_MARGIN_X, dpi),
            scale_to_dpi(ITEM_TEXT_Y, dpi),
            control_width,
            scale_to_dpi(ITEM_TEXT_H, dpi),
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

fn create_progress_bar_control(
    window: HWND,
    instance: HMODULE,
    id: i32,
    y_base: i32,
    dpi: u32,
) -> HWND {
    let control_width = scale_to_dpi(DIALOG_WIDTH, dpi)
        - scale_to_dpi(DIALOG_MARGIN_X, dpi)
        - scale_to_dpi(MARGIN_RIGHT, dpi);
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("msctls_progress32"),
            w!(""),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(1), // PBS_SMOOTH
            scale_to_dpi(DIALOG_MARGIN_X, dpi),
            scale_to_dpi(y_base, dpi),
            control_width,
            scale_to_dpi(PROGRESS_BAR_H, dpi),
            Some(window),
            Some(windows::Win32::UI::WindowsAndMessaging::HMENU(id as *mut _)),
            Some(instance.into()),
            None,
        )
        .unwrap_or_default()
    }
}

fn create_cancel_button(window: HWND, instance: HMODULE, y_base: i32, dpi: u32) -> HWND {
    let cancel_text = crate::fl!("common-cancel");
    let cancel_text_wide: Vec<u16> = cancel_text
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let x = DialogHelper::calc_right_aligned_buttons(scale_to_dpi(DIALOG_WIDTH, dpi), 1, dpi)[0];
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("BUTTON"),
            PCWSTR(cancel_text_wide.as_ptr()),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(0), // BS_PUSHBUTTON
            x,
            scale_to_dpi(y_base, dpi),
            scale_to_dpi(CANCEL_BUTTON_W, dpi),
            scale_to_dpi(CANCEL_BUTTON_H, dpi),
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
    _operation_label: HWND,
    _cancel_button: HWND,
    parent: HWND,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    operation: String,
    dpi: u32,
}

impl DialogHandler for SingleFileDialogState {
    fn is_modal(&self) -> bool {
        false
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        self.window = window;
        let instance = unsafe { GetModuleHandleW(None).unwrap_or_default() };
        let dpi = self.dpi;

        self._operation_label = create_operation_label(window, instance, &self.operation, dpi);
        self.item_text = create_item_text(window, instance, dpi);
        self.bytes_progress_bar =
            create_progress_bar_control(window, instance, 103, SINGLE_FILE_BYTES_BAR_Y, dpi);
        self._cancel_button = create_cancel_button(window, instance, SINGLE_FILE_CANCEL_Y, dpi);

        DialogHelper::apply_font_to_controls(
            window,
            &[100, 101, 103, CANCEL_BUTTON_ID],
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

    fn button_area_top(&self) -> Option<i32> {
        Some(
            scale_to_dpi(SINGLE_FILE_CANCEL_Y, self.dpi)
                - scale_to_dpi(BUTTON_AREA_TOP_MARGIN, self.dpi),
        )
    }

    fn on_dpi_changed(
        &mut self,
        window: HWND,
        new_dpi: u32,
        suggested_rect: &windows::Win32::Foundation::RECT,
    ) -> LRESULT {
        use windows::Win32::Graphics::Gdi::{DeleteObject, InvalidateRect};
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };

        self.dpi = new_dpi;

        // フォントを新しい DPI 用に再生成して適用する
        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(
                window,
                &[100, 101, 103, CANCEL_BUTTON_ID],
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
        let ctrl_w = scale_to_dpi(DIALOG_WIDTH, dpi)
            - scale_to_dpi(DIALOG_MARGIN_X, dpi)
            - scale_to_dpi(MARGIN_RIGHT, dpi);
        let mx = scale_to_dpi(DIALOG_MARGIN_X, dpi);
        let x_cancel =
            DialogHelper::calc_right_aligned_buttons(scale_to_dpi(DIALOG_WIDTH, dpi), 1, dpi)[0];

        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), 100) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(OPERATION_LABEL_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(OPERATION_LABEL_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), 101) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(ITEM_TEXT_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(ITEM_TEXT_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), 103) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(SINGLE_FILE_BYTES_BAR_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(PROGRESS_BAR_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), CANCEL_BUTTON_ID) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    x_cancel,
                    scale_to_dpi(SINGLE_FILE_CANCEL_Y, dpi),
                    scale_to_dpi(CANCEL_BUTTON_W, dpi),
                    scale_to_dpi(CANCEL_BUTTON_H, dpi),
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
        _window: HWND,
        _message: u32,
        _wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        None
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

    pub fn show(&mut self, title: &str, operation: &str, h_font: HFONT) -> anyhow::Result<()> {
        let class_name = w!("NextFilerSingleFileProgressDialog");

        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { BASE_DPI } else { d }
        };

        let state = Rc::new(RefCell::new(SingleFileDialogState {
            window: HWND::default(),
            bytes_progress_bar: HWND::default(),
            item_text: HWND::default(),
            _operation_label: HWND::default(),
            _cancel_button: HWND::default(),
            parent: self.parent,
            h_font,
            owned_font: None,
            operation: operation.to_string(),
            dpi,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title,
                width: scale_to_dpi(DIALOG_WIDTH, dpi),
                height: scale_to_dpi(SINGLE_FILE_DIALOG_HEIGHT, dpi),
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<SingleFileDialogState>,
                state_ptr: state_ptr as *mut _,
                dpi,
            },
        )
        .inspect_err(|_e| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        self.hwnd = handle;
        self.state_ptr = state_ptr;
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

    pub fn reveal(&self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOW);
            }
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

impl ProgressDialog for SingleFileProgressDialog {
    fn show(&mut self, title: &str, operation: &str, h_font: HFONT) -> anyhow::Result<()> {
        self.show(title, operation, h_font)
    }
    fn set_progress(&self, info: &ProgressInfo) {
        self.set_progress(info)
    }
    fn reveal(&self) {
        self.reveal()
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
    _operation_label: HWND,
    _cancel_button: HWND,
    parent: HWND,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    operation: String,
    dpi: u32,
}

impl DialogHandler for MultiFileDialogState {
    fn is_modal(&self) -> bool {
        false
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        self.window = window;
        let instance = unsafe { GetModuleHandleW(None).unwrap_or_default() };
        let dpi = self.dpi;

        self._operation_label = create_operation_label(window, instance, &self.operation, dpi);
        self.item_text = create_item_text(window, instance, dpi);
        self.count_progress_bar =
            create_progress_bar_control(window, instance, 102, MULTI_FILE_COUNT_BAR_Y, dpi);
        self.bytes_progress_bar =
            create_progress_bar_control(window, instance, 103, MULTI_FILE_BYTES_BAR_Y, dpi);
        self._cancel_button = create_cancel_button(window, instance, MULTI_FILE_CANCEL_Y, dpi);

        DialogHelper::apply_font_to_controls(
            window,
            &[100, 101, 102, 103, CANCEL_BUTTON_ID],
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

    fn button_area_top(&self) -> Option<i32> {
        Some(
            scale_to_dpi(MULTI_FILE_CANCEL_Y, self.dpi)
                - scale_to_dpi(BUTTON_AREA_TOP_MARGIN, self.dpi),
        )
    }

    fn on_dpi_changed(
        &mut self,
        window: HWND,
        new_dpi: u32,
        suggested_rect: &windows::Win32::Foundation::RECT,
    ) -> LRESULT {
        use windows::Win32::Graphics::Gdi::{DeleteObject, InvalidateRect};
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };

        self.dpi = new_dpi;

        // フォントを新しい DPI 用に再生成して適用する
        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(
                window,
                &[100, 101, 102, 103, CANCEL_BUTTON_ID],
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
        let ctrl_w = scale_to_dpi(DIALOG_WIDTH, dpi)
            - scale_to_dpi(DIALOG_MARGIN_X, dpi)
            - scale_to_dpi(MARGIN_RIGHT, dpi);
        let mx = scale_to_dpi(DIALOG_MARGIN_X, dpi);
        let x_cancel =
            DialogHelper::calc_right_aligned_buttons(scale_to_dpi(DIALOG_WIDTH, dpi), 1, dpi)[0];

        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), 100) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(OPERATION_LABEL_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(OPERATION_LABEL_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), 101) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(ITEM_TEXT_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(ITEM_TEXT_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), 102) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(MULTI_FILE_COUNT_BAR_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(PROGRESS_BAR_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), 103) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(MULTI_FILE_BYTES_BAR_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(PROGRESS_BAR_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), CANCEL_BUTTON_ID) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    x_cancel,
                    scale_to_dpi(MULTI_FILE_CANCEL_Y, dpi),
                    scale_to_dpi(CANCEL_BUTTON_W, dpi),
                    scale_to_dpi(CANCEL_BUTTON_H, dpi),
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
        _window: HWND,
        _message: u32,
        _wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        None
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

    pub fn show(&mut self, title: &str, operation: &str, h_font: HFONT) -> anyhow::Result<()> {
        let class_name = w!("NextFilerMultiFileProgressDialog");

        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { BASE_DPI } else { d }
        };

        let state = Rc::new(RefCell::new(MultiFileDialogState {
            window: HWND::default(),
            count_progress_bar: HWND::default(),
            bytes_progress_bar: HWND::default(),
            item_text: HWND::default(),
            _operation_label: HWND::default(),
            _cancel_button: HWND::default(),
            parent: self.parent,
            h_font,
            owned_font: None,
            operation: operation.to_string(),
            dpi,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title,
                width: scale_to_dpi(DIALOG_WIDTH, dpi),
                height: scale_to_dpi(MULTI_FILE_DIALOG_HEIGHT, dpi),
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<MultiFileDialogState>,
                state_ptr: state_ptr as *mut _,
                dpi,
            },
        )
        .inspect_err(|_e| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        self.hwnd = handle;
        self.state_ptr = state_ptr;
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

    pub fn reveal(&self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOW);
            }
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

impl ProgressDialog for MultiFileProgressDialog {
    fn show(&mut self, title: &str, operation: &str, h_font: HFONT) -> anyhow::Result<()> {
        self.show(title, operation, h_font)
    }
    fn set_progress(&self, info: &ProgressInfo) {
        self.set_progress(info)
    }
    fn reveal(&self) {
        self.reveal()
    }
    fn close(&mut self) {
        self.close()
    }
}

unsafe impl Send for MultiFileProgressDialog {}
unsafe impl Sync for MultiFileProgressDialog {}
