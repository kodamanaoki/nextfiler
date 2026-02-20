use windows::Win32::Foundation::{HWND, LPARAM, SYSTEMTIME, WPARAM};
use windows::Win32::UI::Controls::{DTM_GETSYSTEMTIME, DTM_SETFORMATW, GDT_VALID};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, HMENU, SWP_NOZORDER, SendMessageW, SetWindowPos, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_SETFONT, WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

pub struct DateTimePicker {
    handle: HWND,
}

impl DateTimePicker {
    pub fn new(
        parent: HWND,
        id: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> Result<Self, windows::core::Error> {
        let style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(0x1); // DTS_SHORTDATEFORMAT = 0x1
        unsafe {
            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("SysDateTimePick32"),
                None,
                style,
                x,
                y,
                width,
                height,
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                None,
                None,
            )?;

            Ok(Self { handle })
        }
    }
}

impl crate::presentation::components::specs::DateTimePickerOperation for DateTimePicker {
    fn get_handle(&self) -> HWND {
        self.handle
    }

    fn set_focus(&self) {
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(self.handle));
        }
    }

    fn invalidate(&self) {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.handle), None, true);
        }
    }

    fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = SetWindowPos(self.handle, None, x, y, width, height, SWP_NOZORDER);
        }
    }

    fn set_format(&self, format: &str) {
        let wide: Vec<u16> = format.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = SendMessageW(
                self.handle,
                DTM_SETFORMATW,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
        }
    }

    fn set_system_time(&self, st: SYSTEMTIME) {
        unsafe {
            let _ = SendMessageW(
                self.handle,
                0x1002,          // DTM_SETSYSTEMTIME = 0x1002
                Some(WPARAM(0)), // GDT_VALID = 0
                Some(LPARAM(&st as *const _ as isize)),
            );
        }
    }

    fn get_system_time(&self) -> Option<SYSTEMTIME> {
        let mut st = SYSTEMTIME::default();
        unsafe {
            let res = SendMessageW(
                self.handle,
                DTM_GETSYSTEMTIME,
                Some(WPARAM(0)),
                Some(LPARAM(&mut st as *mut _ as isize)),
            );
            if res.0 == GDT_VALID.0 as isize {
                Some(st)
            } else {
                None
            }
        }
    }

    fn apply_font(&self, font: windows::Win32::Graphics::Gdi::HFONT) {
        unsafe {
            let _ = SendMessageW(
                self.handle,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
        }
    }
}
