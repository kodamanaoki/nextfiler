//! 「一般 > 開くアプリ」パネル（#1358）。`X` / Enter で開くアプリを拡張子別に振り分ける。
//!
//! 保持するのは実行ファイルのパスではなく**コマンドラインの前置き**で、規約はビューアー
//! （[`panel_viewer`](super::panel_viewer)）・エディター（[`panel_editor`](super::panel_editor)）
//! とまったく同じ——対象ファイルのパスは起動時に末尾へ追加される
//! （[`external_app_launch`](crate::infrastructure::external_app_launch)）。
//!
//! # ビューアーと違い「どれにも一致しないときのアプリ」の欄が無い
//!
//! ビューアーは `V` 専用の枠なので、一致しなければ `[viewer] command` へ落ちるしかない。
//! こちらが落ちる先は **Windows の関連付け**——つまり設定の外側なので、フォールバックを
//! 入力させる欄そのものが要らない。**この表は関連付けを置き換えるのではなく、上から
//! 被せるだけ**である、という関係がそのまま UI の形になっている。
//!
//! 1 件の内容（パターンと前置き）は [`LaunchRuleEditDialog`] で編集し、このパネルは
//! **並びと件数**だけを扱う（[`panel_viewer`](super::panel_viewer) と同じ形）。値の保持源は
//! 編集中の [`RefCell`] で、OK 押下時にまとめて config へ書き出す（キャンセルで破棄される
//! べき編集を config へ触れさせない）。

use std::cell::RefCell;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    LB_ADDSTRING, LB_GETCURSEL, LB_RESETCONTENT, LB_SETCURSEL, SendMessageW, WINDOW_STYLE,
    WS_CHILD, WS_EX_CLIENTEDGE, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::w;

use crate::domain::config::{AppConfig as Config, LaunchRuleConfig};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::launch_rule_edit_dialog::LaunchRuleEditDialog;
use crate::presentation::dialogs::layout_constants::LABEL_LINE_H;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はパネルごとに 100 番台の帯を分ける（`WM_COMMAND` をダイアログ本体へ
// 転送するパネルでは、id がダイアログ全体で一意でないと `DialogState::on_command` の
// パネル走査が別パネルの id を掴む）。2100 番台は `panel_timestamps`（#1485）が使用中。
pub const ID_OPEN_DESC_LABEL: i32 = 2200;
pub const ID_OPEN_RULES_LABEL: i32 = 2201;
pub const ID_OPEN_RULES_LISTBOX: i32 = 2202;
pub const ID_OPEN_BTN_RULE_ADD: i32 = 2203;
pub const ID_OPEN_BTN_RULE_EDIT: i32 = 2204;
pub const ID_OPEN_BTN_RULE_DELETE: i32 = 2205;
pub const ID_OPEN_BTN_RULE_UP: i32 = 2206;
pub const ID_OPEN_BTN_RULE_DOWN: i32 = 2207;

// 折り返すラベルの高さは `LABEL_LINE_H`（96dpi で 20px）の整数倍で取る。取り足りないと
// 溢れた行が枠の下へ静かに切れるので、行数は `label_heights_fit_both_languages` が縛る。
/// 説明は 5 行ぶん（**ja が 5 行**必要。en は 4 行に収まる）。
const DESC: (i32, i32, i32, i32) = (16, 12, 488, LABEL_LINE_H * 5);
/// 振り分けの見出しは 3 行ぶん（**ja が 3 行**必要。en は 2 行に収まる）。
///
/// #1919 で「1 行に 2 つ以上書くと選択メニューが出る」を足したぶん伸びた。**伸ばしたぶんは
/// リストの高さから借りる**ので、ボタン帯から下の位置は変わらない
/// （`buttons_stay_inside_the_panel` / `label_heights_fit_both_languages` が両端を見張る）。
const RULES_LABEL: (i32, i32, i32, i32) = (16, 120, 488, LABEL_LINE_H * 3);
const LISTBOX: (i32, i32, i32, i32) = (16, 188, 488, 160);
const BTN_Y: i32 = LISTBOX.1 + LISTBOX.3 + 8; // 356
const BTN_H: i32 = 30;
const BTN_W: i32 = 96;
const BTN_ARROW_W: i32 = 40;
const BTN_ADD_X: i32 = 16;
const BTN_EDIT_X: i32 = BTN_ADD_X + BTN_W + 8; // 120
const BTN_DELETE_X: i32 = BTN_EDIT_X + BTN_W + 8; // 224
const BTN_UP_X: i32 = BTN_DELETE_X + BTN_W + 8; // 328
const BTN_DOWN_X: i32 = BTN_UP_X + BTN_ARROW_W + 8; // 376

/// (id, x, 幅)。生成・再配置で共有する。
const BUTTONS: &[(i32, i32, i32)] = &[
    (ID_OPEN_BTN_RULE_ADD, BTN_ADD_X, BTN_W),
    (ID_OPEN_BTN_RULE_EDIT, BTN_EDIT_X, BTN_W),
    (ID_OPEN_BTN_RULE_DELETE, BTN_DELETE_X, BTN_W),
    (ID_OPEN_BTN_RULE_UP, BTN_UP_X, BTN_ARROW_W),
    (ID_OPEN_BTN_RULE_DOWN, BTN_DOWN_X, BTN_ARROW_W),
];

/// (id, x, y, w, h)。位置が固定のコントロール（ラベル・リスト）。ボタン帯は [`BUTTONS`] が持つ。
const FIXED: &[(i32, i32, i32, i32, i32)] = &[
    (ID_OPEN_DESC_LABEL, DESC.0, DESC.1, DESC.2, DESC.3),
    (
        ID_OPEN_RULES_LABEL,
        RULES_LABEL.0,
        RULES_LABEL.1,
        RULES_LABEL.2,
        RULES_LABEL.3,
    ),
    (
        ID_OPEN_RULES_LISTBOX,
        LISTBOX.0,
        LISTBOX.1,
        LISTBOX.2,
        LISTBOX.3,
    ),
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

/// 「開くアプリ」カテゴリのパネル。
pub struct OpenPanel {
    container: HWND,
    listbox: HWND,
    h_font: HFONT,
    /// 編集中の振り分け（OK 押下で config へ書き出す）。
    rules: RefCell<Vec<LaunchRuleConfig>>,
}

/// 「開くアプリ」パネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    for (id, rect) in [
        (ID_OPEN_DESC_LABEL, DESC),
        (ID_OPEN_RULES_LABEL, RULES_LABEL),
    ] {
        let text = if id == ID_OPEN_DESC_LABEL {
            crate::fl!("settings-open-description")
        } else {
            crate::fl!("settings-open-rules-label")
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
        .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(0x0100)) // LBS_NOTIFY
        .rect(LISTBOX.0, LISTBOX.1, LISTBOX.2, LISTBOX.3)
        .id(ID_OPEN_RULES_LISTBOX)
        .build()?;

    for (index, &(id, x, w)) in BUTTONS.iter().enumerate() {
        let text = match id {
            ID_OPEN_BTN_RULE_ADD => crate::fl!("settings-user-commands-btn-add"),
            ID_OPEN_BTN_RULE_EDIT => crate::fl!("settings-user-commands-btn-edit"),
            ID_OPEN_BTN_RULE_DELETE => crate::fl!("dialog-registered-folders-btn-delete"),
            ID_OPEN_BTN_RULE_UP => crate::fl!("dialog-registered-folders-btn-up"),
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

    DialogHelper::apply_font_to_controls(parent, &all_control_ids(), h_font);

    // 編集中は**不完全な行も保持する**（`open_rules()` の絞り込みは実行時のもので、
    // ここで落とすと打ちかけの登録が設定を開き直すたびに消える）。
    let panel = OpenPanel {
        container: parent,
        listbox,
        h_font,
        rules: RefCell::new(config.open_rules.clone().unwrap_or_default()),
    };
    panel.populate();
    Ok(Box::new(panel))
}

impl OpenPanel {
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
/// （不完全な行は `open_rules()` が実行時に落とす）。文言はビューアー側と共有する
/// ——同じ形の一覧で「(未設定)」の綴りが割れる理由が無い。
fn list_label(rule: &LaunchRuleConfig) -> String {
    let unset = crate::fl!("settings-viewer-rules-unset");
    let patterns = rule.patterns().unwrap_or(&unset);
    // 開き先は 1 件とは限らない（#1919）。**`command()` ではなく `commands()` を引く**
    // ——`command` を空にして 2 件目以降だけを書いた行は、前者では「未設定」に見えてしまう。
    let commands = rule.commands();
    let first = commands.first().copied().unwrap_or(&unset);
    match commands.len() {
        0 | 1 => format!("{patterns}  →  {first}"),
        // 全部並べるとリストの幅を超えて読めなくなるので、1 つ目と残りの件数だけを出す。
        n => format!("{patterns}  →  {first}  (+{})", n - 1),
    }
}

impl SettingsPanel for OpenPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // 空でも `Some(vec![])` を書き出す。`None` へ畳むと serde の `skip_serializing_if` で
        // キーごと消え、**旧 config の値が残ったまま**になる（「振り分けを消したのに X で
        // まだそのアプリが開く」）。
        config.open_rules = Some(self.rules.borrow().clone());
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
            ID_OPEN_BTN_RULE_ADD => self.handle_add(window),
            ID_OPEN_BTN_RULE_EDIT => self.handle_edit(window),
            ID_OPEN_BTN_RULE_DELETE => self.handle_delete(),
            ID_OPEN_BTN_RULE_UP => self.handle_move(-1),
            ID_OPEN_BTN_RULE_DOWN => self.handle_move(1),
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// `RefCell` の中身をそのまま持つパネル（Win32 のハンドルは使わないテスト用）。
    fn panel_with(rules: Vec<LaunchRuleConfig>) -> OpenPanel {
        OpenPanel {
            container: HWND::default(),
            listbox: HWND::default(),
            h_font: HFONT::default(),
            rules: RefCell::new(rules),
        }
    }

    /// 振り分けを全部消したら、キーを消すのではなく**空の配列**を書き出す。
    ///
    /// `None` にすると `skip_serializing_if` でキーごと消え、旧 config の値が残る
    /// （「消したのに X でまだそのアプリが開く」）。
    #[test]
    fn cleared_rules_are_written_as_an_empty_list_not_absent() {
        let mut config = Config {
            open_rules: Some(vec![rule(Some("*.log"), Some("tail.exe"))]),
            ..Default::default()
        };

        panel_with(Vec::new()).write_to_config(&mut config);

        assert_eq!(
            config.open_rules.as_deref(),
            Some(&[] as &[LaunchRuleConfig]),
            "キーごと消してはいけない"
        );
        assert!(config.open_rules().is_empty());
    }

    /// 並びは**評価順**なので、書き出しでも順序が保たれる。
    #[test]
    fn rules_are_written_in_order() {
        let mut config = Config::default();

        panel_with(vec![
            rule(Some("*.log"), Some("tail.exe")),
            rule(Some("*.png"), Some("view.exe")),
        ])
        .write_to_config(&mut config);

        let written = config.open_rules();
        assert_eq!(written.len(), 2);
        assert_eq!(written[0].patterns(), Some("*.log"));
        assert_eq!(written[1].patterns(), Some("*.png"));
    }

    /// 一覧の行はパターンと前置きを並べ、不完全な行も**消さずに**出す。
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
    }

    /// ラベル・リスト・ボタン帯が互いに重ならない（DPI を上げたときに顕在化する）。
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
    }

    /// 折り返すラベルは、**ja と en の両方**で予約した行数に収まる。
    ///
    /// 溢れた行は枠の下へ静かに切れる——エラーも警告も出ないので実機で見るまで気付けない。
    /// 必要な行数は言語で違うので、片方だけ測っても意味がない（#1384 の教訓）。
    #[test]
    fn label_heights_fit_both_languages() {
        use crate::presentation::dialogs::layout_constants::{
            estimated_label_rows, ftl_message, reserved_label_rows,
        };

        let labels = [
            ("settings-open-description", DESC.2, DESC.3, "説明"),
            (
                "settings-open-rules-label",
                RULES_LABEL.2,
                RULES_LABEL.3,
                "振り分けの見出し",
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
    #[test]
    fn control_ids_are_unique_within_the_panel() {
        let ids = all_control_ids();
        let unique: std::collections::BTreeSet<i32> = ids.iter().copied().collect();
        assert_eq!(ids.len(), unique.len(), "id が重複している: {ids:?}");
    }
}
