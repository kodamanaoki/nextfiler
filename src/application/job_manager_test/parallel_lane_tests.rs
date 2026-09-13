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
    assert_eq!(
        h.started(),
        vec!["a", "b"],
        "オフに戻した後の投入が並走した"
    );
    assert_eq!(h.manager.job_status(c), Some(JobStatus::Queued));
    assert_eq!(
        h.active.load(Ordering::SeqCst),
        2,
        "実行中の 2 本は続くべき"
    );

    h.finish(3);
    assert_eq!(h.started(), vec!["a", "b", "c"]);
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
