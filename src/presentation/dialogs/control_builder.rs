use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, HMENU, WINDOW_EX_STYLE, WINDOW_STYLE, WS_CHILD, WS_VISIBLE,
};
use windows::core::PCWSTR;

use super::dialog_helper::scale_to_dpi;

/// DPI スケーリングを自動適用する Win32 コントロール生成ビルダー。
///
/// 座標・サイズは 96 DPI 基準の値を `rect()` で渡す（`build()` 内で自動スケール）。
/// すでにスケール済みの値は `rect_raw()` で渡す。
pub struct ControlBuilder {
    parent: HWND,
    dpi: u32,
    ex_style: WINDOW_EX_STYLE,
    class_name: PCWSTR,
    text_wide: Vec<u16>,
    style: WINDOW_STYLE,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    scale: bool,
    id: Option<i32>,
}

impl ControlBuilder {
    pub fn new(parent: HWND, dpi: u32) -> Self {
        Self {
            parent,
            dpi,
            ex_style: WINDOW_EX_STYLE::default(),
            class_name: windows::core::w!("STATIC"),
            text_wide: vec![0u16],
            style: WS_CHILD | WS_VISIBLE,
            x: 0,
            y: 0,
            w: 0,
            h: 0,
            scale: true,
            id: None,
        }
    }

    pub fn class(mut self, class: PCWSTR) -> Self {
        self.class_name = class;
        self
    }

    pub fn text(mut self, text: &str) -> Self {
        self.text_wide = text.encode_utf16().chain(std::iter::once(0)).collect();
        self
    }

    pub fn style(mut self, style: WINDOW_STYLE) -> Self {
        self.style = style;
        self
    }

    pub fn ex_style(mut self, ex_style: WINDOW_EX_STYLE) -> Self {
        self.ex_style = ex_style;
        self
    }

    /// 96 DPI 基準の座標・サイズを指定する（`build()` 内で DPI スケールを適用）
    pub fn rect(mut self, x: i32, y: i32, w: i32, h: i32) -> Self {
        self.x = x;
        self.y = y;
        self.w = w;
        self.h = h;
        self.scale = true;
        self
    }

    /// すでにスケール済みの座標・サイズを指定する（DPI スケールを適用しない）
    pub fn rect_raw(mut self, x: i32, y: i32, w: i32, h: i32) -> Self {
        self.x = x;
        self.y = y;
        self.w = w;
        self.h = h;
        self.scale = false;
        self
    }

    pub fn id(mut self, id: i32) -> Self {
        self.id = Some(id);
        self
    }

    pub fn build(self) -> anyhow::Result<HWND> {
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;

        let (x, y, w, h) = if self.scale {
            let s = |v| scale_to_dpi(v, self.dpi);
            (s(self.x), s(self.y), s(self.w), s(self.h))
        } else {
            (self.x, self.y, self.w, self.h)
        };

        let id_hmenu = self.id.map(|id| HMENU(id as isize as *mut _));

        unsafe {
            let instance = GetModuleHandleW(None).map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-get-module-handle-failed",
                    message = e.to_string()
                ))
            })?;

            CreateWindowExW(
                self.ex_style,
                self.class_name,
                PCWSTR(self.text_wide.as_ptr()),
                self.style,
                x,
                y,
                w,
                h,
                Some(self.parent),
                id_hmenu,
                Some(instance.into()),
                None,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-create-window-failed",
                    message = e.to_string()
                ))
            })
        }
    }
}
