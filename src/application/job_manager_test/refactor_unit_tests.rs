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
            "new() 後はストアに当該ジョブのトークンが入っているべき"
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
        "Drop 後はストアから当該ジョブのトークンが消えているべき"
    );
}

#[test]
fn test_cancellation_guard_token_starts_false() {
    let store: CancellationTokenStore = Arc::new(Mutex::new(HashMap::new()));
    let guard = CancellationGuard::new(&store, JobId::from_raw(1));
    assert!(
        !guard.token().load(std::sync::atomic::Ordering::Relaxed),
        "初期値は false であるべき"
    );
}

// ---- Job execution ----

fn noop_progress(_: crate::domain::file_system::ProgressInfo) {}
fn noop_token() -> std::sync::atomic::AtomicBool {
    std::sync::atomic::AtomicBool::new(false)
}

/// ジョブを単体で（ワーカースレッドを介さず）実行するヘルパー。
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
        transfer_undo: std::cell::RefCell::new(None),
    };
    job.execute(&ctx)
}

#[test]
fn test_create_dir_job_calls_fs() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let path = PathBuf::from("C:\\test\\new_dir");

    let job = CreateDirJob {
        path: path.clone(),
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
            .any(|c| matches!(c, CallLog::CreateDir(p) if p == &path))
    );
}

#[test]
fn test_create_file_job_uses_explicit_name() {
    // 一意名の解決は presentation 側へ移ったため、ジョブは渡された名前をそのまま作成する（#541）。
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\test\\New File"]));

    let job = CreateFileJob {
        parent_path: PathBuf::from("C:\\test"),
        name: "New File (2)".to_string(),
        fs: fs.clone(),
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
        "渡した名前でファイルが作成されるべき: {:?}",
        calls
    );
}

#[test]
fn test_job_unsupported_fs_returns_error() {
    let fs = Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])));

    let job = CreateDirJob {
        path: PathBuf::from("C:\\x"),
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
        other => panic!("期待と異なるエラー: {:?}", other),
    }
}

// ---- JobManager の状態追跡 ----

#[test]
fn test_job_manager_tracks_status() {
    use crate::tests::mocks::CapturingFileOperationNotifier;

    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let manager = JobManager::new(notifier);

    let id = manager
        .request_create_dir(PathBuf::from("C:\\test\\d"), fs, None)
        .expect("create_dir はジョブを投入するはず");

    // ワーカーが完了するまで待つ
    std::thread::sleep(std::time::Duration::from_millis(100));

    // registry は実行中追跡専用のため、完了したジョブのエントリは削除され `None` を返す（#450）。
    assert_eq!(manager.job_status(id), None);
    assert_eq!(manager.job_status(JobId(99999)), None);
}

#[test]
fn test_concurrent_lane_runs_in_parallel() {
    use crate::tests::mocks::CapturingFileOperationNotifier;
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Concurrent レーンのジョブが本当に並列実行されることを検証する。
    // 2 ジョブが Barrier(2) で互いの到達を待ち合わせるため、直列実行なら永久に揃わずタイムアウトする。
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

    // 両ジョブが完了するまで待つ（並列でなければ Barrier で揃わずタイムアウトする）。
    let mut waited = 0;
    while counter.load(Ordering::SeqCst) < 2 && waited < 2000 {
        std::thread::sleep(std::time::Duration::from_millis(1));
        waited += 1;
    }

    assert_eq!(
        counter.load(Ordering::SeqCst),
        2,
        "両 Concurrent ジョブが並列実行されるべき"
    );
    // 完了したジョブは registry から削除される（#450）。
    assert_eq!(manager.job_status(id1), None);
    assert_eq!(manager.job_status(id2), None);
}

#[test]
fn test_exclusive_lane_runs_serially_in_fifo_order() {
    use crate::tests::mocks::CapturingFileOperationNotifier;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Exclusive レーンのジョブが「同時に 2 件以上実行されない（単一ワーカー）」かつ
    // 「投入順に実行される（FIFO）」ことを検証する。並列性テスト
    // (test_concurrent_lane_runs_in_parallel) と対になる直列性の検証。
    // worker_loop を per-job spawn へ並列化すると、各ジョブの保持時間中に実行が
    // 重なって max_concurrent > 1 となり、本テストが失敗する。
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
            // 実行順を投入順（FIFO）の検証用に記録する。
            self.order.lock().unwrap().push(self.index);
            // 現在の同時実行数を測る。直列なら常に 1。
            let current = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_concurrent.fetch_max(current, Ordering::SeqCst);
            // 並列化された場合に実行が重なるよう保持時間を設ける。
            std::thread::sleep(std::time::Duration::from_millis(20));
            self.active.fetch_sub(1, Ordering::SeqCst);
            self.completed.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn lane(&self) -> JobLane {
            JobLane::Exclusive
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

    // 全ジョブが完了するまで待つ。
    let mut waited = 0;
    while completed.load(Ordering::SeqCst) < N && waited < 5000 {
        std::thread::sleep(std::time::Duration::from_millis(1));
        waited += 1;
    }

    assert_eq!(
        completed.load(Ordering::SeqCst),
        N,
        "全 Exclusive ジョブが完了するべき"
    );
    assert_eq!(
        max_concurrent.load(Ordering::SeqCst),
        1,
        "Exclusive レーンは同時に 2 件以上実行してはならない（単一ワーカー直列）"
    );
    assert_eq!(
        *order.lock().unwrap(),
        (0..N).collect::<Vec<_>>(),
        "Exclusive レーンは投入順（FIFO）に実行するべき"
    );
}

#[test]
fn test_exclusive_queued_job_cancelled_before_run() {
    use crate::tests::mocks::CapturingFileOperationNotifier;
    use std::sync::atomic::{AtomicBool, Ordering};

    // submit がキャンセルトークンを採番し registry に登録するため、キュー待機中の
    // ジョブも request_cancel でキャンセルできることを検証する。
    // 先行ジョブ A が単一ワーカーを占有している間に後続ジョブ B を投入し、B が
    // キューで待機中にキャンセルする。B の execute 本体は実行されず（worker_loop が
    // 実行前のトークンで Cancelled 打ち切り）、B の完了は OperationCancelled になる。

    // A: gate が開くまで worker を占有し続けるジョブ。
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
            // gate が開く（テストが B を投入・キャンセルする）まで worker を占有する。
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
    }

    // B: 実行されたら executed を立てるジョブ（キャンセルされれば立たない）。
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
    }

    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let completions = notifier.completions.clone();
    let manager = JobManager::new(notifier);

    let a_started = Arc::new(AtomicBool::new(false));
    let a_gate = Arc::new(AtomicBool::new(false));
    let a_executed = Arc::new(AtomicBool::new(false));
    let b_executed = Arc::new(AtomicBool::new(false));

    // A を投入し、worker が A の実行を開始するまで待つ。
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
        "先行ジョブ A が実行開始し worker を占有しているべき"
    );

    // B を投入。A が worker を占有中のため B はキューで待機する。
    let id_b = manager.submit(Box::new(MarkerJob {
        executed: b_executed.clone(),
    }));

    // submit が registry に登録したため、待機中の B は Queued として観測できる。
    assert_eq!(
        manager.job_status(id_b),
        Some(JobStatus::Queued),
        "worker 占有中に投入した B は registry に Queued として登録されるべき"
    );

    // キュー待機中の B をキャンセルし、A を解放する。
    manager.request_cancel(id_b);
    a_gate.store(true, Ordering::SeqCst);

    // A・B の完了通知が揃うまで待つ。
    let mut waited = 0;
    while completions.lock().unwrap().len() < 2 && waited < 5000 {
        std::thread::sleep(std::time::Duration::from_millis(1));
        waited += 1;
    }

    assert!(a_executed.load(Ordering::SeqCst), "A は実行されるべき");
    assert!(
        !b_executed.load(Ordering::SeqCst),
        "キュー待機中にキャンセルされた B の本体は実行されないべき"
    );

    // B の完了は OperationCancelled として通知されるべき（op_type で B を識別する）。
    // エラー種別まで検証する: notifier は文字列で保持するため、Display 文字列を
    // `AppError::OperationCancelled` のものと突き合わせる（他のエラーへの退行を捕捉）。
    let logs = completions.lock().unwrap();
    let b_completion = logs
        .iter()
        .find(|(op_type, _)| *op_type == crate::application::job_manager::file_op::CREATE_FILE);
    assert_eq!(
        b_completion.map(|(_, res)| res.clone()),
        Some(Err(AppError::OperationCancelled.to_string())),
        "キャンセルされた B の完了は OperationCancelled で通知されるべき: {:?}",
        *logs
    );
    drop(logs);

    // 完了したジョブは registry から削除される（#450）。
    assert_eq!(manager.job_status(id_a), None);
    assert_eq!(manager.job_status(id_b), None);
}
