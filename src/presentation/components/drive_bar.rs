use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CB_ADDSTRING, CB_GETCURSEL, CB_GETLBTEXT, CB_GETLBTEXTLEN, CB_SETITEMHEIGHT, CBS_DROPDOWNLIST,
    CreateWindowExW, HMENU, SWP_NOZORDER, SendMessageW, SetWindowPos, WINDOW_STYLE, WM_SETFONT,
    WS_CHILD, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::w;

pub struct DriveBar {
    handle: HWND,
}

impl DriveBar {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        // CBS_DROPDOWNLIST | WS_CHILD | WS_VISIBLE | WS_VSCROLL
        let style = WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32);
        unsafe {
            let handle = CreateWindowExW(
                windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE::default(),
                w!("COMBOBOX"),
                w!(""),
                style,
                0,
                0,
                60,
                200, // Initial height includes dropdown list height
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                None,
                None,
            )?;

            Ok(Self { handle })
        }
    }
}

impl crate::presentation::components::specs::DriveBarOperation for DriveBar {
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
            let _ = SetWindowPos(
                self.handle,
                Some(windows::Win32::Foundation::HWND(std::ptr::null_mut())),
                x,
                y,
                width,
                height,
                SWP_NOZORDER,
            );
        }
    }

    fn add_drive(&self, drive: &str) {
        unsafe {
            let wide: Vec<u16> = drive.encode_utf16().chain(std::iter::once(0)).collect();
            SendMessageW(
                self.handle,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
        }
    }

    fn clear_drives(&self) {
        unsafe {
            SendMessageW(
                self.handle,
                windows::Win32::UI::WindowsAndMessaging::CB_RESETCONTENT,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            );
        }
    }

    fn get_selected_drive(&self) -> Option<String> {
        unsafe {
            let index = SendMessageW(self.handle, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0;
            if index < 0 {
                return None;
            }

            let len = SendMessageW(
                self.handle,
                CB_GETLBTEXTLEN,
                Some(WPARAM(index as usize)),
                Some(LPARAM(0)),
            )
            .0;
            if len <= 0 {
                return None;
            }

            let mut buffer = vec![0u16; (len + 1) as usize];
            SendMessageW(
                self.handle,
                CB_GETLBTEXT,
                Some(WPARAM(index as usize)),
                Some(LPARAM(buffer.as_mut_ptr() as isize)),
            );

            Some(String::from_utf16_lossy(&buffer[..len as usize]))
        }
    }

    fn select_drive_from_path(&self, path: &str) {
        // Simple logic: extract "X:" from path and find it in combobox
        let path = std::path::Path::new(path);
        if let Some(std::path::Component::Prefix(prefix_component)) = path.components().next()
            && let std::path::Prefix::Disk(disk_byte) = prefix_component.kind()
        {
            let drive_letter = (disk_byte as char).to_ascii_uppercase();
            let drive_str = format!("{}:", drive_letter);

            unsafe {
                // Find string
                let wide: Vec<u16> = drive_str.encode_utf16().chain(std::iter::once(0)).collect();
                let index = SendMessageW(
                    self.handle,
                    windows::Win32::UI::WindowsAndMessaging::CB_FINDSTRING,
                    Some(WPARAM(usize::MAX)),
                    Some(LPARAM(wide.as_ptr() as isize)),
                )
                .0;

                if index >= 0 {
                    self.set_cur_sel(index as usize);
                }
            }
        }
    }

    fn set_cur_sel(&self, index: usize) {
        unsafe {
            SendMessageW(
                self.handle,
                windows::Win32::UI::WindowsAndMessaging::CB_SETCURSEL,
                Some(WPARAM(index)),
                Some(LPARAM(0)),
            );
        }
    }

    fn set_item_height(&self, index: i32, height: i32) {
        unsafe {
            SendMessageW(
                self.handle,
                CB_SETITEMHEIGHT,
                Some(WPARAM(index as usize)),
                Some(LPARAM(height as isize)),
            );
        }
    }

    fn apply_font(&self, font: windows::Win32::Graphics::Gdi::HFONT) {
        unsafe {
            SendMessageW(
                self.handle,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
        }
    }
}
