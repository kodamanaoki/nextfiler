use crate::presentation::components::menu;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Controls::NMHDR;

use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, MENU_ITEM_FLAGS, MF_GRAYED,
    MF_SEPARATOR, MF_STRING, SendMessageW, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TPM_TOPALIGN, TRACK_POPUP_MENU_FLAGS, TrackPopupMenu, WM_COMMAND,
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

            unsafe {
                if let Some(result) =
                    super::listview_notify_handler::handle(state, window, lparam, nmhdr, code)
                {
                    return result;
                }
                if let Some(result) =
                    super::treeview_notify_handler::handle(state, window, lparam, nmhdr, code)
                {
                    return result;
                }
            }
        }
        LRESULT(0)
    }
}
