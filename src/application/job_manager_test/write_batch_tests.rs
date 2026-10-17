//! 書き込みバッチ（#1477）——宛先 FS へ「一連の書き込みの前後」を知らせる口の呼び出し側。
//!
//! 全体を書き直す形式（書庫）は、begin から commit の間の書き込みを仮置きして commit で 1 回に
//! 確定する。ここで守るのは、ジョブ側が「1 ジョブにつき begin 1 回・commit 1 回（どの終わり方でも）」
//! を守ることと、commit の失敗を「宛先には 1 件も着地していない」として扱うこと。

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

/// 3 項目のコピーで begin=1, commit=1。項目ごとに確定していたら落ちる。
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

/// キャンセルで止めても commit する（書き終えた分を確定する）。
#[test]
fn commit_is_called_even_when_the_copy_is_cancelled() {
    let (src, dest) = (source(), dest());
    let cancel = AtomicBool::new(true);
    let (_, _, result) = copy(&src, &dest, Some(&cancel), None);
    assert!(matches!(result, Err(AppError::OperationCancelled)));
    assert_eq!(begins(&dest), 1);
    assert_eq!(commits(&dest), 1);
}

/// begin が失敗したら何も書かず、commit も呼ばない。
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

/// commit が失敗したら、成功扱いだった項目は全部 `Failed { wrote: false }` へ戻り、一覧に
/// 失敗が項目数ぶん載り、戻り値は commit のエラー。検証の控えも空になる。
#[test]
fn a_failed_commit_demotes_copied_items_to_failed() {
    let (src, dest) = (source(), dest());
    *dest.commit_batch_fail.lock().unwrap() = true;
    let verify = std::cell::RefCell::new(Vec::new());
    let (outcomes, unfinished, result) = copy(&src, &dest, None, Some(&verify));
    match &result {
        Err(AppError::Unknown(m)) => assert_eq!(*m, "Mock commit_write_batch failure".into()),
        other => panic!("commit のエラーを期待: {other:?}"),
    }
    assert_eq!(outcomes.len(), 3);
    for o in &outcomes {
        assert_eq!(o.kind, ItemOutcomeKind::Failed { wrote: false });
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

/// Move で commit が失敗したら、出所は 1 件も消さない。
#[test]
fn move_keeps_sources_when_the_commit_fails() {
    let (src, dest) = (source(), dest());
    *dest.commit_batch_fail.lock().unwrap() = true;
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let job = MoveJob {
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
    assert!(!deleted, "commit が失敗したのに出所を消した");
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

/// 2 項目で begin=1, commit=1。commit が失敗したら成功扱いの項目は 1 件も残らない。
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
        other => panic!("TimestampsNotChanged を期待: {other:?}"),
    }
    assert_eq!(applied, 0, "確定していないのに適用済みとして残った");
    assert!(!clean);
    assert_eq!((begins(&bad), commits(&bad)), (1, 1));
}
