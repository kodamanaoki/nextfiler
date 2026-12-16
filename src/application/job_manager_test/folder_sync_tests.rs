//! Jobs for folder sync (#940). The scan (`SyncScanJob`) and the apply step (`SyncApplyJob`) are
//! pinned down not through the decision logic alone but through **the route that goes through
//! enumeration and FS calls**.

use super::super::*;
use crate::application::folder_sync::{
    ContentVerdict, SyncChoice, SyncCopy, SyncDirection, SyncMode, SyncOptions, SyncOverrides,
    SyncPlan, SyncScan,
};
use crate::domain::file_system::{FileItem, FileType, ProgressInfo};
use crate::domain::virtual_path::VirtualPath;
use crate::tests::mocks::{CallLog, MockFileSystem};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

fn noop_progress(_: ProgressInfo) {}

/// Runs the job on its own (without going through a worker thread) and also returns the Undo
/// information that was written out.
fn run_job(job: &dyn FileJob) -> (Result<(), AppError>, Option<TransferUndoInfo>) {
    run_job_with_cancel(job, &AtomicBool::new(false))
}

fn run_job_with_cancel(
    job: &dyn FileJob,
    token: &AtomicBool,
) -> (Result<(), AppError>, Option<TransferUndoInfo>) {
    let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &noop_progress;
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
    let result = job.execute(&ctx);
    (result, ctx.transfer_undo.into_inner())
}

fn file(name: &str, dir: &str, size: u64, mtime_secs: u64) -> FileItem {
    FileItem::new(
        name.to_string(),
        PathBuf::from(dir).join(name),
        FileType::File,
        size,
        Some(UNIX_EPOCH + Duration::from_secs(mtime_secs)),
        0,
    )
}

fn dir(name: &str, parent: &str) -> FileItem {
    FileItem::new(
        name.to_string(),
        PathBuf::from(parent).join(name),
        FileType::Directory,
        0,
        Some(UNIX_EPOCH + Duration::from_secs(100)),
        0,
    )
}

fn vpath(path: &str) -> VirtualPath {
    VirtualPath::from_physical(PathBuf::from(path))
}

/// A scan job with left and right placed on a single FS (`C:\src` and `C:\dst`). Being the same
/// instance, the apply side goes through the native transfer route (`copy_items`).
fn scan_job(fs: &Arc<MockFileSystem>, collected: &Arc<Mutex<SyncScan>>) -> SyncScanJob {
    scan_job_tolerating(fs, collected, Default::default())
}

/// A scan job with even the tolerance specified (#1485).
fn scan_job_tolerating(
    fs: &Arc<MockFileSystem>,
    collected: &Arc<Mutex<SyncScan>>,
    timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
) -> SyncScanJob {
    SyncScanJob {
        source_root: vpath(r"C:\src"),
        target_root: vpath(r"C:\dst"),
        source_fs: fs.clone(),
        target_fs: fs.clone(),
        collected: collected.clone(),
        timestamp_tolerance,
        compare_content: false,
    }
}

fn scan(fs: &Arc<MockFileSystem>) -> SyncScan {
    let collected = Arc::new(Mutex::new(SyncScan::default()));
    let job = scan_job(fs, &collected);
    assert_eq!(job.op_type(), file_op::SYNC_SCAN);
    assert!(run_job(&job).0.is_ok());
    collected.lock().unwrap().clone()
}

fn relatives(scan: &SyncScan, mode: SyncMode) -> (Vec<String>, Vec<String>) {
    let plan = SyncPlan::from_scan(scan, mode);
    (
        plan.copies.into_iter().map(|c| c.relative).collect(),
        plan.deletes.into_iter().map(|d| d.relative).collect(),
    )
}

#[test]
fn sync_scan_job_walks_both_sides_recursively() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    // `sub`, present on both sides, is descended into, while `only-left` / `only-right`, present on
    // one side only, are each handled as one item.
    fs.set_directory_listing(
        PathBuf::from(r"C:\src"),
        vec![
            dir("sub", r"C:\src"),
            dir("only-left", r"C:\src"),
            file("same.txt", r"C:\src", 10, 100),
        ],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![
            dir("sub", r"C:\dst"),
            dir("only-right", r"C:\dst"),
            file("same.txt", r"C:\dst", 10, 100),
        ],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\src\sub"),
        vec![file("deep.txt", r"C:\src\sub", 10, 300)],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst\sub"),
        vec![file("deep.txt", r"C:\dst\sub", 10, 100)],
    );

    let scan = scan(&fs);
    // An identical `same.txt` does not show up as a difference. Differences in deep levels pile up
    // as relative paths.
    assert_eq!(
        relatives(&scan, SyncMode::Mirror),
        (
            vec!["only-left".to_string(), "sub/deep.txt".to_string()],
            vec!["only-right".to_string()]
        )
    );
    // The inside of a directory present on one side only is not enumerated (because it is carried
    // or deleted as a whole).
    assert!(
        !fs.get_calls()
            .contains(&CallLog::ListDirectory(PathBuf::from(r"C:\src\only-left"))),
    );
}

/// The tolerance held by the job determines **the difference itself** (#1485).
///
/// `SyncScanJob` is an intermediate layer that merely receives the value and passes it to
/// `classify_level`; even if the destination of that hand-off is rewritten to `Default::default()`,
/// not a single other test fails — this is a route where not "the display changes" but **the number
/// of items to sync changes**, so it is pinned down with the items that are actually carried.
#[test]
fn the_scan_jobs_tolerance_decides_what_counts_as_a_difference() {
    use crate::domain::timestamp_tolerance::TimestampTolerance;

    let fs = Arc::new(MockFileSystem::new(vec![]));
    // Files of the same name and size where the left is newer by just 1 second.
    fs.set_directory_listing(
        PathBuf::from(r"C:\src"),
        vec![file("a.txt", r"C:\src", 10, 101)],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![file("a.txt", r"C:\dst", 10, 100)],
    );

    let run = |tolerance| {
        let collected = Arc::new(Mutex::new(SyncScan::default()));
        let job = scan_job_tolerating(&fs, &collected, tolerance);
        assert!(run_job(&job).0.is_ok());
        collected.lock().unwrap().clone()
    };

    // With the default (2 seconds) it is not a difference.
    assert!(
        run(TimestampTolerance::default()).entries.is_empty(),
        "a 1-second difference became a difference under the default tolerance"
    );
    // With strict, the same 1-second difference becomes "newer" = a copy target.
    let strict = run(TimestampTolerance::STRICT);
    assert_eq!(
        relatives(&strict, SyncMode::Update),
        (vec!["a.txt".to_string()], vec![])
    );
    assert!(strict.entries[0].diff.newer);
}

#[test]
fn sync_scan_job_skips_branches_that_cannot_be_listed() {
    // When the right branch is unreadable, treating its contents as "only on the left" would make
    // the mirror conversely go and delete the right's real items. Only branches readable on both
    // sides are turned into differences.
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(PathBuf::from(r"C:\src"), vec![dir("sub", r"C:\src")]);
    fs.set_directory_listing(PathBuf::from(r"C:\dst"), vec![dir("sub", r"C:\dst")]);
    fs.set_directory_listing(
        PathBuf::from(r"C:\src\sub"),
        vec![file("a.txt", r"C:\src\sub", 10, 100)],
    );
    // `C:\dst\sub` has no registered listing = an enumeration error.

    let scan = scan(&fs);
    assert!(scan.entries.is_empty());
}

#[test]
fn sync_scan_job_fails_when_a_root_cannot_be_listed() {
    // An unreadable origin is not "zero differences" but a job failure. If it were treated as a
    // success, the mirror would show an empty preview and look "already synced".
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(PathBuf::from(r"C:\src"), vec![]);
    let collected = Arc::new(Mutex::new(SyncScan::default()));
    assert!(run_job(&scan_job(&fs, &collected)).0.is_err());
}

#[test]
fn sync_scan_job_stops_on_cancellation() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(PathBuf::from(r"C:\src"), vec![]);
    fs.set_directory_listing(PathBuf::from(r"C:\dst"), vec![]);
    let collected = Arc::new(Mutex::new(SyncScan::default()));
    let token = AtomicBool::new(true);
    assert!(matches!(
        run_job_with_cancel(&scan_job(&fs, &collected), &token).0,
        Err(AppError::OperationCancelled)
    ));
}

/// Assembles scan → preview approval → apply end to end.
fn apply_job(fs: &Arc<MockFileSystem>, mode: SyncMode) -> SyncApplyJob {
    SyncApplyJob {
        plan: SyncPlan::from_scan(&scan(fs), mode),
        source_fs: fs.clone(),
        target_fs: fs.clone(),
        hwnd: None,
        timestamp_tolerance: Default::default(),
        virtual_trash: None,
    }
}

/// A layout with `new.txt` and `sub/deep.txt` on the left and `gone.txt` on the right.
fn mixed_tree() -> Arc<MockFileSystem> {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(r"C:\src"),
        vec![dir("sub", r"C:\src"), file("new.txt", r"C:\src", 10, 100)],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![dir("sub", r"C:\dst"), file("gone.txt", r"C:\dst", 10, 100)],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\src\sub"),
        vec![file("deep.txt", r"C:\src\sub", 10, 100)],
    );
    fs.set_directory_listing(PathBuf::from(r"C:\dst\sub"), vec![]);
    fs
}

#[test]
fn sync_apply_job_deletes_before_copying() {
    let fs = mixed_tree();
    let job = apply_job(&fs, SyncMode::Mirror);
    assert_eq!(job.op_type(), file_op::SYNC_APPLY);
    assert!(run_job(&job).0.is_ok());

    // Deletion comes first. With a type mismatch (replacing the right's directory with the left's
    // same-named file), if the order were reversed, the deletion would take away the file that was
    // just placed.
    let ops: Vec<CallLog> = fs
        .get_calls()
        .into_iter()
        .filter(|c| matches!(c, CallLog::DeleteItems(_) | CallLog::CopyItems(_, _)))
        .collect();
    assert_eq!(
        ops,
        vec![
            CallLog::DeleteItems(vec![PathBuf::from(r"C:\dst\gone.txt")]),
            // Once per destination, because `copy_items` takes the form of passing multiple sources
            // to one destination.
            CallLog::CopyItems(
                vec![PathBuf::from(r"C:\src\new.txt")],
                PathBuf::from(r"C:\dst")
            ),
            CallLog::CopyItems(
                vec![PathBuf::from(r"C:\src\sub\deep.txt")],
                PathBuf::from(r"C:\dst\sub")
            ),
        ]
    );
}

#[test]
fn sync_apply_job_in_update_mode_never_deletes() {
    let fs = mixed_tree();
    assert!(run_job(&apply_job(&fs, SyncMode::Update)).0.is_ok());
    assert!(
        !fs.get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::DeleteItems(_))),
        "update mode must not touch the right's extras"
    );
}

#[test]
fn sync_apply_job_groups_copies_that_share_a_destination() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(r"C:\src"),
        vec![
            file("a.txt", r"C:\src", 10, 100),
            file("b.txt", r"C:\src", 10, 100),
        ],
    );
    fs.set_directory_listing(PathBuf::from(r"C:\dst"), vec![]);
    assert!(run_job(&apply_job(&fs, SyncMode::Update)).0.is_ok());

    // Two items for the same destination are consolidated into one transfer (calling one at a time
    // would make FS round trips equal to the item count).
    let copies: Vec<CallLog> = fs
        .get_calls()
        .into_iter()
        .filter(|c| matches!(c, CallLog::CopyItems(_, _)))
        .collect();
    assert_eq!(
        copies,
        vec![CallLog::CopyItems(
            vec![
                PathBuf::from(r"C:\src\a.txt"),
                PathBuf::from(r"C:\src\b.txt")
            ],
            PathBuf::from(r"C:\dst")
        )]
    );
}

#[test]
fn sync_apply_job_transfers_overwrites_as_preapproved() {
    // Overwrites were approved in the preview, so they are transferred as "pre-approved". If this
    // reverted to normal resolution, on the local FS the OS overwrite confirmation would appear, the
    // sync would stall with no response, and the transfers to the following destinations would not
    // run either (a regression that occurred on a real machine).
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(r"C:\src"),
        vec![file("upd.txt", r"C:\src", 10, 300)],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![file("upd.txt", r"C:\dst", 10, 100)],
    );
    assert!(run_job(&apply_job(&fs, SyncMode::Mirror)).0.is_ok());
    assert_eq!(*fs.copy_preapproved.lock().unwrap(), vec![true]);
}

#[test]
fn sync_apply_job_does_not_preapprove_new_copies() {
    // An item whose destination did not exist at scan time appears in the preview as "Copy", and the
    // user does not view it as an approval of overwriting. So that nothing is overwritten without
    // confirmation if another process creates the same name between approval and apply, new copies
    // are sent to the normal confirmation route.
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(r"C:\src"),
        vec![file("new.txt", r"C:\src", 10, 100)],
    );
    fs.set_directory_listing(PathBuf::from(r"C:\dst"), vec![]);
    assert!(run_job(&apply_job(&fs, SyncMode::Update)).0.is_ok());
    assert_eq!(*fs.copy_preapproved.lock().unwrap(), vec![false]);
}

#[test]
fn sync_apply_job_separates_overwrites_from_new_copies_in_one_destination() {
    // When overwrites and new copies are mixed for the same destination, the transfers are split.
    // If they were combined, the pre-approval would extend to unexpected conflicts on the new-copy
    // side too.
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(r"C:\src"),
        vec![
            file("upd.txt", r"C:\src", 10, 300),
            file("new.txt", r"C:\src", 10, 100),
        ],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![file("upd.txt", r"C:\dst", 10, 100)],
    );
    assert!(run_job(&apply_job(&fs, SyncMode::Update)).0.is_ok());
    let mut flags = fs.copy_preapproved.lock().unwrap().clone();
    flags.sort_unstable();
    assert_eq!(
        flags,
        vec![false, true],
        "overwrites and new copies should be separate transfers"
    );
}

#[test]
fn sync_scan_job_counts_branches_it_could_not_read() {
    // If unreadable branches were swallowed, "No differences" would appear when there are no other
    // differences, misleading the user into thinking even the parts that could not be scanned are
    // synced. They are kept as a count.
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(PathBuf::from(r"C:\src"), vec![dir("sub", r"C:\src")]);
    fs.set_directory_listing(PathBuf::from(r"C:\dst"), vec![dir("sub", r"C:\dst")]);
    fs.set_directory_listing(
        PathBuf::from(r"C:\src\sub"),
        vec![file("a.txt", r"C:\src\sub", 10, 100)],
    );
    // `C:\dst\sub` has no registered listing = an enumeration error.

    let scan = scan(&fs);
    assert!(scan.entries.is_empty());
    assert_eq!(scan.unreadable, 1);
}

#[test]
fn sync_apply_job_reports_no_undo_info() {
    // Copies and deletions are mixed, so it cannot be expressed as a single inverse operation. It is
    // not put on the Undo infrastructure, and the mirror's deletions are reverted by restoring from
    // the Recycle Bin. Putting half-baked Undo information there would break the strict reverse
    // order of the history.
    let fs = mixed_tree();
    let (result, undo) = run_job(&apply_job(&fs, SyncMode::Mirror));
    assert!(result.is_ok());
    assert!(undo.is_none());
}

#[test]
fn sync_apply_job_sends_deletions_to_the_trash() {
    // The mirror's deletions must be restorable (acceptance criterion). It must not have fallen
    // through to the permanent-deletion route.
    let fs = mixed_tree();
    assert!(run_job(&apply_job(&fs, SyncMode::Mirror)).0.is_ok());
    assert!(
        !fs.get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::DeleteItemsPermanently(_)))
    );
}

#[test]
fn sync_apply_job_propagates_cancellation() {
    let fs = mixed_tree();
    let token = AtomicBool::new(true);
    let job = apply_job(&fs, SyncMode::Mirror);
    assert!(matches!(
        run_job_with_cancel(&job, &token).0,
        Err(AppError::OperationCancelled)
    ));
}

#[test]
fn sync_apply_job_reports_progress_as_a_running_total() {
    // Each `copy_items` counts its own share from 0. Passing that through as is would roll the count
    // bar back every time the destination changes, so this pins down that it is converted to a
    // running number across the whole job.
    let fs = mixed_tree();
    let job = apply_job(&fs, SyncMode::Mirror);
    let seen: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
    let record = |info: ProgressInfo| {
        seen.lock()
            .unwrap()
            .push((info.total_items, info.processed_items));
    };
    let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &record;
    let ui = crate::domain::job_ui::NoopJobUiDelegate;
    let token = AtomicBool::new(false);
    let ctx = JobContext {
        job_id: JobId::from_raw(0),
        progress,
        cancellation_token: &token,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    assert!(job.execute(&ctx).is_ok());
    let seen = seen.lock().unwrap();
    assert!(
        !seen.is_empty(),
        "cancellation is impossible unless progress flows at least once"
    );
    // The denominator is fixed at the whole plan (1 deletion + 2 copies). The running number
    // increases monotonically.
    assert!(seen.iter().all(|(total, _)| *total == 3));
    assert!(seen.windows(2).all(|w| w[0].1 <= w[1].1));
}

#[test]
fn sync_apply_job_is_not_submitted_when_nothing_differs() {
    // If a job is started with zero differences, only a progress dialog where nothing happens appears.
    let manager = JobManager::new(Arc::new(
        crate::tests::mocks::CapturingFileOperationNotifier::new(),
    ));
    let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
    assert!(
        manager
            .request_sync_apply(
                SyncPlan::default(),
                fs.clone(),
                fs,
                None,
                Default::default(),
                None
            )
            .is_none()
    );
}

/// The scan job does not block other file operations (read-only).
#[test]
fn sync_scan_runs_on_the_concurrent_lane_and_apply_on_the_exclusive_one() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let collected = Arc::new(Mutex::new(SyncScan::default()));
    assert_eq!(scan_job(&fs, &collected).lane(), JobLane::Concurrent);
    assert_eq!(
        SyncApplyJob {
            plan: SyncPlan::default(),
            source_fs: fs.clone(),
            target_fs: fs.clone(),
            hwnd: None,
            timestamp_tolerance: Default::default(),
            virtual_trash: None,
        }
        .lane(),
        JobLane::Exclusive
    );
}

// ---- #1383: content comparison / right-to-left copy ----

/// A scan that builds left and right from real files (tempdir) and lets you choose whether to
/// compare contents.
fn local_scan(left: &std::path::Path, right: &std::path::Path, compare_content: bool) -> SyncScan {
    let fs: Arc<dyn FileSystem> =
        Arc::new(crate::infrastructure::local_filesystem::LocalFileSystem::new());
    let collected = Arc::new(Mutex::new(SyncScan::default()));
    let job = SyncScanJob {
        source_root: VirtualPath::from_physical(left.to_path_buf()),
        target_root: VirtualPath::from_physical(right.to_path_buf()),
        source_fs: fs.clone(),
        target_fs: fs,
        collected: collected.clone(),
        timestamp_tolerance: Default::default(),
        compare_content,
    };
    assert!(run_job(&job).0.is_ok());
    collected.lock().unwrap().clone()
}

/// Writes `name` into `dir` and sets the modification time to UNIX_EPOCH + `mtime_secs`.
fn write_with_mtime(dir: &std::path::Path, name: &str, data: &[u8], mtime_secs: u64) {
    let path = dir.join(name);
    std::fs::write(&path, data).unwrap();
    let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    f.set_modified(UNIX_EPOCH + Duration::from_secs(mtime_secs))
        .unwrap();
}

fn local_sides() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let left = root.path().join("left");
    let right = root.path().join("right");
    std::fs::create_dir(&left).unwrap();
    std::fs::create_dir(&right).unwrap();
    (root, left, right)
}

#[test]
fn scan_with_content_finds_same_size_same_date_different_content() {
    let (_root, left, right) = local_sides();
    write_with_mtime(&left, "a.txt", b"aaaa", 1_000_000);
    write_with_mtime(&right, "a.txt", b"bbbb", 1_000_000);

    let with = local_scan(&left, &right, true);
    assert_eq!(with.entries.len(), 1);
    assert_eq!(with.entries[0].content, ContentVerdict::Differs);
    assert!(with.compared_content);

    // Control: without comparing contents, the dates and sizes are the same, so it does not show up
    // as a difference.
    assert!(local_scan(&left, &right, false).entries.is_empty());
}

#[test]
fn scan_with_content_drops_equal_content_with_different_dates() {
    let (_root, left, right) = local_sides();
    write_with_mtime(&left, "a.txt", b"same", 1_000_010);
    write_with_mtime(&right, "a.txt", b"same", 1_000_000);

    assert!(local_scan(&left, &right, true).entries.is_empty());
    let without = local_scan(&left, &right, false);
    assert_eq!(without.entries.len(), 1);
    assert!(without.entries[0].diff.newer);
}

/// If the right `sub` paired with the left `sub` is a junction, the scan does not descend into the
/// link target (#2732).
///
/// If it descended, `b.txt`, which exists only in the link target (outside the sync destination),
/// would line up for the mirror's deletion, and the left `a.txt` would line up for a copy into the
/// link target. That the local FS returns a junction as `Directory` + the reparse attribute can
/// only be verified with a real link, so this is pinned down with the real FS rather than a mock.
/// Fails when: the both-sides-directory branch of `classify_level` does not look at the right's
/// reparse.
#[test]
fn sync_scan_does_not_walk_into_a_target_junction() {
    use crate::tests::links::make_junction;
    let (root, left, right) = local_sides();
    std::fs::create_dir(left.join("sub")).unwrap();
    write_with_mtime(&left.join("sub"), "a.txt", b"aaaa", 1_000_000);
    let outside = root.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    write_with_mtime(&outside, "b.txt", b"bbbb", 1_000_000);
    make_junction(&right.join("sub"), &outside);

    let scan = local_scan(&left, &right, false);
    assert!(scan.entries.is_empty(), "{:?}", scan.entries);
    assert_eq!(scan.skipped_links, 1);
    let plan = SyncPlan::from_scan(&scan, SyncMode::Mirror);
    assert!(plan.is_empty(), "{plan:?}");
}

#[test]
fn apply_reverse_copy_writes_into_the_source_side() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(PathBuf::from(r"C:\src"), vec![]);
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![file("only-right.txt", r"C:\dst", 10, 100)],
    );
    let scan = scan(&fs);
    assert_eq!(scan.entries.len(), 1);
    let mut overrides = SyncOverrides::default();
    overrides.set(&scan.entries[0], SyncChoice::Reverse);
    let plan = SyncPlan::build(&scan, SyncMode::Update, SyncOptions::default(), &overrides);
    assert_eq!(plan.copies.len(), 1);
    assert_eq!(plan.copies[0].direction, SyncDirection::ToSource);

    let job = SyncApplyJob {
        plan,
        source_fs: fs.clone(),
        target_fs: fs.clone(),
        hwnd: None,
        timestamp_tolerance: Default::default(),
        virtual_trash: None,
    };
    assert!(run_job(&job).0.is_ok());

    let ops: Vec<CallLog> = fs
        .get_calls()
        .into_iter()
        .filter(|c| matches!(c, CallLog::DeleteItems(_) | CallLog::CopyItems(_, _)))
        .collect();
    // The right's item reaches the left's parent, and the right is not deleted.
    assert_eq!(
        ops,
        vec![CallLog::CopyItems(
            vec![PathBuf::from(r"C:\dst\only-right.txt")],
            PathBuf::from(r"C:\src")
        )]
    );
}

/// A right-to-left group **reads from the right FS and writes to the left FS** (#1383).
///
/// The tests above pass the same mock to left and right, so they stay green even without swapping
/// the FS pair. Making left and right separate instances turns `use_native_transfer` false, and it
/// goes through the streaming route (the same as local × cloud and the like). Fails when: for a
/// ToSource group, `(from_fs, to_fs)` is not swapped (the right's path is opened with the left's
/// FS).
#[test]
fn apply_reverse_copy_reads_the_target_fs_and_writes_the_source_fs() {
    let left = Arc::new(MockFileSystem::new(vec![]));
    let right = Arc::new(MockFileSystem::new(vec![]));
    left.set_directory_listing(PathBuf::from(r"C:\src"), vec![]);
    right.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![file("only-right.txt", r"C:\dst", 10, 100)],
    );
    let right_file = PathBuf::from(r"C:\dst\only-right.txt");
    right.set_read_data(right_file.clone(), b"0123456789".to_vec());

    let collected = Arc::new(Mutex::new(SyncScan::default()));
    let scan_job = SyncScanJob {
        source_root: vpath(r"C:\src"),
        target_root: vpath(r"C:\dst"),
        source_fs: left.clone(),
        target_fs: right.clone(),
        collected: collected.clone(),
        timestamp_tolerance: Default::default(),
        compare_content: false,
    };
    assert!(run_job(&scan_job).0.is_ok());
    let scan = collected.lock().unwrap().clone();
    let mut overrides = SyncOverrides::default();
    overrides.set(&scan.entries[0], SyncChoice::Reverse);
    let job = SyncApplyJob {
        plan: SyncPlan::build(&scan, SyncMode::Update, SyncOptions::default(), &overrides),
        source_fs: left.clone(),
        target_fs: right.clone(),
        hwnd: None,
        timestamp_tolerance: Default::default(),
        virtual_trash: None,
    };
    assert!(run_job(&job).0.is_ok());

    let read_from = |fs: &MockFileSystem| {
        fs.get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::OpenRead(p) if p == &right_file))
    };
    assert!(
        read_from(&right),
        "the right's version should be read from the right FS"
    );
    assert!(
        !read_from(&left),
        "must not open the right's path with the left FS"
    );
    let writes = |fs: &MockFileSystem| {
        fs.get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::CreateFile(..) | CallLog::OpenWrite(..)))
    };
    assert!(writes(&left), "should write to the left FS");
    assert!(!writes(&right), "must not write to the right FS");
}

#[test]
fn group_by_dest_separates_directions() {
    let copy = |direction| SyncCopy {
        source: vpath(r"C:\a\x.txt"),
        dest_dir: vpath(r"C:\b"),
        relative: "x.txt".to_string(),
        is_dir: false,
        size: 1,
        overwrite: false,
        direction,
    };
    let copies = vec![
        copy(SyncDirection::ToTarget),
        copy(SyncDirection::ToSource),
        copy(SyncDirection::ToTarget),
    ];
    let groups = crate::application::job_manager::jobs::group_by_dest(&copies);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].2, SyncDirection::ToTarget);
    assert_eq!(groups[0].3.len(), 2);
    assert_eq!(groups[1].2, SyncDirection::ToSource);
    assert_eq!(groups[1].3.len(), 1);
}

// ---- #3072: the mirror's deletions and the Recycle Bin / Virtual Trash ----

/// A layout with `gone.txt` and `long.txt` only on the right, `same.txt` on both sides and
/// `new.txt` only on the left. `long.txt` is one the Recycle Bin cannot take.
fn untrashable_tree() -> Arc<MockFileSystem> {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(r"C:\src"),
        vec![
            file("new.txt", r"C:\src", 10, 100),
            file("same.txt", r"C:\src", 10, 100),
        ],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![
            file("gone.txt", r"C:\dst", 10, 100),
            file("long.txt", r"C:\dst", 10, 100),
            file("same.txt", r"C:\dst", 10, 50),
        ],
    );
    fs.set_untrashable(PathBuf::from(r"C:\dst\long.txt"));
    fs
}

/// Fails when: the scan job does not ask the right FS `can_move_to_trash` for both kinds of rows
/// with a right item (right-only rows, #3072, and rows with a same-kind counterpart a mirror would
/// overwrite, #3088), marks a left-only row, or marks the wrong row.
#[test]
fn sync_scan_marks_rows_with_a_target_the_recycle_bin_cannot_take() {
    let fs = untrashable_tree();
    // The counterpart of `same.txt` cannot go to the Recycle Bin either.
    fs.set_untrashable(PathBuf::from(r"C:\dst\same.txt"));
    let scan = scan(&fs);
    let flag = |relative: &str| {
        scan.entries
            .iter()
            .find(|e| e.relative == relative)
            .unwrap_or_else(|| panic!("no row {relative}"))
            .target_untrashable
    };
    assert!(flag("long.txt"), "the untrashable right-only row is marked");
    assert!(!flag("gone.txt"), "a trashable right-only row is not");
    assert!(!flag("new.txt"), "a row without a target is never marked");
    assert!(flag("same.txt"), "the untrashable counterpart is marked");
}

/// Fails when: the plan or the apply step hands the untrashable path to a deletion (it would be
/// deleted permanently and silently), or the trashable sibling is no longer deleted. The replaced
/// `same.txt` is never deleted either: an overwrite goes in place (#3088).
#[test]
fn sync_mirror_never_deletes_an_untrashable_target() {
    let fs = untrashable_tree();
    let job = apply_job(&fs, SyncMode::Mirror);
    assert_eq!(job.plan.kept_untrashable, 1);
    assert!(run_job(&job).0.is_ok());
    let deleted: Vec<PathBuf> = fs
        .get_calls()
        .into_iter()
        .flat_map(|c| match c {
            CallLog::DeleteItems(p) | CallLog::DeleteItemsPermanently(p) => p,
            _ => Vec::new(),
        })
        .collect();
    assert_eq!(deleted, vec![PathBuf::from(r"C:\dst\gone.txt")]);
}

/// A layout with `upd.txt` on both sides: the left one is at 100, the right one at `right_mtime`.
fn overwrite_tree(right_mtime: u64) -> Arc<MockFileSystem> {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(r"C:\src"),
        vec![file("upd.txt", r"C:\src", 10, 100)],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![file("upd.txt", r"C:\dst", 10, right_mtime)],
    );
    fs
}

/// Whether `calls` hold a deletion (Recycle Bin or permanent) of the right FS.
fn has_delete_call(calls: &[CallLog]) -> bool {
    calls.iter().any(|c| {
        matches!(
            c,
            CallLog::DeleteItems(_) | CallLog::DeleteItemsPermanently(_)
        )
    })
}

/// Fails when: a mirror (with the Virtual Trash on, right older or newer) does not copy the old
/// version of the replaced file into ONE Virtual Trash unit (old bytes at `0\upd.txt`, manifest
/// `original` = the right path), deletes the right file at all (it must be overwritten in place),
/// stops copying it pre-approved, or the count bar goes back or runs past the total (#3088).
#[test]
fn sync_mirror_copies_the_replaced_version_aside_and_overwrites_in_place() {
    for right_mtime in [50, 500] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("virtual-trash");
        let fs = overwrite_tree(right_mtime);
        fs.set_read_data(PathBuf::from(r"C:\dst\upd.txt"), b"old".to_vec());
        let mut job = apply_job(&fs, SyncMode::Mirror);
        assert_eq!(job.plan.set_asides.len(), 1, "right mtime {right_mtime}");
        job.virtual_trash = Some(set_aside_policy(&root));

        let (res, _, seen) = run_recording_progress(&job);
        res.expect("the sync succeeds");

        let entries = set_aside_entries(&root);
        assert_eq!(entries.len(), 1, "one unit, right mtime {right_mtime}");
        assert_eq!(
            std::fs::read(entries[0].join("0").join("upd.txt")).unwrap(),
            b"old"
        );
        let manifest = crate::domain::virtual_trash::Manifest::from_toml(
            &std::fs::read_to_string(entries[0].join(crate::domain::virtual_trash::MANIFEST_FILE))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(manifest.items.len(), 1);
        assert_eq!(manifest.items[0].original, r"C:\dst\upd.txt");

        let calls = fs.get_calls();
        assert!(!has_delete_call(&calls), "no deletion at all: {calls:?}");
        assert!(calls.contains(&CallLog::CopyItems(
            vec![PathBuf::from(r"C:\src\upd.txt")],
            PathBuf::from(r"C:\dst")
        )));
        assert_eq!(*fs.copy_preapproved.lock().unwrap(), vec![true]);
        let total = job.plan.total() + job.plan.set_asides.len();
        assert!(
            seen.windows(2).all(|w| w[0] <= w[1]),
            "the count bar must not decrease: {seen:?}"
        );
        assert!(
            seen.iter().all(|&n| n <= total),
            "the count must not exceed the total {total}: {seen:?}"
        );
    }
}

/// Fails when: with the Virtual Trash off (no policy) a mirror sets anything aside or deletes the
/// right file, or stops overwriting it as before (#3088).
#[test]
fn sync_mirror_without_a_virtual_trash_overwrites_as_before() {
    let fs = overwrite_tree(50);
    let job = apply_job(&fs, SyncMode::Mirror);
    assert!(job.virtual_trash.is_none());
    assert!(run_job(&job).0.is_ok());
    let calls = fs.get_calls();
    assert!(!has_delete_call(&calls), "{calls:?}");
    assert!(calls.contains(&CallLog::CopyItems(
        vec![PathBuf::from(r"C:\src\upd.txt")],
        PathBuf::from(r"C:\dst")
    )));
}

/// Fails when: update mode sets the replaced version aside (it overwrites in place as before, even
/// with the Virtual Trash on), deletes anything, or stops copying.
#[test]
fn sync_update_overwrites_without_setting_aside() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("virtual-trash");
    let fs = overwrite_tree(50);
    fs.set_read_data(PathBuf::from(r"C:\dst\upd.txt"), b"old".to_vec());
    let mut job = apply_job(&fs, SyncMode::Update);
    job.virtual_trash = Some(set_aside_policy(&root));
    assert!(run_recording_progress(&job).0.is_ok());
    assert!(set_aside_entries(&root).is_empty(), "nothing is set aside");
    let calls = fs.get_calls();
    assert!(!has_delete_call(&calls), "{calls:?}");
    assert!(calls.contains(&CallLog::CopyItems(
        vec![PathBuf::from(r"C:\src\upd.txt")],
        PathBuf::from(r"C:\dst")
    )));
}

/// Fails when: a mirror overwrites a right-side file that the Recycle Bin cannot take (the
/// replaced version would be lost) instead of keeping it (#3088).
#[test]
fn sync_mirror_never_overwrites_an_untrashable_target() {
    let fs = overwrite_tree(50);
    fs.set_untrashable(PathBuf::from(r"C:\dst\upd.txt"));
    let job = apply_job(&fs, SyncMode::Mirror);
    assert_eq!(job.plan.kept_untrashable, 1);
    assert!(run_job(&job).0.is_ok());
    let calls = fs.get_calls();
    assert!(
        !calls.iter().any(|c| matches!(
            c,
            CallLog::DeleteItems(_) | CallLog::DeleteItemsPermanently(_) | CallLog::CopyItems(..)
        )),
        "{calls:?}"
    );
}

/// Fails when: the scan marks only the right row of a kind mismatch whose right item cannot go to
/// the Recycle Bin, so the left file is still copied onto the kept folder.
#[test]
fn sync_scan_carries_the_mark_to_the_left_row_of_a_kind_mismatch() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(r"C:\src"),
        vec![file("data", r"C:\src", 10, 100)],
    );
    fs.set_directory_listing(PathBuf::from(r"C:\dst"), vec![dir("data", r"C:\dst")]);
    fs.set_untrashable(PathBuf::from(r"C:\dst\data"));
    let scan = scan(&fs);
    assert_eq!(scan.entries.len(), 2);
    assert!(
        scan.entries
            .iter()
            .all(|e| e.kind_mismatch && e.target_untrashable),
        "{:?}",
        scan.entries
    );

    let job = apply_job(&fs, SyncMode::Mirror);
    assert!(job.plan.is_empty());
    assert_eq!(job.plan.kept_untrashable, 2);
}

/// Fails when: a mirror whose set-aside would exceed the Virtual Trash limit deletes anything,
/// copies anything, or does not stop with the limit error (the same as the user's delete).
#[test]
fn sync_apply_job_stops_before_anything_when_the_set_aside_exceeds_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let mut policy = set_aside_policy(&root);
    policy.max_bytes = 1;
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_virtual_trash_support(true);
    fs.set_directory_listing(
        PathBuf::from(r"C:\src"),
        vec![file("new.txt", r"C:\src", 10, 100)],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![file("gone.txt", r"C:\dst", 5, 100)],
    );
    fs.set_read_data(PathBuf::from(r"C:\dst\gone.txt"), b"hello".to_vec());
    let mut job = apply_job(&fs, SyncMode::Mirror);
    assert_eq!((job.plan.deletes.len(), job.plan.copies.len()), (1, 1));
    job.virtual_trash = Some(policy);

    let (res, _, _) = run_recording_progress(&job);
    assert!(
        matches!(res, Err(AppError::VirtualTrashTooLarge { .. })),
        "{res:?}"
    );
    assert!(set_aside_entries(&root).is_empty(), "nothing is set aside");
    assert!(
        !fs.get_calls().iter().any(|c| matches!(
            c,
            CallLog::DeleteItems(_) | CallLog::DeleteItemsPermanently(_) | CallLog::CopyItems(..)
        )),
        "nothing is deleted or copied: {:?}",
        fs.get_calls()
    );
}

/// A mock imitating a location without a Recycle Bin, with `gone.txt` only on the right, and a
/// job whose plan deletes it.
fn virtual_sync_fixture(
    virtual_trash: Option<crate::domain::virtual_trash::VirtualTrashPolicy>,
) -> (Arc<MockFileSystem>, SyncApplyJob) {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_virtual_trash_support(true);
    fs.set_directory_listing(PathBuf::from(r"C:\src"), vec![]);
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![file("gone.txt", r"C:\dst", 5, 100)],
    );
    fs.set_read_data(PathBuf::from(r"C:\dst\gone.txt"), b"hello".to_vec());
    let mut job = apply_job(&fs, SyncMode::Mirror);
    assert_eq!(job.plan.deletes.len(), 1);
    job.virtual_trash = virtual_trash;
    (fs, job)
}

fn set_aside_policy(root: &std::path::Path) -> crate::domain::virtual_trash::VirtualTrashPolicy {
    crate::domain::virtual_trash::VirtualTrashPolicy {
        root: root.to_path_buf(),
        local_fs: Arc::new(crate::infrastructure::local_filesystem::LocalFileSystem::new()),
        retention_days: 7,
        max_bytes: 1024,
        verify: false,
    }
}

/// Runs the job with COM initialized (the set-aside cleanup goes through the shell), recording
/// every reported `processed_items`.
fn run_recording_progress(
    job: &dyn FileJob,
) -> (Result<(), AppError>, Option<TransferUndoInfo>, Vec<usize>) {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let seen = Mutex::new(Vec::new());
    let progress = |info: ProgressInfo| seen.lock().unwrap().push(info.processed_items);
    let cancel = AtomicBool::new(false);
    let ui = crate::domain::job_ui::NoopJobUiDelegate;
    let ctx = JobContext {
        job_id: JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let result = job.execute(&ctx);
    let undo = ctx.transfer_undo.borrow_mut().take();
    drop(ctx);
    (result, undo, seen.into_inner().unwrap())
}

fn set_aside_entries(root: &std::path::Path) -> Vec<PathBuf> {
    std::fs::read_dir(root)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect()
        })
        .unwrap_or_default()
}

/// Fails when: a mirror deletion on a location without a Recycle Bin is not set aside, the sync
/// job's undo slot receives information, or the count bar rolls back.
#[test]
fn sync_apply_job_sets_aside_deletions_where_there_is_no_recycle_bin() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let (fs, job) = virtual_sync_fixture(Some(set_aside_policy(&root)));

    let (res, undo, seen) = run_recording_progress(&job);
    res.expect("setting aside succeeds");

    let entries = set_aside_entries(&root);
    assert_eq!(entries.len(), 1, "one set-aside unit");
    assert_eq!(
        std::fs::read(entries[0].join("0").join("gone.txt")).unwrap(),
        b"hello"
    );
    assert!(
        fs.get_calls()
            .contains(&CallLog::DeleteItems(vec![PathBuf::from(
                r"C:\dst\gone.txt"
            )])),
        "the source is removed by the later stage of the move"
    );
    assert!(undo.is_none(), "a sync job writes no undo information");
    assert!(
        seen.windows(2).all(|w| w[0] <= w[1]),
        "the count bar must not decrease: {seen:?}"
    );
}

/// Fails when: setting aside right-only items from **different parent folders** makes the count bar
/// go back. The set-aside move carries each parent as its own group and reports each from 0
/// (PR #3086 review).
#[test]
fn sync_apply_job_keeps_the_running_total_across_set_aside_groups() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("virtual-trash");
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_virtual_trash_support(true);
    fs.set_directory_listing(
        PathBuf::from(r"C:\src"),
        vec![dir("a", r"C:\src"), dir("b", r"C:\src")],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![dir("a", r"C:\dst"), dir("b", r"C:\dst")],
    );
    for side in ["a", "b"] {
        fs.set_directory_listing(PathBuf::from(format!(r"C:\src\{side}")), vec![]);
        let parent = format!(r"C:\dst\{side}");
        fs.set_directory_listing(
            PathBuf::from(&parent),
            vec![file("old.txt", &parent, 5, 100)],
        );
        fs.set_read_data(
            PathBuf::from(format!(r"{parent}\old.txt")),
            b"hello".to_vec(),
        );
    }
    let mut job = apply_job(&fs, SyncMode::Mirror);
    assert_eq!(job.plan.deletes.len(), 2);
    job.virtual_trash = Some(set_aside_policy(&root));

    let (res, _, seen) = run_recording_progress(&job);
    res.expect("setting aside succeeds");
    assert_eq!(set_aside_entries(&root).len(), 1, "one set-aside unit");
    assert!(
        seen.windows(2).all(|w| w[0] <= w[1]),
        "the count bar must not decrease: {seen:?}"
    );
    assert!(
        seen.iter().any(|&n| n >= 1),
        "progress was reported: {seen:?}"
    );
}

/// Fails when: the count shown while setting aside goes back or runs past the items handed over,
/// for the two shapes the set-aside move reports (PR #3086 review): groups that restart from 0,
/// and the removal of the sources reporting its own count after the copy's within one group (an
/// inference from "the count dropped" took the latter for a new group and showed 3, 4 for 2 items).
#[test]
fn set_aside_count_only_grows_and_stays_within_the_items() {
    use super::super::jobs::SetAsideCount;
    let shown = |limit: usize, reports: &[usize]| {
        let count = SetAsideCount::new(limit);
        reports
            .iter()
            .map(|&n| count.observe(n))
            .collect::<Vec<_>>()
    };
    // Two groups of one item each.
    assert_eq!(
        shown(2, &[0, 0, 1, 1, 0, 0, 1, 1]),
        vec![0, 0, 1, 1, 1, 1, 1, 1]
    );
    // One group of two items: copy 1, 2, then the source removal 1, 2.
    assert_eq!(shown(2, &[1, 2, 1, 2]), vec![1, 2, 2, 2]);
    // A report beyond the items handed over (e.g. a count of descendants) is capped.
    assert_eq!(shown(2, &[5]), vec![2]);
}

/// Fails when: two right-only files in one parent set aside before a left→right copy make the
/// count bar go back or run past the plan's total.
#[test]
fn sync_apply_job_count_stays_within_the_plan_when_setting_aside_then_copying() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("virtual-trash");
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_virtual_trash_support(true);
    fs.set_directory_listing(
        PathBuf::from(r"C:\src"),
        vec![file("new.txt", r"C:\src", 1, 100)],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![
            file("old1.txt", r"C:\dst", 5, 100),
            file("old2.txt", r"C:\dst", 5, 100),
        ],
    );
    for name in ["old1.txt", "old2.txt"] {
        fs.set_read_data(PathBuf::from(format!(r"C:\dst\{name}")), b"hello".to_vec());
    }
    let mut job = apply_job(&fs, SyncMode::Mirror);
    assert_eq!(job.plan.total(), 3);
    job.virtual_trash = Some(set_aside_policy(&root));

    let (res, _, seen) = run_recording_progress(&job);
    res.expect("the sync succeeds");
    assert!(
        seen.windows(2).all(|w| w[0] <= w[1]),
        "the count bar must not decrease: {seen:?}"
    );
    assert!(
        seen.iter().all(|&n| n <= 3),
        "the count must not exceed the plan: {seen:?}"
    );
}

/// Fails when: without a policy (setting off) the deletion is not handed to `delete_items` as
/// before, or something is set aside anyway.
#[test]
fn sync_apply_job_without_a_policy_deletes_as_before() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let (fs, job) = virtual_sync_fixture(None);

    let (res, undo, _) = run_recording_progress(&job);
    res.expect("the deletion succeeds");

    assert!(set_aside_entries(&root).is_empty(), "nothing is set aside");
    assert!(
        fs.get_calls()
            .contains(&CallLog::DeleteItems(vec![PathBuf::from(
                r"C:\dst\gone.txt"
            )]))
    );
    assert!(undo.is_none());
}

/// Fails when: a mirror whose replaced versions exceed the Virtual Trash limit changes anything
/// (sets aside, deletes the right-only file, or copies) instead of stopping with the limit error
/// before anything changes (#3088).
#[test]
fn sync_apply_job_stops_before_anything_when_replaced_versions_exceed_the_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("virtual-trash");
    let mut policy = set_aside_policy(&root);
    policy.max_bytes = 1;
    let fs = overwrite_tree(50);
    fs.set_virtual_trash_support(true);
    fs.set_read_data(PathBuf::from(r"C:\dst\upd.txt"), b"old-content".to_vec());
    // A right-only file, so the plan also holds a deletion that must not happen.
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![
            file("upd.txt", r"C:\dst", 10, 50),
            file("gone.txt", r"C:\dst", 0, 100),
        ],
    );
    let mut job = apply_job(&fs, SyncMode::Mirror);
    assert_eq!((job.plan.deletes.len(), job.plan.set_asides.len()), (1, 1));
    job.virtual_trash = Some(policy);

    let (res, _, _) = run_recording_progress(&job);
    assert!(
        matches!(res, Err(AppError::VirtualTrashTooLarge { .. })),
        "{res:?}"
    );
    assert!(set_aside_entries(&root).is_empty(), "nothing is set aside");
    assert!(
        !fs.get_calls().iter().any(|c| matches!(
            c,
            CallLog::DeleteItems(_) | CallLog::DeleteItemsPermanently(_) | CallLog::CopyItems(..)
        )),
        "nothing is deleted or copied: {:?}",
        fs.get_calls()
    );
}

/// Fails when: a replaced version that cannot be read (no data for the mock's right file) leaves a
/// partly filled unit behind, or the sync goes on to delete or overwrite instead of stopping with
/// the copy error before anything on the right changes (#3088).
#[test]
fn sync_apply_job_stops_before_anything_when_a_replaced_version_cannot_be_copied_aside() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("virtual-trash");
    let fs = overwrite_tree(50);
    fs.set_virtual_trash_support(true);
    // No `set_read_data` for `C:\dst\upd.txt`: reading it for the copy fails.
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![
            file("upd.txt", r"C:\dst", 10, 50),
            file("gone.txt", r"C:\dst", 0, 100),
        ],
    );
    let mut job = apply_job(&fs, SyncMode::Mirror);
    assert_eq!((job.plan.deletes.len(), job.plan.set_asides.len()), (1, 1));
    job.virtual_trash = Some(set_aside_policy(&root));

    let (res, _, _) = run_recording_progress(&job);
    assert!(res.is_err(), "the sync must stop with an error: {res:?}");
    assert!(
        !matches!(res, Err(AppError::VirtualTrashTooLarge { .. })),
        "the failure is the copy's, not the limit: {res:?}"
    );
    assert!(
        set_aside_entries(&root).is_empty(),
        "the half-filled unit is discarded"
    );
    assert!(
        !fs.get_calls().iter().any(|c| matches!(
            c,
            CallLog::DeleteItems(_) | CallLog::DeleteItemsPermanently(_) | CallLog::CopyItems(..)
        )),
        "nothing is deleted or copied: {:?}",
        fs.get_calls()
    );
}

/// Fails when: the deletions failing (after the replaced versions were copied aside) leaves the
/// unit behind although nothing was overwritten, or the sync goes on to copy (#3088).
#[test]
fn sync_apply_job_discards_the_set_aside_when_the_deletions_fail() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("virtual-trash");
    let fs = overwrite_tree(50);
    // The deletion goes to `delete_items` (not the Virtual Trash), where it is made to fail.
    fs.set_virtual_trash_support(false);
    fs.set_read_data(PathBuf::from(r"C:\dst\upd.txt"), b"old".to_vec());
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![
            file("upd.txt", r"C:\dst", 10, 50),
            file("gone.txt", r"C:\dst", 0, 100),
        ],
    );
    fs.set_error(PathBuf::from(r"C:\dst\gone.txt"), "locked".to_string());
    let mut job = apply_job(&fs, SyncMode::Mirror);
    assert_eq!((job.plan.deletes.len(), job.plan.set_asides.len()), (1, 1));
    job.virtual_trash = Some(set_aside_policy(&root));

    let (res, _, _) = run_recording_progress(&job);
    assert!(res.is_err(), "the deletion error is returned: {res:?}");
    assert!(
        set_aside_entries(&root).is_empty(),
        "the unit is discarded: nothing was overwritten"
    );
    assert!(
        !fs.get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::CopyItems(..))),
        "nothing is copied: {:?}",
        fs.get_calls()
    );
}

// ---- Items whose source name cannot be placed at the destination (#3234) ----

/// Scans and builds the apply job of an update-mode sync from `left` (a mock remote, rooted at
/// `C:\src`) into the real local folder `right_root`. Left and right are different FSs, so the
/// copies take the streaming route (`cross_fs_copy_items`), where #3211 rejects names.
fn streaming_sync(left: Arc<MockFileSystem>, right_root: &std::path::Path) -> SyncApplyJob {
    let right: Arc<dyn crate::domain::FileSystem> =
        Arc::new(crate::infrastructure::local_filesystem::LocalFileSystem::new());
    let collected = Arc::new(Mutex::new(SyncScan::default()));
    let scan_job = SyncScanJob {
        source_root: vpath(r"C:\src"),
        target_root: VirtualPath::from_physical(right_root.to_path_buf()),
        source_fs: left.clone(),
        target_fs: right.clone(),
        collected: collected.clone(),
        timestamp_tolerance: Default::default(),
        compare_content: false,
    };
    run_job(&scan_job).0.expect("the scan succeeds");
    let scan = collected.lock().unwrap().clone();
    SyncApplyJob {
        plan: SyncPlan::from_scan(&scan, SyncMode::Update),
        source_fs: left,
        target_fs: right,
        hwnd: None,
        timestamp_tolerance: Default::default(),
        virtual_trash: None,
    }
}

/// A left side (a mock remote) holding names a local destination rejects (#3211), synced into a
/// real local folder on the right (`<tmp>\a\right`).
///
/// - `d\` exists only on the left and is copied whole: `ok.txt`, a folder named `..` (with a
///   child) and a file named `C:evil_3234.txt`.
/// - A top-level file named `..\evil_3234.txt`.
/// - `both\` exists on both sides; its `new.txt` is only on the left, so it is copied by **a
///   second group** (another destination folder) after the root's group.
///
/// `new_txt_readable = false` leaves `new.txt` without data, so the second group's transfer fails
/// for another reason.
fn hostile_sync(new_txt_readable: bool) -> (tempfile::TempDir, SyncApplyJob) {
    let left = Arc::new(MockFileSystem::new(vec![]));
    let item = |name: &str, path: &str, is_dir: bool| {
        if is_dir {
            left.mark_as_dir(PathBuf::from(path));
        }
        left.set_item_name(PathBuf::from(path), name);
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            if is_dir {
                FileType::Directory
            } else {
                FileType::File
            },
            4,
            Some(UNIX_EPOCH + Duration::from_secs(100)),
            0,
        )
    };
    let root = vec![
        item("d", r"C:\src\d", true),
        item("..\\evil_3234.txt", r"C:\src\t", false),
        item("both", r"C:\src\both", true),
    ];
    let d = vec![
        item("ok.txt", r"C:\src\d\ok", false),
        item("..", r"C:\src\d\up", true),
        item("C:evil_3234.txt", r"C:\src\d\drive", false),
    ];
    let up = vec![item("inner.txt", r"C:\src\d\up\inner", false)];
    let both = vec![
        item("new.txt", r"C:\src\both\new.txt", false),
        item("C:both_3234.txt", r"C:\src\both\drive", false),
    ];
    left.set_directory_listing(PathBuf::from(r"C:\src"), root);
    left.set_directory_listing(PathBuf::from(r"C:\src\d"), d);
    left.set_directory_listing(PathBuf::from(r"C:\src\d\up"), up);
    left.set_directory_listing(PathBuf::from(r"C:\src\both"), both);
    for path in [
        r"C:\src\t",
        r"C:\src\d\ok",
        r"C:\src\d\drive",
        r"C:\src\d\up\inner",
        r"C:\src\both\drive",
    ] {
        left.set_read_data(PathBuf::from(path), b"data".to_vec());
    }
    if new_txt_readable {
        left.set_read_data(PathBuf::from(r"C:\src\both\new.txt"), b"new".to_vec());
    }

    let tmp = tempfile::tempdir().unwrap();
    let right_root = tmp.path().join("a").join("right");
    std::fs::create_dir_all(right_root.join("both")).unwrap();
    let job = streaming_sync(left, &right_root);
    (tmp, job)
}

/// The names in a partial failure, split back into a sorted list.
fn not_synced_names(result: &Result<(), AppError>) -> Vec<String> {
    match result {
        Err(AppError::ItemsNotSynced { names, .. }) => {
            let mut out: Vec<String> = names.split(", ").map(str::to_string).collect();
            out.sort();
            out
        }
        other => panic!("expected ItemsNotSynced: {other:?}"),
    }
}

/// The reproduction of #3234: a sync from a source holding names rejected by #3211 ended as a
/// success and the items were missing without a word. Fails when: `copy_differences` drops the
/// rows of `cross_fs_copy_items` again (the result is `Ok`).
#[test]
fn sync_apply_names_the_items_whose_names_cannot_be_placed() {
    let (tmp, job) = hostile_sync(true);
    let result = run_job(&job).0;

    // Named by their paths relative to the sync roots, so that `..` says which item it was.
    assert_eq!(
        not_synced_names(&result),
        vec![
            "..\\evil_3234.txt".to_string(),
            "both/C:both_3234.txt".to_string(),
            "d/..".to_string(),
            "d/C:evil_3234.txt".to_string(),
        ]
    );
    // The reason is the name check's own wording (it names the rejected name), not a generic one.
    // The rejections name different names, so the wording says it is the first one's cause.
    let Err(AppError::ItemsNotSynced { cause, mixed, .. }) = &result else {
        unreachable!()
    };
    assert!(*mixed);
    use crate::domain::error::ErrorDetail;
    let ErrorDetail::Localized { key, args } = &**cause else {
        panic!("the cause is a translatable detail: {cause:?}");
    };
    let invalid_name = AppError::InvalidFileName(ErrorDetail::Raw(String::new()));
    assert_eq!(*key, invalid_name.message_key(), "{cause:?}");
    assert!(
        matches!(
            args.as_slice(),
            [("name", ErrorDetail::Localized { key, .. })] if key.starts_with("error-detail-name-")
        ),
        "{cause:?}"
    );
    // The rest was carried, and nothing landed outside the right folder.
    let right = tmp.path().join("a").join("right");
    assert!(right.join("d").join("ok.txt").is_file());
    assert!(!tmp.path().join("a").join("evil_3234.txt").exists());
    assert!(!tmp.path().join("a").join("inner.txt").exists());
}

/// A rejected name does not stop the sync: the groups after it are still carried before the
/// partial failure is returned. Fails when: the rejection is returned from inside the loop.
#[test]
fn sync_apply_keeps_carrying_the_other_groups_after_a_rejected_name() {
    let (tmp, job) = hostile_sync(true);
    let result = run_job(&job).0;
    assert!(
        matches!(result, Err(AppError::ItemsNotSynced { .. })),
        "{result:?}"
    );
    let new_txt = tmp
        .path()
        .join("a")
        .join("right")
        .join("both")
        .join("new.txt");
    assert_eq!(std::fs::read(new_txt).unwrap(), b"new");
}

/// An error that stops the transfer takes priority over the left-out names — it is the thing to
/// fix first. Fails when: the collected names replace the transfer's own error.
#[test]
fn sync_apply_prefers_the_transfer_error_over_the_rejected_names() {
    let (_tmp, job) = hostile_sync(false);
    let result = run_job(&job).0;
    assert!(
        matches!(result, Err(AppError::Io(_))),
        "the read failure of new.txt is returned: {result:?}"
    );
}

/// Rejections with the same cause (two folders named `..` under `p\` and `q\`) are one cause, so
/// the wording does not say "the first failure". Fails when: `mixed` is always true, or compares
/// something other than the rows' details.
#[test]
fn sync_apply_reports_one_cause_when_every_rejection_is_the_same() {
    let left = Arc::new(MockFileSystem::new(vec![]));
    let mut root = Vec::new();
    for top in ["p", "q"] {
        let top_path = format!(r"C:\src\{top}");
        let up_path = format!(r"{top_path}\up");
        left.mark_as_dir(PathBuf::from(&top_path));
        left.mark_as_dir(PathBuf::from(&up_path));
        left.set_item_name(PathBuf::from(&top_path), top);
        left.set_item_name(PathBuf::from(&up_path), "..");
        root.push(dir(top, r"C:\src"));
        left.set_directory_listing(
            PathBuf::from(&top_path),
            vec![FileItem::new(
                "..".to_string(),
                PathBuf::from(&up_path),
                FileType::Directory,
                0,
                None,
                0,
            )],
        );
        left.set_directory_listing(PathBuf::from(&up_path), vec![]);
    }
    left.set_directory_listing(PathBuf::from(r"C:\src"), root);
    let tmp = tempfile::tempdir().unwrap();
    let job = streaming_sync(left, tmp.path());
    let result = run_job(&job).0;
    assert_eq!(
        not_synced_names(&result),
        vec!["p/..".to_string(), "q/..".to_string()]
    );
    assert!(
        matches!(result, Err(AppError::ItemsNotSynced { mixed: false, .. })),
        "{result:?}"
    );
}

/// Control: a streaming sync without rejected names still ends as a success. Fails when: the
/// result is a partial failure regardless of the rows.
#[test]
fn sync_apply_without_rejected_names_still_succeeds() {
    let left = Arc::new(MockFileSystem::new(vec![]));
    left.set_directory_listing(
        PathBuf::from(r"C:\src"),
        vec![file("plain.txt", r"C:\src", 4, 100)],
    );
    left.set_read_data(PathBuf::from(r"C:\src\plain.txt"), b"data".to_vec());
    let tmp = tempfile::tempdir().unwrap();
    let job = streaming_sync(left, tmp.path());
    let result = run_job(&job).0;
    assert!(result.is_ok(), "{result:?}");
    assert!(tmp.path().join("plain.txt").is_file());
}

// ---- Names that differ only in case (#3386) ----

/// Real left and right folders that distinguish case. `None` where the attribute cannot be set.
fn case_sensitive_sides() -> Option<(tempfile::TempDir, PathBuf, PathBuf)> {
    use crate::infrastructure::local_filesystem::query::set_case_sensitive;
    let (root, left, right) = local_sides();
    if !set_case_sensitive(&left, true) || !set_case_sensitive(&right, true) {
        eprintln!("skipped: cannot set the case-sensitive attribute here");
        return None;
    }
    Some((root, left, right))
}

/// Update: the left `A.txt` is older than the right `A.txt`, and an unrelated `a.txt` (older than
/// both) sits next to it.
///
/// Fails when: names are folded in a folder that distinguishes them — `a.txt` hides `A.txt`, the
/// left one looks newer, and the newer right `A.txt` would be overwritten.
#[test]
fn sync_scan_update_keeps_the_newer_file_next_to_a_case_variant() {
    let Some((_root, left, right)) = case_sensitive_sides() else {
        return;
    };
    write_with_mtime(&left, "A.txt", b"old", 1_000_000);
    write_with_mtime(&right, "A.txt", b"new", 2_000_000);
    write_with_mtime(&right, "a.txt", b"other", 500_000);

    let scan = local_scan(&left, &right, false);

    let (copies, deletes) = relatives(&scan, SyncMode::Update);
    assert!(copies.is_empty(), "nothing is copied: {copies:?}");
    assert!(deletes.is_empty(), "{deletes:?}");
}

/// Mirror: both sides hold the same `DIR\x.txt` and `dir\keep.txt`.
///
/// Fails when: `DIR` is paired with `dir`, so the contents of one of them look "only on the right"
/// and are deleted.
#[test]
fn sync_scan_mirror_does_not_delete_from_a_case_variant_folder() {
    let Some((_root, left, right)) = case_sensitive_sides() else {
        return;
    };
    for side in [&left, &right] {
        for (dir, name) in [("DIR", "x.txt"), ("dir", "keep.txt")] {
            std::fs::create_dir(side.join(dir)).unwrap();
            write_with_mtime(&side.join(dir), name, b"same", 1_000_000);
        }
    }

    let scan = local_scan(&left, &right, false);

    assert_eq!(
        relatives(&scan, SyncMode::Mirror),
        (Vec::<String>::new(), Vec::<String>::new())
    );
}

/// Mirror: the version set aside before an overwrite is the one that is overwritten.
///
/// Fails when: the counterpart of `A.txt` is looked up with the folded name, so `a.txt` is copied
/// into the Virtual Trash while the contents of `A.txt` are lost.
#[test]
fn sync_mirror_sets_aside_the_file_it_overwrites() {
    let Some((_root, left, right)) = case_sensitive_sides() else {
        return;
    };
    for (name, left_data) in [("A.txt", "new-A"), ("a.txt", "same-a")] {
        write_with_mtime(&left, name, left_data.as_bytes(), 2_000_000);
    }
    write_with_mtime(&right, "A.txt", b"old", 1_000_000);
    write_with_mtime(&right, "a.txt", b"same-a", 2_000_000);

    let plan = SyncPlan::from_scan(&local_scan(&left, &right, false), SyncMode::Mirror);

    let names = |paths: Vec<&VirtualPath>| -> Vec<String> {
        paths.iter().filter_map(|p| p.file_name()).collect()
    };
    assert_eq!(
        names(plan.copies.iter().map(|c| &c.source).collect()),
        ["A.txt"]
    );
    assert_eq!(
        names(plan.set_asides.iter().map(|d| &d.target).collect()),
        ["A.txt"]
    );
    assert!(plan.deletes.is_empty());
}

/// `sub` on both sides, where the left holds an old `A.txt` and the right a newer `a.txt`.
fn case_variant_below_sub() -> Arc<MockFileSystem> {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    for (side, name, mtime) in [(r"C:\src", "A.txt", 100), (r"C:\dst", "a.txt", 500)] {
        let sub = format!(r"{side}\sub");
        fs.set_directory_listing(PathBuf::from(side), vec![dir("sub", side)]);
        fs.set_directory_listing(PathBuf::from(&sub), vec![file(name, &sub, 10, mtime)]);
    }
    fs
}

/// The rule is decided again for each pair of folders, and the stricter side wins.
///
/// Fails when: the rule of the root is carried down (in either direction), or only one side is
/// asked.
#[test]
fn sync_scan_decides_the_rule_for_each_subfolder() {
    use crate::domain::file_system::NameEquivalence::{Exact, IgnoreCase};
    let apart = (vec!["sub/A.txt".to_string()], vec!["sub/a.txt".to_string()]);
    let paired = (vec!["sub/A.txt".to_string()], Vec::new());
    for (rules, expected) in [
        (vec![], &paired),
        // The root distinguishes, `sub` does not.
        (
            vec![
                (r"C:\src", Exact),
                (r"C:\dst", Exact),
                (r"C:\src\sub", IgnoreCase),
                (r"C:\dst\sub", IgnoreCase),
            ],
            &paired,
        ),
        // Only `sub` distinguishes, on one of the sides.
        (vec![(r"C:\src\sub", Exact)], &apart),
        (vec![(r"C:\dst\sub", Exact)], &apart),
    ] {
        let fs = case_variant_below_sub();
        for (dir, rule) in &rules {
            fs.set_name_equivalence_in(PathBuf::from(dir), *rule);
        }
        assert_eq!(
            &relatives(&scan(&fs), SyncMode::Mirror),
            expected,
            "{rules:?}"
        );
    }
}

/// Only the left folder distinguishes case, and the right `a.txt` cannot go to the Recycle Bin: the
/// left `A.txt` would land on the kept file, so a mirror keeps both rows.
///
/// Fails when: the mark is carried by the stricter rule of the pair instead of the rule of the
/// right folder, so the copy runs into an overwrite the preview did not show. With a right folder
/// that distinguishes case too, the copy does not collide and must go ahead.
#[test]
fn sync_mirror_does_not_copy_onto_a_kept_case_variant() {
    use crate::domain::file_system::NameEquivalence::Exact;
    for (right_distinguishes, kept, copied) in [(false, 2, 0), (true, 1, 1)] {
        let fs = case_variant_below_sub();
        fs.set_name_equivalence_in(PathBuf::from(r"C:\src\sub"), Exact);
        if right_distinguishes {
            fs.set_name_equivalence_in(PathBuf::from(r"C:\dst\sub"), Exact);
        }
        fs.set_untrashable(PathBuf::from(r"C:\dst\sub\a.txt"));

        let plan = SyncPlan::from_scan(&scan(&fs), SyncMode::Mirror);

        assert_eq!(plan.kept_untrashable, kept, "{right_distinguishes}");
        assert_eq!(plan.copies.len(), copied, "{right_distinguishes}");
        assert!(plan.deletes.is_empty());
    }
}

/// A network share cannot be asked for the attribute, so a listing that holds both spellings is the
/// evidence.
///
/// Fails when: the listing is not looked at and the newer right `A.txt` is overwritten because
/// `a.txt` hides it.
#[test]
fn sync_scan_uses_the_listing_when_the_attribute_is_unavailable() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(r"C:\src"),
        vec![file("A.txt", r"C:\src", 10, 300)],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![
            file("A.txt", r"C:\dst", 10, 500),
            file("a.txt", r"C:\dst", 10, 100),
        ],
    );

    assert!(relatives(&scan(&fs), SyncMode::Update).0.is_empty());
}

// ---- Names that share a lowercase form and are still apart in Windows (#3391) ----

/// Pairs that coexist in an ordinary folder although their Unicode lowercase forms are the same.
const APART_IN_WINDOWS: [(&str, &str); 5] = [
    ("\u{212B}", "\u{E5}"),
    ("\u{2126}", "\u{3C9}"),
    ("\u{212A}", "k"),
    ("\u{130}", "i\u{307}"),
    ("\u{1E9E}", "\u{DF}"),
];

/// Each side holds only one spelling of the pair, as a folder: the left one a newer `x.txt`, the
/// right one an unrelated `x.txt` and `keep.txt`.
///
/// Fails when: the two folders are paired, so an update overwrites the unrelated `x.txt` and a
/// mirror deletes `keep.txt` inside the folder and copies the left contents into it.
#[test]
fn sync_scan_keeps_folders_apart_that_share_a_lowercase_form() {
    for (a, b) in APART_IN_WINDOWS {
        for (l, r) in [(a, b), (b, a)] {
            let (_root, left, right) = local_sides();
            std::fs::create_dir(left.join(l)).unwrap();
            std::fs::create_dir(right.join(r)).unwrap();
            write_with_mtime(&left.join(l), "x.txt", b"left", 2_000_000);
            write_with_mtime(&right.join(r), "x.txt", b"right", 1_000_000);
            write_with_mtime(&right.join(r), "keep.txt", b"keep", 1_000_000);

            let scan = local_scan(&left, &right, false);

            assert_eq!(
                relatives(&scan, SyncMode::Update),
                (vec![l.to_string()], vec![]),
                "{l:?} {r:?}"
            );
            let plan = SyncPlan::from_scan(&scan, SyncMode::Mirror);
            assert!(plan.copies.iter().all(|c| c.is_dir && !c.overwrite));
            assert_eq!(
                relatives(&scan, SyncMode::Mirror),
                (vec![l.to_string()], vec![r.to_string()]),
                "{l:?} {r:?}"
            );
        }
    }
}

/// Files of the same size and date.
///
/// Fails when: the two names are paired, so the left file looks identical and is not copied
/// without a word.
#[test]
fn sync_scan_copies_a_file_whose_name_only_shares_a_lowercase_form() {
    for (a, b) in APART_IN_WINDOWS {
        for (l, r) in [(a, b), (b, a)] {
            let (_root, left, right) = local_sides();
            write_with_mtime(&left, l, b"same", 1_000_000);
            write_with_mtime(&right, r, b"same", 1_000_000);

            let scan = local_scan(&left, &right, false);

            assert_eq!(
                relatives(&scan, SyncMode::Update),
                (vec![l.to_string()], vec![]),
                "{l:?} {r:?}"
            );
        }
    }
}

/// The right `\u{E5}` cannot go to the Recycle Bin, and the left `\u{212B}` does not land on it.
///
/// Fails when: the copy is held back because the kept right item shares its lowercase form. Under
/// the rule of a cloud file system the two are one name, and the copy is held back as before.
#[test]
fn sync_mirror_copies_next_to_a_kept_item_that_shares_a_lowercase_form() {
    use crate::domain::file_system::NameEquivalence::{Exact, IgnoreCase, IgnoreCaseAsWindows};
    for (left_rule, right_rule, kept, copied) in [
        (IgnoreCaseAsWindows, IgnoreCaseAsWindows, 1, 1),
        (Exact, IgnoreCaseAsWindows, 1, 1),
        // From a local folder to a cloud.
        (IgnoreCaseAsWindows, IgnoreCase, 2, 0),
    ] {
        let fs = Arc::new(MockFileSystem::new(vec![]));
        for (side, name) in [(r"C:\src", "\u{212B}"), (r"C:\dst", "\u{E5}")] {
            fs.set_directory_listing(PathBuf::from(side), vec![file(name, side, 10, 100)]);
        }
        fs.set_name_equivalence_in(PathBuf::from(r"C:\src"), left_rule);
        fs.set_name_equivalence_in(PathBuf::from(r"C:\dst"), right_rule);
        fs.set_untrashable(PathBuf::from("C:\\dst\\\u{E5}"));

        let plan = SyncPlan::from_scan(&scan(&fs), SyncMode::Mirror);

        assert_eq!(plan.kept_untrashable, kept, "{right_rule:?}");
        assert_eq!(plan.copies.len(), copied, "{right_rule:?}");
        assert!(plan.deletes.is_empty());
    }
}

/// Fails when: an ordinary folder stops taking spellings that differ only in case for one name.
#[test]
fn sync_scan_still_pairs_case_variants_in_ordinary_folders() {
    let (_root, left, right) = local_sides();
    for (side, dir, name) in [(&left, "Docs", "Readme.md"), (&right, "docs", "readme.md")] {
        std::fs::create_dir(side.join(dir)).unwrap();
        write_with_mtime(&side.join(dir), name, b"same", 1_000_000);
        write_with_mtime(side, name, b"same", 1_000_000);
    }

    let scan = local_scan(&left, &right, false);

    assert!(scan.entries.is_empty(), "{:?}", scan.entries);
}
