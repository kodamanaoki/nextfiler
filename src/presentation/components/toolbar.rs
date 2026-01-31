use crate::presentation::components::drive_bar::DriveBar;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_PUSHBUTTON, CreateWindowExW, HMENU, SWP_NOZORDER, SetWindowPos, WS_CHILD, WS_TABSTOP,
    WS_VISIBLE,
};
use windows::core::w;

// Toolbar Button IDs
pub const ID_BTN_UP: i32 = 201;
pub const ID_BTN_COPY: i32 = 202;
pub const ID_BTN_MOVE: i32 = 203;
pub const ID_BTN_DELETE: i32 = 204;
pub const ID_BTN_RENAME: i32 = 205;
pub const ID_BTN_MKDIR: i32 = 206;

pub struct Toolbar {
    drive_bar: Option<DriveBar>,
    buttons: Vec<(HWND, i32)>, // Handle, ID
}

impl Toolbar {
    pub fn new(parent: HWND, id_drive_bar: i32) -> Result<Self, windows::core::Error> {
        let drive_bar = DriveBar::new(parent, id_drive_bar).ok();

        let mut buttons = Vec::new();

        let items = [
            (crate::fl!("toolbar-up"), ID_BTN_UP),
            (crate::fl!("toolbar-copy"), ID_BTN_COPY),
            (crate::fl!("toolbar-move"), ID_BTN_MOVE),
            (crate::fl!("toolbar-delete"), ID_BTN_DELETE),
            (crate::fl!("toolbar-rename"), ID_BTN_RENAME),
            (crate::fl!("toolbar-mkdir"), ID_BTN_MKDIR),
        ];

        for (text_str, id) in items {
            let text_wide = windows::core::HSTRING::from(&text_str);
            unsafe {
                let handle = CreateWindowExW(
                    windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    windows::core::PCWSTR(text_wide.as_ptr()),
                    windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                        (WS_CHILD | WS_VISIBLE | WS_TABSTOP).0 | BS_PUSHBUTTON as u32,
                    ),
                    0,
                    0,
                    0,
                    0, // Will be resized
                    parent,
                    HMENU(id as isize),
                    None,
                    None,
                );

                if handle.0 != 0 {
                    buttons.push((handle, id));
                }
            }
        }

        Ok(Self { drive_bar, buttons })
    }

    pub fn get_drive_bar(&self) -> Option<&DriveBar> {
        self.drive_bar.as_ref()
    }

    pub fn resize(&self, x: i32, y: i32, _width: i32, height: i32) {
        let mut current_x = x;

        // Content heights and offsets for centering
        let control_height = 26;
        let y_offset = (height - control_height) / 2;

        // Resize DriveBar
        if let Some(db) = &self.drive_bar {
            let db_width = 100;
            // Set internal selection field height
            db.set_item_height(-1, control_height - 6);
            // ComboBox height needs to include dropdown list
            db.resize(current_x, y + y_offset, db_width, height * 8);
            current_x += db_width + 10;
        }

        // Layout buttons horizontally starting from current_x, y
        let btn_width = 90;
        let margin = 2;

        for (hwnd, _) in &self.buttons {
            unsafe {
                let _ = SetWindowPos(
                    *hwnd,
                    HWND(0),
                    current_x,
                    y + y_offset - 1, // Move 1px up as requested
                    btn_width,
                    control_height,
                    SWP_NOZORDER,
                );
            }
            current_x += btn_width + margin;
        }
    }

    pub fn set_font(&self, h_font: windows::Win32::Graphics::Gdi::HFONT) {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_SETFONT};

        let w_font = WPARAM(h_font.0 as usize);

        // DriveBar
        if let Some(db) = &self.drive_bar {
            unsafe {
                let _ = SendMessageW(db.get_handle(), WM_SETFONT, w_font, LPARAM(1));
            }
        }

        // Buttons
        for (hwnd, _) in &self.buttons {
            unsafe {
                let _ = SendMessageW(*hwnd, WM_SETFONT, w_font, LPARAM(1));
            }
        }
    }

    #[allow(dead_code)]
    pub fn get_total_width(&self) -> i32 {
        let mut width = 0;
        if self.drive_bar.is_some() {
            width += 100 + 10;
        }
        let btn_width = 90;
        let margin = 2;
        width += (btn_width + margin) * self.buttons.len() as i32;
        width
    }
}
