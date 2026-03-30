use chrono::{Datelike, Local, TimeZone, Timelike};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::SystemTime;
use windows::Win32::Foundation::{HWND, LRESULT, RECT, SYSTEMTIME};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, WINDOW_EX_STYLE, WS_BORDER, WS_CAPTION,
    WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::presentation::components::date_time_picker::DateTimePicker;
use crate::presentation::components::specs::DateTimePickerOperation;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

// レイアウト定数（96 DPI 基準）
const DIALOG_CLIENT_WIDTH: i32 = 294;
const DTP_X: i32 = 20;
const DTP_Y: i32 = 20;
const MARGIN_RIGHT: i32 = 12; // ボタン右端マージン（dialog_helper と同値）
const DTP_WIDTH: i32 = DIALOG_CLIENT_WIDTH - DTP_X - MARGIN_RIGHT; // 262: ボタン右端に揃える
const DTP_HEIGHT: i32 = 25;
const BUTTON_AREA_TOP: i32 = DTP_Y + DTP_HEIGHT + 16; // 61: DTP下端(45) + 余白(16)
const BUTTON_AREA_TOP_MARGIN: i32 = 12;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN; // 73
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12; // 115

const ID_DTP: i32 = 101;

fn s(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

// Shared state for the dialog instance
struct DialogState {
    window: HWND,
    dtp: Option<DateTimePicker>,
    result_time: Option<SystemTime>,
    initial_time: SystemTime,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<DateTimePicker> {
        let dtp = DateTimePicker::new(
            window,
            ID_DTP,
            s(DTP_X, dpi),
            s(DTP_Y, dpi),
            s(DTP_WIDTH, dpi),
            s(DTP_HEIGHT, dpi),
        )
        .map_err(|e| {
            anyhow::anyhow!(crate::fl!(
                "error-failed-to-create",
                name = crate::fl!("label-datetime-picker"),
                message = e.to_string()
            ))
        })?;

        dtp.set_format("yyyy-MM-dd HH:mm:ss");

        // OK/Cancel ボタン（右揃え）
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
        let (x_ok, x_cancel) = (btn_xs[0], btn_xs[1]);
        DialogHelper::create_ok_cancel_buttons(
            window,
            x_ok,
            s(BUTTON_Y, dpi),
            x_cancel,
            s(BUTTON_Y, dpi),
            h_font,
            dpi,
        )?;

        Ok(dtp)
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        self.window = window;

        let dtp = match Self::create_controls(window, self.h_font, self.dpi) {
            Ok(d) => d,
            Err(e) => {
                log::error!("{}", e);
                return LRESULT(-1);
            }
        };

        // 初期時刻を設定
        let st = system_time_to_win32_system_time(self.initial_time);
        dtp.set_system_time(st);
        dtp.apply_font(self.h_font);
        dtp.set_focus();

        self.dtp = Some(dtp);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32) -> LRESULT {
        use crate::presentation::constants::id as const_id;
        if id == const_id::ID_OK {
            if let Some(st) = self.dtp.as_ref().and_then(|dtp| dtp.get_system_time()) {
                let sys_time = win32_system_time_to_system_time(st);
                self.result_time = Some(sys_time);
                DialogHelper::restore_parent_and_close(window);
            }
        } else if id == const_id::ID_CANCEL {
            self.result_time = None;
            DialogHelper::restore_parent_and_close(window);
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;
        let dpi = new_dpi;

        // 新 DPI 用フォントを生成して適用
        if let Some(new_font) = DialogHelper::create_dialog_font(dpi) {
            use crate::presentation::constants::id as const_id;
            DialogHelper::apply_font_to_controls(
                window,
                &[ID_DTP, const_id::ID_OK, const_id::ID_CANCEL],
                new_font,
            );
            if let Some(dtp) = &self.dtp {
                dtp.apply_font(new_font);
            }
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

        // ウィンドウを Windows 推奨サイズ・位置に移動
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

        // DTP を再配置
        if let Some(dtp) = &self.dtp {
            dtp.resize(
                s(DTP_X, dpi),
                s(DTP_Y, dpi),
                s(DTP_WIDTH, dpi),
                s(DTP_HEIGHT, dpi),
            );
        }

        // ボタンを再配置（右揃え）
        use crate::presentation::constants::id as const_id;
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
        let (x_ok, x_cancel) = (btn_xs[0], btn_xs[1]);
        unsafe {
            for (btn_id, x) in [(const_id::ID_OK, x_ok), (const_id::ID_CANCEL, x_cancel)] {
                if let Ok(ctrl) = GetDlgItem(Some(window), btn_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        x,
                        s(BUTTON_Y, dpi),
                        s(96, dpi),
                        s(30, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, true);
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
}

pub struct TimestampDialog {
    parent: HWND,
}

impl TimestampDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    pub fn show(
        &self,
        _file_name: &str,
        time: SystemTime,
        h_font: HFONT,
    ) -> anyhow::Result<Option<SystemTime>> {
        let class_name = w!("NextFilerTimestampDialog");
        let title_str = crate::fl!("dialog-timestamp-title");

        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            window: HWND(std::ptr::null_mut()),
            dtp: None,
            initial_time: time,
            result_time: None,
            h_font,
            owned_font: None,
            dpi,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title: &title_str,
                width: s(DIALOG_CLIENT_WIDTH, dpi),
                height: s(DIALOG_CLIENT_HEIGHT, dpi),
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<DialogState>,
                state_ptr: state_ptr as *mut _,
                dpi,
            },
        )
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        DialogHelper::run_modal_loop(self.parent, handle);

        let state = unsafe { Rc::from_raw(state_ptr) };
        Ok(state.borrow().result_time)
    }
}

fn system_time_to_win32_system_time(st: SystemTime) -> SYSTEMTIME {
    let dt = chrono::DateTime::<Local>::from(st);
    SYSTEMTIME {
        wYear: dt.year() as u16,
        wMonth: dt.month() as u16,
        wDay: dt.day() as u16,
        wHour: dt.hour() as u16,
        wMinute: dt.minute() as u16,
        wSecond: dt.second() as u16,
        wMilliseconds: 0,
        ..Default::default()
    }
}

fn win32_system_time_to_system_time(st: SYSTEMTIME) -> SystemTime {
    let dt = Local
        .with_ymd_and_hms(
            st.wYear as i32,
            st.wMonth as u32,
            st.wDay as u32,
            st.wHour as u32,
            st.wMinute as u32,
            st.wSecond as u32,
        )
        .single()
        .unwrap_or_else(Local::now);
    dt.into()
}
