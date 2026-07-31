use crate::presentation::components::menu;
use crate::presentation::windows::window_state::{
    NavigationController, RolesController, StatusUiController, TreeController,
};
use crate::presentation::windows::window_state::{
    WindowState, file_execute_controller::FileExecuteController,
    file_operation_controller::FileOperationController,
    file_ops_properties::FilePropertiesController, layout_controller::LayoutController,
};
use windows::Win32::Foundation::{HWND, LRESULT};

pub struct FileOpsHandler;

impl FileOpsHandler {
    pub fn handle(window: HWND, state: &mut WindowState, id: u32) -> Option<LRESULT> {
        let id_val = id as usize;
        let active_idx = state.ui.pane_manager.active_pane_index;

        // メニュー / コマンドバー / パレット / キーボード束縛（#878）が同じ id で合流する。
        // かつては IDM→KeyEvent を合成してキーボード match へ戻していたが、対応する
        // コントローラを直接呼ぶ（合成撤廃・#878）。
        if id_val == menu::IDM_DIR_NEW {
            FileOperationController::handle_create_dir(state, window);
            return Some(LRESULT(0));
        }

        // 「新規作成」テンプレート（#884）。id は固定ではなくテンプレート一覧の並び順に振った
        // 動的帯なので、index へ戻して同じ一覧を引く（メニューはその一覧の先頭 n 件を載せる）。
        if let Some(index) = menu::shellnew_cmd_index(id_val) {
            FileOperationController::handle_create_from_template(state, index);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_EDIT_COPY {
            FileOperationController::handle_transfer_paths(state, window, false);
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_EDIT_MOVE || id_val == menu::IDM_EDIT_CUT {
            FileOperationController::handle_transfer_paths(state, window, true);
            return Some(LRESULT(0));
        }

        // クリップボード（OS）へのコピー / 切り取り（#872）。上のペイン間転送とは別動作で、
        // シェル製 IDataObject を OleSetClipboard に載せて Explorer 等へ渡す。
        if id_val == menu::IDM_CLIPBOARD_COPY {
            FileOperationController::handle_clipboard_transfer(state, false);
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_CLIPBOARD_CUT {
            FileOperationController::handle_clipboard_transfer(state, true);
            return Some(LRESULT(0));
        }
        // クリップボードからの貼り付け（#873）。外部ドロップと同じ転送経路へ流す。
        if id_val == menu::IDM_CLIPBOARD_PASTE {
            FileOperationController::handle_clipboard_paste(state, window);
            return Some(LRESULT(0));
        }

        // ショートカット（`.lnk`）作成（#882）。Ctrl+Shift ドロップ（#590）と同じ生成ジョブへ
        // 合流し、宛先だけがアクティブペインのカレントに固定される。
        if id_val == menu::IDM_FILE_CREATE_SHORTCUT {
            FileOperationController::handle_create_shortcuts(state);
            return Some(LRESULT(0));
        }

        // ターミナルをここで開く（#877）。対象はカレントフォルダーで、選択項目は見ない。
        if id_val == menu::IDM_TOOLS_OPEN_TERMINAL {
            FileExecuteController::open_terminal_here(state, window);
            return Some(LRESULT(0));
        }

        // パス / 名前のテキストコピー（#863）。上の 2 件が実体を載せるのに対し文字列だけを載せる。
        {
            use crate::presentation::itemviews::clipboard::path_text::PathTextKind;
            let kind = if id_val == menu::IDM_COPY_PATH {
                Some(PathTextKind::Full)
            } else if id_val == menu::IDM_COPY_NAME {
                Some(PathTextKind::Name)
            } else if id_val == menu::IDM_COPY_PARENT_PATH {
                Some(PathTextKind::Parent)
            } else {
                None
            };
            if let Some(kind) = kind {
                FileOperationController::handle_copy_path_text(state, window, kind);
                return Some(LRESULT(0));
            }
        }

        if id_val == menu::IDM_EDIT_DELETE {
            FileOperationController::handle_delete_paths(state, window);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_EDIT_DELETE_PERMANENT {
            FileOperationController::handle_delete_paths_permanently(state, window);
            return Some(LRESULT(0));
        }

        // ===== キーボード束縛（#878）で付与した list ファイル操作 =====
        if id_val == menu::IDM_FILE_NEW {
            FileOperationController::handle_create_file(state, active_idx);
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_FILE_EDIT {
            FileExecuteController::handle_edit_file(state, active_idx, window);
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_FILE_INFO {
            FilePropertiesController::handle_show_file_properties(state, active_idx, window);
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_FILE_DUPLICATE {
            // 一意名の解決を投入するだけなので `window` は要らない（入力ダイアログは解決の
            // 完了通知を受けてから開く。#1087）。
            FileOperationController::handle_duplicate_file(state, active_idx);
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_FILE_EXECUTE {
            FileExecuteController::handle_execute_file(state, active_idx, window);
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_FILE_COMPRESS {
            FileOperationController::handle_compress_paths(state, window);
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_FILE_EXTRACT {
            FileOperationController::handle_extract_paths(state, window);
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_FILE_TIMESTAMP {
            FilePropertiesController::handle_update_timestamp(state, active_idx, window);
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_PIN_FOLDER {
            FileOperationController::handle_toggle_pinned_folder(state, window);
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_TRANSFER_REGISTERED_COPY {
            FileOperationController::handle_transfer_to_registered_folder(state, window, false);
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_TRANSFER_REGISTERED_MOVE {
            FileOperationController::handle_transfer_to_registered_folder(state, window, true);
            return Some(LRESULT(0));
        }

        // ===== ツリーフォーカス版（#878）。ツリー選択パスが対象。パス未選択時は no-op。 =====
        if id_val == menu::IDM_TREE_INFO {
            // 対象ノードとその FS の解決はコントローラー側（#1123）。ツリーはペインと違う
            // FS のノードを指せるため、ノードの `VirtualPath` から FS を引く必要がある。
            FilePropertiesController::handle_show_tree_properties(state, window);
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_TREE_ATTRIBUTES {
            if let Some(path) = TreeController::get_tree_selected_path(state) {
                FilePropertiesController::handle_show_path_attributes(state, path, window);
            }
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_TREE_TIMESTAMP {
            // ツリー選択パスのタイムスタンプ更新は未実装（予約）。現状は消費して no-op。
            // TODO: FilePropertiesController::handle_update_path_timestamp_dialog(state, path, window)
            return Some(LRESULT(0));
        }

        // ===== 選択操作（#878）=====
        if id_val == menu::IDM_SELECT_TOGGLE {
            Self::toggle_selection_and_advance(state);
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_SELECT_ALL_TOGGLE {
            Self::toggle_select_all(state);
            return Some(LRESULT(0));
        }

        // パターン一括マーク（#860）。`G` で Omnibar のマークモードへ入り、確定した
        // パターンで該当行をマークする。`End` は直前のパターンでトグル、`Shift+Home` は反転。
        if id_val == menu::IDM_MARK_PATTERN {
            use crate::presentation::windows::window_state::OmnibarController;
            OmnibarController::activate_mark(state, window);
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_MARK_PATTERN_TOGGLE {
            use crate::presentation::windows::window_state::OmnibarController;
            OmnibarController::toggle_mark_with_last_pattern(state);
            return Some(LRESULT(0));
        }
        // フォルダ比較マーク（#861）。逆ペインと突き合わせ、条件ダイアログで選んだ差分をマークする。
        if id_val == menu::IDM_COMPARE_MARK {
            use crate::presentation::windows::window_state::FolderCompareController;
            FolderCompareController::mark_differences(state, window);
            return Some(LRESULT(0));
        }
        // フォルダーの同期（#940）。走査ジョブを投げ、完了通知でプレビュー → 実行へ繋ぐ。
        if id_val == menu::IDM_FOLDER_SYNC {
            use crate::presentation::windows::window_state::FolderSyncController;
            FolderSyncController::start(state);
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_MARK_INVERT {
            if let Some(pane) = state.ui.pane_manager.panes.get(active_idx)
                && let Some(lv) = &pane.active_tab().list_view
            {
                lv.invert_checks();
            }
            StatusUiController::update_status_bar(state);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_EDIT_RENAME {
            FileOperationController::handle_rename_path(state, window);
            return Some(LRESULT(0));
        }

        // `F2` のインラインリネーム（#899）。その場編集を開始できないときは
        // `handle_rename_path`（ダイアログ）へフォールバックする。
        if id_val == menu::IDM_EDIT_RENAME_INLINE {
            FileOperationController::handle_inline_rename(state, window);
            return Some(LRESULT(0));
        }

        // 一括リネーム（#935）。`IDM_EDIT_RENAME` が選択数で分岐するのに対し、こちらは選択が
        // 1 件でも常に一括ダイアログを開く（メニュー・コマンドパレットからの明示経路）。
        if id_val == menu::IDM_BATCH_RENAME {
            FileOperationController::handle_batch_rename(state, window);
            return Some(LRESULT(0));
        }

        // すべて選択（#677）。メニュー・コマンドバーの「…」・コマンドパレットから同じ ID で実行する
        // （レジストリでは `in_palette: true`）。
        if id_val == menu::IDM_EDIT_SELECT_ALL {
            if let Some(pane) = state
                .ui
                .pane_manager
                .panes
                .get(state.ui.pane_manager.active_pane_index)
                && let Some(lv) = &pane.active_tab().list_view
            {
                lv.select_all(true);
            }
            StatusUiController::update_status_bar(state);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_EDIT_UNDO {
            crate::presentation::windows::window_state::UndoController::perform_undo(state, window);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_EDIT_REDO {
            crate::presentation::windows::window_state::UndoController::perform_redo(state, window);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_FILE_PROPERTIES {
            FilePropertiesController::handle_show_properties(
                state,
                state.ui.pane_manager.active_pane_index,
                window,
            );
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_TOGGLE_REGISTERED_FOLDER {
            FileOperationController::handle_toggle_registered_folder(state, window);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_TOGGLE_REGISTERED_FOLDER_ITEM {
            FileOperationController::handle_toggle_registered_folder_item(state, window);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_TOGGLE_PINNED_ITEM {
            FileOperationController::handle_toggle_pinned_item(state, window);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_UNPIN {
            FileOperationController::handle_unpin_tree_node(state, window);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_EDIT_RESTORE {
            FileOperationController::handle_restore_items(state, window);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_SHOW_REGISTERED_FOLDER_DIALOG {
            let manager = state.services.registered_folder_manager.clone();
            let h_font = state.ui.theme_state.h_font.unwrap_or_default();
            let (nav_path, changed) = state
                .services
                .dialog_service
                .show_registered_folder_dialog(window, manager, h_font, None);

            if changed {
                LayoutController::save_config(state, None);
            }

            if let Some(path_str) = nav_path {
                let path = crate::domain::virtual_path::VirtualPath::from_string(&path_str);
                let active_idx = state.ui.pane_manager.active_pane_index;
                NavigationController::navigate_to_path(
                    state,
                    window,
                    active_idx,
                    path,
                    Some(String::new()),
                );
            }

            LayoutController::restore_active_pane_focus(state);
            return Some(LRESULT(0));
        }

        None
    }

    /// `Space`（[`menu::IDM_SELECT_TOGGLE`]）: フォーカス項目の選択をトグルし、次項目へ
    /// フォーカスを進める。親ディレクトリ（`..`）はトグルしない。
    fn toggle_selection_and_advance(state: &mut WindowState) {
        use crate::domain::file_system::FileType;
        let active_idx = state.ui.pane_manager.active_pane_index;
        if let Some(lv) = &state.ui.pane_manager.panes[active_idx]
            .active_tab()
            .list_view
            && let Some(index) = lv.get_focused_item_index()
        {
            let is_parent_dir = lv
                .item_at(index as usize)
                .map(|item| item.file_type == FileType::ParentDir)
                .unwrap_or(false);

            if !is_parent_dir {
                lv.toggle_selection(index);

                let next_index = index + 1;
                if next_index < lv.get_item_count() {
                    lv.remove_selection_and_focus(index);
                    lv.set_selected_item(next_index);
                    lv.ensure_visible(next_index);
                }
            }
        }
        // 1 回の移動は 1 行だが、ビューはこのプログラム的スクロールを親へ通知しないので、
        // 投入済みの可視範囲は最初の位置に据え置かれたままになる。連打で下端を押し続けると
        // バッファ（`DEFAULT_VIEWPORT_BUFFER`）を越えた行が仮アイコンのまま残る（#1116）。
        RolesController::update_roles_viewport_for_active_tab(state, active_idx);
    }

    /// `Home`（[`menu::IDM_SELECT_ALL_TOGGLE`]）: 全選択と全解除をトグルする
    /// （何か選択済みなら全解除、なければ全選択）。
    fn toggle_select_all(state: &mut WindowState) {
        let active_idx = state.ui.pane_manager.active_pane_index;
        if let Some(lv) = &state.ui.pane_manager.panes[active_idx]
            .active_tab()
            .list_view
        {
            let count = lv.get_item_count();
            if count > 0 {
                let any_checked = lv.has_any_checked();
                lv.select_all(!any_checked);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, icon_role_submitted, seed_list_with_viewport,
    };
    use std::path::PathBuf;

    /// `Space` の連打で下端を押し続けたとき、繰り下がって現れた行のロール解決が投入されること
    /// （#1116）。
    ///
    /// 1 回の移動は 1 行なのでバッファ（`DEFAULT_VIEWPORT_BUFFER` = 10 件）の内側だが、
    /// **投入済みの可視範囲そのものが動かない**ため、10 行を超えて送ると仮アイコンが残る。
    /// 「1 行ずつだから実害は小さい」は成り立たない。
    #[test]
    fn space_advance_submits_role_resolve_for_rows_scrolled_into_view() {
        let mut state = create_test_state();
        let items: Vec<FileItem> = (0..100)
            .map(|i| {
                let name = format!("f{i:03}.txt");
                FileItem::new(
                    name.clone(),
                    PathBuf::from(format!("C:\\{name}")),
                    FileType::File,
                    0,
                    None,
                    0,
                )
            })
            .collect();
        // 窓は先頭 10 行。seed 済みの範囲は 0..20（可視 10 + バッファ 10）。
        let viewport = seed_list_with_viewport(&mut state, items, 10);
        // 下端（表示 index 9）にカーソルを置く。
        if let Some(lv) = &state.ui.pane_manager.panes[0].active_tab().list_view {
            lv.set_selected_item(9);
        }
        assert!(
            !icon_role_submitted(&state, 24),
            "前提: 表示 index 24 は seed 範囲（0..20）の外で未投入"
        );

        // 5 回送る → 窓は [5, 15) まで下がる。
        for _ in 0..5 {
            FileOpsHandler::toggle_selection_and_advance(&mut state);
        }

        assert_eq!(
            *viewport.lock().unwrap(),
            Some((5, 15)),
            "前提: 連続送りで窓が下がっている"
        );
        assert!(
            icon_role_submitted(&state, 24),
            "送りで可視範囲へ入った行にもロール解決が投入される（#1116）"
        );
    }
}
