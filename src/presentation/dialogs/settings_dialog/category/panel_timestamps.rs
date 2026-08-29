//! 「一般 > ファイル操作 > タイムスタンプ」パネル（#1486 / #1485）。運んだフォルダーの更新日時を
//! 保持するかどうかと、更新日時の比較で「同時刻」とみなす許容差を決める。
//!
//! [`panel_file_operations`](super::panel_file_operations) と**同じ `[file_operations]`
//! セクション**を触るので、書き戻しは clone-modify-write（[`SettingsPanel::write_to_config`]
//! の規約）で、自分が持つキーだけを書き換える。
//!
//! # 既定の向きが 2 つで違う
//!
//! - **フォルダーの更新日時**（#1486）は既定オフ＝現行挙動。既にあるフォルダーへ混ぜて運ぶと
//!   宛先フォルダー自身の日時まで出所のものになるため、利用者が選んだときだけ書き換える。
//! - **許容差**（#1485）は空欄＝既定 2 秒で、こちらは「無効」ではない。FAT/exFAT と DOS 時刻の
//!   粒度がそもそも 2 秒で、比較マーク（#861）とフォルダー同期（#940）は #1485 以前から同じ
//!   2 秒を効かせていた。`0` と書いたときだけ厳密比較になる。
//!
//! 数値欄は `ES_NUMBER` で数字以外を弾き、読み出し時に
//! [`MAX_TOLERANCE_SECS`] へクランプする（`watch` / `icons` パネルと同じ規約——**保存値と
//! 実際に効く値をずらさない**）。

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_NUMBER, GetWindowTextLengthW, GetWindowTextW, SendMessageW, WINDOW_STYLE,
    WS_BORDER, WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::domain::timestamp_tolerance::MAX_TOLERANCE_SECS;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はパネルごとに 100 番台の帯を分ける（2000 番台は操作前の確認）。
pub const ID_TIMESTAMPS_DIR_TIMES_CHECK: i32 = 2100;
pub const ID_TIMESTAMPS_DIR_TIMES_DESC: i32 = 2101;
pub const ID_TIMESTAMPS_TOLERANCE_LABEL: i32 = 2102;
pub const ID_TIMESTAMPS_TOLERANCE_EDIT: i32 = 2103;
pub const ID_TIMESTAMPS_TOLERANCE_DESC: i32 = 2104;

// `windows` crate はボタンのスタイル・メッセージ定数を出していないので、他のパネルと同じく
// ここで定義する（値は winuser.h）。
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

// 行送りは 96dpi 換算で 20px。**ページ全体の説明は置かない**——2 つの設定はどちらも自分の
// 説明ラベルを持っており、上に総論を重ねると 446px の枠に許容差の説明が入らなくなる。
//
// フォルダーの更新日時（#1486）の説明は **7 行ぶん**。幅 442 は全角およそ 27 文字で、ja の
// 文面は実測 5 行・en はそれより長い（アクセス権パネルに置いてあったときと同じ見積もり）。
const DIR_TIMES: (i32, i32, i32, i32) = (16, 12, 460, 20);
const DIR_TIMES_DESC: (i32, i32, i32, i32) = (34, 34, 442, 140);
// 許容差（#1485）。説明は **10 行ぶん**。較正は `panel_unattended.rs` の実測（幅 460・
// en 507 文字が 8 行）で、**en 1 行あたりおよそ 63 文字**。この文面は en 494 文字＝約 8 行
// なので 200px（10 行）は 2 行ぶんの余裕がある。**ja だけ見て決めない**——ja は 216 文字＝
// 約 8 行で、同じ文面でも en のほうが先に溢れる（#1448 で 2 度踏んだ形）。
// 「0 で厳密」「3600 で夏時間」といった詳細は docs 側に置き、ここは長くしない。
// OK/キャンセルの領域（446）の手前で止める。
const TOLERANCE_LABEL: (i32, i32, i32, i32) = (16, 186, 460, 20);
const TOLERANCE_EDIT: (i32, i32, i32, i32) = (16, 208, 120, 24);
const TOLERANCE_DESC: (i32, i32, i32, i32) = (16, 238, 460, 200);

const ALL_IDS: [i32; 5] = [
    ID_TIMESTAMPS_DIR_TIMES_CHECK,
    ID_TIMESTAMPS_DIR_TIMES_DESC,
    ID_TIMESTAMPS_TOLERANCE_LABEL,
    ID_TIMESTAMPS_TOLERANCE_EDIT,
    ID_TIMESTAMPS_TOLERANCE_DESC,
];

/// タイムスタンプカテゴリのパネル。
pub struct TimestampsPanel {
    container: HWND,
    dir_times: HWND,
    tolerance: HWND,
}

/// 数値入力欄に出す初期値。`None`（既定のまま）は空欄。
fn number_text(value: Option<u32>) -> String {
    value.map(|v| v.to_string()).unwrap_or_default()
}

/// チェックボックスが入っているか。
fn is_checked(ctrl: HWND) -> bool {
    // SAFETY: `ctrl` はこのパネルが保持する有効なチェックボックス。
    let state =
        unsafe { SendMessageW(ctrl, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
    state == BST_CHECKED
}

/// 入力された秒数を保存する形にする。
///
/// 空欄（`None`）はキーごと書かない＝既定 2 秒。桁あふれも `None` へ倒す——**入力を捨てて
/// 既定で動く**ほうが、途中まで読んだ数字で動くより説明が付く（`watch` パネルと同じ規約）。
/// 範囲内の値は上限へクランプして保存し、保存値と実際に効く値をずらさない。
fn clamp_tolerance(typed: Option<u32>) -> Option<u32> {
    typed.map(|secs| secs.min(MAX_TOLERANCE_SECS))
}

/// 数値入力欄を読む。空欄と、数値として読めない入力は `None`。
fn read_number(hwnd: HWND) -> Option<u32> {
    let text = read_edit(hwnd);
    if text.is_empty() {
        return None;
    }
    text.parse::<u32>().ok()
}

/// EDIT の内容を取り出す（前後の空白は落とす）。
fn read_edit(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf: Vec<u16> = vec![0u16; (len + 1) as usize];
        GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..len as usize])
            .trim()
            .to_string()
    }
}

/// タイムスタンプパネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let file_operations = config.file_operations.clone().unwrap_or_default();

    let dir_times = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!(
            "settings-file-operations-preserve-dir-timestamps"
        ))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(DIR_TIMES.0, DIR_TIMES.1, DIR_TIMES.2, DIR_TIMES.3)
        .id(ID_TIMESTAMPS_DIR_TIMES_CHECK)
        .build()?;
    // SAFETY: `dir_times` は直前に作った有効なチェックボックス。
    unsafe {
        let check = if file_operations.preserve_dir_timestamps.unwrap_or(false) {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(dir_times, BM_SETCHECK, Some(WPARAM(check)), Some(LPARAM(0)));
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!(
            "settings-file-operations-preserve-dir-timestamps-description"
        ))
        .rect(
            DIR_TIMES_DESC.0,
            DIR_TIMES_DESC.1,
            DIR_TIMES_DESC.2,
            DIR_TIMES_DESC.3,
        )
        .id(ID_TIMESTAMPS_DIR_TIMES_DESC)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-timestamps-tolerance-label"))
        .rect(
            TOLERANCE_LABEL.0,
            TOLERANCE_LABEL.1,
            TOLERANCE_LABEL.2,
            TOLERANCE_LABEL.3,
        )
        .id(ID_TIMESTAMPS_TOLERANCE_LABEL)
        .build()?;

    let tolerance = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&number_text(file_operations.timestamp_tolerance_secs))
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WINDOW_STYLE(ES_NUMBER as u32)
                | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        )
        .rect(
            TOLERANCE_EDIT.0,
            TOLERANCE_EDIT.1,
            TOLERANCE_EDIT.2,
            TOLERANCE_EDIT.3,
        )
        .id(ID_TIMESTAMPS_TOLERANCE_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-timestamps-tolerance-description"))
        .rect(
            TOLERANCE_DESC.0,
            TOLERANCE_DESC.1,
            TOLERANCE_DESC.2,
            TOLERANCE_DESC.3,
        )
        .id(ID_TIMESTAMPS_TOLERANCE_DESC)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(TimestampsPanel {
        container: parent,
        dir_times,
        tolerance,
    }))
}

impl SettingsPanel for TimestampsPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write（`SettingsPanel::write_to_config` の規約）。アクセス権のキーは
        // `panel_file_operations` が持つので、ここでは触らない。
        let mut file_operations = config.file_operations.clone().unwrap_or_default();
        file_operations.preserve_dir_timestamps = Some(is_checked(self.dir_times));
        file_operations.timestamp_tolerance_secs = clamp_tolerance(read_number(self.tolerance));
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
            for (id, rect) in [
                (ID_TIMESTAMPS_DIR_TIMES_DESC, DIR_TIMES_DESC),
                (ID_TIMESTAMPS_TOLERANCE_LABEL, TOLERANCE_LABEL),
                (ID_TIMESTAMPS_TOLERANCE_DESC, TOLERANCE_DESC),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        place(self.dir_times, DIR_TIMES);
        place(self.tolerance, TOLERANCE_EDIT);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::timestamp_tolerance::{DEFAULT_TOLERANCE_SECS, TimestampTolerance};

    /// 空欄は「キーを書かない」＝既定。`0` は**書く**——厳密比較は既定とは別の選択なので、
    /// 同じ `None` へ畳むと利用者が選べなくなる。
    #[test]
    fn an_empty_field_is_absent_but_zero_is_saved() {
        assert_eq!(clamp_tolerance(None), None);
        assert_eq!(clamp_tolerance(Some(0)), Some(0));
        assert_eq!(
            TimestampTolerance::from_config_secs(clamp_tolerance(None)).as_secs(),
            DEFAULT_TOLERANCE_SECS
        );
        assert_eq!(
            TimestampTolerance::from_config_secs(clamp_tolerance(Some(0))),
            TimestampTolerance::STRICT
        );
    }

    /// 保存する値も上限でクランプする。保存値と実際に効く値がずれると、設定を見ても挙動が
    /// 説明できない（#1420 と同じ形）。
    #[test]
    fn the_saved_value_is_clamped_like_the_resolved_one() {
        assert_eq!(clamp_tolerance(Some(u32::MAX)), Some(MAX_TOLERANCE_SECS));
        assert_eq!(
            clamp_tolerance(Some(MAX_TOLERANCE_SECS)),
            Some(MAX_TOLERANCE_SECS)
        );
        assert_eq!(clamp_tolerance(Some(3600)), Some(3600));
    }

    /// 初期表示は保存値そのまま。空欄と `0` を見分けられないと、開いて閉じるだけで
    /// 厳密比較が既定へ戻る。
    #[test]
    fn the_field_shows_the_saved_value_verbatim() {
        assert_eq!(number_text(None), "");
        assert_eq!(number_text(Some(0)), "0");
        assert_eq!(number_text(Some(3600)), "3600");
    }
}
