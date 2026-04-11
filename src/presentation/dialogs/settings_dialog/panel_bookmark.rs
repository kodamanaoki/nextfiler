use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, S_OK, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, GetDlgItem, HMENU, LB_ADDSTRING, LB_GETCURSEL, LB_RESETCONTENT, LB_SETCURSEL,
    SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos, WINDOW_EX_STYLE, WS_CHILD,
    WS_EX_CLIENTEDGE, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::w;

use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use super::layout::scale_to_dpi as s;

pub const ID_BM_LISTBOX: i32 = 700;
pub const ID_BM_BTN_ADD: i32 = 701;
pub const ID_BM_BTN_DELETE: i32 = 702;
pub const ID_BM_BTN_UP: i32 = 703;
pub const ID_BM_BTN_DOWN: i32 = 704;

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

/// 登録フォルダパネルのコントロールを生成する。リストボックスの HWND を返す。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    instance: HMODULE,
    manager: &RegisteredFolderManager,
) -> anyhow::Result<HWND> {
    let hwnd_listbox = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0),
            w!("LISTBOX"),
            w!(""),
            WS_CHILD
                | WS_VISIBLE
                | WS_VSCROLL
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(0x0100), // LBS_NOTIFY
            s(BM_LISTBOX_X, dpi),
            s(BM_LISTBOX_Y, dpi),
            s(BM_LISTBOX_W, dpi),
            s(BM_LISTBOX_H, dpi),
            Some(parent),
            Some(HMENU(ID_BM_LISTBOX as isize as *mut _)),
            Some(instance.into()),
            None,
        )
        .map_err(|e| {
            anyhow::anyhow!(crate::fl!(
                "error-failed-to-create",
                name = "listbox",
                message = e.to_string()
            ))
        })?
    };

    populate(hwnd_listbox, manager);

    macro_rules! create_btn {
        ($label:expr, $x:expr, $y:expr, $w:expr, $h:expr, $id:expr) => {{
            let wide: Vec<u16> = $label.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    windows::core::PCWSTR(wide.as_ptr()),
                    WS_CHILD | WS_VISIBLE,
                    s($x, dpi),
                    s($y, dpi),
                    s($w, dpi),
                    s($h, dpi),
                    Some(parent),
                    Some(HMENU($id as isize as *mut _)),
                    Some(instance.into()),
                    None,
                )
                .map_err(|e| {
                    anyhow::anyhow!(crate::fl!(
                        "error-failed-to-create",
                        name = "button",
                        message = e.to_string()
                    ))
                })?
            }
        }};
    }

    create_btn!(
        crate::fl!("settings-bookmarks-btn-add"),
        BM_BTN_ADD_X,
        BM_BTN_Y,
        BM_BTN_ADD_W,
        BM_BTN_H,
        ID_BM_BTN_ADD
    );
    create_btn!(
        crate::fl!("dialog-registered-folders-btn-delete"),
        BM_BTN_DELETE_X,
        BM_BTN_Y,
        BM_BTN_DELETE_W,
        BM_BTN_H,
        ID_BM_BTN_DELETE
    );
    create_btn!(
        crate::fl!("dialog-registered-folders-btn-up"),
        BM_BTN_UP_X,
        BM_BTN_Y,
        BM_BTN_UP_W,
        BM_BTN_H,
        ID_BM_BTN_UP
    );
    create_btn!(
        crate::fl!("dialog-registered-folders-btn-down"),
        BM_BTN_DOWN_X,
        BM_BTN_Y,
        BM_BTN_DOWN_W,
        BM_BTN_H,
        ID_BM_BTN_DOWN
    );

    DialogHelper::apply_font_to_controls(
        parent,
        &[
            ID_BM_LISTBOX,
            ID_BM_BTN_ADD,
            ID_BM_BTN_DELETE,
            ID_BM_BTN_UP,
            ID_BM_BTN_DOWN,
        ],
        h_font,
    );

    Ok(hwnd_listbox)
}

/// DPI 変更時にコントロールを再配置する
pub fn reposition(panel: HWND, hwnd_listbox: HWND, dpi: u32) {
    unsafe {
        let _ = SetWindowPos(
            hwnd_listbox,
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
            if let Ok(ctrl) = GetDlgItem(Some(panel), btn_id) {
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
    }
}

/// リストボックスの内容を登録フォルダで再構築する
pub fn populate(listbox: HWND, manager: &RegisteredFolderManager) {
    unsafe {
        let _ = SendMessageW(listbox, LB_RESETCONTENT, None, None);
    }
    for folder in manager.get() {
        let name = folder.label.unwrap_or(folder.path);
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

/// リストボックスの現在選択インデックスを返す
pub fn selected_index(hwnd_listbox: HWND) -> Option<usize> {
    let idx = unsafe { SendMessageW(hwnd_listbox, LB_GETCURSEL, None, None).0 };
    if idx < 0 { None } else { Some(idx as usize) }
}

/// 追加ボタン処理
pub fn handle_add(parent: HWND, hwnd_listbox: HWND, manager: &RegisteredFolderManager) {
    if let Some(path) = show_folder_browser(parent) {
        manager.add(path.clone());
        populate(hwnd_listbox, manager);
        let folders = manager.get();
        if let Some(idx) = folders.iter().position(|f| f.path == path) {
            unsafe {
                let _ = SendMessageW(hwnd_listbox, LB_SETCURSEL, Some(WPARAM(idx)), None);
            }
        }
    }
}

/// 削除ボタン処理
pub fn handle_delete(hwnd_listbox: HWND, manager: &RegisteredFolderManager) {
    if let Some(idx) = selected_index(hwnd_listbox) {
        let folders = manager.get();
        if let Some(folder) = folders.get(idx) {
            manager.remove(&folder.path.clone());
            populate(hwnd_listbox, manager);
            let new_count = manager.get().len();
            if new_count > 0 {
                let new_sel = if idx < new_count { idx } else { new_count - 1 };
                unsafe {
                    let _ = SendMessageW(hwnd_listbox, LB_SETCURSEL, Some(WPARAM(new_sel)), None);
                }
            }
        }
    }
}

/// 上移動ボタン処理
pub fn handle_move_up(hwnd_listbox: HWND, manager: &RegisteredFolderManager) {
    if let Some(idx) = selected_index(hwnd_listbox)
        && idx > 0
    {
        manager.move_up(idx);
        populate(hwnd_listbox, manager);
        unsafe {
            let _ = SendMessageW(hwnd_listbox, LB_SETCURSEL, Some(WPARAM(idx - 1)), None);
        }
    }
}

/// 下移動ボタン処理
pub fn handle_move_down(hwnd_listbox: HWND, manager: &RegisteredFolderManager) {
    if let Some(idx) = selected_index(hwnd_listbox)
        && idx + 1 < manager.get().len()
    {
        manager.move_down(idx);
        populate(hwnd_listbox, manager);
        unsafe {
            let _ = SendMessageW(hwnd_listbox, LB_SETCURSEL, Some(WPARAM(idx + 1)), None);
        }
    }
}

/// フォルダ選択ダイアログを表示してパスを返す
pub fn show_folder_browser(parent: HWND) -> Option<String> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
    };
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let should_uninit = hr == S_OK;
        let result = (|| -> Option<String> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let _ = dialog.SetOptions(FOS_PICKFOLDERS);
            match dialog.Show(Some(parent)) {
                Ok(()) => {
                    let item = dialog.GetResult().ok()?;
                    let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
                    let mut len = 0;
                    while *pwstr.0.add(len) != 0 {
                        len += 1;
                    }
                    let slice = std::slice::from_raw_parts(pwstr.0, len);
                    let result = String::from_utf16_lossy(slice).to_string();
                    CoTaskMemFree(Some(pwstr.0 as *const _));
                    Some(result)
                }
                Err(_) => None,
            }
        })();
        if should_uninit {
            CoUninitialize();
        }
        result
    }
}
