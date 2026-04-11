use windows::Win32::Foundation::HMODULE;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, HMENU, SendMessageW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_CHILD, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use super::layout::scale_to_dpi as s;

pub const ID_LANG_LABEL: i32 = 301;
pub const ID_LANG_COMBO: i32 = 300;

const CBS_DROPDOWNLIST: u32 = 0x0003;
const CB_ADDSTRING: u32 = 0x0143;
const CB_SETCURSEL: u32 = 0x014E;
pub const CB_GETCURSEL: u32 = 0x0147;

/// 言語パネルのコントロールを生成する。コンボボックスの HWND を返す。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    instance: HMODULE,
    config: &Config,
) -> anyhow::Result<HWND> {
    let label_text: Vec<u16> = crate::fl!("settings-language-label")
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
            s(80, dpi),
            s(20, dpi),
            Some(parent),
            Some(HMENU(ID_LANG_LABEL as isize as *mut _)),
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

    let combo_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(CBS_DROPDOWNLIST);
    let hwnd_combo = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("COMBOBOX"),
            PCWSTR::null(),
            combo_style,
            s(16, dpi),
            s(40, dpi),
            s(200, dpi),
            s(200, dpi),
            Some(parent),
            Some(HMENU(ID_LANG_COMBO as isize as *mut _)),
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
        let sel = if config.language.as_deref() == Some("ja") {
            0usize
        } else {
            1usize
        };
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
