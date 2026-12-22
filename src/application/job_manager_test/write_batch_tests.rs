//! Write batch (#1477) — the caller side of the hook that tells the destination FS about "before and
//! after a series of writes".
//!
//! A format that rewrites the whole (an archive) holds the writes between begin and commit
//! provisionally and commits them in one go at commit. What is guarded here is that the job side
//! keeps "begin once and commit once per job (however it ends)", and that a commit failure is treated
//! as "not a single item has landed at the destination".

use super::super::{FileJob, JobContext, MoveJob, TransferSource, UpdateTimestampsJob};
use super::super::{ItemOutcomeKind, cross_fs_copy_items};
use crate::domain::error::AppError;
use crate::domain::file_system::{FileSystem, ProgressInfo, UnfinishedKind};
use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, MockFileSystem};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

const NAMES: [&str; 3] = ["a.txt", "b.txt", "c.txt"];

fn source() -> Arc<MockFileSystem> {
    let src = Arc::new(MockFileSystem::new(vec![
        "C:\\src\\a.txt",
        "C:\\src\\b.txt",
        "C:\\src\\c.txt",
    ]));
    for n in NAMES {
        src.set_read_data(PathBuf::from(format!("C:\\src\\{n}")), b"data".to_vec());
    }
    src
}

fn dest() -> Arc<MockFileSystem> {
    Arc::new(MockFileSystem::new(vec!["C:\\dest"]))
}

fn count(fs: &MockFileSystem, want: fn(&CallLog) -> bool) -> usize {
    fs.get_calls().iter().filter(|c| want(c)).count()
}
fn begins(fs: &MockFileSystem) -> usize {
    *fs.begin_batch_calls.lock().unwrap()
}
fn commits(fs: &MockFileSystem) -> usize {
    *fs.commit_batch_calls.lock().unwrap()
}
fn open_writes(fs: &MockFileSystem) -> usize {
    count(fs, |c| matches!(c, CallLog::OpenWrite(..)))
}

type CopyRun = (
    Vec<super::super::ItemOutcome>,
    Vec<crate::domain::file_system::UnfinishedItem>,
    Result<(), AppError>,
);

fn copy(
    src: &Arc<MockFileSystem>,
    dest: &Arc<MockFileSystem>,
    cancel: Option<&AtomicBool>,
    verify: Option<&std::cell::RefCell<Vec<crate::application::copy_verify::VerifyPair>>>,
) -> CopyRun {
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, true);
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    cross_fs_copy_items(
        NAMES
            .iter()
            .map(|n| PathBuf::from(format!("C:\\src\\{n}")))
            .collect(),
        None,
        None,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &|_| {},
        cancel,
        &mut conflict,
        false,
        None,
        verify,
    )
}

/// A copy of 3 items gives begin=1, commit=1. Fails if it were committed per item.
#[test]
fn cross_fs_copy_calls_begin_once_and_commit_once() {
    let (src, dest) = (source(), dest());
    let (outcomes, _, result) = copy(&src, &dest, None, None);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(outcomes.len(), 3);
    assert_eq!(begins(&dest), 1);
    assert_eq!(commits(&dest), 1);
    assert_eq!(open_writes(&dest), 3);
}

/// Even when stopped by cancellation, it commits (what was finished writing is committed).
#[test]
fn commit_is_called_even_when_the_copy_is_cancelled() {
    let (src, dest) = (source(), dest());
    let cancel = AtomicBool::new(true);
    let (_, _, result) = copy(&src, &dest, Some(&cancel), None);
    assert!(matches!(result, Err(AppError::OperationCancelled)));
    assert_eq!(begins(&dest), 1);
    assert_eq!(commits(&dest), 1);
}

/// If begin fails, nothing is written and commit is not called either.
#[test]
fn a_failed_begin_writes_nothing_and_skips_commit() {
    let (src, dest) = (source(), dest());
    *dest.begin_batch_fail.lock().unwrap() = true;
    let (outcomes, unfinished, result) = copy(&src, &dest, None, None);
    assert!(result.is_err());
    assert!(outcomes.is_empty());
    assert!(unfinished.is_empty());
    assert_eq!(open_writes(&dest), 0);
    assert_eq!(commits(&dest), 0);
}

/// If commit fails, all the items that had been treated as successful revert to
/// `Failed { wrote: false }`, the listing carries as many failures as there are items, and the
/// return value is commit's error. The note for verification becomes empty too.
#[test]
fn a_failed_commit_demotes_copied_items_to_failed() {
    let (src, dest) = (source(), dest());
    *dest.commit_batch_fail.lock().unwrap() = true;
    let verify = std::cell::RefCell::new(Vec::new());
    let (outcomes, unfinished, result) = copy(&src, &dest, None, Some(&verify));
    match &result {
        Err(AppError::Unknown(m)) => assert_eq!(*m, "Mock commit_write_batch failure".into()),
        other => panic!("expected commit's error: {other:?}"),
    }
    assert_eq!(outcomes.len(), 3);
    for o in &outcomes {
        assert_eq!(o.kind, ItemOutcomeKind::NOTHING_ARRIVED);
        assert!(o.descendants.is_empty());
    }
    let failed: Vec<&str> = unfinished
        .iter()
        .filter(|u| matches!(u.kind, UnfinishedKind::Failed { .. }))
        .map(|u| u.name.as_str())
        .collect();
    assert_eq!(failed, NAMES.to_vec());
    assert!(verify.borrow().is_empty());
}

/// If commit fails on a Move, not a single source is deleted.
#[test]
fn move_keeps_sources_when_the_commit_fails() {
    let (src, dest) = (source(), dest());
    *dest.commit_batch_fail.lock().unwrap() = true;
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let job = MoveJob {
        probe_sources: Vec::new(),
        items: NAMES
            .iter()
            .map(|n| TransferSource {
                dest_name: None,
                descend: None,
                subtree: None,
                path: PathBuf::from(format!("C:\\src\\{n}")),
                name: n.to_string(),
                fs: src_fs.clone(),
                rel_dir: Vec::new(),
            })
            .collect(),
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: false,
    };
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let progress = |_: ProgressInfo| {};
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let res = job.execute(&ctx);
    assert!(res.is_err(), "{res:?}");
    assert_eq!(commits(&dest), 1);
    let deleted = src.get_calls().into_iter().any(|c| {
        matches!(
            c,
            CallLog::DeleteItems(_) | CallLog::DeleteItemsPermanently(_)
        )
    });
    assert!(!deleted, "the source was deleted although commit failed");
}

fn run_timestamps(fs: &Arc<MockFileSystem>) -> (Result<(), AppError>, usize, bool) {
    let cancel = AtomicBool::new(false);
    let ui = crate::domain::job_ui::NoopJobUiDelegate;
    let progress = |_: ProgressInfo| {};
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let ts = crate::domain::file_system::FileTimestamps {
        modified: Some(std::time::UNIX_EPOCH),
        ..Default::default()
    };
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let result = UpdateTimestampsJob {
        entries: ["C:\\t\\a.txt", "C:\\t\\b.txt"]
            .iter()
            .map(|p| (PathBuf::from(p), ts))
            .collect(),
        names: Vec::new(),
        fs: fs_dyn,
        hwnd: None,
    }
    .execute(&ctx);
    let undo = ctx.transfer_undo.borrow();
    let applied = undo.as_ref().map_or(0, |u| u.items.len());
    let clean = undo.as_ref().is_some_and(|u| u.clean);
    (result, applied, clean)
}

/// 2 items give begin=1, commit=1. If commit fails, not a single item treated as successful remains.
#[test]
fn update_timestamps_job_commits_once_and_reports_all_as_failed_on_commit_error() {
    let ok = Arc::new(MockFileSystem::new(vec![]));
    let (result, applied, clean) = run_timestamps(&ok);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!((applied, clean), (2, true));
    assert_eq!((begins(&ok), commits(&ok)), (1, 1));

    let bad = Arc::new(MockFileSystem::new(vec![]));
    *bad.commit_batch_fail.lock().unwrap() = true;
    let (result, applied, clean) = run_timestamps(&bad);
    match result {
        Err(AppError::TimestampsNotChanged { names, .. }) => {
            assert!(
                names.contains("a.txt") && names.contains("b.txt"),
                "{names}"
            );
        }
        other => panic!("expected TimestampsNotChanged: {other:?}"),
    }
    assert_eq!(
        applied, 0,
        "remained as applied although it was not committed"
    );
    assert!(!clean);
    assert_eq!((begins(&bad), commits(&bad)), (1, 1));
}
