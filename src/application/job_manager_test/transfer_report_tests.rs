//! Items that were not carried reach the completion notification (#1904).
//!
//! What the Issue wants to protect is "unattended mode does not stop for confirmation, in exchange
//! the items can be reviewed together afterwards". Whether that holds cannot be measured by a
//! **variable inside the job** — the UI can show the listing only once it is carried in the
//! notification, so both the `JobContext` output container and `notify_complete` are checked.

use super::super::{
    CopyJob, FileJob, JobContext, JobManager, MoveJob, TransferBehavior, TransferSource,
};
use crate::domain::file_system::{FileSystem, ProgressInfo, UnfinishedKind};
use crate::domain::job_ui::{OverwriteChoice, UnattendedPolicy};
use crate::tests::mocks::{FixedChoiceDelegate, MockFileSystem};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

fn srcs(items: Vec<(PathBuf, String, Arc<dyn FileSystem>)>) -> Vec<TransferSource> {
    items
        .into_iter()
        .map(|(path, name, fs)| TransferSource {
            dest_name: None,
            descend: None,
            subtree: None,
            path,
            name,
            fs,
            rel_dir: Vec::new(),
        })
        .collect()
}

/// Runs one job and returns `(whether it succeeded, the listing)`.
fn run(job: Box<dyn FileJob>, choice: OverwriteChoice) -> (bool, Vec<(PathBuf, UnfinishedKind)>) {
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(choice);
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
    let report = ctx
        .transfer_report
        .borrow()
        .clone()
        .expect("the transfer job always writes the listing container (`Some` even if empty)");
    let items = report
        .unfinished
        .into_iter()
        .map(|u| (u.src, u.kind))
        .collect();
    (res.is_ok(), items)
}

/// Sets up a state with 2 items at the source and only one of them already at the destination (=
/// only that one conflicts).
fn conflicting_pair() -> (Arc<dyn FileSystem>, Arc<dyn FileSystem>, PathBuf, PathBuf) {
    let dest_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\dest\\dup.txt"]));

    let src_inner = MockFileSystem::new(vec![]);
    let dup = PathBuf::from("C:\\src\\dup.txt");
    let fresh = PathBuf::from("C:\\src\\fresh.txt");
    src_inner.set_read_data(dup.clone(), b"dup".to_vec());
    src_inner.set_read_data(fresh.clone(), b"fresh".to_vec());
    let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);
    (src_fs, dest_fs, dup, fresh)
}

fn copy_job(
    src_fs: &Arc<dyn FileSystem>,
    dest_fs: Arc<dyn FileSystem>,
    dup: PathBuf,
    fresh: PathBuf,
) -> CopyJob {
    CopyJob {
        probe_sources: Vec::new(),
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(vec![
            (dup, "dup.txt".into(), src_fs.clone()),
            (fresh, "fresh.txt".into(), src_fs.clone()),
        ]),
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
        verify: false,
    }
}

/// **Skipped items appear in the listing.** If this is empty, the promise that "they can be reviewed
/// together" is broken in the most likely scenario (skipping on a conflict).
#[test]
fn a_skipped_item_reaches_the_report() {
    let (src_fs, dest_fs, dup, fresh) = conflicting_pair();
    let job = copy_job(&src_fs, dest_fs, dup.clone(), fresh);
    let (ok, items) = run(Box::new(job), OverwriteChoice::Skip);
    assert!(ok, "a skip is not a failure");
    assert_eq!(
        items,
        vec![(dup, UnfinishedKind::Skipped)],
        "only the skipped items must appear"
    );
}

/// **Items that were carried do not appear.** If everything were listed, the listing would become a
/// transfer log and the meaning of the listing as "what was not carried" would vanish.
#[test]
fn a_transferred_item_is_absent_from_the_report() {
    let (src_fs, dest_fs, dup, fresh) = conflicting_pair();
    let job = copy_job(&src_fs, dest_fs, dup, fresh.clone());
    let (_, items) = run(Box::new(job), OverwriteChoice::Skip);
    assert!(
        !items.iter().any(|(src, _)| src == &fresh),
        "carried items are mixed into the listing: {items:?}"
    );
}

/// **The listing container is produced even for a transfer that overwrote.** The Undo record
/// (`transfer_undo`) is dropped as irreversible if there is even one overwrite, so if the listing
/// piggybacked on it, the listing would be dragged down too. The presence of the container is
/// measured by the `expect` in `run`.
#[test]
fn overwriting_does_not_suppress_the_report() {
    let (src_fs, dest_fs, dup, fresh) = conflicting_pair();
    let job = copy_job(&src_fs, dest_fs, dup, fresh);
    let (ok, items) = run(Box::new(job), OverwriteChoice::Overwrite);
    assert!(ok);
    assert!(
        items.is_empty(),
        "if everything was carried the listing is empty: {items:?}"
    );
}

/// It appears the same way for a move. **Wiring only the copy and forgetting the move** is the most
/// common omission in additions of this kind, and since a move involves "did the source remain or
/// was it deleted", the listing is all the more necessary.
#[test]
fn a_move_reports_its_skipped_items_too() {
    let (src_fs, dest_fs, dup, fresh) = conflicting_pair();
    let job = MoveJob {
        probe_sources: Vec::new(),
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(vec![
            (dup.clone(), "dup.txt".into(), src_fs.clone()),
            (fresh, "fresh.txt".into(), src_fs.clone()),
        ]),
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
    };
    let (ok, items) = run(Box::new(job), OverwriteChoice::Skip);
    assert!(ok);
    assert_eq!(items, vec![(dup, UnfinishedKind::Skipped)]);
}

/// #3403: the copy and the move hand the items that did not arrive to tag following
/// (`TransferUndoInfo::unarrived`), each with its source file system. Without them, the tags of a
/// file skipped inside a merged folder follow the folder onto the unrelated file at the
/// destination. Fails when: either job stops calling `note_unarrived` before `finish`.
#[test]
fn both_jobs_hand_the_skipped_items_to_tag_following() {
    let move_job =
        |src_fs: &Arc<dyn FileSystem>, dest_fs, dup: PathBuf, fresh| -> Box<dyn FileJob> {
            Box::new(MoveJob {
                probe_sources: Vec::new(),
                verify: false,
                acl: Default::default(),
                preserve_dir_timestamps: false,
                unattended: None,
                timestamp_tolerance: Default::default(),
                items: srcs(vec![
                    (dup, "dup.txt".into(), src_fs.clone()),
                    (fresh, "fresh.txt".into(), src_fs.clone()),
                ]),
                dest: PathBuf::from("C:\\dest"),
                dest_fs,
                hwnd: None,
            })
        };
    for is_move in [false, true] {
        let (src_fs, dest_fs, dup, fresh) = conflicting_pair();
        let job: Box<dyn FileJob> = if is_move {
            move_job(&src_fs, dest_fs, dup.clone(), fresh)
        } else {
            Box::new(copy_job(&src_fs, dest_fs, dup.clone(), fresh))
        };
        let progress = |_: ProgressInfo| {};
        let cancel = AtomicBool::new(false);
        let ui = FixedChoiceDelegate(OverwriteChoice::Skip);
        let ctx = JobContext {
            job_id: crate::application::job_manager::JobId::from_raw(0),
            progress: &progress,
            cancellation_token: &cancel,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        job.execute(&ctx).expect("a skip is not a failure");
        let info = ctx.transfer_undo.borrow().clone().expect("the results");
        let unarrived: Vec<&PathBuf> = info.unarrived.iter().map(|u| &u.path).collect();
        assert_eq!(unarrived, vec![&dup], "is_move={is_move}");
        assert!(
            crate::domain::file_system::is_same_filesystem(
                info.unarrived[0].fs.0.as_ref(),
                src_fs.as_ref()
            ),
            "is_move={is_move}"
        );
    }
}

/// It is carried all the way to the completion notification. **Being written to `JobContext` is no
/// proof that it arrived** — this checks as far as `run_job` taking it out and carrying it in the
/// notification (being there ≠ arriving).
///
/// The policy is given by unattended mode (the answer is decided without showing a confirmation
/// dialog). This is **the very route this Issue supports**: in exchange for not stopping for
/// confirmation, the items that were left out must be reviewable afterwards.
fn reports_for(
    policy: UnattendedPolicy,
) -> Vec<Option<crate::application::job_manager::TransferReport>> {
    let (src_fs, dest_fs, dup, fresh) = conflicting_pair();
    let notifier = Arc::new(crate::tests::mocks::CapturingFileOperationNotifier::new());
    let manager = JobManager::new(notifier.clone());
    manager.request_copy_items(
        srcs(vec![
            (dup, "dup.txt".into(), src_fs.clone()),
            (fresh, "fresh.txt".into(), src_fs.clone()),
        ]),
        PathBuf::from("C:\\dest"),
        dest_fs,
        None,
        TransferBehavior {
            unattended: Some(policy),
            ..Default::default()
        },
    );
    notifier.wait_for_completion_count(1);
    let reports = notifier.transfer_reports.lock().unwrap();
    reports.clone()
}

/// **A transfer that has something to report is carried in the notification.** If this does not
/// arrive, the listing the job collected is discarded without appearing anywhere.
#[test]
fn a_non_empty_report_reaches_the_notifier() {
    let reports = reports_for(UnattendedPolicy::Skip);
    assert_eq!(reports.len(), 1);
    let report = reports[0]
        .as_ref()
        .expect("a transfer that had skips must carry the listing in the notification");
    assert_eq!(
        report
            .unfinished
            .iter()
            .map(|u| u.src.clone())
            .collect::<Vec<_>>(),
        vec![PathBuf::from("C:\\src\\dup.txt")]
    );
}

/// **An empty listing is not carried in the completion notification.** So that the receiver can
/// simply write "show the listing if `Some`", a transfer with nothing to report arrives as `None` —
/// if this were `Some(empty)`, **an empty dialog would appear on every ordinary copy that has not a
/// single conflict**.
#[test]
fn an_empty_report_is_not_delivered_to_the_notifier() {
    let reports = reports_for(UnattendedPolicy::Overwrite);
    assert_eq!(reports.len(), 1);
    assert!(
        reports[0].is_none(),
        "a transfer with no uncarried items must not carry a listing in the notification"
    );
}

/// A job that goes through post-copy verification (#1387). Carries the source `C:\src\a.txt`
/// ("abcd") to `C:\dest`. `on_disk` is the contents returned when the destination is read back (the
/// mock's writes are not reflected in the read side, so "the bytes that reached storage" are decided
/// here).
fn verify_job(verify: bool, on_disk: &[u8]) -> (CopyJob, Arc<MockFileSystem>) {
    let src_inner = MockFileSystem::new(vec![]);
    src_inner.set_read_data(PathBuf::from("C:\\src\\a.txt"), b"abcd".to_vec());
    let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);
    let dest = Arc::new(MockFileSystem::new(vec![]));
    dest.set_read_data(PathBuf::from("C:\\dest\\a.txt"), on_disk.to_vec());
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let job = CopyJob {
        probe_sources: Vec::new(),
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(vec![(
            PathBuf::from("C:\\src\\a.txt"),
            "a.txt".into(),
            src_fs,
        )]),
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
        verify,
    };
    (job, dest)
}

/// In a copy with verification, if the destination's contents differ, that item appears in the
/// listing as a "mismatch" (#1387). The job itself succeeds — the item was carried. The outcome is
/// told by the listing.
#[test]
fn copy_job_with_verify_reports_a_mismatch() {
    let (job, _) = verify_job(true, b"abce");
    let (ok, items) = run(Box::new(job), OverwriteChoice::Skip);
    assert!(ok);
    assert_eq!(
        items,
        vec![(
            PathBuf::from("C:\\src\\a.txt"),
            UnfinishedKind::VerifyMismatch
        )]
    );
}

/// If it matches, the listing is empty.
#[test]
fn copy_job_with_verify_and_matching_bytes_reports_nothing() {
    let (job, _) = verify_job(true, b"abcd");
    let (ok, items) = run(Box::new(job), OverwriteChoice::Skip);
    assert!(ok);
    assert!(items.is_empty(), "{items:?}");
}

/// By default (no verification), the destination is not read back. Even if the contents differ, it
/// does not appear in the listing.
#[test]
fn copy_job_without_verify_reads_nothing_back() {
    let (job, dest) = verify_job(false, b"abce");
    let (ok, items) = run(Box::new(job), OverwriteChoice::Skip);
    assert!(ok);
    assert!(items.is_empty(), "{items:?}");
    assert!(
        !dest
            .get_calls()
            .iter()
            .any(|c| matches!(c, crate::tests::mocks::CallLog::OpenRead(_))),
        "the destination was read although verification is off"
    );
}
