//! 「一般 > ファイル操作 > 並列実行」パネル（#1475）。無関係な宛先どうしのコピー / 移動 /
//! 複製 / 圧縮 / 展開を同時に走らせるかを選ぶ。
//!
//! [`panel_file_operations`](super::panel_file_operations) /
//! [`panel_timestamps`](super::panel_timestamps) と**同じ `[file_operations]` セクション**を
//! 触る 3 枚目のページなので、書き戻しは clone-modify-write（[`SettingsPanel::write_to_config`]
//! の規約）で、自分が持つキーだけを書き換える。
//!
//! # 既定がオフである理由
//!
//! 媒体の種類は自動では判別しない。無関係な宛先どうしを並列に走らせると、SSD どうしや
//! ネットワーク越しでは速くなることがある一方、HDD ではヘッドシークが競合してかえって
//! 遅くなる——NAS や仮想ドライブでは seek penalty の有無をアプリ側から判別できないため、
//! **既定を「現行挙動＝直列」にし、利用者が選んだときだけ並列にする**。
//!
//! # 別ページにした理由
//!
//! 「タイムスタンプ」ページと合流させなかったのは、既存 2 枚（アクセス権 394px・タイムスタンプ
//! 438px）にはこの設定 1 行を足す高さがもう無いため（パネル領域は 96dpi 換算で 446px）。

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はパネルごとに 100 番台の帯を分ける（2400 番台までは使用済み）。
pub const ID_PARALLEL_CHECK: i32 = 2500;
pub const ID_PARALLEL_DESC: i32 = 2501;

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
const DESC: (i32, i32, i32, i32) = (34, 34, 442, 200);

const ALL_IDS: [i32; 2] = [ID_PARALLEL_CHECK, ID_PARALLEL_DESC];

/// 並列実行カテゴリのパネル。
pub struct ParallelPanel {
    container: HWND,
    check: HWND,
}

/// チェックボックスが入っているか。
fn is_checked(ctrl: HWND) -> bool {
    // SAFETY: `ctrl` はこのパネルが保持する有効なチェックボックス。
    let state =
        unsafe { SendMessageW(ctrl, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
    state == BST_CHECKED
}

/// 読み込み時の初期チェック状態。`None`/`Some(false)` は未チェック（既定＝直列）。
fn initial_check(value: Option<bool>) -> bool {
    value.unwrap_or(false)
}

/// 並列実行パネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let file_operations = config.file_operations.clone().unwrap_or_default();

    let check = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-parallel-check"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(CHECK.0, CHECK.1, CHECK.2, CHECK.3)
        .id(ID_PARALLEL_CHECK)
        .build()?;
    // SAFETY: `check` は直前に作った有効なチェックボックス。
    unsafe {
        let state = if initial_check(file_operations.parallel_transfers) {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(check, BM_SETCHECK, Some(WPARAM(state)), Some(LPARAM(0)));
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-parallel-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_PARALLEL_DESC)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(ParallelPanel {
        container: parent,
        check,
    }))
}

impl SettingsPanel for ParallelPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write（`SettingsPanel::write_to_config` の規約）。他のキー（アクセス権・
        // タイムスタンプ）は自分のパネルが持つので、ここでは触らない。
        let mut file_operations = config.file_operations.clone().unwrap_or_default();
        file_operations.parallel_transfers = Some(is_checked(self.check));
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
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_PARALLEL_DESC) {
                place(ctrl, DESC);
            }
        }
        place(self.check, CHECK);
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
