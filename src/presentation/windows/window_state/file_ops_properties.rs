use super::WindowState;
use crate::domain::FileItem;
use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileTimestamps, TimestampSupport};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::dialogs::property_dialog::PropertyDialog;
use crate::presentation::dialogs::timestamp_dialog::TimestampDialog;
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::undo_controller::{
    AttrChangeItem, JobHistoryContext, OperationRecord, TimestampChangeItem,
};
use crate::presentation::windows::window_state::{
    FileOperationController, NavigationController, TreeController,
};
use std::path::{Path, PathBuf};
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
    /// パス指定版の入口（ツリーの `IDM_TREE_INFO` = [`Self::handle_show_tree_properties`] /
    /// IPC の `ShowItemProperties` = [`Self::handle_show_arg_properties`]）は `..` を経由
    /// しないので、ガードはこちらの入口だけでよい。
    ///
    /// 開く FS は**そのペインの現在 FS**（従来はペインに関わらず `services.file_system` ＝
    /// ローカル固定だった, #1123）。
    pub fn handle_show_file_properties(state: &mut WindowState, pane_index: usize, window: HWND) {
        let path = NavigationController::get_focused_item(state, pane_index)
            .filter(|item| item.file_type != crate::domain::FileType::ParentDir)
            .map(|item| item.path.clone());
        let fs = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|pane| pane.get_current_fs());

        if let (Some(path), Some(fs)) = (path, fs) {
            Self::show_path_properties(state, &fs, path, window);
        }
    }

    /// ツリーで選択中のノードのプロパティシートを開く（`I` / `IDM_TREE_INFO`）。
    ///
    /// ツリーはペインの現在地とは独立に別 FS のノードを指せるため、FS はアクティブペインの
    /// 現在 FS ではなく**そのノードの `VirtualPath` から解決**する（#1123）。
    pub fn handle_show_tree_properties(state: &mut WindowState, window: HWND) {
        let Some(vpath) = TreeController::get_tree_selected_vpath(state) else {
            return;
        };
        Self::show_vpath_properties(state, vpath, window);
    }

    /// 外部から渡されたパスのプロパティシートを開く（IPC `ShowItemProperties`）。
    ///
    /// `IpcCommand` は搬送形式に `PathBuf` を使うが中身はローカル物理パスとは限らないので、
    /// 他の IPC コマンドと同じ [`virtual_path_from_arg`](crate::infrastructure::single_instance::virtual_path_from_arg)
    /// でスキーム付きパスを解いてから FS を決める（#1078 / #1123）。
    ///
    /// アーカイブ成分の判定（#1199）は実体を見るため、アクティブペインのルーター経由の述語を
    /// 渡す。借用を先に畳んでから `show_vpath_properties`（`&mut WindowState`）へ進む。
    pub fn handle_show_arg_properties(state: &mut WindowState, path: &Path, window: HWND) {
        let vpath = {
            let active_idx = state.ui.pane_manager.active_pane_index();
            let nav = &state.ui.pane_manager.panes[active_idx]
                .active_tab()
                .navigator;
            crate::infrastructure::single_instance::virtual_path_from_arg(path, |vp| {
                nav.is_archive_file(vp)
            })
        };
        Self::show_vpath_properties(state, vpath, window);
    }

    /// `VirtualPath` の指す場所の FS を解決してからプロパティシートを開く。
    ///
    /// 解決はアクティブペインの `Navigator`（＝`FileSystemRouter`）に委ねる。ルーターはパスの
    /// スキームだけで FS を選ぶので、ペインの現在地がどこであっても結果は変わらない。
    fn show_vpath_properties(state: &mut WindowState, vpath: VirtualPath, window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let resolved = state.ui.pane_manager.panes[active_idx]
            .active_tab_mut()
            .navigator
            .resolve_fs(&vpath);
        match resolved {
            // FS へ渡すのは境界形（アーカイブなら内部パス、SharePoint なら生 URL 等）。#963
            Ok(fs) => Self::show_path_properties(state, &fs, vpath.fs_boundary_path(), window),
            Err(e) => Self::notify_error(state, window, &e),
        }
    }

    /// 指定 FS の能力で OS のプロパティシートを開く（3 入口の合流点）。
    ///
    /// シェル能力を持たない FS（クラウド / 接続型 / アーカイブ内）では**無反応にせず**
    /// 非対応を toast で知らせ、起動に失敗したときも握り潰さず通知する（#1123）。
    fn show_path_properties(
        state: &mut WindowState,
        fs: &Arc<dyn FileSystem>,
        path: PathBuf,
        window: HWND,
    ) {
        let Some(shell_fs) = fs.as_shell_actionable() else {
            Self::toast_warn(state, crate::fl!("toast-properties-unsupported"));
            return;
        };
        if let Err(e) = shell_fs.show_properties(&path, Some(window.0 as isize)) {
            Self::notify_error(state, window, &e);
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

    /// 失敗を severity どおりの経路（トースト / モーダル）で知らせる。`toast_manager` が
    /// 未設定でもダイアログへフォールバックするので通知は落ちない。
    fn notify_error(state: &mut WindowState, window: HWND, error: &AppError) {
        let title = crate::fl!("error-title-default");
        crate::presentation::error_notification::ErrorPresenter::notify(
            state.services.dialog_service.as_ref(),
            state.ui.toast_manager.as_mut(),
            Some(window),
            &title,
            error,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::item_model::FileItemModel;
    use crate::domain::file_system::FileType;
    use crate::presentation::components::specs::{ListViewOperation, TreeViewOperation};
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state_observing_dialogs, create_test_state_with_fs,
    };
    use crate::tests::mocks::MockFileSystem;
    use crate::tests::mocks::file_system_mock::CallLog;
    use crate::tests::mocks::service_mock::MockDialogService;
    use crate::tests::mocks::ui_mock::{MockListView, MockTreeView};

    fn null_window() -> HWND {
        HWND(std::ptr::null_mut())
    }

    fn file_item(name: &str, path: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::File,
            0,
            None,
            0,
        )
    }

    /// 「アクティブペインの FS」と「`services.file_system`（本番ではローカル固定）」が
    /// **別物**の状態を作る。戻り値は `(state, ローカル FS, ダイアログ)`。
    ///
    /// `create_test_state_with_fs` は両方に同じモックを据えるため、そのままでは #1123
    /// （どのペインでも常にローカル FS を引く）がテストを素通りしてしまう。ペイン側と
    /// ローカル側を分けて初めて「どちらの FS が呼ばれたか」で判定できる。
    fn state_with_distinct_local_fs(
        pane_fs: Arc<MockFileSystem>,
    ) -> (WindowState, Arc<MockFileSystem>, Arc<MockDialogService>) {
        let (mut state, dialogs) = create_test_state_observing_dialogs(pane_fs);
        let local_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        state.services.file_system = local_fs.clone();
        (state, local_fs, dialogs)
    }

    fn shown_properties(fs: &MockFileSystem) -> Vec<PathBuf> {
        fs.get_calls()
            .into_iter()
            .filter_map(|c| match c {
                CallLog::ShowProperties(p) => Some(p),
                _ => None,
            })
            .collect()
    }

    /// ツリーに 1 ノードだけ据えて選択する（node→`VirtualPath` の登録込み）。
    fn select_single_tree_node(state: &mut WindowState, vpath: VirtualPath, item: FileItem) {
        let view = Box::new(MockTreeView::new(vec![item]));
        let node = view.root_nodes()[0];
        view.select_node(node);
        state.ui.tree_view_state.item_map.insert(node, vpath);
        state.ui.tree_view_state.view = Some(view);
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

    /// #1123: 一覧の `I` は**アクティブペインの FS** でプロパティシートを開く。
    ///
    /// 従来は `services.file_system`（`main.rs` で `LocalFileSystem` 固定）から
    /// `as_shell_actionable()` を引いていたため、クラウド上の項目でもローカルの
    /// `ShellExecuteW` に URL / ID のパスが渡っていた。
    #[test]
    fn properties_uses_active_pane_fs() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let (mut state, local_fs, _dialogs) = state_with_distinct_local_fs(pane_fs.clone());
        let path = PathBuf::from("C:\\a.txt");
        focus_single_item(&mut state, file_item("a.txt", "C:\\a.txt"));

        FilePropertiesController::handle_show_file_properties(&mut state, 0, null_window());

        assert_eq!(
            shown_properties(&pane_fs),
            vec![path],
            "ペインの FS でプロパティを開くべき"
        );
        assert!(
            shown_properties(&local_fs).is_empty(),
            "ローカル FS を引いてはならない: {:?}",
            local_fs.get_calls()
        );
    }

    /// #1123: シェル能力を持たない FS（クラウド / 接続型 / アーカイブ内）では、ローカル FS へ
    /// フォールバックせずに何も開かない。無反応の解消は toast 側の役目（`toast_manager` は
    /// ウィンドウを要するためテストでは未設定）。
    #[test]
    fn properties_on_shell_incapable_fs_does_not_fall_back_to_local() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, local_fs, _dialogs) = state_with_distinct_local_fs(pane_fs.clone());
        focus_single_item(&mut state, file_item("a.txt", "gdrive-file-id"));

        FilePropertiesController::handle_show_file_properties(&mut state, 0, null_window());

        assert!(
            shown_properties(&pane_fs).is_empty() && shown_properties(&local_fs).is_empty(),
            "シェル能力の無い FS ではどの FS でもプロパティを開いてはならない: pane={:?} local={:?}",
            pane_fs.get_calls(),
            local_fs.get_calls()
        );
    }

    /// #1123: プロパティシートの起動に失敗したら握り潰さず通知する。
    ///
    /// `toast_manager` 未設定の状態では `ErrorPresenter` がダイアログへフォールバックするので、
    /// `MockDialogService` の記録で「通知が出たか」を観測できる。
    #[test]
    fn properties_failure_is_reported() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        pane_fs.set_error(
            PathBuf::from("C:\\a.txt"),
            "ShellExecuteExW failed".to_string(),
        );
        let (mut state, _local_fs, dialogs) = state_with_distinct_local_fs(pane_fs);
        focus_single_item(&mut state, file_item("a.txt", "C:\\a.txt"));

        FilePropertiesController::handle_show_file_properties(&mut state, 0, null_window());

        assert!(
            !dialogs.error_calls.lock().unwrap().is_empty(),
            "プロパティシートの起動失敗は通知されるべき"
        );
    }

    /// #1123: ツリーの `I` は**選択ノードの `VirtualPath` から解決した FS** で開く。
    ///
    /// テスト状態ではルーターのローカル FS がペイン FS なので、物理パスのノードはペイン FS へ
    /// 解決される。`services.file_system` が引かれていればこの assert が落ちる。
    #[test]
    fn tree_properties_uses_resolved_fs() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\dir"]).shell_actionable());
        let (mut state, local_fs, _dialogs) = state_with_distinct_local_fs(pane_fs.clone());
        select_single_tree_node(
            &mut state,
            VirtualPath::from_physical(PathBuf::from("C:\\dir")),
            file_item("dir", "C:\\dir"),
        );

        FilePropertiesController::handle_show_tree_properties(&mut state, null_window());

        assert_eq!(
            shown_properties(&pane_fs),
            vec![PathBuf::from("C:\\dir")],
            "ツリーノードの FS でプロパティを開くべき"
        );
        assert!(
            shown_properties(&local_fs).is_empty(),
            "ローカル FS を引いてはならない: {:?}",
            local_fs.get_calls()
        );
    }

    /// #1123: IPC `ShowItemProperties` も引数のパスから解決した FS で開く。
    #[test]
    fn arg_properties_uses_resolved_fs() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\a.txt"]).shell_actionable());
        let (mut state, local_fs, _dialogs) = state_with_distinct_local_fs(pane_fs.clone());

        FilePropertiesController::handle_show_arg_properties(
            &mut state,
            Path::new("C:\\a.txt"),
            null_window(),
        );

        assert_eq!(
            shown_properties(&pane_fs),
            vec![PathBuf::from("C:\\a.txt")],
            "引数パスから解決した FS でプロパティを開くべき"
        );
        assert!(
            shown_properties(&local_fs).is_empty(),
            "ローカル FS を引いてはならない: {:?}",
            local_fs.get_calls()
        );
    }
}
