//! Catching a job's panic (#2626).
//!
//! Actually running `JobManager` and the dispatcher pins down that a job that panicked also ends
//! with an `Err` completion notification just like an ordinary failure, and does not block the
//! Exclusive lane.
//!
//! The content of the panic is written to standard error by the default panic hook. Swapping the
//! hook while tests run in parallel would also suppress the panic output of other tests, so it is
//! left to come out as is.

use super::super::*;
use crate::tests::mocks::CapturingFileOperationNotifier;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A job that panics when run. The lane and the way it panics can be chosen.
struct PanickingJob {
    lane: JobLane,
    op_type: usize,
    payload: Payload,
}

enum Payload {
    /// With format arguments. The payload becomes a `String`.
    Text(&'static str),
    /// A literal without format arguments. The payload becomes a `&'static str`.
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

/// A job that succeeds without doing anything.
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
        .expect("the completion notification must have arrived")
}

/// Concurrent lane: a job that panicked also ends with an `Err(InternalError)` completion
/// notification and disappears from the registry. If it were not caught, the whole thread would die
/// and no completion notification would arrive.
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

    let error =
        completion_of(&notifier, file_op::HASH_FILES).expect_err("a panic ends as a failure");
    assert!(
        error.starts_with("Internal error:") && error.contains("boom in concurrent"),
        "must be an InternalError containing the panic content: {error}"
    );
    assert_eq!(
        manager.job_status(id),
        None,
        "a completed job does not remain in the registry"
    );
}

/// Exclusive lane (the default, serial): a job submitted after the job that panicked runs. If the
/// completion to the dispatcher were skipped, the following job would not start and the wait would
/// time out.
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

    let error =
        completion_of(&notifier, file_op::COPY_ITEMS).expect_err("a panic ends as a failure");
    assert!(
        error.contains("boom in exclusive"),
        "must contain the panic content: {error}"
    );
    assert_eq!(
        completion_of(&notifier, file_op::MOVE_ITEMS),
        Ok(()),
        "the following Exclusive job must run to completion"
    );
}

/// Even if something that is not a string is carried via `panic_any`, it ends as a failure with a
/// fixed message.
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

    let error =
        completion_of(&notifier, file_op::COPY_ITEMS).expect_err("a panic ends as a failure");
    assert!(
        error.contains("<non-string panic payload>"),
        "must complete even for a panic whose type cannot be read: {error}"
    );
}

/// A notifier that panics on the first completion notification only. It exists to produce a panic
/// **outside** `run_job` (a place that is not the job body).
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

/// Even if `run_job` itself panics (here, the sender of the completion notification), the
/// completion to the dispatcher still arrives and the following Exclusive job runs. Merely writing
/// `send` after `run_job` would not get it delivered.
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

/// For `panic!("…")` without format arguments, the payload becomes a `&'static str`. That message
/// is picked up too. If it could not be, the user's dialog and the log would both say
/// `<non-string panic payload>`.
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

    let error =
        completion_of(&notifier, file_op::COPY_ITEMS).expect_err("a panic ends as a failure");
    assert!(
        error.contains("boom literal"),
        "must contain the message of the literal panic: {error}"
    );
}

/// If a job panics in a test that does not allow it, the test does not go green via `is_err()` but
/// fails in the wait. A gate so that an `assert!` inside a job or a mock's guard `panic!` is not
/// mistaken for an "expected failure".
#[test]
#[should_panic(expected = "a job panicked")]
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
