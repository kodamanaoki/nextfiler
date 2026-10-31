//! The Undo job for link creation (`UndoLinksJob`, #2369).
//!
//! Checks, through the submission entry (`request_undo_create_links`), that for each result of
//! matching the noted identity (`LinkIdentity`) against the current item, it is decided whether to
//! send to the Recycle Bin, whether to put into `links.settled`, and which error to return.

use super::super::*;
use crate::domain::link::LinkIdentity;
use crate::tests::mocks::GetItemStep::{Created, Fail, NotFound};
use crate::tests::mocks::{
    CallLog, CapturingFileOperationNotifier, FixedChoiceDelegate, MockFileSystem,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

fn at(s: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(s)
}

/// The noted identity taken from an item whose creation time is `secs` seconds.
fn identity(secs: u64) -> LinkIdentity {
    let probe = MockFileSystem::new(vec![]);
    probe.script_get_item(PathBuf::from("C:\\probe"), vec![Created(at(secs))]);
    LinkIdentity::of(&probe.get_item(&PathBuf::from("C:\\probe")).unwrap())
        .expect("the identity can be noted from an item that has a timestamp")
}

fn path(name: &str) -> PathBuf {
    PathBuf::from(format!("C:\\dst\\{name}"))
}

struct Run {
    /// The completion notification (`Ok`, or the error message).
    result: Result<(), String>,
    info: TransferUndoInfo,
    deleted_calls: Vec<Vec<PathBuf>>,
}

fn run(fs: &Arc<MockFileSystem>, items: Vec<(PathBuf, Option<LinkIdentity>)>) -> Run {
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let ui: Arc<dyn crate::domain::job_ui::JobUiDelegate> = Arc::new(FixedChoiceDelegate(
        crate::domain::job_ui::OverwriteChoice::Overwrite,
    ));
    let mgr = JobManager::new_with_ui_delegate(
        notifier.clone(),
        ui,
        Arc::new(NoopListDirectoryNotifier),
        Arc::new(NoopTreeExpansionNotifier),
        Arc::new(NoopRoleResolvedNotifier),
        Arc::new(NoopSortDoneNotifier),
        Arc::new(NoopPreviewReadyNotifier),
        Arc::new(NoopShortcutResolvedNotifier),
        Arc::new(NoopDuplicateNameResolvedNotifier),
        Arc::new(NoopFolderSizeNotifier),
        Arc::new(crate::application::archive_password::ArchivePassword::new()),
    );
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_undo_create_links(items, dest_fs, None)
        .expect("it is submitted if there are items");
    notifier.wait_for_completion(file_op::DELETE_ITEMS);
    let result = notifier
        .completions
        .lock()
        .unwrap()
        .last()
        .expect("completion notification")
        .1
        .clone();
    let info = notifier
        .transfer_undos
        .lock()
        .unwrap()
        .last()
        .cloned()
        .flatten()
        .expect("the results are carried regardless of success or failure");
    let deleted_calls = fs
        .get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::DeleteItems(p) => Some(p),
            _ => None,
        })
        .collect();
    Run {
        result,
        info,
        deleted_calls,
    }
}

/// If the item is the same as the noted identity, it is sent to the Recycle Bin and treated as
/// settled. Fails on regressions where the matching always yields "mismatch", where it finishes
/// without sending, or where it fails to put it into settled.
#[test]
fn same_identity_after_recovery_is_trashed() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.script_get_item(path("a.txt"), vec![Created(at(2))]);
    let r = run(&fs, vec![(path("a.txt"), Some(identity(2)))]);
    assert_eq!(r.result, Ok(()));
    assert_eq!(r.deleted_calls, vec![vec![path("a.txt")]]);
    assert_eq!(r.info.links.settled, vec![path("a.txt")]);
    assert_eq!(r.info.deleted_paths, vec![path("a.txt")]);
}

/// If it has been swapped for a different item, it is not deleted (someone else's item is not
/// deleted). It is treated as settled, and the error carries the name in `replaced`. Fails on a
/// regression that skips the matching and deletes.
#[test]
fn replaced_item_is_not_deleted() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.script_get_item(path("a.txt"), vec![Created(at(3))]);
    let r = run(&fs, vec![(path("a.txt"), Some(identity(2)))]);
    assert!(r.deleted_calls.is_empty(), "{:?}", r.deleted_calls);
    assert_eq!(r.info.links.settled, vec![path("a.txt")]);
    let message = r.result.expect_err("must end with Err");
    assert!(
        message.contains("replaced by another item: a.txt") && !message.contains("checked"),
        "{message}"
    );
}

/// If the query fails, it is not deleted and is not put into settled either (it is left on the Undo
/// side so that Undo can be done again once the connection returns). The error carries the name in
/// `held`. Fails on a regression that settles an indeterminate result by treating it as "absent".
#[test]
fn unknown_is_held() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.script_get_item(path("a.txt"), vec![Fail("network".into())]);
    let r = run(&fs, vec![(path("a.txt"), Some(identity(2)))]);
    assert!(r.deleted_calls.is_empty(), "{:?}", r.deleted_calls);
    assert!(r.info.links.settled.is_empty());
    let message = r.result.expect_err("must end with Err");
    assert!(
        message.contains("could not be checked: a.txt") && !message.contains("replaced"),
        "{message}"
    );
}

/// If it is certainly absent, it is treated as settled without calling deletion (and it is not an
/// error either). Fails on a regression that passes a nonexistent item to deletion and makes it
/// fail, or one that fails to put it into settled.
#[test]
fn absent_is_settled_without_delete() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.script_get_item(path("a.txt"), vec![NotFound]);
    let r = run(&fs, vec![(path("a.txt"), Some(identity(2)))]);
    assert_eq!(r.result, Ok(()));
    assert!(r.deleted_calls.is_empty(), "{:?}", r.deleted_calls);
    assert_eq!(r.info.links.settled, vec![path("a.txt")]);
}

/// An item with no noted identity is deleted as before without matching — whatever the current item
/// is, and even if the query fails. Fails on a regression that makes it impossible to Undo an
/// ordinarily created link whose identity could not be noted.
#[test]
fn no_identity_is_deleted_as_before() {
    for step in [Created(at(9)), Fail("network".into())] {
        let fs = Arc::new(MockFileSystem::new(vec![]));
        fs.script_get_item(path("a.txt"), vec![step]);
        let r = run(&fs, vec![(path("a.txt"), None)]);
        assert_eq!(r.result, Ok(()));
        assert_eq!(r.deleted_calls, vec![vec![path("a.txt")]]);
        assert_eq!(r.info.links.settled, vec![path("a.txt")]);
    }
}

/// Even with no noted identity, if it is certainly absent it is treated as settled without calling
/// deletion (self-review M1). Since the existence check before submission was removed, passing a
/// nonexistent item to deletion would end in failure without settling, and the record would keep
/// failing at the head of undo (the jam of #561); fails on that regression.
#[test]
fn absent_without_identity_is_settled_without_delete() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.script_get_item(path("a.txt"), vec![NotFound]);
    let r = run(&fs, vec![(path("a.txt"), None)]);
    assert_eq!(r.result, Ok(()));
    assert!(r.deleted_calls.is_empty(), "{:?}", r.deleted_calls);
    assert_eq!(r.info.links.settled, vec![path("a.txt")]);
}

/// If the deletion itself fails, that failure is returned, and items that were not deleted are not
/// put into settled (they are kept in the record and matched again at the next Undo). Held items do
/// not go into settled either. Fails on regressions that treat a failed deletion as settled, or that
/// mask a deletion failure with the swapped / held message.
#[test]
fn a_failed_delete_is_reported_and_not_settled() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
    fs.set_error(path("a.txt"), "in use".to_string());
    fs.script_get_item(path("a.txt"), vec![Created(at(2))]);
    fs.script_get_item(path("b.txt"), vec![Fail("network".into())]);
    let r = run(
        &fs,
        vec![
            (path("a.txt"), Some(identity(2))),
            (path("b.txt"), Some(identity(2))),
        ],
    );
    let message = r.result.expect_err("must end with Err");
    assert!(message.contains("in use"), "{message}");
    assert!(
        r.info.links.settled.is_empty(),
        "{:?}",
        r.info.links.settled
    );
}

/// A mix of 1 match and 1 indeterminate: only the matching one is sent, settled has only the
/// matching one, and the error is held. Fails on regressions where one indeterminate item stops
/// everything or where everything is sent.
#[test]
fn a_mix_deletes_only_the_confirmed_one() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.script_get_item(path("a.txt"), vec![Created(at(2))]);
    fs.script_get_item(path("b.txt"), vec![Fail("network".into())]);
    let r = run(
        &fs,
        vec![
            (path("a.txt"), Some(identity(2))),
            (path("b.txt"), Some(identity(2))),
        ],
    );
    assert_eq!(r.deleted_calls, vec![vec![path("a.txt")]]);
    assert_eq!(r.info.links.settled, vec![path("a.txt")]);
    let message = r.result.expect_err("must end with Err");
    assert!(message.contains("could not be checked: b.txt"), "{message}");
}
