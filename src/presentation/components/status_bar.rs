use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Controls::{SB_SETPARTS, SB_SETTEXTW, STATUSCLASSNAMEW};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, HMENU, SWP_NOZORDER, SendMessageW, SetWindowPos, WS_CHILD, WS_VISIBLE,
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

    pub fn set_parts(&self, widths: &[i32]) {
        unsafe {
            SendMessageW(
                self.handle,
                SB_SETPARTS,
                Some(WPARAM(widths.len())),
                Some(LPARAM(widths.as_ptr() as isize)),
            );
        }
    }

    pub fn set_part_text(&self, part: usize, text: &str) {
        let text_wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            SendMessageW(
                self.handle,
                SB_SETTEXTW,
                Some(WPARAM(part)),
                Some(LPARAM(text_wide.as_ptr() as isize)),
            );
        }
    }

    pub fn set_text(&self, text: &str) {
        self.set_part_text(0, text);
    }

    pub fn get_handle(&self) -> HWND {
        self.handle
    }
}

impl super::specs::StatusBarOperation for StatusBar {
    fn get_handle(&self) -> HWND {
        self.handle
    }

    fn set_parts(&self, widths: &[i32]) {
        self.set_parts(widths);
    }

    fn set_part_text(&self, part: usize, text: &str) {
        self.set_part_text(part, text);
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
