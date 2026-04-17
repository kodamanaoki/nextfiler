use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageW, WINDOW_STYLE, WS_CHILD, WS_GROUP, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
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
    config: &Config,
) -> anyhow::Result<(HWND, HWND, HWND)> {
    let theme_config = config.theme.clone().unwrap_or_default();

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-theme-label"))
        .rect(16, 16, 120, 20)
        .build()?;

    let hwnd_system = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-theme-system"))
        .style(WS_CHILD | WS_VISIBLE | WS_GROUP | WS_TABSTOP | WINDOW_STYLE(BS_AUTORADIOBUTTON))
        .rect(16, 44, 160, 24)
        .id(ID_RADIO_THEME_SYSTEM)
        .build()?;

    let hwnd_light = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-theme-light"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON))
        .rect(16, 72, 160, 24)
        .id(ID_RADIO_THEME_LIGHT)
        .build()?;

    let hwnd_dark = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-theme-dark"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON))
        .rect(16, 100, 160, 24)
        .id(ID_RADIO_THEME_DARK)
        .build()?;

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
