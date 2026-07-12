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
