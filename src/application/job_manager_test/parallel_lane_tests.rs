//! Exclusive レーンの並列化（#1475）——資源キーの交わらないジョブだけが並走する。
//!
//! 純粋な選択規則は `scheduler.rs` のテストが持つ。ここでは `JobManager` を実際に回し、
//! **ディスパッチャがその規則どおりにスレッドを起こす**ことと、既定（オフ）では #445 以来の
//! FIFO 直列のままであることを固定する。ジョブは関門（`gate`）が開くまで実行中に留まる
//! 形で、「同時に `Running` になった」「ならなかった」を観測する（#1689 の型）。

use super::super::*;
use crate::domain::file_system::ResourceKey;
use crate::tests::mocks::CapturingFileOperationNotifier;
use crate::tests::wait;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// 関門が開くまで実行中に留まり、走り出した順を記録するジョブ。キーは注入する。
struct KeyedGateJob {
    label: &'static str,
    keys: Vec<ResourceKey>,
    gate: Arc<AtomicBool>,
    started: Arc<Mutex<Vec<&'static str>>>,
    active: Arc<AtomicUsize>,
    max_active: Arc<AtomicUsize>,
}

impl FileJob for KeyedGateJob {
    fn op_type(&self) -> usize {
        file_op::COPY_ITEMS
    }

    fn execute(&self, _ctx: &JobContext) -> Result<(), AppError> {
        self.started.lock().unwrap().push(self.label);
        let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_active.fetch_max(now, Ordering::SeqCst);
        wait::until(|| self.gate.load(Ordering::SeqCst), "関門が開くこと");
        self.active.fetch_sub(1, Ordering::SeqCst);
        Ok(())
    }

    fn resource_keys(&self) -> Vec<ResourceKey> {
        self.keys.clone()
    }
}

/// `resource_keys` を宣言しない（既定＝`All`）ジョブ。
struct UndeclaredGateJob(KeyedGateJob);

impl FileJob for UndeclaredGateJob {
    fn op_type(&self) -> usize {
        self.0.op_type()
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        self.0.execute(ctx)
    }
}

fn volume(text: &str) -> ResourceKey {
    ResourceKey::Volume(text.encode_utf16().collect())
}

struct Harness {
    notifier: Arc<CapturingFileOperationNotifier>,
    manager: JobManager,
    gate: Arc<AtomicBool>,
    started: Arc<Mutex<Vec<&'static str>>>,
    active: Arc<AtomicUsize>,
    max_active: Arc<AtomicUsize>,
}

impl Harness {
    fn new(parallel: bool) -> Self {
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        let manager = JobManager::new(notifier.clone());
        manager.set_parallel_transfers(parallel);
        Self {
            notifier,
            manager,
            gate: Arc::new(AtomicBool::new(false)),
            started: Arc::new(Mutex::new(Vec::new())),
            active: Arc::new(AtomicUsize::new(0)),
            max_active: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn job(&self, label: &'static str, keys: Vec<ResourceKey>) -> KeyedGateJob {
        KeyedGateJob {
            label,
            keys,
            gate: self.gate.clone(),
            started: self.started.clone(),
            active: self.active.clone(),
            max_active: self.max_active.clone(),
        }
    }

    fn submit(&self, label: &'static str, keys: Vec<ResourceKey>) -> JobId {
        self.manager.submit(Box::new(self.job(label, keys)))
    }

    fn started(&self) -> Vec<&'static str> {
        self.started.lock().unwrap().clone()
    }

    fn wait_started(&self, count: usize) {
        wait::until(
            || self.started.lock().unwrap().len() >= count,
            &format!("{count} 本のジョブの開始"),
        );
    }

    /// 関門を開けて全部終わらせる。
    fn finish(&self, count: usize) {
        self.gate.store(true, Ordering::SeqCst);
        self.notifier.wait_for_completion_count(count);
    }
}

/// 並列オン: キーの交わらない 2 本は同時に `Running` になる。
#[test]
fn parallel_on_runs_disjoint_jobs_concurrently() {
    let h = Harness::new(true);
    let a = h.submit("a", vec![volume("C"), volume("D")]);
    let b = h.submit("b", vec![volume("E"), volume("F")]);

    h.wait_started(2);
    assert_eq!(h.manager.job_status(a), Some(JobStatus::Running));
    assert_eq!(h.manager.job_status(b), Some(JobStatus::Running));
    assert_eq!(h.max_active.load(Ordering::SeqCst), 2);

    h.finish(2);
}

/// 並列オン: キーが交わる 2 本は投入順に直列（2 本目は 1 本目が終わるまで `Queued`）。
#[test]
fn parallel_on_keeps_overlapping_jobs_fifo() {
    let h = Harness::new(true);
    let a = h.submit("a", vec![volume("C"), volume("D")]);
    h.wait_started(1);
    let b = h.submit("b", vec![volume("D"), volume("E")]);

    // 来ないことの確認なので短い上限のまま（#1689）。
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(h.started(), vec!["a"], "D を共有する b が a と並走した");
    assert_eq!(h.manager.job_status(b), Some(JobStatus::Queued));

    h.gate.store(true, Ordering::SeqCst);
    h.notifier.wait_for_completion_count(2);
    assert_eq!(h.started(), vec!["a", "b"]);
    assert_eq!(h.max_active.load(Ordering::SeqCst), 1);
    assert_eq!(h.manager.job_status(a), None);
}

/// 並列オン: 綴りの大小だけが違うキーは同じ資源（`\\SERVER\Share` と `\\server\share`）。
#[test]
fn parallel_on_treats_case_only_aliases_as_the_same_key() {
    let h = Harness::new(true);
    let share = |s: &str| ResourceKey::Share(s.encode_utf16().collect());
    h.submit("a", vec![share(r"\\SERVER\Share")]);
    h.wait_started(1);
    let b = h.submit("b", vec![share(r"\\server\share")]);

    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(h.started(), vec!["a"], "大小だけが違う共有へ同時に走った");
    assert_eq!(h.manager.job_status(b), Some(JobStatus::Queued));

    h.finish(2);
}

/// 並列オン: 待たされたジョブのキーは後続に追い越されない（設計文書の A / B / C）。
/// B（D→E）が A（C→D）を待つ間、C（E→F）は E を追い越せず、無関係な X→Y は通る。
#[test]
fn parallel_on_forbids_overtaking_a_waiting_job() {
    let h = Harness::new(true);
    h.submit("a", vec![volume("C"), volume("D")]);
    h.wait_started(1);
    h.submit("b", vec![volume("D"), volume("E")]);
    h.submit("c", vec![volume("E"), volume("F")]);
    h.submit("x", vec![volume("X"), volume("Y")]);

    h.wait_started(2);
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(h.started(), vec!["a", "x"], "c が待機中の b を追い越した");

    h.finish(4);
    assert_eq!(h.started(), vec!["a", "x", "b", "c"]);
}

/// 並列オン: `resource_keys` を宣言しないジョブは既定の `All` で、何とも並走しない。
#[test]
fn undeclared_jobs_stay_serial_when_parallel_is_on() {
    let h = Harness::new(true);
    h.manager
        .submit(Box::new(UndeclaredGateJob(h.job("u", Vec::new()))));
    h.wait_started(1);
    let b = h.submit("b", vec![volume("Z")]);

    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(
        h.started(),
        vec!["u"],
        "宣言しないジョブの脇を別キーが通った"
    );
    assert_eq!(h.manager.job_status(b), Some(JobStatus::Queued));

    h.finish(2);
    assert_eq!(h.max_active.load(Ordering::SeqCst), 1);
}

/// 既定（オフ）: キーが交わらなくても投入順に 1 本ずつ（#445 の直列と同じ）。
#[test]
fn parallel_off_keeps_disjoint_jobs_serial() {
    let h = Harness::new(false);
    assert!(!h.manager.parallel_transfers());
    h.submit("a", vec![volume("C"), volume("D")]);
    h.wait_started(1);
    let b = h.submit("b", vec![volume("E"), volume("F")]);

    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(h.started(), vec!["a"], "オフなのに並走した");
    assert_eq!(h.manager.job_status(b), Some(JobStatus::Queued));

    h.finish(2);
    assert_eq!(h.started(), vec!["a", "b"]);
    assert_eq!(h.max_active.load(Ordering::SeqCst), 1);
}

/// 切り替えは以後の投入から効く。オンで投入した 2 本が並走している最中にオフへ戻しても
/// 走っている 2 本は続き、その後に投入した 1 本は両方の完了を待つ。
#[test]
fn turning_parallel_off_applies_to_later_submissions_only() {
    let h = Harness::new(true);
    h.submit("a", vec![volume("C")]);
    h.submit("b", vec![volume("D")]);
    h.wait_started(2);

    h.manager.set_parallel_transfers(false);
    let c = h.submit("c", vec![volume("E")]);
    std::thread::sleep(std::time::Duration::from_millis(200));
    // a と b は並走するので、走り出した順は決まらない（集合で見る）。
    let mut first_two = h.started();
    first_two.sort();
    assert_eq!(first_two, vec!["a", "b"], "オフに戻した後の投入が並走した");
    assert_eq!(h.manager.job_status(c), Some(JobStatus::Queued));
    assert_eq!(
        h.active.load(Ordering::SeqCst),
        2,
        "実行中の 2 本は続くべき"
    );

    h.finish(3);
    assert_eq!(h.started().last(), Some(&"c"));
}

/// 待機中に中止されたジョブは、キーが空いた時点で実行せず `Cancelled` として完了する
/// （#445 のキュー待機中キャンセルと同じ挙動が、ディスパッチャ経由でも保たれる）。
#[test]
fn a_queued_job_cancelled_while_waiting_completes_as_cancelled() {
    let h = Harness::new(true);
    h.submit("a", vec![volume("C")]);
    h.wait_started(1);
    let b = h.submit("b", vec![volume("C")]);
    h.manager.request_cancel(b);

    h.finish(2);
    assert_eq!(h.started(), vec!["a"], "中止済みの b の本体が走った");
    let completions = h.notifier.completions.lock().unwrap();
    assert!(
        completions
            .iter()
            .any(|(_, result)| *result == Err(AppError::OperationCancelled.to_string())),
        "b は Cancelled として完了するべき: {completions:?}"
    );
}

/// `resource_key` の呼び出し回数を数え、決まったキーを返す FS。
struct CountingFs {
    calls: AtomicUsize,
    key: &'static str,
}

impl crate::domain::FileSystem for CountingFs {
    fn list_directory(
        &self,
        _: &std::path::Path,
        _: &mut dyn crate::domain::file_system::ListingSink,
        _: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        unimplemented!()
    }
    fn exists(&self, _: &std::path::Path) -> bool {
        false
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }
    fn get_item(&self, _: &std::path::Path) -> Result<crate::domain::FileItem, AppError> {
        unimplemented!()
    }
    fn resource_key(&self, _: &std::path::Path) -> Option<ResourceKey> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Some(volume(self.key))
    }
}

/// 転送ジョブのキー解決は**親フォルダーごとに 1 回**で、同じ資源のキーは 1 つに畳む。
/// 数千件の選択を項目ごとに解くと、ネットワークドライブの UNC 化（`WNetGetUniversalNameW`）が
/// その回数だけディスパッチャを塞ぐ。
#[test]
fn transfer_keys_are_resolved_once_per_parent_and_deduplicated() {
    use crate::domain::file_system::TransferSource;
    use std::path::PathBuf;

    let counting = Arc::new(CountingFs {
        calls: AtomicUsize::new(0),
        key: "C",
    });
    let fs: Arc<dyn crate::domain::FileSystem> = counting.clone();
    let items = TransferSource::all_from(
        vec![
            PathBuf::from(r"C:\same\a.txt"),
            PathBuf::from(r"C:\same\b.txt"),
            PathBuf::from(r"C:\same\c.txt"),
            PathBuf::from(r"C:\other\d.txt"),
        ],
        vec![],
        &fs,
    );
    let job = CopyJob {
        items,
        dest: PathBuf::from(r"C:\dest"),
        dest_fs: fs.clone(),
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
    };

    let keys = job.resource_keys();

    // 親フォルダー 2 つ（same / other）＋ 宛先で 3 回。項目ごとなら 5 回になる。
    assert_eq!(counting.calls.load(Ordering::SeqCst), 3);
    // 4 項目と宛先は全部同じボリュームなので、キーは 1 つに畳まれる。
    assert_eq!(keys.len(), 1, "{keys:?}");
    assert!(matches!(&keys[0], ResourceKey::Volume(_)));
}

/// 1 か所でも解決できなければジョブ全体が `All`（他の全てと競合）になる。
/// 畳み込みを `conflicts` で書くと `All` は「既にある」に見えて捨てられ、解決できた側の
/// キーだけを持つジョブとして並走する（2026-09-13 の実機検証で `subst` 宛先が実際にそうなった）。
#[test]
fn an_unresolved_location_makes_the_whole_transfer_conflict_with_everything() {
    use crate::domain::file_system::TransferSource;
    use std::path::PathBuf;

    /// `resource_key` が `All` を返す FS（解決に失敗したローカル相当）。
    struct UnresolvedFs;
    impl crate::domain::FileSystem for UnresolvedFs {
        fn list_directory(
            &self,
            _: &std::path::Path,
            _: &mut dyn crate::domain::file_system::ListingSink,
            _: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            unimplemented!()
        }
        fn exists(&self, _: &std::path::Path) -> bool {
            false
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _: &std::path::Path) -> Result<crate::domain::FileItem, AppError> {
            unimplemented!()
        }
        fn resource_key(&self, _: &std::path::Path) -> Option<ResourceKey> {
            Some(ResourceKey::All)
        }
    }

    let src_fs: Arc<dyn crate::domain::FileSystem> = Arc::new(CountingFs {
        calls: AtomicUsize::new(0),
        key: "C",
    });
    let dest_fs: Arc<dyn crate::domain::FileSystem> = Arc::new(UnresolvedFs);
    let job = CopyJob {
        items: TransferSource::all_from(vec![PathBuf::from(r"C:\src\a.txt")], vec![], &src_fs),
        dest: PathBuf::from(r"X:\dest"),
        dest_fs,
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
    };

    let keys = job.resource_keys();
    assert!(
        matches!(keys.as_slice(), [ResourceKey::All]),
        "解決できない宛先を持つジョブは All だけを持つべき: {keys:?}"
    );
}

/// `JobManager` が落ちたらディスパッチャスレッドも終わる（投入口の切断で知る）。
/// 完了通知を投入と同じチャネルに載せていた形では、受信側が自分で送信端を握るため切断が
/// 成立せず、`JobManager` を作るたびにスレッドが 1 本ずつ眠ったまま残った。
#[test]
fn the_dispatcher_thread_exits_after_the_manager_is_dropped() {
    let mut h = Harness::new(true);
    h.submit("a", vec![volume("C")]);
    h.finish(1);

    let handle = h
        .manager
        ._dispatcher_thread
        .take()
        .expect("ディスパッチャのハンドル");
    drop(h);

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = handle.join();
        let _ = tx.send(());
    });
    rx.recv_timeout(wait::ASYNC_RESULT_TIMEOUT)
        .expect("ディスパッチャスレッドが JobManager の drop 後に終了すること");
}

/// 落ちた後も待ち行列に残っていたジョブは走らせ切る（#445 の単一ワーカーと同じ）。
#[test]
fn jobs_still_queued_when_the_manager_drops_are_run_to_completion() {
    let h = Harness::new(false);
    h.submit("a", vec![volume("C")]);
    h.wait_started(1);
    h.submit("b", vec![volume("C")]);
    let notifier = h.notifier.clone();
    let gate = h.gate.clone();
    let started = h.started.clone();
    drop(h);

    gate.store(true, Ordering::SeqCst);
    notifier.wait_for_completion_count(2);
    assert_eq!(*started.lock().unwrap(), vec!["a", "b"]);
}
