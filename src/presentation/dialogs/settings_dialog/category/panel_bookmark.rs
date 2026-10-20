use std::cell::Cell;
use std::sync::Arc;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{EDITBALLOONTIP, EM_SHOWBALLOONTIP, TTI_WARNING};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, GetDlgItem, LB_ADDSTRING, LB_DELETESTRING, LB_GETCURSEL, LB_INSERTSTRING,
    LB_RESETCONTENT, LB_SETCURSEL, LBN_SELCHANGE, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW,
    SetWindowPos, SetWindowTextW, WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_EX_CLIENTEDGE, WS_VISIBLE,
    WS_VSCROLL,
};
use windows::core::HSTRING;

use crate::application::registered_folder_manager::{AliasRejection, RegisteredFolderManager};
use crate::domain::config::{AppConfig as Config, RegisteredFolder};
use crate::presentation::dialogs::control_builder::{
    ControlBuilder, GroupMember, LIST_BOX_SELECTABLE,
};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::settings_dialog::category::executable_prefix::read_edit;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

pub const ID_BM_LISTBOX: i32 = 700;
pub const ID_BM_BTN_ADD: i32 = 701;
pub const ID_BM_BTN_DELETE: i32 = 702;
pub const ID_BM_BTN_UP: i32 = 703;
pub const ID_BM_BTN_DOWN: i32 = 704;
pub const ID_BM_CASCADE: i32 = 705;
pub const ID_BM_ALIAS_LABEL: i32 = 706;
pub const ID_BM_ALIAS_EDIT: i32 = 707;
pub const ID_BM_SHOW_FOLDER_BAR: i32 = 708;

/// EDIT の通知コード（winuser.h。`windows` crate は出していない）。
const EN_CHANGE: u32 = 0x0300;
const EN_KILLFOCUS: u32 = 0x0200;

// `windows` crate はボタンのスタイル・メッセージ定数を出していないので、他のパネルと同じく
// ここで定義する（値は winuser.h）。
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_GETCHECK: u32 = 0x00F0;
const BM_SETCHECK: u32 = 0x00F1;
const BN_CLICKED: u32 = 0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// 階層メニューで展開するフォルダーを一覧で見分けるための表示ラベル末尾（#1359）。
const CASCADE_MARK: &str = " ▸";

const BM_LISTBOX_X: i32 = 16;
const BM_LISTBOX_Y: i32 = 16;
// DIALOG_CLIENT_WIDTH(700) - LEFT_PANE_WIDTH(180) - 32 = 488
const BM_LISTBOX_W: i32 = 488;
const BM_LISTBOX_H: i32 = 250;
const BM_BTN_Y: i32 = BM_LISTBOX_Y + BM_LISTBOX_H + 12; // 278
const BM_BTN_H: i32 = 30;
const BM_BTN_ADD_X: i32 = 16;
const BM_BTN_ADD_W: i32 = 96;
const BM_BTN_DELETE_X: i32 = BM_BTN_ADD_X + BM_BTN_ADD_W + 8; // 120
const BM_BTN_DELETE_W: i32 = 96;
const BM_BTN_UP_X: i32 = BM_BTN_DELETE_X + BM_BTN_DELETE_W + 8; // 224
const BM_BTN_UP_W: i32 = 40;
const BM_BTN_DOWN_X: i32 = BM_BTN_UP_X + BM_BTN_UP_W + 8; // 272
const BM_BTN_DOWN_W: i32 = 40;
const BM_CASCADE_Y: i32 = BM_BTN_Y + BM_BTN_H + 10;
const BM_CASCADE_W: i32 = 320;
const BM_CASCADE_H: i32 = 24;
const BM_ALIAS_Y: i32 = BM_CASCADE_Y + BM_CASCADE_H + 8;
const BM_ALIAS_H: i32 = 24;
const BM_ALIAS_LABEL_W: i32 = 96;
const BM_ALIAS_EDIT_X: i32 = BM_BTN_ADD_X + BM_ALIAS_LABEL_W + 8;
const BM_ALIAS_EDIT_W: i32 = 200;
/// フォルダーバー（#1431）の表示。表示パネル（`panel_display`）は満杯なので、登録フォルダーの
/// 置き場であるこのパネルに置く。
const BM_FOLDER_BAR_Y: i32 = BM_ALIAS_Y + BM_ALIAS_H + 16;
const BM_FOLDER_BAR_W: i32 = 320;
const BM_FOLDER_BAR_H: i32 = 24;

const ALL_IDS: [i32; 9] = [
    ID_BM_LISTBOX,
    ID_BM_BTN_ADD,
    ID_BM_BTN_DELETE,
    ID_BM_BTN_UP,
    ID_BM_BTN_DOWN,
    ID_BM_CASCADE,
    ID_BM_ALIAS_LABEL,
    ID_BM_ALIAS_EDIT,
    ID_BM_SHOW_FOLDER_BAR,
];

/// 登録フォルダー（ブックマーク）カテゴリのパネル。
///
/// 他パネルと異なり値の保持源は `config` ではなく `RegisteredFolderManager`。
/// 追加/削除/並べ替えは即座に manager を更新し、OK 時に
/// `config.registered_folders = manager.to_vec()` として書き出す。
pub struct BookmarkPanel {
    container: HWND,
    listbox: HWND,
    cascade_check: HWND,
    alias_edit: HWND,
    /// フォルダーバー（#1431）を表示するか。こちらだけは保持源が `config`（`window.show_folder_bar`）。
    folder_bar_check: HWND,
    /// エイリアス欄が今どの行を映しているか（#1461）。反映先は**この行**で、リストの
    /// 現在選択ではない——別の行をクリックしたとき、エディットのフォーカス喪失と
    /// リストの選択変更のどちらが先に届くかに依らないようにする。
    alias_row: Cell<Option<usize>>,
    /// エイリアス欄をプログラムで書き換えている最中か。その `EN_CHANGE` では検証しない。
    /// いまは同期の `EN_CHANGE` が `dialogs/handler.rs` の `try_borrow_mut` で捨てられて
    /// パネルまで届かないが、その経路に依らず「書き戻しを打鍵と見なさない」ことを
    /// ここで持つ。
    writing_alias: Cell<bool>,
    manager: Arc<RegisteredFolderManager>,
}

/// 登録フォルダーパネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
    manager: Arc<RegisteredFolderManager>,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let listbox = ControlBuilder::new(parent, dpi)
        .class(windows::core::w!("LISTBOX"))
        .ex_style(windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(
            WS_EX_CLIENTEDGE.0,
        ))
        .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | LIST_BOX_SELECTABLE)
        .rect(BM_LISTBOX_X, BM_LISTBOX_Y, BM_LISTBOX_W, BM_LISTBOX_H)
        .id(ID_BM_LISTBOX)
        .build()?;

    populate(listbox, &manager);

    ControlBuilder::new(parent, dpi)
        .class(windows::core::w!("BUTTON"))
        .text(&crate::fl!("settings-bookmarks-btn-add"))
        .rect(BM_BTN_ADD_X, BM_BTN_Y, BM_BTN_ADD_W, BM_BTN_H)
        .id(ID_BM_BTN_ADD)
        .build()?;
    // 以降は同じ帯の 2 個目以降。矢印キーで隣のボタンへ移れる Win32 の作法を残す（#1697）。
    ControlBuilder::new(parent, dpi)
        .class(windows::core::w!("BUTTON"))
        .text(&crate::fl!("dialog-registered-folders-btn-delete"))
        .group_member(GroupMember::Button)
        .rect(BM_BTN_DELETE_X, BM_BTN_Y, BM_BTN_DELETE_W, BM_BTN_H)
        .id(ID_BM_BTN_DELETE)
        .build()?;
    ControlBuilder::new(parent, dpi)
        .class(windows::core::w!("BUTTON"))
        .text(&crate::fl!("dialog-registered-folders-btn-up"))
        .group_member(GroupMember::Button)
        .rect(BM_BTN_UP_X, BM_BTN_Y, BM_BTN_UP_W, BM_BTN_H)
        .id(ID_BM_BTN_UP)
        .build()?;
    ControlBuilder::new(parent, dpi)
        .class(windows::core::w!("BUTTON"))
        .text(&crate::fl!("dialog-registered-folders-btn-down"))
        .group_member(GroupMember::Button)
        .rect(BM_BTN_DOWN_X, BM_BTN_Y, BM_BTN_DOWN_W, BM_BTN_H)
        .id(ID_BM_BTN_DOWN)
        .build()?;
    let cascade_check = ControlBuilder::new(parent, dpi)
        .class(windows::core::w!("BUTTON"))
        .text(&crate::fl!("settings-bookmarks-cascade"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(BM_BTN_ADD_X, BM_CASCADE_Y, BM_CASCADE_W, BM_CASCADE_H)
        .id(ID_BM_CASCADE)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-bookmarks-alias"))
        .rect(BM_BTN_ADD_X, BM_ALIAS_Y + 4, BM_ALIAS_LABEL_W, BM_ALIAS_H)
        .id(ID_BM_ALIAS_LABEL)
        .build()?;
    let alias_edit = ControlBuilder::new(parent, dpi)
        .class(windows::core::w!("EDIT"))
        .style(WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
        .rect(BM_ALIAS_EDIT_X, BM_ALIAS_Y, BM_ALIAS_EDIT_W, BM_ALIAS_H)
        .id(ID_BM_ALIAS_EDIT)
        .build()?;
    let folder_bar_check = ControlBuilder::new(parent, dpi)
        .class(windows::core::w!("BUTTON"))
        .text(&crate::fl!("settings-bookmark-show-folder-bar"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(
            BM_BTN_ADD_X,
            BM_FOLDER_BAR_Y,
            BM_FOLDER_BAR_W,
            BM_FOLDER_BAR_H,
        )
        .id(ID_BM_SHOW_FOLDER_BAR)
        .build()?;
    unsafe {
        SendMessageW(
            folder_bar_check,
            BM_SETCHECK,
            Some(WPARAM(if config.window.show_folder_bar {
                BST_CHECKED
            } else {
                BST_UNCHECKED
            })),
            Some(LPARAM(0)),
        );
    }

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    let panel = BookmarkPanel {
        container: parent,
        listbox,
        cascade_check,
        alias_edit,
        folder_bar_check,
        alias_row: Cell::new(None),
        writing_alias: Cell::new(false),
        manager,
    };
    panel.sync_selection();
    Ok(Box::new(panel))
}

impl BookmarkPanel {
    /// 選択行に合わせてチェックとエイリアス欄を揃える。選択・追加・削除・上下移動のあとは
    /// 必ずここへ集約して呼ぶ（#1359 / #1461）。
    fn sync_selection(&self) {
        sync_cascade_check(self.listbox, self.cascade_check, &self.manager);
        let row = selected_index(self.listbox).filter(|&i| i < self.manager.get().len());
        self.alias_row.set(row);
        self.show_stored_alias();
        unsafe {
            let _ = EnableWindow(self.alias_edit, row.is_some());
            if let Ok(label) = GetDlgItem(Some(self.container), ID_BM_ALIAS_LABEL) {
                let _ = EnableWindow(label, row.is_some());
            }
        }
    }

    /// エイリアス欄へ、映している行に保存されている値を書く（無ければ空）。
    fn show_stored_alias(&self) {
        let stored = self
            .alias_row
            .get()
            .and_then(|i| self.manager.get().get(i).and_then(|f| f.alias.clone()))
            .unwrap_or_default();
        if read_edit(self.alias_edit) != stored {
            self.writing_alias.set(true);
            unsafe {
                let _ = SetWindowTextW(self.alias_edit, &HSTRING::from(stored.as_str()));
            }
            self.writing_alias.set(false);
        }
    }

    /// 打鍵ごとに（`EN_CHANGE`）、欄の綴りを**検証だけ**する。使えない綴り・重複はバルーンで
    /// 知らせる。保存はしない——打ちかけの綴り（`my docs` を打つ途中の `my`）が残らないように。
    fn validate_alias(&self) {
        if self.writing_alias.get() {
            return;
        }
        let Some(row) = self.alias_row.get() else {
            return;
        };
        if let Err(rejection) = self
            .manager
            .check_alias(row, Some(read_edit(self.alias_edit)))
        {
            show_alias_balloon(self.alias_edit, rejection);
        }
    }

    /// 欄の綴りを映している行へ保存する（フォーカスを外したとき・OK のとき）。
    ///
    /// 受け付けない綴りは保存せず、欄を保存値へ戻す（画面に残るのは常に保存された値。理由は
    /// 打鍵中のバルーンで知らせ済み）。一覧の行（` /alias`）は表示が変わるときだけ書き換え、
    /// 選択は動かさない——フォーカス喪失は別の行のクリックの途中で届く。
    fn commit_alias(&self) {
        let Some(row) = self.alias_row.get() else {
            return;
        };
        let before = self.manager.get().get(row).map(list_label);
        if self
            .manager
            .set_alias(row, Some(read_edit(self.alias_edit)))
            .is_ok()
            && let Some(after) = self.manager.get().get(row).map(list_label)
            && before.as_ref() != Some(&after)
        {
            replace_row(self.listbox, row, &after);
        }
        self.show_stored_alias();
    }
}

impl SettingsPanel for BookmarkPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // Enter で OK した場合は欄からフォーカスが外れないので、ここで打った綴りを保存する。
        self.commit_alias();
        config.registered_folders = Some(self.manager.to_vec());
        // 初期値はディスク上の config。表示メニューの切替（`IDM_VIEW_FOLDER_BAR`）がその場で
        // config を保存するので、ここで無条件に書いても窓の今の表示状態を古い値へ戻さない。
        config.window.show_folder_bar = unsafe {
            SendMessageW(self.folder_bar_check, BM_GETCHECK, None, None).0 as usize == BST_CHECKED
        };
    }

    fn reposition(&self, dpi: u32) {
        unsafe {
            let _ = SetWindowPos(
                self.listbox,
                None,
                s(BM_LISTBOX_X, dpi),
                s(BM_LISTBOX_Y, dpi),
                s(BM_LISTBOX_W, dpi),
                s(BM_LISTBOX_H, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            for (btn_id, x, w) in [
                (ID_BM_BTN_ADD, BM_BTN_ADD_X, BM_BTN_ADD_W),
                (ID_BM_BTN_DELETE, BM_BTN_DELETE_X, BM_BTN_DELETE_W),
                (ID_BM_BTN_UP, BM_BTN_UP_X, BM_BTN_UP_W),
                (ID_BM_BTN_DOWN, BM_BTN_DOWN_X, BM_BTN_DOWN_W),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), btn_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        s(x, dpi),
                        s(BM_BTN_Y, dpi),
                        s(w, dpi),
                        s(BM_BTN_H, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            let _ = SetWindowPos(
                self.cascade_check,
                None,
                s(BM_BTN_ADD_X, dpi),
                s(BM_CASCADE_Y, dpi),
                s(BM_CASCADE_W, dpi),
                s(BM_CASCADE_H, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            if let Ok(label) = GetDlgItem(Some(self.container), ID_BM_ALIAS_LABEL) {
                let _ = SetWindowPos(
                    label,
                    None,
                    s(BM_BTN_ADD_X, dpi),
                    s(BM_ALIAS_Y + 4, dpi),
                    s(BM_ALIAS_LABEL_W, dpi),
                    s(BM_ALIAS_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let _ = SetWindowPos(
                self.alias_edit,
                None,
                s(BM_ALIAS_EDIT_X, dpi),
                s(BM_ALIAS_Y, dpi),
                s(BM_ALIAS_EDIT_W, dpi),
                s(BM_ALIAS_H, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = SetWindowPos(
                self.folder_bar_check,
                None,
                s(BM_BTN_ADD_X, dpi),
                s(BM_FOLDER_BAR_Y, dpi),
                s(BM_FOLDER_BAR_W, dpi),
                s(BM_FOLDER_BAR_H, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }

    fn forwards_commands(&self) -> bool {
        true
    }

    fn on_command(&self, window: HWND, id: i32, code: u32) -> bool {
        let (listbox, check, manager) = (self.listbox, self.cascade_check, &self.manager);
        match id {
            ID_BM_LISTBOX => {
                if code == LBN_SELCHANGE {
                    self.sync_selection();
                }
                true
            }
            ID_BM_BTN_ADD => {
                handle_add(window, listbox, manager);
                self.sync_selection();
                true
            }
            ID_BM_BTN_DELETE => {
                handle_delete(listbox, manager);
                self.sync_selection();
                true
            }
            ID_BM_BTN_UP => {
                handle_move_up(listbox, manager);
                self.sync_selection();
                true
            }
            ID_BM_BTN_DOWN => {
                handle_move_down(listbox, manager);
                self.sync_selection();
                true
            }
            ID_BM_CASCADE => {
                if code == BN_CLICKED {
                    handle_cascade_toggle(listbox, check, manager);
                }
                true
            }
            ID_BM_ALIAS_EDIT => {
                match code {
                    EN_CHANGE => self.validate_alias(),
                    EN_KILLFOCUS => self.commit_alias(),
                    _ => {}
                }
                true
            }
            _ => false,
        }
    }
}

/// リストボックスの内容を登録フォルダーで再構築する
fn populate(listbox: HWND, manager: &RegisteredFolderManager) {
    unsafe {
        let _ = SendMessageW(listbox, LB_RESETCONTENT, None, None);
    }
    for folder in manager.get() {
        let wide: Vec<u16> = list_label(&folder)
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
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

/// 一覧の 1 行の表示。ラベル（無ければパス）に、エイリアス（` /alias`、#1461）と
/// 展開の印（#1359）を添える。
fn list_label(folder: &RegisteredFolder) -> String {
    let mut name = folder.label.clone().unwrap_or_else(|| folder.path.clone());
    if let Some(alias) = &folder.alias {
        name.push_str("  /");
        name.push_str(alias);
    }
    if folder.cascade {
        name.push_str(CASCADE_MARK);
    }
    name
}

/// `row` 行の文字列だけを差し替え、**その時点の**選択を保つ（全体を作り直すとスクロール位置まで
/// 戻る。別の行をクリックした途中に呼ばれうるので、`row` を選び直してもいけない）。
fn replace_row(listbox: HWND, row: usize, text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let selected = selected_index(listbox);
    unsafe {
        let _ = SendMessageW(listbox, LB_DELETESTRING, Some(WPARAM(row)), None);
        let _ = SendMessageW(
            listbox,
            LB_INSERTSTRING,
            Some(WPARAM(row)),
            Some(LPARAM(wide.as_ptr() as isize)),
        );
        if let Some(sel) = selected {
            let _ = SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(sel)), None);
        }
    }
}

/// エイリアス欄に、受け付けなかった理由をバルーンで出す。フォーカスを動かさない
/// （打鍵中に出るので、そのまま打ち直せる）。
fn show_alias_balloon(edit: HWND, rejection: AliasRejection) {
    let title = HSTRING::from(crate::fl!("settings-bookmarks-alias-title"));
    let text = HSTRING::from(match rejection {
        AliasRejection::Invalid => crate::fl!("settings-bookmarks-alias-invalid"),
        AliasRejection::Duplicate => crate::fl!("settings-bookmarks-alias-duplicate"),
    });
    let tip = EDITBALLOONTIP {
        cbStruct: std::mem::size_of::<EDITBALLOONTIP>() as u32,
        pszTitle: windows::core::PCWSTR(title.as_ptr()),
        pszText: windows::core::PCWSTR(text.as_ptr()),
        ttiIcon: TTI_WARNING,
    };
    // SAFETY: `tip` と文字列は送信が戻るまで生きている（同期送信）。
    unsafe {
        let _ = SendMessageW(
            edit,
            EM_SHOWBALLOONTIP,
            None,
            Some(LPARAM(&tip as *const EDITBALLOONTIP as isize)),
        );
    }
}

/// 「階層メニューで展開」チェックを選択行の `cascade` に合わせる。未選択（または範囲外）なら
/// 外して無効化する。選択・追加・削除・上下移動のあとは必ずここへ集約して呼ぶ（#1359）。
fn sync_cascade_check(listbox: HWND, check: HWND, manager: &RegisteredFolderManager) {
    let selected =
        selected_index(listbox).and_then(|idx| manager.get().get(idx).map(|f| f.cascade));
    unsafe {
        let state = if selected == Some(true) {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(check, BM_SETCHECK, Some(WPARAM(state)), Some(LPARAM(0)));
        let _ = EnableWindow(check, selected.is_some());
    }
}

/// チェックボックスの操作を選択行の `cascade` へ反映し、ラベルの印を更新する。
fn handle_cascade_toggle(listbox: HWND, check: HWND, manager: &RegisteredFolderManager) {
    let Some(idx) = selected_index(listbox) else {
        sync_cascade_check(listbox, check, manager);
        return;
    };
    // `BS_AUTOCHECKBOX` は通知を送る前に自分で反転済みなので、いまの状態がそのまま新しい値。
    let checked =
        unsafe { SendMessageW(check, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize }
            == BST_CHECKED;
    if manager.set_cascade(idx, checked) {
        populate(listbox, manager);
        unsafe {
            let _ = SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(idx)), None);
        }
    }
    sync_cascade_check(listbox, check, manager);
}

/// リストボックスの現在選択インデックスを返す
fn selected_index(listbox: HWND) -> Option<usize> {
    let idx = unsafe { SendMessageW(listbox, LB_GETCURSEL, None, None).0 };
    if idx < 0 { None } else { Some(idx as usize) }
}

/// 追加ボタン処理
fn handle_add(parent: HWND, listbox: HWND, manager: &RegisteredFolderManager) {
    if let Some(path) = DialogHelper::browse_for_folder(parent) {
        manager.add(path.clone());
        populate(listbox, manager);
        let folders = manager.get();
        if let Some(idx) = folders.iter().position(|f| f.path == path) {
            unsafe {
                let _ = SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(idx)), None);
            }
        }
    }
}

/// 削除ボタン処理
fn handle_delete(listbox: HWND, manager: &RegisteredFolderManager) {
    if let Some(idx) = selected_index(listbox) {
        let folders = manager.get();
        if let Some(folder) = folders.get(idx) {
            manager.remove(&folder.path.clone());
            populate(listbox, manager);
            let new_count = manager.get().len();
            if new_count > 0 {
                let new_sel = if idx < new_count { idx } else { new_count - 1 };
                unsafe {
                    let _ = SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(new_sel)), None);
                }
            }
        }
    }
}

/// 上移動ボタン処理
fn handle_move_up(listbox: HWND, manager: &RegisteredFolderManager) {
    if let Some(idx) = selected_index(listbox)
        && idx > 0
    {
        manager.move_up(idx);
        populate(listbox, manager);
        unsafe {
            let _ = SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(idx - 1)), None);
        }
    }
}

/// 下移動ボタン処理
fn handle_move_down(listbox: HWND, manager: &RegisteredFolderManager) {
    if let Some(idx) = selected_index(listbox)
        && idx + 1 < manager.get().len()
    {
        manager.move_down(idx);
        populate(listbox, manager);
        unsafe {
            let _ = SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(idx + 1)), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 足したフォルダーバーの行（#1431）がパネル領域の下端余白より上に収まる。
    #[test]
    fn the_folder_bar_row_fits_inside_the_panel() {
        use crate::presentation::dialogs::settings_dialog::layout::BUTTON_AREA_TOP;
        const { assert!(BM_FOLDER_BAR_Y >= BM_ALIAS_Y + BM_ALIAS_H) };
        const { assert!(BM_FOLDER_BAR_Y + BM_FOLDER_BAR_H <= BUTTON_AREA_TOP - 12) };
    }

    #[test]
    fn list_label_shows_alias_before_the_cascade_mark() {
        let mut folder = RegisteredFolder::new("C:/work".to_string());
        assert_eq!(list_label(&folder), "C:/work");
        folder.alias = Some("w".to_string());
        assert_eq!(list_label(&folder), "C:/work  /w");
        folder.label = Some("Work".to_string());
        folder.cascade = true;
        assert_eq!(list_label(&folder), format!("Work  /w{CASCADE_MARK}"));
    }
}
