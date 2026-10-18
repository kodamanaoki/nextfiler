//! 永続操作ログ（#1449）の UI 側の純粋な部分。
//!
//! 完了ジョブのセッション内履歴（#2020、[`job_history`](super::job_history)）と同じ材料
//! （[`CompletedJob`]）に、ジョブ自身が宣言した対象（[`OperationSubjects`]。完了通知が運ぶ）と
//! 出どころ（通常 / 取り消し / やり直し）を足して 1 件を組む。記録点は
//! `FileOperationController::handle_file_op_complete` の 1 か所で、そこが 1 か所であることは
//! `tests/operation_log_record_point_test.rs` が縛る。
//!
//! # セッション内履歴との関係
//!
//! 両方に載せたままにする。あちらはジョブ一覧の下段で `JobId` と結び付いた「直近の結果」で、
//! こちらは再起動をまたいで残る「何がどこへ行ったか」の記録。載る集合も違う——こちらは
//! `log_subjects()` が `Some` のジョブ（実体を変えうるもの）だけで、ハッシュ計算や重複検索は
//! 載せない。
//!
//! # 載らないもの
//!
//! `JobManager` を通らない操作（シェルの右クリックメニューの動詞、他アプリが行った操作）。

use crate::application::operation_log::{
    LogOrigin, LogOutcome, OperationLogEntry, OperationSubjects,
};
use crate::presentation::components::job_history::{CompletedJob, JobOutcome};
use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;

/// 完了したジョブの Undo 文脈から出どころを決める。
///
/// **文脈を消費する前に読むこと**（`UndoController::handle_completion` が取り除く）。文脈が
/// 無いジョブ（恒久削除・圧縮など、Undo の対象外）は通常の操作。
pub fn origin_of(context: Option<&JobHistoryContext>) -> LogOrigin {
    match context {
        Some(JobHistoryContext::Undo(_)) => LogOrigin::Undo,
        Some(JobHistoryContext::Redo(_)) => LogOrigin::Redo,
        _ => LogOrigin::Forward,
    }
}

/// セッション内履歴の結末を、永続化する値へ写す。
pub fn log_outcome(outcome: JobOutcome) -> LogOutcome {
    match outcome {
        JobOutcome::Succeeded => LogOutcome::Succeeded,
        JobOutcome::Incomplete => LogOutcome::Incomplete,
        JobOutcome::Failed => LogOutcome::Failed,
        JobOutcome::Cancelled => LogOutcome::Cancelled,
    }
}

/// 記録 1 件を組む。時刻はセッション内履歴と同じ完了時刻を使う。
pub fn entry_from(
    record: &CompletedJob,
    origin: LogOrigin,
    subjects: OperationSubjects,
) -> OperationLogEntry {
    OperationLogEntry {
        at: record.at.to_rfc3339(),
        operation: record.operation.clone(),
        origin,
        outcome: log_outcome(record.outcome),
        target: record.target.clone(),
        items: subjects.items,
        total: subjects.total,
        destination: subjects.destination,
        detail: record.detail.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::job_manager::JobId;
    use crate::application::operation_log::SubjectItem;
    use chrono::{Local, TimeZone};
    use std::path::Path;

    fn completed(outcome: JobOutcome) -> CompletedJob {
        CompletedJob {
            id: JobId::from_raw(7),
            operation: "削除".to_string(),
            target: "a.txt ほか 1 件".to_string(),
            outcome,
            detail: "理由".to_string(),
            at: Local
                .with_ymd_and_hms(2026, 10, 18, 9, 5, 3)
                .single()
                .expect("固定の日時がローカル時間で一意に決まらない"),
        }
    }

    /// 文脈の無いジョブ（恒久削除など）と前向きの文脈は「通常」。
    #[test]
    fn jobs_without_an_undo_context_are_forward() {
        assert_eq!(origin_of(None), LogOrigin::Forward);
    }

    /// 1 件には対象・宛先・結末・時刻がすべて載る。
    #[test]
    fn entry_carries_the_subjects_and_the_record() {
        let subjects = OperationSubjects::new(
            [
                SubjectItem::of("a.txt", Path::new("C:\\w\\a.txt")),
                SubjectItem::of("b.txt", Path::new("C:\\w\\b.txt")),
            ],
            Some(Path::new("D:\\dst")),
        );
        let entry = entry_from(&completed(JobOutcome::Failed), LogOrigin::Undo, subjects);
        assert_eq!(entry.operation, "削除");
        assert_eq!(entry.origin, LogOrigin::Undo);
        assert_eq!(entry.outcome, LogOutcome::Failed);
        assert_eq!(entry.target, "a.txt ほか 1 件");
        assert_eq!(entry.items.len(), 2);
        assert_eq!(entry.items[1].path, "C:\\w\\b.txt");
        assert_eq!(entry.total, 2);
        assert_eq!(entry.destination.as_deref(), Some("D:\\dst"));
        assert_eq!(entry.detail, "理由");
        let at = entry.at_local().expect("RFC 3339 として読み戻せない");
        assert_eq!(
            at.format("%Y/%m/%d %H:%M:%S").to_string(),
            "2026/10/18 09:05:03"
        );
    }

    /// 結末は 4 つとも別々の値へ写る。
    #[test]
    fn every_outcome_maps_to_its_own_log_value() {
        let mapped: Vec<LogOutcome> = [
            JobOutcome::Succeeded,
            JobOutcome::Incomplete,
            JobOutcome::Failed,
            JobOutcome::Cancelled,
        ]
        .into_iter()
        .map(log_outcome)
        .collect();
        assert_eq!(
            mapped,
            vec![
                LogOutcome::Succeeded,
                LogOutcome::Incomplete,
                LogOutcome::Failed,
                LogOutcome::Cancelled
            ]
        );
    }
}
