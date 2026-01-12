use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, WPARAM, LPARAM, LRESULT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, SendMessageW, SetWindowPos,
    WS_CHILD, WS_VISIBLE, WS_BORDER, WS_VSCROLL,
    HMENU, WINDOW_STYLE, SWP_NOZORDER,
    CB_ADDSTRING, CB_SETCURSEL, CB_GETCURSEL, CB_GETLBTEXT, CB_GETLBTEXTLEN, CBS_DROPDOWNLIST, CB_RESETCONTENT,
};

pub struct DriveBar {
    handle: HWND,
}

impl DriveBar {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        // CBS_DROPDOWNLIST | WS_CHILD | WS_VISIBLE | WS_VSCROLL
        let style = WS_CHILD | WS_VISIBLE | WS_BORDER | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32);
        unsafe {
            let handle = CreateWindowExW(
                windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE::default(),
                w!("COMBOBOX"),
                w!(""),
                style,
                0, 0, 60, 200, // Initial height includes dropdown list height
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

    pub fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            SetWindowPos(
                self.handle,
                HWND(0),
                x, y,
                width, height,
                SWP_NOZORDER
            );
        }
    }

    pub fn clear(&self) {
        unsafe {
            SendMessageW(self.handle, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        }
    }

    pub fn add_drive(&self, drive: &str) {
        unsafe {
            let wide: Vec<u16> = drive.encode_utf16().chain(std::iter::once(0)).collect();
            SendMessageW(self.handle, CB_ADDSTRING, WPARAM(0), LPARAM(wide.as_ptr() as isize));
        }
    }

    pub fn select_drive(&self, drive_prefix: &str) {
        // Naive implementation: Iterate provided items to find match?
        // Or finding exact string match using CB_FINDSTRING exact
        // For now, let's just select by index 0 if not found, or maybe just leave logic to caller.
        // Actually, we want to sync ComboBox with current path.
        // Let's implement set_selection_by_text
        unsafe {
             // Find string?
             // Simplification: We usually only have few drives.
             // But for now, caller can just rebuild list.
        }
    }

    pub fn get_selected_drive(&self) -> Option<String> {
        unsafe {
            let index = SendMessageW(self.handle, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
            if index < 0 {
                return None;
            }
            
            let len = SendMessageW(self.handle, CB_GETLBTEXTLEN, WPARAM(index as usize), LPARAM(0)).0;
            if len <= 0 {
                return None;
            }

            let mut buffer = vec![0u16; (len + 1) as usize];
            SendMessageW(self.handle, CB_GETLBTEXT, WPARAM(index as usize), LPARAM(buffer.as_mut_ptr() as isize));
            
            Some(String::from_utf16_lossy(&buffer[..len as usize]))
        }
    }
}
