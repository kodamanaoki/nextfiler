//! 「一般 > ユーザーコマンド」パネル（#867）。`Shift+X` のランチャーに並べる外部コマンドを
//! 登録する。
//!
//! 1 件の内容（表示名・実行ファイル・引数テンプレート・作業ディレクトリ）は
//! [`UserCommandEditDialog`] で編集し、このパネルは**並びと件数**だけを扱う。ランチャーは
//! 登録順に並ぶので、「上へ／下へ」は見た目の整理ではなく実際の並び替えになる。
//!
//! 値の保持源は編集中の [`RefCell`] で、OK 押下時にまとめて config へ書き出す
//! （キャンセルで破棄されるべき編集を config へ触れさせない）。

use std::cell::RefCell;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    GetDlgItem, LB_ADDSTRING, LB_GETCURSEL, LB_RESETCONTENT, LB_SETCURSEL, SWP_NOACTIVATE,
    SWP_NOZORDER, SendMessageW, SetWindowPos, WINDOW_STYLE, WS_CHILD, WS_EX_CLIENTEDGE, WS_VISIBLE,
    WS_VSCROLL,
};

use crate::domain::config::{AppConfig as Config, UserCommandConfig};
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::user_command_edit_dialog::UserCommandEditDialog;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はダイアログ全体で一意にする（#855）。1000 番台はビューアが使用中。
pub const ID_UC_DESC_LABEL: i32 = 1100;
pub const ID_UC_LISTBOX: i32 = 1101;
pub const ID_UC_BTN_ADD: i32 = 1102;
pub const ID_UC_BTN_EDIT: i32 = 1103;
pub const ID_UC_BTN_DELETE: i32 = 1104;
pub const ID_UC_BTN_UP: i32 = 1105;
pub const ID_UC_BTN_DOWN: i32 = 1106;

const DESC: (i32, i32, i32, i32) = (16, 12, 460, 36);
const LISTBOX: (i32, i32, i32, i32) = (16, 56, 488, 250);
const BTN_Y: i32 = LISTBOX.1 + LISTBOX.3 + 12; // 318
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
    (ID_UC_BTN_ADD, BTN_ADD_X, BTN_W),
    (ID_UC_BTN_EDIT, BTN_EDIT_X, BTN_W),
    (ID_UC_BTN_DELETE, BTN_DELETE_X, BTN_W),
    (ID_UC_BTN_UP, BTN_UP_X, BTN_ARROW_W),
    (ID_UC_BTN_DOWN, BTN_DOWN_X, BTN_ARROW_W),
];

const ALL_IDS: [i32; 7] = [
    ID_UC_DESC_LABEL,
    ID_UC_LISTBOX,
    ID_UC_BTN_ADD,
    ID_UC_BTN_EDIT,
    ID_UC_BTN_DELETE,
    ID_UC_BTN_UP,
    ID_UC_BTN_DOWN,
];

/// ユーザーコマンドカテゴリのパネル。
pub struct UserCommandsPanel {
    container: HWND,
    listbox: HWND,
    h_font: HFONT,
    /// 編集中の登録（OK 押下で config へ書き出す）。
    entries: RefCell<Vec<UserCommandConfig>>,
}

/// ユーザーコマンドパネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-user-commands-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_UC_DESC_LABEL)
        .build()?;

    let listbox = ControlBuilder::new(parent, dpi)
        .class(windows::core::w!("LISTBOX"))
        .ex_style(windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(
            WS_EX_CLIENTEDGE.0,
        ))
        .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(0x0100)) // LBS_NOTIFY
        .rect(LISTBOX.0, LISTBOX.1, LISTBOX.2, LISTBOX.3)
        .id(ID_UC_LISTBOX)
        .build()?;

    for &(id, x, w) in BUTTONS {
        let text = match id {
            ID_UC_BTN_ADD => crate::fl!("settings-user-commands-btn-add"),
            ID_UC_BTN_EDIT => crate::fl!("settings-user-commands-btn-edit"),
            ID_UC_BTN_DELETE => crate::fl!("dialog-registered-folders-btn-delete"),
            ID_UC_BTN_UP => crate::fl!("dialog-registered-folders-btn-up"),
            _ => crate::fl!("dialog-registered-folders-btn-down"),
        };
        ControlBuilder::new(parent, dpi)
            .class(windows::core::w!("BUTTON"))
            .text(&text)
            .rect(x, BTN_Y, w, BTN_H)
            .id(id)
            .build()?;
    }

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    // 編集中は**不完全な登録も保持する**（`user_commands()` の絞り込みは実行時のもので、
    // ここで落とすと打ちかけの登録が設定を開き直すたびに消える）。
    let entries = config.user_commands.clone().unwrap_or_default();
    let panel = UserCommandsPanel {
        container: parent,
        listbox,
        h_font,
        entries: RefCell::new(entries),
    };
    panel.populate();
    Ok(Box::new(panel))
}

impl UserCommandsPanel {
    /// リストボックスを現在の登録で組み直す。
    fn populate(&self) {
        unsafe {
            let _ = SendMessageW(self.listbox, LB_RESETCONTENT, None, None);
        }
        for entry in self.entries.borrow().iter() {
            let wide: Vec<u16> = list_label(entry)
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
        let taken = self.taken_aliases(None);
        let Some(entry) = UserCommandEditDialog::show(window, self.h_font, None, taken) else {
            return;
        };
        self.entries.borrow_mut().push(entry);
        self.populate();
        let last = self.entries.borrow().len() - 1;
        self.select(last);
    }

    fn handle_edit(&self, window: HWND) {
        let Some(index) = self.selected_index() else {
            return;
        };
        let current = self.entries.borrow().get(index).cloned();
        let Some(current) = current else { return };
        let taken = self.taken_aliases(Some(index));
        let Some(edited) = UserCommandEditDialog::show(window, self.h_font, Some(&current), taken)
        else {
            return;
        };
        self.entries.borrow_mut()[index] = edited;
        self.populate();
        self.select(index);
    }

    /// いま一覧にあるエイリアスのうち、`editing` の行を**除いた**もの（#1344）。
    ///
    /// 自分自身を含めると、エイリアスを変えずに引数だけ直したときに「そのエイリアスは
    /// 別のユーザーコマンドが使っています」と拒まれる。
    fn taken_aliases(&self, editing: Option<usize>) -> Vec<String> {
        self.entries
            .borrow()
            .iter()
            .enumerate()
            .filter(|(i, _)| Some(*i) != editing)
            .filter_map(|(_, entry)| entry.alias().map(str::to_string))
            .collect()
    }

    fn handle_delete(&self) {
        let Some(index) = self.selected_index() else {
            return;
        };
        {
            let mut entries = self.entries.borrow_mut();
            if index >= entries.len() {
                return;
            }
            entries.remove(index);
        }
        self.populate();
        // 消した位置に次の行を残す（末尾を消したときだけ 1 つ上へ）。
        let count = self.entries.borrow().len();
        if count > 0 {
            self.select(index.min(count - 1));
        }
    }

    fn handle_move(&self, delta: isize) {
        let Some(index) = self.selected_index() else {
            return;
        };
        let new_index = index as isize + delta;
        {
            let mut entries = self.entries.borrow_mut();
            if new_index < 0 || new_index as usize >= entries.len() {
                return;
            }
            entries.swap(index, new_index as usize);
        }
        self.populate();
        self.select(new_index as usize);
    }
}

/// リストボックスに出す 1 行。表示名・エイリアス・実行ファイルを並べる。
///
/// 実行ファイルも出すのは、同じ表示名で対象だけ違う登録（32bit / 64bit 版など）を
/// 見分けられるようにするため。表示名が空の（＝ランチャーに出ない）登録は、その旨を
/// 名前の代わりに出す——一覧から消すと「保存したのに無くなった」に見える。
///
/// エイリアス（#1344）は付いている登録だけ角括弧で添える。開かないと分からないと、
/// 「どれに名前を付けたか」を確かめるのに 1 件ずつ編集ダイアログを開くことになる。
fn list_label(entry: &UserCommandConfig) -> String {
    let name = entry
        .display_name()
        .map(str::to_string)
        .unwrap_or_else(|| crate::fl!("settings-user-commands-unnamed"));
    let name = match entry.alias() {
        Some(alias) => format!("{name} [{alias}]"),
        None => name,
    };
    match entry.program() {
        Some(program) => format!("{name}  —  {program}"),
        None => name,
    }
}

impl SettingsPanel for UserCommandsPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // 空でも `Some(vec![])` を書き出す。`None` へ畳むと
        // `skip_serializing_if = "Option::is_none"` でキーごと消え、**旧 config の登録が
        // 生き残る**（＝設定で消したのにランチャーへまだ出る。#855 と同型）。
        config.user_commands = Some(self.entries.borrow().clone());
    }

    fn reposition(&self, dpi: u32) {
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
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_UC_DESC_LABEL) {
                place(ctrl, DESC);
            }
            for &(id, x, w) in BUTTONS {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, (x, BTN_Y, w, BTN_H));
                }
            }
        }
        place(self.listbox, LISTBOX);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }

    fn forwards_commands(&self) -> bool {
        true
    }

    fn on_command(&self, window: HWND, id: i32) -> bool {
        match id {
            ID_UC_BTN_ADD => self.handle_add(window),
            ID_UC_BTN_EDIT => self.handle_edit(window),
            ID_UC_BTN_DELETE => self.handle_delete(),
            ID_UC_BTN_UP => self.handle_move(-1),
            ID_UC_BTN_DOWN => self.handle_move(1),
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: Option<&str>, program: Option<&str>) -> UserCommandConfig {
        UserCommandConfig {
            name: name.map(str::to_string),
            alias: None,
            program: program.map(str::to_string),
            args: None,
            working_dir: None,
        }
    }

    fn aliased(name: &str, alias: &str, program: &str) -> UserCommandConfig {
        UserCommandConfig {
            alias: Some(alias.to_string()),
            ..entry(Some(name), Some(program))
        }
    }

    /// 一覧の行は表示名と実行ファイルを並べ、名前が無い登録も**消さずに**出す。
    ///
    /// 消すと「保存したのに設定を開き直したら無くなった」に見える（実体は残っている）。
    #[test]
    fn the_list_shows_every_entry_including_incomplete_ones() {
        static INIT_I18N: std::sync::Once = std::sync::Once::new();
        INIT_I18N.call_once(|| {
            let _ = crate::infrastructure::i18n::init(None);
        });

        assert_eq!(
            list_label(&entry(Some("差分"), Some("diff.exe"))),
            "差分  —  diff.exe"
        );
        // エイリアス（#1344）を付けた登録は、開かなくても一覧でそれと分かる。
        assert_eq!(
            list_label(&aliased("差分", "win-merge", "diff.exe")),
            "差分 [win-merge]  —  diff.exe"
        );
        // 名前が無い登録も行としては出る（実行ファイルだけ書いた打ちかけ）。
        let unnamed = list_label(&entry(None, Some("diff.exe")));
        assert!(
            unnamed.ends_with("diff.exe"),
            "実行ファイルは出す: {unnamed}"
        );
        assert_ne!(
            unnamed, "  —  diff.exe",
            "名前欄が空でも空白ではなくその旨を出す"
        );
    }

    /// ボタンの帯はリストボックスの下に収まり、互いに重ならない。
    ///
    /// 重なると押せないボタンができる（DPI を上げたときに顕在化する）。
    #[test]
    fn the_buttons_sit_below_the_list_without_overlapping() {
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
}
