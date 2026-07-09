pub mod color_tokens;

pub use color_tokens::{AccentColors, ColorTokens};

use windows::Win32::Foundation::{COLORREF, HWND};
use windows::Win32::Graphics::Gdi::CreateFontIndirectW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS, SystemParametersInfoW,
};
use windows::core::{PCWSTR, w};

/// タブバー描画用カラーセット
#[derive(Debug, Clone, Copy)]
pub struct TabColors {
    /// 選択中タブの背景色
    pub tab_selected_bg: COLORREF,
    /// 非選択タブの背景色
    pub tab_normal_bg: COLORREF,
    /// ホバー中タブの背景色
    pub tab_hover_bg: COLORREF,
    /// タブテキスト色
    pub tab_text_color: COLORREF,
    /// クローズボタン通常色
    pub tab_close_normal_color: COLORREF,
    /// クローズボタンホバー色
    pub tab_close_hover_color: COLORREF,
    /// 非選択タブの下辺区切り線色
    pub tab_separator_color: COLORREF,
}

impl Default for TabColors {
    fn default() -> Self {
        Self::from_tokens(&ColorTokens::default())
    }
}

impl TabColors {
    /// カラートークンからタブ配色を導出する。
    pub fn from_tokens(tokens: &ColorTokens) -> Self {
        Self {
            tab_selected_bg: tokens.layer_fill_default,
            tab_normal_bg: tokens.solid_background_base,
            tab_hover_bg: tokens.subtle_fill_secondary,
            tab_text_color: tokens.text_primary,
            tab_close_normal_color: tokens.text_secondary,
            tab_close_hover_color: tokens.system_fill_critical,
            tab_separator_color: tokens.divider_stroke_default,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    System,
    Light,
    Dark,
}

impl From<&str> for ThemeMode {
    fn from(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "light" => ThemeMode::Light,
            "dark" => ThemeMode::Dark,
            _ => ThemeMode::System,
        }
    }
}

pub struct Theme {
    pub mode: ThemeMode,
    pub font_family: Option<String>,
    pub font_size: Option<i32>,
    pub dpi: u32,
    /// 現在のモードとシステムアクセントから組み立てた配色トークン。
    /// システム設定の変更（ダーク/ライト・アクセント）は `WM_SETTINGCHANGE "ImmersiveColorSet"`
    /// を受けた [`refresh_colors`](Self::refresh_colors) で反映する。
    colors: ColorTokens,
}

impl Theme {
    pub fn new(config: &Option<crate::domain::config::ThemeConfig>) -> Self {
        let mut theme = if let Some(c) = config {
            Self {
                mode: ThemeMode::from(c.mode.as_str()),
                font_family: c.font_family.clone(),
                font_size: c.font_size,
                dpi: 96, // Default DPI
                colors: ColorTokens::default(),
            }
        } else {
            Self {
                mode: ThemeMode::System,
                font_family: None,
                font_size: None,
                dpi: 96,
                colors: ColorTokens::default(),
            }
        };
        theme.refresh_colors();
        theme
    }

    /// 現在のモードとシステムアクセントからカラートークンを組み立て直す。
    pub fn refresh_colors(&mut self) {
        let is_dark = self.get_current_mode() == ThemeMode::Dark;
        self.colors = ColorTokens::new(is_dark, color_tokens::system_accent());
    }

    /// 現在の配色トークン。アプリ内の描画色はすべてここから導出する。
    pub fn colors(&self) -> &ColorTokens {
        &self.colors
    }

    /// スケーリングされた値を計算する
    pub fn scale(&self, value: i32) -> i32 {
        (value * self.dpi as i32) / 96
    }

    /// 設定に基づいたフォントを作成する
    pub fn create_font(
        &self,
    ) -> Result<windows::Win32::Graphics::Gdi::HFONT, windows::core::Error> {
        use windows::Win32::Graphics::Gdi::{CreateFontW, FW_NORMAL};

        let family = self.font_family.as_deref().unwrap_or("Segoe UI");
        let wide_family: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();

        // 11pt (default) -> height = -pt * dpi / 72.
        let size = self.font_size.unwrap_or(11);

        let height = -((size * self.dpi as i32) / 72);

        unsafe {
            Ok(CreateFontW(
                height,
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                windows::Win32::Graphics::Gdi::FONT_CHARSET(0),
                windows::Win32::Graphics::Gdi::FONT_OUTPUT_PRECISION(0),
                windows::Win32::Graphics::Gdi::FONT_CLIP_PRECISION(0),
                windows::Win32::Graphics::Gdi::FONT_QUALITY(1), // DEFAULT_QUALITY
                0,                                              // Default pitch and family
                PCWSTR(wide_family.as_ptr()),
            ))
        }
    }

    /// システムのメニューフォントを作成する (AddressBar, Toolbar等用)
    pub fn create_system_menu_font(
        &self,
    ) -> Result<windows::Win32::Graphics::Gdi::HFONT, windows::core::Error> {
        unsafe {
            let mut ncm = NONCLIENTMETRICSW {
                cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
                ..Default::default()
            };

            SystemParametersInfoW(
                SPI_GETNONCLIENTMETRICS,
                ncm.cbSize,
                Some(&mut ncm as *mut _ as *mut std::ffi::c_void),
                windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )?;

            // lfMenuFont を使用
            let mut logfont = ncm.lfMenuFont;

            // SystemParametersInfo returns metrics for 96 DPI usually.
            // We need to rescale the height manually based on the theme's current DPI.
            logfont.lfHeight = (logfont.lfHeight * self.dpi as i32) / 96;

            // Cap the height to avoid overflow in small bars (around 11pt equivalent)
            let max_scaled_height = -((11 * self.dpi as i32) / 72);
            if logfont.lfHeight < max_scaled_height {
                logfont.lfHeight = max_scaled_height;
            }

            Ok(CreateFontIndirectW(&logfont))
        }
    }

    /// 現在のテーマモードに応じたタブカラーを返す
    pub fn tab_colors(&self) -> TabColors {
        TabColors::from_tokens(&self.colors)
    }

    pub fn apply_dark_mode_to_window(&self, hwnd: HWND) {
        let mode = self.get_current_mode();
        let is_dark = mode == ThemeMode::Dark;
        crate::presentation::dark_mode::allow_dark_mode_for_window(hwnd, is_dark);
        if is_dark {
            unsafe {
                let _ = windows::Win32::UI::Controls::SetWindowTheme(
                    hwnd,
                    w!("DarkMode_ItemsView"),
                    PCWSTR::null(),
                );
            }
        } else {
            unsafe {
                let _ = windows::Win32::UI::Controls::SetWindowTheme(
                    hwnd,
                    PCWSTR::null(),
                    PCWSTR::null(),
                );
            }
        }
    }

    /// メインウィンドウのタイトルバーにダークモードを適用する（DWM 属性）
    pub fn apply_dark_titlebar(&self, hwnd: HWND) {
        let is_dark = self.get_current_mode() == ThemeMode::Dark;
        let value: u32 = if is_dark { 1 } else { 0 };
        unsafe {
            let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
                hwnd,
                windows::Win32::Graphics::Dwm::DWMWA_USE_IMMERSIVE_DARK_MODE,
                &value as *const u32 as *const std::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
        }
    }

    pub fn get_current_mode(&self) -> ThemeMode {
        match self.mode {
            ThemeMode::System => {
                if is_system_dark_mode() {
                    ThemeMode::Dark
                } else {
                    ThemeMode::Light
                }
            }
            m => m,
        }
    }
}

/// システムがダークモードかどうかを判定する
pub fn is_system_dark_mode() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        let subkey = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");

        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey, Some(0), KEY_READ, &mut hkey).is_ok() {
            let mut value_type = 0u32;
            let mut data = 0u32;
            let mut data_size = std::mem::size_of::<u32>() as u32;

            let res = RegQueryValueExW(
                hkey,
                w!("AppsUseLightTheme"),
                None,
                Some(&mut value_type as *mut u32 as *mut REG_VALUE_TYPE),
                Some(&mut data as *mut u32 as *mut u8),
                Some(&mut data_size),
            );

            let _ = RegCloseKey(hkey);

            if res.is_ok() {
                return data == 0;
            }
        }
    }
    false
}
