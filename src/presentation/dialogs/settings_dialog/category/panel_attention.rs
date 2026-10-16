//! 「一般 > ファイル操作 > 注意喚起」パネル（#2669）。ジョブの完了や、操作の途中で応答を待つ
//! とき（上書きの確認・書庫のパスワードなど）に、窓へ利用者の注意を向けさせるかを選ぶ。
//!
//! - タスクバーのボタンを点滅する（窓が前面に無いときだけ）
//! - 最小化されていたら元のサイズへ戻す
//!
//! [`panel_file_operations`](super::panel_file_operations) /
//! [`panel_timestamps`](super::panel_timestamps) /
//! [`panel_parallel`](super::panel_parallel) / [`panel_verify`](super::panel_verify) と
//! **同じ `[file_operations]` セクション**を触る 5 枚目のページなので、書き戻しは
//! clone-modify-write（[`SettingsPanel::write_to_config`] の規約）で、自分が持つ 2 つのキーだけを
//! 書き換える。
//!
//! # 既定がどちらもオフである理由
//!
//! 別の作業をしている利用者の注意を勝手に引かない、現行挙動を保つため。利用者が選んだときだけ
//! 働く。

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はパネルごとに 100 番台の帯を分ける（3300 番台までは使用済み）。
pub const ID_ATTENTION_FLASH_CHECK: i32 = 3400;
pub const ID_ATTENTION_RESTORE_CHECK: i32 = 3401;
pub const ID_ATTENTION_DESC: i32 = 3402;

// `windows` crate はボタンのスタイル・メッセージ定数を出していないので、他のパネルと同じく
// ここで定義する（値は winuser.h）。
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

// 96dpi 換算（パネル領域は 446px）。
const FLASH_CHECK: (i32, i32, i32, i32) = (16, 12, 460, 20);
const RESTORE_CHECK: (i32, i32, i32, i32) = (16, 38, 460, 20);
const DESC: (i32, i32, i32, i32) = (34, 70, 442, 200);

const ALL_IDS: [i32; 3] = [
    ID_ATTENTION_FLASH_CHECK,
    ID_ATTENTION_RESTORE_CHECK,
    ID_ATTENTION_DESC,
];

/// 注意喚起カテゴリのパネル。
pub struct AttentionPanel {
    container: HWND,
    flash: HWND,
    restore: HWND,
}

/// チェックボックスが入っているか。
fn is_checked(ctrl: HWND) -> bool {
    // SAFETY: `ctrl` はこのパネルが保持する有効なチェックボックス。
    let state =
        unsafe { SendMessageW(ctrl, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
    state == BST_CHECKED
}

/// 読み込み時の初期チェック状態。`None`/`Some(false)` は未チェック（既定＝現行挙動）。
fn initial_check(value: Option<bool>) -> bool {
    value.unwrap_or(false)
}

/// チェックボックスを 1 つ作り、初期状態を設定する。
fn build_check(
    parent: HWND,
    dpi: u32,
    text: &str,
    rect: (i32, i32, i32, i32),
    id: i32,
    checked: bool,
) -> anyhow::Result<HWND> {
    let check = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(text)
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(rect.0, rect.1, rect.2, rect.3)
        .id(id)
        .build()?;
    // SAFETY: `check` は直前に作った有効なチェックボックス。
    unsafe {
        let state = if checked { BST_CHECKED } else { BST_UNCHECKED };
        SendMessageW(check, BM_SETCHECK, Some(WPARAM(state)), Some(LPARAM(0)));
    }
    Ok(check)
}

/// 注意喚起パネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let file_operations = config.file_operations.clone().unwrap_or_default();

    let flash = build_check(
        parent,
        dpi,
        &crate::fl!("settings-attention-flash-check"),
        FLASH_CHECK,
        ID_ATTENTION_FLASH_CHECK,
        initial_check(file_operations.attention_flash_taskbar),
    )?;
    let restore = build_check(
        parent,
        dpi,
        &crate::fl!("settings-attention-restore-check"),
        RESTORE_CHECK,
        ID_ATTENTION_RESTORE_CHECK,
        initial_check(file_operations.attention_restore_minimized),
    )?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-attention-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_ATTENTION_DESC)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(AttentionPanel {
        container: parent,
        flash,
        restore,
    }))
}

impl SettingsPanel for AttentionPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write（`SettingsPanel::write_to_config` の規約）。他のキーは他のパネルが
        // 持つので、ここでは自分の 2 キーしか触らない。
        let mut file_operations = config.file_operations.clone().unwrap_or_default();
        file_operations.attention_flash_taskbar = Some(is_checked(self.flash));
        file_operations.attention_restore_minimized = Some(is_checked(self.restore));
        config.file_operations = Some(file_operations);
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };
        let place = |ctrl: HWND, r: (i32, i32, i32, i32)| unsafe {
            let _ = SetWindowPos(
                ctrl,
                None,
                s(r.0, dpi),
                s(r.1, dpi),
                s(r.2, dpi),
                s(r.3, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        };
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_ATTENTION_DESC) {
                place(ctrl, DESC);
            }
        }
        place(self.flash, FLASH_CHECK);
        place(self.restore, RESTORE_CHECK);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 読み込み時の初期表示は保存値どおり。`None`/`Some(false)` は未チェック、`Some(true)` は
    /// チェック済み——ここがずれると、開いて閉じるだけで既定と違う値が書き戻される。
    #[test]
    fn initial_check_follows_the_saved_value() {
        assert!(!initial_check(None));
        assert!(!initial_check(Some(false)));
        assert!(initial_check(Some(true)));
    }
}
