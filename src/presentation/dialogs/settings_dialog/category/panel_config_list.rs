//! 「詳細設定 > 設定一覧」パネル（#2809）。`config.toml` のキーを about:config のように一覧し、
//! 専用パネルの無いキーを 1 つずつ編集する。
//!
//! 一覧に出すキーは [`config_catalog::CATALOG`]。編集は [`ConfigDraft`] に溜め、OK 押下時に
//! **変えたキーだけ**を書き戻す（何も変えていなければ config に触れない）。
//!
//! **専用パネルのあるキーと表の配列は読み取り専用。** 専用パネルは OK のとき開いた時点の自分の
//! 値で書き戻すので、一覧から書いても消える。値は見せ、編集欄・［適用］・［既定に戻す］は
//! 無効にして、専用パネルがあれば［パネルを開く］だけ有効にする。ダイアログ本体への依頼は
//! [`WM_SETTINGS_OPEN_CATEGORY`] を投函するだけで、受けて選択を切り替えるのは本体の仕事。

mod draft;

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
    ES_AUTOHSCROLL, GetDlgItem, GetWindowTextLengthW, GetWindowTextW, PostMessageW, SW_HIDE,
    SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos, SetWindowTextW, ShowWindow,
    WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_VISIBLE,
};
use windows::core::{PCWSTR, PWSTR, w};

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::{
    SettingsPanel, WM_SETTINGS_OPEN_CATEGORY,
};

use super::CATEGORIES;
use super::config_catalog::{ConfigKeySpec, KeyKind};
use draft::{ConfigDraft, State, candidates, hint, is_read_only, parse_edit};

// コントロール id はダイアログ全体で一意にする（#855）。3702 番までが使用中。
pub const ID_CL_FILTER_LABEL: i32 = 3710;
pub const ID_CL_FILTER: i32 = 3711;
pub const ID_CL_LIST: i32 = 3712;
pub const ID_CL_KEY: i32 = 3713;
pub const ID_CL_EDIT: i32 = 3714;
pub const ID_CL_COMBO: i32 = 3715;
pub const ID_CL_BTN_APPLY: i32 = 3716;
pub const ID_CL_BTN_RESET: i32 = 3717;
pub const ID_CL_BTN_OPEN: i32 = 3718;
pub const ID_CL_HINT: i32 = 3719;
pub const ID_CL_MESSAGE: i32 = 3720;

const EN_CHANGE: u32 = 0x0300;
const BN_CLICKED: u32 = 0;
const CBS_DROPDOWNLIST: u32 = 0x0003;
const CB_RESETCONTENT: u32 = 0x014B;
const CB_ADDSTRING: u32 = 0x0143;
const CB_GETCURSEL: u32 = 0x0147;
const CB_SETCURSEL: u32 = 0x014E;
const CBN_SELCHANGE: u32 = 1;

/// (id, x, y, w, h) の 96 DPI 基準レイアウト。パネル領域は 520×446（`settings_dialog/layout.rs`）。
///
/// 値の編集は EDIT と COMBOBOX を同じ位置に重ね、種類で片方だけ見せる。コンボの高さには
/// ドロップダウンぶんを含める（`CBS_DROPDOWNLIST` の慣例。閉じた高さは自動）。
const LAYOUT: &[(i32, i32, i32, i32, i32)] = &[
    (ID_CL_FILTER_LABEL, 16, 13, 90, 18),
    (ID_CL_FILTER, 110, 10, 240, 24),
    (ID_CL_LIST, 16, 42, 488, 200),
    (ID_CL_KEY, 16, 248, 488, 18),
    (ID_CL_EDIT, 16, 272, 360, 24),
    (ID_CL_COMBO, 16, 272, 360, 170),
    (ID_CL_BTN_APPLY, 384, 272, 120, 28),
    (ID_CL_BTN_RESET, 384, 306, 120, 28),
    (ID_CL_BTN_OPEN, 384, 340, 120, 28),
    (ID_CL_HINT, 16, 304, 360, 72),
    (ID_CL_MESSAGE, 16, 384, 488, 40),
];

/// 一覧の列幅（96 DPI 基準）。合計は一覧の幅から縦スクロールバーぶんを引いた程度。
const COLUMN_WIDTHS: [i32; 3] = [220, 170, 70];

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 設定一覧カテゴリのパネル。
pub struct ConfigListPanel {
    container: HWND,
    list: HWND,
    filter: HWND,
    edit: HWND,
    combo: HWND,
    draft: RefCell<ConfigDraft>,
    /// いま一覧に出ている行（行の並び順）。
    shown: RefCell<Vec<&'static ConfigKeySpec>>,
    /// 一覧の組み直し・行の更新中。それが起こす `LVN_ITEMCHANGED` を無視する。
    repopulating: Cell<bool>,
    /// 値の欄を利用者が変えたが、まだ［適用］していない。
    ///
    /// 値の欄で Enter を押すとダイアログの既定ボタン（OK）が走る。［適用］を押す前の入力が
    /// そこで黙って捨てられないよう、OK の保存より前にこれを確定する
    /// （[`commit_pending`](SettingsPanel::commit_pending)。受け付けなければ保存しない）。
    pending: Cell<bool>,
}

/// 設定一覧パネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    Ok(Box::new(build(parent, h_font, dpi, config)?))
}

fn build(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<ConfigListPanel> {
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
            ID_CL_FILTER_LABEL => crate::fl!("settings-config-list-filter"),
            ID_CL_BTN_APPLY => crate::fl!("settings-config-list-btn-apply"),
            ID_CL_BTN_RESET => crate::fl!("settings-config-list-btn-reset"),
            ID_CL_BTN_OPEN => crate::fl!("settings-config-list-btn-open"),
            _ => String::new(),
        };
        let builder = ControlBuilder::new(parent, dpi)
            .text(&text)
            .rect(x, y, width, height)
            .id(ctrl_id);
        let builder = match ctrl_id {
            ID_CL_FILTER | ID_CL_EDIT => builder
                .class(w!("EDIT"))
                .style(WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32)),
            ID_CL_LIST => builder.class(WC_LISTVIEWW).style(WINDOW_STYLE(
                WS_CHILD.0
                    | WS_VISIBLE.0
                    | WS_BORDER.0
                    | LVS_REPORT
                    | LVS_SHOWSELALWAYS
                    | LVS_SINGLESEL,
            )),
            // 初期は不可視。選んだキーの種類で EDIT とどちらかを見せる。
            ID_CL_COMBO => builder
                .class(w!("COMBOBOX"))
                .style(WS_CHILD | WINDOW_STYLE(CBS_DROPDOWNLIST)),
            ID_CL_BTN_APPLY => builder.class(w!("BUTTON")),
            // 右の縦並びは矢印キーで隣へ移れるよう同じ群に置く（#1697）。
            ID_CL_BTN_RESET | ID_CL_BTN_OPEN => builder
                .class(w!("BUTTON"))
                .group_member(GroupMember::Button),
            _ => builder,
        };
        handles.push(builder.build()?);
    }
    let item = |ctrl_id: i32| {
        let index = LAYOUT.iter().position(|(id, ..)| *id == ctrl_id).unwrap();
        handles[index]
    };
    let list = item(ID_CL_LIST);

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
            crate::fl!("settings-config-list-col-key"),
            crate::fl!("settings-config-list-col-value"),
            crate::fl!("settings-config-list-col-state"),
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

    let panel = ConfigListPanel {
        container: parent,
        list,
        filter: item(ID_CL_FILTER),
        edit: item(ID_CL_EDIT),
        combo: item(ID_CL_COMBO),
        draft: RefCell::new(ConfigDraft::new(config.clone())),
        shown: RefCell::new(Vec::new()),
        repopulating: Cell::new(false),
        pending: Cell::new(false),
    };
    panel.populate(None);
    Ok(panel)
}

impl ConfigListPanel {
    fn control(&self, ctrl_id: i32) -> Option<HWND> {
        unsafe { GetDlgItem(Some(self.container), ctrl_id) }.ok()
    }

    fn text_of(hwnd: HWND) -> String {
        let length = unsafe { GetWindowTextLengthW(hwnd) };
        if length <= 0 {
            return String::new();
        }
        let mut buffer = vec![0u16; length as usize + 1];
        let written = unsafe { GetWindowTextW(hwnd, &mut buffer) };
        String::from_utf16_lossy(&buffer[..written.max(0) as usize])
    }

    fn set_text(&self, ctrl_id: i32, text: &str) {
        if let Some(ctrl) = self.control(ctrl_id) {
            let text = wide(text);
            unsafe {
                let _ = SetWindowTextW(ctrl, PCWSTR(text.as_ptr()));
            }
        }
    }

    fn set_enabled(&self, ctrl_id: i32, enabled: bool) {
        if let Some(ctrl) = self.control(ctrl_id) {
            unsafe {
                let _ = EnableWindow(ctrl, enabled);
            }
        }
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

    fn selected_spec(&self) -> Option<&'static ConfigKeySpec> {
        let row = self.selected_row()?;
        self.shown.borrow().get(row).copied()
    }

    fn row_texts(&self, spec: &ConfigKeySpec) -> [String; 3] {
        let draft = self.draft.borrow();
        let state = match draft.state(spec) {
            State::Default => crate::fl!("settings-config-list-state-default"),
            State::Set => crate::fl!("settings-config-list-state-set"),
            State::Edited => crate::fl!("settings-config-list-state-edited"),
        };
        [spec.key.to_string(), draft.display_value(spec), state]
    }

    fn put_cell(&self, row: usize, column: usize, text: &str) {
        let mut text = wide(text);
        let mut item = LVITEMW {
            mask: LVIF_TEXT,
            iItem: row as i32,
            iSubItem: column as i32,
            pszText: PWSTR(text.as_mut_ptr()),
            ..Default::default()
        };
        let message = if column == 0 {
            LVM_INSERTITEMW
        } else {
            LVM_SETITEMW
        };
        unsafe {
            SendMessageW(
                self.list,
                message,
                Some(WPARAM(0)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
        }
    }

    /// 一覧を組み直す。`keep` のキーの行があれば選び直す（無ければ選択なし）。
    ///
    /// 行の中身は先に組み終えてから ListView へ送る——送っている間に飛ぶ `LVN_ITEMCHANGED` が
    /// `RefCell` を借りに来るため。
    fn populate(&self, keep: Option<&'static str>) {
        let rows = self.draft.borrow().rows(&Self::text_of(self.filter));
        let texts: Vec<[String; 3]> = rows.iter().map(|spec| self.row_texts(spec)).collect();
        *self.shown.borrow_mut() = rows.clone();

        self.repopulating.set(true);
        unsafe {
            SendMessageW(self.list, LVM_DELETEALLITEMS, None, None);
        }
        for (row, cells) in texts.iter().enumerate() {
            for (column, text) in cells.iter().enumerate() {
                self.put_cell(row, column, text);
            }
        }
        if let Some(row) = keep.and_then(|key| rows.iter().position(|spec| spec.key == key)) {
            self.select_row(row);
        }
        self.repopulating.set(false);
        self.refresh_editor();
    }

    /// 選択行の「値」「状態」列だけを書き換える。
    fn refresh_row(&self, spec: &'static ConfigKeySpec) {
        let Some(row) = self.shown.borrow().iter().position(|s| s.key == spec.key) else {
            return;
        };
        let cells = self.row_texts(spec);
        self.repopulating.set(true);
        self.put_cell(row, 1, &cells[1]);
        self.put_cell(row, 2, &cells[2]);
        self.repopulating.set(false);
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

    /// 選んだキーに合わせて、編集欄・ボタン・ヒントを更新する。値の欄を入れ直すので、
    /// ［適用］していない入力は捨てる（行を選び直したら、前の行の入力は持ち越さない）。
    fn refresh_editor(&self) {
        self.fill_editor();
        self.pending.set(false);
    }

    fn fill_editor(&self) {
        self.set_text(ID_CL_MESSAGE, "");
        let Some(spec) = self.selected_spec() else {
            self.set_text(ID_CL_KEY, "");
            self.set_text(ID_CL_HINT, "");
            self.show_editor(false);
            for ctrl_id in [
                ID_CL_EDIT,
                ID_CL_COMBO,
                ID_CL_BTN_APPLY,
                ID_CL_BTN_RESET,
                ID_CL_BTN_OPEN,
            ] {
                self.set_enabled(ctrl_id, false);
            }
            self.set_text(ID_CL_EDIT, "");
            return;
        };

        let read_only = is_read_only(spec);
        let (current, shown) = {
            let draft = self.draft.borrow();
            (draft.current_value(spec), draft.display_value(spec))
        };

        self.set_text(ID_CL_KEY, spec.key);
        self.set_text(ID_CL_HINT, &hint(spec));

        match candidates(spec) {
            Some(options) => {
                self.show_editor(true);
                let selected = current
                    .as_ref()
                    .map(|v| match v {
                        toml::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .or_else(|| spec.effective.map(|f| f(&Config::default())));
                self.fill_combo(&options, selected.as_deref());
            }
            None => {
                self.show_editor(false);
                // 未設定の入力欄は空（既定の表示は「値」列にある）。表の配列は件数を見せる。
                let text = match (&current, spec.kind) {
                    (None, _) => String::new(),
                    (Some(_), KeyKind::TableArray | KeyKind::Literal) => shown,
                    (Some(toml::Value::String(s)), _) => s.clone(),
                    (Some(other), _) => other.to_string(),
                };
                self.set_text(ID_CL_EDIT, &text);
            }
        }

        let has_value = current.is_some();
        self.set_enabled(ID_CL_EDIT, !read_only);
        self.set_enabled(ID_CL_COMBO, !read_only);
        self.set_enabled(ID_CL_BTN_APPLY, !read_only);
        self.set_enabled(ID_CL_BTN_RESET, !read_only && has_value);
        self.set_enabled(ID_CL_BTN_OPEN, spec.owner.is_some());
    }

    /// `combo` を見せるなら EDIT を隠す（逆も）。
    fn show_editor(&self, combo: bool) {
        unsafe {
            let _ = ShowWindow(self.combo, if combo { SW_SHOW } else { SW_HIDE });
            let _ = ShowWindow(self.edit, if combo { SW_HIDE } else { SW_SHOW });
        }
    }

    fn fill_combo(&self, options: &[&str], selected: Option<&str>) {
        unsafe {
            SendMessageW(self.combo, CB_RESETCONTENT, None, None);
            for option in options {
                let text = wide(option);
                SendMessageW(
                    self.combo,
                    CB_ADDSTRING,
                    Some(WPARAM(0)),
                    Some(LPARAM(text.as_ptr() as isize)),
                );
            }
            let index = selected
                .and_then(|s| options.iter().position(|o| *o == s))
                .unwrap_or(usize::MAX);
            SendMessageW(
                self.combo,
                CB_SETCURSEL,
                Some(WPARAM(index)),
                Some(LPARAM(0)),
            );
        }
    }

    /// 入力された値（コンボなら選んだ候補、入力欄なら文字列）。コンボで未選択なら `None`。
    fn input_text(&self, spec: &ConfigKeySpec) -> Option<String> {
        match candidates(spec) {
            Some(options) => {
                let index = unsafe { SendMessageW(self.combo, CB_GETCURSEL, None, None).0 };
                let index = usize::try_from(index).ok()?;
                options.get(index).map(|o| o.to_string())
            }
            None => Some(Self::text_of(self.edit)),
        }
    }

    /// 結果を反映する。成功なら行と編集欄を更新し、失敗なら理由をメッセージ欄に出す。
    fn finish(&self, spec: &'static ConfigKeySpec, result: Result<(), draft::Reject>) {
        match result {
            Ok(()) => {
                self.refresh_row(spec);
                self.refresh_editor();
            }
            Err(rejection) => self.set_text(ID_CL_MESSAGE, &rejection.message()),
        }
    }

    fn handle_apply(&self) {
        let Some(spec) = self.selected_spec() else {
            return;
        };
        let Some(text) = self.input_text(spec) else {
            return;
        };
        let result = parse_edit(spec, &text)
            .and_then(|value| self.draft.borrow_mut().apply(spec.key, value));
        self.finish(spec, result);
    }

    fn handle_reset(&self) {
        let Some(spec) = self.selected_spec() else {
            return;
        };
        let result = self.draft.borrow_mut().apply(spec.key, None);
        self.finish(spec, result);
    }

    fn handle_open(&self, window: HWND) {
        let Some(owner) = self.selected_spec().and_then(|spec| spec.owner) else {
            return;
        };
        let Some(index) = CATEGORIES.iter().position(|c| c.id == owner) else {
            return;
        };
        // 送らず投函する: いまの `on_command` を抜けてから、本体がツリーの選択を切り替える。
        unsafe {
            let _ = PostMessageW(
                Some(window),
                WM_SETTINGS_OPEN_CATEGORY,
                WPARAM(index),
                LPARAM(0),
            );
        }
    }
}

impl SettingsPanel for ConfigListPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        self.draft.borrow().write(config);
    }

    /// ［適用］していない入力を［適用］と同じ経路で確定する。受け付けなければ理由を
    /// メッセージ欄に出して `false`（OK は保存も閉じもしない）。
    fn commit_pending(&self) -> bool {
        if !self.pending.get() {
            return true;
        }
        let Some(spec) = self.selected_spec() else {
            return true;
        };
        let Some(text) = self.input_text(spec) else {
            return true;
        };
        let result = parse_edit(spec, &text)
            .and_then(|value| self.draft.borrow_mut().apply(spec.key, value));
        let accepted = result.is_ok();
        self.finish(spec, result);
        accepted
    }

    fn reposition(&self, dpi: u32) {
        for &(ctrl_id, x, y, width, height) in LAYOUT {
            if let Some(ctrl) = self.control(ctrl_id) {
                unsafe {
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
            ID_CL_FILTER => {
                if code == EN_CHANGE {
                    self.populate(self.selected_spec().map(|spec| spec.key));
                }
            }
            ID_CL_BTN_APPLY if code == BN_CLICKED => self.handle_apply(),
            ID_CL_BTN_RESET if code == BN_CLICKED => self.handle_reset(),
            ID_CL_BTN_OPEN if code == BN_CLICKED => self.handle_open(window),
            ID_CL_EDIT if code == EN_CHANGE => self.pending.set(true),
            ID_CL_COMBO if code == CBN_SELCHANGE => self.pending.set(true),
            // 値の入力欄・コンボ・ボタンのほかの通知は何もしない（自分の id なので処理済み）。
            ID_CL_EDIT | ID_CL_COMBO | ID_CL_BTN_APPLY | ID_CL_BTN_RESET | ID_CL_BTN_OPEN => {}
            _ => return false,
        }
        true
    }

    fn on_list_item_changed(&self, _window: HWND, id: i32) -> bool {
        if id != ID_CL_LIST {
            return false;
        }
        if !self.repopulating.get() {
            self.refresh_editor();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

    /// 配置がパネルの枠（520×446）からはみ出さない。
    #[test]
    fn the_controls_fit_inside_the_panel() {
        for &(id, x, y, width, height) in LAYOUT {
            assert!(x + width <= 520 - 8, "id={id} が右へはみ出す");
            assert!(y + height <= 446, "id={id} が下へはみ出す");
        }
        assert!(COLUMN_WIDTHS.iter().sum::<i32>() <= 488 - 20);
    }

    const TIMEOUT: &str = "network.reachability_timeout_ms";

    fn timeout_of(config: &Config) -> Option<u32> {
        config
            .network
            .as_ref()
            .and_then(|n| n.reachability_timeout_ms)
    }

    /// 実物のコントロールでパネルを作り、`key` の行を選んだ状態にする。
    fn panel_with_selected(host: &PanelHost, key: &str) -> ConfigListPanel {
        let panel = build(host.container(), HFONT::default(), 96, &Config::default()).unwrap();
        let row = panel
            .shown
            .borrow()
            .iter()
            .position(|spec| spec.key == key)
            .unwrap();
        panel.select_row(row);
        panel.refresh_editor();
        panel
    }

    fn type_into_value(panel: &ConfigListPanel, text: &str) {
        let text = wide(text);
        unsafe {
            let _ = SetWindowTextW(panel.edit, PCWSTR(text.as_ptr()));
        }
        // 利用者の入力なら EN_CHANGE が転送されて届く。
        panel.on_command(panel.container, ID_CL_EDIT, EN_CHANGE);
    }

    /// 値の欄に入れて［適用］せずに OK（値の欄の Enter は既定ボタンの OK）を押しても、入力が
    /// 捨てられずに書かれる。
    #[test]
    fn an_unapplied_input_is_written_on_ok() {
        let host = PanelHost::visible();
        let panel = panel_with_selected(&host, TIMEOUT);
        type_into_value(&panel, "1500");

        assert!(panel.commit_pending(), "受け付ける入力は確定できる");
        let mut config = Config::default();
        panel.write_to_config(&mut config);
        assert_eq!(timeout_of(&config), Some(1500));
    }

    /// 行を選び直したら、前の行の未適用の入力は持ち越さない。プログラムが値の欄を入れ直した
    /// だけでも書かない（未適用の印は利用者の入力でだけ立つ）。
    #[test]
    fn selecting_another_row_drops_the_unapplied_input() {
        let host = PanelHost::visible();
        let panel = panel_with_selected(&host, TIMEOUT);
        type_into_value(&panel, "1500");
        panel.refresh_editor();

        assert!(panel.commit_pending());
        let mut config = Config::default();
        panel.write_to_config(&mut config);
        assert_eq!(timeout_of(&config), None);
    }

    /// 受け付けない未適用の入力では OK が止まる。理由は［適用］と同じくメッセージ欄に出て、
    /// 入力は欄に残る（ログに書くだけで閉じると、保存されたように見えたまま入力が消える）。
    #[test]
    fn a_rejected_unapplied_input_stops_ok_and_shows_why() {
        let host = PanelHost::visible();
        let panel = panel_with_selected(&host, TIMEOUT);
        type_into_value(&panel, "abc");

        assert!(!panel.commit_pending(), "不正な入力で OK を止める");
        let message = ConfigListPanel::text_of(panel.control(ID_CL_MESSAGE).unwrap());
        assert_eq!(message, draft::Reject::NotANumber.message());
        assert_eq!(
            ConfigListPanel::text_of(panel.edit),
            "abc",
            "入力を消さない"
        );

        // 直してから OK すれば通る（未確定の印は拒否では消えない）。
        type_into_value(&panel, "1500");
        assert!(panel.commit_pending());
        let mut config = Config::default();
        panel.write_to_config(&mut config);
        assert_eq!(timeout_of(&config), Some(1500));
    }
}
