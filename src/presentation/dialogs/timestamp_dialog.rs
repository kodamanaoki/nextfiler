use chrono::{Datelike, Local, TimeZone, Timelike};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::SystemTime;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, SYSTEMTIME, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, WINDOW_EX_STYLE, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_DESTROY, WS_BORDER,
    WS_CAPTION, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::presentation::components::date_time_picker::DateTimePicker;
use crate::presentation::components::specs::DateTimePickerOperation;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

// Shared state for the dialog instance
struct DialogState {
    window: HWND,
    dtp: Option<DateTimePicker>,
    result_time: Option<SystemTime>,
    initial_time: SystemTime,
    h_font: HFONT,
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
                wnd_proc: Self::wnd_proc,
                state_ptr: state_ptr as *mut _,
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

    unsafe extern "system" fn wnd_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == WM_CREATE {
            let state_ptr =
                DialogHelper::store_state_ptr(window, lparam) as *const RefCell<DialogState>;
            if state_ptr.is_null() {
                return LRESULT(-1);
            }

            let mut state = unsafe { (*state_ptr).borrow_mut() };
            state.window = window;
            let h_font = state.h_font;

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
            let st = system_time_to_win32_system_time(state.initial_time);
            dtp.set_system_time(st);

            state.dtp = Some(dtp);

            // OK/Cancel Buttons
            if let Err(e) = DialogHelper::create_ok_cancel_buttons(
                window, 104, // OK X
                60,  // OK Y
                194, // Cancel X
                60,  // Cancel Y
                h_font,
            ) {
                log::error!("{}", e);
                return LRESULT(-1);
            }

            // Set font for DTP
            if let Some(dtp) = &state.dtp {
                dtp.apply_font(h_font);
                dtp.set_focus();
            }
            return LRESULT(0);
        }

        let state_ptr = DialogHelper::get_state_ptr::<DialogState>(window);
        if state_ptr.is_null() {
            unsafe {
                return DefWindowProcW(window, message, wparam, lparam);
            }
        }

        match message {
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as i32;
                use crate::presentation::constants::id as const_id;
                if id == const_id::ID_OK {
                    // OK
                    let state = unsafe { (*state_ptr).borrow() };
                    if let Some(st) = state.dtp.as_ref().and_then(|dtp| dtp.get_system_time()) {
                        let sys_time = win32_system_time_to_system_time(st);
                        // Drop borrow to allow mutation
                        drop(state);
                        unsafe {
                            (*state_ptr).borrow_mut().result_time = Some(sys_time);
                        }
                        DialogHelper::restore_parent_and_close(window);
                    }
                } else if id == const_id::ID_CANCEL {
                    // Cancel
                    unsafe {
                        (*state_ptr).borrow_mut().result_time = None;
                    }
                    DialogHelper::restore_parent_and_close(window);
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                DialogHelper::restore_parent_and_close(window);
                LRESULT(0)
            }
            WM_DESTROY => LRESULT(0),
            _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
        }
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
