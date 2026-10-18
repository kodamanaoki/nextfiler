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
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx)
}

/// `run_job` に加えて、ジョブが `ctx.transfer_undo` へ書き出した実績も返す（#1079）。
/// `JobManager::run_job` と同じく **成否に関わらず** `take()` する。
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

/// #2344: ジョブが持つ親ウィンドウを、そのまま FS の `create_file` へ渡す。
/// 渡さないと、ローカル FS がシェルの確認・昇格の UI を出すときの親を失う。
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
    // #1079: 一意名の解決はジョブ（ワーカースレッド）の責務。既存の "New File" を避けて
    // "New File (2)" で作成すること。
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
        "既存名を避けて採番された名前で作成されるべき: {:?}",
        calls
    );
}

/// #1079: 生成物を Undo が特定できるよう、ジョブは **FS が返した実パス**を完了通知へ載せる。
/// `(親ディレクトリ, 生成物)` の 1 対で運ぶ（presentation 側が `Create` レコードを組む）。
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
    let undo = undo.expect("生成ジョブは実績を載せるべき");
    assert_eq!(
        undo.items,
        vec![(
            PathBuf::from("C:\\test"),
            PathBuf::from("C:\\test\\New File (2)")
        )]
    );
}

/// #1079: 作成に失敗したら実績を載せない。生成物が無いのにレコードを積むと、`Z` が存在しない
/// パスを削除しにいく。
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
    assert!(undo.is_none(), "失敗時に生成物の実績を載せてはいけない");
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
        other => panic!("期待と異なるエラー: {:?}", other),
    }
}

// ---- JobManager の状態追跡 ----

#[test]
fn test_job_manager_tracks_status() {
    use crate::tests::mocks::CapturingFileOperationNotifier;

    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let manager = JobManager::new(notifier.clone());

    let id = manager
        .request_create_dir(PathBuf::from("C:\\test"), "d".to_string(), fs, None)
        .expect("create_dir はジョブを投入するはず");

    // ワーカーが完了するまで待つ。registry からの削除は `notify_complete` より前に行われるため、
    // 完了通知を観測した時点で `job_status` は確実に `None` を返す。
    notifier.wait_for_completion(file_op::CREATE_DIR);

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

        fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
            None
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

// ---- ApplyViewPropsJob (#485 サブツリー走査) ----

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
    // C:\root ├ a ├ a1 (leaf) └ b (leaf) + f.txt(ファイルは無視)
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
    // DFS 順で子孫フォルダーのみ（ファイルは除外・起点自身は含めない）。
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
    // reparse point（junction）は収集も再帰もしない。
    assert_eq!(
        *collected.lock().unwrap(),
        vec!["file:///C:/root/normal".to_string()]
    );
}

#[test]
fn test_apply_view_props_job_propagates_root_error_but_skips_descendant_errors() {
    use crate::domain::file_system::{FileItem, FileType};
    use crate::domain::virtual_path::VirtualPath;

    // 起点自身が読めない → ジョブ失敗（0 件と区別）。
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let job = ApplyViewPropsJob {
        start: VirtualPath::from_physical(PathBuf::from(r"C:\missing")),
        fs,
        collected: Arc::new(Mutex::new(Vec::new())),
    };
    assert!(run_job(&job).is_err(), "起点の列挙エラーは伝播する");

    // 配下が読めない子（bad）は、その子自身は収集しつつ subtree エラーはスキップして続行。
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
    // C:\root\bad は listing 未登録 → 列挙エラー（スキップされる）。good は空 listing。
    fs2.set_directory_listing(PathBuf::from(r"C:\root\good"), vec![]);
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job2 = ApplyViewPropsJob {
        start: VirtualPath::from_physical(PathBuf::from(r"C:\root")),
        fs: fs2,
        collected: collected.clone(),
    };
    assert!(
        run_job(&job2).is_ok(),
        "配下のエラーはジョブ全体を失敗させない"
    );
    assert_eq!(
        *collected.lock().unwrap(),
        vec![
            "file:///C:/root/bad".to_string(),
            "file:///C:/root/good".to_string()
        ],
        "bad は収集し（実在フォルダー）、その配下エラーは黙ってスキップ"
    );
}

// ---- PreviewJob キャンセル（#795）----

/// テキストを 1 件返すだけのスタブ解決器。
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

/// 通知回数を数えるスパイ notifier。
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
        "未キャンセルなら結果を 1 回通知する"
    );
}

#[test]
fn preview_job_skips_notification_when_pre_cancelled() {
    // 選択が高速に移動して実行前に request_cancel された状況（#795 受け入れ条件）。
    assert_eq!(
        run_preview_job(true),
        0,
        "実行前にキャンセル済みなら通知しない（前の生成が破棄される）"
    );
}

/// 失敗を返すだけのスタブ解決器。`AppError` は `Clone` でないため、渡す 1 回分を
/// `Mutex<Option<_>>` で預かって `take()` する。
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
            .expect("resolve は 1 回だけ呼ぶ"))
    }
}

/// 直近の payload を捕まえるスパイ notifier。
#[derive(Default)]
struct CapturingPreviewNotifier {
    last: Mutex<Option<PreviewReadyPayload>>,
}
impl PreviewReadyNotifier for CapturingPreviewNotifier {
    fn notify_preview_ready(&self, payload: PreviewReadyPayload) {
        *self.last.lock().unwrap() = Some(payload);
    }
}

/// `resolver` が返した `err` から `PreviewJob` 実行後のメタ表示理由を取り出す。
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
        .expect("通知が届くべき");
    match payload.result {
        crate::application::preview::PreviewResult::Meta(meta) => meta.reason,
        other => panic!("Meta フォールバックへ落ちるべき: {other:?}"),
    }
}

/// **書庫が鍵を要求した失敗／預かっている鍵が拒否された失敗は、`DecodeFailed` に潰さず
/// 理由を運ぶ**（#2177）。プレビューはここでしか鍵が要ることを利用者に見せられない
/// ——潰すと「プレビューを生成できませんでした」しか出ず、鍵を入れる導線に気づけない。
///
/// それ以外の失敗（汎用の `ArchiveError` 等）は従来どおり `DecodeFailed` のままであることも
/// 一緒に固定する（片方だけ直すと退行が見えない）。
#[test]
fn preview_job_reports_a_password_required_archive_as_such() {
    assert_eq!(
        preview_job_meta_reason(AppError::ArchivePasswordRequired("a.rar".to_string())),
        crate::application::preview::MetaReason::ArchivePasswordRequired {
            archive: "a.rar".to_string()
        },
        "鍵が要る書庫の失敗が DecodeFailed に潰れている"
    );
    assert_eq!(
        preview_job_meta_reason(AppError::ArchivePasswordIncorrect("a.rar".to_string())),
        crate::application::preview::MetaReason::ArchivePasswordIncorrect {
            archive: "a.rar".to_string()
        },
        "鍵が拒否された失敗が DecodeFailed に潰れている"
    );
    assert_eq!(
        preview_job_meta_reason(AppError::ArchiveError("x".into())),
        crate::application::preview::MetaReason::DecodeFailed,
        "鍵と無関係な失敗まで理由付きへ変わっている"
    );
}

// ---- list_jobs (#2018 ジョブ一覧の土台) ----

/// [`JobManager::list_jobs`] の検証用に、gate が開くまでワーカーを占有し続けるジョブ。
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
            "テストが gate を開くの",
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

/// `(ジョブ, 実行開始フラグ, gate)` を組む。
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

/// 一覧の主目的——**待機中と実行中の両方**が、レーン・操作種別つきで投入順に出ること。
///
/// 実行中だけを返す実装だと、Exclusive レーンのキューで順番待ちしているジョブは今日と同じく
/// UI から見えないままになる（それが #1354 の欠けているもの）。
#[test]
fn list_jobs_reports_both_the_running_and_the_queued_job() {
    use crate::tests::mocks::CapturingFileOperationNotifier;
    use std::sync::atomic::Ordering;

    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let completions = notifier.completions.clone();
    let manager = JobManager::new(notifier);

    // A を投入し、単一ワーカーを占有するまで待つ。
    let (job_a, a_started, a_gate) = list_jobs_gate(
        crate::application::job_manager::file_op::COPY_ITEMS,
        JobLane::Exclusive,
    );
    let id_a = manager.submit(job_a);
    crate::tests::wait::until(
        || a_started.load(Ordering::SeqCst),
        "先行ジョブ A の実行開始",
    );

    // B はキューで待つ（A がワーカーを占有中）。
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
        "実行中の A と待機中の B が、レーン・操作種別つきで投入順に並ぶべき"
    );
    // 投入時刻は投入順に単調（同じ時計の刻みに収まれば等しい）。
    assert!(
        jobs[0].submitted_at <= jobs[1].submitted_at,
        "投入時刻が投入順に並んでいるべき"
    );

    a_gate.store(true, Ordering::SeqCst);
    b_gate.store(true, Ordering::SeqCst);
    crate::tests::wait::until(|| completions.lock().unwrap().len() >= 2, "A・B の完了通知");
}

/// 完了したジョブは一覧から消える（#450 の「registry は実行中追跡専用」を崩さない）。
///
/// ここが残る実装にすると、長時間セッションで一覧が際限なく伸びる。完了の見返しは別の
/// リングバッファ（#2020）の仕事。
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
    crate::tests::wait::until(|| started.load(Ordering::SeqCst), "ジョブの実行開始");
    assert_eq!(manager.list_jobs().len(), 1, "実行中は一覧に出るべき");

    gate.store(true, Ordering::SeqCst);
    crate::tests::wait::until(|| !completions.lock().unwrap().is_empty(), "完了通知");

    assert!(
        manager.list_jobs().is_empty(),
        "完了したジョブは registry から消えるので一覧にも出ないべき（#450）"
    );
}

/// **中止を頼んだことが記述子に出ること（#2019）。**
///
/// `request_cancel` はトークンを立てるだけで registry を変えない。待機中のジョブは
/// **ワーカーが取り出すまで `Queued` のまま**なので、`status` だけを見る一覧では中止を
/// 押しても行が何一つ変わらない——先頭で長い転送が走っていればその間ずっと、
/// **押しても何も起きないボタン**に見える（2026-09-09 の実機検証で実際にそう見えた）。
///
/// 待機中の B にだけ中止を頼み、**実行中の A は旗が立たないまま**であることも同時に見る
/// （全件 `true` を返す実装で緑にならないように）。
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
        "先行ジョブ A の実行開始",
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
        "中止を頼んだ B にだけ旗が立ち、状態は `Queued` のままであるべき\
         （状態が変わらないからこそ、旗を出さないと UI で中止が見えない）"
    );

    a_gate.store(true, Ordering::SeqCst);
    b_gate.store(true, Ordering::SeqCst);
    crate::tests::wait::until(|| completions.lock().unwrap().len() >= 2, "A・B の完了通知");
}

/// Concurrent レーンのジョブが `Concurrent` として出ること。
///
/// レーンを `Exclusive` 決め打ちで積むと、一覧は「順番を待っている」と「既に走っている」を
/// 区別できなくなる——「残り N 件」が Concurrent まで数えている既存の欠陥（#2022）と同じ
/// 間違いを、記述子の側で作り直すことになる。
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
        "Concurrent ジョブの実行開始",
    );

    let jobs = manager.list_jobs();
    assert_eq!(
        jobs.iter().map(|d| d.lane).collect::<Vec<_>>(),
        vec![JobLane::Concurrent],
        "Concurrent レーンのジョブは Concurrent として出るべき"
    );

    gate.store(true, Ordering::SeqCst);
    crate::tests::wait::until(|| !completions.lock().unwrap().is_empty(), "完了通知");
}

// ---- CreateDirsJob（#1365）----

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

/// 既にある段は作らず、無い段だけを作る。葉まで既にある項目はスキップに数える。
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

    // 葉まで既にある項目だけなら、何も作らずスキップに数える。
    let (job, outcome) = create_dirs_job(fs.clone(), "C:\\test", &[&["a"]]);
    let before = create_dir_calls(&fs).len();
    assert!(run_job(&job).is_ok());
    assert_eq!(create_dir_calls(&fs).len(), before, "既存の葉は作らない");
    let outcome = outcome.lock().unwrap();
    assert_eq!((outcome.created, outcome.skipped), (0, 1));
}

/// Undo の対象は各項目で最初に新規になった段（根）だけ。既存の `a` は含めない。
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
    let undo = undo.expect("新規に作った項目があれば実績を載せる");
    assert_eq!(
        undo.items,
        vec![(
            key("C:\\test", &["a", "x", "y"]),
            PathBuf::from("C:\\test\\a\\x")
        )]
    );
    assert!(undo.clean);
    // 根の下の段（y）も作った数には入る。
    assert_eq!(outcome.lock().unwrap().created, 2);
}

/// 葉と同名のファイルがある項目は失敗にするが、後続の項目は作り続ける。実績は残し、
/// 失敗があるので `clean` は偽、ジョブは `Err` を返す。
#[test]
fn create_dirs_continues_after_a_failed_entry() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\test\\f"]));
    let (job, outcome) = create_dirs_job(fs.clone(), "C:\\test", &[&["f"], &["g"]]);

    let (result, undo) = run_job_capturing_undo(&job);
    assert!(result.is_err(), "失敗した項目があれば Err");
    assert_eq!(
        create_dir_calls(&fs),
        vec![(PathBuf::from("C:\\test"), "g".to_string())],
        "失敗した項目の後続も作る"
    );
    let outcome = outcome.lock().unwrap();
    assert_eq!(outcome.created, 1);
    assert_eq!(outcome.failed.len(), 1);
    assert_eq!(outcome.failed[0].0, "f");
    let undo = undo.expect("作れた分の実績は失敗でも載せる");
    assert_eq!(undo.items.len(), 1);
    assert!(!undo.clean);
}

/// 次の段の親は `create_dir` の**戻り値**。id ベースの FS では合成パスが無効なため。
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
        "2 段目の親は 1 段目の戻り値（ID::a）であるべき"
    );
    assert_eq!(
        undo.expect("実績").items,
        vec![(key("root-id", &["a", "b"]), PathBuf::from("ID::a"))]
    );
}

/// 前の項目が作った中間（`a`）は、同じジョブの後の項目から既存として扱われる。実 FS で測る
/// （モックは作った項目を足さない）。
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
    let items = undo.expect("実績").items;
    let mut roots: Vec<PathBuf> = Vec::new();
    for (_, r) in &items {
        if !roots.contains(r) {
            roots.push(r.clone());
        }
    }
    // `a\c` は前の項目が作った `a` の配下なので根に数えない（入れ子の根は Undo を失敗させる）。
    assert_eq!(roots, vec![dir.path().join("a")]);
}

/// 大文字小文字だけが違う項目（`A | a\b`）でも根を入れ子にしない（#1365）。2 つめの項目は
/// 既存の `A` を入力の綴り `a` で辿るので、大文字小文字を区別する包含判定では `…\a\b` が
/// `…\A` の配下に見えず、Undo が先に `A` を消した後で `a\b` を見失う。
#[test]
fn create_dirs_does_not_nest_roots_that_differ_only_in_case() {
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    let dir = tempfile::tempdir().expect("temp dir");
    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let parent = dir.path().to_string_lossy().to_string();
    let (job, _outcome) = create_dirs_job(fs, &parent, &[&["A"], &["a", "b"]]);

    let (result, undo) = run_job_capturing_undo(&job);
    assert!(result.is_ok(), "{result:?}");
    let items = undo.expect("実績").items;
    assert_eq!(
        items,
        vec![
            (key(&parent, &["A"]), dir.path().join("A")),
            (key(&parent, &["a", "b"]), dir.path().join("A")),
        ],
        "根は A だけで、a\\b も A に属する"
    );
}

/// 項目ごとに「属する根」を実績へ載せる（#2492）。作らなかった項目でも、辿った段が既知の根の
/// 配下ならその根に属し（`a\b` の後の `a`）、根の配下に畳まれた項目（`a\c`）も同じ。既存の
/// フォルダーだけの項目は載せない。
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
        undo.expect("実績").items,
        vec![
            (key(&parent, &["a", "b"]), dir.path().join("a")),
            (key(&parent, &["a"]), dir.path().join("a")),
            (key(&parent, &["a", "c"]), dir.path().join("a")),
            (key(&parent, &["x"]), dir.path().join("x")),
        ],
        "既存の e だけの項目は載らない"
    );
}

/// id ベースの FS（Google Drive / Box）の `resolve_existing` は同名の**ファイル**も返す。
/// それをフォルダーとして辿らず、その項目を失敗にする（#1365）。スキップに数えると、作られて
/// いないフォルダーを「既存」と報告し、中間の段ならファイルの id を親にして作りにいく。
#[test]
fn create_dirs_fails_an_entry_whose_existing_match_is_a_file() {
    // モックの `get_item` は、ディレクトリとして仕込んでいないパスをファイルとして返す。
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
        "ファイルを既存のフォルダーとして数えない"
    );
    assert_eq!(outcome.failed.len(), 1);
    assert_eq!(outcome.failed[0].0, "a\\x");
    assert_eq!(
        create_dir_calls(&inner),
        vec![(PathBuf::from("root-id"), "b".to_string())],
        "ファイルの id を親にして作りにいかない"
    );
}

/// 1 項目なら末端の実パス（作った・既にあったを問わない）を結果に載せ、複数項目なら載せない
/// （#1365）。1 項目の階層入力に続く「開く」「移動」の宛先は、Undo の根ではなくこれ。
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

    // 末端まで既にあっても宛先は載る（何も作らなくても開ける）。
    let (job, outcome) = create_dirs_job(fs.clone(), &parent, &[&["a", "b"]]);
    assert!(run_job_capturing_undo(&job).0.is_ok());
    assert_eq!(outcome.lock().unwrap().chain, expected);

    let (job, outcome) = create_dirs_job(fs, &parent, &[&["c"], &["d"]]);
    assert!(run_job_capturing_undo(&job).0.is_ok());
    assert_eq!(outcome.lock().unwrap().chain, None);
}

/// id ベースの FS では、各段の実パスは `create_dir` が返した**実 id**（#1365）。中間の段を
/// 名前で組むと、`..` やパンくずで戻った先が存在しない id を列挙する。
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

// ---- CreateFilesFromTemplateJob（#2678）----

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

/// 名前の数だけ、テンプレートの中身で作る（`Data` も `FileName` も）。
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

/// 既存の名前はその項目だけ失敗し、中身は上書きされず、他の項目は作られる。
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

/// 開始前に取り消されていれば何も作らず、`OperationCancelled` を返す。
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

/// Undo 用の実績は作れた項目の `(dest, dest)` だけで、失敗があれば `clean == false`。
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
    let undo = undo.expect("実績が書かれる");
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
    let undo = undo.expect("部分成功でも実績が書かれる");
    assert!(!undo.clean);
    assert_eq!(
        undo.items,
        vec![(dir.path().join("c.dat"), dir.path().join("c.dat"))]
    );
}

/// 作りかけを消せずに残した失敗（`left_behind`）は、失敗に数えつつ実績へも載せる（Undo が
/// ごみ箱へ送れるように。PR#2694 レビュー P2 の再指摘）。消せた失敗は実績へ載せない。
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
        "残した失敗と成功だけが実績に載る"
    );
    assert_eq!(outcome.created, 1);
    let failed_names: Vec<&str> = outcome.failed.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(failed_names, vec!["stuck.txt", "clean.txt"]);
}
