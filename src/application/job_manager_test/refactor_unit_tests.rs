use super::super::*;
use crate::tests::mocks::{CallLog, MockFileSystem, MockReadOnlyFs};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

// ---- CancellationGuard ----

#[test]
fn test_cancellation_guard_sets_token_in_store() {
    let store: CancellationTokenStore = Arc::new(Mutex::new(HashMap::new()));
    let id = JobId::from_raw(1);
    {
        let _guard = CancellationGuard::new(&store, id);
        let locked = store.lock().unwrap();
        assert!(
            locked.contains_key(&id),
            "after new(), the store should hold the token of that job"
        );
    }
}

#[test]
fn test_cancellation_guard_clears_store_on_drop() {
    let store: CancellationTokenStore = Arc::new(Mutex::new(HashMap::new()));
    let id = JobId::from_raw(1);
    {
        let _guard = CancellationGuard::new(&store, id);
    } // Drop
    let locked = store.lock().unwrap();
    assert!(
        !locked.contains_key(&id),
        "after Drop, the token of that job should be gone from the store"
    );
}

#[test]
fn test_cancellation_guard_token_starts_false() {
    let store: CancellationTokenStore = Arc::new(Mutex::new(HashMap::new()));
    let guard = CancellationGuard::new(&store, JobId::from_raw(1));
    assert!(
        !guard.token().load(std::sync::atomic::Ordering::Relaxed),
        "the initial value should be false"
    );
}

// ---- Job execution ----

fn noop_progress(_: crate::domain::file_system::ProgressInfo) {}
fn noop_token() -> std::sync::atomic::AtomicBool {
    std::sync::atomic::AtomicBool::new(false)
}

/// A helper that runs a job on its own (without going through a worker thread).
fn run_job(job: &dyn FileJob) -> Result<(), AppError> {
    let token = noop_token();
    let progress: &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync) =
        &noop_progress;
    let ui = crate::domain::job_ui::NoopJobUiDelegate;
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress,
        cancellation_token: &token,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx)
}

/// In addition to `run_job`, also returns the results the job wrote to `ctx.transfer_undo`
/// (#1079). Like `JobManager::run_job`, it calls `take()` **regardless of success or failure**.
fn run_job_capturing_undo(
    job: &dyn FileJob,
) -> (
    Result<(), AppError>,
    Option<crate::application::job_manager::TransferUndoInfo>,
) {
    let token = noop_token();
    let progress: &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync) =
        &noop_progress;
    let ui = crate::domain::job_ui::NoopJobUiDelegate;
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress,
        cancellation_token: &token,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let result = job.execute(&ctx);
    let undo = ctx.transfer_undo.borrow_mut().take();
    (result, undo)
}

#[test]
fn test_create_dir_job_calls_fs() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let path = PathBuf::from("C:\\test\\new_dir");

    let job = CreateDirJob {
        parent_path: PathBuf::from("C:\\test"),
        name: "new_dir".to_string(),
        fs: fs.clone(),
        hwnd: None,
    };

    assert_eq!(
        job.op_type(),
        crate::application::job_manager::file_op::CREATE_DIR
    );
    assert!(run_job(&job).is_ok());
    let calls = fs.get_calls();
    assert!(
        calls
            .iter()
            .any(|c| matches!(c, CallLog::CreateDir(p, n) if p.join(n) == path))
    );
}

/// #2344: the parent window the job holds is passed as is to the FS's `create_file`. Without
/// it, the local FS loses the parent for the shell's confirmation / elevation UI.
#[test]
fn create_file_job_passes_owner() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let job = CreateFileJob {
        parent_path: PathBuf::from("C:\\test"),
        base_name: "New File".to_string(),
        fs: fs.clone(),
        hwnd: Some(0x1234),
    };

    assert!(run_job(&job).is_ok());
    assert_eq!(*fs.create_file_owners.lock().unwrap(), vec![Some(0x1234)]);
}

#[test]
fn test_create_file_job_resolves_unique_name() {
    // #1079: resolving a unique name is the responsibility of the job (the worker thread). It
    // must avoid the existing "New File" and create "New File (2)".
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\test\\New File"]));

    let job = CreateFileJob {
        parent_path: PathBuf::from("C:\\test"),
        base_name: "New File".to_string(),
        fs: fs.clone(),
        hwnd: None,
    };

    assert_eq!(
        job.op_type(),
        crate::application::job_manager::file_op::CREATE_FILE
    );
    assert!(run_job(&job).is_ok());
    let calls = fs.get_calls();
    assert!(
        calls
            .iter()
            .any(|c| matches!(c, CallLog::CreateFile(_, name) if name == "New File (2)")),
        "should be created under a numbered name that avoids the existing one: {:?}",
        calls
    );
}

/// #1079: so that Undo can identify the created item, the job puts the **real path the FS
/// returned** into the completion notification. It is carried as a `(parent directory, created
/// item)` pair (the presentation side builds the `Create` record).
#[test]
fn test_create_file_job_reports_created_path() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\test\\New File"]));
    let job = CreateFileJob {
        parent_path: PathBuf::from("C:\\test"),
        base_name: "New File".to_string(),
        fs,
        hwnd: None,
    };

    let (result, undo) = run_job_capturing_undo(&job);
    assert!(result.is_ok());
    let undo = undo.expect("a create job should record its results");
    assert_eq!(
        undo.items,
        vec![(
            PathBuf::from("C:\\test"),
            PathBuf::from("C:\\test\\New File (2)")
        )]
    );
}

/// #1079: if the creation fails, no results are recorded. Pushing a record when no item was
/// created would make `Z` go and delete a path that does not exist.
#[test]
fn test_create_file_job_reports_nothing_on_failure() {
    let fs = Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])));
    let job = CreateFileJob {
        parent_path: PathBuf::from("C:\\test"),
        base_name: "New File".to_string(),
        fs,
        hwnd: None,
    };

    let (result, undo) = run_job_capturing_undo(&job);
    assert!(result.is_err());
    assert!(
        undo.is_none(),
        "must not record results for the created item on failure"
    );
}

#[test]
fn test_job_unsupported_fs_returns_error() {
    let fs = Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])));

    let job = CreateDirJob {
        parent_path: PathBuf::from("C:\\"),
        name: "x".to_string(),
        fs,
        hwnd: None,
    };

    assert_eq!(
        job.op_type(),
        crate::application::job_manager::file_op::CREATE_DIR
    );
    let result = run_job(&job);
    assert!(result.is_err());
    match result.unwrap_err() {
        AppError::Io(e) => assert_eq!(e.kind(), std::io::ErrorKind::Unsupported),
        other => panic!("unexpected error: {:?}", other),
    }
}

// ---- JobManager state tracking ----

#[test]
fn test_job_manager_tracks_status() {
    use crate::tests::mocks::CapturingFileOperationNotifier;

    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let manager = JobManager::new(notifier.clone());

    let id = manager
        .request_create_dir(PathBuf::from("C:\\test"), "d".to_string(), fs, None)
        .expect("create_dir should submit a job");

    // Wait until the worker finishes. The removal from the registry happens before
    // `notify_complete`, so once the completion notification is observed, `job_status` reliably
    // returns `None`.
    notifier.wait_for_completion(file_op::CREATE_DIR);

    // The registry is dedicated to tracking running jobs, so the entry of a completed job is
    // removed and `None` is returned (#450).
    assert_eq!(manager.job_status(id), None);
    assert_eq!(manager.job_status(JobId(99999)), None);
}

#[test]
fn test_concurrent_lane_runs_in_parallel() {
    use crate::tests::mocks::CapturingFileOperationNotifier;
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Verifies that jobs in the Concurrent lane really run in parallel.
    // The 2 jobs wait for each other's arrival at a Barrier(2), so with serial execution they
    // would never meet and would time out.
    struct BarrierJob {
        barrier: Arc<Barrier>,
        counter: Arc<AtomicUsize>,
    }
    impl FileJob for BarrierJob {
        fn op_type(&self) -> usize {
            crate::application::job_manager::file_op::CREATE_DIR
        }
        fn execute(&self, _ctx: &JobContext) -> Result<(), AppError> {
            self.barrier.wait();
            self.counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn lane(&self) -> JobLane {
            JobLane::Concurrent
        }

        fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
            None
        }
    }

    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let manager = JobManager::new(notifier);

    let barrier = Arc::new(Barrier::new(2));
    let counter = Arc::new(AtomicUsize::new(0));

    let id1 = manager.submit(Box::new(BarrierJob {
        barrier: barrier.clone(),
        counter: counter.clone(),
    }));
    let id2 = manager.submit(Box::new(BarrierJob {
        barrier: barrier.clone(),
        counter: counter.clone(),
    }));

    // Wait until both jobs complete (if they are not parallel, they do not meet at the Barrier
    // and time out).
    let mut waited = 0;
    while counter.load(Ordering::SeqCst) < 2 && waited < 2000 {
        std::thread::sleep(std::time::Duration::from_millis(1));
        waited += 1;
    }

    assert_eq!(
        counter.load(Ordering::SeqCst),
        2,
        "both Concurrent jobs should run in parallel"
    );
    // A completed job is removed from the registry (#450).
    assert_eq!(manager.job_status(id1), None);
    assert_eq!(manager.job_status(id2), None);
}

#[test]
fn test_exclusive_lane_runs_serially_in_fifo_order() {
    use crate::tests::mocks::CapturingFileOperationNotifier;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Verifies that jobs in the Exclusive lane are "never run two or more at the same time
    // (single worker)" and "run in submission order (FIFO)". This is the serial counterpart of
    // the parallelism test (test_concurrent_lane_runs_in_parallel).
    // If worker_loop is parallelized into a per-job spawn, executions overlap during each job's
    // hold time, max_concurrent becomes > 1, and this test fails.
    struct SerialJob {
        index: usize,
        active: Arc<AtomicUsize>,
        max_concurrent: Arc<AtomicUsize>,
        order: Arc<Mutex<Vec<usize>>>,
        completed: Arc<AtomicUsize>,
    }
    impl FileJob for SerialJob {
        fn op_type(&self) -> usize {
            crate::application::job_manager::file_op::CREATE_DIR
        }
        fn execute(&self, _ctx: &JobContext) -> Result<(), AppError> {
            // Record the execution order to verify the submission order (FIFO).
            self.order.lock().unwrap().push(self.index);
            // Measure the current number of concurrent executions. With serial execution it is
            // always 1.
            let current = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_concurrent.fetch_max(current, Ordering::SeqCst);
            // Provide a hold time so that executions overlap if it was parallelized.
            std::thread::sleep(std::time::Duration::from_millis(20));
            self.active.fetch_sub(1, Ordering::SeqCst);
            self.completed.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn lane(&self) -> JobLane {
            JobLane::Exclusive
        }

        fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
            None
        }
    }

    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let manager = JobManager::new(notifier);

    let active = Arc::new(AtomicUsize::new(0));
    let max_concurrent = Arc::new(AtomicUsize::new(0));
    let order = Arc::new(Mutex::new(Vec::new()));
    let completed = Arc::new(AtomicUsize::new(0));

    const N: usize = 5;
    for index in 0..N {
        manager.submit(Box::new(SerialJob {
            index,
            active: active.clone(),
            max_concurrent: max_concurrent.clone(),
            order: order.clone(),
            completed: completed.clone(),
        }));
    }

    // Wait until all jobs complete.
    let mut waited = 0;
    while completed.load(Ordering::SeqCst) < N && waited < 5000 {
        std::thread::sleep(std::time::Duration::from_millis(1));
        waited += 1;
    }

    assert_eq!(
        completed.load(Ordering::SeqCst),
        N,
        "all Exclusive jobs should complete"
    );
    assert_eq!(
        max_concurrent.load(Ordering::SeqCst),
        1,
        "the Exclusive lane must not run two or more at once (single worker, serial)"
    );
    assert_eq!(
        *order.lock().unwrap(),
        (0..N).collect::<Vec<_>>(),
        "the Exclusive lane should run in submission order (FIFO)"
    );
}

#[test]
fn test_exclusive_queued_job_cancelled_before_run() {
    use crate::tests::mocks::CapturingFileOperationNotifier;
    use std::sync::atomic::{AtomicBool, Ordering};

    // Since submit numbers the cancel token and registers it in the registry, this verifies that
    // a job waiting in the queue can also be canceled with request_cancel.
    // While the preceding job A occupies the single worker, the following job B is submitted,
    // and B is canceled while waiting in the queue. The body of B's execute is not run
    // (worker_loop aborts with Cancelled based on the token checked before running), and B's
    // completion becomes OperationCancelled.

    // A: a job that keeps occupying the worker until the gate opens.
    struct GateJob {
        started: Arc<AtomicBool>,
        gate: Arc<AtomicBool>,
        executed: Arc<AtomicBool>,
    }
    impl FileJob for GateJob {
        fn op_type(&self) -> usize {
            crate::application::job_manager::file_op::CREATE_DIR
        }
        fn execute(&self, _ctx: &JobContext) -> Result<(), AppError> {
            self.executed.store(true, Ordering::SeqCst);
            self.started.store(true, Ordering::SeqCst);
            // Occupy the worker until the gate opens (the test submits and cancels B).
            let mut waited = 0;
            while !self.gate.load(Ordering::SeqCst) && waited < 5000 {
                std::thread::sleep(std::time::Duration::from_millis(1));
                waited += 1;
            }
            Ok(())
        }
        fn lane(&self) -> JobLane {
            JobLane::Exclusive
        }

        fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
            None
        }
    }

    // B: a job that sets executed if it runs (it is not set if B is canceled).
    struct MarkerJob {
        executed: Arc<AtomicBool>,
    }
    impl FileJob for MarkerJob {
        fn op_type(&self) -> usize {
            crate::application::job_manager::file_op::CREATE_FILE
        }
        fn execute(&self, _ctx: &JobContext) -> Result<(), AppError> {
            self.executed.store(true, Ordering::SeqCst);
            Ok(())
        }
        fn lane(&self) -> JobLane {
            JobLane::Exclusive
        }

        fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
            None
        }
    }

    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let completions = notifier.completions.clone();
    let manager = JobManager::new(notifier);

    let a_started = Arc::new(AtomicBool::new(false));
    let a_gate = Arc::new(AtomicBool::new(false));
    let a_executed = Arc::new(AtomicBool::new(false));
    let b_executed = Arc::new(AtomicBool::new(false));

    // Submit A and wait until the worker starts running A.
    let id_a = manager.submit(Box::new(GateJob {
        started: a_started.clone(),
        gate: a_gate.clone(),
        executed: a_executed.clone(),
    }));
    let mut waited = 0;
    while !a_started.load(Ordering::SeqCst) && waited < 5000 {
        std::thread::sleep(std::time::Duration::from_millis(1));
        waited += 1;
    }
    assert!(
        a_started.load(Ordering::SeqCst),
        "the preceding job A should have started running and be occupying the worker"
    );

    // Submit B. A is occupying the worker, so B waits in the queue.
    let id_b = manager.submit(Box::new(MarkerJob {
        executed: b_executed.clone(),
    }));

    // Because submit registered it in the registry, the waiting B can be observed as Queued.
    assert_eq!(
        manager.job_status(id_b),
        Some(JobStatus::Queued),
        "B, submitted while the worker is occupied, should be registered in the registry as Queued"
    );

    // Cancel B, which is waiting in the queue, and release A.
    manager.request_cancel(id_b);
    a_gate.store(true, Ordering::SeqCst);

    // Wait until the completion notifications of A and B have both arrived.
    let mut waited = 0;
    while completions.lock().unwrap().len() < 2 && waited < 5000 {
        std::thread::sleep(std::time::Duration::from_millis(1));
        waited += 1;
    }

    assert!(a_executed.load(Ordering::SeqCst), "A should be executed");
    assert!(
        !b_executed.load(Ordering::SeqCst),
        "the body of B, canceled while waiting in the queue, should not be executed"
    );

    // B's completion should be notified as OperationCancelled (B is identified by op_type).
    // The error kind is verified too: the notifier holds a string, so the Display string is
    // compared with that of `AppError::OperationCancelled` (catching a regression to another
    // error).
    let logs = completions.lock().unwrap();
    let b_completion = logs
        .iter()
        .find(|(op_type, _)| *op_type == crate::application::job_manager::file_op::CREATE_FILE);
    assert_eq!(
        b_completion.map(|(_, res)| res.clone()),
        Some(Err(AppError::OperationCancelled.to_string())),
        "the completion of the canceled B should be notified as OperationCancelled: {:?}",
        *logs
    );
    drop(logs);

    // A completed job is removed from the registry (#450).
    assert_eq!(manager.job_status(id_a), None);
    assert_eq!(manager.job_status(id_b), None);
}

// ---- ApplyViewPropsJob (#485 subtree traversal) ----

#[test]
fn test_apply_view_props_job_collects_descendant_urls_dfs() {
    use crate::domain::file_system::{FileItem, FileType};
    use crate::domain::virtual_path::VirtualPath;

    let fs = Arc::new(MockFileSystem::new(vec![]));
    let dir = |name: &str, path: &str| {
        FileItem::new(
            name.into(),
            PathBuf::from(path),
            FileType::Directory,
            0,
            None,
            0,
        )
    };
    let file = |name: &str, path: &str| {
        FileItem::new(name.into(), PathBuf::from(path), FileType::File, 0, None, 0)
    };
    // C:\root ├ a ├ a1 (leaf) └ b (leaf) + f.txt (files are ignored)
    fs.set_directory_listing(
        PathBuf::from(r"C:\root"),
        vec![
            dir("a", r"C:\root\a"),
            dir("b", r"C:\root\b"),
            file("f.txt", r"C:\root\f.txt"),
        ],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\root\a"),
        vec![dir("a1", r"C:\root\a\a1")],
    );
    fs.set_directory_listing(PathBuf::from(r"C:\root\a\a1"), vec![]);
    fs.set_directory_listing(PathBuf::from(r"C:\root\b"), vec![]);

    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = ApplyViewPropsJob {
        start: VirtualPath::from_physical(PathBuf::from(r"C:\root")),
        fs: fs.clone(),
        collected: collected.clone(),
    };
    assert_eq!(
        job.op_type(),
        crate::application::job_manager::file_op::APPLY_VIEW_PROPS
    );
    assert!(run_job(&job).is_ok());
    // Descendant folders only, in DFS order (files are excluded and the origin itself is not
    // included).
    assert_eq!(
        *collected.lock().unwrap(),
        vec![
            "file:///C:/root/a".to_string(),
            "file:///C:/root/a/a1".to_string(),
            "file:///C:/root/b".to_string(),
        ]
    );
}

#[test]
fn test_apply_view_props_job_skips_reparse_points() {
    use crate::domain::file_system::{FileItem, FileType};
    use crate::domain::virtual_path::VirtualPath;

    const REPARSE: u32 = 0x400; // FILE_ATTRIBUTE_REPARSE_POINT
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(r"C:\root"),
        vec![
            FileItem::new(
                "normal".into(),
                PathBuf::from(r"C:\root\normal"),
                FileType::Directory,
                0,
                None,
                0,
            ),
            FileItem::new(
                "junction".into(),
                PathBuf::from(r"C:\root\junction"),
                FileType::Directory,
                0,
                None,
                REPARSE,
            ),
        ],
    );
    fs.set_directory_listing(PathBuf::from(r"C:\root\normal"), vec![]);

    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = ApplyViewPropsJob {
        start: VirtualPath::from_physical(PathBuf::from(r"C:\root")),
        fs,
        collected: collected.clone(),
    };
    assert!(run_job(&job).is_ok());
    // A reparse point (junction) is neither collected nor recursed into.
    assert_eq!(
        *collected.lock().unwrap(),
        vec!["file:///C:/root/normal".to_string()]
    );
}

#[test]
fn test_apply_view_props_job_propagates_root_error_but_skips_descendant_errors() {
    use crate::domain::file_system::{FileItem, FileType};
    use crate::domain::virtual_path::VirtualPath;

    // The origin itself cannot be read -> the job fails (distinguished from 0 results).
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let job = ApplyViewPropsJob {
        start: VirtualPath::from_physical(PathBuf::from(r"C:\missing")),
        fs,
        collected: Arc::new(Mutex::new(Vec::new())),
    };
    assert!(
        run_job(&job).is_err(),
        "an enumeration error at the origin propagates"
    );

    // For a child whose contents cannot be read (bad), the child itself is collected while the
    // subtree error is skipped and processing continues.
    let fs2 = Arc::new(MockFileSystem::new(vec![]));
    fs2.set_directory_listing(
        PathBuf::from(r"C:\root"),
        vec![
            FileItem::new(
                "bad".into(),
                PathBuf::from(r"C:\root\bad"),
                FileType::Directory,
                0,
                None,
                0,
            ),
            FileItem::new(
                "good".into(),
                PathBuf::from(r"C:\root\good"),
                FileType::Directory,
                0,
                None,
                0,
            ),
        ],
    );
    // C:\root\bad has no listing registered -> enumeration error (skipped). good has an empty
    // listing.
    fs2.set_directory_listing(PathBuf::from(r"C:\root\good"), vec![]);
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job2 = ApplyViewPropsJob {
        start: VirtualPath::from_physical(PathBuf::from(r"C:\root")),
        fs: fs2,
        collected: collected.clone(),
    };
    assert!(
        run_job(&job2).is_ok(),
        "an error below does not fail the whole job"
    );
    assert_eq!(
        *collected.lock().unwrap(),
        vec![
            "file:///C:/root/bad".to_string(),
            "file:///C:/root/good".to_string()
        ],
        "bad is collected (an existing folder) and the error below it is silently skipped"
    );
}

// ---- PreviewJob cancellation (#795) ----

/// A stub resolver that just returns one piece of text.
struct StubTextResolver;
impl crate::application::preview::PreviewResolver for StubTextResolver {
    fn resolve(
        &self,
        _request: &crate::application::preview::PreviewRequest,
    ) -> Result<crate::application::preview::PreviewResult, AppError> {
        Ok(crate::application::preview::PreviewResult::Text(
            crate::application::preview::PreviewText {
                text: "ok".into(),
                truncated: false,
                encoding: crate::application::preview::TextEncoding::Utf8,
                raw: std::sync::Arc::from(&b"ok"[..]),
            },
        ))
    }
}

/// A spy notifier that counts notifications.
#[derive(Default)]
struct CountingPreviewNotifier {
    count: std::sync::atomic::AtomicUsize,
}
impl PreviewReadyNotifier for CountingPreviewNotifier {
    fn notify_preview_ready(&self, _payload: PreviewReadyPayload) {
        self.count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

fn make_preview_request() -> crate::application::preview::PreviewRequest {
    crate::application::preview::PreviewRequest {
        fs: Arc::new(MockFileSystem::new(vec![])),
        path: PathBuf::from("/x/a.txt"),
        display_name: "a.txt".into(),
        file_type: crate::domain::file_system::FileType::File,
        size: 2,
        is_virtual: false,
        text_limit: crate::application::preview::TEXT_PREVIEW_LIMIT_BYTES,
    }
}

fn run_preview_job(cancelled: bool) -> usize {
    let notifier = Arc::new(CountingPreviewNotifier::default());
    let job = PreviewJob {
        target: crate::application::preview::PreviewTarget(1),
        request: make_preview_request(),
        resolver: Arc::new(StubTextResolver),
        preview_notifier: notifier.clone(),
    };
    let token = std::sync::atomic::AtomicBool::new(cancelled);
    let progress: &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync) =
        &noop_progress;
    let ui = crate::domain::job_ui::NoopJobUiDelegate;
    let ctx = JobContext {
        job_id: JobId::from_raw(0),
        progress,
        cancellation_token: &token,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx).unwrap();
    notifier.count.load(std::sync::atomic::Ordering::Relaxed)
}

#[test]
fn preview_job_notifies_when_not_cancelled() {
    assert_eq!(
        run_preview_job(false),
        1,
        "if not canceled, the result is notified once"
    );
}

#[test]
fn preview_job_skips_notification_when_pre_cancelled() {
    // The situation where the selection moved quickly and request_cancel was called before
    // running (acceptance condition of #795).
    assert_eq!(
        run_preview_job(true),
        0,
        "if already canceled before running, nothing is notified (the previous generation is discarded)"
    );
}

/// A stub resolver that just returns a failure. `AppError` is not `Clone`, so the single value
/// to hand over is held in a `Mutex<Option<_>>` and `take()`n.
struct FailingResolver(Mutex<Option<AppError>>);
impl crate::application::preview::PreviewResolver for FailingResolver {
    fn resolve(
        &self,
        _request: &crate::application::preview::PreviewRequest,
    ) -> Result<crate::application::preview::PreviewResult, AppError> {
        Err(self
            .0
            .lock()
            .unwrap()
            .take()
            .expect("resolve is called only once"))
    }
}

/// A spy notifier that captures the most recent payload.
#[derive(Default)]
struct CapturingPreviewNotifier {
    last: Mutex<Option<PreviewReadyPayload>>,
}
impl PreviewReadyNotifier for CapturingPreviewNotifier {
    fn notify_preview_ready(&self, payload: PreviewReadyPayload) {
        *self.last.lock().unwrap() = Some(payload);
    }
}

/// Extracts the reason shown in the meta display after running `PreviewJob` from the `err` the
/// `resolver` returned.
fn preview_job_meta_reason(err: AppError) -> crate::application::preview::MetaReason {
    let notifier = Arc::new(CapturingPreviewNotifier::default());
    let job = PreviewJob {
        target: crate::application::preview::PreviewTarget(1),
        request: make_preview_request(),
        resolver: Arc::new(FailingResolver(Mutex::new(Some(err)))),
        preview_notifier: notifier.clone(),
    };
    let token = std::sync::atomic::AtomicBool::new(false);
    let progress: &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync) =
        &noop_progress;
    let ui = crate::domain::job_ui::NoopJobUiDelegate;
    let ctx = JobContext {
        job_id: JobId::from_raw(0),
        progress,
        cancellation_token: &token,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx).unwrap();
    let payload = notifier
        .last
        .lock()
        .unwrap()
        .take()
        .expect("a notification should arrive");
    match payload.result {
        crate::application::preview::PreviewResult::Meta(meta) => meta.reason,
        other => panic!("should fall back to Meta: {other:?}"),
    }
}

/// **A failure where the archive demanded a key / a failure where the held key was rejected is
/// not collapsed into `DecodeFailed` but carries the reason** (#2177). The preview is the only
/// place that can show the user that a key is needed — if collapsed, only "Could not generate
/// the preview" appears and the user cannot find the way to enter a key.
///
/// It also pins that other failures (a generic `ArchiveError`, etc.) remain `DecodeFailed` as
/// before (fixing only one side would hide a regression).
#[test]
fn preview_job_reports_a_password_required_archive_as_such() {
    assert_eq!(
        preview_job_meta_reason(AppError::ArchivePasswordRequired("a.rar".to_string())),
        crate::application::preview::MetaReason::ArchivePasswordRequired {
            archive: "a.rar".to_string()
        },
        "the failure of an archive that needs a key is collapsed into DecodeFailed"
    );
    assert_eq!(
        preview_job_meta_reason(AppError::ArchivePasswordIncorrect("a.rar".to_string())),
        crate::application::preview::MetaReason::ArchivePasswordIncorrect {
            archive: "a.rar".to_string()
        },
        "the failure where the key was rejected is collapsed into DecodeFailed"
    );
    assert_eq!(
        preview_job_meta_reason(AppError::ArchiveError("x".into())),
        crate::application::preview::MetaReason::DecodeFailed,
        "even a failure unrelated to keys has changed to one carrying a reason"
    );
}

// ---- list_jobs (#2018 foundation of the job list) ----

/// A job that keeps occupying the worker until the gate opens, for verifying
/// [`JobManager::list_jobs`].
struct ListJobsGate {
    op_type: usize,
    lane: JobLane,
    started: Arc<std::sync::atomic::AtomicBool>,
    gate: Arc<std::sync::atomic::AtomicBool>,
}

impl FileJob for ListJobsGate {
    fn op_type(&self) -> usize {
        self.op_type
    }

    fn execute(&self, _ctx: &JobContext) -> Result<(), AppError> {
        use std::sync::atomic::Ordering;
        self.started.store(true, Ordering::SeqCst);
        crate::tests::wait::until(
            || self.gate.load(Ordering::SeqCst),
            "the test to open the gate",
        );
        Ok(())
    }

    fn lane(&self) -> JobLane {
        self.lane
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

/// Builds `(job, execution-started flag, gate)`.
fn list_jobs_gate(
    op_type: usize,
    lane: JobLane,
) -> (
    Box<dyn FileJob>,
    Arc<std::sync::atomic::AtomicBool>,
    Arc<std::sync::atomic::AtomicBool>,
) {
    let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let job = Box::new(ListJobsGate {
        op_type,
        lane,
        started: started.clone(),
        gate: gate.clone(),
    });
    (job, started, gate)
}

/// The main purpose of the list — **both waiting and running jobs** appear in submission order,
/// with their lane and operation type.
///
/// With an implementation that returns only running jobs, jobs waiting their turn in the
/// Exclusive lane's queue would stay invisible in the UI, as they are today (which is what #1354
/// lacks).
#[test]
fn list_jobs_reports_both_the_running_and_the_queued_job() {
    use crate::tests::mocks::CapturingFileOperationNotifier;
    use std::sync::atomic::Ordering;

    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let completions = notifier.completions.clone();
    let manager = JobManager::new(notifier);

    // Submit A and wait until it occupies the single worker.
    let (job_a, a_started, a_gate) = list_jobs_gate(
        crate::application::job_manager::file_op::COPY_ITEMS,
        JobLane::Exclusive,
    );
    let id_a = manager.submit(job_a);
    crate::tests::wait::until(
        || a_started.load(Ordering::SeqCst),
        "the preceding job A to start running",
    );

    // B waits in the queue (A is occupying the worker).
    let (job_b, _b_started, b_gate) = list_jobs_gate(
        crate::application::job_manager::file_op::MOVE_ITEMS,
        JobLane::Exclusive,
    );
    let id_b = manager.submit(job_b);

    let jobs = manager.list_jobs();
    let rendered: Vec<(u64, JobStatus, JobLane, usize)> = jobs
        .iter()
        .map(|d| (d.id.to_raw(), d.status.clone(), d.lane, d.op_type))
        .collect();
    assert_eq!(
        rendered,
        vec![
            (
                id_a.to_raw(),
                JobStatus::Running,
                JobLane::Exclusive,
                crate::application::job_manager::file_op::COPY_ITEMS
            ),
            (
                id_b.to_raw(),
                JobStatus::Queued,
                JobLane::Exclusive,
                crate::application::job_manager::file_op::MOVE_ITEMS
            ),
        ],
        "the running A and the waiting B should line up in submission order, with lane and operation type"
    );
    // The submission time is monotonic in submission order (equal if it falls within the same
    // clock tick).
    assert!(
        jobs[0].submitted_at <= jobs[1].submitted_at,
        "the submission times should be in submission order"
    );

    a_gate.store(true, Ordering::SeqCst);
    b_gate.store(true, Ordering::SeqCst);
    crate::tests::wait::until(|| completions.lock().unwrap().len() >= 2, "A, B completed");
}

/// A completed job disappears from the list (without breaking #450's "the registry is dedicated
/// to tracking running jobs").
///
/// If completed jobs stayed here, the list would grow without bound in a long session. Looking
/// back at completions is the job of a separate ring buffer (#2020).
#[test]
fn list_jobs_drops_completed_jobs() {
    use crate::tests::mocks::CapturingFileOperationNotifier;
    use std::sync::atomic::Ordering;

    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let completions = notifier.completions.clone();
    let manager = JobManager::new(notifier);

    let (job, started, gate) = list_jobs_gate(
        crate::application::job_manager::file_op::DELETE_ITEMS,
        JobLane::Exclusive,
    );
    manager.submit(job);
    crate::tests::wait::until(|| started.load(Ordering::SeqCst), "job to start running");
    assert_eq!(
        manager.list_jobs().len(),
        1,
        "a running job should appear in the list"
    );

    gate.store(true, Ordering::SeqCst);
    crate::tests::wait::until(|| !completions.lock().unwrap().is_empty(), "completion");

    assert!(
        manager.list_jobs().is_empty(),
        "a completed job disappears from the registry, so it should not appear in the list either (#450)"
    );
}

/// **The fact that a cancel was requested shows up in the descriptor (#2019).**
///
/// `request_cancel` only sets the token and does not change the registry. A waiting job stays
/// **`Queued` until the worker takes it out**, so in a list that looks only at `status`, the row
/// changes in no way even when cancel is pressed — while a long transfer runs at the head, it
/// looks like a **button that does nothing when pressed** (it really looked that way in the
/// in-app verification of 2026-09-09).
///
/// Cancel is requested only for the waiting B, and this also checks that **the running A keeps
/// its flag unset** (so that an implementation returning `true` for every row does not pass).
#[test]
fn list_jobs_reports_that_a_queued_job_was_asked_to_cancel() {
    use crate::tests::mocks::CapturingFileOperationNotifier;
    use std::sync::atomic::Ordering;

    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let completions = notifier.completions.clone();
    let manager = JobManager::new(notifier);

    let (job_a, a_started, a_gate) = list_jobs_gate(
        crate::application::job_manager::file_op::COPY_ITEMS,
        JobLane::Exclusive,
    );
    let id_a = manager.submit(job_a);
    crate::tests::wait::until(
        || a_started.load(Ordering::SeqCst),
        "the preceding job A to start running",
    );

    let (job_b, _b_started, b_gate) = list_jobs_gate(
        crate::application::job_manager::file_op::MOVE_ITEMS,
        JobLane::Exclusive,
    );
    let id_b = manager.submit(job_b);

    manager.request_cancel(id_b);

    let jobs = manager.list_jobs();
    let flags: Vec<(u64, JobStatus, bool)> = jobs
        .iter()
        .map(|d| (d.id.to_raw(), d.status.clone(), d.cancel_requested))
        .collect();
    assert_eq!(
        flags,
        vec![
            (id_a.to_raw(), JobStatus::Running, false),
            (id_b.to_raw(), JobStatus::Queued, true),
        ],
        "the flag should be set only on B, for which cancel was requested, and its status should \
         stay `Queued` (precisely because the status does not change, the UI cannot show the \
         cancel unless the flag is exposed)"
    );

    a_gate.store(true, Ordering::SeqCst);
    b_gate.store(true, Ordering::SeqCst);
    crate::tests::wait::until(|| completions.lock().unwrap().len() >= 2, "A, B completed");
}

/// A job in the Concurrent lane appears as `Concurrent`.
///
/// If the lane is hard-coded to `Exclusive`, the list can no longer tell "waiting for its turn"
/// from "already running" — it would recreate, on the descriptor side, the same mistake as the
/// existing defect (#2022) where "N remaining" also counts Concurrent jobs.
#[test]
fn list_jobs_reports_the_concurrent_lane() {
    use crate::tests::mocks::CapturingFileOperationNotifier;
    use std::sync::atomic::Ordering;

    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let completions = notifier.completions.clone();
    let manager = JobManager::new(notifier);

    let (job, started, gate) = list_jobs_gate(
        crate::application::job_manager::file_op::APPLY_VIEW_PROPS,
        JobLane::Concurrent,
    );
    manager.submit(job);
    crate::tests::wait::until(
        || started.load(Ordering::SeqCst),
        "the Concurrent job to start running",
    );

    let jobs = manager.list_jobs();
    assert_eq!(
        jobs.iter().map(|d| d.lane).collect::<Vec<_>>(),
        vec![JobLane::Concurrent],
        "a job in the Concurrent lane should appear as Concurrent"
    );

    gate.store(true, Ordering::SeqCst);
    crate::tests::wait::until(|| !completions.lock().unwrap().is_empty(), "completion");
}

// ---- CreateDirsJob (#1365) ----

fn create_dirs_job(
    fs: Arc<dyn FileSystem>,
    parent: &str,
    entries: &[&[&str]],
) -> (CreateDirsJob, Arc<Mutex<CreateDirsOutcome>>) {
    let outcome = Arc::new(Mutex::new(CreateDirsOutcome::default()));
    let job = CreateDirsJob {
        parent_path: PathBuf::from(parent),
        entries: entries
            .iter()
            .map(|e| e.iter().map(|s| s.to_string()).collect())
            .collect(),
        fs,
        hwnd: None,
        outcome: outcome.clone(),
    };
    (job, outcome)
}

fn key(parent: &str, segments: &[&str]) -> PathBuf {
    let segments: Vec<String> = segments.iter().map(|s| s.to_string()).collect();
    crate::application::job_manager::create_dirs_entry_key(std::path::Path::new(parent), &segments)
}

fn create_dir_calls(fs: &MockFileSystem) -> Vec<(PathBuf, String)> {
    fs.get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::CreateDir(p, n) => Some((p, n)),
            _ => None,
        })
        .collect()
}

/// A server that renames instead of refusing reports the same race as `AlreadyExists`, so on a
/// path-based FS the job continues with the folder that took the name (#2975).
///
/// Fails when: `ServerRenamed` is not treated as a taken name, and the item becomes a failure.
#[test]
fn step_continues_when_the_server_renamed_a_created_folder() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\test"]));
    fs.create_dir_errors
        .lock()
        .unwrap()
        .insert(PathBuf::from("C:\\test\\new"), || AppError::ServerRenamed {
            requested: "new".to_string(),
            actual: "new (1)".to_string(),
        });
    let (job, outcome) = create_dirs_job(fs.clone(), "C:\\test", &[&["new", "sub"]]);

    assert!(run_job(&job).is_ok());
    assert_eq!(outcome.lock().unwrap().failed, Vec::new());
    assert_eq!(
        create_dir_calls(&fs),
        vec![
            (PathBuf::from("C:\\test"), "new".to_string()),
            (PathBuf::from("C:\\test\\new"), "sub".to_string()),
        ],
        "the next level goes under the requested name"
    );
}

/// Levels that already exist are not created; only the missing levels are. An item whose leaf
/// already exists is counted as a skip.
#[test]
fn create_dirs_skips_existing_and_creates_missing_segments() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\test\\a"]));
    fs.dir_paths
        .lock()
        .unwrap()
        .push(PathBuf::from("C:\\test\\a"));
    let (job, outcome) = create_dirs_job(fs.clone(), "C:\\test", &[&["a", "x"], &["b"]]);

    assert_eq!(job.op_type(), file_op::CREATE_DIRS);
    assert!(run_job(&job).is_ok());
    assert_eq!(
        create_dir_calls(&fs),
        vec![
            (PathBuf::from("C:\\test\\a"), "x".to_string()),
            (PathBuf::from("C:\\test"), "b".to_string()),
        ]
    );
    let outcome = outcome.lock().unwrap();
    assert_eq!((outcome.created, outcome.skipped), (2, 0));
    assert!(outcome.failed.is_empty());
    drop(outcome);

    // If only items whose leaf already exists remain, nothing is created and they are counted as
    // skips.
    let (job, outcome) = create_dirs_job(fs.clone(), "C:\\test", &[&["a"]]);
    let before = create_dir_calls(&fs).len();
    assert!(run_job(&job).is_ok());
    assert_eq!(
        create_dir_calls(&fs).len(),
        before,
        "an existing leaf is not created"
    );
    let outcome = outcome.lock().unwrap();
    assert_eq!((outcome.created, outcome.skipped), (0, 1));
}

/// The Undo targets are only the first level that became new in each item (the root). The
/// existing `a` is not included.
#[test]
fn create_dirs_returns_only_newly_created_roots() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\test\\a"]));
    fs.dir_paths
        .lock()
        .unwrap()
        .push(PathBuf::from("C:\\test\\a"));
    let (job, outcome) = create_dirs_job(fs, "C:\\test", &[&["a", "x", "y"]]);

    let (result, undo) = run_job_capturing_undo(&job);
    assert!(result.is_ok());
    let undo = undo.expect("results should be recorded if any item was newly created");
    assert_eq!(
        undo.items,
        vec![(
            key("C:\\test", &["a", "x", "y"]),
            PathBuf::from("C:\\test\\a\\x")
        )]
    );
    assert!(undo.clean);
    // The level below the root (y) is also included in the number created.
    assert_eq!(outcome.lock().unwrap().created, 2);
}

/// An item whose leaf has a same-named file is made a failure, but the following items keep
/// being created. The results are kept; since there is a failure, `clean` is false and the job
/// returns `Err`.
#[test]
fn create_dirs_continues_after_a_failed_entry() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\test\\f"]));
    let (job, outcome) = create_dirs_job(fs.clone(), "C:\\test", &[&["f"], &["g"]]);

    let (result, undo) = run_job_capturing_undo(&job);
    assert!(result.is_err(), "Err if any item failed");
    assert_eq!(
        create_dir_calls(&fs),
        vec![(PathBuf::from("C:\\test"), "g".to_string())],
        "the items after the failed one are created too"
    );
    let outcome = outcome.lock().unwrap();
    assert_eq!(outcome.created, 1);
    assert_eq!(outcome.failed.len(), 1);
    assert_eq!(outcome.failed[0].0, "f");
    let undo = undo.expect("the results of what was created are recorded even on failure");
    assert_eq!(undo.items.len(), 1);
    assert!(!undo.clean);
}

/// The parent of the next level is the **return value** of `create_dir`, because a synthesized
/// path is invalid on an ID-based FS.
#[test]
fn create_dirs_chains_returned_path_as_parent() {
    let inner = Arc::new(MockFileSystem::new(vec![]));
    let fs = Arc::new(super::id_based_cross_fs_tests::GdMockFs::new(inner.clone()));
    let (job, _outcome) = create_dirs_job(fs, "root-id", &[&["a", "b"]]);

    let (result, undo) = run_job_capturing_undo(&job);
    assert!(result.is_ok());
    assert_eq!(
        create_dir_calls(&inner),
        vec![
            (PathBuf::from("root-id"), "a".to_string()),
            (PathBuf::from("ID::a"), "b".to_string()),
        ],
        "the parent of the 2nd level should be the return value of the 1st level (ID::a)"
    );
    assert_eq!(
        undo.expect("results").items,
        vec![(key("root-id", &["a", "b"]), PathBuf::from("ID::a"))]
    );
}

/// An intermediate level (`a`) created by an earlier item is treated as existing by later items
/// of the same job. Measured on a real FS (the mock does not add the items it created).
#[test]
fn create_dirs_treats_intermediate_made_by_earlier_entry_as_existing() {
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    let dir = tempfile::tempdir().expect("temp dir");
    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let parent = dir.path().to_string_lossy().to_string();
    let (job, outcome) = create_dirs_job(fs, &parent, &[&["a", "b"], &["a"], &["a", "c"]]);

    let (result, undo) = run_job_capturing_undo(&job);
    assert!(result.is_ok(), "{result:?}");
    assert!(dir.path().join("a").join("b").is_dir());
    assert!(dir.path().join("a").join("c").is_dir());
    let outcome = outcome.lock().unwrap();
    assert_eq!((outcome.created, outcome.skipped), (3, 1));
    let items = undo.expect("results").items;
    let mut roots: Vec<PathBuf> = Vec::new();
    for (_, r) in &items {
        if !roots.contains(r) {
            roots.push(r.clone());
        }
    }
    // `a\c` is under the `a` created by an earlier item, so it is not counted as a root (a
    // nested root makes Undo fail).
    assert_eq!(roots, vec![dir.path().join("a")]);
}

/// Roots are not nested even for items that differ only in case (`A | a\b`) (#1365). The second
/// item walks the existing `A` by the input spelling `a`, so with a case-sensitive containment
/// check `…\a\b` does not look like it is under `…\A`, and after Undo deletes `A` first it loses
/// sight of `a\b`.
#[test]
fn create_dirs_does_not_nest_roots_that_differ_only_in_case() {
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    let dir = tempfile::tempdir().expect("temp dir");
    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let parent = dir.path().to_string_lossy().to_string();
    let (job, _outcome) = create_dirs_job(fs, &parent, &[&["A"], &["a", "b"]]);

    let (result, undo) = run_job_capturing_undo(&job);
    assert!(result.is_ok(), "{result:?}");
    let items = undo.expect("results").items;
    assert_eq!(
        items,
        vec![
            (key(&parent, &["A"]), dir.path().join("A")),
            (key(&parent, &["a", "b"]), dir.path().join("A")),
        ],
        "the only root is A, and a\\b also belongs to A"
    );
}

/// The "root it belongs to" is recorded in the results per item (#2492). Even an item that
/// created nothing belongs to a known root if the level it walked is under that root (the `a`
/// after `a\b`), and so does an item folded under a root (`a\c`). An item consisting only of
/// existing folders is not recorded.
#[test]
fn create_dirs_attributes_each_entry_to_its_root() {
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::create_dir(dir.path().join("e")).unwrap();
    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let parent = dir.path().to_string_lossy().to_string();
    let (job, _outcome) = create_dirs_job(
        fs,
        &parent,
        &[&["a", "b"], &["a"], &["a", "c"], &["x"], &["e"]],
    );

    let (result, undo) = run_job_capturing_undo(&job);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        undo.expect("results").items,
        vec![
            (key(&parent, &["a", "b"]), dir.path().join("a")),
            (key(&parent, &["a"]), dir.path().join("a")),
            (key(&parent, &["a", "c"]), dir.path().join("a")),
            (key(&parent, &["x"]), dir.path().join("x")),
        ],
        "an item consisting only of the existing e is not recorded"
    );
}

/// `resolve_existing` of an ID-based FS (Google Drive / Box) also returns a same-named
/// **file**. The job does not walk it as a folder and makes that item a failure (#1365). If it
/// were counted as a skip, a folder that was never created would be reported as "existing", and
/// for an intermediate level the job would go and create under the file's id as the parent.
#[test]
fn create_dirs_fails_an_entry_whose_existing_match_is_a_file() {
    // The mock's `get_item` returns a path that was not set up as a directory as a file.
    let inner = Arc::new(MockFileSystem::new(vec![]));
    let fs = Arc::new(
        super::id_based_cross_fs_tests::GdMockFs::new(inner.clone())
            .with_existing("a", "ID::file-a"),
    );
    let (job, outcome) = create_dirs_job(fs, "root-id", &[&["a", "x"], &["b"]]);

    let (result, _undo) = run_job_capturing_undo(&job);
    assert!(result.is_err());
    let outcome = outcome.lock().unwrap();
    assert_eq!(
        outcome.skipped, 0,
        "a file is not counted as an existing folder"
    );
    assert_eq!(outcome.failed.len(), 1);
    assert_eq!(outcome.failed[0].0, "a\\x");
    assert_eq!(
        create_dir_calls(&inner),
        vec![(PathBuf::from("root-id"), "b".to_string())],
        "nothing is created with a file's id as the parent"
    );
}

/// With one item, the real path of the end (whether it was created or already existed) is put
/// into the result; with several items it is not (#1365). The destination of the "open" / "move"
/// that follows a single-item hierarchy input is this, not the Undo root.
#[test]
fn create_dirs_reports_the_chain_only_for_a_single_entry() {
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::create_dir(dir.path().join("a")).unwrap();
    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let parent = dir.path().to_string_lossy().to_string();
    let expected = Some(vec![dir.path().join("a"), dir.path().join("a").join("b")]);

    let (job, outcome) = create_dirs_job(fs.clone(), &parent, &[&["a", "b"]]);
    assert!(run_job_capturing_undo(&job).0.is_ok());
    assert_eq!(outcome.lock().unwrap().chain, expected);

    // Even if everything up to the end already exists, the destination is recorded (it can be
    // opened even though nothing was created).
    let (job, outcome) = create_dirs_job(fs.clone(), &parent, &[&["a", "b"]]);
    assert!(run_job_capturing_undo(&job).0.is_ok());
    assert_eq!(outcome.lock().unwrap().chain, expected);

    let (job, outcome) = create_dirs_job(fs, &parent, &[&["c"], &["d"]]);
    assert!(run_job_capturing_undo(&job).0.is_ok());
    assert_eq!(outcome.lock().unwrap().chain, None);
}

/// On an ID-based FS, the real path of each level is the **real id** that `create_dir` returned
/// (#1365). If an intermediate level were built from its name, going back with `..` or the
/// breadcrumbs would enumerate an id that does not exist.
#[test]
fn create_dirs_chain_carries_the_real_id_of_every_segment() {
    let inner = Arc::new(MockFileSystem::new(vec![]));
    let fs = Arc::new(super::id_based_cross_fs_tests::GdMockFs::new(inner));
    let (job, outcome) = create_dirs_job(fs, "root-id", &[&["a", "b"]]);

    assert!(run_job_capturing_undo(&job).0.is_ok());
    assert_eq!(
        outcome.lock().unwrap().chain,
        Some(vec![PathBuf::from("ID::a"), PathBuf::from("ID::b")])
    );
}

// ---- CreateFilesFromTemplateJob (#2678) ----

fn create_files_job(
    template: crate::domain::shell_new::ShellNewTemplate,
    parent: &std::path::Path,
    names: &[&str],
) -> (CreateFilesFromTemplateJob, Arc<Mutex<CreateFilesOutcome>>) {
    let outcome = Arc::new(Mutex::new(CreateFilesOutcome::default()));
    let job = CreateFilesFromTemplateJob {
        template,
        parent: parent.to_path_buf(),
        names: names.iter().map(|s| s.to_string()).collect(),
        outcome: outcome.clone(),
    };
    (job, outcome)
}

fn data_template(
    content: crate::domain::shell_new::ShellNewContent,
) -> crate::domain::shell_new::ShellNewTemplate {
    crate::domain::shell_new::ShellNewTemplate {
        extension: ".dat".to_string(),
        display_name: "Data".to_string(),
        item_name: None,
        content,
    }
}

/// Creates as many as there are names, with the contents of the template (both `Data` and
/// `FileName`).
#[test]
fn create_files_from_template_creates_all_with_template_content() {
    use crate::domain::shell_new::ShellNewContent;
    let dir = tempfile::tempdir().unwrap();
    let (job, outcome) = create_files_job(
        data_template(ShellNewContent::Data(vec![1, 2, 3])),
        dir.path(),
        &["a.dat", "b.dat", "c.dat"],
    );
    assert_eq!(job.op_type(), file_op::CREATE_FILES_FROM_TEMPLATE);
    assert!(run_job(&job).is_ok());
    for n in ["a.dat", "b.dat", "c.dat"] {
        assert_eq!(std::fs::read(dir.path().join(n)).unwrap(), vec![1, 2, 3]);
    }
    let o = outcome.lock().unwrap();
    assert_eq!(o.created, 3);
    assert!(o.failed.is_empty());
    drop(o);

    let src = dir.path().join("template.src");
    std::fs::write(&src, b"from-file").unwrap();
    let (job, outcome) = create_files_job(
        data_template(ShellNewContent::FileName(src)),
        dir.path(),
        &["copy.dat"],
    );
    assert!(run_job(&job).is_ok());
    assert_eq!(
        std::fs::read(dir.path().join("copy.dat")).unwrap(),
        b"from-file"
    );
    assert_eq!(outcome.lock().unwrap().created, 1);
}

/// An existing name fails only that item, its contents are not overwritten, and the other items
/// are created.
#[test]
fn create_files_existing_name_fails_only_that_item_and_keeps_content() {
    use crate::domain::shell_new::ShellNewContent;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("b.dat"), b"keep").unwrap();
    let (job, outcome) = create_files_job(
        data_template(ShellNewContent::Data(vec![9])),
        dir.path(),
        &["a.dat", "b.dat", "c.dat"],
    );
    assert!(run_job(&job).is_err());
    assert_eq!(std::fs::read(dir.path().join("a.dat")).unwrap(), vec![9]);
    assert_eq!(std::fs::read(dir.path().join("b.dat")).unwrap(), b"keep");
    assert_eq!(std::fs::read(dir.path().join("c.dat")).unwrap(), vec![9]);
    let o = outcome.lock().unwrap();
    assert_eq!(o.created, 2);
    assert_eq!(o.failed.len(), 1);
    assert_eq!(o.failed[0].0, "b.dat");
}

/// If canceled before starting, nothing is created and `OperationCancelled` is returned.
#[test]
fn create_files_cancel_reports_only_created() {
    use crate::domain::shell_new::ShellNewContent;
    let dir = tempfile::tempdir().unwrap();
    let (job, outcome) = create_files_job(
        data_template(ShellNewContent::NullFile),
        dir.path(),
        &["a.dat", "b.dat"],
    );
    let token = std::sync::atomic::AtomicBool::new(true);
    let progress: &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync) =
        &noop_progress;
    let ui = crate::domain::job_ui::NoopJobUiDelegate;
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress,
        cancellation_token: &token,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    assert!(matches!(
        job.execute(&ctx),
        Err(AppError::OperationCancelled)
    ));
    assert!(ctx.transfer_undo.borrow().is_none());
    assert!(!dir.path().join("a.dat").exists());
    assert!(!dir.path().join("b.dat").exists());
    assert_eq!(outcome.lock().unwrap().created, 0);
}

/// The results for Undo are only the `(dest, dest)` of the items that could be created, and if
/// there is a failure, `clean == false`.
#[test]
fn create_files_undo_info_lists_created_paths() {
    use crate::domain::shell_new::ShellNewContent;
    let dir = tempfile::tempdir().unwrap();
    let (job, _) = create_files_job(
        data_template(ShellNewContent::NullFile),
        dir.path(),
        &["a.dat", "b.dat"],
    );
    let (result, undo) = run_job_capturing_undo(&job);
    assert!(result.is_ok());
    let undo = undo.expect("results are written");
    assert!(undo.clean);
    assert_eq!(
        undo.items,
        vec![
            (dir.path().join("a.dat"), dir.path().join("a.dat")),
            (dir.path().join("b.dat"), dir.path().join("b.dat")),
        ]
    );

    let (job, _) = create_files_job(
        data_template(ShellNewContent::NullFile),
        dir.path(),
        &["b.dat", "c.dat"],
    );
    let (result, undo) = run_job_capturing_undo(&job);
    assert!(result.is_err());
    let undo = undo.expect("results are written even on partial success");
    assert!(!undo.clean);
    assert_eq!(
        undo.items,
        vec![(dir.path().join("c.dat"), dir.path().join("c.dat"))]
    );
}

/// A failure that could not remove its half-created leftovers (`left_behind`) is counted as a
/// failure and also recorded in the results (so that Undo can send it to the Recycle Bin;
/// raised again in the PR#2694 review P2). A failure whose leftovers were removed is not
/// recorded in the results.
#[test]
fn create_files_records_a_failed_item_that_was_left_behind() {
    use crate::infrastructure::shell_new::TemplateCreateError;
    use std::path::Path;

    let mut items = Vec::new();
    let mut outcome = CreateFilesOutcome::default();
    let failed = |left_behind| {
        Err(TemplateCreateError {
            error: AppError::Io(std::io::Error::other("disk full")),
            left_behind,
        })
    };

    let r = super::super::jobs::record_template_result(
        failed(true),
        Path::new(r"C:\d\stuck.txt"),
        &mut items,
        &mut outcome,
    );
    assert!(r.is_err());
    let r = super::super::jobs::record_template_result(
        failed(false),
        Path::new(r"C:\d\clean.txt"),
        &mut items,
        &mut outcome,
    );
    assert!(r.is_err());
    let r = super::super::jobs::record_template_result(
        Ok(()),
        Path::new(r"C:\d\ok.txt"),
        &mut items,
        &mut outcome,
    );
    assert!(r.is_ok());

    assert_eq!(
        items,
        vec![
            (
                PathBuf::from(r"C:\d\stuck.txt"),
                PathBuf::from(r"C:\d\stuck.txt")
            ),
            (PathBuf::from(r"C:\d\ok.txt"), PathBuf::from(r"C:\d\ok.txt")),
        ],
        "only the left-behind failure and the successes are recorded in the results"
    );
    assert_eq!(outcome.created, 1);
    let failed_names: Vec<&str> = outcome.failed.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(failed_names, vec!["stuck.txt", "clean.txt"]);
}
