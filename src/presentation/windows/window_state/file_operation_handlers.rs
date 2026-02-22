use super::WindowState;
use crate::presentation::components::specs::TreeViewOperation;
use crate::presentation::constants::file_op;
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;

impl WindowState {
    pub fn handle_file_op_cancel(&mut self, _window: HWND) {
        if let Some(fs) = &self.file_service {
            fs.cancel_current_operation();
        }
    }

    /// ファイル操作完了時のハンドラ
    ///
    /// - `window`: メインウィンドウのハンドル
    /// - `op_type`: 操作種別（`file_op::*` 定数）
    /// - `error_ptr`: エラー情報（0 = 成功、非0 = Box<String> のポインタ）
    pub fn handle_file_op_complete(&mut self, window: HWND, op_type: usize, error_ptr: isize) {
        if let Some(mut dialog) = self.progress_dialog.take() {
            dialog.close();
        }

        if self.processing_tasks_count > 0 {
            self.processing_tasks_count -= 1;
        }
        self.update_status_bar();

        // エラー発生時はメッセージボックスで通知
        if error_ptr != 0 {
            let error_msg = unsafe { *Box::from_raw(error_ptr as *mut String) };
            let op_name = Self::get_op_name(op_type);
            let title = crate::fl!("error-title-with-op", opname = op_name);
            self.dialog_service
                .show_error_message(Some(window), &title, &error_msg);
        }

        // 全ペインをリフレッシュしてツリーと同期
        let _ = self.refresh_all_panes();

        // リフレッシュ中の自動ナビゲーションを抑止
        self.tree_view_state.ignore_selection_change = true;

        // ツリービューの内容を更新（アクティブなパスとその親）
        if let Some(pane) = self
            .pane_manager
            .panes
            .get(self.pane_manager.active_pane_index)
        {
            let path = pane.get_current_path().to_path_buf();
            self.refresh_tree_path(&path);
            if let Some(parent) = path.parent() {
                self.refresh_tree_path(parent);
            }
        }

        self.tree_view_state.ignore_selection_change = false;

        // 同期ロジック
        // リネーム後のツリー選択パスがあるか確認
        if let Some(pending_path) = self.tree_view_state.pending_selection_path.take() {
            // ノードが存在することを保証するため、まず親を展開
            if let Some(parent) = pending_path.parent() {
                self.refresh_tree_path(parent);
            }

            if let Some(h_item) = self.find_tree_item_by_path(&pending_path)
                && let Some(tv) = &self.tree_view_state.view
            {
                tv.select_item(h_item);
            }
        } else {
            let current_pane_path = if let Some(pane) = self
                .pane_manager
                .panes
                .get(self.pane_manager.active_pane_index)
            {
                pane.get_current_path().to_path_buf()
            } else {
                PathBuf::new()
            };

            if self.file_system.exists(&current_pane_path) {
                // パスが存在する場合（コピー/属性変更など）、選択を復元
                self.sync_tree_with_current_path();
            } else {
                // パスが消えた場合（削除など）、ツリーの選択に合わせてペインを同期
                if let Some(tree_path) = self.get_tree_selected_path()
                    && let Some(pane) = self
                        .pane_manager
                        .panes
                        .get_mut(self.pane_manager.active_pane_index)
                {
                    use crate::domain::virtual_path::VirtualPath;
                    if pane
                        .active_tab_mut()
                        .navigator
                        .set_path(VirtualPath::from_physical(tree_path))
                        .is_ok()
                    {
                        let _ = self.refresh_active_pane(None);
                    }
                }
            }
        }

        // フォーカスを復元
        self.restore_focus();
    }

    /// 操作種別から操作名を取得
    fn get_op_name(op_type: usize) -> String {
        match op_type {
            file_op::CREATE_DIR => crate::fl!("toolbar-mkdir"),
            file_op::CREATE_FILE => crate::fl!("op-create-file"),
            file_op::RENAME => crate::fl!("toolbar-rename"),
            file_op::CHANGE_ATTRIBUTES => crate::fl!("op-change-attributes"),
            file_op::DELETE_ITEMS => crate::fl!("toolbar-delete"),
            file_op::COPY_ITEMS => crate::fl!("toolbar-copy"),
            file_op::MOVE_ITEMS => crate::fl!("toolbar-move"),
            file_op::DUPLICATE_ITEM => crate::fl!("op-duplicate-title"),
            file_op::COMPRESS_ITEMS => crate::fl!("op-compress-title"),
            file_op::EXTRACT_ITEMS => crate::fl!("op-extract-title"),
            _ => crate::fl!("op-unknown", op_type = op_type),
        }
    }

    /// ファイル操作進捗ハンドラ
    pub fn handle_file_op_progress(&mut self, window: HWND, info_ptr: isize) {
        if info_ptr == 0 {
            return;
        }

        let info =
            unsafe { Box::from_raw(info_ptr as *mut crate::domain::file_system::ProgressInfo) };

        if self.progress_dialog.is_none() {
            let mut dialog =
                crate::presentation::dialogs::file_progress_dialog::FileProgressDialog::new(window);
            let title = crate::fl!("progress-dialog-title-default");
            let _ = dialog.show(&title, self.theme_state.h_font.unwrap_or_default());
            self.progress_dialog = Some(dialog);
        }

        if let Some(dialog) = &self.progress_dialog {
            dialog.set_progress(
                info.total_items,
                info.processed_items,
                &info.current_item_name,
            );
        }
    }
}
