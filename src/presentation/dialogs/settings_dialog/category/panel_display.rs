use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageW, WINDOW_STYLE, WS_CHILD, WS_GROUP, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::{AppConfig as Config, NEW_TAB_LOCATION_CURRENT, NEW_TAB_LOCATION_HOME};
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

pub const ID_CHECK_DUAL_PANE: i32 = 400;
pub const ID_CHECK_TREE_VIEW: i32 = 401;
pub const ID_LABEL_NEW_TAB: i32 = 402;
pub const ID_RADIO_NEW_TAB_CURRENT: i32 = 403;
pub const ID_RADIO_NEW_TAB_HOME: i32 = 404;

const BS_AUTOCHECKBOX: u32 = 0x0003;
const BS_AUTORADIOBUTTON: u32 = 0x0009;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// フォント適用の対象。ラベルも含める（含めないとダイアログのフォントが当たらず、
/// システム既定の見た目のまま残る）。
const DISPLAY_IDS: [i32; 5] = [
    ID_CHECK_DUAL_PANE,
    ID_CHECK_TREE_VIEW,
    ID_LABEL_NEW_TAB,
    ID_RADIO_NEW_TAB_CURRENT,
    ID_RADIO_NEW_TAB_HOME,
];

/// 表示カテゴリのパネル。デュアルペイン/ツリービュー表示のチェックボックスと、
/// 新規タブの初期表示（#1261）のラジオボタンを保持する。
pub struct DisplayPanel {
    container: HWND,
    dual_pane: HWND,
    tree_view: HWND,
    new_tab_label: HWND,
    new_tab_current: HWND,
    new_tab_home: HWND,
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

    // 新規タブの初期表示（#1261）。上のチェックボックスとは別グループにするため、
    // 先頭のラジオへ `WS_GROUP` を付ける。
    let new_tab_label = ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-display-new-tab-label"))
        .rect(16, 88, 300, 20)
        .id(ID_LABEL_NEW_TAB)
        .build()?;

    let new_tab_current = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-display-new-tab-current"))
        .style(WS_CHILD | WS_VISIBLE | WS_GROUP | WS_TABSTOP | WINDOW_STYLE(BS_AUTORADIOBUTTON))
        .rect(16, 112, 300, 24)
        .id(ID_RADIO_NEW_TAB_CURRENT)
        .build()?;

    let new_tab_home = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-display-new-tab-home"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON))
        .rect(16, 140, 300, 24)
        .id(ID_RADIO_NEW_TAB_HOME)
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

        // 未設定・未知の値はどちらも既定（カレントパス）側を選ぶ (#1261)。
        let home = config.new_tab_opens_home();
        SendMessageW(
            new_tab_current,
            BM_SETCHECK,
            Some(WPARAM(if home { BST_UNCHECKED } else { BST_CHECKED })),
            Some(LPARAM(0)),
        );
        SendMessageW(
            new_tab_home,
            BM_SETCHECK,
            Some(WPARAM(if home { BST_CHECKED } else { BST_UNCHECKED })),
            Some(LPARAM(0)),
        );
    }

    DialogHelper::apply_font_to_controls(parent, &DISPLAY_IDS, h_font);

    Ok(Box::new(DisplayPanel {
        container: parent,
        dual_pane,
        tree_view,
        new_tab_label,
        new_tab_current,
        new_tab_home,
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
        // 既定側も明示的に書き出す。書かないと、ホームから戻したときに旧値が残る (#1261)。
        config.window.new_tab_location = Some(
            if Self::is_checked(self.new_tab_home) {
                NEW_TAB_LOCATION_HOME
            } else {
                NEW_TAB_LOCATION_CURRENT
            }
            .to_string(),
        );
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
        unsafe {
            for (hwnd, y, w, h) in [
                (self.dual_pane, 16, 220, 24),
                (self.tree_view, 48, 220, 24),
                (self.new_tab_label, 88, 300, 20),
                (self.new_tab_current, 112, 300, 24),
                (self.new_tab_home, 140, 300, 24),
            ] {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    s(16, dpi),
                    s(y, dpi),
                    s(w, dpi),
                    s(h, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &DISPLAY_IDS, font);
    }
}
