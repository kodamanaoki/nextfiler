//! 「一般 > 自動更新」パネル（#1375）。ディレクトリ監視の効き方を調整する。
//!
//! ここで扱うのは**保存する 4 つ**だけで、自動更新の一時停止はセッション限りの状態なので
//! 出さない（表示メニューの「自動更新」から切り替える）。止めたまま再起動できてしまうと、
//! 一覧が黙って古いまま出続けるため保存しない。
//!
//! 4 つ目（#1991・表示中のフォルダーが消えたときにタブを閉じるか）だけはチューニングではなく
//! **動作の選択**。それでもここに置くのは、消えたフォルダーを畳む機構そのものが自動更新の
//! 一部だからで、一時停止中は既定・close-tab のどちらを選んでも何も起きない。
//!
//! 空欄は「既定」を意味する。数値は読み書きの両方で
//! [`watch_tuning`](crate::application::watch_tuning) の同じ定数へクランプする——保存値と
//! 実際に効く値がずれると、設定を見ても挙動が説明できなくなる（#1420 と同じ形）。

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_MULTILINE, ES_NUMBER, ES_WANTRETURN, GetWindowTextLengthW, GetWindowTextW,
    SendMessageW, WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::w;

use crate::application::watch_tuning::{MAX_DEBOUNCE_MS, MIN_DEBOUNCE_MS};
use crate::domain::config::{
    AppConfig as Config, WATCH_ON_FOLDER_GONE_ANCESTOR, WATCH_ON_FOLDER_GONE_CLOSE_TAB,
};
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はパネルごとに 100 番台の帯を分ける（1300 番台は設定の書き出し/読み込み）。
pub const ID_WATCH_DESC_LABEL: i32 = 1400;
pub const ID_WATCH_DEBOUNCE_LABEL: i32 = 1401;
pub const ID_WATCH_DEBOUNCE_EDIT: i32 = 1402;
pub const ID_WATCH_MAX_ITEMS_LABEL: i32 = 1403;
pub const ID_WATCH_MAX_ITEMS_EDIT: i32 = 1404;
pub const ID_WATCH_EXCLUDES_LABEL: i32 = 1405;
pub const ID_WATCH_EXCLUDES_EDIT: i32 = 1406;
pub const ID_WATCH_CLOSE_TAB_CHECK: i32 = 1407;

// 行送りは 96dpi 換算で 20px（144dpi 実測 30px、#867）。
//
// 説明は **4 行ぶん**取る。3 行ぶん（68）で切ったところ、実機の日本語で 4 行目
//（「…使ってください（保存されません）。」）が枠の下端で切れ、次のラベルに食い込んだ
// （migemo パネルが #867 で踏んだのと同じ見積もり誤り）。文言のほうも短くしてあるが、
// 高さは**最も嵩む言語**で決める——英語は 1 行あたりの文字数が多いぶん行数が増えやすい。
const DESC: (i32, i32, i32, i32) = (16, 12, 460, 88);
const DEBOUNCE_LABEL: (i32, i32, i32, i32) = (16, 108, 460, 20);
const DEBOUNCE_EDIT: (i32, i32, i32, i32) = (16, 130, 120, 24);
const MAX_ITEMS_LABEL: (i32, i32, i32, i32) = (16, 162, 460, 20);
const MAX_ITEMS_EDIT: (i32, i32, i32, i32) = (16, 184, 120, 24);
// **2 行ぶん取る**（`BS_MULTILINE` 付き）。文言はチェックボックスの箱ぶん（約 20px）狭い幅に
// 流し込まれるので、日本語でも英語でも 460 の 1 行には収まらない。1 行ぶんで切ると 2 行目が
// 黙って消える（#1384 で踏んだのと同じ見積もり誤り）。高さは**最も嵩む言語**で決める。
const CLOSE_TAB_CHECK: (i32, i32, i32, i32) = (16, 216, 460, 40);
const EXCLUDES_LABEL: (i32, i32, i32, i32) = (16, 264, 460, 40);
// 1 行 1 パターンの複数行入力。OK/キャンセルの領域（446）の手前で止める。#1991 の 1 行を
// 足したぶん、ここの高さを 180 → 132 へ詰めた。
const EXCLUDES_EDIT: (i32, i32, i32, i32) = (16, 308, 460, 132);

const ALL_IDS: [i32; 8] = [
    ID_WATCH_DESC_LABEL,
    ID_WATCH_DEBOUNCE_LABEL,
    ID_WATCH_DEBOUNCE_EDIT,
    ID_WATCH_MAX_ITEMS_LABEL,
    ID_WATCH_MAX_ITEMS_EDIT,
    ID_WATCH_CLOSE_TAB_CHECK,
    ID_WATCH_EXCLUDES_LABEL,
    ID_WATCH_EXCLUDES_EDIT,
];

/// チェックボックスの生成と読み取りに使う Win32 定数（`panel_display` と同じ値）。
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BS_MULTILINE: u32 = 0x2000;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// 自動更新カテゴリのパネル。
pub struct WatchPanel {
    container: HWND,
    debounce: HWND,
    max_items: HWND,
    close_tab: HWND,
    excludes: HWND,
}

/// 数値入力欄に出す初期値。`None`（既定のまま）は空欄。
fn number_text(value: Option<impl ToString>) -> String {
    value.map(|v| v.to_string()).unwrap_or_default()
}

/// 除外パターンを 1 行 1 件のテキストにする。`EDIT` の複数行は CRLF 区切り。
fn excludes_to_text(excludes: Option<&Vec<String>>) -> String {
    excludes.map(|v| v.join("\r\n")).unwrap_or_default()
}

/// 1 行 1 件のテキストを除外パターンの配列へ戻す。空行と前後の空白は落とす。
///
/// 空になっても `Some(vec![])` を書き出す。`None` にすると
/// `skip_serializing_if = "Option::is_none"` でキーごと消え、「全部消した」のか
/// 「一度も書いていない」のかが区別できなくなる。
fn text_to_excludes(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// 数値入力欄を読む。空欄は `None`（既定のまま）、数値として読めない入力も `None` に倒す。
///
/// `ES_NUMBER` が数字以外の入力を弾くので、ここへ来る非数値は事実上「空欄」と
/// 桁あふれ（`u32`/`usize` の範囲外）だけ。桁あふれを既定へ倒すのは、
/// **入力を捨てて既定で動く**ほうが、途中まで読んだ数字で動くより説明が付くため。
fn read_number<T: std::str::FromStr>(hwnd: HWND) -> Option<T> {
    let text = read_edit(hwnd);
    if text.is_empty() {
        return None;
    }
    text.parse::<T>().ok()
}

/// 自動更新パネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let watch = config.watch.clone().unwrap_or_default();

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-watch-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_WATCH_DESC_LABEL)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!(
            "settings-watch-debounce-label",
            min = MIN_DEBOUNCE_MS.to_string(),
            max = MAX_DEBOUNCE_MS.to_string()
        ))
        .rect(
            DEBOUNCE_LABEL.0,
            DEBOUNCE_LABEL.1,
            DEBOUNCE_LABEL.2,
            DEBOUNCE_LABEL.3,
        )
        .id(ID_WATCH_DEBOUNCE_LABEL)
        .build()?;

    let debounce = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&number_text(watch.debounce_ms))
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WINDOW_STYLE(ES_NUMBER as u32)
                | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        )
        .rect(
            DEBOUNCE_EDIT.0,
            DEBOUNCE_EDIT.1,
            DEBOUNCE_EDIT.2,
            DEBOUNCE_EDIT.3,
        )
        .id(ID_WATCH_DEBOUNCE_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-watch-max-items-label"))
        .rect(
            MAX_ITEMS_LABEL.0,
            MAX_ITEMS_LABEL.1,
            MAX_ITEMS_LABEL.2,
            MAX_ITEMS_LABEL.3,
        )
        .id(ID_WATCH_MAX_ITEMS_LABEL)
        .build()?;

    let max_items = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&number_text(watch.max_items))
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WINDOW_STYLE(ES_NUMBER as u32)
                | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        )
        .rect(
            MAX_ITEMS_EDIT.0,
            MAX_ITEMS_EDIT.1,
            MAX_ITEMS_EDIT.2,
            MAX_ITEMS_EDIT.3,
        )
        .id(ID_WATCH_MAX_ITEMS_EDIT)
        .build()?;

    // **生成順がそのまま Tab 順**（メインループに `IsDialogMessage` が無く、順序は z オーダー）
    // なので、除外のラベルより前に作る。
    let close_tab = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-watch-close-tab-label"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX) | WINDOW_STYLE(BS_MULTILINE))
        .rect(
            CLOSE_TAB_CHECK.0,
            CLOSE_TAB_CHECK.1,
            CLOSE_TAB_CHECK.2,
            CLOSE_TAB_CHECK.3,
        )
        .id(ID_WATCH_CLOSE_TAB_CHECK)
        .build()?;

    // #1991: 既定はオフ。`[watch]` セクションが無い旧 config も未チェックで開く。
    unsafe {
        SendMessageW(
            close_tab,
            BM_SETCHECK,
            Some(WPARAM(if config.closes_tab_when_folder_gone() {
                BST_CHECKED
            } else {
                BST_UNCHECKED
            })),
            Some(LPARAM(0)),
        );
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-watch-excludes-label"))
        .rect(
            EXCLUDES_LABEL.0,
            EXCLUDES_LABEL.1,
            EXCLUDES_LABEL.2,
            EXCLUDES_LABEL.3,
        )
        .id(ID_WATCH_EXCLUDES_LABEL)
        .build()?;

    let excludes = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&excludes_to_text(watch.excludes.as_ref()))
        // ES_WANTRETURN が無いと Enter が既定ボタン（OK）へ行き、改行を入れられない。
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WS_VSCROLL
                | WINDOW_STYLE(ES_MULTILINE as u32)
                | WINDOW_STYLE(ES_WANTRETURN as u32),
        )
        .rect(
            EXCLUDES_EDIT.0,
            EXCLUDES_EDIT.1,
            EXCLUDES_EDIT.2,
            EXCLUDES_EDIT.3,
        )
        .id(ID_WATCH_EXCLUDES_EDIT)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(WatchPanel {
        container: parent,
        debounce,
        max_items,
        close_tab,
        excludes,
    }))
}

impl SettingsPanel for WatchPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write（`SettingsPanel::write_to_config` の規約）。今は `[watch]` を触る
        // パネルがここだけで全フィールドを持つが、丸ごと組み直す形にしておくと、後で
        // このパネルに出さないフィールドが増えたとき OK を押すだけで黙って消える。
        let mut watch = config.watch.clone().unwrap_or_default();
        // 保存値と実際に効く値を揃えるため、ここでもクランプする（読み出し側の
        // `WatchTuning::from_config` と同じ定数を見る）。手で書いた config を守るために
        // 読み出し側のクランプも残す。
        watch.debounce_ms =
            read_number::<u32>(self.debounce).map(|ms| ms.clamp(MIN_DEBOUNCE_MS, MAX_DEBOUNCE_MS));
        watch.max_items = read_number::<usize>(self.max_items);
        watch.excludes = Some(text_to_excludes(&read_edit(self.excludes)));
        // 既定側も明示的に書き出す（#1991）。書かないと、閉じるのを切ったつもりが `None` へ
        // 戻らず `"close-tab"` のまま残る（#1261 / #1712 と同じ理由）。
        watch.on_folder_gone = Some(
            if is_checked(self.close_tab) {
                WATCH_ON_FOLDER_GONE_CLOSE_TAB
            } else {
                WATCH_ON_FOLDER_GONE_ANCESTOR
            }
            .to_string(),
        );
        config.watch = Some(watch);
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
                (ID_WATCH_DESC_LABEL, DESC),
                (ID_WATCH_DEBOUNCE_LABEL, DEBOUNCE_LABEL),
                (ID_WATCH_MAX_ITEMS_LABEL, MAX_ITEMS_LABEL),
                (ID_WATCH_EXCLUDES_LABEL, EXCLUDES_LABEL),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        place(self.debounce, DEBOUNCE_EDIT);
        place(self.max_items, MAX_ITEMS_EDIT);
        place(self.close_tab, CLOSE_TAB_CHECK);
        place(self.excludes, EXCLUDES_EDIT);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }
}

/// チェックボックスが入っているか。
fn is_checked(hwnd: HWND) -> bool {
    let checked =
        unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
    checked == BST_CHECKED
}

/// エディットのテキストを前後の空白を落として読み取る。空欄は空文字列。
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::watch_tuning::{DEFAULT_DEBOUNCE_MS, WatchTuning};
    use crate::domain::config::WatchConfig;
    use std::time::Duration;

    /// 空欄は「既定のまま」。0 やその他の値を書き込むと、未設定の意味が失われる。
    #[test]
    fn blank_fields_mean_default() {
        assert_eq!(number_text(None::<u32>), "");
        assert_eq!(excludes_to_text(None), "");
        assert!(text_to_excludes("").is_empty());
    }

    /// 除外パターンは 1 行 1 件で往復する。空行と前後の空白は落とす。
    #[test]
    fn excludes_round_trip_one_per_line() {
        let list = vec![r"\\server\share".to_string(), r"Z:\*".to_string()];
        let text = excludes_to_text(Some(&list));
        assert_eq!(text, "\\\\server\\share\r\nZ:\\*");
        assert_eq!(text_to_excludes(&text), list);
        assert_eq!(
            text_to_excludes("  Z:\\*  \r\n\r\n   \r\nC:\\tmp"),
            vec![r"Z:\*".to_string(), r"C:\tmp".to_string()]
        );
    }

    /// パネルが書き出した値をそのまま解決器へ通すと、**画面で見た値がそのまま効く**。
    ///
    /// クランプを片側だけに置くと、保存された 99999 が実際には 10000 で効く、という
    /// 説明の付かない状態になる（#1420 と同じ形）。ここは書き出し側のクランプが
    /// 読み出し側と同じ定数を見ていることを、値の往復で固定する。
    #[test]
    fn written_debounce_is_the_effective_debounce() {
        for (typed, expected) in [
            (Some(0u32), MIN_DEBOUNCE_MS),
            (Some(400), 400),
            (Some(MAX_DEBOUNCE_MS + 1), MAX_DEBOUNCE_MS),
            (None, DEFAULT_DEBOUNCE_MS),
        ] {
            let written = typed.map(|ms| ms.clamp(MIN_DEBOUNCE_MS, MAX_DEBOUNCE_MS));
            let config = Config {
                watch: Some(WatchConfig {
                    debounce_ms: written,
                    ..Default::default()
                }),
                ..Default::default()
            };
            assert_eq!(
                WatchTuning::from_config(&config).debounce(),
                Duration::from_millis(expected as u64),
                "入力 {typed:?} が保存値 {written:?} を経て {expected}ms で効くこと"
            );
        }
    }

    /// コントロールが縦に重ならず、ボタン領域より上に収まっている（#867 / migemo と同型）。
    #[test]
    fn controls_do_not_overlap_and_fit_above_the_buttons() {
        use crate::presentation::dialogs::settings_dialog::layout::BUTTON_AREA_TOP;

        let rows = [
            ("説明", DESC),
            ("デバウンスのラベル", DEBOUNCE_LABEL),
            ("デバウンスの入力", DEBOUNCE_EDIT),
            ("閾値のラベル", MAX_ITEMS_LABEL),
            ("閾値の入力", MAX_ITEMS_EDIT),
            ("タブを閉じるチェック", CLOSE_TAB_CHECK),
            ("除外のラベル", EXCLUDES_LABEL),
            ("除外の入力", EXCLUDES_EDIT),
        ];
        for pair in rows.windows(2) {
            let (upper_name, upper) = pair[0];
            let (lower_name, lower) = pair[1];
            assert!(
                upper.1 + upper.3 <= lower.1,
                "{upper_name}（y={}..{}）が {lower_name}（y={}）に食い込んでいる",
                upper.1,
                upper.1 + upper.3,
                lower.1
            );
        }

        let bottom = EXCLUDES_EDIT.1 + EXCLUDES_EDIT.3;
        assert!(
            bottom <= BUTTON_AREA_TOP,
            "最下端 {bottom} が OK/キャンセルの領域（{BUTTON_AREA_TOP}）へはみ出している"
        );
    }
}
