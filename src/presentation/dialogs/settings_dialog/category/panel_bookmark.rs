use std::sync::Arc;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetDlgItem, LB_ADDSTRING, LB_GETCURSEL, LB_RESETCONTENT, LB_SETCURSEL, LBN_SELCHANGE,
    SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos, WINDOW_STYLE, WS_CHILD,
    WS_EX_CLIENTEDGE, WS_VISIBLE, WS_VSCROLL,
};

use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::{
    ControlBuilder, GroupMember, LIST_BOX_SELECTABLE,
};
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

pub const ID_BM_LISTBOX: i32 = 700;
pub const ID_BM_BTN_ADD: i32 = 701;
pub const ID_BM_BTN_DELETE: i32 = 702;
pub const ID_BM_BTN_UP: i32 = 703;
pub const ID_BM_BTN_DOWN: i32 = 704;
pub const ID_BM_CASCADE: i32 = 705;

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

const ALL_IDS: [i32; 6] = [
    ID_BM_LISTBOX,
    ID_BM_BTN_ADD,
    ID_BM_BTN_DELETE,
    ID_BM_BTN_UP,
    ID_BM_BTN_DOWN,
    ID_BM_CASCADE,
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
    manager: Arc<RegisteredFolderManager>,
}

/// 登録フォルダーパネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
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

    sync_cascade_check(listbox, cascade_check, &manager);

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(BookmarkPanel {
        container: parent,
        listbox,
        cascade_check,
        manager,
    }))
}

impl SettingsPanel for BookmarkPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        config.registered_folders = Some(self.manager.to_vec());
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
                    sync_cascade_check(listbox, check, manager);
                }
                true
            }
            ID_BM_BTN_ADD => {
                handle_add(window, listbox, manager);
                sync_cascade_check(listbox, check, manager);
                true
            }
            ID_BM_BTN_DELETE => {
                handle_delete(listbox, manager);
                sync_cascade_check(listbox, check, manager);
                true
            }
            ID_BM_BTN_UP => {
                handle_move_up(listbox, manager);
                sync_cascade_check(listbox, check, manager);
                true
            }
            ID_BM_BTN_DOWN => {
                handle_move_down(listbox, manager);
                sync_cascade_check(listbox, check, manager);
                true
            }
            ID_BM_CASCADE => {
                if code == BN_CLICKED {
                    handle_cascade_toggle(listbox, check, manager);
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
        let mut name = folder.label.unwrap_or(folder.path);
        if folder.cascade {
            name.push_str(CASCADE_MARK);
        }
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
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
