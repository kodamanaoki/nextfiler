use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use super::layout::scale_to_dpi as s;
use super::panel::SettingsPanel;

pub const ID_CHECK_DUAL_PANE: i32 = 400;
pub const ID_CHECK_TREE_VIEW: i32 = 401;

const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// 表示カテゴリのパネル。デュアルペイン/ツリービュー表示のチェックボックスを保持する。
pub struct DisplayPanel {
    container: HWND,
    dual_pane: HWND,
    tree_view: HWND,
}

/// 表示パネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let check_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX);

    let dual_pane = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-display-dual-pane"))
        .style(check_style)
        .rect(16, 16, 220, 24)
        .id(ID_CHECK_DUAL_PANE)
        .build()?;

    let tree_view = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-display-tree-view"))
        .style(check_style)
        .rect(16, 48, 220, 24)
        .id(ID_CHECK_TREE_VIEW)
        .build()?;

    unsafe {
        let dual_check = if config.window.is_dual_pane {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(
            dual_pane,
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
            tree_view,
            BM_SETCHECK,
            Some(WPARAM(tree_check)),
            Some(LPARAM(0)),
        );
    }

    DialogHelper::apply_font_to_controls(parent, &[ID_CHECK_DUAL_PANE, ID_CHECK_TREE_VIEW], h_font);

    Ok(Box::new(DisplayPanel {
        container: parent,
        dual_pane,
        tree_view,
    }))
}

impl DisplayPanel {
    fn is_checked(hwnd: HWND) -> bool {
        let r =
            unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
        r == BST_CHECKED
    }
}

impl SettingsPanel for DisplayPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        config.window.is_dual_pane = Self::is_checked(self.dual_pane);
        config.window.show_tree_view = Self::is_checked(self.tree_view);
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
        unsafe {
            let _ = SetWindowPos(
                self.dual_pane,
                None,
                s(16, dpi),
                s(16, dpi),
                s(220, dpi),
                s(24, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = SetWindowPos(
                self.tree_view,
                None,
                s(16, dpi),
                s(48, dpi),
                s(220, dpi),
                s(24, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(
            self.container,
            &[ID_CHECK_DUAL_PANE, ID_CHECK_TREE_VIEW],
            font,
        );
    }
}
