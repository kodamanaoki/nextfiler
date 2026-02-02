use crate::presentation::components::drive_bar::DriveBar;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_PUSHBUTTON, CreateWindowExW, HMENU, SWP_NOZORDER, SendMessageW, SetWindowPos, WM_SETFONT,
    WS_CHILD, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::w;

pub const ID_BTN_COPY: i32 = 1001;
pub const ID_BTN_MOVE: i32 = 1002;
pub const ID_BTN_DELETE: i32 = 1003;
pub const ID_BTN_RENAME: i32 = 1004;
pub const ID_BTN_MKDIR: i32 = 1005;
pub const ID_BTN_UP: i32 = 1006;

pub struct Toolbar {
    buttons: Vec<(HWND, i32)>,
    drive_bar: Option<DriveBar>,
}

impl Toolbar {
    pub fn new(parent: HWND, drive_bar_id: i32) -> Result<Self, windows::core::Error> {
        let mut buttons = Vec::new();

        let items = [
            (crate::fl!("toolbar-copy"), ID_BTN_COPY),
            (crate::fl!("toolbar-move"), ID_BTN_MOVE),
            (crate::fl!("toolbar-delete"), ID_BTN_DELETE),
            (crate::fl!("toolbar-rename"), ID_BTN_RENAME),
            (crate::fl!("toolbar-mkdir"), ID_BTN_MKDIR),
            (crate::fl!("toolbar-up"), ID_BTN_UP),
        ];

        for (text_str, id) in items {
            let text_wide = windows::core::HSTRING::from(&text_str);
            unsafe {
                if let Ok(handle) = CreateWindowExW(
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
                    Some(parent),
                    Some(HMENU(id as isize as *mut _)),
                    None,
                    None,
                ) {
                    buttons.push((handle, id));
                }
            }
        }

        let drive_bar = DriveBar::new(parent, drive_bar_id).ok();

        Ok(Self { buttons, drive_bar })
    }

    pub fn get_drive_bar(&self) -> Option<&DriveBar> {
        self.drive_bar.as_ref()
    }

    pub fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        let button_count = self.buttons.len() as i32;
        if button_count == 0 {
            return;
        }

        let gap = 4;

        // Use 1/3 for drive bar, 2/3 for buttons
        let drive_bar_width = width / 3;
        let buttons_area_width = width - drive_bar_width;

        // Calculate available width for buttons after subtracting gaps
        // Gap structure: [DriveBar] [GAP] [Btn1] [GAP] [Btn2] ...
        // So we need 'button_count' gaps in the buttons area
        let total_gap_width = gap * button_count;
        let available_width_for_buttons = buttons_area_width - total_gap_width;

        let btn_w = if button_count > 0 && available_width_for_buttons > 0 {
            available_width_for_buttons / button_count
        } else {
            0
        };

        // 1. Position DriveBar at the left
        if let Some(db) = &self.drive_bar {
            db.resize(x, y, drive_bar_width, height * 10);
        }

        // 2. Position Buttons after DriveBar
        // Start after DriveBar + Gap
        let mut current_x = x + drive_bar_width + gap;

        for (handle, _id) in &self.buttons {
            unsafe {
                let _ = SetWindowPos(*handle, None, current_x, y, btn_w, height, SWP_NOZORDER);
            }
            current_x += btn_w + gap;
        }
    }

    pub fn set_font(&self, h_font: windows::Win32::Graphics::Gdi::HFONT) {
        let w_font = WPARAM(h_font.0 as usize);
        for (handle, _id) in &self.buttons {
            unsafe {
                let _ = SendMessageW(*handle, WM_SETFONT, Some(w_font), Some(LPARAM(1)));
            }
        }
        if let Some(db) = &self.drive_bar {
            db.set_font(h_font);
        }
    }
}
