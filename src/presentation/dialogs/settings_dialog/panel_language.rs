use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use super::layout::scale_to_dpi as s;

pub const ID_LANG_LABEL: i32 = 301;
pub const ID_LANG_COMBO: i32 = 300;

const CBS_DROPDOWNLIST: u32 = 0x0003;
const CB_ADDSTRING: u32 = 0x0143;
const CB_SETCURSEL: u32 = 0x014E;
pub const CB_GETCURSEL: u32 = 0x0147;

/// 言語パネルのコントロールを生成する。コンボボックスの HWND を返す。
pub fn create(parent: HWND, h_font: HFONT, dpi: u32, config: &Config) -> anyhow::Result<HWND> {
    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-language-label"))
        .rect(16, 16, 80, 20)
        .id(ID_LANG_LABEL)
        .build()?;

    let hwnd_combo = ControlBuilder::new(parent, dpi)
        .class(w!("COMBOBOX"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(CBS_DROPDOWNLIST))
        .rect(16, 40, 200, 200)
        .id(ID_LANG_COMBO)
        .build()?;

    let ja_text: Vec<u16> = crate::fl!("settings-language-japanese")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let en_text: Vec<u16> = crate::fl!("settings-language-english")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        SendMessageW(
            hwnd_combo,
            CB_ADDSTRING,
            Some(WPARAM(0)),
            Some(LPARAM(ja_text.as_ptr() as isize)),
        );
        SendMessageW(
            hwnd_combo,
            CB_ADDSTRING,
            Some(WPARAM(0)),
            Some(LPARAM(en_text.as_ptr() as isize)),
        );
        let effective = config
            .language
            .clone()
            .or_else(|| crate::infrastructure::i18n::current_language_code())
            .unwrap_or_else(|| "en".to_string());
        let sel = if effective == "ja" { 0usize } else { 1usize };
        SendMessageW(hwnd_combo, CB_SETCURSEL, Some(WPARAM(sel)), Some(LPARAM(0)));
    }

    DialogHelper::apply_font_to_controls(parent, &[ID_LANG_LABEL, ID_LANG_COMBO], h_font);

    Ok(hwnd_combo)
}

/// DPI 変更時にコントロールを再配置する
pub fn reposition(panel: HWND, hwnd_combo: HWND, dpi: u32) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
    };
    unsafe {
        if let Ok(label) = GetDlgItem(Some(panel), ID_LANG_LABEL) {
            let _ = SetWindowPos(
                label,
                None,
                s(16, dpi),
                s(16, dpi),
                s(80, dpi),
                s(20, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        let _ = SetWindowPos(
            hwnd_combo,
            None,
            s(16, dpi),
            s(40, dpi),
            s(200, dpi),
            s(200, dpi),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// コンボボックスの選択値から言語コードを読み取る
pub fn read_language(hwnd_combo: HWND) -> String {
    let idx = unsafe {
        windows::Win32::UI::WindowsAndMessaging::SendMessageW(
            hwnd_combo,
            CB_GETCURSEL,
            Some(WPARAM(0)),
            Some(LPARAM(0)),
        )
        .0
    };
    if idx == 0 {
        "ja".to_string()
    } else {
        "en".to_string()
    }
}
