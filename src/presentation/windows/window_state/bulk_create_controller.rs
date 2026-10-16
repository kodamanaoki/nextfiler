//! ファイル一括作成（#2678）のコマンド本体。
//!
//! 流れ:
//!
//! 1. [`start`](BulkCreateController::start) — 作成先がローカルの物理フォルダーか確かめ、
//!    種類の一覧と既にある名前を押した時点で確定して [`ModalDialogKind::BulkCreateFiles`] を投函する。
//! 2. [`open`](BulkCreateController::open)（配送先）— ダイアログ → 投入。
//! 3. [`show_outcome`](BulkCreateController::show_outcome) — 作った件数と失敗をトーストに出す。
//!
//! 名前の組み立て・判定は [`bulk_create`](crate::application::bulk_create)、作成は
//! `CreateFilesFromTemplateJob`、取り消しは `OperationRecord::CreateFiles` が持つ。ここは
//! 「どこなら受け付けるか」「ダイアログをどう挟むか」「履歴と結果の受け皿をどう登録するか」だけ。

use super::{FileOperationController, OpLabel, WindowState, popup_host};
use crate::application::bulk_create::ExistingNames;
use crate::application::job_manager::{CreateFilesOutcome, JobId};
use crate::domain::FileSystem;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::dialogs::bulk_create_dialog::{
    BulkCreateChoice, BulkCreateKind, BulkCreateRequest,
};
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::op_label::summarize_targets;
use crate::presentation::windows::window_state::undo_controller::{
    JobHistoryContext, PendingCreateFiles,
};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;

/// 押した時点で確定した作成の材料（[`ModalDialogKind::BulkCreateFiles`] が運ぶ）。
///
/// **作成先はここで確定させて値で運ぶ**。配送までにペインが移動しても、作るのは押したときの
/// フォルダー（チェックサム作成 #1391 と同じ作法）。
pub struct BulkCreateModal {
    pub dialog: BulkCreateRequest,
    pub fs: Arc<dyn FileSystem>,
    /// 作成先（ペインの現在地の FS 境界パス）。
    pub parent: PathBuf,
}

pub struct BulkCreateController;

impl BulkCreateController {
    /// `IDM_FILE_BULK_CREATE` の本体。
    ///
    /// **ローカルの物理フォルダーでなければダイアログを出す前に断る**。メニュー・パレットの
    /// 淡色は `needs_local_folder` で効くが、`[keybindings]` のキーはそこを通らない
    /// （テンプレートからの新規作成 #884 と同じ二重の関門）。
    pub fn start(state: &mut WindowState, window: HWND, pane_index: usize) {
        match Self::create_modal(state, pane_index) {
            Some(kind) => {
                post_app_message(window, AppMessage::ShowModalDialog(kind));
            }
            None => {
                if let Some(toast) = &mut state.ui.toast_manager {
                    toast.show(ToastOptions::warning(crate::fl!(
                        "toast-bulk-create-local-only"
                    )));
                }
            }
        }
    }

    /// 投函する材料を組む。作れない場所なら `None`。
    pub(crate) fn create_modal(state: &WindowState, pane_index: usize) -> Option<ModalDialogKind> {
        if !FileOperationController::local_physical_dest_ok(state, pane_index) {
            return None;
        }
        let pane = &state.ui.pane_manager.panes[pane_index];
        // 既にある名前は**フィルター前の全項目**から採る（即時フィルターで隠れているだけの
        // 項目を「無い」と判定しない。フォルダー比較 #861 と同じ）。I/O はしない——作成先には
        // SMB の共有も含まれ、名前ごとに `exists` を叩くと UI が止まる。一覧に現れていない既存
        // （非表示の属性を隠す設定など）はジョブの排他的な作成が既存を変えずに失敗へ数える。
        // 大文字小文字は区別しない（作成先はローカルの物理フォルダーに限っている）。
        let mut names: Vec<String> = Vec::new();
        if let Some(view) = pane.active_tab().list_view.as_ref() {
            view.for_each_unfiltered_item(&mut |item| names.push(item.name.clone()));
        }
        Some(ModalDialogKind::BulkCreateFiles {
            request: Box::new(BulkCreateModal {
                dialog: BulkCreateRequest {
                    kinds: Self::kinds(),
                    existing: ExistingNames::from_names(names),
                },
                fs: pane.get_current_fs(),
                parent: pane.get_current_path().fs_boundary_path(),
            }),
        })
    }

    /// 種類の選択肢。先頭は空ファイル、続いて「新規作成」と同じテンプレート一覧（同じ並び）。
    fn kinds() -> Vec<BulkCreateKind> {
        let mut kinds = vec![BulkCreateKind {
            label: crate::fl!("bulk-create-kind-empty"),
            stem: crate::fl!("bulk-create-empty-stem"),
            template: None,
        }];
        kinds.extend(
            crate::infrastructure::shell_new::templates()
                .iter()
                .map(|t| BulkCreateKind {
                    label: format!("{} ({})", t.display_name, t.extension),
                    stem: FileOperationController::template_stem(t),
                    template: Some(t.clone()),
                }),
        );
        kinds
    }

    /// ダイアログを出し、確定したらジョブを投入する
    /// （[`ModalDialogKind::BulkCreateFiles`] の配送先）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）:
    /// 1. **開く前**——フォントとサービスを**値で**取る。
    /// 2. **モーダル中**——借用ゼロ。
    /// 3. **閉じた後**——取り直して投入する。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn open(window: HWND, modal: BulkCreateModal) {
        // --- 1. 開く前 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let h_font = state.ui.theme_state.ui_font.unwrap_or_default();
        let dialog_service = state.services.dialog_service.clone();

        // --- 2. モーダル中: `WindowState` の借用はゼロ ---
        let choice = dialog_service.show_bulk_create_dialog(window, &modal.dialog, h_font);

        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if let Some(choice) = choice {
            Self::submit(state, modal, choice);
        }
        LayoutController::restore_focus(state);
    }

    /// 作成ジョブを投入し、履歴（`ForwardCreateFiles`）と結果の受け皿を同じ `JobId` で登録する。
    pub(crate) fn submit(
        state: &mut WindowState,
        modal: BulkCreateModal,
        choice: BulkCreateChoice,
    ) -> Option<JobId> {
        let outcome = Arc::new(Mutex::new(CreateFilesOutcome::default()));
        let outcome_for_job = outcome.clone();
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-bulk-create"))
                .with_target(summarize_targets(&choice.names, None)),
        );
        let pending = PendingCreateFiles {
            fs: modal.fs,
            parent: modal.parent.clone(),
            template: choice.template.clone(),
        };
        let job_id = FileOperationController::with_job_manager_history(
            state,
            Some(JobHistoryContext::ForwardCreateFiles(pending)),
            |jm| {
                jm.request_create_files_from_template(
                    choice.template,
                    modal.parent,
                    choice.names,
                    outcome_for_job,
                )
            },
        );
        if let Some(id) = job_id {
            state.ui.pending_create_files.insert(id, outcome);
        }
        job_id
    }

    /// 完了トースト。失敗が無ければ作成数を情報で、あればエラー寄りのトーストで最初の失敗と
    /// その理由を知らせる（一括フォルダー作成と同じ形）。キャンセルで何も作っていなければ出さない。
    pub fn show_outcome(state: &mut WindowState, outcome: &CreateFilesOutcome) {
        let options = match outcome.failed.first() {
            None if outcome.created == 0 => return,
            None => ToastOptions::info(crate::fl!(
                "toast-bulk-create-done",
                created = outcome.created
            )),
            Some((first, reason)) => ToastOptions::error(crate::fl!(
                "toast-bulk-create-partial",
                created = outcome.created,
                failed = outcome.failed.len(),
                first = first.as_str(),
                reason = reason.as_str()
            )),
        };
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(options);
        }
    }
}
