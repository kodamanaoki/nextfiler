use windows::Win32::Foundation::HMODULE;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::UPDOWN_CLASS;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, GetWindowTextLengthW, GetWindowTextW, HMENU, SendMessageW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use super::layout::scale_to_dpi as s;

pub const ID_FONT_FAMILY_LABEL: i32 = 600;
pub const ID_FONT_FAMILY_EDIT: i32 = 601;
pub const ID_FONT_SIZE_LABEL: i32 = 602;
pub const ID_FONT_SIZE_EDIT: i32 = 603;
pub const ID_FONT_SIZE_SPIN: i32 = 604;

const UDS_SETBUDDYINT: u32 = 0x0002;
const UDS_AUTOBUDDY: u32 = 0x0010;
const UDS_ARROWKEYS: u32 = 0x0020;
const UDM_SETRANGE32: u32 = 0x046F;
const UDM_SETPOS32: u32 = 0x0471;
pub const UDM_GETPOS32: u32 = 0x0472;

/// フォントパネルのコントロールを生成する。(hwnd_family_edit, hwnd_size_edit, hwnd_size_spin) を返す。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    instance: HMODULE,
    config: &Config,
) -> anyhow::Result<(HWND, HWND, HWND)> {
    let theme_config = config.theme.clone().unwrap_or_default();

    let family_label_text: Vec<u16> = crate::fl!("settings-font-family-label")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("STATIC"),
            PCWSTR(family_label_text.as_ptr()),
            WS_CHILD | WS_VISIBLE,
            s(16, dpi),
            s(16, dpi),
            s(100, dpi),
            s(20, dpi),
            Some(parent),
            Some(HMENU(ID_FONT_FAMILY_LABEL as isize as *mut _)),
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

    let family_init: Vec<u16> = theme_config
        .font_family
        .clone()
        .unwrap_or_default()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let hwnd_family_edit = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("EDIT"),
            PCWSTR(family_init.as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP,
            s(16, dpi),
            s(40, dpi),
            s(240, dpi),
            s(24, dpi),
            Some(parent),
            Some(HMENU(ID_FONT_FAMILY_EDIT as isize as *mut _)),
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

    let size_label_text: Vec<u16> = crate::fl!("settings-font-size-label")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("STATIC"),
            PCWSTR(size_label_text.as_ptr()),
            WS_CHILD | WS_VISIBLE,
            s(16, dpi),
            s(76, dpi),
            s(100, dpi),
            s(20, dpi),
            Some(parent),
            Some(HMENU(ID_FONT_SIZE_LABEL as isize as *mut _)),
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

    let hwnd_size_edit = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("EDIT"),
            w!(""),
            WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP,
            s(16, dpi),
            s(100, dpi),
            s(60, dpi),
            s(24, dpi),
            Some(parent),
            Some(HMENU(ID_FONT_SIZE_EDIT as isize as *mut _)),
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

    let hwnd_size_spin = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            UPDOWN_CLASS,
            w!(""),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(UDS_AUTOBUDDY | UDS_SETBUDDYINT | UDS_ARROWKEYS),
            0,
            0,
            0,
            0,
            Some(parent),
            Some(HMENU(ID_FONT_SIZE_SPIN as isize as *mut _)),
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

    let font_size_init = theme_config.font_size.unwrap_or(12);
    unsafe {
        SendMessageW(
            hwnd_size_spin,
            UDM_SETRANGE32,
            Some(WPARAM(6)),
            Some(LPARAM(72)),
        );
        SendMessageW(
            hwnd_size_spin,
            UDM_SETPOS32,
            Some(WPARAM(0)),
            Some(LPARAM(font_size_init as isize)),
        );
    }

    DialogHelper::apply_font_to_controls(
        parent,
        &[
            ID_FONT_FAMILY_LABEL,
            ID_FONT_FAMILY_EDIT,
            ID_FONT_SIZE_LABEL,
            ID_FONT_SIZE_EDIT,
        ],
        h_font,
    );

    Ok((hwnd_family_edit, hwnd_size_edit, hwnd_size_spin))
}

/// DPI 変更時にコントロールを再配置する
pub fn reposition(panel: HWND, hwnd_family_edit: HWND, hwnd_size_edit: HWND, dpi: u32) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
    };
    unsafe {
        if let Ok(ctrl) = GetDlgItem(Some(panel), ID_FONT_FAMILY_LABEL) {
            let _ = SetWindowPos(
                ctrl,
                None,
                s(16, dpi),
                s(16, dpi),
                s(100, dpi),
                s(20, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        let _ = SetWindowPos(
            hwnd_family_edit,
            None,
            s(16, dpi),
            s(40, dpi),
            s(240, dpi),
            s(24, dpi),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        if let Ok(ctrl) = GetDlgItem(Some(panel), ID_FONT_SIZE_LABEL) {
            let _ = SetWindowPos(
                ctrl,
                None,
                s(16, dpi),
                s(76, dpi),
                s(100, dpi),
                s(20, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        let _ = SetWindowPos(
            hwnd_size_edit,
            None,
            s(16, dpi),
            s(100, dpi),
            s(60, dpi),
            s(24, dpi),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// フォント設定値を読み取る。(font_family, font_size) を返す。
pub fn read_font(hwnd_family_edit: HWND, hwnd_size_spin: HWND) -> (Option<String>, Option<i32>) {
    let family = unsafe {
        let len = GetWindowTextLengthW(hwnd_family_edit);
        if len > 0 {
            let mut buf: Vec<u16> = vec![0u16; (len + 1) as usize];
            GetWindowTextW(hwnd_family_edit, &mut buf);
            let s = String::from_utf16_lossy(&buf[..len as usize]);
            if s.is_empty() { None } else { Some(s) }
        } else {
            None
        }
    };

    let size = unsafe {
        let pos = SendMessageW(
            hwnd_size_spin,
            UDM_GETPOS32,
            Some(WPARAM(0)),
            Some(LPARAM(0)),
        )
        .0 as i32;
        if pos > 0 { Some(pos) } else { None }
    };

    (family, size)
}
