use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::menu;
use crate::presentation::itemviews::shell_context_menu::ShellContextMenu;
use crate::presentation::panels::PanelHost;
use crate::presentation::windows::window_state::{
    FileOperationController, PaneController, WindowState,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};

use windows::Win32::UI::WindowsAndMessaging::{
    DestroyMenu, GetCursorPos, SendMessageW, WM_COMMAND,
};

fn is_cloud_root_vpath(vpath: &VirtualPath) -> bool {
    match vpath {
        VirtualPath::Physical(p) => {
            let s = p.to_string_lossy();
            s == "sharepoint-root://" || s == "onedrive-root://"
        }
        VirtualPath::GoogleDrive { segments } => segments.len() == 1,
        _ => false,
    }
}

pub struct MainWindowActions;

impl MainWindowActions {
    /// # Safety
    ///
    /// This function is unsafe because it handles Win32 context menu messages and raw pointer operations.
    pub unsafe fn handle_wm_context_menu(
        state: &mut WindowState,
        window: HWND,
        wparam: WPARAM,
    ) -> LRESULT {
        unsafe {
            let hwnd_target = HWND(wparam.0 as *mut _);

            // リストビューのペインを特定 (親を遡って検索)
            let mut active_pane_idx = None;
            let mut current_hwnd = hwnd_target;
            while !current_hwnd.0.is_null() {
                for (i, pane) in state.ui.pane_manager.panes.iter().enumerate() {
                    if let Some(lv) = &pane.active_tab().list_view
                        && lv.get_handle() == current_hwnd
                    {
                        active_pane_idx = Some(i);
                        break;
                    }
                }
                if active_pane_idx.is_some() {
                    break;
                }
                current_hwnd = windows::Win32::UI::WindowsAndMessaging::GetParent(current_hwnd)
                    .unwrap_or(HWND(std::ptr::null_mut()));
            }

            if let Some(idx) = active_pane_idx {
                state.ui.pane_manager.active_pane_index = idx;
                // ペイン切替もアクティブ URL の変更。全 Panel（アドレスバー/ツリー）へ通知する。
                PanelHost::url_changed(state, window);

                let mut point = POINT::default();
                let _ = GetCursorPos(&mut point);

                // 選択状態を確認
                let mut has_selection = false;
                let mut selected_is_dir = false;
                let mut selected_is_registered = false;
                let mut selected_is_pinned = false;
                if let Some(lv) = &state.ui.pane_manager.panes[idx].active_tab().list_view
                    && let Some(index) = lv.get_focused_item_index()
                    && index >= 0
                {
                    has_selection = true;
                    if let Some(item) = lv.item_at(index as usize)
                        && item.file_type == crate::domain::FileType::Directory
                    {
                        selected_is_dir = true;
                    }
                }
                // フォーカス項目の正規 URL（pinned:// 一覧・GD/Box 一覧の ID 対応, #657 レビュー）。
                // トグルハンドラ（pin.rs / folder_registration.rs）と同一の導出で、
                // メニューラベルと実際の動作を一致させる。
                if selected_is_dir
                    && let Some(item_path) = PaneController::focused_dir_canonical_url(state, idx)
                {
                    selected_is_registered = state
                        .services
                        .registered_folder_manager
                        .get()
                        .iter()
                        .any(|f| f.path == item_path);
                    selected_is_pinned = state
                        .services
                        .cloud_fs
                        .pinned_folder_manager()
                        .is_some_and(|m| m.contains(&item_path));
                }

                // ごみ箱内かどうかを確認
                let is_in_recycle_bin = matches!(
                    state.ui.pane_manager.panes[idx].get_current_path(),
                    VirtualPath::Shell(s) if s.to_ascii_uppercase()
                        .contains("645FF040-5081-101B-9F08-00AA002F954E")
                );

                // ポップアップメニューを作成
                use crate::presentation::components::menu_builder::MenuBuilder;
                if let Ok(builder) = MenuBuilder::new_popup() {
                    let mut builder = if has_selection {
                        // 選択あり: ファイル操作メニュー
                        let builder = builder
                            .add_item(menu::IDM_FILE_OPEN, &crate::fl!("menu-file-open"))
                            .add_separator();
                        let builder = if is_in_recycle_bin {
                            builder
                                .add_item(menu::IDM_EDIT_RESTORE, &crate::fl!("menu-edit-restore"))
                                .add_separator()
                        } else {
                            builder
                                .add_item(menu::IDM_EDIT_COPY, &crate::fl!("menu-edit-copy"))
                                .add_item(menu::IDM_EDIT_CUT, &crate::fl!("menu-edit-move"))
                                .add_separator()
                        };
                        let builder = builder
                            .add_item(menu::IDM_EDIT_DELETE, &crate::fl!("menu-edit-delete"))
                            .add_item(menu::IDM_EDIT_RENAME, &crate::fl!("menu-edit-rename"))
                            .add_separator()
                            .add_item(
                                menu::IDM_FILE_PROPERTIES,
                                &crate::fl!("menu-file-properties"),
                            );
                        if selected_is_dir && !is_in_recycle_bin {
                            let reg_label = if selected_is_registered {
                                crate::fl!("menu-unregister-folder")
                            } else {
                                crate::fl!("menu-register-folder")
                            };
                            let pin_label = if selected_is_pinned {
                                crate::fl!("menu-pin-remove")
                            } else {
                                crate::fl!("menu-pin-add")
                            };
                            builder
                                .add_separator()
                                .add_item(menu::IDM_TOGGLE_REGISTERED_FOLDER_ITEM, &reg_label)
                                .add_item(menu::IDM_TOGGLE_PINNED_ITEM, &pin_label)
                        } else {
                            builder
                        }
                    } else {
                        // 選択なし: 新規作成・更新メニュー
                        builder
                            .add_item(menu::IDM_DIR_NEW, &crate::fl!("menu-dir-new"))
                            .add_separator()
                            .add_item(
                                menu::IDM_VIEW_REFRESH,
                                &crate::fl!("menu-view-refresh-context"),
                            )
                            .add_separator()
                            .add_disabled_item(0, &crate::fl!("menu-file-properties"))
                    };

                    // ローカル/SMB 選択なら、シェルのコンテキストメニュー（プログラムから開く／送る／
                    // シェル拡張）を「その他」サブメニューへ合成する (#797)。クラウド／アーカイブ／疑似 FS
                    // では `drag_source_local_paths` が `None` を返すため、独自メニューのみのまま。
                    //
                    // ただし pinned:// 一覧は例外扱い: `drag_source_local_paths` は各ピンの実体絶対パスを
                    // 通すが、ピンは別々の親フォルダーにあり得る。本シェルメニューは単一親前提のため、
                    // 疑似 FS たる pinned:// 一覧は従来メニューのまま（Issue の「疑似 FS は据え置き」に合わせる）。
                    let is_pinned_listing = crate::presentation::utils::is_pinned_root(
                        state.ui.pane_manager.panes[idx].get_current_path(),
                    );
                    if has_selection
                        && !is_pinned_listing
                        && let Some(paths) = FileOperationController::drag_source_local_paths(state)
                        && let Ok(sub) = MenuBuilder::new_popup()
                    {
                        if let Some(scm) = ShellContextMenu::query(&paths, sub.h_menu, 0) {
                            builder = builder
                                .add_separator()
                                .add_submenu(sub, &crate::fl!("menu-shell-more"));
                            state.ui.active_shell_menu = Some(scm);
                        } else {
                            let _ = DestroyMenu(sub.build());
                        }
                    }

                    // シェルメニュー装着時は、メニューメッセージ（`WM_INITMENUPOPUP` 等）転送のために
                    // オーナーをメインウィンドウにする。未装着時は従来どおりリストビューをオーナーにする。
                    let owner = if state.ui.active_shell_menu.is_some() {
                        window
                    } else {
                        hwnd_target
                    };

                    // メニューを表示してコマンドを実行
                    if let Ok(cmd) = builder.show_popup(owner, point.x, point.y) {
                        let _ = DestroyMenu(builder.build());

                        if cmd != 0 {
                            let cmd_u32 = cmd as u32;
                            if ShellContextMenu::contains(cmd_u32) {
                                // シェル項目: `IContextMenu::InvokeCommand` で実行する。
                                if let Some(scm) = &state.ui.active_shell_menu {
                                    scm.invoke(cmd_u32, window);
                                }
                            } else {
                                // 独自項目: 従来どおり `WM_COMMAND` へ回す。
                                SendMessageW(
                                    window,
                                    WM_COMMAND,
                                    Some(WPARAM(cmd)),
                                    Some(LPARAM(0)),
                                );
                            }
                        }
                    } else {
                        let _ = DestroyMenu(builder.build());
                    }

                    // メニューを閉じたのでシェルメニューを解放する（メッセージ転送先の掃除）。
                    state.ui.active_shell_menu = None;
                }
            }

            // ツリービュー右クリック: ピンノードなら「ピン留めを解除」、クラウドルートなら
            // 「接続先の管理」を表示する。
            if active_pane_idx.is_none()
                && let Some(tv) = &state.ui.tree_view_state.view
                && tv.get_handle() == hwnd_target
                && let Some(node) = tv.selected_node()
                && let Some(vpath) = state.ui.tree_view_state.item_map.get(&node).cloned()
            {
                // ItemListView は右クリック (WM_RBUTTONDOWN) で既にカーソル下のノードを
                // 単独選択しているため、選択ノードをそのまま対象にする。
                let mut screen_pt = POINT::default();
                let _ = GetCursorPos(&mut screen_pt);

                // ピンノード判定は vpath ではなく構造で行う（クラウドサービスルートを
                // ピン留めした場合に vpath が衝突しても、pinned:// セクション直下かで区別する）。
                let is_pin_node = tv.root_nodes().iter().any(|&r| {
                    state
                        .ui
                        .tree_view_state
                        .item_map
                        .get(&r)
                        .is_some_and(crate::presentation::utils::is_pinned_root)
                        && tv.node_children(r).contains(&node)
                });

                let menu_item: Option<(usize, String)> = if is_pin_node {
                    Some((menu::IDM_UNPIN, crate::fl!("menu-pin-remove")))
                } else if is_cloud_root_vpath(&vpath) {
                    Some((menu::IDM_CLOUD_MANAGE, crate::fl!("menu-cloud-manage")))
                } else {
                    None
                };

                if let Some((cmd_id, label)) = menu_item {
                    use crate::presentation::components::menu_builder::MenuBuilder;
                    if let Ok(builder) = MenuBuilder::new_popup() {
                        let builder = builder.add_item(cmd_id, &label);
                        if let Ok(cmd) = builder.show_popup(hwnd_target, screen_pt.x, screen_pt.y) {
                            let _ = DestroyMenu(builder.build());
                            if cmd != 0 {
                                SendMessageW(
                                    window,
                                    WM_COMMAND,
                                    Some(WPARAM(cmd)),
                                    Some(LPARAM(0)),
                                );
                            }
                        } else {
                            let _ = DestroyMenu(builder.build());
                        }
                    }
                }
            }

            LRESULT(0)
        }
    }

    /// # Safety
    ///
    /// This function is unsafe because it handles Win32 notifications and raw pointer operations.
    pub unsafe fn handle_wm_notify(
        state: &mut WindowState,
        window: HWND,
        lparam: LPARAM,
    ) -> LRESULT {
        if lparam.0 != 0 {
            let nmhdr = unsafe { &*(lparam.0 as *const windows::Win32::UI::Controls::NMHDR) };
            let code = nmhdr.code;

            // フォーカス獲得時に状態を保存する（中央集権的な保存ポイント）
            // 各ペインのハンドラ（listview_notify_handler / treeview_notify_handler）に移管済

            // Check TreeView
            if let Some(tv) = &state.ui.tree_view_state.view
                && nmhdr.hwndFrom == tv.get_handle()
                && let Some(result) = unsafe {
                    super::treeview_notify_handler::handle(state, window, lparam, nmhdr, code)
                }
            {
                return result;
            }

            // Check ListView
            if let Some(result) = unsafe {
                super::listview_notify_handler::handle(state, window, lparam, nmhdr, code)
            } {
                return result;
            }
        }
        LRESULT(0)
    }

    /// # Safety
    ///
    /// This function is unsafe because it handles Win32 mouse messages and raw pointer operations.
    pub unsafe fn handle_wm_mbutton_up(
        state: &mut WindowState,
        window: HWND,
        lparam: LPARAM,
    ) -> LRESULT {
        use windows::Win32::Graphics::Gdi::{ClientToScreen, PtInRect, ScreenToClient};

        let x = (lparam.0 & 0xFFFF) as i32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i32;
        let pt = POINT { x, y };

        // lparam is relative to the window that received the message (MainWindow)
        // We need to check if it's over a TabControl
        for (idx, pane) in state.ui.pane_manager.panes.iter_mut().enumerate() {
            if let Some(tc) = &pane.tab_control {
                let tc_hwnd = tc.get_handle();
                let mut tc_rect = windows::Win32::Foundation::RECT::default();
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(
                        tc_hwnd,
                        &mut tc_rect,
                    );
                }

                // Convert MainWindow client pt to Screen pt
                let mut screen_pt = pt;
                unsafe {
                    let _ = ClientToScreen(window, &mut screen_pt);
                }

                if unsafe { PtInRect(&tc_rect, screen_pt).as_bool() } {
                    // It's inside this TabControl. Convert screen_pt to tc client pt.
                    let mut tc_client_pt = screen_pt;
                    unsafe {
                        let _ = ScreenToClient(tc_hwnd, &mut tc_client_pt);
                    }

                    if let Some(close_tab_idx) = tc.hit_test(tc_client_pt) {
                        // Consolidate tab closing logic to WindowState::close_tab
                        PaneController::close_tab(
                            state,
                            window,
                            idx,
                            LPARAM(close_tab_idx as isize),
                        );
                        return LRESULT(0);
                    }
                }
            }
        }

        LRESULT(0)
    }
}
