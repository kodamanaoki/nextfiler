use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, SetWindowTextW, GetWindowTextW, SetWindowPos,
    WS_CHILD, WS_VISIBLE, WS_BORDER, ES_AUTOHSCROLL, SWP_NOZORDER,
    HMENU, WINDOW_STYLE,
};

pub struct AddressBar {
    handle: HWND,
}

impl AddressBar {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        unsafe {
            let handle = CreateWindowExW(
                windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE::default(),
                w!("EDIT"),
                w!(""),
                WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                0, 0, 0, 0, // Initial size 0, will be resized
                parent,
                HMENU(id as isize),
                None,
                None,
            );

            if handle.0 == 0 {
                return Err(windows::core::Error::from_win32());
            }

            // Set font to system default GUI font? Or just leave default for now.
            // Typically we might want to get the font from the parent or stock object.
            // Let's rely on default for mvp.

            Ok(Self { handle })
        }
    }

    pub fn get_handle(&self) -> HWND {
        self.handle
    }

    pub fn set_path(&self, path: &str) {
        unsafe {
            let path_wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
            let _ = SetWindowTextW(self.handle, PCWSTR(path_wide.as_ptr()));
        }
    }

    pub fn get_path(&self) -> String {
        unsafe {
            let len =  windows::Win32::UI::WindowsAndMessaging::GetWindowTextLengthW(self.handle);
            if len == 0 {
                return String::new();
            }
            let mut buffer = vec![0u16; (len + 1) as usize];
            let copied = GetWindowTextW(self.handle, &mut buffer);
            if copied > 0 {
                String::from_utf16_lossy(&buffer[..copied as usize])
            } else {
                String::new()
            }
        }
    }

    pub fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = SetWindowPos(
                self.handle,
                HWND(0),
                x, y,
                width, height,
                SWP_NOZORDER
            );
        }
    }
}
