//! 「一般 > キーバインド」パネル（#1409）。コマンドごとの割当を確認・追加・削除・既定へ戻す。
//!
//! 上の一覧（ListView）がコマンド・現在のキー・既定のキーを並べ、選んだコマンドのキーが下の
//! 一覧に 1 件ずつ出る。1 件の追加は [`KeybindingEditDialog`] で行う。
//!
//! 編集はすべて [`KeymapDraft`] に当て、OK 押下時に `[keybindings]` へ書き戻す。**何も変えて
//! いなければ書き戻さない**——手書きの `[keybindings]`（コメント・並び・効いていない行）を
//! 整形し直して壊さないため。変えたときは既定との差分から作り直すので、元々効いていなかった
//! 手書きの行（不明なコマンド名など）は残らない。保存した割当は再起動せずに効く
//! （`SettingsChanged` → `binding::reload_from_config`）。
//!
//! **ユーザー定義コマンドの行はダイアログを開いた時点の登録から作る。** パネルどうしは OK まで
//! 値を共有しないので、同じダイアログの「ユーザーコマンド」でエイリアスを付け足した登録は
//! 開き直すまで一覧に出ず、エイリアスを変えた登録の割当は古いエイリアスのまま書き戻される
//! （読み込み時に「不明なコマンド名」として無視される——手書きでエイリアスを変えたときと同じ）。
//!
//! [`KeybindingEditDialog`]: crate::presentation::dialogs::keybinding_edit_dialog::KeybindingEditDialog

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LIST_VIEW_ITEM_STATE_FLAGS,
    LVCF_TEXT, LVCF_WIDTH, LVCOLUMNW, LVIF_TEXT, LVIS_FOCUSED, LVIS_SELECTED, LVITEMW,
    LVM_DELETEALLITEMS, LVM_ENSUREVISIBLE, LVM_GETNEXTITEM, LVM_INSERTCOLUMNW, LVM_INSERTITEMW,
    LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMSTATE, LVM_SETITEMW,
    LVNI_SELECTED, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHOWSELALWAYS,
    LVS_SINGLESEL, WC_LISTVIEWW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, GetDlgItem, GetWindowTextLengthW, GetWindowTextW, LB_ADDSTRING, LB_GETCURSEL,
    LB_RESETCONTENT, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos, SetWindowTextW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_EX_CLIENTEDGE, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{PCWSTR, PWSTR, w};

use crate::domain::config::AppConfig as Config;
use crate::presentation::command_registry::{self, Category, user_entries};
use crate::presentation::dialogs::control_builder::{
    ControlBuilder, GroupMember, LIST_BOX_SELECTABLE,
};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::keybinding_edit_dialog::{KeybindingEditDialog, target_label};
use crate::presentation::keyboard::binding::Scope;
use crate::presentation::keyboard::binding::keymap_draft::{DraftBinding, KeymapDraft, Target};

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はダイアログ全体で一意にする（#855）。2900 番台までが使用中。
pub const ID_KB_FILTER_LABEL: i32 = 3000;
pub const ID_KB_FILTER: i32 = 3001;
pub const ID_KB_LIST: i32 = 3002;
pub const ID_KB_KEYS_LABEL: i32 = 3003;
pub const ID_KB_KEYS: i32 = 3004;
pub const ID_KB_BTN_ADD: i32 = 3005;
pub const ID_KB_BTN_REMOVE: i32 = 3006;
pub const ID_KB_BTN_RESET: i32 = 3007;
pub const ID_KB_BTN_RESET_ALL: i32 = 3008;
pub const ID_KB_NOTE: i32 = 3009;

const EN_CHANGE: u32 = 0x0300;
const LBN_SELCHANGE: u32 = 1;
const BN_CLICKED: u32 = 0;

/// (id, x, y, w, h) の 96 DPI 基準レイアウト。パネル領域は 520×446（`settings_dialog/layout.rs`）。
const LAYOUT: &[(i32, i32, i32, i32, i32)] = &[
    (ID_KB_FILTER_LABEL, 16, 13, 90, 18),
    (ID_KB_FILTER, 110, 10, 240, 24),
    (ID_KB_LIST, 16, 42, 488, 208),
    (ID_KB_KEYS_LABEL, 16, 258, 488, 18),
    (ID_KB_KEYS, 16, 278, 360, 96),
    (ID_KB_BTN_ADD, 384, 278, 120, 28),
    (ID_KB_BTN_REMOVE, 384, 312, 120, 28),
    (ID_KB_BTN_RESET, 384, 346, 120, 28),
    (ID_KB_BTN_RESET_ALL, 16, 386, 160, 28),
    (ID_KB_NOTE, 184, 386, 320, 40),
];

/// コマンド一覧の列幅（96 DPI 基準）。合計は一覧の幅から縦スクロールバーぶんを引いた程度。
const COLUMN_WIDTHS: [i32; 3] = [210, 140, 110];

/// 一覧に並べるカテゴリの順（F1 のショートカット一覧と同じ、`Category` の宣言順）。
const CATEGORY_ORDER: [Category; 6] = [
    Category::Navigation,
    Category::FileOps,
    Category::Selection,
    Category::View,
    Category::Tab,
    Category::Misc,
];

/// 割当を持てるコマンドの全部。内蔵コマンドはカテゴリ順・宣言順、続けてエイリアスを持つ
/// ユーザー定義コマンド（#1344。`[keybindings]` から名指しできるのはエイリアスのある登録だけ）。
fn bindable_targets(config: &Config) -> Vec<Target> {
    let mut targets: Vec<Target> = CATEGORY_ORDER
        .iter()
        .flat_map(|category| {
            command_registry::COMMANDS
                .iter()
                .filter(move |c| c.category == *category)
                .map(|c| Target::Builtin(c.id))
        })
        .collect();
    targets.extend(
        user_entries::user_entries(config)
            .into_iter()
            .map(|e| Target::User(e.alias)),
    );
    targets
}

/// 1 件の割当の表記。文脈別の節（`strict`）に書いた割当だけ「一覧だけ / ツリーだけ」を添える
/// （平らな割当はコマンド固有の文脈で効くので、添えると一覧専用のコマンドが全部「一覧だけ」に
/// なって読みにくい）。
fn binding_label(b: &DraftBinding) -> String {
    let suffix = match (b.strict, b.scope) {
        (true, Scope::List) => crate::fl!("settings-keybindings-scope-list"),
        (true, Scope::Tree) => crate::fl!("settings-keybindings-scope-tree"),
        _ => String::new(),
    };
    format!("{}{suffix}", b.seq.display())
}

fn keys_text(bindings: &[DraftBinding]) -> String {
    bindings
        .iter()
        .map(binding_label)
        .collect::<Vec<_>>()
        .join(", ")
}

/// コマンド一覧の 1 行。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    target: Target,
    name: String,
    keys: String,
    defaults: String,
}

/// 一覧の行を組む（Win32 に触れない純関数）。`filter` は大文字小文字を無視した部分一致で、
/// 表示名・コマンド名・現在のキー・既定のキーのどれかに当たれば残す（キーから逆に引けるように。
/// 「このキーに今何が割り当たっているか」を確かめる手段がこれしか無い）。
fn rows(draft: &KeymapDraft, targets: &[Target], filter: &str) -> Vec<Row> {
    let needle = filter.trim().to_lowercase();
    targets
        .iter()
        .map(|t| Row {
            target: t.clone(),
            name: target_label(t),
            keys: keys_text(&draft.bindings_for(t)),
            defaults: keys_text(&draft.defaults_for(t)),
        })
        .filter(|r| {
            needle.is_empty()
                || [&r.name, &r.target.config_name(), &r.keys, &r.defaults]
                    .iter()
                    .any(|text| text.to_lowercase().contains(&needle))
        })
        .collect()
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// キーバインドカテゴリのパネル。
pub struct KeybindingsPanel {
    container: HWND,
    list: HWND,
    keys: HWND,
    filter: HWND,
    h_font: HFONT,
    draft: RefCell<KeymapDraft>,
    targets: Vec<Target>,
    /// いま一覧に出ている行の割当先（行の並び順）。
    shown: RefCell<Vec<Target>>,
    /// いま下の一覧に出ている割当（行の並び順）。
    shown_keys: RefCell<Vec<DraftBinding>>,
    /// 一覧の組み直し中。組み直しが起こす `LVN_ITEMCHANGED` を、組み直しの最後の 1 回にまとめる。
    repopulating: Cell<bool>,
}

/// キーバインドパネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    unsafe {
        let icce = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES,
        };
        let _ = InitCommonControlsEx(&icce);
    }

    let mut handles = Vec::with_capacity(LAYOUT.len());
    for &(ctrl_id, x, y, width, height) in LAYOUT {
        let text = match ctrl_id {
            ID_KB_FILTER_LABEL => crate::fl!("settings-keybindings-filter"),
            ID_KB_BTN_ADD => crate::fl!("settings-keybindings-btn-add"),
            ID_KB_BTN_REMOVE => crate::fl!("settings-keybindings-btn-remove"),
            ID_KB_BTN_RESET => crate::fl!("settings-keybindings-btn-reset"),
            ID_KB_BTN_RESET_ALL => crate::fl!("settings-keybindings-btn-reset-all"),
            ID_KB_NOTE => crate::fl!("settings-keybindings-note"),
            _ => String::new(),
        };
        let builder = ControlBuilder::new(parent, dpi)
            .text(&text)
            .rect(x, y, width, height)
            .id(ctrl_id);
        let builder = match ctrl_id {
            ID_KB_FILTER => builder
                .class(w!("EDIT"))
                .style(WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32)),
            ID_KB_LIST => builder.class(WC_LISTVIEWW).style(WINDOW_STYLE(
                WS_CHILD.0
                    | WS_VISIBLE.0
                    | WS_BORDER.0
                    | LVS_REPORT
                    | LVS_SHOWSELALWAYS
                    | LVS_SINGLESEL,
            )),
            ID_KB_KEYS => builder
                .class(w!("LISTBOX"))
                .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
                .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | LIST_BOX_SELECTABLE),
            ID_KB_BTN_ADD => builder.class(w!("BUTTON")),
            // 右の縦並びは矢印キーで隣へ移れるよう同じ群に置く（#1697）。
            ID_KB_BTN_REMOVE | ID_KB_BTN_RESET => builder
                .class(w!("BUTTON"))
                .group_member(GroupMember::Button),
            ID_KB_BTN_RESET_ALL => builder.class(w!("BUTTON")),
            _ => builder,
        };
        handles.push(builder.build()?);
    }
    let item = |ctrl_id: i32| {
        let index = LAYOUT.iter().position(|(id, ..)| *id == ctrl_id).unwrap();
        handles[index]
    };
    let list = item(ID_KB_LIST);

    unsafe {
        SendMessageW(
            list,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            Some(WPARAM(0)),
            Some(LPARAM(
                (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize,
            )),
        );
        let titles = [
            crate::fl!("settings-keybindings-col-command"),
            crate::fl!("settings-keybindings-col-keys"),
            crate::fl!("settings-keybindings-col-default"),
        ];
        for (i, (title, width)) in titles.iter().zip(COLUMN_WIDTHS).enumerate() {
            let mut text = wide(title);
            let mut col = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_WIDTH,
                cx: s(width, dpi),
                pszText: PWSTR(text.as_mut_ptr()),
                ..Default::default()
            };
            SendMessageW(
                list,
                LVM_INSERTCOLUMNW,
                Some(WPARAM(i)),
                Some(LPARAM(&mut col as *mut _ as isize)),
            );
        }
    }

    let all_ids: Vec<i32> = LAYOUT.iter().map(|(id, ..)| *id).collect();
    DialogHelper::apply_font_to_controls(parent, &all_ids, h_font);

    let panel = KeybindingsPanel {
        container: parent,
        list,
        keys: item(ID_KB_KEYS),
        filter: item(ID_KB_FILTER),
        h_font,
        draft: RefCell::new(KeymapDraft::from_config(&{
            // 既定列と差分の基準を、実際に効いている表（起動時に配列を判定して作った表）と揃える。
            let mut config = config.clone();
            crate::infrastructure::keyboard_layout::fill_if_missing(&mut config);
            config
        })),
        targets: bindable_targets(config),
        shown: RefCell::new(Vec::new()),
        shown_keys: RefCell::new(Vec::new()),
        repopulating: Cell::new(false),
    };
    panel.populate(None);
    Ok(Box::new(panel))
}

impl KeybindingsPanel {
    fn filter_text(&self) -> String {
        let length = unsafe { GetWindowTextLengthW(self.filter) };
        if length <= 0 {
            return String::new();
        }
        let mut buffer = vec![0u16; length as usize + 1];
        let written = unsafe { GetWindowTextW(self.filter, &mut buffer) };
        String::from_utf16_lossy(&buffer[..written.max(0) as usize])
    }

    fn selected_row(&self) -> Option<usize> {
        let index = unsafe {
            SendMessageW(
                self.list,
                LVM_GETNEXTITEM,
                Some(WPARAM(usize::MAX)),
                Some(LPARAM(LVNI_SELECTED as isize)),
            )
            .0
        };
        usize::try_from(index).ok()
    }

    fn selected_target(&self) -> Option<Target> {
        let row = self.selected_row()?;
        self.shown.borrow().get(row).cloned()
    }

    /// コマンド一覧を組み直す。`keep` の行があれば選び直す（無ければ選択なし）。
    ///
    /// 行の中身は先に組み終えてから ListView へ送る——送っている間に飛ぶ `LVN_ITEMCHANGED` が
    /// [`refresh_keys`](Self::refresh_keys) を呼んで `RefCell` を借りに来るため。
    fn populate(&self, keep: Option<Target>) {
        let built = rows(&self.draft.borrow(), &self.targets, &self.filter_text());
        *self.shown.borrow_mut() = built.iter().map(|r| r.target.clone()).collect();

        self.repopulating.set(true);
        unsafe {
            SendMessageW(self.list, LVM_DELETEALLITEMS, None, None);
            for (index, row) in built.iter().enumerate() {
                for (column, text) in [&row.name, &row.keys, &row.defaults].iter().enumerate() {
                    let mut text = wide(text);
                    let mut item = LVITEMW {
                        mask: LVIF_TEXT,
                        iItem: index as i32,
                        iSubItem: column as i32,
                        pszText: PWSTR(text.as_mut_ptr()),
                        ..Default::default()
                    };
                    let message = if column == 0 {
                        LVM_INSERTITEMW
                    } else {
                        LVM_SETITEMW
                    };
                    SendMessageW(
                        self.list,
                        message,
                        Some(WPARAM(0)),
                        Some(LPARAM(&mut item as *mut _ as isize)),
                    );
                }
            }
        }
        if let Some(row) = keep.and_then(|t| built.iter().position(|r| r.target == t)) {
            self.select_row(row);
        }
        self.repopulating.set(false);
        self.refresh_keys();
    }

    fn select_row(&self, row: usize) {
        let flags = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);
        let mut item = LVITEMW {
            stateMask: flags,
            state: flags,
            ..Default::default()
        };
        unsafe {
            SendMessageW(
                self.list,
                LVM_SETITEMSTATE,
                Some(WPARAM(row)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
            SendMessageW(
                self.list,
                LVM_ENSUREVISIBLE,
                Some(WPARAM(row)),
                Some(LPARAM(0)),
            );
        }
    }

    /// 選んだコマンドのキーを下の一覧へ出し、ボタンの有効/無効を合わせる。
    fn refresh_keys(&self) {
        let target = self.selected_target();
        let bindings = target
            .as_ref()
            .map(|t| self.draft.borrow().bindings_for(t))
            .unwrap_or_default();

        let label = target.as_ref().map_or_else(String::new, |t| {
            crate::fl!("settings-keybindings-keys-of", name = target_label(t))
        });
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_KB_KEYS_LABEL) {
                let text = wide(&label);
                let _ = SetWindowTextW(ctrl, PCWSTR(text.as_ptr()));
            }
            SendMessageW(self.keys, LB_RESETCONTENT, None, None);
            for b in &bindings {
                let text = wide(&binding_label(b));
                SendMessageW(
                    self.keys,
                    LB_ADDSTRING,
                    Some(WPARAM(0)),
                    Some(LPARAM(text.as_ptr() as isize)),
                );
            }
        }
        *self.shown_keys.borrow_mut() = bindings;
        self.update_buttons();
    }

    fn selected_key(&self) -> Option<DraftBinding> {
        let index = unsafe { SendMessageW(self.keys, LB_GETCURSEL, None, None).0 };
        let index = usize::try_from(index).ok()?;
        self.shown_keys.borrow().get(index).cloned()
    }

    fn update_buttons(&self) {
        let has_target = self.selected_target().is_some();
        let has_key = self.selected_key().is_some();
        for (ctrl_id, enabled) in [
            (ID_KB_BTN_ADD, has_target),
            (ID_KB_BTN_REMOVE, has_key),
            (ID_KB_BTN_RESET, has_target),
        ] {
            unsafe {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), ctrl_id) {
                    let _ = EnableWindow(ctrl, enabled);
                }
            }
        }
    }

    fn handle_add(&self, window: HWND) {
        let Some(target) = self.selected_target() else {
            return;
        };
        // 借用をモーダルループの外へ持ち出さない（複製を渡す）。
        let draft = self.draft.borrow().clone();
        let Some((seq, choice)) =
            KeybindingEditDialog::show(window, self.h_font, draft, target.clone())
        else {
            return;
        };
        if let Err(rejection) = self.draft.borrow_mut().assign(seq, choice, target.clone()) {
            // ダイアログが同じ判定で OK を止めているので、ここへ来るのは判定が食い違ったときだけ。
            log::warn!("keybindings panel: 割当を受け付けませんでした: {rejection:?}");
        }
        self.populate(Some(target));
    }

    fn handle_remove(&self) {
        let (Some(target), Some(binding)) = (self.selected_target(), self.selected_key()) else {
            return;
        };
        self.draft.borrow_mut().remove(&binding);
        self.populate(Some(target));
    }

    fn handle_reset(&self) {
        let Some(target) = self.selected_target() else {
            return;
        };
        self.draft.borrow_mut().reset_command(&target);
        self.populate(Some(target));
    }

    fn handle_reset_all(&self) {
        let keep = self.selected_target();
        self.draft.borrow_mut().reset_all();
        self.populate(keep);
    }
}

impl SettingsPanel for KeybindingsPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        let draft = self.draft.borrow();
        // 無変更なら手書きの `[keybindings]` に触れない（モジュール冒頭）。
        if draft.is_dirty() {
            config.keybindings = draft.to_entries();
        }
    }

    fn reposition(&self, dpi: u32) {
        for &(ctrl_id, x, y, width, height) in LAYOUT {
            unsafe {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), ctrl_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        s(x, dpi),
                        s(y, dpi),
                        s(width, dpi),
                        s(height, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
        }
        for (column, width) in COLUMN_WIDTHS.iter().enumerate() {
            unsafe {
                SendMessageW(
                    self.list,
                    LVM_SETCOLUMNWIDTH,
                    Some(WPARAM(column)),
                    Some(LPARAM(s(*width, dpi) as isize)),
                );
            }
        }
    }

    fn apply_font(&self, font: HFONT) {
        let all_ids: Vec<i32> = LAYOUT.iter().map(|(id, ..)| *id).collect();
        DialogHelper::apply_font_to_controls(self.container, &all_ids, font);
    }

    fn forwards_commands(&self) -> bool {
        true
    }

    fn on_command(&self, window: HWND, id: i32, code: u32) -> bool {
        match id {
            ID_KB_FILTER => {
                if code == EN_CHANGE {
                    self.populate(self.selected_target());
                }
            }
            ID_KB_KEYS => {
                if code == LBN_SELCHANGE {
                    self.update_buttons();
                }
            }
            ID_KB_BTN_ADD if code == BN_CLICKED => self.handle_add(window),
            ID_KB_BTN_REMOVE if code == BN_CLICKED => self.handle_remove(),
            ID_KB_BTN_RESET if code == BN_CLICKED => self.handle_reset(),
            ID_KB_BTN_RESET_ALL if code == BN_CLICKED => self.handle_reset_all(),
            ID_KB_BTN_ADD | ID_KB_BTN_REMOVE | ID_KB_BTN_RESET | ID_KB_BTN_RESET_ALL => {}
            _ => return false,
        }
        true
    }

    fn on_list_item_changed(&self, _window: HWND, id: i32) -> bool {
        if id != ID_KB_LIST {
            return false;
        }
        if !self.repopulating.get() {
            self.refresh_keys();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{KeybindingEntry, UserCommandConfig};
    use crate::presentation::components::menu;
    use std::collections::BTreeMap;

    fn init_i18n() {
        static INIT_I18N: std::sync::Once = std::sync::Once::new();
        INIT_I18N.call_once(|| {
            let _ = crate::infrastructure::i18n::init(None);
        });
    }

    /// 内蔵コマンドは全部並び、エイリアスを持つユーザー定義コマンドも並ぶ。
    ///
    /// 落ちるのは、レジストリのコマンドが一覧から漏れる（＝ GUI から割り当てられないコマンドが
    /// できる、#1530 の再来）か、`[keybindings]` から名指しできる登録が漏れるとき。
    #[test]
    fn every_bindable_command_is_listed() {
        let config = config_with_user();
        let targets = bindable_targets(&config);
        assert_eq!(
            targets
                .iter()
                .filter(|t| matches!(t, Target::Builtin(_)))
                .count(),
            command_registry::COMMANDS.len()
        );
        assert!(targets.contains(&Target::User("wm".into())));
    }

    fn config_with_user() -> Config {
        Config {
            user_commands: Some(vec![UserCommandConfig {
                name: Some("WinMerge".into()),
                program: Some("winmerge.exe".into()),
                alias: Some("wm".into()),
                ..Default::default()
            }]),
            ..Default::default()
        }
    }

    /// 絞り込みはキーからも引ける（「このキーに今何が割り当たっているか」の手段）。
    #[test]
    fn the_filter_matches_names_and_keys() {
        init_i18n();
        let config = Config {
            keybindings: Some(BTreeMap::from([(
                "F9".to_string(),
                KeybindingEntry::Command("new-folder".into()),
            )])),
            ..Default::default()
        };
        let draft = KeymapDraft::from_config(&config);
        let targets = bindable_targets(&config);

        let by_key = rows(&draft, &targets, "f9");
        assert_eq!(by_key.len(), 1, "{by_key:?}");
        assert_eq!(by_key[0].target, Target::Builtin(menu::IDM_DIR_NEW));
        assert!(by_key[0].keys.contains("F9"));
        assert!(by_key[0].defaults.contains('K'), "既定は K のまま見える");

        let by_name = rows(&draft, &targets, "NEW-FOLDER");
        assert!(
            by_name
                .iter()
                .any(|r| r.target == Target::Builtin(menu::IDM_DIR_NEW))
        );

        assert_eq!(rows(&draft, &targets, "").len(), targets.len());
    }

    /// 文脈別の節に書いた割当だけ「一覧だけ / ツリーだけ」を添える。
    #[test]
    fn only_scoped_bindings_carry_a_suffix() {
        init_i18n();
        let draft = KeymapDraft::from_config(&Config::default());
        let plain = draft
            .bindings_for(&Target::Builtin(menu::IDM_DIR_NEW))
            .remove(0);
        assert_eq!(binding_label(&plain), plain.seq.display());

        let scoped = DraftBinding {
            strict: true,
            scope: Scope::Tree,
            ..plain.clone()
        };
        assert_ne!(binding_label(&scoped), plain.seq.display());
    }

    /// 配置がパネルの枠（520×446）からはみ出さない。
    #[test]
    fn the_controls_fit_inside_the_panel() {
        for &(id, x, y, width, height) in LAYOUT {
            assert!(x + width <= 520 - 8, "id={id} が右へはみ出す");
            assert!(y + height <= 446, "id={id} が下へはみ出す");
        }
        assert!(COLUMN_WIDTHS.iter().sum::<i32>() <= 488 - 20);
    }
}
