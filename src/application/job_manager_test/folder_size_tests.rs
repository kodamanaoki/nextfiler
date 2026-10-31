//! The scan job for folder size calculation (#39).
//!
//! The scan itself (recursion, reparse points, unreadable branches) is covered by the unit tests of
//! `application::folder_size`, so this file looks at **behavior as a job** — summing multiple
//! targets, continuing even if one fails, propagation of cancellation, and **the phases and order of
//! notifications**.
//!
//! The order of notifications is the crux because the UI learns the result through this route alone.
//! If the collection target is read before completion is announced, an empty result appears, and if
//! an abort cannot be told apart from completion, **a partial total is displayed as if it were the
//! final value**.

use super::super::*;
use crate::application::folder_size::{FolderSizeEntry, FolderSizeTarget, FolderSizeTotals};
use crate::domain::file_system::{FileItem, FileType, ProgressInfo};
use crate::domain::virtual_path::VirtualPath;
use crate::tests::mocks::MockFileSystem;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

/// A test `FolderSizeNotifier` that records notifications together with their phase.
///
/// It also notes how many items had been pushed into the collection target at the time of
/// completion. "Were the results fully pushed before completion was announced?" cannot be known by
/// looking at `collected` afterwards (by the time the test runs they are already all there).
#[derive(Default)]
struct RecordingNotifier {
    seen: Mutex<Vec<(FolderSizePhase, FolderSizeTotals, usize)>>,
    collected: Mutex<Option<Arc<Mutex<Vec<FolderSizeEntry>>>>>,
}

impl FolderSizeNotifier for RecordingNotifier {
    fn notify_folder_size(&self, payload: FolderSizeUpdate) {
        let entries = self
            .collected
            .lock()
            .unwrap()
            .as_ref()
            .map(|c| c.lock().unwrap().len())
            .unwrap_or(0);
        self.seen
            .lock()
            .unwrap()
            .push((payload.phase, payload.totals, entries));
    }
}

impl RecordingNotifier {
    fn phases(&self) -> Vec<FolderSizePhase> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .map(|(p, _, _)| *p)
            .collect()
    }

    /// The last notification (= completion or abort).
    fn last(&self) -> (FolderSizePhase, FolderSizeTotals, usize) {
        *self
            .seen
            .lock()
            .unwrap()
            .last()
            .expect("there is not a single notification")
    }
}

fn vpath(path: &str) -> VirtualPath {
    VirtualPath::from_physical(PathBuf::from(path))
}

fn file_item(name: &str, parent: &str, size: u64) -> FileItem {
    FileItem::new(
        name.to_string(),
        PathBuf::from(parent).join(name),
        FileType::File,
        size,
        None,
        0,
    )
}

fn dir_target(path: &str, name: &str) -> FolderSizeTarget {
    FolderSizeTarget {
        path: vpath(path),
        name: name.to_string(),
        size: 0,
        is_dir: true,
        cache_key: None,
        modified: None,
    }
}

fn file_target(path: &str, name: &str, size: u64) -> FolderSizeTarget {
    FolderSizeTarget {
        path: vpath(path),
        name: name.to_string(),
        size,
        is_dir: false,
        cache_key: None,
        modified: None,
    }
}

/// Runs the job on its own (without going through a worker thread).
fn run(job: &dyn FileJob, token: &AtomicBool) -> Result<(), AppError> {
    let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &|_| {};
    let ui = crate::domain::job_ui::NoopJobUiDelegate;
    let ctx = JobContext {
        job_id: JobId::from_raw(0),
        progress,
        cancellation_token: token,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx)
}

/// Assembles the job together with its notification target and collection target.
fn size_job(
    fs: &Arc<MockFileSystem>,
    targets: Vec<FolderSizeTarget>,
) -> (
    FolderSizeJob,
    Arc<RecordingNotifier>,
    Arc<Mutex<Vec<FolderSizeEntry>>>,
) {
    let notifier = Arc::new(RecordingNotifier::default());
    let collected: Arc<Mutex<Vec<FolderSizeEntry>>> = Arc::new(Mutex::new(Vec::new()));
    *notifier.collected.lock().unwrap() = Some(collected.clone());
    let job = FolderSizeJob {
        targets,
        fs: fs.clone(),
        collected: collected.clone(),
        notifier: notifier.clone(),
        mask: None,
        on_disk: false,
    };
    (job, notifier, collected)
}

/// Sums multiple targets and also keeps a per-target breakdown. It is read-only, so it goes on the
/// `Concurrent` lane, and the completion notification is not put on the generic route
/// (`Dedicated`).
#[test]
fn folder_size_job_sums_targets_and_keeps_the_breakdown() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(r"C:\work\a"),
        vec![file_item("x.txt", r"C:\work\a", 100)],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\work\b"),
        vec![file_item("y.txt", r"C:\work\b", 200)],
    );
    let (job, notifier, collected) = size_job(
        &fs,
        vec![
            dir_target(r"C:\work\a", "a"),
            dir_target(r"C:\work\b", "b"),
            file_target(r"C:\work\c.txt", "c.txt", 7),
        ],
    );

    assert_eq!(job.op_type(), file_op::FOLDER_SIZE);
    assert_eq!(job.lane(), JobLane::Concurrent);
    assert_eq!(
        file_op::completion_route(file_op::FOLDER_SIZE),
        file_op::CompletionRoute::Dedicated,
        "on the generic route the progress dialog would open and re-enumeration would even run on completion"
    );
    assert!(run(&job, &AtomicBool::new(false)).is_ok());

    let (phase, totals, entries_at_finish) = notifier.last();
    assert_eq!(phase, FolderSizePhase::Finished);
    assert_eq!(totals.bytes, 307, "total of the 3 targets");
    assert_eq!(totals.files, 3);
    assert!(!totals.is_partial());
    assert_eq!(
        entries_at_finish, 3,
        "the results should be fully pushed before completion is announced (the UI reads the collection target on this notification)"
    );

    let entries = collected.lock().unwrap();
    let by_name: Vec<(&str, u64)> = entries
        .iter()
        .map(|e| {
            (
                e.target.name.as_str(),
                e.outcome.as_ref().expect("should be readable").bytes,
            )
        })
        .collect();
    assert_eq!(by_name, vec![("a", 100), ("b", 200), ("c.txt", 7)]);
}

/// Even if one target is unreadable, the other targets are still returned. Unreadable targets are
/// counted in the caveat — if they were not counted, **`0 B` would appear as if it were a settled
/// value even though not a single one could be read**.
#[test]
fn a_target_that_cannot_be_read_does_not_kill_the_batch() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(r"C:\work\ok"),
        vec![file_item("x.txt", r"C:\work\ok", 50)],
    );
    // `denied` is not registered = enumeration fails.
    let (job, notifier, collected) = size_job(
        &fs,
        vec![
            dir_target(r"C:\work\denied", "denied"),
            dir_target(r"C:\work\ok", "ok"),
        ],
    );

    assert!(run(&job, &AtomicBool::new(false)).is_ok());

    let (phase, totals, _) = notifier.last();
    assert_eq!(phase, FolderSizePhase::Finished);
    assert_eq!(
        totals.bytes, 50,
        "the total of the readable targets should be returned"
    );
    assert_eq!(totals.unreadable, 1);
    assert!(totals.is_partial(), "should be a state that needs a caveat");

    let entries = collected.lock().unwrap();
    assert_eq!(
        entries.len(),
        2,
        "the failed target is kept in the breakdown too"
    );
    assert!(
        entries[0].outcome.is_err(),
        "the failure is kept together with its reason"
    );
    assert!(entries[1].outcome.is_ok());
}

/// Cancellation is notified distinctly from completion. If `Finished` were sent, the partial total
/// would remain on display as the final value.
#[test]
fn cancellation_is_reported_as_cancelled_not_finished() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let (job, notifier, _) = size_job(&fs, vec![dir_target(r"C:\work\a", "a")]);

    let err = run(&job, &AtomicBool::new(true)).unwrap_err();

    assert!(matches!(err, AppError::OperationCancelled));
    assert_eq!(
        notifier.phases(),
        vec![FolderSizePhase::Cancelled],
        "should announce the abort only (do not mix in completion)"
    );
}

/// If the targets are empty, no job is started (the entry point on the `JobManager` side). If one
/// were started, a notification that measures nothing would make a round trip and only the display
/// would change to "Folder size 0 B".
#[test]
fn an_empty_target_list_does_not_create_a_job() {
    let jm = JobManager::new(Arc::new(
        crate::tests::mocks::CapturingFileOperationNotifier::new(),
    ));
    let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    let id = jm.request_folder_size(
        Vec::new(),
        fs,
        Arc::new(Mutex::new(Vec::new())),
        None,
        false,
    );

    assert!(id.is_none());
}

/// For a local folder, what is recorded is not the `modified` at submission (the listing's value;
/// here `UNIX_EPOCH` is passed to check for staleness) but the value that `FolderSizeJob` stat'ed
/// directly before the calculation (#2327). If the listing's mtime were recorded as is, the cache
/// match the next time the folder is opened would never agree (measured in #1415).
#[test]
fn folder_size_job_records_the_direct_stat_mtime() {
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    let temp_dir = tempfile::TempDir::new().expect("tempdir");
    let dir = temp_dir.path().join("target");
    std::fs::create_dir(&dir).expect("create folder");
    std::fs::write(dir.join("x.txt"), b"hello").expect("create file");

    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let target = FolderSizeTarget {
        path: VirtualPath::from_physical(dir.clone()),
        name: "target".to_string(),
        size: 0,
        is_dir: true,
        cache_key: None,
        modified: Some(std::time::UNIX_EPOCH),
    };
    let notifier = Arc::new(RecordingNotifier::default());
    let collected: Arc<Mutex<Vec<FolderSizeEntry>>> = Arc::new(Mutex::new(Vec::new()));
    *notifier.collected.lock().unwrap() = Some(collected.clone());
    let job = FolderSizeJob {
        targets: vec![target],
        fs,
        collected: collected.clone(),
        notifier,
        mask: None,
        on_disk: false,
    };

    assert!(run(&job, &AtomicBool::new(false)).is_ok());

    let entries = collected.lock().unwrap();
    assert_eq!(entries.len(), 1);
    let recorded = entries[0]
        .target
        .modified
        .expect("the directly stat'ed value should be recorded");
    assert_ne!(
        recorded,
        std::time::UNIX_EPOCH,
        "must not remain as the listing value from submission"
    );
    let expected = std::fs::metadata(&dir)
        .expect("stat")
        .modified()
        .expect("mtime");
    let diff = recorded
        .duration_since(expected)
        .unwrap_or_else(|e| e.duration());
    assert!(
        diff.as_secs() < 1,
        "should match the directly stat'ed value: recorded={recorded:?}, expected={expected:?}"
    );
}

/// The total measured with `on_disk` specified for one folder on the real FS (5000 bytes; small
/// files can be MFT-resident and occupy 0, so a single larger file).
fn measure_real_folder(on_disk: bool) -> FolderSizeTotals {
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    let temp_dir = tempfile::TempDir::new().expect("tempdir");
    let dir = temp_dir.path().join("target");
    std::fs::create_dir(&dir).expect("create folder");
    std::fs::write(dir.join("x.txt"), vec![7u8; 5000]).expect("create file");

    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let target = FolderSizeTarget {
        path: VirtualPath::from_physical(dir),
        name: "target".to_string(),
        size: 0,
        is_dir: true,
        cache_key: None,
        modified: None,
    };
    let notifier = Arc::new(RecordingNotifier::default());
    let collected: Arc<Mutex<Vec<FolderSizeEntry>>> = Arc::new(Mutex::new(Vec::new()));
    *notifier.collected.lock().unwrap() = Some(collected.clone());
    let job = FolderSizeJob {
        targets: vec![target],
        fs,
        collected: collected.clone(),
        notifier: notifier.clone(),
        mask: None,
        on_disk,
    };

    assert!(run(&job, &AtomicBool::new(false)).is_ok());

    let entries = collected.lock().unwrap();
    let totals = entries[0].outcome.clone().expect("should be measurable");
    // The same value is carried in the completion notification's grand total too (via `add`).
    assert_eq!(notifier.last().1.allocated, totals.allocated);
    totals
}

/// `on_disk == false` does not call the probe, and everything related to occupancy stays 0 (the
/// existing measurement is not changed).
#[test]
fn folder_size_job_without_on_disk_leaves_allocation_zero() {
    let totals = measure_real_folder(false);

    assert_eq!(totals.bytes, 5000);
    assert_eq!(totals.allocated, 0);
    assert_eq!(totals.alloc_unknown, 0);
    assert_eq!(totals.deduped_links, 0);
}

/// `on_disk == true` obtains the occupancy on the real FS (rounded to clusters; > 0 for a file of 1
/// byte or more).
#[test]
fn folder_size_job_with_on_disk_measures_allocation() {
    let totals = measure_real_folder(true);

    assert_eq!(totals.bytes, 5000, "the logical size does not change");
    assert!(totals.allocated > 0, "actual: {}", totals.allocated);
    assert_eq!(totals.alloc_unknown, 0);
}

/// A target that is not Physical cannot have its occupancy obtained even with `on_disk: true`, so
/// the logical size is substituted and the completion notification's grand total carries
/// `alloc_unknown == files` / `allocated == bytes`.
#[test]
fn folder_size_job_on_disk_substitutes_for_non_physical_target() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(r"C:\cloud"),
        vec![
            file_item("a.txt", r"C:\cloud", 10),
            file_item("b.txt", r"C:\cloud", 20),
        ],
    );
    let target = FolderSizeTarget {
        path: VirtualPath::Shell(r"C:\cloud".to_string()),
        ..dir_target(r"C:\cloud", "cloud")
    };
    let (mut job, notifier, collected) = size_job(&fs, vec![target]);
    job.on_disk = true;

    assert!(run(&job, &AtomicBool::new(false)).is_ok());

    let entries = collected.lock().unwrap();
    let totals = entries[0].outcome.clone().expect("should be measurable");
    assert_eq!(totals.files, 2);
    assert_eq!(totals.alloc_unknown, totals.files);
    assert_eq!(totals.allocated, totals.bytes);
    let last = notifier.last().1;
    assert_eq!(last.alloc_unknown, 2);
    assert_eq!(last.allocated, 30);
}

/// Both folder size and disk usage, on the real FS (`LocalFileSystem`), do not descend into a DFS
/// link / HSM folder whose tag was synthesized, and count it in `skipped_links` (#2409). The tag
/// appears in `list_directory` as `0x410` + tag, and enumerating inside fails with 1920 because
/// there is no responsible filter.
///
/// Fails when: the folder decision in `measure_tree` is reverted to `is_link_reparse_point()` (it
/// descends and gets 1920, giving `unreadable` 2 and `dirs` 2; measured before the fix). A Cloud
/// tag cannot be removed afterwards, so it is not synthesized.
#[test]
fn folder_size_job_skips_synthetic_opaque_reparse_folders() {
    use crate::infrastructure::local_filesystem::LocalFileSystem;
    use crate::tests::links::set_reparse_tag;

    let temp_dir = tempfile::TempDir::new().expect("tempdir");
    let dir = temp_dir.path().join("target");
    std::fs::create_dir(&dir).expect("create folder");
    std::fs::write(dir.join("x.txt"), vec![7u8; 5000]).expect("create file");
    for (name, tag) in [("dfs", 0x8000_000A), ("hsm", 0x8000_0004)] {
        let d = dir.join(name);
        std::fs::create_dir(&d).expect("create folder");
        set_reparse_tag(&d, tag);
    }

    for on_disk in [false, true] {
        let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        let collected: Arc<Mutex<Vec<FolderSizeEntry>>> = Arc::new(Mutex::new(Vec::new()));
        let job = FolderSizeJob {
            targets: vec![FolderSizeTarget {
                path: VirtualPath::from_physical(dir.clone()),
                name: "target".to_string(),
                size: 0,
                is_dir: true,
                cache_key: None,
                modified: None,
            }],
            fs,
            collected: collected.clone(),
            notifier: Arc::new(RecordingNotifier::default()),
            mask: None,
            on_disk,
        };
        assert!(run(&job, &AtomicBool::new(false)).is_ok());

        let totals = collected.lock().unwrap()[0]
            .outcome
            .clone()
            .expect("should be measurable");
        assert_eq!(totals.skipped_links, 2, "on_disk={on_disk}: {totals:?}");
        assert_eq!(
            totals.unreadable, 0,
            "on_disk={on_disk}: skipped rather than unreadable: {totals:?}"
        );
        assert_eq!(totals.dirs, 0, "on_disk={on_disk}");
        assert_eq!(totals.files, 1, "on_disk={on_disk}");
        assert_eq!(totals.bytes, 5000, "on_disk={on_disk}");
    }
}
