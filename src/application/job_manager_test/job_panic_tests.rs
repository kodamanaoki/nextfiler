//! ジョブの panic を受け止める（#2626）。
//!
//! panic したジョブも通常の失敗と同じく `Err` の完了通知で終わり、Exclusive レーンを
//! 塞がないことを、`JobManager` とディスパッチャを実際に回して固定する。
//!
//! panic の内容は既定の panic hook が標準エラーへ出す。テストの並走中に hook を差し替えると
//! 他のテストの panic 表示まで消えるので、出るままにしている。

use super::super::*;
use crate::tests::mocks::CapturingFileOperationNotifier;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// 実行すると panic するジョブ。レーンと panic の仕方を選べる。
struct PanickingJob {
    lane: JobLane,
    op_type: usize,
    payload: Payload,
}

enum Payload {
    /// 書式引数つき。ペイロードは `String` になる。
    Text(&'static str),
    /// 書式引数なしのリテラル。ペイロードは `&'static str` になる。
    Literal,
    NonString,
}

impl FileJob for PanickingJob {
    fn op_type(&self) -> usize {
        self.op_type
    }

    fn lane(&self) -> JobLane {
        self.lane
    }

    fn execute(&self, _ctx: &JobContext) -> Result<(), AppError> {
        match self.payload {
            Payload::Text(text) => panic!("{text}"),
            Payload::Literal => panic!("boom literal"),
            Payload::NonString => std::panic::panic_any(42_u32),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

/// 何もせず成功するジョブ。
struct OkJob {
    lane: JobLane,
    op_type: usize,
}

impl FileJob for OkJob {
    fn op_type(&self) -> usize {
        self.op_type
    }

    fn lane(&self) -> JobLane {
        self.lane
    }

    fn execute(&self, _ctx: &JobContext) -> Result<(), AppError> {
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

fn completion_of(notifier: &CapturingFileOperationNotifier, op_type: usize) -> Result<(), String> {
    notifier
        .completions
        .lock()
        .unwrap()
        .iter()
        .find(|(completed, _)| *completed == op_type)
        .map(|(_, result)| result.clone())
        .expect("完了通知が届いていること")
}

/// Concurrent レーン: panic したジョブも `Err(InternalError)` の完了通知で終わり、
/// registry から消える。受け止めないとスレッドごと死んで完了通知が来ない。
#[test]
fn concurrent_job_panic_completes_with_internal_error() {
    let notifier = Arc::new(CapturingFileOperationNotifier::accept_job_panics());
    let manager = JobManager::new(notifier.clone());

    let id = manager.submit(Box::new(PanickingJob {
        lane: JobLane::Concurrent,
        op_type: file_op::HASH_FILES,
        payload: Payload::Text("boom in concurrent"),
    }));
    notifier.wait_for_completion(file_op::HASH_FILES);

    let error = completion_of(&notifier, file_op::HASH_FILES).expect_err("panic は失敗で終わる");
    assert!(
        error.starts_with("Internal error:") && error.contains("boom in concurrent"),
        "panic の内容を含む InternalError であること: {error}"
    );
    assert_eq!(
        manager.job_status(id),
        None,
        "完了したジョブは registry に残らない"
    );
}

/// Exclusive レーン（既定の直列）: panic したジョブの後に投入したジョブが走る。
/// ディスパッチャへの完了が飛ぶと、後続は始まらずに待ちがタイムアウトする。
#[test]
fn exclusive_job_panic_completes_and_does_not_stall_the_lane() {
    let notifier = Arc::new(CapturingFileOperationNotifier::accept_job_panics());
    let manager = JobManager::new(notifier.clone());

    manager.submit(Box::new(PanickingJob {
        lane: JobLane::Exclusive,
        op_type: file_op::COPY_ITEMS,
        payload: Payload::Text("boom in exclusive"),
    }));
    manager.submit(Box::new(OkJob {
        lane: JobLane::Exclusive,
        op_type: file_op::MOVE_ITEMS,
    }));
    notifier.wait_for_completion_count(2);

    let error = completion_of(&notifier, file_op::COPY_ITEMS).expect_err("panic は失敗で終わる");
    assert!(
        error.contains("boom in exclusive"),
        "panic の内容を含むこと: {error}"
    );
    assert_eq!(
        completion_of(&notifier, file_op::MOVE_ITEMS),
        Ok(()),
        "後続の Exclusive ジョブが走り切ること"
    );
}

/// `panic_any` で文字列でないものを載せても、固定の文言で失敗として終わる。
#[test]
fn panic_with_non_string_payload_still_completes() {
    let notifier = Arc::new(CapturingFileOperationNotifier::accept_job_panics());
    let manager = JobManager::new(notifier.clone());

    manager.submit(Box::new(PanickingJob {
        lane: JobLane::Exclusive,
        op_type: file_op::COPY_ITEMS,
        payload: Payload::NonString,
    }));
    notifier.wait_for_completion(file_op::COPY_ITEMS);

    let error = completion_of(&notifier, file_op::COPY_ITEMS).expect_err("panic は失敗で終わる");
    assert!(
        error.contains("<non-string panic payload>"),
        "型の読めない panic でも完了すること: {error}"
    );
}

/// 最初の完了通知だけ panic する通知器。`run_job` の**外側**（ジョブ本体ではない所）の
/// panic を作るためにある。
struct PanicOnceNotifier {
    inner: Arc<CapturingFileOperationNotifier>,
    panicked: AtomicBool,
}

impl FileOperationNotifier for PanicOnceNotifier {
    fn notify_progress(&self, job_id: JobId, info: crate::domain::file_system::ProgressInfo) {
        self.inner.notify_progress(job_id, info);
    }

    fn notify_complete(
        &self,
        job_id: JobId,
        op_type: usize,
        result: Result<(), AppError>,
        transfer_undo: Option<TransferUndoInfo>,
        transfer_report: Option<TransferReport>,
        subjects: Option<crate::application::operation_log::OperationSubjects>,
    ) {
        if !self.panicked.swap(true, Ordering::SeqCst) {
            panic!("notifier panicked");
        }
        self.inner.notify_complete(
            job_id,
            op_type,
            result,
            transfer_undo,
            transfer_report,
            subjects,
        );
    }
}

/// `run_job` 自身が panic しても（ここでは完了通知の送り手）、ディスパッチャへの完了は
/// 届き、後続の Exclusive ジョブが走る。`run_job` の後に `send` を書くだけだと届かない。
#[test]
fn dispatcher_releases_lane_even_if_run_job_itself_panics() {
    let inner = Arc::new(CapturingFileOperationNotifier::new());
    let manager = JobManager::new(Arc::new(PanicOnceNotifier {
        inner: inner.clone(),
        panicked: AtomicBool::new(false),
    }));

    manager.submit(Box::new(OkJob {
        lane: JobLane::Exclusive,
        op_type: file_op::COPY_ITEMS,
    }));
    manager.submit(Box::new(OkJob {
        lane: JobLane::Exclusive,
        op_type: file_op::MOVE_ITEMS,
    }));
    inner.wait_for_completion(file_op::MOVE_ITEMS);

    assert_eq!(completion_of(&inner, file_op::MOVE_ITEMS), Ok(()));
}

/// 書式引数の無い `panic!("…")` はペイロードが `&'static str` になる。その文言も拾う。
/// 拾えないと利用者のダイアログもログも `<non-string panic payload>` になる。
#[test]
fn literal_panic_message_is_carried() {
    let notifier = Arc::new(CapturingFileOperationNotifier::accept_job_panics());
    let manager = JobManager::new(notifier.clone());

    manager.submit(Box::new(PanickingJob {
        lane: JobLane::Exclusive,
        op_type: file_op::COPY_ITEMS,
        payload: Payload::Literal,
    }));
    notifier.wait_for_completion(file_op::COPY_ITEMS);

    let error = completion_of(&notifier, file_op::COPY_ITEMS).expect_err("panic は失敗で終わる");
    assert!(
        error.contains("boom literal"),
        "リテラルの panic の文言を含むこと: {error}"
    );
}

/// 許可していないテストでジョブが panic したら、`is_err()` で緑にならず待ちで落ちる。
/// ジョブ内の `assert!` や mock のガード `panic!` を「期待どおりの失敗」と取り違えないための関門。
#[test]
#[should_panic(expected = "ジョブが panic した")]
fn unexpected_job_panic_fails_the_wait() {
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let manager = JobManager::new(notifier.clone());

    manager.submit(Box::new(PanickingJob {
        lane: JobLane::Exclusive,
        op_type: file_op::COPY_ITEMS,
        payload: Payload::Text("guard in a mock"),
    }));
    notifier.wait_for_completion(file_op::COPY_ITEMS);
}
