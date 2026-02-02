use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    CreateFontIndirectW, GetDC, GetDeviceCaps, LOGPIXELSY, ReleaseDC,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS, SystemParametersInfoW,
};
use windows::core::{PCWSTR, w};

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
}

impl Theme {
    pub fn new(config: &Option<crate::domain::config::ThemeConfig>) -> Self {
        if let Some(c) = config {
            Self {
                mode: ThemeMode::from(c.mode.as_str()),
                font_family: c.font_family.clone(),
                font_size: c.font_size,
            }
        } else {
            Self {
                mode: ThemeMode::System,
                font_family: None,
                font_size: None,
            }
        }
    }

    /// 設定に基づいたフォントを作成する
    pub fn create_font(
        &self,
    ) -> Result<windows::Win32::Graphics::Gdi::HFONT, windows::core::Error> {
        use windows::Win32::Graphics::Gdi::{CreateFontW, FW_NORMAL};

        let family = self.font_family.as_deref().unwrap_or("Segoe UI");
        let wide_family: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();

        // 9pt (default) -> height = -pt * dpi / 72.
        // 簡易的に -12 (approx 9pt at 96dpi) か、指定サイズを使用。
        let size = self.font_size.unwrap_or(9);

        // DPIを取得して計算
        let dpi = unsafe {
            let dc = GetDC(None);
            let dpi = GetDeviceCaps(Some(dc), LOGPIXELSY);
            ReleaseDC(None, dc);
            dpi
        };

        let height = -((size * dpi) / 72);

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
            let logfont = &ncm.lfMenuFont;

            Ok(CreateFontIndirectW(logfont))
        }
    }

    /// 外観モードを適用する (Explorer style)
    pub fn apply_theme_to_listview(&self, hwnd: HWND) {
        let mode = self.get_current_mode();
        let sub_factory = match mode {
            ThemeMode::Dark => w!("DarkMode_Explorer"),
            _ => w!("Explorer"),
        };

        unsafe {
            let _ = windows::Win32::UI::Controls::SetWindowTheme(hwnd, sub_factory, PCWSTR::null());
        }
    }

    pub fn apply_dark_mode_to_window(&self, hwnd: HWND) {
        let mode = self.get_current_mode();
        if mode == ThemeMode::Dark {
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
