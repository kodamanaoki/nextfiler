use chrono::{Datelike, Local, TimeZone, Timelike};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::SystemTime;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, SYSTEMTIME, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{DTM_GETSYSTEMTIME, DTM_SETFORMATW, GDT_VALID};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, HMENU, SendMessageW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE,
    WM_COMMAND, WM_CREATE, WM_DESTROY, WM_SETFONT, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP,
    WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::presentation::dialogs::dialog_helper::DialogHelper;

// DateTimePicker constants
const DATETIMEPICK_CLASSW: PCWSTR = w!("SysDateTimePick32");
const DTS_UPDOWN: u32 = 1;

// Shared state for the dialog instance
struct DialogState {
    window: HWND,
    dtp_handle: HWND,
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
            dtp_handle: HWND(std::ptr::null_mut()),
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
                width: 320,
                height: 150,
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

            let instance = match unsafe { GetModuleHandleW(None) } {
                Ok(inst) => Some(inst.into()),
                Err(e) => {
                    log::error!("GetModuleHandleWに失敗しました: {}", e);
                    return LRESULT(-1);
                }
            };

            let mut state = unsafe { (*state_ptr).borrow_mut() };
            state.window = window;
            let h_font = state.h_font;

            // DateTimePicker
            let dtp_res = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("SysDateTimePick32"), // Changed from DATETIMEPICK_CLASSW
                    PCWSTR::null(),
                    WS_CHILD | WS_VISIBLE | WINDOW_STYLE(0x1), // DTS_SHORTDATEFORMAT = 0x1
                    20,                                        // Changed from 30
                    20,
                    264, // Changed from 244
                    25,
                    Some(window),
                    Some(HMENU(101 as *mut _)), // Changed from None
                    instance,
                    None,
                )
            };

            let dtp_handle = match dtp_res {
                Ok(h) => h,
                Err(e) => {
                    log::error!("DateTimePickerの作成に失敗しました: {}", e);
                    return LRESULT(-1);
                }
            };
            state.dtp_handle = dtp_handle;

            // Set format
            let format = w!("yyyy-MM-dd HH:mm:ss"); // Reverted format string
            unsafe {
                let _ = SendMessageW(
                    dtp_handle,
                    DTM_SETFORMATW,
                    Some(WPARAM(0)), // Reverted WPARAM to Some(WPARAM(0))
                    Some(LPARAM(format.as_ptr() as isize)),
                );
            }

            // Set initial time
            let st = system_time_to_win32_system_time(state.initial_time);
            unsafe {
                let _ = SendMessageW(
                    dtp_handle,
                    0x1002, // DTM_SETSYSTEMTIME = 0x1002, Changed from DTM_SETSYSTEMTIME
                    Some(WPARAM(0)), // GDT_VALID = 0, Changed from GDT_VALID.0 as usize
                    Some(LPARAM(&st as *const _ as isize)),
                );
            }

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
            unsafe {
                let _ = SendMessageW(
                    dtp_handle,
                    WM_SETFONT,
                    Some(WPARAM(h_font.0 as usize)),
                    Some(LPARAM(1)),
                );

                let _ = SetFocus(Some(dtp_handle));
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
                    let mut st = SYSTEMTIME::default();
                    let state = unsafe { (*state_ptr).borrow() };
                    let res = unsafe {
                        SendMessageW(
                            state.dtp_handle,
                            DTM_GETSYSTEMTIME,
                            Some(WPARAM(0)), // Reverted WPARAM to Some(WPARAM(0))
                            Some(LPARAM(&mut st as *mut _ as isize)),
                        )
                    };

                    if res.0 == GDT_VALID.0 as isize {
                        // Reverted GDT_VALID to GDT_VALID.0 as isize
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
