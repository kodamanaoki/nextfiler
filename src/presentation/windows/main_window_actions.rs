use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::menu;
use crate::presentation::keyboard::constants::KEY_R;
use crate::presentation::windows::main_window_initializer::{ID_LISTVIEW, ID_LISTVIEW_2};
use crate::presentation::windows::window_state::WindowState;
use std::path::PathBuf;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Controls::{
    HTREEITEM, LVN_KEYDOWN, NM_CLICK, NM_DBLCLK, NM_RETURN, NMHDR, NMITEMACTIVATE, NMLVKEYDOWN,
    NMTREEVIEWW, TVE_EXPAND, TVGN_CHILD, TVM_GETNEXTITEM, TVN_ITEMEXPANDEDW, TVN_ITEMEXPANDINGW,
    TVN_SELCHANGEDW,
};

use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_BACK, VK_CONTROL, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, MENU_ITEM_FLAGS, MF_GRAYED,
    MF_SEPARATOR, MF_STRING, SW_SHOWNORMAL, SendMessageW, TPM_LEFTALIGN, TPM_NONOTIFY,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TPM_TOPALIGN, TRACK_POPUP_MENU_FLAGS, TrackPopupMenu,
    WM_COMMAND,
};
use windows::core::w;

pub struct MainWindowActions;

impl MainWindowActions {
    pub unsafe fn handle_wm_context_menu(
        state: &mut WindowState,
        window: HWND,
        wparam: WPARAM,
    ) -> LRESULT {
        unsafe {
            let hwnd_target = HWND(wparam.0 as *mut _);

            // リストビューのペインを特定
            let mut active_pane_idx = None;
            for (i, pane) in state.panes.iter().enumerate() {
                if let Some(lv) = &pane.list_view {
                    if lv.get_handle() == hwnd_target {
                        active_pane_idx = Some(i);
                        break;
                    }
                }
            }

            if let Some(idx) = active_pane_idx {
                state.active_pane_index = idx;
                state.update_ui_state();

                let mut point = POINT::default();
                let _ = GetCursorPos(&mut point);

                // 選択状態を確認
                let mut has_selection = false;
                if let Some(lv) = &state.panes[idx].list_view {
                    if let Some(index) = lv.get_selected_item_index() {
                        if index >= 0 {
                            has_selection = true;
                        }
                    }
                }

                // ポップアップメニューを作成
                if let Ok(h_menu) = CreatePopupMenu() {
                    if has_selection {
                        // 選択あり: ファイル操作メニュー
                        let _ = AppendMenuW(
                            h_menu,
                            MENU_ITEM_FLAGS(MF_STRING.0),
                            menu::IDM_FILE_OPEN,
                            w!("開く(&O)"),
                        );
                        let _ = AppendMenuW(h_menu, MENU_ITEM_FLAGS(MF_SEPARATOR.0), 0, None);
                        let _ = AppendMenuW(
                            h_menu,
                            MENU_ITEM_FLAGS(MF_STRING.0),
                            menu::IDM_EDIT_COPY,
                            w!("コピー(&C)"),
                        );
                        let _ = AppendMenuW(
                            h_menu,
                            MENU_ITEM_FLAGS(MF_STRING.0),
                            menu::IDM_EDIT_CUT,
                            w!("移動(&M)"),
                        );
                        let _ = AppendMenuW(h_menu, MENU_ITEM_FLAGS(MF_SEPARATOR.0), 0, None);
                        let _ = AppendMenuW(
                            h_menu,
                            MENU_ITEM_FLAGS(MF_STRING.0),
                            menu::IDM_EDIT_DELETE,
                            w!("削除(&D)"),
                        );
                        let _ = AppendMenuW(
                            h_menu,
                            MENU_ITEM_FLAGS(MF_STRING.0),
                            menu::IDM_EDIT_RENAME,
                            w!("名前変更(&R)"),
                        );
                        let _ = AppendMenuW(h_menu, MENU_ITEM_FLAGS(MF_SEPARATOR.0), 0, None);
                        let _ = AppendMenuW(
                            h_menu,
                            MENU_ITEM_FLAGS(MF_STRING.0),
                            menu::IDM_FILE_PROPERTIES,
                            w!("属性の変更(&A)"),
                        );
                    } else {
                        // 選択なし: 新規作成・更新メニュー
                        let _ = AppendMenuW(
                            h_menu,
                            MENU_ITEM_FLAGS(MF_STRING.0),
                            menu::IDM_DIR_NEW,
                            w!("新規作成(&N)"),
                        );
                        let _ = AppendMenuW(h_menu, MENU_ITEM_FLAGS(MF_SEPARATOR.0), 0, None);
                        let _ = AppendMenuW(
                            h_menu,
                            MENU_ITEM_FLAGS(MF_STRING.0),
                            menu::IDM_VIEW_REFRESH,
                            w!("最新の情報に更新(&E)"),
                        );
                        let _ = AppendMenuW(h_menu, MENU_ITEM_FLAGS(MF_SEPARATOR.0), 0, None);
                        let _ = AppendMenuW(
                            h_menu,
                            MENU_ITEM_FLAGS(MF_STRING.0 | MF_GRAYED.0),
                            0,
                            w!("属性の変更(&A)"),
                        );
                    }

                    // メニューを表示
                    let cmd = TrackPopupMenu(
                        h_menu,
                        TRACK_POPUP_MENU_FLAGS(
                            (TPM_LEFTALIGN
                                | TPM_TOPALIGN
                                | TPM_RETURNCMD
                                | TPM_NONOTIFY
                                | TPM_RIGHTBUTTON)
                                .0,
                        ),
                        point.x,
                        point.y,
                        Some(0),
                        hwnd_target,
                        None,
                    );

                    let _ = DestroyMenu(h_menu);

                    // コマンドを実行
                    if cmd.0 != 0 {
                        SendMessageW(
                            window,
                            WM_COMMAND,
                            Some(WPARAM(cmd.0 as usize)),
                            Some(LPARAM(0)),
                        );
                    }
                }
            }
        }
        LRESULT(0)
    }

    pub unsafe fn handle_wm_notify(
        state: &mut WindowState,
        window: HWND,
        lparam: LPARAM,
    ) -> LRESULT {
        let nmhdr = lparam.0 as *const NMHDR;
        if !nmhdr.is_null() {
            let code = unsafe { (*nmhdr).code };
            if code == LVN_KEYDOWN {
                let key_info = lparam.0 as *const NMLVKEYDOWN;
                if !key_info.is_null() {
                    let vkey = unsafe { (*key_info).wVKey };
                    if vkey == KEY_R {
                        // 'R' key
                        // Trigger Rename
                        unsafe {
                            SendMessageW(
                                window,
                                WM_COMMAND,
                                Some(WPARAM(menu::IDM_EDIT_RENAME)),
                                Some(LPARAM(0)),
                            );
                        }
                    } else if vkey == VK_BACK.0 {
                        // Backspace - Go up
                        let active_idx = state.active_pane_index;
                        let current_path =
                            state.panes[active_idx].navigator.get_current_path().clone();
                        // 遷移前のフォルダ名を取得（フォーカス復帰用）
                        let target_name = current_path.file_name();

                        if state.panes[active_idx].navigator.go_up().is_ok() {
                            let _ = state.refresh_active_pane(target_name.as_deref());
                        }
                    }
                }
            } else if code == NM_DBLCLK || code == NM_RETURN {
                let id_from = unsafe { (*nmhdr).idFrom } as i32;
                if id_from == ID_LISTVIEW || id_from == ID_LISTVIEW_2 {
                    let active_idx = state.active_pane_index;
                    let mut target_select_name = Some("".to_string()); // Default to reset to top

                    if let Some(lv) = &state.panes[active_idx].list_view {
                        if let Some(index) = lv.get_focused_item_index() {
                            if let Some(item) =
                                state.panes[active_idx].current_items.get(index as usize)
                            {
                                match item.file_type {
                                    crate::domain::FileType::ParentDir => {
                                        // 遷移前のフォルダ名（現在のカレント）を取得
                                        let current_path = state.panes[active_idx]
                                            .navigator
                                            .get_current_path()
                                            .clone();
                                        if let Some(name) = current_path.file_name() {
                                            target_select_name = Some(name);
                                        }

                                        if state.panes[active_idx].navigator.go_up().is_ok() {
                                            let _ = state
                                                .refresh_active_pane(target_select_name.as_deref());
                                        }
                                    }
                                    crate::domain::FileType::Directory => {
                                        let current =
                                            state.panes[active_idx].navigator.get_current_path();
                                        let new_path = current.join(&item.name);
                                        if state.panes[active_idx]
                                            .navigator
                                            .set_path(new_path)
                                            .is_ok()
                                        {
                                            let _ = state.refresh_active_pane(Some(""));
                                        }
                                    }
                                    crate::domain::FileType::Archive => {
                                        // アーカイブに入る（現在は物理パスからの遷移のみ想定）
                                        let path = item.path.clone();
                                        let new_path = VirtualPath::Archive {
                                            archive_path: path,
                                            internal_path: PathBuf::from(""),
                                        };
                                        if state.panes[active_idx]
                                            .navigator
                                            .set_path(new_path)
                                            .is_ok()
                                        {
                                            let _ = state.refresh_active_pane(Some(""));
                                        }
                                    }
                                    _ => {
                                        // Handle file execution
                                        use windows::Win32::UI::Shell::ShellExecuteW;
                                        use windows::core::PCWSTR;

                                        let path_hstring = windows::core::HSTRING::from(
                                            &item.path.to_string_lossy().to_string(),
                                        );
                                        let operation = windows::core::w!("open");

                                        unsafe {
                                            let _ = ShellExecuteW(
                                                Some(window),
                                                operation,
                                                PCWSTR(path_hstring.as_ptr()),
                                                PCWSTR::null(),
                                                PCWSTR::null(),
                                                SW_SHOWNORMAL,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            } else if code == NM_CLICK {
                // Handle mouse click
                let item_activate = lparam.0 as *const NMITEMACTIVATE;
                let mut suppress_default = false;
                let mut new_pane_index = None;

                if !item_activate.is_null() {
                    let id_from = unsafe { (*nmhdr).idFrom } as i32;
                    if id_from == ID_LISTVIEW {
                        new_pane_index = Some(0);
                    } else if id_from == ID_LISTVIEW_2 {
                        new_pane_index = Some(1);
                    }

                    if unsafe { (*item_activate).iItem } == -1 {
                        // Clicked on whitespace
                        if let Some(idx) = new_pane_index {
                            state.active_pane_index = idx;

                            // Deselect all
                            if let Some(lv) = &state.panes[idx].list_view {
                                lv.select_all(false);
                            }
                            // Call update_ui_state to refresh status bar
                            state.update_ui_state();
                        }
                        suppress_default = true;
                    } else if let Some(idx) = new_pane_index {
                        state.active_pane_index = idx;

                        // Check if modifiers are pressed
                        let _ctrl_pressed = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
                        let _shift_pressed = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };

                        state.update_ui_state();
                    }
                }
                if suppress_default {
                    return LRESULT(1);
                }
            } else if code == TVN_SELCHANGEDW {
                if state.ignore_tree_selection_change {
                    return LRESULT(0);
                }
                let nm_tree = lparam.0 as *const NMTREEVIEWW;
                if !nm_tree.is_null() {
                    let h_item = unsafe { (*nm_tree).itemNew.hItem };
                    let path_opt = state.tree_item_map.get(&h_item.0).cloned();
                    if let Some(path) = path_opt {
                        let active_idx = state.active_pane_index;
                        // TreeViewからの選択は物理パスとみなして遷移
                        if state.panes[active_idx]
                            .navigator
                            .set_path(VirtualPath::from_physical(path))
                            .is_ok()
                        {
                            let _ = state.refresh_active_pane(None);
                        }
                    }
                }
            } else if code == TVN_ITEMEXPANDINGW {
                let nm_tree = lparam.0 as *const NMTREEVIEWW;
                if !nm_tree.is_null() {
                    let action = unsafe { (*nm_tree).action };
                    if action.0 == TVE_EXPAND.0 {
                        let h_item = unsafe { (*nm_tree).itemNew.hItem };
                        let h_item_isize = h_item.0;

                        // Check for dummy child
                        if let Some(tv) = &state.tree_view {
                            let tv_hwnd = tv.get_handle();
                            unsafe {
                                let h_child = SendMessageW(
                                    tv_hwnd,
                                    TVM_GETNEXTITEM,
                                    Some(WPARAM(TVGN_CHILD as usize)),
                                    Some(LPARAM(h_item_isize)),
                                );

                                if h_child.0 != 0 {
                                    // Check text
                                    let mut buffer = [0u16; 256];
                                    let mut item = windows::Win32::UI::Controls::TVITEMW {
                                        mask: windows::Win32::UI::Controls::TVIF_TEXT,
                                        hItem: HTREEITEM(h_child.0),
                                        pszText: windows::core::PWSTR(buffer.as_mut_ptr()),
                                        cchTextMax: 256,
                                        ..Default::default()
                                    };

                                    SendMessageW(
                                        tv_hwnd,
                                        windows::Win32::UI::Controls::TVM_GETITEMW,
                                        Some(WPARAM(0)),
                                        Some(LPARAM(&mut item as *mut _ as isize)),
                                    );

                                    let text = String::from_utf16_lossy(&buffer);
                                    let trimmed = text.trim_matches(char::from(0));

                                    if trimmed.is_empty() {
                                        // It is dummy, delete it and populate
                                        SendMessageW(
                                            tv_hwnd,
                                            windows::Win32::UI::Controls::TVM_DELETEITEM,
                                            Some(WPARAM(0)), // Not used for TVM_DELETEITEM
                                            Some(LPARAM(h_child.0)), // Handle of the item to delete
                                        );
                                        if let Some(path) =
                                            state.tree_item_map.get(&h_item_isize).cloned()
                                        {
                                            // TreeView population always uses local_fs (Physical)
                                            if let Ok(items) =
                                                state.file_system.list_directory(&path)
                                            {
                                                let mut dirs: Vec<_> = items
                                                    .into_iter()
                                                    .filter(|i| i.file_type.is_dir())
                                                    .collect();
                                                // Sort dirs
                                                dirs.sort_by(|a, b| a.name.cmp(&b.name));

                                                for dir in dirs {
                                                    if dir.name == "." || dir.name == ".." {
                                                        continue;
                                                    }
                                                    let icon_index = crate::presentation::icon_helper::get_file_icon_index(&dir.path);
                                                    let h_new = tv.insert_item(
                                                        &dir.name,
                                                        Some(h_item_isize),
                                                        0,
                                                        icon_index,
                                                    );
                                                    state
                                                        .tree_item_map
                                                        .insert(h_new, dir.path.clone());
                                                    // Add dummy to child
                                                    tv.insert_item("", Some(h_new), 0, -1);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            } else if code == TVN_ITEMEXPANDEDW {
                // 描画崩れを防ぐために強制再描画を行う
                if let Some(tv) = &state.tree_view {
                    unsafe {
                        use windows::Win32::Graphics::Gdi::InvalidateRect;
                        let _ = InvalidateRect(Some(tv.get_handle()), None, true);
                    }
                }
            }
        }
        LRESULT(0)
    }
}
