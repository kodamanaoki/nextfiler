//! 保存可能フィルターのプリセット（#1451）を登録・削除・並べ替えるパネル。
//!
//! 呼び出し側は「プリセットで絞り込み」のポップアップ（`filter_preset_menu` の下段）・
//! Omnibar の `search-saved-filter`・`copy-filtered` / `move-filtered` / `delete-filtered`
//! （#2240）で、ここは
//! **登録側**だけを持つ。パターンマークのプリセット（#1487, [`panel_mark_presets`]）と同じ形を
//! 採る——即時フィルター／検索の入力欄は Omnibar の 1 行しかなく、登録用の欄を並べる場所が
//! 無いためである。
//!
//! [`panel_mark_presets`]: super::panel_mark_presets
//!
//! 名前の扱い（空名は登録しない・同名は上書き・並び順は保存順）は
//! [`named_presets`](crate::domain::named_presets) が持つ——他のプリセットと**同じ規則**で、
//! 器（config の配列）だけが別。

use std::cell::RefCell;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    EN_CHANGE, GetDlgItem, GetWindowTextLengthW, GetWindowTextW, LB_ADDSTRING, LB_GETCURSEL,
    LB_RESETCONTENT, LB_SETCURSEL, LBN_SELCHANGE, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW,
    SetWindowPos, SetWindowTextW, WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_EX_CLIENTEDGE, WS_VISIBLE,
    WS_VSCROLL,
};
use windows::core::{HSTRING, w};

use crate::domain::config::{AppConfig as Config, SavedFilterConfig};
use crate::domain::named_presets::{self, NamedPreset};
use crate::presentation::dialogs::control_builder::{
    ControlBuilder, GroupMember, LIST_BOX_SELECTABLE,
};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::layout_constants::LABEL_LINE_H;
use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

pub const ID_SF_LISTBOX: i32 = 2800;
pub const ID_SF_NAME_LABEL: i32 = 2801;
pub const ID_SF_NAME_EDIT: i32 = 2802;
pub const ID_SF_QUERY_LABEL: i32 = 2803;
pub const ID_SF_QUERY_EDIT: i32 = 2804;
pub const ID_SF_BTN_SAVE: i32 = 2805;
pub const ID_SF_BTN_DELETE: i32 = 2806;
pub const ID_SF_BTN_UP: i32 = 2807;
pub const ID_SF_BTN_DOWN: i32 = 2808;
pub const ID_SF_HINT: i32 = 2809;
pub const ID_SF_SYNTAX: i32 = 2810;

/// `SS_LEFT`（左寄せ・折り返しあり, #967）。
const SS_LEFT: u32 = 0x0000;

// レイアウト（96 DPI 基準）。パネルの使える幅は DIALOG_CLIENT_WIDTH(700) - LEFT_PANE_WIDTH(180) - 32 = 488。
const MARGIN: i32 = 16;
const CONTENT_W: i32 = 488;
const LIST_Y: i32 = 16;
/// 一覧の高さ。**説明の 2 本に要る高さを先に取り、残りをここへ回す**（#1384）。説明は折り返す
/// ので、足りないと**溢れた行が枠の下へ静かに切れる**——一覧は 1 行足りなくてもスクロールする。
const LIST_H: i32 = 120;
const ROW_H: i32 = 24;
const LABEL_W: i32 = 84;
const FIELD_X: i32 = MARGIN + LABEL_W; // 100
const NAME_Y: i32 = LIST_Y + LIST_H + 12; // 148
const NAME_W: i32 = 200;
const QUERY_Y: i32 = NAME_Y + ROW_H + 8; // 180
const QUERY_W: i32 = CONTENT_W - LABEL_W; // 404
const BTN_Y: i32 = QUERY_Y + ROW_H + 12; // 216
const BTN_H: i32 = 30;
const BTN_SAVE_X: i32 = MARGIN;
const BTN_SAVE_W: i32 = 96;
const BTN_DELETE_X: i32 = BTN_SAVE_X + BTN_SAVE_W + 8; // 120
const BTN_DELETE_W: i32 = 96;
const BTN_UP_X: i32 = BTN_DELETE_X + BTN_DELETE_W + 8; // 224
const BTN_UP_W: i32 = 40;
const BTN_DOWN_X: i32 = BTN_UP_X + BTN_UP_W + 8; // 272
const BTN_DOWN_W: i32 = 40;
/// 説明は 2 本に分けてある。**1 本にまとめない**——`ftl_message`（行数の見積もりが読む口）は
/// 1 行で書かれた `key = value` しか扱えないので、複数行の Fluent 値にすると
/// [`label_heights_fit_both_languages`] が測れなくなり、溢れを見張れなくなる。
const HINT_Y: i32 = BTN_Y + BTN_H + 12; // 258
/// 概要は 4 行ぶん（ja / en とも 3 行必要。1 行ぶんを余白として持つ）。
const HINT_H: i32 = LABEL_LINE_H * 4;
const SYNTAX_Y: i32 = HINT_Y + HINT_H + 4; // 342
/// 書式の説明も 4 行ぶん（ja / en とも 3 行必要）。
const SYNTAX_H: i32 = LABEL_LINE_H * 4;

const ALL_IDS: [i32; 11] = [
    ID_SF_LISTBOX,
    ID_SF_NAME_LABEL,
    ID_SF_NAME_EDIT,
    ID_SF_QUERY_LABEL,
    ID_SF_QUERY_EDIT,
    ID_SF_BTN_SAVE,
    ID_SF_BTN_DELETE,
    ID_SF_BTN_UP,
    ID_SF_BTN_DOWN,
    ID_SF_HINT,
    ID_SF_SYNTAX,
];

/// 位置とサイズを 1 か所で持つ（生成と DPI 変更時の再配置で同じ値を使う）。
const RECTS: [(i32, i32, i32, i32, i32); 11] = [
    (ID_SF_LISTBOX, MARGIN, LIST_Y, CONTENT_W, LIST_H),
    (ID_SF_NAME_LABEL, MARGIN, NAME_Y + 4, LABEL_W, 20),
    (ID_SF_NAME_EDIT, FIELD_X, NAME_Y, NAME_W, ROW_H),
    (ID_SF_QUERY_LABEL, MARGIN, QUERY_Y + 4, LABEL_W, 20),
    (ID_SF_QUERY_EDIT, FIELD_X, QUERY_Y, QUERY_W, ROW_H),
    (ID_SF_BTN_SAVE, BTN_SAVE_X, BTN_Y, BTN_SAVE_W, BTN_H),
    (ID_SF_BTN_DELETE, BTN_DELETE_X, BTN_Y, BTN_DELETE_W, BTN_H),
    (ID_SF_BTN_UP, BTN_UP_X, BTN_Y, BTN_UP_W, BTN_H),
    (ID_SF_BTN_DOWN, BTN_DOWN_X, BTN_Y, BTN_DOWN_W, BTN_H),
    (ID_SF_HINT, MARGIN, HINT_Y, CONTENT_W, HINT_H),
    (ID_SF_SYNTAX, MARGIN, SYNTAX_Y, CONTENT_W, SYNTAX_H),
];

/// 保存可能フィルターのプリセットを編集するパネル。
///
/// 値の保持源は config ではなくこの `RefCell`——追加・削除・並べ替えの途中経過を持つ必要が
/// あり、OK で初めて [`write_to_config`](SettingsPanel::write_to_config) が書き出す。
pub struct SavedFiltersPanel {
    container: HWND,
    listbox: HWND,
    name_edit: HWND,
    query_edit: HWND,
    presets: RefCell<Vec<SavedFilterConfig>>,
}

/// パネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let presets = named_presets::sanitize(config.saved_filters.clone().unwrap_or_default());

    let listbox = ControlBuilder::new(parent, dpi)
        .class(w!("LISTBOX"))
        .ex_style(windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(
            WS_EX_CLIENTEDGE.0,
        ))
        .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | LIST_BOX_SELECTABLE)
        .rect(MARGIN, LIST_Y, CONTENT_W, LIST_H)
        .id(ID_SF_LISTBOX)
        .build()?;
    populate(listbox, &presets);

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-saved-filters-name-label"))
        .rect(MARGIN, NAME_Y + 4, LABEL_W, 20)
        .id(ID_SF_NAME_LABEL)
        .build()?;
    let name_edit = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .style(WS_CHILD | WS_VISIBLE | WS_BORDER)
        .rect(FIELD_X, NAME_Y, NAME_W, ROW_H)
        .id(ID_SF_NAME_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-saved-filters-query-label"))
        .rect(MARGIN, QUERY_Y + 4, LABEL_W, 20)
        .id(ID_SF_QUERY_LABEL)
        .build()?;
    let query_edit = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .style(WS_CHILD | WS_VISIBLE | WS_BORDER)
        .rect(FIELD_X, QUERY_Y, QUERY_W, ROW_H)
        .id(ID_SF_QUERY_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-mark-presets-btn-save"))
        .rect(BTN_SAVE_X, BTN_Y, BTN_SAVE_W, BTN_H)
        .id(ID_SF_BTN_SAVE)
        .build()?;
    // 以降は同じ帯の 2 個目以降。矢印キーで隣のボタンへ移れる Win32 の作法を残す（#1697）。
    for (id, text, x, width) in [
        (
            ID_SF_BTN_DELETE,
            crate::fl!("dialog-registered-folders-btn-delete"),
            BTN_DELETE_X,
            BTN_DELETE_W,
        ),
        (
            ID_SF_BTN_UP,
            crate::fl!("dialog-registered-folders-btn-up"),
            BTN_UP_X,
            BTN_UP_W,
        ),
        (
            ID_SF_BTN_DOWN,
            crate::fl!("dialog-registered-folders-btn-down"),
            BTN_DOWN_X,
            BTN_DOWN_W,
        ),
    ] {
        ControlBuilder::new(parent, dpi)
            .class(w!("BUTTON"))
            .text(&text)
            .group_member(GroupMember::Button)
            .rect(x, BTN_Y, width, BTN_H)
            .id(id)
            .build()?;
    }

    for (id, text, y, height) in [
        (
            ID_SF_HINT,
            crate::fl!("settings-saved-filters-hint"),
            HINT_Y,
            HINT_H,
        ),
        (
            ID_SF_SYNTAX,
            crate::fl!("settings-saved-filters-syntax"),
            SYNTAX_Y,
            SYNTAX_H,
        ),
    ] {
        ControlBuilder::new(parent, dpi)
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_LEFT))
            .text(&text)
            .rect(MARGIN, y, CONTENT_W, height)
            .id(id)
            .build()?;
    }

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    let panel = SavedFiltersPanel {
        container: parent,
        listbox,
        name_edit,
        query_edit,
        presets: RefCell::new(presets),
    };
    panel.apply_button_states();
    Ok(Box::new(panel))
}

impl SettingsPanel for SavedFiltersPanel {
    fn container(&self) -> HWND {
        self.container
    }

    /// 登録 0 件はセクションごと書かない（`skip_serializing_if` と合わせ、全部消した状態が
    /// 「キーが無い＝0 件」として素直に往復する）。
    fn write_to_config(&self, config: &mut Config) {
        let presets = self.presets.borrow();
        config.saved_filters = (!presets.is_empty()).then(|| presets.clone());
    }

    fn reposition(&self, dpi: u32) {
        for (id, x, y, width, height) in RECTS {
            if let Ok(ctrl) = unsafe { GetDlgItem(Some(self.container), id) } {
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
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }

    fn forwards_commands(&self) -> bool {
        true
    }

    /// 一覧と名前欄は**通知コードで絞る**（#1946）。id だけで分けると、一覧のフォーカスが
    /// 出入りしただけで `load_selected_into_fields` が走って編集中の欄が選択行の値へ戻る。
    ///
    /// 絞るのは腕の中身だけで、id が自分のものなら通知コードによらず `true`（処理済み）を
    /// 返す——`false` を返すと後続パネルへ id が流れる（[`SettingsPanel::on_command`] 参照）。
    fn on_command(&self, _window: HWND, id: i32, code: u32) -> bool {
        match id {
            ID_SF_LISTBOX => {
                if code == LBN_SELCHANGE {
                    self.load_selected_into_fields();
                }
                true
            }
            ID_SF_NAME_EDIT => {
                if code == EN_CHANGE {
                    self.apply_button_states();
                }
                true
            }
            ID_SF_BTN_SAVE => {
                self.save();
                true
            }
            ID_SF_BTN_DELETE => {
                self.delete();
                true
            }
            ID_SF_BTN_UP => {
                self.move_by(-1);
                true
            }
            ID_SF_BTN_DOWN => {
                self.move_by(1);
                true
            }
            _ => false,
        }
    }
}

impl SavedFiltersPanel {
    /// 一覧で選んでいる行の名前と条件式を入力欄へ写す。
    fn load_selected_into_fields(&self) {
        let presets = self.presets.borrow();
        let Some(preset) = selected_index(self.listbox).and_then(|i| presets.get(i)) else {
            return;
        };
        set_text(self.name_edit, preset.preset_name());
        set_text(self.query_edit, preset.query());
        drop(presets);
        self.apply_button_states();
    }

    /// 入力欄の内容で登録する。同名があれば**その位置のまま**中身だけ差し替える。
    ///
    /// 名前が空なら何もしない——「保存」は押せない状態にしてあるが、押せてしまう経路
    /// （キーボードの既定ボタン等）が生えても空名の登録が増えないよう、ここでも見る。
    fn save(&self) {
        let name = named_presets::normalize_name(&read_edit(self.name_edit));
        if name.is_empty() {
            return;
        }
        let preset = SavedFilterConfig {
            name: Some(name.clone()),
            query: Some(read_edit(self.query_edit)),
        };
        {
            let mut presets = self.presets.borrow_mut();
            named_presets::upsert(&mut presets, preset);
        }
        self.refresh(named_presets::find(&self.presets.borrow(), &name));
    }

    /// 名前欄の名前と一致する登録を消す。実在しない名前なら何もしない。
    fn delete(&self) {
        let name = named_presets::normalize_name(&read_edit(self.name_edit));
        let Some(index) = named_presets::find(&self.presets.borrow(), &name) else {
            return;
        };
        let remaining = {
            let mut presets = self.presets.borrow_mut();
            presets.remove(index);
            presets.len()
        };
        // 消した位置を選び直す（末尾を消したときは 1 つ手前）。
        let next = (remaining > 0).then(|| index.min(remaining - 1));
        self.refresh(next);
        self.load_selected_into_fields();
    }

    /// 選択行を `delta` だけ動かす（`-1` で上へ、`1` で下へ）。並び順がそのまま
    /// 呼び出し側のポップアップの並び順になる。
    fn move_by(&self, delta: isize) {
        let Some(index) = selected_index(self.listbox) else {
            return;
        };
        let target = index as isize + delta;
        let moved = {
            let mut presets = self.presets.borrow_mut();
            if target < 0 || target as usize >= presets.len() {
                None
            } else {
                presets.swap(index, target as usize);
                Some(target as usize)
            }
        };
        let Some(moved) = moved else {
            return;
        };
        self.refresh(Some(moved));
    }

    /// 一覧を組み直し、`select` の行を選び直してボタンの可否を合わせる。
    fn refresh(&self, select: Option<usize>) {
        populate(self.listbox, &self.presets.borrow());
        if let Some(index) = select {
            unsafe {
                let _ = SendMessageW(self.listbox, LB_SETCURSEL, Some(WPARAM(index)), None);
            }
        }
        self.apply_button_states();
    }

    /// 「保存」「削除」の可否を名前欄の内容から決める（判定は
    /// [`named_presets::button_states`]）。
    fn apply_button_states(&self) {
        let (can_save, can_delete) =
            named_presets::button_states(&self.presets.borrow(), &read_edit(self.name_edit));
        for (id, enabled) in [(ID_SF_BTN_SAVE, can_save), (ID_SF_BTN_DELETE, can_delete)] {
            if let Ok(ctrl) = unsafe { GetDlgItem(Some(self.container), id) } {
                let _ = unsafe { EnableWindow(ctrl, enabled) };
            }
        }
    }
}

/// 一覧を登録で組み直す。行は `名前 — 条件式`（呼び出し側のポップアップと同じ姿）。
fn populate(listbox: HWND, presets: &[SavedFilterConfig]) {
    unsafe {
        let _ = SendMessageW(listbox, LB_RESETCONTENT, None, None);
    }
    for preset in presets {
        debug_assert!(
            !preset.preset_name().is_empty(),
            "名前の無いプリセットが一覧に入っている（named_presets::sanitize を通していない）"
        );
        let line = format!("{} — {}", preset.preset_name(), preset.query());
        let wide: Vec<u16> = line.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = SendMessageW(
                listbox,
                LB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
        }
    }
}

/// 一覧の現在選択インデックス。
fn selected_index(listbox: HWND) -> Option<usize> {
    let index = unsafe { SendMessageW(listbox, LB_GETCURSEL, None, None).0 };
    (index >= 0).then_some(index as usize)
}

/// エディットのテキスト。**前後の空白は落とさない**——条件式の側も空白が区切りとして意味を
/// 持つ（`key:value` はトークンを空白区切り）ので、整形は解析器 1 か所に任せる。
fn read_edit(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf: Vec<u16> = vec![0u16; (len + 1) as usize];
        GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

fn set_text(hwnd: HWND, text: &str) {
    let _ = unsafe { SetWindowTextW(hwnd, &HSTRING::from(text)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **建てた一覧が本当に `LBN_SELCHANGE` を送る形になっていること（#1946）。**
    ///
    /// [`the_list_arm_only_runs_on_a_selection_change`] は `on_command` を直接呼ぶので、
    /// **一覧が通知を 1 つも出さない状態でも緑になる**。腕の側だけを測ってもそこは見えないので、
    /// **建てた実物のスタイルを読む**（panel_mark_presets.rs #1946 と同じ検証）。
    #[test]
    fn the_list_is_built_to_notify_on_selection() {
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;
        use windows::Win32::UI::WindowsAndMessaging::{GWL_STYLE, GetWindowLongPtrW, LBS_NOTIFY};

        let host = PanelHost::visible();
        create(host.container(), HFONT::default(), 96, &Config::default())
            .expect("保存可能フィルターのパネルを作れない");

        let style = unsafe { GetWindowLongPtrW(host.control(ID_SF_LISTBOX), GWL_STYLE) } as u32;
        assert!(
            style & LBS_NOTIFY as u32 != 0,
            "一覧に LBS_NOTIFY が立っていない。選択が変わっても LBN_SELCHANGE が飛ばないので、\
             `code == LBN_SELCHANGE` の腕は実入力から到達不能になる（style=0x{style:08X}）"
        );
    }

    /// **一覧の腕は選択変更でだけ走ること（#1946）。**
    ///
    /// 通知コードで絞らないと、一覧からフォーカスが出入りしただけ（`LBN_KILLFOCUS`）でも
    /// `load_selected_into_fields` が走り、編集中の欄が選択行の値へ戻る。
    #[test]
    fn the_list_arm_only_runs_on_a_selection_change() {
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;
        use windows::Win32::UI::WindowsAndMessaging::LBN_KILLFOCUS;

        let host = PanelHost::visible();
        let config = Config {
            saved_filters: Some(vec![
                SavedFilterConfig {
                    name: Some("一つめ".to_string()),
                    query: Some("*.rs".to_string()),
                },
                SavedFilterConfig {
                    name: Some("二つめ".to_string()),
                    query: Some("*.md".to_string()),
                },
            ]),
            ..Default::default()
        };
        let panel = create(host.container(), HFONT::default(), 96, &config)
            .expect("保存可能フィルターのパネルを作れない");

        let listbox = host.control(ID_SF_LISTBOX);
        let name_edit = host.control(ID_SF_NAME_EDIT);

        // 1 行目を選んで欄へ載せる。
        unsafe {
            let _ = SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(0)), None);
        }
        assert!(panel.on_command(host.container(), ID_SF_LISTBOX, LBN_SELCHANGE));
        assert_eq!(read_edit(name_edit), "一つめ");

        // 欄を手で書き換えてから、一覧のフォーカスが外れる通知だけを流す。
        set_text(name_edit, "編集中");
        assert!(
            panel.on_command(host.container(), ID_SF_LISTBOX, LBN_KILLFOCUS),
            "id が自分のものなら通知コードによらず処理済みを返すべき"
        );
        assert_eq!(
            read_edit(name_edit),
            "編集中",
            "LBN_KILLFOCUS で欄が選択行の値へ戻っている（#1946）"
        );

        // 選択変更なら従来どおり載せ直す（絞りすぎて機能が死んでいないこと）。
        unsafe {
            let _ = SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(1)), None);
        }
        assert!(panel.on_command(host.container(), ID_SF_LISTBOX, LBN_SELCHANGE));
        assert_eq!(read_edit(name_edit), "二つめ");
    }

    /// 空名は保存されない（named_presets の規約そのものを、パネル経由でも確かめる）。
    #[test]
    fn saving_without_a_name_does_nothing() {
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

        let host = PanelHost::visible();
        let panel = create(host.container(), HFONT::default(), 96, &Config::default())
            .expect("保存可能フィルターのパネルを作れない");
        let name_edit = host.control(ID_SF_NAME_EDIT);
        let query_edit = host.control(ID_SF_QUERY_EDIT);

        set_text(name_edit, "   ");
        set_text(query_edit, "*.rs");
        assert!(panel.on_command(host.container(), ID_SF_BTN_SAVE, 0));

        let mut config = Config::default();
        panel.write_to_config(&mut config);
        assert_eq!(config.saved_filters, None, "空名の登録が増えている");
    }

    /// 同名で保存すると**その位置のまま**中身だけ差し替わる（末尾へ移動しない）。
    #[test]
    fn saving_an_existing_name_keeps_its_position() {
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

        let host = PanelHost::visible();
        let config = Config {
            saved_filters: Some(vec![
                SavedFilterConfig {
                    name: Some("a".to_string()),
                    query: Some("1".to_string()),
                },
                SavedFilterConfig {
                    name: Some("b".to_string()),
                    query: Some("2".to_string()),
                },
            ]),
            ..Default::default()
        };
        let panel =
            create(host.container(), HFONT::default(), 96, &config).expect("パネルを作れない");
        let name_edit = host.control(ID_SF_NAME_EDIT);
        let query_edit = host.control(ID_SF_QUERY_EDIT);

        set_text(name_edit, "a");
        set_text(query_edit, "new-query");
        assert!(panel.on_command(host.container(), ID_SF_BTN_SAVE, 0));

        let mut out = Config::default();
        panel.write_to_config(&mut out);
        let presets = out.saved_filters.expect("登録が残っているべき");
        assert_eq!(presets.len(), 2);
        assert_eq!(presets[0].name.as_deref(), Some("a"));
        assert_eq!(presets[0].query.as_deref(), Some("new-query"));
        assert_eq!(presets[1].name.as_deref(), Some("b"));
    }

    /// 削除は名前欄の名前が実在するときだけ効く。
    #[test]
    fn deleting_removes_the_matching_entry() {
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

        let host = PanelHost::visible();
        let config = Config {
            saved_filters: Some(vec![SavedFilterConfig {
                name: Some("a".to_string()),
                query: Some("1".to_string()),
            }]),
            ..Default::default()
        };
        let panel =
            create(host.container(), HFONT::default(), 96, &config).expect("パネルを作れない");
        let name_edit = host.control(ID_SF_NAME_EDIT);

        set_text(name_edit, "a");
        assert!(panel.on_command(host.container(), ID_SF_BTN_DELETE, 0));

        let mut out = Config::default();
        panel.write_to_config(&mut out);
        assert_eq!(out.saved_filters, None, "削除後は登録 0 件で書かれるべき");
    }

    /// 並べ替えボタンで並び順が入れ替わる。
    #[test]
    fn moving_swaps_adjacent_entries() {
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

        let host = PanelHost::visible();
        let config = Config {
            saved_filters: Some(vec![
                SavedFilterConfig {
                    name: Some("a".to_string()),
                    query: Some("1".to_string()),
                },
                SavedFilterConfig {
                    name: Some("b".to_string()),
                    query: Some("2".to_string()),
                },
            ]),
            ..Default::default()
        };
        let panel =
            create(host.container(), HFONT::default(), 96, &config).expect("パネルを作れない");
        let listbox = host.control(ID_SF_LISTBOX);

        unsafe {
            let _ = SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(0)), None);
        }
        assert!(panel.on_command(host.container(), ID_SF_BTN_DOWN, 0));

        let mut out = Config::default();
        panel.write_to_config(&mut out);
        let presets = out.saved_filters.expect("登録が残っているべき");
        assert_eq!(presets[0].name.as_deref(), Some("b"));
        assert_eq!(presets[1].name.as_deref(), Some("a"));
    }

    /// `write_to_config` は空一覧で `None` を書く。
    #[test]
    fn write_to_config_writes_none_when_empty() {
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

        let host = PanelHost::visible();
        let panel = create(host.container(), HFONT::default(), 96, &Config::default())
            .expect("パネルを作れない");
        let mut out = Config {
            saved_filters: Some(vec![SavedFilterConfig {
                name: Some("stale".to_string()),
                query: None,
            }]),
            ..Default::default()
        };
        panel.write_to_config(&mut out);
        assert_eq!(out.saved_filters, None);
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
            ("settings-saved-filters-hint", HINT_H, "概要"),
            ("settings-saved-filters-syntax", SYNTAX_H, "書式の説明"),
        ];

        for locale in ["ja", "en"] {
            for (key, height, what) in labels {
                let text = ftl_message(locale, key);
                let needed = estimated_label_rows(&text, CONTENT_W);
                let reserved = reserved_label_rows(height);
                assert!(
                    needed <= reserved,
                    "{locale} の{what}が {needed} 行必要なのに {reserved} 行しか取っていない: {text}"
                );
            }
        }
    }

    /// レイアウトがパネルの中に収まっていること。
    ///
    /// 説明はいちばん下にあり、ボタン帯（`BUTTON_AREA_TOP`）へ食い込むと実機では
    /// **説明の末尾だけが静かに切れる**（#1384 と同じ壊れ方で、目視しないと気付けない）。
    #[test]
    fn the_panel_fits_above_the_button_row() {
        use crate::presentation::dialogs::settings_dialog::layout::{
            BUTTON_AREA_TOP, DIALOG_CLIENT_WIDTH, LEFT_PANE_WIDTH,
        };

        let bottom = SYNTAX_Y + SYNTAX_H;
        assert!(
            bottom <= BUTTON_AREA_TOP,
            "パネルの下端 {bottom} が OK / キャンセルの帯 {BUTTON_AREA_TOP} へ食い込んでいる"
        );
        assert_eq!(
            CONTENT_W,
            DIALOG_CLIENT_WIDTH - LEFT_PANE_WIDTH - MARGIN * 2,
            "使える幅は左ペインと余白から決まる"
        );
        for (id, x, _, width, _) in RECTS {
            assert!(
                x + width <= MARGIN + CONTENT_W,
                "id={id} が右へはみ出している"
            );
        }
    }

    /// 生成・再配置・フォント適用が同じ id の集合を見ていること。
    ///
    /// 別々に並べると、コントロールを足したときに片方だけ書き忘れても**コンパイルは通る**
    /// （実機で「DPI を変えるとその 1 つだけ動かない」形で出る）。
    #[test]
    fn every_control_is_listed_once_everywhere() {
        let mut from_rects: Vec<i32> = RECTS.iter().map(|r| r.0).collect();
        let mut all = ALL_IDS.to_vec();
        from_rects.sort_unstable();
        all.sort_unstable();
        assert_eq!(from_rects, all);
        let unique: std::collections::BTreeSet<i32> = all.iter().copied().collect();
        assert_eq!(unique.len(), ALL_IDS.len(), "id が重複している");
    }
}
