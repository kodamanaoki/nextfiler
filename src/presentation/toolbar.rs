use windows::core::w;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, SetWindowPos, WS_CHILD, WS_VISIBLE, WS_TABSTOP, BS_PUSHBUTTON,
    SWP_NOZORDER, HMENU,
};

// Toolbar Button IDs
pub const ID_BTN_UP: i32 = 201;
pub const ID_BTN_COPY: i32 = 202;
pub const ID_BTN_MOVE: i32 = 203;
pub const ID_BTN_DELETE: i32 = 204;
pub const ID_BTN_RENAME: i32 = 205;
pub const ID_BTN_MKDIR: i32 = 206;

pub struct Toolbar {
    buttons: Vec<(HWND, i32)>, // Handle, ID
}

impl Toolbar {
    pub fn new(parent: HWND) -> Result<Self, windows::core::Error> {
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
                        (WS_CHILD | WS_VISIBLE | WS_TABSTOP).0 | BS_PUSHBUTTON as u32
                    ),
                    0, 0, 0, 0, // Will be resized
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

        Ok(Self { buttons })
    }

    pub fn resize(&self, x: i32, y: i32, _width: i32, height: i32) {
        // Layout buttons horizontally starting from x, y
        let btn_width = 80;
        let btn_height = height;
        let margin = 2;
        
        let mut current_x = x;

        for (hwnd, _) in &self.buttons {
            unsafe {
                let _ = SetWindowPos(
                    *hwnd,
                    HWND(0),
                    current_x, y,
                    btn_width, btn_height,
                    SWP_NOZORDER
                );
            }
            current_x += btn_width + margin;
        }
    }

    #[allow(dead_code)]
    pub fn get_total_width(&self) -> i32 {
        let btn_width = 80;
        let margin = 2;
        (btn_width + margin) * self.buttons.len() as i32
    }
}
