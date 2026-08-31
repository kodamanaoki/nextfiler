//! 「一般 > ビューアー」パネル（#855 / #1384）。`V` で開く閲覧専用アプリを登録する。
//!
//! 保持するのは実行ファイルのパスではなく**コマンドラインの前置き**。引数付きの登録
//! （`"C:\…\notepad++.exe" -multiInst`）をそのまま通すためで、対象ファイルのパスは起動時に
//! 末尾へ追加される（[`external_app_launch`](crate::infrastructure::external_app_launch)）。
//!
//! # 2 段構え（#1384）
//!
//! 上のリストが**拡張子別の振り分け**（`[[viewer.rules]]`）で、並びがそのまま評価順になる
//! ——`V` は上から見て最初に一致した行のアプリで開く。下の入力欄はどれにも一致しなかった
//! ときのフォールバック（`[viewer] command`）で、#1384 以前からある単一の登録そのもの。
//!
//! 1 件の内容（パターンと前置き）は
//! [`LaunchRuleEditDialog`] で編集し、このパネルは**並びと件数**だけを扱う
//! （[`panel_user_commands`](super::panel_user_commands) と同じ形）。値の保持源は編集中の
//! [`RefCell`] で、OK 押下時にまとめて config へ書き出す（キャンセルで破棄されるべき編集を
//! config へ触れさせない）。

use std::cell::RefCell;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, LB_ADDSTRING, LB_GETCURSEL, LB_RESETCONTENT, LB_SETCURSEL, SendMessageW,
    SetWindowTextW, WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_EX_CLIENTEDGE, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::w;

use crate::domain::config::{AppConfig as Config, LaunchRuleConfig};
use crate::presentation::dialogs::control_builder::{
    ControlBuilder, GroupMember, LIST_BOX_SELECTABLE,
};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::launch_rule_edit_dialog::LaunchRuleEditDialog;
use crate::presentation::dialogs::layout_constants::LABEL_LINE_H;

use super::executable_prefix::{browse_executable, quote_if_needed, read_edit};
use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はパネルごとに 100 番台の帯を分ける（900 番台はクラウドが使用中）。
// 各コントロールは自パネルのコンテナの子なので `GetDlgItem` は帯が重なっても引けるが、
// **`WM_COMMAND` をダイアログ本体へ転送するパネル**では id がダイアログ全体で一意でないと、
// `DialogState::on_command` のパネル走査が別パネルの id を掴みうる。
pub const ID_VIEWER_DESC_LABEL: i32 = 1000;
pub const ID_VIEWER_COMMAND_LABEL: i32 = 1001;
pub const ID_VIEWER_COMMAND_EDIT: i32 = 1002;
pub const ID_VIEWER_BTN_BROWSE: i32 = 1003;
pub const ID_VIEWER_RULES_LABEL: i32 = 1004;
pub const ID_VIEWER_RULES_LISTBOX: i32 = 1005;
pub const ID_VIEWER_BTN_RULE_ADD: i32 = 1006;
pub const ID_VIEWER_BTN_RULE_EDIT: i32 = 1007;
pub const ID_VIEWER_BTN_RULE_DELETE: i32 = 1008;
pub const ID_VIEWER_BTN_RULE_UP: i32 = 1009;
pub const ID_VIEWER_BTN_RULE_DOWN: i32 = 1010;

// 折り返すラベルの高さは `LABEL_LINE_H`（96dpi で 20px）の整数倍で取る。取り足りないと
// 溢れた行が枠の下へ静かに切れるので、行数は `label_heights_fit_both_languages` が縛る。
/// 説明は 3 行ぶん（ja / en とも 3 行になる）。
const DESC: (i32, i32, i32, i32) = (16, 12, 488, LABEL_LINE_H * 3);
/// 振り分けの見出しは 2 行ぶん。en は 1 行に収まるが、**ja は 488px に収まらない**。
const RULES_LABEL: (i32, i32, i32, i32) = (16, 76, 488, LABEL_LINE_H * 2);
const LISTBOX: (i32, i32, i32, i32) = (16, 120, 488, 170);
const BTN_Y: i32 = LISTBOX.1 + LISTBOX.3 + 8; // 298
const BTN_H: i32 = 30;
const BTN_W: i32 = 96;
const BTN_ARROW_W: i32 = 40;
const BTN_ADD_X: i32 = 16;
const BTN_EDIT_X: i32 = BTN_ADD_X + BTN_W + 8; // 120
const BTN_DELETE_X: i32 = BTN_EDIT_X + BTN_W + 8; // 224
const BTN_UP_X: i32 = BTN_DELETE_X + BTN_W + 8; // 328
const BTN_DOWN_X: i32 = BTN_UP_X + BTN_ARROW_W + 8; // 376
/// フォールバックの見出しは 1 行（ja / en とも 488px に収まる）。
const LABEL: (i32, i32, i32, i32) = (16, BTN_Y + BTN_H + 12, 488, 18); // y = 340
const EDIT: (i32, i32, i32, i32) = (16, LABEL.1 + 24, 356, 24); // y = 364
// 入力欄の右隣。16 + 356 + 8 = 380（右端は入力欄と揃えて 476）。
const BROWSE: (i32, i32, i32, i32) = (380, EDIT.1, 96, 24);

/// (id, x, 幅)。生成・再配置で共有する。
const BUTTONS: &[(i32, i32, i32)] = &[
    (ID_VIEWER_BTN_RULE_ADD, BTN_ADD_X, BTN_W),
    (ID_VIEWER_BTN_RULE_EDIT, BTN_EDIT_X, BTN_W),
    (ID_VIEWER_BTN_RULE_DELETE, BTN_DELETE_X, BTN_W),
    (ID_VIEWER_BTN_RULE_UP, BTN_UP_X, BTN_ARROW_W),
    (ID_VIEWER_BTN_RULE_DOWN, BTN_DOWN_X, BTN_ARROW_W),
];

/// (id, x, y, w, h)。位置が固定のコントロール（ラベル・リスト・入力欄）。ボタン帯は
/// [`BUTTONS`] が持つ。生成と再配置で共有する。
const FIXED: &[(i32, i32, i32, i32, i32)] = &[
    (ID_VIEWER_DESC_LABEL, DESC.0, DESC.1, DESC.2, DESC.3),
    (
        ID_VIEWER_RULES_LABEL,
        RULES_LABEL.0,
        RULES_LABEL.1,
        RULES_LABEL.2,
        RULES_LABEL.3,
    ),
    (
        ID_VIEWER_RULES_LISTBOX,
        LISTBOX.0,
        LISTBOX.1,
        LISTBOX.2,
        LISTBOX.3,
    ),
    (ID_VIEWER_COMMAND_LABEL, LABEL.0, LABEL.1, LABEL.2, LABEL.3),
    (ID_VIEWER_COMMAND_EDIT, EDIT.0, EDIT.1, EDIT.2, EDIT.3),
    (ID_VIEWER_BTN_BROWSE, BROWSE.0, BROWSE.1, BROWSE.2, BROWSE.3),
];

/// フォントを適用するコントロール。**レイアウトから導出する**ので、コントロールを足しても
/// 書き足す必要がない（漏れるとその 1 つだけシステムフォントで描かれる）。
fn all_control_ids() -> Vec<i32> {
    FIXED
        .iter()
        .map(|(id, ..)| *id)
        .chain(BUTTONS.iter().map(|(id, ..)| *id))
        .collect()
}

/// ビューアーカテゴリのパネル。
pub struct ViewerPanel {
    container: HWND,
    command: HWND,
    listbox: HWND,
    h_font: HFONT,
    /// 編集中の振り分け（OK 押下で config へ書き出す）。
    rules: RefCell<Vec<LaunchRuleConfig>>,
}

/// ビューアーパネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let command_init = config.viewer_command().unwrap_or_default().to_string();

    for (id, rect) in [
        (ID_VIEWER_DESC_LABEL, DESC),
        (ID_VIEWER_RULES_LABEL, RULES_LABEL),
    ] {
        let text = if id == ID_VIEWER_DESC_LABEL {
            crate::fl!("settings-viewer-description")
        } else {
            crate::fl!("settings-viewer-rules-label")
        };
        ControlBuilder::new(parent, dpi)
            .text(&text)
            .rect(rect.0, rect.1, rect.2, rect.3)
            .id(id)
            .build()?;
    }

    let listbox = ControlBuilder::new(parent, dpi)
        .class(w!("LISTBOX"))
        .ex_style(windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(
            WS_EX_CLIENTEDGE.0,
        ))
        .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | LIST_BOX_SELECTABLE)
        .rect(LISTBOX.0, LISTBOX.1, LISTBOX.2, LISTBOX.3)
        .id(ID_VIEWER_RULES_LISTBOX)
        .build()?;

    for (index, &(id, x, w)) in BUTTONS.iter().enumerate() {
        let text = match id {
            ID_VIEWER_BTN_RULE_ADD => crate::fl!("settings-user-commands-btn-add"),
            ID_VIEWER_BTN_RULE_EDIT => crate::fl!("settings-user-commands-btn-edit"),
            ID_VIEWER_BTN_RULE_DELETE => crate::fl!("dialog-registered-folders-btn-delete"),
            ID_VIEWER_BTN_RULE_UP => crate::fl!("dialog-registered-folders-btn-up"),
            _ => crate::fl!("dialog-registered-folders-btn-down"),
        };
        let builder = ControlBuilder::new(parent, dpi)
            .class(w!("BUTTON"))
            .text(&text)
            .rect(x, BTN_Y, w, BTN_H)
            .id(id);
        // 帯の 2 個目以降は矢印キーで隣へ移れるよう同じ群に置く（#1697）。
        if index == 0 {
            builder.build()?
        } else {
            builder.group_member(GroupMember::Button).build()?
        };
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-viewer-command-label"))
        .rect(LABEL.0, LABEL.1, LABEL.2, LABEL.3)
        .id(ID_VIEWER_COMMAND_LABEL)
        .build()?;

    let command = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&command_init)
        // ES_AUTOHSCROLL: 長いパス + 引数を横スクロールで入力・表示できるようにする。
        .style(WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
        .rect(EDIT.0, EDIT.1, EDIT.2, EDIT.3)
        .id(ID_VIEWER_COMMAND_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-viewer-browse"))
        .rect(BROWSE.0, BROWSE.1, BROWSE.2, BROWSE.3)
        .id(ID_VIEWER_BTN_BROWSE)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &all_control_ids(), h_font);

    // 編集中は**不完全な行も保持する**（`viewer_rules()` の絞り込みは実行時のもので、
    // ここで落とすと打ちかけの登録が設定を開き直すたびに消える）。
    let rules = config
        .viewer
        .as_ref()
        .and_then(|viewer| viewer.rules.clone())
        .unwrap_or_default();
    let panel = ViewerPanel {
        container: parent,
        command,
        listbox,
        h_font,
        rules: RefCell::new(rules),
    };
    panel.populate();
    Ok(Box::new(panel))
}

impl ViewerPanel {
    /// リストボックスを現在の振り分けで組み直す。
    fn populate(&self) {
        unsafe {
            let _ = SendMessageW(self.listbox, LB_RESETCONTENT, None, None);
        }
        for rule in self.rules.borrow().iter() {
            let wide: Vec<u16> = list_label(rule)
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                let _ = SendMessageW(
                    self.listbox,
                    LB_ADDSTRING,
                    Some(WPARAM(0)),
                    Some(LPARAM(wide.as_ptr() as isize)),
                );
            }
        }
    }

    fn selected_index(&self) -> Option<usize> {
        let idx = unsafe { SendMessageW(self.listbox, LB_GETCURSEL, None, None).0 };
        (idx >= 0).then_some(idx as usize)
    }

    fn select(&self, index: usize) {
        unsafe {
            let _ = SendMessageW(self.listbox, LB_SETCURSEL, Some(WPARAM(index)), None);
        }
    }

    fn handle_add(&self, window: HWND) {
        let Some(rule) = LaunchRuleEditDialog::show(window, self.h_font, None) else {
            return;
        };
        self.rules.borrow_mut().push(rule);
        self.populate();
        let last = self.rules.borrow().len() - 1;
        self.select(last);
    }

    fn handle_edit(&self, window: HWND) {
        let Some(index) = self.selected_index() else {
            return;
        };
        let Some(current) = self.rules.borrow().get(index).cloned() else {
            return;
        };
        let Some(edited) = LaunchRuleEditDialog::show(window, self.h_font, Some(&current)) else {
            return;
        };
        self.rules.borrow_mut()[index] = edited;
        self.populate();
        self.select(index);
    }

    fn handle_delete(&self) {
        let Some(index) = self.selected_index() else {
            return;
        };
        {
            let mut rules = self.rules.borrow_mut();
            if index >= rules.len() {
                return;
            }
            rules.remove(index);
        }
        self.populate();
        // 消した位置に次の行を残す（末尾を消したときだけ 1 つ上へ）。
        let count = self.rules.borrow().len();
        if count > 0 {
            self.select(index.min(count - 1));
        }
    }

    /// 並べ替え。並びが**評価順**なので、これは見た目の整理ではなく振り分けの優先度が変わる。
    fn handle_move(&self, delta: isize) {
        let Some(index) = self.selected_index() else {
            return;
        };
        let new_index = index as isize + delta;
        {
            let mut rules = self.rules.borrow_mut();
            if new_index < 0 || new_index as usize >= rules.len() {
                return;
            }
            rules.swap(index, new_index as usize);
        }
        self.populate();
        self.select(new_index as usize);
    }
}

/// リストボックスに出す 1 行。`パターン → 前置き` の形。
///
/// 欠けている側は空白ではなくその旨を出す。一覧から消したり空欄のまま出したりすると、
/// 「保存したのに無くなった」あるいは「なぜ効かないのか分からない行」になる
/// （不完全な行は `viewer_rules()` が実行時に落とす）。
fn list_label(rule: &LaunchRuleConfig) -> String {
    let unset = crate::fl!("settings-viewer-rules-unset");
    let patterns = rule.patterns().unwrap_or(&unset);
    // 開き先は 1 件とは限らない（#1919）。読み方は「開くアプリ」パネルと同じ。
    let commands = rule.commands();
    let first = commands.first().copied().unwrap_or(&unset);
    match commands.len() {
        0 | 1 => format!("{patterns}  →  {first}"),
        n => format!("{patterns}  →  {first}  (+{})", n - 1),
    }
}

impl SettingsPanel for ViewerPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // 空欄も `Some("")`、空でも `Some(vec![])` を書き出す。`None` へ畳むと serde の
        // `skip_serializing_if` でキーごと消え、**旧 config の値が残ったまま**になる
        // （「登録を消したのに V でまだ開く」）。未登録の判定は
        // `AppConfig::viewer_command` / `viewer_rules` が空白トリムで一元的に行う。
        let mut viewer = config.viewer.clone().unwrap_or_default();
        viewer.command = Some(read_edit(self.command));
        viewer.rules = Some(self.rules.borrow().clone());
        config.viewer = Some(viewer);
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
            for (id, x, y, w, h) in FIXED.iter().copied() {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, (x, y, w, h));
                }
            }
            for &(id, x, w) in BUTTONS {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, (x, BTN_Y, w, BTN_H));
                }
            }
        }
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &all_control_ids(), font);
    }

    fn forwards_commands(&self) -> bool {
        true
    }

    fn on_command(&self, window: HWND, id: i32, _code: u32) -> bool {
        match id {
            ID_VIEWER_BTN_RULE_ADD => self.handle_add(window),
            ID_VIEWER_BTN_RULE_EDIT => self.handle_edit(window),
            ID_VIEWER_BTN_RULE_DELETE => self.handle_delete(),
            ID_VIEWER_BTN_RULE_UP => self.handle_move(-1),
            ID_VIEWER_BTN_RULE_DOWN => self.handle_move(1),
            ID_VIEWER_BTN_BROWSE => {
                if let Some(path) =
                    browse_executable(window, &crate::fl!("settings-viewer-browse-title"))
                {
                    let text: Vec<u16> = quote_if_needed(&path)
                        .encode_utf16()
                        .chain(std::iter::once(0))
                        .collect();
                    unsafe {
                        let _ = SetWindowTextW(self.command, windows::core::PCWSTR(text.as_ptr()));
                    }
                }
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::ViewerConfig;

    fn init_i18n() {
        static INIT_I18N: std::sync::Once = std::sync::Once::new();
        INIT_I18N.call_once(|| {
            let _ = crate::infrastructure::i18n::init(None);
        });
    }

    fn rule(patterns: Option<&str>, command: Option<&str>) -> LaunchRuleConfig {
        LaunchRuleConfig {
            patterns: patterns.map(str::to_string),
            command: command.map(str::to_string),
            commands: None,
        }
    }

    /// パネルが書き出す値は空欄でも `Some("")`。`None` にすると
    /// `skip_serializing_if = "Option::is_none"` でキーごと消え、旧 config の登録が
    /// 生き残る（＝設定で消したのに `V` でまだ開く）。
    #[test]
    fn cleared_command_is_written_as_empty_not_absent() {
        let mut config = Config {
            viewer: Some(ViewerConfig {
                command: Some("notepad.exe".to_string()),
                rules: None,
            }),
            ..Default::default()
        };

        // 入力欄を空にした状態の書き出しを、コントロールを作らずに再現する。
        let mut viewer = config.viewer.clone().unwrap_or_default();
        viewer.command = Some(String::new());
        config.viewer = Some(viewer);

        assert_eq!(config.viewer.as_ref().unwrap().command.as_deref(), Some(""));
        assert_eq!(
            config.viewer_command(),
            None,
            "空文字列は未登録として解決されるべき"
        );
    }

    /// 振り分けを全部消した書き出しも `Some(vec![])`（#1384）。
    ///
    /// `None` へ畳むとキーごと消え、**旧 config の振り分けが生き残る**——「設定で消したのに
    /// `V` がまだ別のアプリで開く」になる（`command` と同型）。
    #[test]
    fn cleared_rules_are_written_as_an_empty_list_not_absent() {
        let mut config = Config {
            viewer: Some(ViewerConfig {
                command: None,
                rules: Some(vec![rule(Some("*.log"), Some("tail.exe"))]),
            }),
            ..Default::default()
        };

        let mut viewer = config.viewer.clone().unwrap_or_default();
        viewer.rules = Some(Vec::new());
        config.viewer = Some(viewer);

        assert_eq!(
            config.viewer.as_ref().unwrap().rules.as_deref(),
            Some(&[][..]),
            "空の配列として書き出す（キーごと消さない）"
        );
        assert!(config.viewer_rules().is_empty());
    }

    /// 一覧の行はパターンと前置きを並べ、不完全な行も**消さずに**出す。
    ///
    /// 消すと「保存したのに設定を開き直したら無くなった」に見える（実体は残っている）。
    #[test]
    fn the_list_shows_every_rule_including_incomplete_ones() {
        init_i18n();

        assert_eq!(
            list_label(&rule(Some("*.log;*.txt"), Some("tail.exe"))),
            "*.log;*.txt  →  tail.exe"
        );
        let unset = crate::fl!("settings-viewer-rules-unset");
        assert_eq!(
            list_label(&rule(None, Some("tail.exe"))),
            format!("{unset}  →  tail.exe"),
            "パターンが空でも行としては出す"
        );
        assert_eq!(
            list_label(&rule(Some("*.log"), Some("   "))),
            format!("*.log  →  {unset}"),
            "空白のみの前置きは「未設定」として出す（実行時に落ちる行だと分かるように）"
        );
    }

    /// ボタンの帯はリストの下に収まり、互いに重ならない。フォールバックの欄はさらにその下。
    ///
    /// 重なると押せないコントロールができる（DPI を上げたときに顕在化する）。
    #[test]
    fn the_controls_stack_without_overlapping() {
        assert!(
            RULES_LABEL.1 >= DESC.1 + DESC.3,
            "説明とリストの見出しが重なっている"
        );
        assert!(
            LISTBOX.1 >= RULES_LABEL.1 + RULES_LABEL.3,
            "見出しとリストが重なっている"
        );
        assert!(
            BTN_Y >= LISTBOX.1 + LISTBOX.3,
            "ボタンがリストに重なっている"
        );
        assert!(
            LABEL.1 >= BTN_Y + BTN_H,
            "フォールバックの見出しがボタン帯に重なっている"
        );
        assert!(
            EDIT.1 >= LABEL.1 + LABEL.3,
            "フォールバックの入力欄が見出しに重なっている"
        );
        for pair in BUTTONS.windows(2) {
            let (_, left_x, left_w) = pair[0];
            let (_, right_x, _) = pair[1];
            assert!(
                left_x + left_w <= right_x,
                "ボタンが横に重なっている: {left_x}+{left_w} > {right_x}"
            );
        }
        let (_, last_x, last_w) = *BUTTONS.last().unwrap();
        assert!(
            last_x + last_w <= LISTBOX.0 + LISTBOX.2,
            "最後のボタンがリストの右端をはみ出している"
        );
        assert!(
            BROWSE.0 + BROWSE.2 <= LISTBOX.0 + LISTBOX.2,
            "「参照…」がリストの右端をはみ出している"
        );
    }

    /// 折り返すラベルは、**ja と en の両方**で予約した行数に収まる。
    ///
    /// 溢れた行は枠の下へ静かに切れる——エラーも警告も出ないので実機で見るまで気付けない。
    /// 必要な行数は言語で違う（この panel では説明が en で長く、見出しは ja だけ 2 行になる）
    /// ので、片方だけ測っても意味がない。文言を伸ばしたときにここで落ちる。
    #[test]
    fn label_heights_fit_both_languages() {
        use crate::presentation::dialogs::layout_constants::{
            estimated_label_rows, ftl_message, reserved_label_rows,
        };

        // (i18n キー, 幅, 高さ, 説明)
        let labels = [
            ("settings-viewer-description", DESC.2, DESC.3, "説明"),
            (
                "settings-viewer-rules-label",
                RULES_LABEL.2,
                RULES_LABEL.3,
                "振り分けの見出し",
            ),
            (
                "settings-viewer-command-label",
                LABEL.2,
                LABEL.3,
                "フォールバックの見出し",
            ),
        ];

        for locale in ["ja", "en"] {
            for (key, width, height, what) in labels {
                let text = ftl_message(locale, key);
                let needed = estimated_label_rows(&text, width);
                let reserved = reserved_label_rows(height);
                assert!(
                    needed <= reserved,
                    "{locale} の{what}が {needed} 行必要なのに {reserved} 行しか取っていない: {text}"
                );
            }
        }
    }

    /// コントロール id は互いに重複しない（フォント適用と再配置が id で引くため）。
    ///
    /// ダイアログ全体での一意性は `settings_category_doc_test` が別に縛る。
    #[test]
    fn control_ids_are_unique_within_the_panel() {
        let ids = all_control_ids();
        let unique: std::collections::BTreeSet<i32> = ids.iter().copied().collect();
        assert_eq!(ids.len(), unique.len(), "id が重複している: {ids:?}");
    }
}
