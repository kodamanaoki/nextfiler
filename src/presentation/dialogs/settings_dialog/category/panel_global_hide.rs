//! 「一般 > 常時非表示」パネル（#1457 M3）。全フォルダー共通で一覧とツリーから外す名前を
//! 編集する。
//!
//! 一時解除（表示メニューから）はセッション限りの状態で保存しないため、ここには出さない
//! （[`GlobalHideState`](crate::presentation::windows::window_state::global_hide_state::GlobalHideState)
//! のドキュメント参照）。ここで扱うのは `[filter] hide_patterns` の 1 行 1 パターンの一覧だけ。

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_MULTILINE, ES_WANTRETURN, WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::settings_dialog::category::executable_prefix::read_edit;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はパネルごとに 100 番台の帯を分ける。2600 番台まで使用済みなので 2700 番台。
pub const ID_GLOBAL_HIDE_DESC_LABEL: i32 = 2700;
pub const ID_GLOBAL_HIDE_PATTERNS_LABEL: i32 = 2701;
pub const ID_GLOBAL_HIDE_PATTERNS_EDIT: i32 = 2702;

// 説明は**4 行ぶん**取る（`panel_watch` と同じ判断で、最も嵩む言語で決める）。
const DESC: (i32, i32, i32, i32) = (16, 12, 460, 88);
const PATTERNS_LABEL: (i32, i32, i32, i32) = (16, 108, 460, 40);
// 1 行 1 パターンの複数行入力。最下端 436 は OK/キャンセルの領域（446）の手前で止まる。
const PATTERNS_EDIT: (i32, i32, i32, i32) = (16, 156, 460, 280);

const ALL_IDS: [i32; 3] = [
    ID_GLOBAL_HIDE_DESC_LABEL,
    ID_GLOBAL_HIDE_PATTERNS_LABEL,
    ID_GLOBAL_HIDE_PATTERNS_EDIT,
];

/// 常時非表示パターンを 1 行 1 件のテキストにする。`EDIT` の複数行は CRLF 区切り。
fn patterns_to_text(patterns: &[String]) -> String {
    patterns.join("\r\n")
}

/// 1 行 1 件のテキストを常時非表示パターンの配列へ戻す。空行と前後の空白は落とす。
fn text_to_patterns(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// 常時非表示カテゴリのパネル。
pub struct GlobalHidePanel {
    container: HWND,
    patterns: HWND,
}

/// 常時非表示カテゴリのパネルを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-global-hide-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_GLOBAL_HIDE_DESC_LABEL)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-global-hide-patterns-label"))
        .rect(
            PATTERNS_LABEL.0,
            PATTERNS_LABEL.1,
            PATTERNS_LABEL.2,
            PATTERNS_LABEL.3,
        )
        .id(ID_GLOBAL_HIDE_PATTERNS_LABEL)
        .build()?;

    let patterns = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&patterns_to_text(config.global_hide_patterns()))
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
            PATTERNS_EDIT.0,
            PATTERNS_EDIT.1,
            PATTERNS_EDIT.2,
            PATTERNS_EDIT.3,
        )
        .id(ID_GLOBAL_HIDE_PATTERNS_EDIT)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(GlobalHidePanel {
        container: parent,
        patterns,
    }))
}

impl SettingsPanel for GlobalHidePanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write（`SettingsPanel::write_to_config` の規約）。「表示」パネルも同じ
        // `[filter]` セクションの `clear_on_go_up` を書くため、ここでセクションを丸ごと差し替える
        // と走査順であちらの値が消える。
        let mut filter = config.filter.clone().unwrap_or_default();
        // 空でも `Some(vec![])` を書き出す。`None` にすると
        // `skip_serializing_if = "Option::is_none"` でキーごと消え、「全部消した」のか
        // 「一度も書いていない」のかが区別できなくなる（`panel_watch` の `excludes` と同じ理由）。
        filter.hide_patterns = Some(text_to_patterns(&read_edit(self.patterns)));
        config.filter = Some(filter);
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
                (ID_GLOBAL_HIDE_DESC_LABEL, DESC),
                (ID_GLOBAL_HIDE_PATTERNS_LABEL, PATTERNS_LABEL),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        place(self.patterns, PATTERNS_EDIT);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 空欄は「パターン無し」。
    #[test]
    fn blank_text_means_no_patterns() {
        assert!(text_to_patterns("").is_empty());
    }

    /// 常時非表示パターンは 1 行 1 件で往復する。空行と前後の空白は落とす。
    #[test]
    fn patterns_round_trip_one_per_line() {
        let list = vec!["desktop.ini".to_string(), "*.tmp".to_string()];
        let text = patterns_to_text(&list);
        assert_eq!(text, "desktop.ini\r\n*.tmp");
        assert_eq!(text_to_patterns(&text), list);
        assert_eq!(
            text_to_patterns("  Thumbs.db  \r\n\r\n   \r\n*.bak"),
            vec!["Thumbs.db".to_string(), "*.bak".to_string()]
        );
    }

    /// コントロールが縦に重ならず、ボタン領域より上に収まっている（#867 / migemo と同型）。
    #[test]
    fn controls_do_not_overlap_and_fit_above_the_buttons() {
        use crate::presentation::dialogs::settings_dialog::layout::BUTTON_AREA_TOP;

        let rows = [
            ("説明", DESC),
            ("パターンのラベル", PATTERNS_LABEL),
            ("パターンの入力", PATTERNS_EDIT),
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

        let bottom = PATTERNS_EDIT.1 + PATTERNS_EDIT.3;
        assert!(
            bottom <= BUTTON_AREA_TOP,
            "最下端 {bottom} が OK/キャンセルの領域（{BUTTON_AREA_TOP}）へはみ出している"
        );
    }
}
