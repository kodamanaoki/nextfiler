use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CB_ADDSTRING, CB_GETCURSEL, CB_GETLBTEXT, CB_GETLBTEXTLEN, CB_RESETCONTENT, CB_SETITEMHEIGHT,
    CBS_DROPDOWNLIST, CreateWindowExW, HMENU, SWP_NOZORDER, SendMessageW, SetWindowPos,
    WINDOW_STYLE, WS_CHILD, WS_VISIBLE, WS_VSCROLL,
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
            let _ = SetWindowPos(self.handle, HWND(0), x, y, width, height, SWP_NOZORDER);
        }
    }

    #[allow(dead_code)]
    pub fn clear(&self) {
        unsafe {
            SendMessageW(self.handle, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        }
    }

    pub fn add_drive(&self, drive: &str) {
        unsafe {
            let wide: Vec<u16> = drive.encode_utf16().chain(std::iter::once(0)).collect();
            SendMessageW(
                self.handle,
                CB_ADDSTRING,
                WPARAM(0),
                LPARAM(wide.as_ptr() as isize),
            );
        }
    }

    #[allow(dead_code)]
    pub fn select_drive(&self, _drive_prefix: &str) {
        // Naive implementation: Iterate provided items to find match?
        // Or finding exact string match using CB_FINDSTRING exact
        // For now, let's just select by index 0 if not found, or maybe just leave logic to caller.
        // Actually, we want to sync ComboBox with current path.
        // Let's implement set_selection_by_text
        // Find string?
        // Simplification: We usually only have few drives.
        // But for now, user can just rebuild list.
    }

    pub fn get_selected_drive(&self) -> Option<String> {
        unsafe {
            let index = SendMessageW(self.handle, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
            if index < 0 {
                return None;
            }

            let len = SendMessageW(
                self.handle,
                CB_GETLBTEXTLEN,
                WPARAM(index as usize),
                LPARAM(0),
            )
            .0;
            if len <= 0 {
                return None;
            }

            let mut buffer = vec![0u16; (len + 1) as usize];
            SendMessageW(
                self.handle,
                CB_GETLBTEXT,
                WPARAM(index as usize),
                LPARAM(buffer.as_mut_ptr() as isize),
            );

            Some(String::from_utf16_lossy(&buffer[..len as usize]))
        }
    }

    pub fn select_drive_from_path(&self, path: &str) {
        // Simple logic: extract "X:" from path and find it in combobox
        let path = std::path::Path::new(path);
        if let Some(std::path::Component::Prefix(prefix_component)) = path.components().next() {
            if let std::path::Prefix::Disk(disk_byte) = prefix_component.kind() {
                let drive_letter = (disk_byte as char).to_ascii_uppercase();
                let drive_str = format!("{}:", drive_letter);

                unsafe {
                    // Find string
                    let wide: Vec<u16> =
                        drive_str.encode_utf16().chain(std::iter::once(0)).collect();
                    let index = SendMessageW(
                        self.handle,
                        windows::Win32::UI::WindowsAndMessaging::CB_FINDSTRING,
                        WPARAM(usize::MAX),
                        LPARAM(wide.as_ptr() as isize),
                    )
                    .0;

                    if index >= 0 {
                        SendMessageW(
                            self.handle,
                            windows::Win32::UI::WindowsAndMessaging::CB_SETCURSEL,
                            WPARAM(index as usize),
                            LPARAM(0),
                        );
                    }
                }
            }
        }
    }

    pub fn set_item_height(&self, index: i32, height: i32) {
        unsafe {
            SendMessageW(
                self.handle,
                CB_SETITEMHEIGHT,
                WPARAM(index as usize),
                LPARAM(height as isize),
            );
        }
    }
}
