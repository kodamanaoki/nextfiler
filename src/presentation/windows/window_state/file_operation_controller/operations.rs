use super::FileOperationController;
use super::context::OperationContext;
use crate::domain::drop_target::is_redundant_transfer;
use crate::domain::file_system::is_same_filesystem;
use crate::presentation::windows::window_state::FocusedPane;
use crate::presentation::windows::window_state::file_operation_logic::FileOperationLogic;
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::pane_controller::PaneController;
use crate::presentation::windows::window_state::state::WindowState;
use crate::presentation::windows::window_state::tree_controller::TreeController;
use crate::presentation::windows::window_state::undo_controller::{
    CreateKind, OperationRecord, UndoController,
};
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;

impl FileOperationController {
    pub(super) fn with_job_manager<F>(state: &mut WindowState, f: F)
    where
        F: FnOnce(
            &crate::application::job_manager::JobManager,
        ) -> Option<crate::application::job_manager::JobId>,
    {
        Self::with_job_manager_recorded(state, None, f);
    }

    /// `with_job_manager` に加えて、可逆操作の場合は Undo 履歴へ前向きレコードを登録する版（#541）。
    /// `record` が `Some` のとき、採番された `JobId` に `Forward` 文脈で紐付け、完了成功で
    /// `undo_stack` へ昇格させる。
    pub(super) fn with_job_manager_recorded<F>(
        state: &mut WindowState,
        record: Option<OperationRecord>,
        f: F,
    ) where
        F: FnOnce(
            &crate::application::job_manager::JobManager,
        ) -> Option<crate::application::job_manager::JobId>,
    {
        // 投入直前にセットされた操作ラベルを取り出し、採番された JobId に紐付ける。
        let label = state.ui.current_op_label.take();
        let job_id = state.services.job_manager.as_ref().and_then(f);
        if let Some(id) = job_id {
            state.ui.processing_tasks_count += 1;
            if let Some(label) = label {
                state.ui.pending_op_labels.insert(id, label);
            }
            if let Some(record) = record {
                UndoController::register_forward(state, id, record);
            }
            PaneController::update_status_bar(state);
            // 表示中ダイアログがあれば、増えた残り件数を反映する。
            Self::refresh_active_dialog_label(state);
        }
    }

    /// copy/move を投入し、Undo 基盤（#560）へ `ForwardTransfer` 文脈を登録する。
    /// 完了通知の実宛先（`TransferUndoInfo`）と突き合わせて可逆なら Copy/Move を記録する。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn submit_transfer(
        state: &mut WindowState,
        is_move: bool,
        paths: Vec<PathBuf>,
        names: Vec<String>,
        src_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        target_dir: PathBuf,
        dest_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        window: HWND,
    ) {
        let label = state.ui.current_op_label.take();
        // move の Undo の戻し先となる「コピー元ディレクトリ」を捕捉する（#542）。ListView 選択は
        // 現在ディレクトリの子、TreeView 選択はノード自身が対象でその親が戻し先になるため、
        // 選択経路を見て決める（`source_parent_dir`）。FS 境界形（GD は実フォルダ ID）で保持する。
        let active_index = state.ui.pane_manager.active_pane_index;
        let current_path = state.ui.pane_manager.panes[active_index]
            .get_current_path()
            .clone();
        let tree_selected = TreeController::get_tree_selected_vpath(state);
        let src_dir =
            crate::presentation::windows::window_state::undo_controller::source_parent_dir(
                state.ui.layout_state.last_focused_pane,
                &current_path,
                tree_selected.as_ref(),
            );
        let pending =
            crate::presentation::windows::window_state::undo_controller::PendingTransfer {
                is_move,
                src_fs: src_fs.clone(),
                dest_fs: dest_fs.clone(),
                dest_dir: target_dir.clone(),
                src_dir,
            };
        let job_id = state.services.job_manager.as_ref().and_then(|jm| {
            if is_move {
                jm.request_move_items(paths, names, src_fs, target_dir, dest_fs, Some(window))
            } else {
                jm.request_copy_items(paths, names, src_fs, target_dir, dest_fs, Some(window))
            }
        });
        if let Some(id) = job_id {
            state.ui.processing_tasks_count += 1;
            if let Some(label) = label {
                state.ui.pending_op_labels.insert(id, label);
            }
            UndoController::register_forward_transfer(state, id, pending);
            PaneController::update_status_bar(state);
            Self::refresh_active_dialog_label(state);
        }
    }

    /// delete を投入し、Undo 基盤（#563）へ `ForwardDelete` 文脈を登録する。完了通知の
    /// ごみ箱内パス（`TransferUndoInfo`）と突き合わせて、捕捉できた削除のみ可逆 Delete を記録する。
    pub(super) fn submit_delete(
        state: &mut WindowState,
        paths: Vec<PathBuf>,
        names: Vec<String>,
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        window: HWND,
    ) {
        let label = state.ui.current_op_label.take();
        let pending = crate::presentation::windows::window_state::undo_controller::PendingDelete {
            fs: active_fs.clone(),
            paths: paths.clone(),
            names: names.clone(),
        };
        let job_id = state
            .services
            .job_manager
            .as_ref()
            .and_then(|jm| jm.request_delete_items(paths, names, active_fs, Some(window)));
        if let Some(id) = job_id {
            state.ui.processing_tasks_count += 1;
            if let Some(label) = label {
                state.ui.pending_op_labels.insert(id, label);
            }
            UndoController::register_forward_delete(state, id, pending);
            PaneController::update_status_bar(state);
            Self::refresh_active_dialog_label(state);
        }
    }

    pub(super) fn get_selected_paths(state: &WindowState) -> Vec<PathBuf> {
        match state.ui.layout_state.last_focused_pane {
            FocusedPane::TreeView => {
                if let Some(path) = TreeController::get_tree_selected_path(state) {
                    vec![path]
                } else {
                    vec![]
                }
            }
            FocusedPane::ListView => state.ui.pane_manager.panes
                [state.ui.pane_manager.active_pane_index]
                .get_selected_paths(),
        }
    }

    /// 選択中アイテムの (path, 表示名) ペアを返す。表示名はパス由来ではなく実名
    /// (`FileItem.name` / ツリーノードのテキスト) を保持するため、`gdrive://{id}` のように
    /// パスと表示名が一致しない FS でも確認ダイアログ等に実名を表示できる。
    pub(super) fn get_selected_items(state: &WindowState) -> Vec<(PathBuf, String)> {
        match state.ui.layout_state.last_focused_pane {
            FocusedPane::TreeView => {
                if let Some(item) = TreeController::get_tree_selected_path_with_name(state) {
                    vec![item]
                } else {
                    vec![]
                }
            }
            FocusedPane::ListView => state.ui.pane_manager.panes
                [state.ui.pane_manager.active_pane_index]
                .get_selected_items(),
        }
    }

    pub fn handle_create_dir(state: &mut WindowState, window: HWND) {
        let ctx = OperationContext::from_state(state);
        let active_idx = state.ui.pane_manager.active_pane_index;
        let current_path = state.ui.pane_manager.panes[active_idx]
            .get_current_path()
            .to_path_buf();
        let title = crate::fl!("toolbar-mkdir");

        if let Some(new_name) = ctx
            .dialog_service
            .show_input_dialog(
                window,
                &title,
                "",
                ctx.history,
                ctx.font,
                ctx.history_manager,
                ctx.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_input_dialog failed: {}", e);
                None
            })
        {
            let new_path = current_path.join(&new_name);
            let record = OperationRecord::Create {
                fs: ctx.active_fs.clone(),
                created: new_path.clone(),
                name: new_name.clone(),
                kind: CreateKind::Dir,
            };
            Self::with_job_manager_recorded(state, Some(record), |fs| {
                fs.request_create_dir(new_path, ctx.active_fs, Some(window))
            });
        }
        LayoutController::restore_focus(state);
    }

    pub fn handle_create_file(state: &mut WindowState, active_idx: usize) {
        let pane = &state.ui.pane_manager.panes[active_idx];
        let current_path = pane.get_current_path().to_path_buf();
        let active_fs = pane.get_current_fs();
        // 一意名を投入前に解決し、生成パスを確定させる（Undo が生成物を特定できるようにする。#541）。
        let name = {
            let fs = active_fs.clone();
            let parent = current_path.clone();
            FileOperationLogic::resolve_new_file_name(move |n| fs.exists(&parent.join(n)))
        };
        let created = current_path.join(&name);
        let record = OperationRecord::Create {
            fs: active_fs.clone(),
            created,
            name: name.clone(),
            kind: CreateKind::File {
                parent: current_path.clone(),
            },
        };
        Self::with_job_manager_recorded(state, Some(record), |fs| {
            fs.request_create_file(current_path, name, active_fs)
        });
    }

    pub fn handle_delete_path(state: &mut WindowState, path: PathBuf, window: HWND) {
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        Self::handle_delete_paths_direct(state, vec![(path, name)], window);
    }

    pub fn handle_delete_paths(state: &mut WindowState, window: HWND) {
        let items = Self::get_selected_items(state);
        Self::handle_delete_paths_direct(state, items, window);
    }

    pub fn handle_delete_paths_direct(
        state: &mut WindowState,
        items: Vec<(PathBuf, String)>,
        window: HWND,
    ) {
        if items.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }

        let active_fs =
            state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index].get_current_fs();

        let names: Vec<String> = items.iter().map(|(_, name)| name.clone()).collect();

        let h_font = state.ui.theme_state.h_font.unwrap_or_default();
        let dialog_service = state.services.dialog_service.clone();
        if !dialog_service.show_delete_confirm_dialog(window, &names, h_font) {
            LayoutController::restore_focus(state);
            return;
        }

        let paths: Vec<PathBuf> = items.into_iter().map(|(path, _)| path).collect();
        state.ui.current_op_label = Some(crate::fl!("progress-operation-delete"));
        // Delete の Undo（#563）。完了時にごみ箱内パスの捕捉結果と突き合わせて Delete レコードを
        // 確定するため、投入時は元 paths/names を `ForwardDelete` 文脈として登録する。
        Self::submit_delete(state, paths, names, active_fs, window);
        LayoutController::restore_focus(state);
    }

    pub fn handle_rename_path(state: &mut WindowState, window: HWND) {
        let items = Self::get_selected_items(state);
        if items.len() != 1 {
            LayoutController::restore_focus(state);
            return;
        }
        let (path, current_name) = items.into_iter().next().unwrap();

        let ctx = OperationContext::from_state(state);

        if let Some(new_name) = ctx
            .dialog_service
            .show_rename_dialog(
                window,
                &current_name,
                ctx.history,
                ctx.font,
                ctx.history_manager.clone(),
                ctx.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_rename_dialog failed: {}", e);
                None
            })
        {
            let new_name_trimmed = new_name.trim();
            if new_name_trimmed.is_empty() || new_name_trimmed == current_name {
                LayoutController::restore_focus(state);
                return;
            }
            let new_name = new_name_trimmed.to_string();
            // 逆操作の宛先（リネーム後パス）。階層パス FS は親配下の new_name、それ以外（GD の
            // ように id を保つ FS）は元パスのまま。Undo は new_path を old_name へ戻す。
            let new_path = match path.parent() {
                Some(parent) => parent.join(&new_name),
                None => path.clone(),
            };
            let record = OperationRecord::Rename {
                fs: ctx.active_fs.clone(),
                old_path: path.clone(),
                old_name: current_name.clone(),
                new_path,
                new_name: new_name.clone(),
            };
            Self::with_job_manager_recorded(state, Some(record), |fs| {
                fs.request_rename(path, new_name, ctx.active_fs, Some(window))
            });
        }
        LayoutController::restore_focus(state);
    }

    pub fn handle_transfer_paths(state: &mut WindowState, window: HWND, is_move: bool) {
        // 進捗ダイアログに実名を出すため、パスだけでなく表示名も取得する（#467）。
        let items = Self::get_selected_items(state);
        if items.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        let paths: Vec<PathBuf> = items.iter().map(|(p, _)| p.clone()).collect();
        let names: Vec<String> = items.iter().map(|(_, n)| n.clone()).collect();

        let active_index = state.ui.pane_manager.active_pane_index;
        let active_fs = state.ui.pane_manager.panes[active_index].get_current_fs();

        let target_info = if state.ui.pane_manager.panes.len() > 1 {
            let target_index = if active_index == 0 { 1 } else { 0 };
            let vp = state.ui.pane_manager.panes[target_index].get_current_path();
            let target_dir = match vp {
                crate::domain::virtual_path::VirtualPath::SharePoint { url } => PathBuf::from(url),
                _ => vp.to_path_buf(),
            };
            Some((
                target_dir,
                state.ui.pane_manager.panes[target_index].get_current_fs(),
            ))
        } else {
            // 1ペインモード: ダイアログを表示
            let ctx = OperationContext::from_state(state);
            let title = if is_move {
                crate::fl!("toolbar-move")
            } else {
                crate::fl!("toolbar-copy")
            };
            let current_path = state.ui.pane_manager.panes[active_index]
                .get_current_path()
                .to_input_default();

            if let Some(dest_path_str) = ctx
                .dialog_service
                .show_input_dialog(
                    window,
                    &title,
                    &current_path,
                    ctx.history,
                    ctx.font,
                    ctx.history_manager,
                    ctx.registered_folder_manager,
                )
                .unwrap_or_else(|e| {
                    log::error!("show_input_dialog failed: {}", e);
                    None
                })
            {
                let vp = crate::domain::virtual_path::VirtualPath::from_string(&dest_path_str);
                let dest_fs_result = state.ui.pane_manager.panes[active_index]
                    .active_tab_mut()
                    .navigator
                    .resolve_fs(&vp);

                match dest_fs_result {
                    Ok(dest_fs) => {
                        let target_dir = match vp {
                            crate::domain::virtual_path::VirtualPath::Physical(p) => p,
                            crate::domain::virtual_path::VirtualPath::SharePoint { url } => {
                                PathBuf::from(url)
                            }
                            crate::domain::virtual_path::VirtualPath::Archive {
                                internal_path,
                                ..
                            } => internal_path,
                            // GD は不透明 file_id ベース。FS 境界では gdrive:// 正規 URL ではなく
                            // 実 ID（末尾セグメント）を渡す必要がある。
                            gd @ crate::domain::virtual_path::VirtualPath::GoogleDrive {
                                ..
                            } => gd.to_path_buf(),
                            _ => PathBuf::from(dest_path_str),
                        };
                        Some((target_dir, dest_fs))
                    }
                    Err(e) => {
                        log::error!("Failed to resolve destination filesystem: {}", e);
                        None
                    }
                }
            } else {
                None
            }
        };

        if let Some((target_dir, dest_fs)) = target_info {
            // 全ての選択ファイルの親ディレクトリが宛先ディレクトリと一致し、ファイルシステムも同じ場合、早期終了
            if is_redundant_transfer(
                is_same_filesystem(active_fs.as_ref(), dest_fs.as_ref()),
                &paths,
                &target_dir,
            ) {
                LayoutController::restore_focus(state);
                return;
            }

            state.ui.current_op_label = Some(if is_move {
                crate::fl!("progress-operation-move")
            } else {
                crate::fl!("progress-operation-copy")
            });
            Self::submit_transfer(
                state, is_move, paths, names, active_fs, target_dir, dest_fs, window,
            );
        }
        LayoutController::restore_focus(state);
    }

    pub fn handle_transfer_to_registered_folder(
        state: &mut WindowState,
        window: HWND,
        is_move: bool,
    ) {
        // 進捗ダイアログに実名を出すため、パスだけでなく表示名も取得する（#467）。
        let items = Self::get_selected_items(state);
        if items.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        let paths: Vec<PathBuf> = items.iter().map(|(p, _)| p.clone()).collect();
        let names: Vec<String> = items.iter().map(|(_, n)| n.clone()).collect();

        let active_index = state.ui.pane_manager.active_pane_index;
        let active_fs = state.ui.pane_manager.panes[active_index].get_current_fs();

        if state.services.registered_folder_manager.get().is_empty() {
            use crate::presentation::components::toast_notification::ToastOptions;
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-no-registered-folders"
                )));
            }
            LayoutController::restore_focus(state);
            return;
        }

        let h_font = state.ui.theme_state.h_font.unwrap_or_default();
        let manager = state.services.registered_folder_manager.clone();
        let dialog_service = state.services.dialog_service.clone();

        let action_label = Some(if is_move {
            crate::fl!("dialog-registered-folders-btn-move")
        } else {
            crate::fl!("dialog-registered-folders-btn-copy")
        });
        let (selected_path, _changed) =
            dialog_service.show_registered_folder_dialog(window, manager, h_font, action_label);

        let Some(dest_path_str) = selected_path else {
            LayoutController::restore_focus(state);
            return;
        };

        let vp = crate::domain::virtual_path::VirtualPath::from_string(&dest_path_str);
        let dest_fs_result = state.ui.pane_manager.panes[active_index]
            .active_tab_mut()
            .navigator
            .resolve_fs(&vp);

        match dest_fs_result {
            Ok(dest_fs) => {
                let target_dir = match vp {
                    crate::domain::virtual_path::VirtualPath::Physical(p) => p,
                    crate::domain::virtual_path::VirtualPath::SharePoint { url } => {
                        PathBuf::from(url)
                    }
                    crate::domain::virtual_path::VirtualPath::Archive { internal_path, .. } => {
                        internal_path
                    }
                    // GD は不透明 file_id ベース。FS 境界では gdrive:// 正規 URL ではなく
                    // 実 ID（末尾セグメント）を渡す必要がある。
                    gd @ crate::domain::virtual_path::VirtualPath::GoogleDrive { .. } => {
                        gd.to_path_buf()
                    }
                    _ => PathBuf::from(dest_path_str),
                };

                if is_redundant_transfer(
                    is_same_filesystem(active_fs.as_ref(), dest_fs.as_ref()),
                    &paths,
                    &target_dir,
                ) {
                    LayoutController::restore_focus(state);
                    return;
                }

                state.ui.current_op_label = Some(if is_move {
                    crate::fl!("progress-operation-move")
                } else {
                    crate::fl!("progress-operation-copy")
                });
                Self::submit_transfer(
                    state, is_move, paths, names, active_fs, target_dir, dest_fs, window,
                );
            }
            Err(e) => {
                log::error!("Failed to resolve destination filesystem: {}", e);
            }
        }

        LayoutController::restore_focus(state);
    }

    pub fn handle_duplicate_file(state: &mut WindowState, active_idx: usize, window: HWND) {
        let item = PaneController::get_focused_item(state, active_idx)
            .map(|item| (item.path.clone(), item.name.clone()));

        if let Some((path, name)) = item {
            // 複製先は「いま開いているフォルダー」。GD のフラット ID パス
            // (`gdrive://{id}`) では `src.parent()` が複製先を導けないため、
            // 現在ディレクトリを明示的に渡す。
            let dest_dir = state.ui.pane_manager.panes[active_idx]
                .get_current_path()
                .to_path_buf();
            Self::handle_duplicate_path(state, path, name, dest_dir, window);
        } else {
            LayoutController::restore_focus(state);
        }
    }

    pub fn handle_duplicate_path(
        state: &mut WindowState,
        path: PathBuf,
        display_name: String,
        dest_dir: PathBuf,
        window: HWND,
    ) {
        let ctx = OperationContext::from_state(state);
        // 一意名は実名 (`display_name`) と複製先フォルダーを基底に生成する。パス由来の
        // `file_name()` を使うと GD では既定名が file_id になるため避ける。
        let name_base = dest_dir.join(&display_name);
        let unique_name = FileOperationLogic::generate_unique_name(&name_base, |dir, name| {
            // ID ベース FS(GD) は resolve_existing で実体を引く。それ以外（パス/URL ベース）は
            // 合成パスの exists で確認する。job_manager の存在判定と同じ規約。
            match ctx.active_fs.as_writable() {
                Some(w) => match w.resolve_existing(dir, name) {
                    Ok(Some(_)) => true,
                    Ok(None) if !w.requires_create_before_write() => {
                        ctx.active_fs.exists(&dir.join(name))
                    }
                    _ => false,
                },
                None => ctx.active_fs.exists(&dir.join(name)),
            }
        });
        let title = crate::fl!("op-duplicate-title");

        if let Some(new_name) = ctx
            .dialog_service
            .show_input_dialog(
                window,
                title.as_str(),
                &unique_name,
                ctx.history,
                ctx.font,
                ctx.history_manager,
                ctx.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_input_dialog failed: {}", e);
                None
            })
            .filter(|name| name != &display_name && !name.is_empty())
        {
            state.ui.current_op_label = Some(crate::fl!("progress-operation-copy"));
            let created = dest_dir.join(&new_name);
            let record = OperationRecord::Create {
                fs: ctx.active_fs.clone(),
                created,
                name: new_name.clone(),
                kind: CreateKind::Duplicate {
                    source: path.clone(),
                    dest_dir: dest_dir.clone(),
                },
            };
            Self::with_job_manager_recorded(state, Some(record), |fs| {
                fs.request_duplicate_item(path, dest_dir, new_name, ctx.active_fs, Some(window))
            });
        }
        LayoutController::restore_focus(state);
    }

    pub fn handle_compress_paths(state: &mut WindowState, window: HWND) {
        let items = Self::get_selected_items(state);
        if items.is_empty() {
            return;
        }

        let active_idx = state.ui.pane_manager.active_pane_index;
        let current_path = state.ui.pane_manager.panes[active_idx]
            .get_current_path()
            .to_path_buf();
        let ctx = OperationContext::from_state(state);
        let title = crate::fl!("op-compress-title");

        // 既定名は先頭選択ファイルの実名 (`FileItem.name`) を基底にする。パス由来の
        // `file_name()` は GD では file_id になるため避ける。拡張子は除いて `<stem>.zip` とする。
        let base_name = std::path::Path::new(&items[0].1)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| items[0].1.clone());
        let default_name = base_name + ".zip";

        let paths: Vec<PathBuf> = items.into_iter().map(|(path, _)| path).collect();

        if let Some(archive_name) = ctx
            .dialog_service
            .show_input_dialog(
                window,
                title.as_str(),
                &default_name,
                ctx.history,
                ctx.font,
                ctx.history_manager,
                ctx.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_input_dialog failed: {}", e);
                None
            })
            .filter(|name| !name.is_empty())
        {
            Self::with_job_manager(state, |fs| {
                let archive_path = current_path.join(archive_name);
                fs.request_compress_items(paths, ctx.active_fs.clone(), archive_path, ctx.active_fs)
            });
        }
        LayoutController::restore_focus(state);
    }

    pub fn handle_extract_paths(state: &mut WindowState, window: HWND) {
        let paths = Self::get_selected_paths(state);
        if paths.len() != 1 {
            LayoutController::restore_focus(state);
            return;
        }
        let path = paths[0].clone();

        let active_idx = state.ui.pane_manager.active_pane_index;
        let current_path = state.ui.pane_manager.panes[active_idx]
            .get_current_path()
            .to_input_default();
        let ctx = OperationContext::from_state(state);
        let title = crate::fl!("toolbar-unpack");

        if let Some(dest_path_str) = ctx
            .dialog_service
            .show_input_dialog(
                window,
                title.as_str(),
                &current_path,
                ctx.history,
                ctx.font,
                ctx.history_manager,
                ctx.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_input_dialog failed: {}", e);
                None::<String>
            })
            .filter(|p| !p.is_empty())
        {
            let vp = crate::domain::virtual_path::VirtualPath::from_string(&dest_path_str);
            let dest_fs_result = state.ui.pane_manager.panes[active_idx]
                .active_tab_mut()
                .navigator
                .resolve_fs(&vp);

            match dest_fs_result {
                Ok(dest_fs) => {
                    let dest_path = match vp {
                        crate::domain::virtual_path::VirtualPath::Physical(p) => p,
                        crate::domain::virtual_path::VirtualPath::SharePoint { url } => {
                            PathBuf::from(url)
                        }
                        crate::domain::virtual_path::VirtualPath::Archive {
                            internal_path, ..
                        } => internal_path,
                        // GD は不透明 file_id ベース。FS 境界では gdrive:// 正規 URL ではなく
                        // 実 ID（末尾セグメント）を渡す必要がある。
                        gd @ crate::domain::virtual_path::VirtualPath::GoogleDrive { .. } => {
                            gd.to_path_buf()
                        }
                        _ => PathBuf::from(dest_path_str),
                    };
                    Self::with_job_manager(state, |fs| {
                        fs.request_extract_items(path, ctx.active_fs, dest_path, dest_fs)
                    });
                }
                Err(e) => {
                    log::error!("Failed to resolve destination filesystem: {}", e);
                }
            }
        }
        LayoutController::restore_focus(state);
    }

    pub fn handle_file_op_cancel(
        state: &mut WindowState,
        id: crate::application::job_manager::JobId,
    ) {
        if let Some(jm) = state.services.job_manager.as_ref() {
            jm.request_cancel(id);
        }
    }

    pub fn handle_restore_items(state: &mut WindowState, window: HWND) {
        let paths = Self::get_selected_paths(state);
        if paths.is_empty() {
            return;
        }

        let active_idx = state.ui.pane_manager.active_pane_index;
        let active_fs = state.ui.pane_manager.panes[active_idx].get_current_fs();

        if let Some(shell_fs) = active_fs.as_shell_actionable()
            && let Err(e) = shell_fs.restore_items(&paths, Some(window.0 as isize))
        {
            let title = crate::fl!("error-title-with-op", opname = "restore");
            crate::presentation::error_notification::ErrorPresenter::show_error(
                state.services.dialog_service.as_ref(),
                Some(window),
                &title,
                &e,
            );
        }

        Self::refresh_ui_after_op(state, window);
    }
}
