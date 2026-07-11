use crate::presentation::components::drive_bar::DriveBar;
use crate::presentation::components::specs::DriveBarOperation;
use crate::presentation::glyph_icon::{self, glyph};
use crate::presentation::theme::ColorTokens;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_SETIMAGE, BS_ICON, BS_PUSHBUTTON, CreateWindowExW, HICON, HMENU, IMAGE_ICON, SendMessageW,
    WINDOW_STYLE, WS_CHILD, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

pub const ID_BTN_COPY: i32 = 1001;
pub const ID_BTN_MOVE: i32 = 1002;
pub const ID_BTN_DELETE: i32 = 1003;
pub const ID_BTN_RENAME: i32 = 1004;
pub const ID_BTN_MKDIR: i32 = 1005;
pub const ID_BTN_UP: i32 = 1006;

/// ツールバー各ボタンに割り当てる Fluent グリフと窓 ID の対応。
const BUTTON_GLYPHS: [(u16, i32); 6] = [
    (glyph::COPY, ID_BTN_COPY),
    (glyph::MOVE, ID_BTN_MOVE),
    (glyph::DELETE, ID_BTN_DELETE),
    (glyph::RENAME, ID_BTN_RENAME),
    (glyph::NEW_FOLDER, ID_BTN_MKDIR),
    (glyph::UP, ID_BTN_UP),
];

pub struct Toolbar {
    buttons: Vec<(HWND, i32)>,
    icons: Vec<HICON>,
    drive_bar: Option<DriveBar>,
    dpi: u32,
    /// 現在のアイコン描画色（テーマの主要テキスト色）。
    color: COLORREF,
}

impl Toolbar {
    pub fn new(parent: HWND, drive_bar_id: i32) -> Result<Self, windows::core::Error> {
        let mut buttons = Vec::new();

        for (_glyph, id) in BUTTON_GLYPHS {
            unsafe {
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
                ) {
                    buttons.push((handle, id));
                }
            }
        }

        let drive_bar = DriveBar::new(parent, drive_bar_id).ok();

        let color = ColorTokens::default().text_primary;
        let mut slf = Self {
            buttons,
            icons: Vec::new(),
            drive_bar,
            dpi: 96,
            color,
        };

        // Initial icon load（テーマ確定後 apply_theme_all で正しい色に再描画される）
        slf.update_icons(96, color);

        Ok(slf)
    }

    /// 各ボタンのアイコンを Fluent グリフから再描画する。DPI とテーマ色の
    /// いずれが変わっても呼ぶ。
    pub fn update_icons(&mut self, dpi: u32, color: COLORREF) {
        self.dpi = dpi;
        self.color = color;
        // Destroy old icons
        for h_icon in self.icons.drain(..) {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(h_icon);
            }
        }

        let icon_size = (24.0 * dpi as f32 / 96.0).round() as i32;

        for (codepoint, id) in BUTTON_GLYPHS {
            if let Some(h_icon) = glyph_icon::render_hicon(codepoint, icon_size, color) {
                if let Some((handle, _)) = self.buttons.iter().find(|(_, btn_id)| *btn_id == id) {
                    unsafe {
                        SendMessageW(
                            *handle,
                            BM_SETIMAGE,
                            Some(WPARAM(IMAGE_ICON.0 as usize)),
                            Some(LPARAM(h_icon.0 as isize)),
                        );
                    }
                }
                self.icons.push(h_icon);
            }
        }
    }

    /// 各ボタンにダークモードのテーマを適用/解除する。ボタン面を暗くして、
    /// テーマ色（ダーク時は白基調）のアイコンを視認可能にする。
    pub fn apply_dark_mode(&self, is_dark: bool) {
        use windows::Win32::Graphics::Gdi::InvalidateRect;
        use windows::Win32::UI::Controls::SetWindowTheme;
        for (handle, _) in &self.buttons {
            crate::presentation::dark_mode::allow_dark_mode_for_window(*handle, is_dark);
            unsafe {
                let _ = SetWindowTheme(
                    *handle,
                    if is_dark {
                        w!("DarkMode_Explorer")
                    } else {
                        PCWSTR::null()
                    },
                    PCWSTR::null(),
                );
                let _ = InvalidateRect(Some(*handle), None, true);
            }
        }
    }

    pub fn get_drive_bar(&self) -> Option<&DriveBar> {
        self.drive_bar.as_ref()
    }

    pub fn resize(&mut self, x: i32, y: i32, _width: i32, height: i32) {
        let button_count = self.buttons.len() as i32;
        if button_count == 0 {
            return;
        }

        let gap = (4.0 * self.dpi as f32 / 96.0) as i32;
        // ボタンのサイズは、ツールバー領域（height）に収まる最大サイズとする
        let actual_btn_size = height;

        // 【修正】個別の中央計算を廃止し、引数の y をそのまま使用（上端揃え）
        let content_y = y;

        let drive_bar_width = (200.0 * self.dpi as f32 / 96.0) as i32;
        if let Some(db) = &self.drive_bar {
            // ドロップダウンの高さもボタン（ツールバー全高）に合わせる
            let db_item_height = actual_btn_size;
            db.set_item_height(-1, db_item_height);

            // 【微調整】ドロップダウンをボタン群に対して視覚的に中央揃え（擬似的）に見せるため、4px 下にオフセット
            let db_offset_y = content_y + (4.0 * self.dpi as f32 / 96.0) as i32;

            // DriveBar uses CBS_DROPDOWNLIST, so height includes dropdown.
            let dropdown_height = (200.0 * self.dpi as f32 / 96.0) as i32;
            db.resize(x, db_offset_y, drive_bar_width, dropdown_height);
        }

        let mut current_x = x + drive_bar_width + gap;

        for (handle, _id) in &self.buttons {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                    *handle,
                    None,
                    current_x,
                    content_y,
                    actual_btn_size,
                    actual_btn_size,
                    windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
                );
            }
            current_x += actual_btn_size + gap;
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

    fn update_icons(&mut self, dpi: u32, color: COLORREF) {
        self.update_icons(dpi, color);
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
