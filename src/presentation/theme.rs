use windows::Win32::Foundation::HWND;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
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
        let height = -((size * 96) / 72); // 簡易計算。実際は GetDeviceCaps で DPI 取得すべき。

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
                0,
                0,
                0,
                0,
                0,
                PCWSTR(wide_family.as_ptr()),
            ))
        }
    }

    /// ウィンドウにテーマを適用する
    pub fn apply_dark_mode_to_window(&self, hwnd: HWND) {
        // ItemsViewテーマを適用（ライト/ダーク両対応）
        unsafe {
            let _ = windows::Win32::UI::Controls::SetWindowTheme(
                hwnd,
                w!("ItemsView"),
                windows::core::PCWSTR::null(),
            );
        }

        // DWM Immersive Dark Mode (タイトルバー対応)
        let is_dark = self.should_use_dark_mode();
        unsafe {
            use windows::Win32::Graphics::Dwm::{
                DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
            };
            let use_dark_mode = if is_dark { 1i32 } else { 0i32 };
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &use_dark_mode as *const i32 as *const _,
                std::mem::size_of::<i32>() as u32,
            );
        }
    }

    pub fn should_use_dark_mode(&self) -> bool {
        match self.mode {
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
            ThemeMode::System => is_system_dark_mode(),
        }
    }

    /// ListViewにテーマを適用（ヘッダー含む）
    pub fn apply_theme_to_listview(&self, hwnd: HWND) {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::Controls::{LVM_GETHEADER, SetWindowTheme};
        use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

        // ListViewボディにItemsViewテーマを適用
        unsafe {
            let _ = SetWindowTheme(hwnd, w!("ItemsView"), PCWSTR::null());
        }

        // ヘッダーコントロールにもItemsViewテーマを適用
        unsafe {
            let header = SendMessageW(hwnd, LVM_GETHEADER, WPARAM(0), LPARAM(0));
            if header.0 != 0 {
                let header_hwnd = HWND(header.0 as isize);
                let _ = SetWindowTheme(header_hwnd, w!("ItemsView"), PCWSTR::null());
            }
        }
    }
}

/// システムがダークモードかどうかを判定する
pub fn is_system_dark_mode() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        let subkey = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");

        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey, 0, KEY_READ, &mut hkey).is_ok() {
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
