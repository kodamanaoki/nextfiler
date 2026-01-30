use windows::Win32::Foundation::HWND;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
};
use windows::core::w;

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
}

impl Theme {
    pub fn new(mode_str: &str) -> Self {
        Self {
            mode: ThemeMode::from(mode_str),
        }
    }

    /// ウィンドウにダークモード属性を適用する (Windows 10 1809+)
    pub fn apply_dark_mode_to_window(&self, hwnd: HWND) {
        if self.should_use_dark_mode() {
            unsafe {
                let _ = windows::Win32::UI::Controls::SetWindowTheme(
                    hwnd,
                    w!("DarkMode_Explorer"),
                    windows::core::PCWSTR::null(),
                );
            }
        }
    }

    pub fn should_use_dark_mode(&self) -> bool {
        match self.mode {
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
            ThemeMode::System => is_system_dark_mode(),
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
