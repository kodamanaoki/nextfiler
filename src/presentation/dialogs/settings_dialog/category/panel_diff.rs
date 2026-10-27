//! 「外部アプリ > 差分ツール」パネル（#1382）。「差分ツールで比較」が起動するコマンドを決める。
//!
//! 保持するのは実行ファイルのパスではなく**コマンドラインの前置き**で、規約はエディター
//! （#1490）・ビューアー（#855）と同じ——「参照…」の扱いと入力欄の読み取りは
//! [`executable_prefix`](super::executable_prefix) を共有する。
//!
//! 入力欄は未設定のとき空のままにする（検出した WinMerge のパスを欄へ書き込まない）。書き込むと
//! 保存のたびに「明示指定」へ化け、WinMerge を入れ替えても古いパスが残る。検出結果は欄の下の
//! ラベルに出す。検出は**パネルを作るとき 1 回**だけ（ダイアログを開くたびで足り、
//! 再描画のたびに走らせない）。

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, SetWindowTextW, WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::{AppConfig as Config, DiffConfig};
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use super::executable_prefix::{browse_executable, quote_if_needed, read_edit};
use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はパネルごとに帯を分ける。2900 番台（2900〜2999）はこのパネル専用
// （既存パネルは 2800 番台までが使用中）。
pub const ID_DIFF_DESC_LABEL: i32 = 2900;
pub const ID_DIFF_COMMAND_LABEL: i32 = 2901;
pub const ID_DIFF_COMMAND_EDIT: i32 = 2902;
pub const ID_DIFF_BTN_BROWSE: i32 = 2903;
pub const ID_DIFF_HINT_LABEL: i32 = 2904;
pub const ID_DIFF_DETECTED_LABEL: i32 = 2905;

// 行送りは 96dpi 換算で 20px。
const DESC: (i32, i32, i32, i32) = (16, 12, 460, 60);
const COMMAND_LABEL: (i32, i32, i32, i32) = (16, 80, 300, 20);
const COMMAND_EDIT: (i32, i32, i32, i32) = (16, 104, 356, 24);
// 入力欄の右隣。16 + 356 + 8 = 380（右端は入力欄と揃えて 476）。
const BROWSE: (i32, i32, i32, i32) = (380, 104, 96, 24);
const HINT_LABEL: (i32, i32, i32, i32) = (16, 136, 460, 20);
const DETECTED_LABEL: (i32, i32, i32, i32) = (16, 158, 460, 40);

const ALL_IDS: [i32; 6] = [
    ID_DIFF_DESC_LABEL,
    ID_DIFF_COMMAND_LABEL,
    ID_DIFF_COMMAND_EDIT,
    ID_DIFF_BTN_BROWSE,
    ID_DIFF_HINT_LABEL,
    ID_DIFF_DETECTED_LABEL,
];

/// 差分ツールカテゴリのパネル。
pub struct DiffPanel {
    container: HWND,
    command: HWND,
}

/// 入力欄の文字列を保存値にする。空白だけなら `None`（`[diff]` ごと書かない）。
///
/// エディターパネルのように `Some("")` を書き残さないのは、こちらは `[diff]` に値が
/// `command` 1 つしか無く、`config.diff = None` で旧 config の指定も一緒に消えるため。
/// `write_to_config` が HWND を要求してテストから呼べないので関数へ出してある。
fn diff_from_input(typed: &str) -> Option<DiffConfig> {
    let typed = typed.trim();
    (!typed.is_empty()).then(|| DiffConfig {
        command: Some(typed.to_string()),
    })
}

/// 検出結果の説明文。
fn detected_text(detected: Option<&std::path::Path>) -> String {
    match detected {
        Some(path) => crate::fl!("settings-diff-detected", path = path.display().to_string()),
        None => crate::fl!("settings-diff-not-detected"),
    }
}

/// 差分ツールパネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let diff = config.diff.clone().unwrap_or_default();
    let detected = crate::infrastructure::diff_tool::detect_winmerge();

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-diff-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_DIFF_DESC_LABEL)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-diff-command"))
        .rect(
            COMMAND_LABEL.0,
            COMMAND_LABEL.1,
            COMMAND_LABEL.2,
            COMMAND_LABEL.3,
        )
        .id(ID_DIFF_COMMAND_LABEL)
        .build()?;

    let command = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(diff.command.as_deref().unwrap_or_default())
        // ES_AUTOHSCROLL: 長いパス + 引数を横スクロールで入力・表示できるようにする。
        .style(WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
        .rect(
            COMMAND_EDIT.0,
            COMMAND_EDIT.1,
            COMMAND_EDIT.2,
            COMMAND_EDIT.3,
        )
        .id(ID_DIFF_COMMAND_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-diff-browse"))
        .rect(BROWSE.0, BROWSE.1, BROWSE.2, BROWSE.3)
        .id(ID_DIFF_BTN_BROWSE)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-diff-hint"))
        .rect(HINT_LABEL.0, HINT_LABEL.1, HINT_LABEL.2, HINT_LABEL.3)
        .id(ID_DIFF_HINT_LABEL)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&detected_text(detected.as_deref()))
        .rect(
            DETECTED_LABEL.0,
            DETECTED_LABEL.1,
            DETECTED_LABEL.2,
            DETECTED_LABEL.3,
        )
        .id(ID_DIFF_DETECTED_LABEL)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(DiffPanel {
        container: parent,
        command,
    }))
}

impl SettingsPanel for DiffPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        config.diff = diff_from_input(&read_edit(self.command));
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
                (ID_DIFF_DESC_LABEL, DESC),
                (ID_DIFF_COMMAND_LABEL, COMMAND_LABEL),
                (ID_DIFF_BTN_BROWSE, BROWSE),
                (ID_DIFF_HINT_LABEL, HINT_LABEL),
                (ID_DIFF_DETECTED_LABEL, DETECTED_LABEL),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        place(self.command, COMMAND_EDIT);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }

    fn forwards_commands(&self) -> bool {
        true
    }

    fn on_command(&self, window: HWND, id: i32, _code: u32) -> bool {
        if id != ID_DIFF_BTN_BROWSE {
            return false;
        }
        if let Some(path) = browse_executable(window, &crate::fl!("settings-diff-browse-title")) {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 空欄・空白だけの入力は `[diff]` ごと消す（旧 config の指定を残さない）。
    #[test]
    fn blank_command_clears_diff() {
        assert_eq!(diff_from_input(""), None);
        assert_eq!(diff_from_input("   "), None);
        let mut config = Config {
            diff: Some(DiffConfig {
                command: Some("old.exe".to_string()),
            }),
            ..Default::default()
        };
        config.diff = diff_from_input("");
        assert_eq!(config.diff_command(), None);
    }

    /// 入力は前後の空白を落として保存する。
    #[test]
    fn typed_command_is_trimmed_and_kept() {
        assert_eq!(
            diff_from_input("  \"C:\\x\\d.exe\" /u  "),
            Some(DiffConfig {
                command: Some("\"C:\\x\\d.exe\" /u".to_string())
            })
        );
    }

    /// 検出結果の文言は、見つかったときだけパスを含む。
    #[test]
    fn detected_text_differs_by_detection() {
        let found = detected_text(Some(std::path::Path::new(r"C:\WinMerge\WinMergeU.exe")));
        let missing = detected_text(None);
        assert_ne!(found, missing);
    }
}
