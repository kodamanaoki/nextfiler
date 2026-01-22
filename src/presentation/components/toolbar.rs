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
        let drive_bar = match DriveBar::new(parent, id_drive_bar) {
            Ok(db) => Some(db),
            Err(_) => None,
        };

        let mut buttons = Vec::new();

        let items = [
            (w!("上へ"), ID_BTN_UP),
            (w!("コピー"), ID_BTN_COPY),
            (w!("移動"), ID_BTN_MOVE),
            (w!("削除"), ID_BTN_DELETE),
            (w!("名前変更"), ID_BTN_RENAME),
            (w!("新規フォルダ"), ID_BTN_MKDIR),
        ];

        for (text, id) in items {
            unsafe {
                let handle = CreateWindowExW(
                    windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    text,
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

        // Resize DriveBar
        if let Some(db) = &self.drive_bar {
            let db_width = 80;
            // ComboBox height needs to include dropdown list
            db.resize(current_x, y, db_width, height * 8);
            current_x += db_width + 10;
        }

        // Layout buttons horizontally starting from current_x, y
        let btn_width = 80;
        let btn_height = height;
        let margin = 2;

        for (hwnd, _) in &self.buttons {
            unsafe {
                let _ = SetWindowPos(
                    *hwnd,
                    HWND(0),
                    current_x,
                    y,
                    btn_width,
                    btn_height,
                    SWP_NOZORDER,
                );
            }
            current_x += btn_width + margin;
        }
    }

    #[allow(dead_code)]
    pub fn get_total_width(&self) -> i32 {
        let mut width = 0;
        if self.drive_bar.is_some() {
            width += 80 + 10;
        }
        let btn_width = 80;
        let margin = 2;
        width += (btn_width + margin) * self.buttons.len() as i32;
        width
    }
}
