use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Controls::STATUSCLASSNAMEW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, HMENU, SWP_NOZORDER, SendMessageW, SetWindowPos, WM_SETTEXT, WS_CHILD,
    WS_VISIBLE,
};

pub struct StatusBar {
    handle: HWND,
}

impl StatusBar {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        let style = WS_CHILD | WS_VISIBLE;
        let handle = unsafe {
            CreateWindowExW(
                windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE::default(),
                STATUSCLASSNAMEW,
                windows::core::w!(""),
                style,
                0,
                0,
                0,
                0,
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                None,
                None,
            )?
        };

        Ok(Self { handle })
    }

    pub fn resize(&self, width: i32, height: i32, y: i32) {
        unsafe {
            let _ = SetWindowPos(self.handle, None, 0, y, width, height, SWP_NOZORDER);
        }
    }

    pub fn set_text(&self, text: &str) {
        let text_wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            SendMessageW(
                self.handle,
                WM_SETTEXT,
                Some(WPARAM(0)),
                Some(LPARAM(text_wide.as_ptr() as isize)),
            );
        }
    }

    pub fn get_handle(&self) -> HWND {
        self.handle
    }
}

impl super::specs::StatusBarOperation for StatusBar {
    fn get_handle(&self) -> HWND {
        self.handle
    }

    fn set_text(&self, text: &str) {
        self.set_text(text);
    }

    fn resize(&self, width: i32, height: i32, y: i32) {
        self.resize(width, height, y);
    }

    fn apply_font(&self, font: windows::Win32::Graphics::Gdi::HFONT) {
        unsafe {
            SendMessageW(
                self.handle,
                windows::Win32::UI::WindowsAndMessaging::WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(windows::Win32::Foundation::LPARAM(1)),
            );
        }
    }
}
