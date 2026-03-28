use chrono::{Datelike, Local, TimeZone, Timelike};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::SystemTime;
use windows::Win32::Foundation::{HWND, LRESULT, SYSTEMTIME};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    WINDOW_EX_STYLE, WS_BORDER, WS_CAPTION, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::presentation::components::date_time_picker::DateTimePicker;
use crate::presentation::components::specs::DateTimePickerOperation;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

// Shared state for the dialog instance
struct DialogState {
    window: HWND,
    dtp: Option<DateTimePicker>,
    result_time: Option<SystemTime>,
    initial_time: SystemTime,
    h_font: HFONT,
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        self.window = window;
        let h_font = self.h_font;

        // DateTimePicker
        let dtp = match DateTimePicker::new(
            window, 101, // ID
            20, 20, 254, 25,
        ) {
            Ok(d) => d,
            Err(e) => {
                log::error!(
                    "{}",
                    crate::fl!(
                        "error-failed-to-create",
                        name = crate::fl!("label-datetime-picker"),
                        message = e.to_string()
                    )
                );
                return LRESULT(-1);
            }
        };

        // Set format
        dtp.set_format("yyyy-MM-dd HH:mm:ss");

        // Set initial time
        let st = system_time_to_win32_system_time(self.initial_time);
        dtp.set_system_time(st);

        self.dtp = Some(dtp);

        // OK/Cancel Buttons
        if let Err(e) = DialogHelper::create_ok_cancel_buttons(
            window, 72,  // OK X
            60,  // OK Y
            178, // Cancel X
            60,  // Cancel Y
            h_font, 96,
        ) {
            log::error!("{}", e);
            return LRESULT(-1);
        }

        // Set font for DTP
        if let Some(dtp) = &self.dtp {
            dtp.apply_font(h_font);
            dtp.set_focus();
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32) -> LRESULT {
        use crate::presentation::constants::id as const_id;
        if id == const_id::ID_OK {
            // OK
            if let Some(st) = self.dtp.as_ref().and_then(|dtp| dtp.get_system_time()) {
                let sys_time = win32_system_time_to_system_time(st);
                self.result_time = Some(sys_time);
                DialogHelper::restore_parent_and_close(window);
            }
        } else if id == const_id::ID_CANCEL {
            // Cancel
            self.result_time = None;
            DialogHelper::restore_parent_and_close(window);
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

        let state = Rc::new(RefCell::new(DialogState {
            window: HWND(std::ptr::null_mut()),
            dtp: None,
            initial_time: time,
            result_time: None,
            h_font,
        }));

        // Raw pointer to pass to CreateWindow
        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title: &title_str,
                width: 294,
                height: 110,
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<DialogState>,
                state_ptr: state_ptr as *mut _,
                dpi: 0,
            },
        )
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        // Message loop
        DialogHelper::run_modal_loop(self.parent, handle);

        // Re-acquire Rc to get result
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
