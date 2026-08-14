//! 「一般 > アイコン」パネル（#1374）。アイコン取得の速度と品質のトレードオフを選ぶ。
//!
//! 空欄は「既定」を意味する。数値は読み書きの両方で
//! [`icon_tuning`](crate::application::icon_tuning) の同じ定数へクランプする——保存値と
//! 実際に効く値がずれると、設定を見ても挙動が説明できなくなる（#1420 / #1375 と同じ形）。
//!
//! モードの選択肢はコンボの並び順ではなく [`MODES`] が単一ソースで、`write_to_config` は
//! そこから引いた [`IconMode::as_config_str`] を書く。並び順と config 文字列を別々に書くと、
//! 選択肢を 1 つ挟んだ瞬間に保存値がずれる（#1344 と同じ形）。

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_MULTILINE, ES_NUMBER, ES_WANTRETURN, GetWindowTextLengthW, GetWindowTextW,
    SendMessageW, WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::w;

use crate::application::icon_tuning::{IconMode, MAX_TIMEOUT_MS, MIN_TIMEOUT_MS};
use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はパネルごとに 100 番台の帯を分ける（1400 番台は自動更新）。
pub const ID_ICONS_DESC_LABEL: i32 = 1500;
pub const ID_ICONS_MODE_LABEL: i32 = 1501;
pub const ID_ICONS_MODE_COMBO: i32 = 1502;
pub const ID_ICONS_TIMEOUT_LABEL: i32 = 1503;
pub const ID_ICONS_TIMEOUT_EDIT: i32 = 1504;
pub const ID_ICONS_EXTENSIONS_LABEL: i32 = 1505;
pub const ID_ICONS_EXTENSIONS_EDIT: i32 = 1506;

const CBS_DROPDOWNLIST: u32 = 0x0003;
const CB_ADDSTRING: u32 = 0x0143;
const CB_SETCURSEL: u32 = 0x014E;
const CB_GETCURSEL: u32 = 0x0147;

/// コンボの並び（**単一ソース**）。表示名も保存値もここから導く。
const MODES: [IconMode; 3] = [IconMode::Normal, IconMode::NetworkSimple, IconMode::Simple];

/// モード 1 つの表示名。
///
/// **並び順とは独立に、モードそのものから引く。** 表示名を [`MODES`] とは別の配列に
/// 書き並べると、片方の順序を入れ替えた瞬間にラベルと保存値が入れ違い、しかも
/// 「index ↔ config 文字列の往復」テストは両方が同じ配列由来なので緑のまま通る
/// （変異検証で実際に素通りした）。`match` にしておけば取り違えは起こり得ない。
fn mode_label(mode: IconMode) -> String {
    match mode {
        IconMode::Normal => crate::fl!("settings-icons-mode-normal"),
        IconMode::NetworkSimple => crate::fl!("settings-icons-mode-network-simple"),
        IconMode::Simple => crate::fl!("settings-icons-mode-simple"),
    }
}

// 行送りは 96dpi 換算で 20px（144dpi 実測 30px、#867）。説明は 4 行ぶん取る
// （自動更新パネルが 3 行ぶんで日本語 4 行目を切ったのと同じ見積もり誤りを避ける）。
const DESC: (i32, i32, i32, i32) = (16, 12, 460, 88);
const MODE_LABEL: (i32, i32, i32, i32) = (16, 108, 460, 20);
// コンボは高さにドロップダウンぶんを含める（`CBS_DROPDOWNLIST` の慣例。閉じた高さは自動）。
const MODE_COMBO: (i32, i32, i32, i32) = (16, 130, 300, 200);
const TIMEOUT_LABEL: (i32, i32, i32, i32) = (16, 162, 460, 40);
const TIMEOUT_EDIT: (i32, i32, i32, i32) = (16, 206, 120, 24);
const EXTENSIONS_LABEL: (i32, i32, i32, i32) = (16, 238, 460, 20);
// 1 行 1 拡張子の複数行入力。OK/キャンセルの領域（446）の手前で止める。
const EXTENSIONS_EDIT: (i32, i32, i32, i32) = (16, 260, 460, 180);

const ALL_IDS: [i32; 7] = [
    ID_ICONS_DESC_LABEL,
    ID_ICONS_MODE_LABEL,
    ID_ICONS_MODE_COMBO,
    ID_ICONS_TIMEOUT_LABEL,
    ID_ICONS_TIMEOUT_EDIT,
    ID_ICONS_EXTENSIONS_LABEL,
    ID_ICONS_EXTENSIONS_EDIT,
];

/// アイコンカテゴリのパネル。
pub struct IconsPanel {
    container: HWND,
    mode: HWND,
    timeout: HWND,
    extensions: HWND,
}

/// 数値入力欄に出す初期値。`None`（既定のまま）は空欄。
fn number_text(value: Option<u32>) -> String {
    value.map(|v| v.to_string()).unwrap_or_default()
}

/// 拡張子を 1 行 1 件のテキストにする。`EDIT` の複数行は CRLF 区切り。
fn extensions_to_text(extensions: Option<&Vec<String>>) -> String {
    extensions.map(|v| v.join("\r\n")).unwrap_or_default()
}

/// 1 行 1 件のテキストを拡張子の配列へ戻す。空行と前後の空白は落とす。
///
/// 空になっても `Some(vec![])` を書き出す。`None` にすると
/// `skip_serializing_if = "Option::is_none"` でキーごと消え、「全部消した」のか
/// 「一度も書いていない」のかが区別できなくなる（自動更新パネルの除外と同じ規約）。
fn text_to_extensions(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// 入力された閾値を保存値へ丸める。
///
/// 保存値と実際に効く値を揃えるため、書き出し側でもクランプする（読み出し側の
/// [`IconTuning::from_config`](crate::application::icon_tuning::IconTuning::from_config) と
/// 同じ定数を見る）。手で書いた config を守るために読み出し側のクランプも残す。
///
/// **`0` はクランプせず素通しする。** 「無効」の表明なので、下限へ丸めると 0 と書いた利用者に
/// 50ms の閾値が効いてしまう。
///
/// `write_to_config` の中に直接書かず関数へ出してあるのは、`write_to_config` が HWND を要求して
/// テストから呼べないため。中に置いたままだとテスト側で丸め方を書き写すことになり、
/// **実装のクランプを外しても書き写しのほうが緑を出し続ける**（変異検証で実際に素通りした）。
fn clamp_timeout(typed: Option<u32>) -> Option<u32> {
    typed.map(|ms| {
        if ms == 0 {
            0
        } else {
            ms.clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS)
        }
    })
}

/// 保存済みモード文字列をコンボの選択 index にする。未知の文字列は既定（通常）へ倒れる
/// （[`IconMode::from_config_str`] と同じ扱い）。
fn mode_index(mode: Option<&str>) -> usize {
    let resolved = mode.map(IconMode::from_config_str).unwrap_or_default();
    MODES.iter().position(|m| *m == resolved).unwrap_or(0)
}

/// アイコンパネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let icons = config.icons.clone().unwrap_or_default();

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-icons-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_ICONS_DESC_LABEL)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-icons-mode-label"))
        .rect(MODE_LABEL.0, MODE_LABEL.1, MODE_LABEL.2, MODE_LABEL.3)
        .id(ID_ICONS_MODE_LABEL)
        .build()?;

    let mode = ControlBuilder::new(parent, dpi)
        .class(w!("COMBOBOX"))
        .style(WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(CBS_DROPDOWNLIST))
        .rect(MODE_COMBO.0, MODE_COMBO.1, MODE_COMBO.2, MODE_COMBO.3)
        .id(ID_ICONS_MODE_COMBO)
        .build()?;

    // 表示名は `MODES` の並び順で入れる（`write_to_config` が index で引き直す）。
    for label in MODES.map(mode_label) {
        let wide: Vec<u16> = label.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            SendMessageW(
                mode,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
        }
    }
    unsafe {
        SendMessageW(
            mode,
            CB_SETCURSEL,
            Some(WPARAM(mode_index(icons.mode.as_deref()))),
            Some(LPARAM(0)),
        );
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!(
            "settings-icons-timeout-label",
            min = MIN_TIMEOUT_MS.to_string(),
            max = MAX_TIMEOUT_MS.to_string()
        ))
        .rect(
            TIMEOUT_LABEL.0,
            TIMEOUT_LABEL.1,
            TIMEOUT_LABEL.2,
            TIMEOUT_LABEL.3,
        )
        .id(ID_ICONS_TIMEOUT_LABEL)
        .build()?;

    let timeout = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&number_text(icons.timeout_ms))
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WS_TABSTOP
                | WINDOW_STYLE(ES_NUMBER as u32)
                | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        )
        .rect(
            TIMEOUT_EDIT.0,
            TIMEOUT_EDIT.1,
            TIMEOUT_EDIT.2,
            TIMEOUT_EDIT.3,
        )
        .id(ID_ICONS_TIMEOUT_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-icons-extensions-label"))
        .rect(
            EXTENSIONS_LABEL.0,
            EXTENSIONS_LABEL.1,
            EXTENSIONS_LABEL.2,
            EXTENSIONS_LABEL.3,
        )
        .id(ID_ICONS_EXTENSIONS_LABEL)
        .build()?;

    let extensions = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&extensions_to_text(icons.simple_extensions.as_ref()))
        // ES_WANTRETURN が無いと Enter が既定ボタン（OK）へ行き、改行を入れられない。
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WS_TABSTOP
                | WS_VSCROLL
                | WINDOW_STYLE(ES_MULTILINE as u32)
                | WINDOW_STYLE(ES_WANTRETURN as u32),
        )
        .rect(
            EXTENSIONS_EDIT.0,
            EXTENSIONS_EDIT.1,
            EXTENSIONS_EDIT.2,
            EXTENSIONS_EDIT.3,
        )
        .id(ID_ICONS_EXTENSIONS_EDIT)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(IconsPanel {
        container: parent,
        mode,
        timeout,
        extensions,
    }))
}

impl SettingsPanel for IconsPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write（`SettingsPanel::write_to_config` の規約）。
        let mut icons = config.icons.clone().unwrap_or_default();
        let index =
            unsafe { SendMessageW(self.mode, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 };
        let mode = usize::try_from(index)
            .ok()
            .and_then(|i| MODES.get(i))
            .copied()
            .unwrap_or_default();
        icons.mode = Some(mode.as_config_str().to_string());
        icons.timeout_ms = clamp_timeout(read_number(self.timeout));
        icons.simple_extensions = Some(text_to_extensions(&read_edit(self.extensions)));
        config.icons = Some(icons);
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
                (ID_ICONS_DESC_LABEL, DESC),
                (ID_ICONS_MODE_LABEL, MODE_LABEL),
                (ID_ICONS_TIMEOUT_LABEL, TIMEOUT_LABEL),
                (ID_ICONS_EXTENSIONS_LABEL, EXTENSIONS_LABEL),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        place(self.mode, MODE_COMBO);
        place(self.timeout, TIMEOUT_EDIT);
        place(self.extensions, EXTENSIONS_EDIT);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }
}

/// 数値入力欄を読む。空欄は `None`（既定のまま）、数値として読めない入力も `None` に倒す。
///
/// `ES_NUMBER` が数字以外の入力を弾くので、ここへ来る非数値は事実上「空欄」と桁あふれだけ。
/// 桁あふれを既定へ倒すのは、**入力を捨てて既定で動く**ほうが、途中まで読んだ数字で動くより
/// 説明が付くため（自動更新パネルと同じ判断）。
fn read_number(hwnd: HWND) -> Option<u32> {
    let text = read_edit(hwnd);
    if text.is_empty() {
        return None;
    }
    text.parse::<u32>().ok()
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
    use crate::application::icon_tuning::{IconTuning, NeverNetwork};
    use crate::domain::config::IconConfig;
    use std::sync::Arc;
    use std::time::Duration;

    fn tuning_of(icons: IconConfig) -> IconTuning {
        IconTuning::from_config(
            &Config {
                icons: Some(icons),
                ..Default::default()
            },
            Arc::new(NeverNetwork),
        )
    }

    /// 空欄は「既定のまま」。0 やその他の値を書き込むと、未設定の意味が失われる。
    #[test]
    fn blank_fields_mean_default() {
        assert_eq!(number_text(None), "");
        assert_eq!(extensions_to_text(None), "");
        assert!(text_to_extensions("").is_empty());
    }

    /// 拡張子は 1 行 1 件で往復する。空行と前後の空白は落とす。
    #[test]
    fn extensions_round_trip_one_per_line() {
        let list = vec!["exe".to_string(), ".dll".to_string()];
        let text = extensions_to_text(Some(&list));
        assert_eq!(text, "exe\r\n.dll");
        assert_eq!(text_to_extensions(&text), list);
        assert_eq!(
            text_to_extensions("  exe  \r\n\r\n   \r\n.dll"),
            vec!["exe".to_string(), ".dll".to_string()]
        );
    }

    /// コンボの並びと config 文字列が 1 対 1 で往復する。並び順と保存値を別々に書くと、
    /// 選択肢を 1 つ挟んだ瞬間に別のモードが保存される。
    #[test]
    fn mode_index_and_config_string_round_trip() {
        for (index, mode) in MODES.iter().enumerate() {
            assert_eq!(mode_index(Some(mode.as_config_str())), index, "{mode:?}");
        }
        // 未設定・未知の文字列は先頭（通常）を選ぶ。
        assert_eq!(mode_index(None), 0);
        assert_eq!(mode_index(Some("bogus")), 0);
        assert_eq!(MODES[0], IconMode::Normal);
    }

    /// モードごとに別のラベルが出る。
    ///
    /// i18n ローダーはテストで未初期化なので [`crate::fl!`] はメッセージ ID をそのまま返す
    /// ——つまりここで比べているのは**実際に使われる i18n キー**で、`match` の腕を書き写した
    /// ときのコピペ（2 つのモードが同じキーを指す）をそのまま拾える。
    #[test]
    fn every_mode_has_its_own_label() {
        let labels: Vec<String> = MODES.iter().map(|m| mode_label(*m)).collect();
        for label in &labels {
            assert!(!label.trim().is_empty());
        }
        let unique: std::collections::BTreeSet<&String> = labels.iter().collect();
        assert_eq!(unique.len(), MODES.len(), "{labels:?}");
    }

    /// パネルが書き出した値をそのまま解決器へ通すと、**画面で見た値がそのまま効く**。
    ///
    /// クランプを片側だけに置くと、保存された 99999 が実際には 60000 で効く、という説明の
    /// 付かない状態になる（#1420 / #1375 と同じ形）。`0`（無効）が下限へ丸められないことも
    /// ここで固定する——丸めると「無効にしたはずが 50ms で効く」になる。
    #[test]
    fn written_timeout_is_the_effective_timeout() {
        for (typed, expected) in [
            (Some(0u32), None),
            (Some(1), Some(MIN_TIMEOUT_MS)),
            (Some(800), Some(800)),
            (Some(MAX_TIMEOUT_MS + 1), Some(MAX_TIMEOUT_MS)),
            (None, None),
        ] {
            let written = clamp_timeout(typed);
            let effective = tuning_of(IconConfig {
                timeout_ms: written,
                ..Default::default()
            })
            .timeout();
            assert_eq!(
                effective,
                expected.map(|ms| Duration::from_millis(ms as u64)),
                "入力 {typed:?} が保存値 {written:?} を経て {expected:?} で効くこと"
            );
        }
    }

    /// コントロールが縦に重ならず、ボタン領域より上に収まっている（#867 / 自動更新と同型）。
    ///
    /// コンボだけは高さにドロップダウンぶんを含むので、重なり判定には閉じた高さ（1 行）を使う。
    #[test]
    fn controls_do_not_overlap_and_fit_above_the_buttons() {
        use crate::presentation::dialogs::settings_dialog::layout::BUTTON_AREA_TOP;

        const COMBO_CLOSED_HEIGHT: i32 = 24;
        let rows = [
            ("説明", DESC),
            ("取得方法のラベル", MODE_LABEL),
            (
                "取得方法のコンボ",
                (
                    MODE_COMBO.0,
                    MODE_COMBO.1,
                    MODE_COMBO.2,
                    COMBO_CLOSED_HEIGHT,
                ),
            ),
            ("タイムアウトのラベル", TIMEOUT_LABEL),
            ("タイムアウトの入力", TIMEOUT_EDIT),
            ("拡張子のラベル", EXTENSIONS_LABEL),
            ("拡張子の入力", EXTENSIONS_EDIT),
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

        let bottom = EXTENSIONS_EDIT.1 + EXTENSIONS_EDIT.3;
        assert!(
            bottom <= BUTTON_AREA_TOP,
            "最下端 {bottom} が OK/キャンセルの領域（{BUTTON_AREA_TOP}）へはみ出している"
        );
    }
}
