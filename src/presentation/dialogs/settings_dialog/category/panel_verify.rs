//! 「一般 > ファイル操作 > 検証」パネル（#1387 / #2621）。コピーの後、および移動で出所を消す前に、
//! 出所と宛先を読み直して照合するかの**既定**を選ぶ。
//!
//! [`panel_parallel`](super::panel_parallel) などと**同じ `[file_operations]` セクション**を
//! 触るページなので、書き戻しは clone-modify-write（[`SettingsPanel::write_to_config`] の規約）で、
//! 自分が持つキーだけを書き換える。
//!
//! # 既定がオフである理由
//!
//! 照合は読み直しの分だけ転送時間を増やす。利用者が選んだときだけ有効にし、宛先入力ダイアログで
//! 1 回ごとに切り替えられる。

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はパネルごとに 100 番台の帯を分ける（3200 番台までは使用済み）。
pub const ID_VERIFY_CHECK: i32 = 3300;
pub const ID_VERIFY_DESC: i32 = 3301;
pub const ID_VERIFY_MOVE_CHECK: i32 = 3302;

// `windows` crate はボタンのスタイル・メッセージ定数を出していないので、他のパネルと同じく
// ここで定義する（値は winuser.h）。
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

// 96dpi 換算。説明は en で 8 行前後を見込む（`panel_timestamps.rs` の較正メモ「en 1 行あたり
// およそ 63 文字」を参照）。
const CHECK: (i32, i32, i32, i32) = (16, 12, 460, 20);
const MOVE_CHECK: (i32, i32, i32, i32) = (16, 36, 460, 20);
const DESC: (i32, i32, i32, i32) = (34, 62, 442, 220);

const ALL_IDS: [i32; 3] = [ID_VERIFY_CHECK, ID_VERIFY_DESC, ID_VERIFY_MOVE_CHECK];

/// 検証カテゴリのパネル。
pub struct VerifyPanel {
    container: HWND,
    check: HWND,
    move_check: HWND,
}

/// チェックボックスが入っているか。
fn is_checked(ctrl: HWND) -> bool {
    // SAFETY: `ctrl` はこのパネルが保持する有効なチェックボックス。
    let state =
        unsafe { SendMessageW(ctrl, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
    state == BST_CHECKED
}

/// 読み込み時の初期チェック状態。`None`/`Some(false)` は未チェック（既定＝照合しない）。
fn initial_check(value: Option<bool>) -> bool {
    value.unwrap_or(false)
}

/// チェック状態を `[file_operations] verify_after_copy` へ書く（clone-modify-write）。
/// 他のキーはそのまま保つ。ウィンドウ無しで測れるよう `write_to_config` から切り出してある。
fn apply_check(config: &mut Config, checked: bool) {
    let mut file_operations = config.file_operations.clone().unwrap_or_default();
    file_operations.verify_after_copy = Some(checked);
    config.file_operations = Some(file_operations);
}

/// チェック状態を `[file_operations] verify_after_move` へ書く（#2621、`apply_check` と同じ
/// clone-modify-write）。
fn apply_move_check(config: &mut Config, checked: bool) {
    let mut file_operations = config.file_operations.clone().unwrap_or_default();
    file_operations.verify_after_move = Some(checked);
    config.file_operations = Some(file_operations);
}

/// 検証パネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let file_operations = config.file_operations.clone().unwrap_or_default();

    let check = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-verify-check"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(CHECK.0, CHECK.1, CHECK.2, CHECK.3)
        .id(ID_VERIFY_CHECK)
        .build()?;
    // SAFETY: `check` は直前に作った有効なチェックボックス。
    unsafe {
        let state = if initial_check(file_operations.verify_after_copy) {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(check, BM_SETCHECK, Some(WPARAM(state)), Some(LPARAM(0)));
    }

    let move_check = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-verify-move-check"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(MOVE_CHECK.0, MOVE_CHECK.1, MOVE_CHECK.2, MOVE_CHECK.3)
        .id(ID_VERIFY_MOVE_CHECK)
        .build()?;
    // SAFETY: `move_check` は直前に作った有効なチェックボックス。
    unsafe {
        let state = if initial_check(file_operations.verify_after_move) {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(
            move_check,
            BM_SETCHECK,
            Some(WPARAM(state)),
            Some(LPARAM(0)),
        );
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-verify-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_VERIFY_DESC)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(VerifyPanel {
        container: parent,
        check,
        move_check,
    }))
}

impl SettingsPanel for VerifyPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write（`SettingsPanel::write_to_config` の規約）。他のキー（アクセス権・
        // タイムスタンプ・並列実行）は自分のパネルが持つので、ここでは触らない。
        apply_check(config, is_checked(self.check));
        apply_move_check(config, is_checked(self.move_check));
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
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_VERIFY_DESC) {
                place(ctrl, DESC);
            }
        }
        place(self.check, CHECK);
        place(self.move_check, MOVE_CHECK);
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

    /// 書き戻しは自分のキーだけを変える。true / false の両方が保存値へ出て、隣のページが持つ
    /// 欄（並列実行など）は消えない。
    #[test]
    fn apply_check_writes_only_its_own_key() {
        use crate::domain::config::FileOperationsConfig;
        let mut config = Config {
            file_operations: Some(FileOperationsConfig {
                parallel_transfers: Some(true),
                copy_acl: Some("preserve".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        apply_check(&mut config, true);
        let saved = config.file_operations.clone().unwrap();
        assert_eq!(saved.verify_after_copy, Some(true));
        assert_eq!(saved.parallel_transfers, Some(true));
        assert_eq!(saved.copy_acl.as_deref(), Some("preserve"));

        apply_check(&mut config, false);
        let saved = config.file_operations.unwrap();
        assert_eq!(saved.verify_after_copy, Some(false));
        assert_eq!(saved.parallel_transfers, Some(true));
    }

    /// 移動の書き戻し（#2621）も自分のキーだけを変える。コピー側の値・隣のページの欄は消えず、
    /// コピー側の書き戻しも移動側を巻き込まない。
    #[test]
    fn apply_move_check_writes_only_its_own_key() {
        use crate::domain::config::FileOperationsConfig;
        let mut config = Config {
            file_operations: Some(FileOperationsConfig {
                parallel_transfers: Some(true),
                verify_after_copy: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        apply_move_check(&mut config, true);
        let saved = config.file_operations.clone().unwrap();
        assert_eq!(saved.verify_after_move, Some(true));
        assert_eq!(saved.verify_after_copy, Some(true));
        assert_eq!(saved.parallel_transfers, Some(true));

        apply_move_check(&mut config, false);
        let saved = config.file_operations.clone().unwrap();
        assert_eq!(saved.verify_after_move, Some(false));
        assert_eq!(saved.verify_after_copy, Some(true));

        apply_check(&mut config, false);
        let saved = config.file_operations.unwrap();
        assert_eq!(saved.verify_after_copy, Some(false));
        assert_eq!(saved.verify_after_move, Some(false));
    }
}
