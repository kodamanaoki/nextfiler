use chrono::{Datelike, Local, TimeZone, Timelike};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::SystemTime;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, SYSTEMTIME, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    DTM_GETSYSTEMTIME, DTM_SETFORMATW, DTM_SETSYSTEMTIME, GDT_VALID,
};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, CreateWindowExW, DefWindowProcW, DestroyWindow, HMENU, IDC_ARROW,
    LoadCursorW, RegisterClassW, SendMessageW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND,
    WM_CREATE, WM_DESTROY, WM_SETFONT, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP,
    WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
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
    result_input: Option<SystemTime>,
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
        title: &str,
        initial_timestamp: SystemTime,
        h_font: HFONT,
    ) -> anyhow::Result<Option<SystemTime>> {
        unsafe {
            let instance = GetModuleHandleW(None)
                .map_err(|e| anyhow::anyhow!("GetModuleHandleWに失敗しました: {}", e))?;
            let class_name = w!("NextFilerTimestampDialog");

            let wc = WNDCLASSW {
                hCursor: LoadCursorW(None, IDC_ARROW)
                    .map_err(|e| anyhow::anyhow!("LoadCursorWに失敗しました: {}", e))?,
                hInstance: instance.into(),
                lpszClassName: class_name,
                lpfnWndProc: Some(Self::wnd_proc),
                hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(
                    (windows::Win32::Graphics::Gdi::COLOR_WINDOW.0 + 1) as *mut core::ffi::c_void,
                ),
                ..Default::default()
            };

            RegisterClassW(&wc);

            let (width, height) = (320, 160);
            let (x, y) = DialogHelper::center_in_parent(self.parent, width, height);

            let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();

            // Create state
            let state = Rc::new(RefCell::new(DialogState {
                window: HWND(std::ptr::null_mut()),
                dtp_handle: HWND(std::ptr::null_mut()),
                result_input: None,
                initial_time: initial_timestamp,
                h_font,
            }));
            // Raw pointer to pass to CreateWindow
            let state_ptr = Rc::into_raw(state.clone());

            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class_name,
                PCWSTR(title_wide.as_ptr()),
                WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
                x,
                y,
                width,
                height,
                Some(self.parent),
                None,
                Some(instance.into()),
                Some(state_ptr as *mut _),
            )
            .map_err(|e| {
                let _ = Rc::from_raw(state_ptr);
                anyhow::anyhow!("CreateWindowExWに失敗しました: {}", e)
            })?;

            // Message loop
            DialogHelper::run_modal_loop(self.parent, handle);

            // Re-acquire Rc to get result
            let state = Rc::from_raw(state_ptr);
            Ok(state.borrow().result_input)
        }
    }

    unsafe extern "system" fn wnd_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == WM_CREATE {
            unsafe {
                let create_struct =
                    lparam.0 as *mut windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW;
                let state_ptr = (*create_struct).lpCreateParams as *const RefCell<DialogState>;
                windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                    window,
                    windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                    state_ptr as isize,
                );

                let (dtp_handle, initial_time, h_font) = {
                    let mut state = (*state_ptr).borrow_mut();
                    state.window = window;

                    let res = (|| -> anyhow::Result<(HWND, SystemTime, HFONT)> {
                        // DateTimePicker
                        let h_dtp = CreateWindowExW(
                            WINDOW_EX_STYLE::default(),
                            DATETIMEPICK_CLASSW,
                            PCWSTR::null(),
                            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(DTS_UPDOWN),
                            30,
                            20,
                            244,
                            25,
                            Some(window),
                            None,
                            Some(
                                GetModuleHandleW(None)
                                    .map_err(|e| {
                                        anyhow::anyhow!("GetModuleHandleWに失敗しました: {}", e)
                                    })?
                                    .into(),
                            ),
                            None,
                        )
                        .map_err(|e| {
                            anyhow::anyhow!("DateTimePickerの作成に失敗しました: {}", e)
                        })?;
                        state.dtp_handle = h_dtp;

                        // Set format: yyyy-MM-dd HH:mm:ss
                        SendMessageW(
                            h_dtp,
                            DTM_SETFORMATW,
                            Some(WPARAM(0)),
                            Some(LPARAM(w!("yyyy-MM-dd HH:mm:ss").as_ptr() as isize)),
                        );

                        Ok((h_dtp, state.initial_time, state.h_font))
                    })();

                    match res {
                        Ok(val) => val,
                        Err(e) => {
                            log::error!("{}", e);
                            return LRESULT(-1);
                        }
                    }
                };

                let _ = SendMessageW(
                    dtp_handle,
                    WM_SETFONT,
                    Some(WPARAM(h_font.0 as usize)),
                    Some(LPARAM(1)),
                );

                // Set initial time
                let st = system_time_to_st(initial_time);
                SendMessageW(
                    dtp_handle,
                    DTM_SETSYSTEMTIME,
                    Some(WPARAM(GDT_VALID.0 as usize)),
                    Some(LPARAM(&st as *const _ as isize)),
                );

                // OK Button
                use crate::presentation::constants::id;
                let btn_ok_res = CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    PCWSTR(
                        windows::core::HSTRING::from(&crate::fl!("dialog-property-ok")).as_ptr(),
                    ),
                    WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
                    104,
                    60,
                    80,
                    30,
                    Some(window),
                    #[allow(unknown_lints, clippy::manual_dangling_ptr)]
                    Some(HMENU(id::ID_OK as isize as *mut _)),
                    {
                        let inst_res = GetModuleHandleW(None)
                            .map_err(|e| anyhow::anyhow!("GetModuleHandleWに失敗しました: {}", e));
                        match inst_res {
                            Ok(inst) => Some(inst.into()),
                            Err(e) => {
                                log::error!("{}", e);
                                return LRESULT(-1);
                            }
                        }
                    },
                    None,
                );

                if btn_ok_res.is_err() {
                    return LRESULT(-1);
                }

                // Cancel Button
                let btn_cancel_res = CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    PCWSTR(
                        windows::core::HSTRING::from(&crate::fl!("dialog-property-cancel"))
                            .as_ptr(),
                    ),
                    WS_CHILD | WS_VISIBLE | WS_TABSTOP,
                    194,
                    60,
                    80,
                    30,
                    Some(window),
                    #[allow(unknown_lints, clippy::manual_dangling_ptr)]
                    Some(HMENU(id::ID_CANCEL as isize as *mut _)),
                    {
                        let inst_res = GetModuleHandleW(None)
                            .map_err(|e| anyhow::anyhow!("GetModuleHandleWに失敗しました: {}", e));
                        match inst_res {
                            Ok(inst) => Some(inst.into()),
                            Err(e) => {
                                log::error!("{}", e);
                                return LRESULT(-1);
                            }
                        }
                    },
                    None,
                );

                if btn_cancel_res.is_err() {
                    return LRESULT(-1);
                }

                DialogHelper::apply_font_to_controls(window, &[id::ID_OK, id::ID_CANCEL], h_font);

                let _ = SetFocus(Some(dtp_handle));
                return LRESULT(0);
            }
        }

        unsafe {
            let state_ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                window,
                windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            ) as *const RefCell<DialogState>;

            if state_ptr.is_null() {
                return DefWindowProcW(window, message, wparam, lparam);
            }

            match message {
                WM_COMMAND => {
                    let id = (wparam.0 as i32) & 0xFFFF;

                    use crate::presentation::constants::id;
                    if id == id::ID_OK {
                        // OK
                        let dtp_handle = (*state_ptr).borrow().dtp_handle;
                        let mut st = SYSTEMTIME::default();
                        if SendMessageW(
                            dtp_handle,
                            DTM_GETSYSTEMTIME,
                            Some(WPARAM(0)),
                            Some(LPARAM(&mut st as *mut _ as isize)),
                        )
                        .0 == GDT_VALID.0 as isize
                        {
                            let result = st_to_system_time(st);
                            (*state_ptr).borrow_mut().result_input = Some(result);
                        }
                        let _ = DestroyWindow(window);
                    } else if id == id::ID_CANCEL {
                        // Cancel
                        (*state_ptr).borrow_mut().result_input = None;
                        let _ = DestroyWindow(window);
                    }
                    LRESULT(0)
                }
                WM_CLOSE => {
                    let _ = DestroyWindow(window);
                    LRESULT(0)
                }
                WM_DESTROY => LRESULT(0),
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
        }
    }
}

fn system_time_to_st(st: SystemTime) -> SYSTEMTIME {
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

fn st_to_system_time(st: SYSTEMTIME) -> SystemTime {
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
