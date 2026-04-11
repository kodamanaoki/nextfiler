use windows::Win32::Foundation::HMODULE;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, HMENU, SendMessageW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_CHILD, WS_GROUP,
    WS_TABSTOP, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use super::layout::scale_to_dpi as s;

pub const ID_RADIO_THEME_SYSTEM: i32 = 500;
pub const ID_RADIO_THEME_LIGHT: i32 = 501;
pub const ID_RADIO_THEME_DARK: i32 = 502;

const BS_AUTORADIOBUTTON: u32 = 0x0009;
const BM_SETCHECK: u32 = 0x00F1;
pub const BM_GETCHECK: u32 = 0x00F0;
pub const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// テーマパネルのコントロールを生成する。(hwnd_system, hwnd_light, hwnd_dark) を返す。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    instance: HMODULE,
    config: &Config,
) -> anyhow::Result<(HWND, HWND, HWND)> {
    let theme_config = config.theme.clone().unwrap_or_default();

    let label_text: Vec<u16> = crate::fl!("settings-theme-label")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("STATIC"),
            PCWSTR(label_text.as_ptr()),
            WS_CHILD | WS_VISIBLE,
            s(16, dpi),
            s(16, dpi),
            s(120, dpi),
            s(20, dpi),
            Some(parent),
            None,
            Some(instance.into()),
            None,
        )
        .map_err(|e| {
            anyhow::anyhow!(crate::fl!(
                "error-create-window-failed",
                message = e.to_string()
            ))
        })?;
    }

    let radio_system_text: Vec<u16> = crate::fl!("settings-theme-system")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let hwnd_system = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("BUTTON"),
            PCWSTR(radio_system_text.as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_GROUP | WS_TABSTOP | WINDOW_STYLE(BS_AUTORADIOBUTTON),
            s(16, dpi),
            s(44, dpi),
            s(160, dpi),
            s(24, dpi),
            Some(parent),
            Some(HMENU(ID_RADIO_THEME_SYSTEM as isize as *mut _)),
            Some(instance.into()),
            None,
        )
        .map_err(|e| {
            anyhow::anyhow!(crate::fl!(
                "error-create-window-failed",
                message = e.to_string()
            ))
        })?
    };

    let radio_light_text: Vec<u16> = crate::fl!("settings-theme-light")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let hwnd_light = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("BUTTON"),
            PCWSTR(radio_light_text.as_ptr()),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON),
            s(16, dpi),
            s(72, dpi),
            s(160, dpi),
            s(24, dpi),
            Some(parent),
            Some(HMENU(ID_RADIO_THEME_LIGHT as isize as *mut _)),
            Some(instance.into()),
            None,
        )
        .map_err(|e| {
            anyhow::anyhow!(crate::fl!(
                "error-create-window-failed",
                message = e.to_string()
            ))
        })?
    };

    let radio_dark_text: Vec<u16> = crate::fl!("settings-theme-dark")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let hwnd_dark = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("BUTTON"),
            PCWSTR(radio_dark_text.as_ptr()),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON),
            s(16, dpi),
            s(100, dpi),
            s(160, dpi),
            s(24, dpi),
            Some(parent),
            Some(HMENU(ID_RADIO_THEME_DARK as isize as *mut _)),
            Some(instance.into()),
            None,
        )
        .map_err(|e| {
            anyhow::anyhow!(crate::fl!(
                "error-create-window-failed",
                message = e.to_string()
            ))
        })?
    };

    unsafe {
        let (sys_chk, light_chk, dark_chk) = match theme_config.mode.as_str() {
            "light" => (BST_UNCHECKED, BST_CHECKED, BST_UNCHECKED),
            "dark" => (BST_UNCHECKED, BST_UNCHECKED, BST_CHECKED),
            _ => (BST_CHECKED, BST_UNCHECKED, BST_UNCHECKED),
        };
        SendMessageW(
            hwnd_system,
            BM_SETCHECK,
            Some(WPARAM(sys_chk)),
            Some(LPARAM(0)),
        );
        SendMessageW(
            hwnd_light,
            BM_SETCHECK,
            Some(WPARAM(light_chk)),
            Some(LPARAM(0)),
        );
        SendMessageW(
            hwnd_dark,
            BM_SETCHECK,
            Some(WPARAM(dark_chk)),
            Some(LPARAM(0)),
        );
    }

    DialogHelper::apply_font_to_controls(
        parent,
        &[
            ID_RADIO_THEME_SYSTEM,
            ID_RADIO_THEME_LIGHT,
            ID_RADIO_THEME_DARK,
        ],
        h_font,
    );

    Ok((hwnd_system, hwnd_light, hwnd_dark))
}

/// DPI 変更時にコントロールを再配置する
pub fn reposition(hwnd_system: HWND, hwnd_light: HWND, hwnd_dark: HWND, dpi: u32) {
    use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
    unsafe {
        let _ = SetWindowPos(
            hwnd_system,
            None,
            s(16, dpi),
            s(44, dpi),
            s(160, dpi),
            s(24, dpi),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let _ = SetWindowPos(
            hwnd_light,
            None,
            s(16, dpi),
            s(72, dpi),
            s(160, dpi),
            s(24, dpi),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let _ = SetWindowPos(
            hwnd_dark,
            None,
            s(16, dpi),
            s(100, dpi),
            s(160, dpi),
            s(24, dpi),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// ラジオボタンの選択値からテーマモード文字列を読み取る
pub fn read_theme_mode(hwnd_light: HWND, hwnd_dark: HWND) -> String {
    use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
    let light = unsafe {
        SendMessageW(hwnd_light, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize
    };
    let dark = unsafe {
        SendMessageW(hwnd_dark, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize
    };
    if dark == BST_CHECKED {
        "dark".to_string()
    } else if light == BST_CHECKED {
        "light".to_string()
    } else {
        "system".to_string()
    }
}
