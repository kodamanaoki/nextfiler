use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CB_SETITEMHEIGHT, CreateWindowExW, GetWindowTextW, HMENU, SWP_NOZORDER, SetWindowPos,
    SetWindowTextW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

pub struct AddressBar {
    handle: HWND,
}

impl AddressBar {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        unsafe {
            // WS_CHILD | WS_VISIBLE | WS_VSCROLL | CBS_DROPDOWN | CBS_AUTOHSCROLL
            let style = WS_CHILD
                | WS_VISIBLE
                | windows::Win32::UI::WindowsAndMessaging::WS_VSCROLL
                | WINDOW_STYLE(
                    (windows::Win32::UI::WindowsAndMessaging::CBS_DROPDOWN
                        | windows::Win32::UI::WindowsAndMessaging::CBS_AUTOHSCROLL)
                        as u32,
                );

            let handle = CreateWindowExW(
                windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE::default(),
                w!("COMBOBOX"),
                w!(""),
                style,
                0,
                0,
                0,
                0, // Initial size 0, will be resized
                parent,
                HMENU(id as isize),
                None,
                None,
            );

            if handle.0 == 0 {
                return Err(windows::core::Error::from_win32());
            }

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
            let len = windows::Win32::UI::WindowsAndMessaging::GetWindowTextLengthW(self.handle);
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

    pub fn add_history(&self, path: &str) {
        unsafe {
            // Check if already exists to avoid duplicates (optional but good)
            let path_wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
            let index = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                self.handle,
                windows::Win32::UI::WindowsAndMessaging::CB_FINDSTRINGEXACT,
                WPARAM(usize::MAX), // Start from beginning -1
                LPARAM(path_wide.as_ptr() as isize),
            )
            .0;

            if index == -1 {
                // Add to top? Or bottom? CB_INSERTSTRING with 0 adds to top
                windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                    self.handle,
                    windows::Win32::UI::WindowsAndMessaging::CB_INSERTSTRING,
                    WPARAM(0),
                    LPARAM(path_wide.as_ptr() as isize),
                );
            }
        }
    }

    pub fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = SetWindowPos(
                self.handle,
                HWND(0),
                x,
                y,
                width,
                height, // Height for ComboBox includes the dropdown list height
                SWP_NOZORDER,
            );
        }
    }

    pub fn set_font(&self, h_font: windows::Win32::Graphics::Gdi::HFONT) {
        use windows::Win32::Foundation::{LPARAM, WPARAM};

        let w_font = WPARAM(h_font.0 as usize);
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                self.handle,
                windows::Win32::UI::WindowsAndMessaging::WM_SETFONT,
                w_font,
                LPARAM(1),
            );
        }
    }

    pub fn set_item_height(&self, index: i32, height: i32) {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                self.handle,
                CB_SETITEMHEIGHT,
                WPARAM(index as usize),
                LPARAM(height as isize),
            );
        }
    }
}
