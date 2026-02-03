use chrono::{Datelike, Local, TimeZone, Timelike};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::SystemTime;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, SYSTEMTIME, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    DTM_GETSYSTEMTIME, DTM_SETFORMATW, DTM_SETSYSTEMTIME, GDT_VALID,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetMessageW, GetWindowRect, HMENU, IDC_ARROW, IsDialogMessageW, LoadCursorW, MSG,
    RegisterClassW, SendMessageW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE,
    WM_COMMAND, WM_CREATE, WM_DESTROY, WM_KEYDOWN, WM_SETFONT, WNDCLASSW, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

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
    ) -> Option<SystemTime> {
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let class_name = w!("NextFilerTimestampDialog");

            let wc = WNDCLASSW {
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap(),
                hInstance: instance.into(),
                lpszClassName: class_name,
                lpfnWndProc: Some(Self::wnd_proc),
                hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(
                    (windows::Win32::Graphics::Gdi::COLOR_WINDOW.0 + 1) as *mut core::ffi::c_void,
                ),
                ..Default::default()
            };

            RegisterClassW(&wc);

            // Calculate center of parent
            let mut rect = RECT::default();
            let _ = GetWindowRect(self.parent, &mut rect);
            let p_width = rect.right - rect.left;
            let p_height = rect.bottom - rect.top;
            let width = 320;
            let height = 160;
            let x = rect.left + (p_width - width) / 2;
            let y = rect.top + (p_height - height) / 2;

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
            .inspect_err(|_e| {
                let _ = Rc::from_raw(state_ptr);
            })
            .ok()?;

            // Disable parent
            let _ = EnableWindow(self.parent, false);

            // Message loop
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).into() {
                if IsDialogMessageW(handle, &message).as_bool() {
                    continue;
                }

                if message.message == WM_KEYDOWN && message.wParam.0 == VK_ESCAPE.0 as usize {
                    let _ = DestroyWindow(handle);
                }
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);

                if !windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(handle)).as_bool() {
                    break;
                }
            }

            // Enable parent
            let _ = EnableWindow(self.parent, true);
            let _ = SetFocus(Some(self.parent));

            // Re-acquire Rc to get result
            let state = Rc::from_raw(state_ptr);
            state.borrow().result_input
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
                        Some(GetModuleHandleW(None).unwrap().into()),
                        None,
                    )
                    .unwrap();
                    state.dtp_handle = h_dtp;

                    // Set format: yyyy-MM-dd HH:mm:ss
                    SendMessageW(
                        h_dtp,
                        DTM_SETFORMATW,
                        Some(WPARAM(0)),
                        Some(LPARAM(w!("yyyy-MM-dd HH:mm:ss").as_ptr() as isize)),
                    );

                    (h_dtp, state.initial_time, state.h_font)
                };

                // Apply font to DTP
                let w_font = WPARAM(h_font.0 as usize);
                let l_param = LPARAM(1);
                let _ = SendMessageW(dtp_handle, WM_SETFONT, Some(w_font), Some(l_param));

                // Set initial time
                let st = system_time_to_st(initial_time);
                SendMessageW(
                    dtp_handle,
                    DTM_SETSYSTEMTIME,
                    Some(WPARAM(GDT_VALID.0 as usize)),
                    Some(LPARAM(&st as *const _ as isize)),
                );

                // OK Button
                let btn_ok = CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    w!("OK"),
                    WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
                    104,
                    60,
                    80,
                    30,
                    Some(window),
                    #[allow(unknown_lints, clippy::manual_dangling_ptr)]
                    Some(HMENU(1_isize as *mut _)),
                    Some(GetModuleHandleW(None).unwrap().into()),
                    None,
                )
                .unwrap();
                let _ = SendMessageW(btn_ok, WM_SETFONT, Some(w_font), Some(l_param));

                // Cancel Button
                let btn_cancel = CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    w!("Cancel"),
                    WS_CHILD | WS_VISIBLE | WS_TABSTOP,
                    194,
                    60,
                    80,
                    30,
                    Some(window),
                    #[allow(unknown_lints, clippy::manual_dangling_ptr)]
                    Some(HMENU(2_isize as *mut _)),
                    Some(GetModuleHandleW(None).unwrap().into()),
                    None,
                )
                .unwrap();
                let _ = SendMessageW(btn_cancel, WM_SETFONT, Some(w_font), Some(l_param));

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
                    let id = (wparam.0 as u32) & 0xFFFF;

                    if id == 1 {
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
                    } else if id == 2 {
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
