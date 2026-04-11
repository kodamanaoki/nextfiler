use windows::Win32::Foundation::HMODULE;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, HMENU, SendMessageW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use super::layout::scale_to_dpi as s;

pub const ID_CHECK_DUAL_PANE: i32 = 400;
pub const ID_CHECK_TREE_VIEW: i32 = 401;

const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_SETCHECK: u32 = 0x00F1;
pub const BM_GETCHECK: u32 = 0x00F0;
pub const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// 表示パネルのコントロールを生成する。(hwnd_dual_pane, hwnd_tree_view) を返す。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    instance: HMODULE,
    config: &Config,
) -> anyhow::Result<(HWND, HWND)> {
    let check_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX);

    let dual_pane_text: Vec<u16> = crate::fl!("settings-display-dual-pane")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let hwnd_dual_pane = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("BUTTON"),
            windows::core::PCWSTR(dual_pane_text.as_ptr()),
            check_style,
            s(16, dpi),
            s(16, dpi),
            s(220, dpi),
            s(24, dpi),
            Some(parent),
            Some(HMENU(ID_CHECK_DUAL_PANE as isize as *mut _)),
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

    let tree_view_text: Vec<u16> = crate::fl!("settings-display-tree-view")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let hwnd_tree_view = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("BUTTON"),
            windows::core::PCWSTR(tree_view_text.as_ptr()),
            check_style,
            s(16, dpi),
            s(48, dpi),
            s(220, dpi),
            s(24, dpi),
            Some(parent),
            Some(HMENU(ID_CHECK_TREE_VIEW as isize as *mut _)),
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
        let dual_check = if config.window.is_dual_pane {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(
            hwnd_dual_pane,
            BM_SETCHECK,
            Some(WPARAM(dual_check)),
            Some(LPARAM(0)),
        );

        let tree_check = if config.window.show_tree_view {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(
            hwnd_tree_view,
            BM_SETCHECK,
            Some(WPARAM(tree_check)),
            Some(LPARAM(0)),
        );
    }

    DialogHelper::apply_font_to_controls(parent, &[ID_CHECK_DUAL_PANE, ID_CHECK_TREE_VIEW], h_font);

    Ok((hwnd_dual_pane, hwnd_tree_view))
}

/// DPI 変更時にコントロールを再配置する
pub fn reposition(hwnd_dual_pane: HWND, hwnd_tree_view: HWND, dpi: u32) {
    use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
    unsafe {
        let _ = SetWindowPos(
            hwnd_dual_pane,
            None,
            s(16, dpi),
            s(16, dpi),
            s(220, dpi),
            s(24, dpi),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let _ = SetWindowPos(
            hwnd_tree_view,
            None,
            s(16, dpi),
            s(48, dpi),
            s(220, dpi),
            s(24, dpi),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// チェックボックスの状態を読み取る。(is_dual_pane, show_tree_view) を返す。
pub fn read_values(hwnd_dual_pane: HWND, hwnd_tree_view: HWND) -> (bool, bool) {
    use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
    let dual = unsafe {
        SendMessageW(
            hwnd_dual_pane,
            BM_GETCHECK,
            Some(WPARAM(0)),
            Some(LPARAM(0)),
        )
        .0 as usize
    };
    let tree = unsafe {
        SendMessageW(
            hwnd_tree_view,
            BM_GETCHECK,
            Some(WPARAM(0)),
            Some(LPARAM(0)),
        )
        .0 as usize
    };
    (dual == BST_CHECKED, tree == BST_CHECKED)
}
