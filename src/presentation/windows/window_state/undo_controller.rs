//! Undo/Redo コマンドスタック基盤（Issue #541 / T5-1）。
//!
//! 設計方針: **すべてのファイル操作を統一履歴 (`undo_stack`) に記録**し、そのうち
//! **逆操作が定義済みのエントリだけ Undo 可能**とする。これにより、今後 reverse 実装を
//! 増やすだけで Undo 可能範囲を拡張でき、スタック構造を作り直す必要がない。
//!
//! Phase 1 では Rename / Create(dir/file/duplicate) / Delete のみ reverse を実装する。
//! Copy/Move/Compress/Extract/属性/timestamp は記録のみ（`OperationRecord::Opaque`）で
//! `undo_action()` が `None` を返すため、現状は Undo 対象にならない（データを壊さない）。
//!
//! クラウド FS は本 Issue ではスコープ外のため、可逆性をごみ箱能力
//! (`ShellActionFileSystem`) の有無で判定し、ローカル FS のみ Undo 可能にする。

use super::WindowState;
use super::pane_controller::PaneController;
use crate::application::job_manager::{JobId, JobManager};
use crate::domain::FileSystem;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

/// `Create` レコードが「どの前向き操作で生成されたか」を保持し、Redo（再適用）に使う。
/// Undo（取り消し）はいずれも `created` の削除（ごみ箱送り）で共通。
#[derive(Clone)]
pub enum CreateKind {
    /// `create_dir(created)` で再生成。
    Dir,
    /// `create_file(parent, name)` で再生成。
    File { parent: PathBuf },
    /// `duplicate_item(source, dest_dir, name)` で再生成。
    Duplicate { source: PathBuf, dest_dir: PathBuf },
}

/// すべてのファイル操作を記録する統一履歴レコード。
///
/// `undo_action`/`redo_action` 相当の逆操作・再適用は [`UndoController`] が種別ごとに
/// JobManager へ投入する。`is_undoable` が `false` のレコードは記録されるだけで Undo されない。
#[derive(Clone)]
pub enum OperationRecord {
    /// リネーム。Undo = `new_path` を `old_name` へ戻す。Redo = `old_path` を `new_name` へ。
    Rename {
        fs: Arc<dyn FileSystem>,
        old_path: PathBuf,
        old_name: String,
        new_path: PathBuf,
        new_name: String,
    },
    /// 生成（create_dir / create_file / duplicate）。Undo = `created` を削除（ごみ箱）。
    /// Redo = `kind` に応じて元の前向き操作を再実行する。
    Create {
        fs: Arc<dyn FileSystem>,
        created: PathBuf,
        name: String,
        kind: CreateKind,
    },
    /// 削除（ごみ箱送り）。Undo = `restore_items` で復元。Redo = 再度ごみ箱送り。
    Delete {
        fs: Arc<dyn FileSystem>,
        paths: Vec<PathBuf>,
        names: Vec<String>,
    },
    /// 記録のみ（現状 Undo 不可）。種別は `op_type` で保持し将来の reverse 実装で拡張する。
    Opaque { op_type: usize },
}

impl OperationRecord {
    /// このレコードが現在 Undo 可能か。
    ///
    /// Phase 1 では安全側に倒し、操作対象 FS がごみ箱（`ShellActionFileSystem`）を
    /// 持つ＝ローカル FS の場合のみ可逆とする。これにより Undo の削除（create/duplicate の
    /// 逆操作）が常にごみ箱送りになり、クラウド FS の永続削除を Undo 経由で引き起こさない。
    pub fn is_undoable(&self) -> bool {
        match self {
            OperationRecord::Rename { fs, .. } | OperationRecord::Create { fs, .. } => {
                fs.as_shell_actionable().is_some()
            }
            // Delete の Undo（ごみ箱からの復元）は、削除時にごみ箱内の新パスを捕捉する基盤が
            // 未実装のため Phase 1 では不可（元パスでは `ShellFileSystem::restore_items` が復元
            // できない）。記録は残し厳密逆順は保つ。真の delete-undo は #563 で対応する。
            OperationRecord::Delete { .. } => false,
            OperationRecord::Opaque { .. } => false,
        }
    }
}

/// 投入済みジョブ（`JobId`）が Undo/Redo 履歴のどの遷移に属するかを示す。
/// 完了通知受信時にこの文脈を見てスタック間でレコードを移動する。
pub enum JobHistoryContext {
    /// 通常の前向き操作。成功で `undo_stack` に push し、`redo_stack` をクリアする。
    Forward(OperationRecord),
    /// Undo の逆操作。成功で `redo_stack` へ、失敗で `undo_stack` へ戻す。
    Undo(OperationRecord),
    /// Redo の再適用。成功で `undo_stack` へ、失敗で `redo_stack` へ戻す。
    Redo(OperationRecord),
}

/// Undo/Redo の状態。`UIState` が 1 つ保持する。
#[derive(Default)]
pub struct UndoState {
    pub undo_stack: Vec<OperationRecord>,
    pub redo_stack: Vec<OperationRecord>,
    /// 投入中ジョブの履歴文脈。完了通知で参照して解決する。
    pub pending: HashMap<JobId, JobHistoryContext>,
}

impl UndoState {
    /// 完了したジョブの履歴文脈を解決し、成否に応じてスタック間でレコードを移動する。
    /// 当該ジョブが履歴に関与していれば（pending を消費したら）`true` を返す。無関係なら
    /// `false`（呼び出し側が非可逆操作の記録判断に使う）。WindowState を介さない純粋ロジック。
    pub fn apply_completion(&mut self, job_id: JobId, success: bool) -> bool {
        let Some(ctx) = self.pending.remove(&job_id) else {
            return false;
        };
        match ctx {
            JobHistoryContext::Forward(record) => {
                if success {
                    self.undo_stack.push(record);
                    // 新規前向き操作で redo 系列は無効化する（標準的な undo セマンティクス）。
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::Undo(record) => {
                if success {
                    self.redo_stack.push(record);
                } else {
                    // 逆操作が失敗したらレコードを undo スタックへ戻し、状態整合を保つ。
                    self.undo_stack.push(record);
                }
            }
            JobHistoryContext::Redo(record) => {
                if success {
                    self.undo_stack.push(record);
                } else {
                    self.redo_stack.push(record);
                }
            }
        }
        true
    }

    /// 非可逆な前向き操作（copy/move/compress/extract/属性/timestamp）を記録のみの
    /// `Opaque` として `undo_stack` に積む。これにより全操作が履歴に乗り、非可逆操作が
    /// 先頭にあるときの Undo は「何もしない」（厳密逆順を維持し、古い操作を飛び越えない）。
    fn record_opaque(&mut self, op_type: usize) {
        self.undo_stack.push(OperationRecord::Opaque { op_type });
        // 新規前向き操作なので redo 系列を無効化する。
        self.redo_stack.clear();
    }
}

/// Undo/Redo のコマンド投入・完了処理を担うコントローラ。
pub struct UndoController;

impl UndoController {
    /// 前向き操作の投入時にレコードを pending 登録する。`with_job_manager_recorded` 経由で
    /// 採番された `JobId` に紐付ける。完了成功で `undo_stack` へ昇格する。
    pub fn register_forward(state: &mut WindowState, job_id: JobId, record: OperationRecord) {
        state
            .ui
            .undo
            .pending
            .insert(job_id, JobHistoryContext::Forward(record));
    }

    /// 完了通知受信時の履歴解決。
    ///
    /// 1. 当該ジョブが前向き/Undo/Redo に関与していればスタック間でレコードを移動する。
    /// 2. 関与せず成功し、かつ変更系の非可逆操作（copy/move/compress/extract/属性/timestamp）
    ///    なら `Opaque` として記録する。これで全操作が履歴に乗り、厳密逆順が保たれる。
    pub fn handle_completion(
        state: &mut WindowState,
        job_id: JobId,
        op_type: usize,
        success: bool,
    ) {
        let consumed = state.ui.undo.apply_completion(job_id, success);
        if !consumed && success && Self::is_recordable_mutation(op_type) {
            state.ui.undo.record_opaque(op_type);
        }
    }

    /// 履歴に記録すべき非可逆な変更系操作か（可逆系 create/rename/delete/duplicate は
    /// pending 経由で記録されるためここには含めない）。
    fn is_recordable_mutation(op_type: usize) -> bool {
        use crate::presentation::constants::file_op as op;
        matches!(
            op_type,
            op::COPY_ITEMS
                | op::MOVE_ITEMS
                | op::COMPRESS_ITEMS
                | op::EXTRACT_ITEMS
                | op::CHANGE_ATTRIBUTES
                | op::UPDATE_TIMESTAMPS
        )
    }

    /// 直近の可逆操作を取り消す（Ctrl 相当の単一キー `Z`）。
    ///
    /// スタック先頭が非可逆（`is_undoable() == false`）または空の場合は何もしない
    /// （標準的な厳密逆順の undo を保ち、古い操作を飛び越えて取り消さない）。
    pub fn perform_undo(state: &mut WindowState, window: HWND) {
        match state.ui.undo.undo_stack.last() {
            Some(record) if record.is_undoable() => {}
            _ => return,
        }
        let record = state.ui.undo.undo_stack.pop().unwrap();
        Self::submit_reverse(state, window, record);
    }

    /// 直近に取り消した操作を再適用する（単一キー `Y`）。
    pub fn perform_redo(state: &mut WindowState, window: HWND) {
        match state.ui.undo.redo_stack.last() {
            Some(record) if record.is_undoable() => {}
            _ => return,
        }
        let record = state.ui.undo.redo_stack.pop().unwrap();
        Self::submit_forward(state, window, record);
    }

    /// レコードの逆操作を JobManager へ投入し、`Undo` 文脈で pending 登録する。
    fn submit_reverse(state: &mut WindowState, window: HWND, record: OperationRecord) {
        let hwnd = Some(window);
        let job_id = Self::with_jm(state, |jm| match &record {
            OperationRecord::Rename {
                fs,
                old_name,
                new_path,
                ..
            } => jm.request_rename(new_path.clone(), old_name.clone(), fs.clone(), hwnd),
            OperationRecord::Create {
                fs, created, name, ..
            } => {
                jm.request_delete_items(vec![created.clone()], vec![name.clone()], fs.clone(), hwnd)
            }
            OperationRecord::Delete { fs, paths, .. } => {
                jm.request_restore_items(paths.clone(), fs.clone(), hwnd)
            }
            OperationRecord::Opaque { .. } => None,
        });
        Self::finish_submit(
            state,
            job_id,
            JobHistoryContext::Undo(record),
            crate::fl!("progress-operation-undo"),
        );
    }

    /// レコードの前向き操作を再適用し、`Redo` 文脈で pending 登録する。
    fn submit_forward(state: &mut WindowState, window: HWND, record: OperationRecord) {
        let hwnd = Some(window);
        let job_id = Self::with_jm(state, |jm| match &record {
            OperationRecord::Rename {
                fs,
                old_path,
                new_name,
                ..
            } => jm.request_rename(old_path.clone(), new_name.clone(), fs.clone(), hwnd),
            OperationRecord::Create {
                fs,
                created,
                name,
                kind,
            } => match kind {
                CreateKind::Dir => jm.request_create_dir(created.clone(), fs.clone(), hwnd),
                CreateKind::File { parent } => {
                    jm.request_create_file(parent.clone(), name.clone(), fs.clone())
                }
                CreateKind::Duplicate { source, dest_dir } => jm.request_duplicate_item(
                    source.clone(),
                    dest_dir.clone(),
                    name.clone(),
                    fs.clone(),
                    hwnd,
                ),
            },
            OperationRecord::Delete { fs, paths, names } => {
                jm.request_delete_items(paths.clone(), names.clone(), fs.clone(), hwnd)
            }
            OperationRecord::Opaque { .. } => None,
        });
        Self::finish_submit(
            state,
            job_id,
            JobHistoryContext::Redo(record),
            crate::fl!("progress-operation-redo"),
        );
    }

    /// JobManager を借用してジョブ投入クロージャを実行する。未設定なら `None`。
    fn with_jm<F>(state: &WindowState, f: F) -> Option<JobId>
    where
        F: FnOnce(&JobManager) -> Option<JobId>,
    {
        state.services.job_manager.as_ref().and_then(f)
    }

    /// 投入結果を受けて処理中カウント・操作ラベル・pending 文脈を登録する。
    fn finish_submit(
        state: &mut WindowState,
        job_id: Option<JobId>,
        ctx: JobHistoryContext,
        label: String,
    ) {
        if let Some(id) = job_id {
            state.ui.processing_tasks_count += 1;
            state.ui.pending_op_labels.insert(id, label);
            state.ui.undo.pending.insert(id, ctx);
            PaneController::update_status_bar(state);
            crate::presentation::windows::window_state::FileOperationController::refresh_active_dialog_label(state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::mocks::file_system_mock::MockFileSystem;

    fn opaque() -> OperationRecord {
        OperationRecord::Opaque { op_type: 999 }
    }

    fn delete_record() -> OperationRecord {
        OperationRecord::Delete {
            fs: Arc::new(MockFileSystem::new(vec![])),
            paths: vec![PathBuf::from("C:\\a.txt")],
            names: vec!["a.txt".to_string()],
        }
    }

    #[test]
    fn forward_success_pushes_undo_and_clears_redo() {
        let mut s = UndoState::default();
        // 既存の redo 系列を用意し、前向き操作成功でクリアされることを確認する。
        s.redo_stack.push(opaque());
        let id = JobId::from_raw(1);
        s.pending.insert(id, JobHistoryContext::Forward(opaque()));

        s.apply_completion(id, true);

        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.redo_stack.is_empty());
        assert!(s.pending.is_empty());
    }

    #[test]
    fn forward_failure_records_nothing() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(2);
        s.pending.insert(id, JobHistoryContext::Forward(opaque()));

        s.apply_completion(id, false);

        assert!(s.undo_stack.is_empty());
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn undo_success_moves_to_redo() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(3);
        s.pending.insert(id, JobHistoryContext::Undo(opaque()));

        s.apply_completion(id, true);

        assert!(s.undo_stack.is_empty());
        assert_eq!(s.redo_stack.len(), 1);
    }

    #[test]
    fn undo_failure_restores_undo_stack() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(4);
        s.pending.insert(id, JobHistoryContext::Undo(opaque()));

        s.apply_completion(id, false);

        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn redo_success_moves_to_undo() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(5);
        s.pending.insert(id, JobHistoryContext::Redo(opaque()));

        s.apply_completion(id, true);

        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn unrelated_job_is_ignored() {
        let mut s = UndoState::default();
        let consumed = s.apply_completion(JobId::from_raw(42), true);
        assert!(!consumed);
        assert!(s.undo_stack.is_empty());
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn apply_completion_reports_consumed() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(7);
        s.pending.insert(id, JobHistoryContext::Forward(opaque()));
        assert!(s.apply_completion(id, true));
    }

    #[test]
    fn opaque_record_is_not_undoable() {
        assert!(!opaque().is_undoable());
    }

    #[test]
    fn delete_is_not_undoable_in_phase1() {
        // Delete はごみ箱内の新パス捕捉が未実装のため Phase 1 では Undo 不可（#563）。
        // FS のごみ箱能力に関わらず false を返す。
        assert!(!delete_record().is_undoable());
    }

    #[test]
    fn record_opaque_is_recordable_mutation() {
        use crate::presentation::constants::file_op as op;
        assert!(UndoController::is_recordable_mutation(op::COPY_ITEMS));
        assert!(UndoController::is_recordable_mutation(op::MOVE_ITEMS));
        // 可逆系（pending 経由で記録）は Opaque 記録対象に含めない。
        assert!(!UndoController::is_recordable_mutation(op::RENAME));
        assert!(!UndoController::is_recordable_mutation(op::DELETE_ITEMS));
    }
}
