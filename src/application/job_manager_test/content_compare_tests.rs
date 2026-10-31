//! Content-comparison job for folder-compare marks (#1349).
//!
//! The unit tests of `application::folder_compare` pin down "how recorded results are used", so
//! this file looks at **behavior as a job** — the branching of staged comparison (head match →
//! whole-file match), the handling of unreadable pairs, cancellation, and progress — with real
//! files (tempdir). Unlike `DuplicateScanJob`, pairs are not gathered into size groups but each is
//! completed one at a time, so the checks use actual verdicts rather than the mock's call log.

use super::super::*;
use crate::application::folder_compare::{ContentComparePair, ContentCompareResult};
use crate::domain::file_system::ProgressInfo;
use crate::infrastructure::local_filesystem::LocalFileSystem;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

/// Number of leading bytes read in stage 1 (head hash). The same constant as `DuplicateScanJob`.
const PARTIAL_HASH_BYTES: u64 = crate::application::duplicate_finder::PARTIAL_HASH_BYTES;

/// Writes `data` under `dir` as `name` and returns the path.
fn write_file(dir: &std::path::Path, name: &str, data: &[u8]) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, data).expect("the test file must be writable");
    path
}

/// Prepares a working folder for each of the own-pane side and the opposite-pane side.
fn setup() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let root = tempfile::tempdir().expect("temp dir");
    let own = root.path().join("own");
    let other = root.path().join("other");
    std::fs::create_dir(&own).unwrap();
    std::fs::create_dir(&other).unwrap();
    (root, own, other)
}

fn pair(
    name: &str,
    own_path: std::path::PathBuf,
    other_path: std::path::PathBuf,
    size: u64,
) -> ContentComparePair {
    ContentComparePair {
        name: name.to_string(),
        own_path,
        other_path,
        size,
    }
}

fn compare_job(
    pairs: Vec<ContentComparePair>,
    collected: &Arc<Mutex<ContentCompareResult>>,
) -> ContentCompareJob {
    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    ContentCompareJob {
        pairs,
        own_fs: fs.clone(),
        other_fs: fs,
        collected: collected.clone(),
    }
}

/// Runs the job on its own (without going through a worker thread). Also returns the collected
/// progress.
fn run(job: &dyn FileJob, token: &AtomicBool) -> (Result<(), AppError>, Vec<ProgressInfo>) {
    let seen: Mutex<Vec<ProgressInfo>> = Mutex::new(Vec::new());
    let result = {
        let record = |info: ProgressInfo| {
            seen.lock().unwrap().push(info);
        };
        let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &record;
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
    };
    (result, seen.into_inner().unwrap())
}

/// A pair whose contents match goes into `equal` (acceptance criterion 1).
#[test]
fn equal_contents_are_reported() {
    let (_root, own, other) = setup();
    let own_path = write_file(&own, "a.txt", b"same content");
    let other_path = write_file(&other, "a.txt", b"same content");

    let collected = Arc::new(Mutex::new(ContentCompareResult::default()));
    let job = compare_job(
        vec![pair(
            "a.txt",
            own_path,
            other_path,
            "same content".len() as u64,
        )],
        &collected,
    );
    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());

    let result = collected.lock().unwrap().clone();
    assert_eq!(result.equal, vec![own.join("a.txt")]);
    assert!(result.unreadable.is_empty());
}

/// A pair larger than the head ([`PARTIAL_HASH_BYTES`]) whose head is identical and only whose tail
/// differs does not go into `equal` — this fails an implementation that jumps to the conclusion
/// "head match = whole-file match".
#[test]
fn same_head_different_tail_is_not_equal() {
    let (_root, own, other) = setup();
    let size = (PARTIAL_HASH_BYTES + 1024) as usize;
    let mut own_data = vec![0xABu8; size];
    let mut other_data = own_data.clone();
    // Differ in the last byte only (the head is completely identical).
    *own_data.last_mut().unwrap() = 1;
    *other_data.last_mut().unwrap() = 2;

    let own_path = write_file(&own, "big.bin", &own_data);
    let other_path = write_file(&other, "big.bin", &other_data);

    let collected = Arc::new(Mutex::new(ContentCompareResult::default()));
    let job = compare_job(
        vec![pair("big.bin", own_path, other_path, size as u64)],
        &collected,
    );
    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());

    let result = collected.lock().unwrap().clone();
    assert!(
        result.equal.is_empty(),
        "a pair that merely shares its head was reported as matching: {result:?}"
    );
    assert!(result.unreadable.is_empty());
}

/// A pair under 64 KiB (where the head hash is the whole-file hash as is) is settled by the
/// read-to-the-end verdict alone, without rereading the whole file — identical means a match,
/// differing contents mean a mismatch.
#[test]
fn small_files_decided_without_whole_pass() {
    let (_root, own, other) = setup();

    let own_equal = write_file(&own, "equal.txt", b"small");
    let other_equal = write_file(&other, "equal.txt", b"small");
    let own_diff = write_file(&own, "diff.txt", b"aaaaa");
    let other_diff = write_file(&other, "diff.txt", b"bbbbb");

    let collected = Arc::new(Mutex::new(ContentCompareResult::default()));
    let job = compare_job(
        vec![
            pair("equal.txt", own_equal, other_equal, 5),
            pair("diff.txt", own_diff, other_diff, 5),
        ],
        &collected,
    );
    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());

    let result = collected.lock().unwrap().clone();
    assert_eq!(result.equal, vec![own.join("equal.txt")]);
    assert!(result.unreadable.is_empty());
}

/// A path that does not exist on one side (an unreadable pair) is counted into `unreadable` and
/// does not go into `equal`. The verdicts for other pairs continue (one failure does not discard
/// the batch).
#[test]
fn unreadable_pair_is_counted_and_not_equal() {
    let (_root, own, other) = setup();

    let own_missing = own.join("missing.txt");
    let other_missing = other.join("missing.txt");
    let own_ok = write_file(&own, "ok.txt", b"content");
    let other_ok = write_file(&other, "ok.txt", b"content");

    let collected = Arc::new(Mutex::new(ContentCompareResult::default()));
    let job = compare_job(
        vec![
            pair("missing.txt", own_missing, other_missing, 10),
            pair("ok.txt", own_ok, other_ok, "content".len() as u64),
        ],
        &collected,
    );
    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());

    let result = collected.lock().unwrap().clone();
    assert_eq!(result.unreadable.len(), 1);
    assert_eq!(result.equal, vec![own.join("ok.txt")]);
}

/// Raising the cancellation token beforehand returns `Err(OperationCancelled)` and leaves
/// `collected` at its default — partial results are not allowed to be used for the marks.
#[test]
fn cancelled_job_writes_nothing() {
    let (_root, own, other) = setup();
    let own_path = write_file(&own, "a.txt", b"same content");
    let other_path = write_file(&other, "a.txt", b"same content");

    let collected = Arc::new(Mutex::new(ContentCompareResult::default()));
    let job = compare_job(
        vec![pair(
            "a.txt",
            own_path,
            other_path,
            "same content".len() as u64,
        )],
        &collected,
    );
    let (result, _seen) = run(&job, &AtomicBool::new(true));
    assert!(matches!(result, Err(AppError::OperationCancelled)));
    assert_eq!(*collected.lock().unwrap(), ContentCompareResult::default());
}

/// `op_type` / `lane`, and the completion route being classified the same as `FIND_DUPLICATES`.
#[test]
fn op_type_and_lane() {
    let collected = Arc::new(Mutex::new(ContentCompareResult::default()));
    let job = compare_job(vec![], &collected);
    assert_eq!(job.op_type(), file_op::COMPARE_CONTENT);
    assert_eq!(job.lane(), JobLane::Concurrent);
    assert_eq!(
        file_op::completion_route(file_op::COMPARE_CONTENT),
        file_op::CompletionRoute::GenericNoRefresh
    );
}

/// The progress `processed_bytes` never exceeds `total_bytes` and reaches the total on completion
/// (even if there are unreadable pairs, it is reconciled at the end).
#[test]
fn progress_never_exceeds_total_and_reaches_it_at_the_end() {
    let (_root, own, other) = setup();
    let size = (PARTIAL_HASH_BYTES + 100) as usize;
    let own_big = write_file(&own, "big.bin", &vec![0x11u8; size]);
    let other_big = write_file(&other, "big.bin", &vec![0x11u8; size]);
    let own_small = write_file(&own, "small.txt", b"hello");
    let other_small = write_file(&other, "small.txt", b"hello");
    let own_missing = own.join("missing.bin");
    let other_missing = other.join("missing.bin");

    let collected = Arc::new(Mutex::new(ContentCompareResult::default()));
    let job = compare_job(
        vec![
            pair("big.bin", own_big, other_big, size as u64),
            pair("small.txt", own_small, other_small, 5),
            pair("missing.bin", own_missing, other_missing, 42),
        ],
        &collected,
    );
    let (result, seen) = run(&job, &AtomicBool::new(false));
    assert!(result.is_ok());
    assert!(
        seen.iter().all(|i| i.processed_bytes <= i.total_bytes),
        "progress exceeds the total: {seen:?}"
    );
    let last = seen.last().expect("must be reported at least once");
    assert_eq!(
        last.processed_bytes, last.total_bytes,
        "did not reach the total on completion"
    );
    assert_eq!(last.processed_items, last.total_items);
}
