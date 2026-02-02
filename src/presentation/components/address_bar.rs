use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CB_ADDSTRING, CB_SETEDITSEL, CBS_DROPDOWN, CreateWindowExW, GetWindowTextLengthW,
    GetWindowTextW, HMENU, SendMessageW, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_SETFONT,
    WS_BORDER, WS_CHILD, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

pub struct AddressBar {
    handle: HWND,
}

impl AddressBar {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        let style_val =
            WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | WS_VSCROLL.0 | CBS_DROPDOWN as u32;
        unsafe {
            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("COMBOBOX"),
                w!(""),
                WINDOW_STYLE(style_val),
                0,
                0,
                0,
                200, // 高さはレイアウト時に更新されるが、初期値としてドロップダウン分を確保
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                None,
                None,
            )?;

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
            let len = GetWindowTextLengthW(self.handle);
            if len == 0 {
                return String::new();
            }

            let mut buf = vec![0u16; (len + 1) as usize];
            let read_len = GetWindowTextW(self.handle, &mut buf);
            String::from_utf16_lossy(&buf[..read_len as usize])
        }
    }

    pub fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                self.handle,
                None,
                x,
                y,
                width,
                height,
                windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
            );
        }
    }

    pub fn add_history(&self, path: &str) {
        unsafe {
            let path_wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
            SendMessageW(
                self.handle,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(path_wide.as_ptr() as isize)),
            );
        }
    }

    pub fn set_focus(&self) {
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(self.handle));
        }
    }

    pub fn select_all(&self) {
        unsafe {
            SendMessageW(
                self.handle,
                CB_SETEDITSEL,
                Some(WPARAM(0)),
                Some(LPARAM(-1)),
            );
        }
    }

    pub fn set_font(&self, h_font: windows::Win32::Graphics::Gdi::HFONT) {
        unsafe {
            SendMessageW(
                self.handle,
                WM_SETFONT,
                Some(WPARAM(h_font.0 as usize)),
                Some(LPARAM(1)),
            );
        }
    }
}
