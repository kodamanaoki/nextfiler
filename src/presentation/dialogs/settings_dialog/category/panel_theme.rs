use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageW, WINDOW_STYLE, WS_CHILD, WS_GROUP, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

pub const ID_RADIO_THEME_SYSTEM: i32 = 500;
pub const ID_RADIO_THEME_LIGHT: i32 = 501;
pub const ID_RADIO_THEME_DARK: i32 = 502;

const BS_AUTORADIOBUTTON: u32 = 0x0009;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

const THEME_IDS: [i32; 3] = [
    ID_RADIO_THEME_SYSTEM,
    ID_RADIO_THEME_LIGHT,
    ID_RADIO_THEME_DARK,
];

/// テーマカテゴリのパネル。テーマモード（system/light/dark）のラジオボタンを保持する。
///
/// テーマモードは `config.theme.mode` に、フォント設定（`font_family`/`font_size`）は
/// `FontPanel` に分かれるが、いずれも `config.theme` を clone→変更→格納する。
/// パネルは index 順（テーマ=4 → フォント=5）に `write_to_config` されるため、
/// 双方の書き込みが互いを破壊しない。
pub struct ThemePanel {
    container: HWND,
    system: HWND,
    light: HWND,
    dark: HWND,
}

/// テーマパネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let theme_config = config.theme.clone().unwrap_or_default();

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-theme-label"))
        .rect(16, 16, 120, 20)
        .build()?;

    let system = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-theme-system"))
        .style(WS_CHILD | WS_VISIBLE | WS_GROUP | WS_TABSTOP | WINDOW_STYLE(BS_AUTORADIOBUTTON))
        .rect(16, 44, 160, 24)
        .id(ID_RADIO_THEME_SYSTEM)
        .build()?;

    let light = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-theme-light"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON))
        .rect(16, 72, 160, 24)
        .id(ID_RADIO_THEME_LIGHT)
        .build()?;

    let dark = ControlBuilder::new(parent, dpi)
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
        SendMessageW(system, BM_SETCHECK, Some(WPARAM(sys_chk)), Some(LPARAM(0)));
        SendMessageW(light, BM_SETCHECK, Some(WPARAM(light_chk)), Some(LPARAM(0)));
        SendMessageW(dark, BM_SETCHECK, Some(WPARAM(dark_chk)), Some(LPARAM(0)));
    }

    DialogHelper::apply_font_to_controls(parent, &THEME_IDS, h_font);

    Ok(Box::new(ThemePanel {
        container: parent,
        system,
        light,
        dark,
    }))
}

impl SettingsPanel for ThemePanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        let is_checked = |hwnd: HWND| -> bool {
            let r = unsafe {
                SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize
            };
            r == BST_CHECKED
        };
        let mode = if is_checked(self.dark) {
            "dark"
        } else if is_checked(self.light) {
            "light"
        } else {
            "system"
        };
        let mut theme = config.theme.clone().unwrap_or_default();
        theme.mode = mode.to_string();
        config.theme = Some(theme);
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
        unsafe {
            for (hwnd, y) in [(self.system, 44), (self.light, 72), (self.dark, 100)] {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    s(16, dpi),
                    s(y, dpi),
                    s(160, dpi),
                    s(24, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &THEME_IDS, font);
    }
}
