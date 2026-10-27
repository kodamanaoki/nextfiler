//! 「外部アプリ > エディター」パネル（#1490）。`E` で開くエディターと、複数選択時の扱いを決める。
//!
//! 保持するのは実行ファイルのパスではなく**コマンドラインの前置き**で、規約はビューアー
//! （#855）とまったく同じ——「参照…」の扱いと入力欄の読み取りは
//! [`executable_prefix`](super::executable_prefix) を共有する。
//!
//! 複数選択の選択肢は [`MODES`] が単一ソースで、`write_to_config` はそこから引いた
//! [`EditorMultiple::as_config_value`] を書く。並び順と config 文字列を別々に書くと、
//! 選択肢を 1 つ挟んだ瞬間に保存値がずれる（`panel_icons` と同じ形）。

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_NUMBER, SendMessageW, SetWindowTextW, WINDOW_STYLE, WS_BORDER, WS_CHILD,
    WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::{
    AppConfig as Config, DEFAULT_LAUNCH_CONFIRM_THRESHOLD, EditorMultiple,
    MAX_LAUNCH_CONFIRM_THRESHOLD,
};
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use super::executable_prefix::{browse_executable, quote_if_needed, read_edit};
use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はパネルごとに帯を分ける（1700 番台までが使用中）。
pub const ID_EDITOR_DESC_LABEL: i32 = 1800;
pub const ID_EDITOR_COMMAND_LABEL: i32 = 1801;
pub const ID_EDITOR_COMMAND_EDIT: i32 = 1802;
pub const ID_EDITOR_BTN_BROWSE: i32 = 1803;
pub const ID_EDITOR_MULTIPLE_LABEL: i32 = 1804;
pub const ID_EDITOR_MULTIPLE_COMBO: i32 = 1805;
pub const ID_EDITOR_THRESHOLD_LABEL: i32 = 1806;
pub const ID_EDITOR_THRESHOLD_EDIT: i32 = 1807;

const CBS_DROPDOWNLIST: u32 = 0x0003;
const CB_ADDSTRING: u32 = 0x0143;
const CB_SETCURSEL: u32 = 0x014E;
const CB_GETCURSEL: u32 = 0x0147;

/// コンボの並び（**単一ソース**）。表示名も保存値もここから導く。
const MODES: [EditorMultiple; 3] = [
    EditorMultiple::Focused,
    EditorMultiple::Together,
    EditorMultiple::Separate,
];

/// 選択肢 1 つの表示名。
///
/// **並び順とは独立に、値そのものから引く。** 表示名を [`MODES`] とは別の配列に書き並べると、
/// 片方の順序を入れ替えた瞬間にラベルと保存値が入れ違い、しかも「index ↔ config 文字列の
/// 往復」テストは両方が同じ配列由来なので緑のまま通る（`panel_icons` が変異検証で踏んだ形）。
fn mode_label(mode: EditorMultiple) -> String {
    match mode {
        EditorMultiple::Focused => crate::fl!("settings-editor-multiple-focused"),
        EditorMultiple::Together => crate::fl!("settings-editor-multiple-together"),
        EditorMultiple::Separate => crate::fl!("settings-editor-multiple-separate"),
    }
}

// 行送りは 96dpi 換算で 20px（144dpi 実測 30px）。説明は 4 行ぶん取る。
const DESC: (i32, i32, i32, i32) = (16, 12, 460, 88);
const COMMAND_LABEL: (i32, i32, i32, i32) = (16, 108, 200, 20);
const COMMAND_EDIT: (i32, i32, i32, i32) = (16, 132, 356, 24);
// 入力欄の右隣。16 + 356 + 8 = 380（右端は入力欄と揃えて 476）。
const BROWSE: (i32, i32, i32, i32) = (380, 132, 96, 24);
const MULTIPLE_LABEL: (i32, i32, i32, i32) = (16, 168, 460, 40);
// コンボは高さにドロップダウンぶんを含める（`CBS_DROPDOWNLIST` の慣例。閉じた高さは自動）。
const MULTIPLE_COMBO: (i32, i32, i32, i32) = (16, 212, 300, 200);
const THRESHOLD_LABEL: (i32, i32, i32, i32) = (16, 244, 460, 40);
const THRESHOLD_EDIT: (i32, i32, i32, i32) = (16, 288, 120, 24);

const ALL_IDS: [i32; 8] = [
    ID_EDITOR_DESC_LABEL,
    ID_EDITOR_COMMAND_LABEL,
    ID_EDITOR_COMMAND_EDIT,
    ID_EDITOR_BTN_BROWSE,
    ID_EDITOR_MULTIPLE_LABEL,
    ID_EDITOR_MULTIPLE_COMBO,
    ID_EDITOR_THRESHOLD_LABEL,
    ID_EDITOR_THRESHOLD_EDIT,
];

/// エディターカテゴリのパネル。
pub struct EditorPanel {
    container: HWND,
    command: HWND,
    multiple: HWND,
    threshold: HWND,
}

/// 保存済みのモード文字列をコンボの選択 index にする。未知の文字列は既定へ倒れる
/// （[`EditorMultiple::from_config_value`] と同じ扱い）。
fn mode_index(mode: Option<&str>) -> usize {
    let resolved = EditorMultiple::from_config_value(mode);
    MODES.iter().position(|m| *m == resolved).unwrap_or(0)
}

/// 確認閾値の入力欄に出す初期値。`None`（既定のまま）は空欄。
fn threshold_text(value: Option<i64>) -> String {
    value.map(|v| v.to_string()).unwrap_or_default()
}

/// 入力された閾値を保存値へ丸める。空欄は `None`（＝既定）。
///
/// 保存値と実際に効く値を揃えるため、書き出し側でもクランプする
/// （[`AppConfig::editor_confirm_threshold`](Config::editor_confirm_threshold) と同じ上限）。
/// 手で書いた config を守るために読み出し側のクランプも残す。
///
/// `write_to_config` の中に直接書かず関数へ出してあるのは、`write_to_config` が HWND を要求して
/// テストから呼べないため。中に置いたままだとテスト側で丸め方を書き写すことになり、
/// **実装のクランプを外しても書き写しのほうが緑を出し続ける**（`panel_icons` が変異検証で
/// 踏んだ形）。
fn clamp_threshold(typed: Option<i64>) -> Option<i64> {
    typed.map(|count| count.clamp(0, MAX_LAUNCH_CONFIRM_THRESHOLD))
}

/// エディターパネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let editor = config.editor.clone().unwrap_or_default();

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-editor-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_EDITOR_DESC_LABEL)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-editor-command-label"))
        .rect(
            COMMAND_LABEL.0,
            COMMAND_LABEL.1,
            COMMAND_LABEL.2,
            COMMAND_LABEL.3,
        )
        .id(ID_EDITOR_COMMAND_LABEL)
        .build()?;

    let command = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(editor.command.as_deref().unwrap_or_default())
        // ES_AUTOHSCROLL: 長いパス + 引数を横スクロールで入力・表示できるようにする。
        .style(WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
        .rect(
            COMMAND_EDIT.0,
            COMMAND_EDIT.1,
            COMMAND_EDIT.2,
            COMMAND_EDIT.3,
        )
        .id(ID_EDITOR_COMMAND_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-editor-browse"))
        .rect(BROWSE.0, BROWSE.1, BROWSE.2, BROWSE.3)
        .id(ID_EDITOR_BTN_BROWSE)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-editor-multiple-label"))
        .rect(
            MULTIPLE_LABEL.0,
            MULTIPLE_LABEL.1,
            MULTIPLE_LABEL.2,
            MULTIPLE_LABEL.3,
        )
        .id(ID_EDITOR_MULTIPLE_LABEL)
        .build()?;

    let multiple = ControlBuilder::new(parent, dpi)
        .class(w!("COMBOBOX"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(CBS_DROPDOWNLIST))
        .rect(
            MULTIPLE_COMBO.0,
            MULTIPLE_COMBO.1,
            MULTIPLE_COMBO.2,
            MULTIPLE_COMBO.3,
        )
        .id(ID_EDITOR_MULTIPLE_COMBO)
        .build()?;

    // 表示名は `MODES` の並び順で入れる（`write_to_config` が index で引き直す）。
    for label in MODES.map(mode_label) {
        let wide: Vec<u16> = label.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            SendMessageW(
                multiple,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
        }
    }
    unsafe {
        SendMessageW(
            multiple,
            CB_SETCURSEL,
            Some(WPARAM(mode_index(editor.multiple.as_deref()))),
            Some(LPARAM(0)),
        );
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!(
            "settings-editor-threshold-label",
            default = DEFAULT_LAUNCH_CONFIRM_THRESHOLD.to_string()
        ))
        .rect(
            THRESHOLD_LABEL.0,
            THRESHOLD_LABEL.1,
            THRESHOLD_LABEL.2,
            THRESHOLD_LABEL.3,
        )
        .id(ID_EDITOR_THRESHOLD_LABEL)
        .build()?;

    let threshold = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&threshold_text(editor.confirm_threshold))
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WINDOW_STYLE(ES_NUMBER as u32)
                | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        )
        .rect(
            THRESHOLD_EDIT.0,
            THRESHOLD_EDIT.1,
            THRESHOLD_EDIT.2,
            THRESHOLD_EDIT.3,
        )
        .id(ID_EDITOR_THRESHOLD_EDIT)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(EditorPanel {
        container: parent,
        command,
        multiple,
        threshold,
    }))
}

impl SettingsPanel for EditorPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write（`SettingsPanel::write_to_config` の規約）。
        let mut editor = config.editor.clone().unwrap_or_default();
        // 空欄も `Some("")` として書き出す。`None` へ畳むと serde の
        // `skip_serializing_if` でキーごと消え、**旧 config の値が残ったまま**になる
        // （「指定を消したのに E がまだそのアプリで開く」）。未指定の判定は
        // `AppConfig::editor_command` が空白トリムで一元的に行う。
        editor.command = Some(read_edit(self.command));
        let index = unsafe {
            SendMessageW(
                self.multiple,
                CB_GETCURSEL,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            )
            .0
        };
        let mode = usize::try_from(index)
            .ok()
            .and_then(|i| MODES.get(i))
            .copied()
            .unwrap_or_default();
        editor.multiple = Some(mode.as_config_value().to_string());
        editor.confirm_threshold = clamp_threshold(read_number(self.threshold));
        config.editor = Some(editor);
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
                (ID_EDITOR_DESC_LABEL, DESC),
                (ID_EDITOR_COMMAND_LABEL, COMMAND_LABEL),
                (ID_EDITOR_BTN_BROWSE, BROWSE),
                (ID_EDITOR_MULTIPLE_LABEL, MULTIPLE_LABEL),
                (ID_EDITOR_THRESHOLD_LABEL, THRESHOLD_LABEL),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        place(self.command, COMMAND_EDIT);
        place(self.multiple, MULTIPLE_COMBO);
        place(self.threshold, THRESHOLD_EDIT);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }

    fn forwards_commands(&self) -> bool {
        true
    }

    fn on_command(&self, window: HWND, id: i32, _code: u32) -> bool {
        if id != ID_EDITOR_BTN_BROWSE {
            return false;
        }
        if let Some(path) = browse_executable(window, &crate::fl!("settings-editor-browse-title")) {
            let text: Vec<u16> = quote_if_needed(&path)
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                let _ = SetWindowTextW(self.command, windows::core::PCWSTR(text.as_ptr()));
            }
        }
        true
    }
}

/// 数値入力欄を読む。空欄は `None`（既定のまま）、数値として読めない入力も `None` に倒す。
///
/// `ES_NUMBER` が数字以外の入力を弾くので、ここへ来る非数値は事実上「空欄」と桁あふれだけ。
/// 桁あふれを既定へ倒すのは、**入力を捨てて既定で動く**ほうが、途中まで読んだ数字で動くより
/// 説明が付くため（`panel_icons` / `panel_watch` と同じ判断）。
fn read_number(hwnd: HWND) -> Option<i64> {
    let text = read_edit(hwnd);
    if text.is_empty() {
        return None;
    }
    text.parse::<i64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::EditorConfig;

    /// コンボの並びと config 文字列の往復。選択肢を挟んでも保存値がずれない。
    ///
    /// 表示名は `MODES` とは別に `match` で引いているので、この往復が通ることと
    /// 「ラベルが値に対応していること」は独立している（`panel_icons` の教訓）。
    #[test]
    fn the_combo_index_round_trips_through_the_config_value() {
        for (index, mode) in MODES.iter().enumerate() {
            assert_eq!(
                mode_index(Some(mode.as_config_value())),
                index,
                "{mode:?} は index {index} に対応すべき"
            );
        }
    }

    /// 未設定・未知の文字列は既定（カーソル行 1 件）の index へ倒れる。
    ///
    /// **設定を触っていない環境の挙動が変わらない**ことが、この行の受け入れ条件そのもの。
    #[test]
    fn unknown_and_missing_values_fall_back_to_the_default_index() {
        let default_index = MODES
            .iter()
            .position(|m| *m == EditorMultiple::default())
            .expect("既定が並びに含まれること");
        assert_eq!(mode_index(None), default_index);
        assert_eq!(mode_index(Some("")), default_index);
        assert_eq!(mode_index(Some("parallel")), default_index);
    }

    /// 閾値は書き出し側でもクランプする。空欄は「既定のまま」で、`0` は「確認しない」。
    ///
    /// `0` を下限へ丸めないのは、それが利用者の明示的な「確認を出すな」だから
    /// （`panel_icons` のタイムアウトと同じ扱い）。
    #[test]
    fn the_threshold_is_clamped_on_write() {
        assert_eq!(clamp_threshold(None), None, "空欄は既定のまま");
        assert_eq!(clamp_threshold(Some(0)), Some(0), "0 は確認しない");
        assert_eq!(clamp_threshold(Some(25)), Some(25));
        assert_eq!(
            clamp_threshold(Some(-5)),
            Some(0),
            "負値は 0（確認しない）へ寄せる"
        );
        assert_eq!(
            clamp_threshold(Some(MAX_LAUNCH_CONFIRM_THRESHOLD + 1)),
            Some(MAX_LAUNCH_CONFIRM_THRESHOLD)
        );
    }

    /// パネルが書き出す前置きは空欄でも `Some("")`。`None` にすると
    /// `skip_serializing_if = "Option::is_none"` でキーごと消え、旧 config の指定が
    /// 生き残る（＝設定で消したのに `E` がまだそのアプリで開く）。
    #[test]
    fn cleared_command_is_written_as_empty_not_absent() {
        let mut config = Config {
            editor: Some(EditorConfig {
                command: Some("code.exe".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };

        // 入力欄を空にした状態の書き出しを、コントロールを作らずに再現する。
        let mut editor = config.editor.clone().unwrap_or_default();
        editor.command = Some(String::new());
        config.editor = Some(editor);

        assert_eq!(config.editor.as_ref().unwrap().command.as_deref(), Some(""));
        assert_eq!(
            config.editor_command(),
            None,
            "空文字列は未指定として解決されるべき"
        );
    }
}
