//! Parallelization of the Exclusive lane (#1475) — only jobs whose resource keys do not intersect
//! run concurrently.
//!
//! The pure selection rule is covered by the tests in `scheduler.rs`. Here `JobManager` is actually
//! run to pin down that **the dispatcher starts threads exactly according to that rule**, and that
//! by default (off) it remains the FIFO serial order it has been since #445. Jobs stay running
//! until the gate (`gate`) opens, and we observe whether they "became `Running` at the same time" or
//! "did not" (the pattern of #1689).

use super::super::*;
use crate::domain::file_system::ResourceKey;
use crate::tests::mocks::CapturingFileOperationNotifier;
use crate::tests::wait;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// A job that stays running until the gate opens and records the order in which jobs started. The
/// keys are injected.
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
        wait::until(|| self.gate.load(Ordering::SeqCst), "the gate opens");
        self.active.fetch_sub(1, Ordering::SeqCst);
        Ok(())
    }

    fn resource_keys(&self) -> Vec<ResourceKey> {
        self.keys.clone()
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

/// A job that does not declare `resource_keys` (default = `All`).
struct UndeclaredGateJob(KeyedGateJob);

impl FileJob for UndeclaredGateJob {
    fn op_type(&self) -> usize {
        self.0.op_type()
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        self.0.execute(ctx)
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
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
            &format!("start of {count} jobs"),
        );
    }

    /// Opens the gate and lets everything finish.
    fn finish(&self, count: usize) {
        self.gate.store(true, Ordering::SeqCst);
        self.notifier.wait_for_completion_count(count);
    }
}

/// Parallel on: two jobs whose keys do not intersect become `Running` at the same time.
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

/// Parallel on: two jobs whose keys intersect run serially in submission order (the second stays
/// `Queued` until the first finishes).
#[test]
fn parallel_on_keeps_overlapping_jobs_fifo() {
    let h = Harness::new(true);
    let a = h.submit("a", vec![volume("C"), volume("D")]);
    h.wait_started(1);
    let b = h.submit("b", vec![volume("D"), volume("E")]);

    // This confirms that something does not happen, so the limit stays short (#1689).
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(
        h.started(),
        vec!["a"],
        "b, which shares D, ran concurrently with a"
    );
    assert_eq!(h.manager.job_status(b), Some(JobStatus::Queued));

    h.gate.store(true, Ordering::SeqCst);
    h.notifier.wait_for_completion_count(2);
    assert_eq!(h.started(), vec!["a", "b"]);
    assert_eq!(h.max_active.load(Ordering::SeqCst), 1);
    assert_eq!(h.manager.job_status(a), None);
}

/// Parallel on: keys that differ only in letter case are the same resource (`\\SERVER\Share` and
/// `\\server\share`).
#[test]
fn parallel_on_treats_case_only_aliases_as_the_same_key() {
    let h = Harness::new(true);
    let share = |s: &str| ResourceKey::Share(s.encode_utf16().collect());
    h.submit("a", vec![share(r"\\SERVER\Share")]);
    h.wait_started(1);
    let b = h.submit("b", vec![share(r"\\server\share")]);

    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(
        h.started(),
        vec!["a"],
        "ran concurrently on shares that differ only in case"
    );
    assert_eq!(h.manager.job_status(b), Some(JobStatus::Queued));

    h.finish(2);
}

/// Parallel on: the keys of a job that was made to wait are not overtaken by later jobs (A / B / C
/// of the design document). While B (D→E) waits for A (C→D), C (E→F) cannot overtake E, and the
/// unrelated X→Y goes through.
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
    assert_eq!(h.started(), vec!["a", "x"], "c overtook the waiting b");

    h.finish(4);
    assert_eq!(h.started(), vec!["a", "x", "b", "c"]);
}

/// Parallel on: a job that does not declare `resource_keys` gets the default `All` and runs
/// concurrently with nothing.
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
        "a different key slipped past the job that declares nothing"
    );
    assert_eq!(h.manager.job_status(b), Some(JobStatus::Queued));

    h.finish(2);
    assert_eq!(h.max_active.load(Ordering::SeqCst), 1);
}

/// Default (off): even if the keys do not intersect, jobs run one at a time in submission order
/// (the same as the serial order of #445).
#[test]
fn parallel_off_keeps_disjoint_jobs_serial() {
    let h = Harness::new(false);
    assert!(!h.manager.parallel_transfers());
    h.submit("a", vec![volume("C"), volume("D")]);
    h.wait_started(1);
    let b = h.submit("b", vec![volume("E"), volume("F")]);

    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(
        h.started(),
        vec!["a"],
        "ran concurrently although it is off"
    );
    assert_eq!(h.manager.job_status(b), Some(JobStatus::Queued));

    h.finish(2);
    assert_eq!(h.started(), vec!["a", "b"]);
    assert_eq!(h.max_active.load(Ordering::SeqCst), 1);
}

/// Switching takes effect from subsequent submissions. Even if it is switched back to off while the
/// two jobs submitted with it on are running concurrently, the two running jobs continue, and the
/// one submitted afterwards waits for both to complete.
#[test]
fn turning_parallel_off_applies_to_later_submissions_only() {
    let h = Harness::new(true);
    h.submit("a", vec![volume("C")]);
    h.submit("b", vec![volume("D")]);
    h.wait_started(2);

    h.manager.set_parallel_transfers(false);
    let c = h.submit("c", vec![volume("E")]);
    std::thread::sleep(std::time::Duration::from_millis(200));
    // a and b run concurrently, so the order in which they started is not fixed (look at it as a set).
    let mut first_two = h.started();
    first_two.sort();
    assert_eq!(
        first_two,
        vec!["a", "b"],
        "a job submitted after switching back to off ran concurrently"
    );
    assert_eq!(h.manager.job_status(c), Some(JobStatus::Queued));
    assert_eq!(
        h.active.load(Ordering::SeqCst),
        2,
        "the two running jobs should continue"
    );

    h.finish(3);
    assert_eq!(h.started().last(), Some(&"c"));
}

/// A job aborted while waiting is not run when its keys become free but completes as `Cancelled`
/// (the same behavior as #445's cancellation while queued is kept via the dispatcher too).
#[test]
fn a_queued_job_cancelled_while_waiting_completes_as_cancelled() {
    let h = Harness::new(true);
    h.submit("a", vec![volume("C")]);
    h.wait_started(1);
    let b = h.submit("b", vec![volume("C")]);
    h.manager.request_cancel(b);

    h.finish(2);
    assert_eq!(
        h.started(),
        vec!["a"],
        "the body of the already-aborted b ran"
    );
    let completions = h.notifier.completions.lock().unwrap();
    assert!(
        completions
            .iter()
            .any(|(_, result)| *result == Err(AppError::OperationCancelled.to_string())),
        "b should complete as Cancelled: {completions:?}"
    );
}

/// An FS that counts the calls to `resource_key` and returns a key decided from the path.
struct CountingFs {
    calls: AtomicUsize,
    key_of: fn(&std::path::Path) -> ResourceKey,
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
    fn resource_key(&self, path: &std::path::Path) -> Option<ResourceKey> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Some((self.key_of)(path))
    }
}

fn copy_job_of(fs: &Arc<dyn crate::domain::FileSystem>, items: &[&str], dest: &str) -> CopyJob {
    use crate::domain::file_system::TransferSource;
    use std::path::PathBuf;
    CopyJob {
        probe_sources: Vec::new(),
        items: TransferSource::all_from(items.iter().map(PathBuf::from).collect(), vec![], fs),
        dest: PathBuf::from(dest),
        dest_fs: fs.clone(),
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: false,
    }
}

/// The key of a local volume is **resolved per item**. Even among siblings of the same parent, a
/// mounted folder / junction resolves to a different volume (PR#2072 review P2). If reused per
/// parent, the `D:` on the `mount` side drops out of the reserved set and another transfer that
/// uses `D:` runs concurrently.
#[test]
fn transfer_keys_resolve_every_item_so_a_mounted_folder_keeps_its_own_volume() {
    let counting = Arc::new(CountingFs {
        calls: AtomicUsize::new(0),
        key_of: |path| {
            if path.to_string_lossy().contains(r"\root\mount") {
                volume("D")
            } else {
                volume("C")
            }
        },
    });
    let fs: Arc<dyn crate::domain::FileSystem> = counting.clone();
    let job = copy_job_of(
        &fs,
        &[r"C:\root\ordinary", r"C:\root\mount", r"C:\root\also.txt"],
        r"C:\dest",
    );

    let keys = job.resource_keys();

    // 4 calls: 3 items + the destination. Folding by parent would make it 2, and `mount`'s D: would
    // vanish.
    assert_eq!(counting.calls.load(Ordering::SeqCst), 4);
    assert_eq!(keys.len(), 2, "{keys:?}");
    let texts: Vec<String> = keys.iter().map(|k| format!("{k:?}")).collect();
    assert!(
        texts.iter().any(|t| t.contains("Volume(\"C\")")),
        "{texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.contains("Volume(\"D\")")),
        "{texts:?}"
    );
}

/// Only a share (`Share`) is reused for the same drive letter — 1 letter = 1 share, so it is not a
/// guess. Sending a selection of thousands of items to `WNetGetUniversalNameW` per item would block
/// the dispatcher.
#[test]
fn transfer_keys_reuse_a_share_per_drive_letter() {
    let counting = Arc::new(CountingFs {
        calls: AtomicUsize::new(0),
        key_of: |path| {
            let text = path.to_string_lossy().to_ascii_uppercase();
            if text.starts_with("L:") {
                ResourceKey::Share(r"\\nas\share".encode_utf16().collect())
            } else {
                volume("C")
            }
        },
    });
    let fs: Arc<dyn crate::domain::FileSystem> = counting.clone();
    let job = copy_job_of(
        &fs,
        &[r"L:\a\1.txt", r"l:\b\2.txt", r"L:\c\3.txt", r"C:\x\4.txt"],
        r"L:\dest",
    );

    let keys = job.resource_keys();

    // L: is resolved only the first time (`l:`, which differs in case, is the same letter), and for
    // C: and the destination L: … the destination is also L:, so it is reused. Resolutions are L:
    // once + C: once = 2.
    assert_eq!(counting.calls.load(Ordering::SeqCst), 2);
    assert_eq!(keys.len(), 2, "{keys:?}");
}

/// The parallelization flag is fixed **at the moment of submission** (PR#2072 review P2). Even if a
/// job is submitted while the dispatcher is stalled on the key resolution of the previous job and
/// the flag is turned off afterwards, the already-submitted job is handled in the mode at the time
/// of submission (on = resolve the keys). If the flag were read on the dispatcher side, a
/// submission made during the stall would be resolved in the mode after the switch.
#[test]
fn the_parallel_flag_is_snapshotted_at_submit_time() {
    /// A job that waits inside `resource_keys` for the gate to open (= stalls the dispatcher's
    /// `enqueue`).
    struct SlowKeysJob {
        gate: Arc<AtomicBool>,
        entered: Arc<AtomicBool>,
    }
    impl FileJob for SlowKeysJob {
        fn op_type(&self) -> usize {
            file_op::COPY_ITEMS
        }
        fn execute(&self, _ctx: &JobContext) -> Result<(), AppError> {
            Ok(())
        }
        fn resource_keys(&self) -> Vec<ResourceKey> {
            self.entered.store(true, Ordering::SeqCst);
            wait::until(|| self.gate.load(Ordering::SeqCst), "key resolution gate");
            vec![volume("A")]
        }

        fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
            None
        }
    }
    /// A job that records whether `resource_keys` was called.
    struct ProbeJob {
        keys_asked: Arc<AtomicBool>,
    }
    impl FileJob for ProbeJob {
        fn op_type(&self) -> usize {
            file_op::COPY_ITEMS
        }
        fn execute(&self, _ctx: &JobContext) -> Result<(), AppError> {
            Ok(())
        }
        fn resource_keys(&self) -> Vec<ResourceKey> {
            self.keys_asked.store(true, Ordering::SeqCst);
            vec![volume("B")]
        }

        fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
            None
        }
    }

    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let manager = JobManager::new(notifier.clone());
    manager.set_parallel_transfers(true);

    let gate = Arc::new(AtomicBool::new(false));
    let entered = Arc::new(AtomicBool::new(false));
    manager.submit(Box::new(SlowKeysJob {
        gate: gate.clone(),
        entered: entered.clone(),
    }));
    wait::until(
        || entered.load(Ordering::SeqCst),
        "the dispatcher enters key resolution",
    );

    // Submit while the dispatcher is stalled, then turn the flag off.
    let keys_asked = Arc::new(AtomicBool::new(false));
    manager.submit(Box::new(ProbeJob {
        keys_asked: keys_asked.clone(),
    }));
    manager.set_parallel_transfers(false);
    gate.store(true, Ordering::SeqCst);

    notifier.wait_for_completion_count(2);
    assert!(
        keys_asked.load(Ordering::SeqCst),
        "a job submitted while on resolves its keys even if taken out after the flag is off"
    );
}

/// If even one place cannot be resolved, the whole job becomes `All` (conflicts with everything
/// else). If the folding is written with `conflicts`, `All` looks like "already present" and gets
/// discarded, and the job runs concurrently as a job holding only the keys of the side that could be
/// resolved (this actually happened with a `subst` destination in the real-machine verification of
/// 2026-09-13).
#[test]
fn an_unresolved_location_makes_the_whole_transfer_conflict_with_everything() {
    use crate::domain::file_system::TransferSource;
    use std::path::PathBuf;

    /// An FS whose `resource_key` returns `All` (equivalent to a local FS whose resolution failed).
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
        key_of: |_| volume("C"),
    });
    let dest_fs: Arc<dyn crate::domain::FileSystem> = Arc::new(UnresolvedFs);
    let job = CopyJob {
        probe_sources: Vec::new(),
        items: TransferSource::all_from(vec![PathBuf::from(r"C:\src\a.txt")], vec![], &src_fs),
        dest: PathBuf::from(r"X:\dest"),
        dest_fs,
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: false,
    };

    let keys = job.resource_keys();
    assert!(
        matches!(keys.as_slice(), [ResourceKey::All]),
        "a job with an unresolvable destination should hold only All: {keys:?}"
    );
}

/// When `JobManager` is dropped, the dispatcher thread ends too (it learns of this through the
/// disconnection of the submission entry). In the form where the completion notification was carried
/// on the same channel as submissions, the receiving side held the sending end itself, so the
/// disconnection never happened and one thread was left sleeping every time a `JobManager` was
/// created.
#[test]
fn the_dispatcher_thread_exits_after_the_manager_is_dropped() {
    let mut h = Harness::new(true);
    h.submit("a", vec![volume("C")]);
    h.finish(1);

    let handle = h
        .manager
        ._dispatcher_thread
        .take()
        .expect("the dispatcher's handle");
    drop(h);

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = handle.join();
        let _ = tx.send(());
    });
    rx.recv_timeout(wait::ASYNC_RESULT_TIMEOUT)
        .expect("the dispatcher thread must end after JobManager is dropped");
}

/// Jobs that remained in the queue even after the drop are run to the end (the same as #445's
/// single worker).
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
