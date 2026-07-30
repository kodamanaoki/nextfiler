use super::WindowState;
use crate::domain::FileItem;
use crate::domain::FileSystem;
use crate::domain::file_system::{FileTimestamps, TimestampSupport};
use crate::presentation::dialogs::property_dialog::PropertyDialog;
use crate::presentation::dialogs::timestamp_dialog::TimestampDialog;
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::undo_controller::{
    AttrChangeItem, JobHistoryContext, OperationRecord, TimestampChangeItem,
};
use crate::presentation::windows::window_state::{FileOperationController, NavigationController};
use std::path::PathBuf;
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

pub struct FilePropertiesController;

impl FilePropertiesController {
    /// カーソル行のプロパティシートを開く（`I` / `IDM_FILE_INFO`）。
    ///
    /// **`..`（`ParentDir`）にカーソルがあるときは何もしない**（#1113）。`..` の `FileItem` は
    /// **path が親フォルダー自身**（`local_filesystem/query.rs` の合成）なので、そのまま渡すと
    /// 「`..` のプロパティ」ではなく**カレントの親フォルダーのプロパティ**が開く。読み取り専用で
    /// データ被害は無いが、インラインリネーム（`start_inline_rename_at`）・一括リネーム（#935）・
    /// 属性/日時（[`Self::collect_targets`]）・削除（#862）・複製（#1103）と同じく入口で落とす。
    ///
    /// パス指定版の [`Self::handle_show_path_properties`]（ツリーの `IDM_TREE_INFO` / IPC の
    /// `ShowItemProperties`）は `..` を経由しないので、ガードはこちらの入口だけでよい。
    pub fn handle_show_file_properties(state: &mut WindowState, pane_index: usize, window: HWND) {
        let path = NavigationController::get_focused_item(state, pane_index)
            .filter(|item| item.file_type != crate::domain::FileType::ParentDir)
            .map(|item| item.path.clone());

        if let Some(path) = path {
            Self::handle_show_path_properties(state, path, window);
        }
    }

    /// 属性変更ダイアログ（A キー, #939）。複数選択したローカル項目の属性（読み取り専用/隠し/
    /// システム/アーカイブ）を 3 状態で一括変更する。属性を持たない FS（クラウド/アーカイブ）では
    /// toast で通知して開かない。
    pub fn handle_show_properties(state: &mut WindowState, pane_index: usize, window: HWND) {
        let (active_fs, items) = Self::collect_targets(state, pane_index);

        let supported = active_fs
            .as_writable()
            .is_some_and(|w| w.supports_attribute_change());
        if !supported {
            Self::toast_warn(state, crate::fl!("toast-attr-unsupported"));
            return;
        }
        if items.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }

        let target_label = if items.len() == 1 {
            items[0].name.clone()
        } else {
            crate::fl!("dialog-attr-target-multiple", count = items.len())
        };
        let h_font = state.ui.theme_state.ui_font.unwrap_or_default();

        let dialog = PropertyDialog::new(window);
        let Ok(Some(change)) = dialog.show(&target_label, h_font) else {
            LayoutController::restore_focus(state);
            return;
        };
        if change.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }

        // 各項目の新属性は現在の属性に付与/解除マスクを適用して求める。旧属性は Undo に使う。
        let mut undo_items = Vec::with_capacity(items.len());
        let mut entries: Vec<(PathBuf, u32)> = Vec::with_capacity(items.len());
        for item in &items {
            let old = item.attributes;
            let new = (old | change.set_mask) & !change.clear_mask;
            undo_items.push(AttrChangeItem {
                path: item.path.clone(),
                old_attributes: old,
                new_attributes: new,
            });
            entries.push((item.path.clone(), new));
        }

        // 途中キャンセル・部分失敗でも「実際に適用できた分」だけが履歴へ載るよう、専用の
        // ForwardBulkChange 文脈で登録する（#939）。
        let record = OperationRecord::SetAttributes {
            fs: active_fs.clone(),
            items: undo_items,
        };
        state.ui.current_op_label = Some(crate::fl!("op-change-attributes"));
        FileOperationController::with_job_manager_history(
            state,
            Some(JobHistoryContext::ForwardBulkChange(record)),
            |jm| jm.request_change_attributes(entries, active_fs),
        );
        LayoutController::restore_focus(state);
    }

    pub fn handle_show_path_properties(state: &mut WindowState, path: PathBuf, window: HWND) {
        if let Some(shell_fs) = state.services.file_system.as_shell_actionable() {
            let _ = shell_fs.show_properties(&path, Some(window.0 as isize));
        }
    }

    pub fn handle_show_path_attributes(_state: &mut WindowState, _path: PathBuf, _window: HWND) {
        // TODO: Implement
    }

    /// タイムスタンプ変更ダイアログ（T キー, #939）。複数選択した項目の作成/更新/アクセス日時を
    /// 個別に「変更する/しない」指定して一括変更する。FS の対応範囲（ローカル=3 種, GD=更新のみ,
    /// その他=非対応）に応じて日時フィールドを無効化する。
    pub fn handle_update_timestamp(state: &mut WindowState, pane_index: usize, window: HWND) {
        let (active_fs, items) = Self::collect_targets(state, pane_index);

        let support = active_fs
            .as_writable()
            .map(|w| w.timestamp_change_support())
            .unwrap_or(TimestampSupport::None);
        if matches!(support, TimestampSupport::None) {
            Self::toast_warn(state, crate::fl!("toast-timestamp-unsupported"));
            return;
        }
        if items.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }

        let focused = NavigationController::get_focused_item(state, pane_index);
        let initial = Self::prefill_timestamps(&active_fs, focused.as_ref(), support);
        let h_font = state.ui.theme_state.ui_font.unwrap_or_default();

        let dialog = TimestampDialog::new(window);
        let Ok(Some(spec)) = dialog.show(initial, support, h_font) else {
            LayoutController::restore_focus(state);
            return;
        };
        if spec.created.is_none() && spec.modified.is_none() && spec.accessed.is_none() {
            LayoutController::restore_focus(state);
            return;
        }

        // 各項目に一様な新日時を適用する。旧日時は変更する種別のみ捕捉して Undo に使う。
        let mut undo_items = Vec::with_capacity(items.len());
        let mut entries: Vec<(PathBuf, FileTimestamps)> = Vec::with_capacity(items.len());
        for item in &items {
            let old = Self::capture_old_timestamps(&active_fs, item, &spec);
            undo_items.push(TimestampChangeItem {
                path: item.path.clone(),
                old,
                new: spec,
            });
            entries.push((item.path.clone(), spec));
        }

        // 属性変更と同じく、実際に適用できた subset だけを履歴へ載せる（#939）。
        let record = OperationRecord::UpdateTimestamps {
            fs: active_fs.clone(),
            items: undo_items,
        };
        state.ui.current_op_label = Some(crate::fl!("op-update-timestamps"));
        FileOperationController::with_job_manager_history(
            state,
            Some(JobHistoryContext::ForwardBulkChange(record)),
            |jm| jm.request_update_timestamps(entries, active_fs, Some(window.into())),
        );
        LayoutController::restore_focus(state);
    }

    /// 対象ペインの現在 FS と選択項目（フォーカス行フォールバック込み）をまとめて取り出す。
    ///
    /// 親ディレクトリ擬似エントリ（`..`）は対象から除外する。`..` の `FileItem` は path が親
    /// ディレクトリ自身を指すため、フォーカスフォールバックで拾うとカレントの親フォルダーの属性/
    /// 日時を変えてしまう（batch_rename と同じ入口ガード, #939）。
    fn collect_targets(
        state: &WindowState,
        pane_index: usize,
    ) -> (Arc<dyn FileSystem>, Vec<FileItem>) {
        use crate::domain::file_system::FileType;
        let pane = &state.ui.pane_manager.panes[pane_index];
        let items = pane
            .get_selected_file_items()
            .into_iter()
            .filter(|item| item.file_type != FileType::ParentDir)
            .collect();
        (pane.get_current_fs(), items)
    }

    /// ダイアログの初期値。更新日時はフォーカス項目の `last_modified`、作成/アクセス日時は
    /// 3 種対応 FS（ローカル）のときだけ実ファイルから読み取る。
    fn prefill_timestamps(
        fs: &Arc<dyn FileSystem>,
        focused: Option<&FileItem>,
        support: TimestampSupport,
    ) -> FileTimestamps {
        let mut ft = FileTimestamps::default();
        let Some(item) = focused else {
            return ft;
        };
        ft.modified = item.last_modified;
        if matches!(support, TimestampSupport::All)
            && let Some(w) = fs.as_writable()
            && let Ok(read) = w.read_timestamps(&item.path)
        {
            ft.created = read.created;
            ft.accessed = read.accessed;
            if read.modified.is_some() {
                ft.modified = read.modified;
            }
        }
        ft
    }

    /// Undo 用の旧日時を、変更する種別だけ捕捉する。ローカルは実ファイルから 3 種読み取り、
    /// 読めない種別（GD の更新日時など）はフォーカス項目相当の `last_modified` にフォールバックする。
    fn capture_old_timestamps(
        fs: &Arc<dyn FileSystem>,
        item: &FileItem,
        spec: &FileTimestamps,
    ) -> FileTimestamps {
        let read = fs
            .as_writable()
            .and_then(|w| w.read_timestamps(&item.path).ok());
        let mut old = FileTimestamps::default();
        if spec.created.is_some() {
            old.created = read.and_then(|r| r.created);
        }
        if spec.modified.is_some() {
            old.modified = read.and_then(|r| r.modified).or(item.last_modified);
        }
        if spec.accessed.is_some() {
            old.accessed = read.and_then(|r| r.accessed);
        }
        old
    }

    fn toast_warn(state: &mut WindowState, message: String) {
        use crate::presentation::components::toast_notification::ToastOptions;
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
        LayoutController::restore_focus(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::item_model::FileItemModel;
    use crate::domain::file_system::FileType;
    use crate::presentation::components::specs::ListViewOperation;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
    use crate::tests::mocks::MockFileSystem;
    use crate::tests::mocks::file_system_mock::CallLog;
    use crate::tests::mocks::ui_mock::MockListView;

    fn null_window() -> HWND {
        HWND(std::ptr::null_mut())
    }

    /// 指定した 1 件だけを載せたリストビューを差し込み、その行にカーソルを置く。
    fn focus_single_item(state: &mut WindowState, item: FileItem) {
        let mock_lv = Box::new(MockListView::new());
        mock_lv.set_model(Box::new(FileItemModel::new(vec![item])));
        mock_lv.selected_index.lock().unwrap().replace(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(mock_lv);
    }

    fn parent_dir_entry() -> FileItem {
        FileItem::new(
            "..".to_string(),
            PathBuf::from("C:\\parent"),
            FileType::ParentDir,
            0,
            None,
            0,
        )
    }

    /// #1113: 親ディレクトリ（`..`）にカーソルがあるときはプロパティを開かない。
    ///
    /// `..` の `FileItem` は path が親フォルダー自身なので、通すと「`..` のプロパティ」ではなく
    /// **カレントの親フォルダーのプロパティ**が開く。他の操作（インラインリネーム・一括リネーム・
    /// 属性/日時の `collect_targets`・削除・複製 #1103）と同じく入口で落ちること。
    #[test]
    fn properties_ignores_parent_dir_entry() {
        let fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(fs.clone());
        focus_single_item(&mut state, parent_dir_entry());

        FilePropertiesController::handle_show_file_properties(&mut state, 0, null_window());

        assert!(
            !fs.get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::ShowProperties(_))),
            "`..` に対してプロパティシートを開いてはならない: {:?}",
            fs.get_calls()
        );
    }

    /// `..` ガードが通常項目まで巻き込んでいないこと（過剰ガードの回帰止め）。
    #[test]
    fn properties_opens_for_normal_item() {
        let fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(fs.clone());
        let path = PathBuf::from("C:\\a.txt");
        focus_single_item(
            &mut state,
            FileItem::new(
                "a.txt".to_string(),
                path.clone(),
                FileType::File,
                0,
                None,
                0,
            ),
        );

        FilePropertiesController::handle_show_file_properties(&mut state, 0, null_window());

        assert!(
            fs.get_calls().contains(&CallLog::ShowProperties(path)),
            "通常項目のプロパティは開くべき: {:?}",
            fs.get_calls()
        );
    }
}
