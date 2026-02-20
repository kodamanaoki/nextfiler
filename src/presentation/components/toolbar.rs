use crate::presentation::components::drive_bar::DriveBar;
use crate::presentation::components::specs::DriveBarOperation;
use crate::presentation::image_loader::ImageLoader;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_SETIMAGE, BS_ICON, BS_PUSHBUTTON, CreateWindowExW, HICON, HMENU, IMAGE_ICON, SWP_NOZORDER,
    SendMessageW, SetWindowPos, WINDOW_STYLE, WS_CHILD, WS_TABSTOP, WS_VISIBLE,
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
    icons: Vec<HICON>,
    drive_bar: Option<DriveBar>,
}

impl Toolbar {
    pub fn new(parent: HWND, drive_bar_id: i32) -> Result<Self, windows::core::Error> {
        let mut buttons = Vec::new();
        let mut icons = Vec::new();

        let items = [
            (101, ID_BTN_COPY),
            (102, ID_BTN_MOVE),
            (103, ID_BTN_DELETE),
            (104, ID_BTN_RENAME),
            (105, ID_BTN_MKDIR),
            (106, ID_BTN_UP),
        ];

        for (res_id, id) in items {
            unsafe {
                // Constants are primitives in this version
                if let Ok(handle) = CreateWindowExW(
                    Default::default(),
                    w!("BUTTON"),
                    None,
                    WS_CHILD
                        | WS_VISIBLE
                        | WS_TABSTOP
                        | WINDOW_STYLE((BS_PUSHBUTTON | BS_ICON) as u32),
                    0,
                    0,
                    0,
                    0,
                    Some(parent),
                    Some(HMENU(id as isize as *mut _)),
                    None,
                    None,
                ) && let Ok(h_icon) = ImageLoader::load_svg_as_hicon(res_id as u16, 24, 24)
                {
                    SendMessageW(
                        handle,
                        BM_SETIMAGE,
                        Some(WPARAM(IMAGE_ICON.0 as usize)),
                        Some(LPARAM(h_icon.0 as isize)),
                    );
                    icons.push(h_icon);
                    buttons.push((handle, id));
                }
            }
        }

        let drive_bar = DriveBar::new(parent, drive_bar_id).ok();

        Ok(Self {
            buttons,
            icons,
            drive_bar,
        })
    }

    pub fn get_drive_bar(&self) -> Option<&DriveBar> {
        self.drive_bar.as_ref()
    }

    pub fn resize(&mut self, x: i32, y: i32, _width: i32, height: i32) {
        let button_count = self.buttons.len() as i32;
        if button_count == 0 {
            return;
        }

        let gap = 4;
        let btn_size = height.min(32);

        let drive_bar_width = 200;
        if let Some(db) = &self.drive_bar {
            db.resize(x, y, drive_bar_width, height * 10);
        }

        let mut current_x = x + drive_bar_width + gap;

        for (handle, _id) in &self.buttons {
            unsafe {
                let _ = SetWindowPos(
                    *handle,
                    None,
                    current_x,
                    y,
                    btn_size,
                    btn_size,
                    SWP_NOZORDER,
                );
            }
            current_x += btn_size + gap;
        }
    }

    pub fn set_font(&self, h_font: windows::Win32::Graphics::Gdi::HFONT) {
        if let Some(db) = &self.drive_bar {
            db.apply_font(h_font);
        }
    }
}

impl super::specs::ToolbarOperation for Toolbar {
    fn get_buttons(&self) -> &[(HWND, i32)] {
        &self.buttons
    }

    fn get_drive_bar(&self) -> Option<&dyn super::specs::DriveBarOperation> {
        self.drive_bar
            .as_ref()
            .map(|db| db as &dyn super::specs::DriveBarOperation)
    }

    fn resize(&mut self, x: i32, y: i32, width: i32, height: i32) {
        self.resize(x, y, width, height);
    }

    fn set_font(&self, font: windows::Win32::Graphics::Gdi::HFONT) {
        self.set_font(font);
    }
}

impl Drop for Toolbar {
    fn drop(&mut self) {
        for h_icon in &self.icons {
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::DestroyIcon;
                _ = DestroyIcon(*h_icon);
            }
        }
    }
}
