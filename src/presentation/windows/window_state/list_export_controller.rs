//! 一覧の CSV/TSV エクスポート（#1366）のコマンド本体。
//!
//! 流れ:
//!
//! 1. [`start`](ListExportController::start)（`export-list` の腕）— 押した時点の対象を確定し、
//!    [`ModalDialogKind::ExportList`] を投函する。
//! 2. [`open`](ListExportController::open)（配送先）— オプションダイアログ → 保存先の選択。
//! 3. [`submit`](ListExportController::submit) — `ExportListJob`（Concurrent レーン）を投入する。
//!    走査も書き出しも裏で行う（書き出し先が NAS だと UI スレッドを止めるため、再帰の有無に
//!    かかわらずジョブへ出す）。
//! 4. [`on_complete`](ListExportController::on_complete) — 完了通知で件数をトーストに出す。
//!
//! 行の整形は [`list_export`](crate::application::list_export)、走査と書き出しは
//! `ExportListJob` が持つ。ここは「何を対象にするか」「ダイアログをどう挟むか」だけを担う。

use super::{FileOperationController, OpLabel, WindowState, popup_host};
use crate::application::job_manager::{ExportOutcome, ExportTarget, JobId};
use crate::application::list_export::ExportOptions;
use crate::domain::error::AppError;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::dialogs::export_list_dialog::ExportDialogRequest;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;

/// 押した時点で確定した対象（[`ModalDialogKind::ExportList`] が運ぶ）。
pub struct ExportRequest {
    /// 書き出す行（表示順）。フォルダーの `source` は再帰で降りる手段で、引けないときは
    /// 全行 `None`（その場合 `dialog.recursion_available` が `false`）。
    pub targets: Vec<ExportTarget>,
    /// ダイアログに出す対象の素性。
    pub dialog: ExportDialogRequest,
}

/// 実行中の書き出しジョブの結果の受け皿と書き出し先。完了通知でこのエントリを引いて
/// トーストに出す。
pub struct PendingExportList {
    pub outcome: Arc<Mutex<ExportOutcome>>,
    pub dest: PathBuf,
}

pub struct ListExportController;

impl ListExportController {
    /// `IDM_TOOLS_EXPORT_LIST` の本体。書き出すものが 1 件も無ければ開かずトーストで返す
    /// （空のファイルを作るだけの操作になるため。#1467 と同じ判断）。
    ///
    /// **対象はここで確定させる。** 配送先で数え直すと、投函から配送までの間に挟まった列挙の
    /// 完了で**別の一覧**を書き出しうる（#1467 と同じ理由）。
    pub(crate) fn start(state: &mut WindowState, window: HWND, pane_index: usize) {
        match Self::export_modal(state, pane_index) {
            Some(kind) => {
                post_app_message(window, AppMessage::ShowModalDialog(kind));
            }
            None => {
                if let Some(toast) = &mut state.ui.toast_manager {
                    toast.show(ToastOptions::info(crate::fl!("toast-export-list-none")));
                }
            }
        }
    }

    /// 投函する材料を組む。書き出すものが無ければ `None`。
    ///
    /// 配送先は `DialogService` 越しにしか開かないので足場から回せるが、対象の決め方（チェック
    /// か全行か・`..` を落とす・再帰の手段）はここで閉じているので、入口のテストはここを叩く。
    ///
    /// 再帰で降りる手段（FS とその FS 上のパス）はフォルダーにだけ付ける。通常の一覧と検索結果は
    /// ペインの現在 FS（検索結果は基底 FS が 1 つ——`selection_transfer_sources` と同じ扱い）、
    /// 横断集約一覧（`pinned://` / `tag://`）は項目ごとに `Navigator::resolve_fs` で引く。
    /// **1 件でも引けなければ再帰そのものを無効にする**——引けた分だけ降りると、利用者が選んだ
    /// うちの一部のフォルダーだけが黙って中身抜きになる。
    pub(crate) fn export_modal(
        state: &mut WindowState,
        pane_index: usize,
    ) -> Option<ModalDialogKind> {
        let pane = state.ui.pane_manager.panes.get_mut(pane_index)?;
        let (items, from_checked) = pane.active_tab().list_view.as_ref()?.export_targets();
        if items.is_empty() {
            return None;
        }
        let current = pane.get_current_path().clone();
        let cross_fs = crate::application::navigator::is_cross_fs_listing(&current);
        let pane_fs = pane.get_current_fs();

        let mut recursion_available = true;
        let mut targets = Vec::with_capacity(items.len());
        for item in items {
            let vpath = VirtualPath::from_string(&item.path.to_string_lossy());
            let display_path = crate::presentation::itemviews::clipboard::path_text::path_text(
                &vpath,
                item.is_dir(),
                item.subkind,
            );
            let source = if !item.is_dir() {
                None
            } else if cross_fs {
                match pane.active_tab_mut().navigator.resolve_fs(&vpath) {
                    Ok(fs) => Some((fs, vpath.fs_boundary_path())),
                    Err(e) => {
                        log::warn!(
                            "一覧エクスポート: 横断集約一覧の項目 {} の FS を解決できない: {e}",
                            item.name
                        );
                        recursion_available = false;
                        None
                    }
                }
            } else {
                Some((pane_fs.clone(), item.path.clone()))
            };
            targets.push(ExportTarget {
                item,
                item_display_path: display_path,
                source,
            });
        }
        if !recursion_available {
            for target in &mut targets {
                target.source = None;
            }
        }
        let has_dirs = targets.iter().any(|t| t.item.is_dir());
        let dialog = ExportDialogRequest {
            item_count: targets.len(),
            from_checked,
            has_dirs,
            recursion_available,
        };
        Some(ModalDialogKind::ExportList {
            request: Box::new(ExportRequest { targets, dialog }),
        })
    }

    /// オプションダイアログと保存先の選択を出し、確定したらジョブを投入する
    /// （[`ModalDialogKind::ExportList`] の配送先）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）:
    /// 1. **開く前**——フォントとサービスを**値で**取る。
    /// 2. **モーダル中**——借用ゼロ（オプションダイアログと `IFileDialog::Show` の 2 つ）。
    /// 3. **閉じた後**——取り直して投入する。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn open(window: HWND, request: ExportRequest) {
        // --- 1. 開く前 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let h_font = state.ui.theme_state.ui_font.unwrap_or_default();
        let dialog_service = state.services.dialog_service.clone();

        // --- 2. モーダル中: `WindowState` の借用はゼロ ---
        let chosen = dialog_service
            .show_export_list_dialog(window, &request.dialog, &ExportOptions::default(), h_font)
            .and_then(|options| {
                dialog_service
                    .choose_export_list_path(window, options.format)
                    .map(|dest| (options, dest))
            });

        // --- 3. 閉じた後: 取り直してから続きをやる ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if let Some((options, dest)) = chosen {
            Self::submit(state, request, options, dest);
        }
        LayoutController::restore_focus(state);
    }

    /// 書き出しジョブを投入し、完了で引く受け皿を控える。
    pub(crate) fn submit(
        state: &mut WindowState,
        request: ExportRequest,
        options: ExportOptions,
        dest: PathBuf,
    ) -> Option<JobId> {
        let outcome = Arc::new(Mutex::new(ExportOutcome::default()));
        let outcome_for_job = outcome.clone();
        let target_label = dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-export-list")).with_target(target_label),
        );
        let dest_for_job = dest.clone();
        // Undo 文脈は登録しない（既存の実体は変えず、書き出したファイルは利用者が選んだ成果物）。
        let job_id = FileOperationController::with_job_manager_history(state, None, |jm| {
            Some(jm.request_export_list(request.targets, options, dest_for_job, outcome_for_job))
        });
        if let Some(id) = job_id {
            state
                .ui
                .pending_export_list
                .insert(id, PendingExportList { outcome, dest });
        }
        job_id
    }

    /// 書き出しジョブの完了で件数を知らせる。
    ///
    /// 成功のときだけ出す——失敗はエラー通知（汎用経路）が、キャンセルは利用者の意思が
    /// 表している。読めなかったフォルダーがあれば、その数を添えた警告にする（書き出した
    /// ファイルは読めた分だけの**不完全な一覧**で、それを黙って成功と言ってはいけない）。
    pub fn on_complete(
        state: &mut WindowState,
        pending: PendingExportList,
        result: &Result<(), AppError>,
    ) {
        if result.is_err() {
            return;
        }
        let outcome = pending
            .outcome
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let file = pending
            .dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let toast = if outcome.unreadable > 0 {
            ToastOptions::warning(crate::fl!(
                "toast-export-list-partial",
                count = outcome.rows,
                file = file,
                unreadable = outcome.unreadable
            ))
        } else {
            ToastOptions::info(crate::fl!(
                "toast-export-list-done",
                count = outcome.rows,
                file = file
            ))
        };
        if let Some(manager) = &mut state.ui.toast_manager {
            manager.show(toast);
        }
    }
}
