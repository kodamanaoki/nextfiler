//! The progress shown while a job asks which tagged files are gone (#3484).

use super::super::probe_progress::{Question, watched, watched_after};
use super::super::{
    BatchRenameJob, CopyJob, DuplicateItem, DuplicateJob, FileJob, JobContext, JobId, MoveJob,
    RenameJob, SourceProbe,
};
use crate::application::batch_rename::{EntryStatus, RenamePlan, RenamePlanEntry};
use crate::domain::error::AppError;
use crate::domain::file_system::{
    ByteProgressScope, FileSystem, ProgressInfo, RenameIntent, TransferSource,
};
use crate::domain::fs_boundary_path::renamed_path;
use crate::domain::virtual_path::VirtualPath;
use crate::tests::mocks::MockFileSystem;
use crate::tests::mocks::file_system_mock::CallLog;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const KINDS: [&str; 5] = ["copy", "move", "duplicate", "rename", "batch rename"];

/// A job of `kind` on `C:\d\F` with one tagged file below it, which is gone.
fn job_of(kind: &str, fs: &Arc<dyn FileSystem>) -> Box<dyn FileJob> {
    let folder = PathBuf::from(r"C:\d\F");
    let probe_sources = vec![SourceProbe {
        item: folder.clone(),
        path: folder.join("gone.txt"),
    }];
    let (fs, hwnd) = (fs.clone(), None);
    let items = vec![TransferSource {
        dest_name: None,
        descend: None,
        subtree: None,
        name: "F".into(),
        path: folder.clone(),
        fs: fs.clone(),
        // Its folder is created before the transfer, so carrying on after a cancellation shows.
        rel_dir: vec!["sub".into()],
    }];
    let dest = PathBuf::from(r"C:\dest");
    match kind {
        "copy" => Box::new(CopyJob {
            items,
            probe_sources,
            dest,
            dest_fs: fs,
            hwnd,
            acl: Default::default(),
            preserve_dir_timestamps: false,
            unattended: None,
            timestamp_tolerance: Default::default(),
            verify: false,
        }),
        "move" => Box::new(MoveJob {
            items,
            probe_sources,
            dest,
            dest_fs: fs,
            hwnd,
            acl: Default::default(),
            preserve_dir_timestamps: false,
            unattended: None,
            timestamp_tolerance: Default::default(),
            verify: false,
        }),
        "duplicate" => Box::new(DuplicateJob {
            items: vec![DuplicateItem {
                source: folder,
                display_name: "F".into(),
                new_name: "F~1".into(),
                dest_dir: VirtualPath::from_string(r"C:\d"),
            }],
            fs,
            hwnd,
            acl: Default::default(),
            probe_sources,
        }),
        "rename" => Box::new(RenameJob {
            target: folder,
            new_name: "G".into(),
            probe_sources,
            intent: RenameIntent::NewName,
            fs,
            hwnd,
        }),
        _ => Box::new(BatchRenameJob {
            plan: RenamePlan {
                entries: vec![RenamePlanEntry {
                    new_path: renamed_path(&folder, "G"),
                    old_path: folder,
                    old_name: "F".into(),
                    new_name: "G".into(),
                    status: EntryStatus::Ok,
                }],
            },
            probe_sources,
            intent: RenameIntent::NewName,
            fs,
            hwnd,
        }),
    }
}

/// What [`run`] saw of a job.
struct Seen {
    result: Result<(), AppError>,
    /// Its reports.
    reports: Vec<ProgressInfo>,
    /// Its calls to the file system.
    calls: Vec<CallLog>,
    /// The items it recorded for the Undo.
    items: usize,
}

/// Runs a job of `kind` where each question takes `delay`. With `cancel_at`, it is canceled at the first
/// report of that question (1 = before it starts, 2 = after it is done).
fn run(kind: &str, delay: Duration, cancel_at: Option<usize>) -> Seen {
    let mock = MockFileSystem::new(vec![r"C:\d\F", r"C:\dest"])
        .capture_transfer_dests()
        .slow_presence(delay);
    let mock = Arc::new(mock);
    let fs: Arc<dyn FileSystem> = mock.clone();
    let canceled = AtomicBool::new(false);
    let seen = Mutex::new(Vec::new());
    let progress = |info: ProgressInfo| {
        let mut seen = seen.lock().unwrap();
        if info.byte_scope == ByteProgressScope::CheckingTags
            && cancel_at == Some(questions(&seen) + 1)
        {
            canceled.store(true, Ordering::SeqCst);
        }
        seen.push(info);
    };
    let ctx = JobContext {
        job_id: JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &canceled,
        ui: &crate::domain::job_ui::NoopJobUiDelegate,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let result = job_of(kind, &fs).execute(&ctx);
    let items = ctx.transfer_undo.take().map_or(0, |info| info.items.len());
    drop(ctx);
    Seen {
        result,
        reports: seen.into_inner().unwrap(),
        calls: mock.get_calls(),
        items,
    }
}

/// Runs `check` for every kind of job at the same time, since each waits for a slow answer.
fn for_every_kind(check: impl Fn(&str) + Sync) {
    let check = &check;
    std::thread::scope(|scope| {
        for kind in KINDS {
            scope.spawn(move || check(kind));
        }
    });
}

/// How many times the question was reported and then ended by a report of another kind.
fn questions(seen: &[ProgressInfo]) -> usize {
    seen.windows(2)
        .filter(|pair| {
            pair[0].byte_scope == ByteProgressScope::CheckingTags
                && pair[1].byte_scope == ByteProgressScope::Item
        })
        .count()
}

/// A single answer that takes longer than the threshold is reported, before the job starts and again
/// after it is done. Fails when: a kind of job does not report one of its two questions, reports only
/// between answers, or leaves the text of the question standing.
#[test]
fn every_job_reports_a_slow_question_about_tagged_files() {
    for_every_kind(|kind| {
        let seen = run(kind, Duration::from_millis(1500), None);
        seen.result.unwrap_or_else(|e| panic!("{kind}: {e:?}"));
        let reports = seen.reports;
        assert_eq!(questions(&reports), 2, "{kind}: {reports:?}");
        let first = &reports[0];
        assert_eq!(first.byte_scope, ByteProgressScope::CheckingTags, "{kind}");
        assert_eq!((first.processed_items, first.total_items), (0, 1), "{kind}");
        // The bar is full after the work, and stays so.
        let last = reports.last().unwrap();
        assert_eq!((last.processed_items, last.total_items), (1, 1), "{kind}");
    });
}

/// Canceled at the first report, a job carries and renames nothing, and reports no more while it waits
/// for the answer. Fails when: a job goes on after the question without looking at the cancellation, or
/// a report would replace the "Canceling..." of the dialog.
#[test]
fn a_job_canceled_during_a_slow_question_changes_nothing() {
    for_every_kind(|kind| {
        let seen = run(kind, Duration::from_millis(1500), Some(1));
        assert!(
            matches!(seen.result, Err(AppError::OperationCancelled)),
            "{kind}: {:?}",
            seen.result
        );
        assert_eq!(seen.reports.len(), 1, "{kind}: {:?}", seen.reports);
        assert!(
            seen.calls
                .iter()
                .all(|call| matches!(call, CallLog::Exists(_))),
            "{kind}: {:?}",
            seen.calls
        );
    });
}

/// Canceled at the second question, the work is done and stays: the job succeeds, and its results are
/// recorded for the Undo. Fails when: a job takes that cancellation for its own.
#[test]
fn a_job_canceled_during_the_second_question_keeps_what_it_did() {
    for_every_kind(|kind| {
        let seen = run(kind, Duration::from_millis(1500), Some(2));
        seen.result.unwrap_or_else(|e| panic!("{kind}: {e:?}"));
        assert_eq!(questions(&seen.reports), 1, "{kind}: {:?}", seen.reports);
        assert_eq!(
            seen.reports.last().unwrap().byte_scope,
            ByteProgressScope::CheckingTags,
            "{kind}"
        );
        assert!(
            seen.calls
                .iter()
                .any(|call| !matches!(call, CallLog::Exists(_))),
            "{kind}: nothing was done"
        );
        // A single rename does not invent the destination (#2353).
        assert_eq!(seen.items, usize::from(kind != "rename"), "{kind}");
    });
}

fn question<'a>(total: usize, progress: &'a (dyn Fn(ProgressInfo) + Send + Sync)) -> Question<'a> {
    static FREE: AtomicBool = AtomicBool::new(false);
    Question {
        total,
        after: false,
        cancel: &FREE,
        progress,
    }
}

/// A question that is over before the threshold reports nothing. Fails when: the threshold is not
/// waited for, or the end is reported although nothing was shown.
#[test]
fn a_quick_question_reports_nothing() {
    let reports = Mutex::new(0);
    let progress = |_: ProgressInfo| *reports.lock().unwrap() += 1;
    let hour = Duration::from_secs(3600);
    let answer = watched_after(hour, question(3, &progress), |_| {
        // Long enough for a report that does not wait for the threshold.
        std::thread::sleep(Duration::from_millis(100));
        7
    });
    assert_eq!(answer, 7);
    assert_eq!(
        watched_after(Duration::ZERO, question(0, &progress), |_| 7),
        7
    );
    assert_eq!(*reports.lock().unwrap(), 0);
}

/// The reports carry the number of the answers so far. Fails when: the answers are not counted, or the
/// last report is not the one that ends the question.
#[test]
fn a_slow_question_reports_the_number_of_answers() {
    let (sent, received) = std::sync::mpsc::channel();
    let progress = move |info: ProgressInfo| {
        let _ = sent.send((info.byte_scope, info.processed_items, info.total_items));
    };
    let next = || {
        received
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .unwrap()
    };
    watched_after(Duration::ZERO, question(5, &progress), |answered| {
        answered(2);
        answered(1);
        // The first report can be from before the answers.
        let counted = (0..20).any(|_| next() == (ByteProgressScope::CheckingTags, 3, 5));
        assert!(counted, "no report has the three answers");
    });
    let last = received.try_iter().last();
    assert_eq!(last, Some((ByteProgressScope::Item, 0, 5)));
}

/// A panic in the question reaches the caller, which turns it into a failed job. Fails when: the
/// watching thread is not ended by it and the job hangs.
#[test]
fn a_panic_in_the_question_ends_the_watching_thread() {
    let caught =
        std::panic::catch_unwind(|| watched(question(1, &|_| {}), |_| panic!("in the question")));
    assert!(caught.is_err());
}
