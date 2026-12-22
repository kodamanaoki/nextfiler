use super::super::*;
use crate::domain::archive_format::{ArchiveFormat, CompressOptions, CompressionLevel};
use crate::tests::mocks::{CallLog, CapturingFileOperationNotifier, MockFileSystem};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// A sequence of transfer items that are all on the same FS (a thin wrapper that can take an
/// `Arc<MockFileSystem>` as is).
fn local_sources<F: FileSystem + 'static>(paths: Vec<PathBuf>, fs: &Arc<F>) -> Vec<TransferSource> {
    let fs: Arc<dyn FileSystem> = fs.clone();
    TransferSource::all_from(paths, Vec::new(), &fs)
}

#[test]
fn test_request_create_dir() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let target_path = PathBuf::from("C:\\test\\new_dir");
    service.request_create_dir(
        PathBuf::from("C:\\test"),
        "new_dir".to_string(),
        fs.clone(),
        None,
    );

    notifier.wait_for_completion(file_op::CREATE_DIR);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::CreateDir(p, n) => {
            // The parent and the name arrive **still separate** (#1855). If they were concatenated
            // and passed, then on flat-id kinds the parent id would be broken by a separator inside
            // the name.
            assert_eq!(
                (p.as_path(), n.as_str()),
                (Path::new("C:\\test"), "new_dir")
            );
            assert_eq!(&p.join(n), &target_path);
        }
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::CREATE_DIR
    );
    assert!(completions[0].1.is_ok());
}

/// A create job puts **the location that was actually created** in the completion notification
/// (#1412).
///
/// [`WritableFileSystem::create_dir`](crate::domain::file_system::WritableFileSystem::create_dir)
/// return value does not necessarily match the input — for the local FS it is the path after
/// normalization (drive-relative `X:new` → `X:\new`, #958), and for an id-based cloud it is a
/// newly assigned id. The side that puts children into it (the route that moves the selected items
/// after the creation) uses this value as the parent, so if it is not carried, it can only fall
/// back to the synthesized `{parent}/{name}`. This is pinned in the case where **the FS returns a
/// value different from the input**.
#[test]
fn create_dir_reports_the_path_the_filesystem_actually_created() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    // Given a drive-relative path, `LocalFileSystem` normalizes it to an absolute path and returns
    // that (#958). The mock returns the path it was given as is, so here only "the same as the
    // input" can be confirmed — what matters is **that the created item is carried in the
    // notification** itself.
    let target_path = PathBuf::from("C:\\test\\new_dir");
    service.request_create_dir(
        PathBuf::from("C:\\test"),
        "new_dir".to_string(),
        fs.clone(),
        None,
    );
    notifier.wait_for_completion(file_op::CREATE_DIR);

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .first()
        .and_then(|u| u.as_ref())
        .expect("the created item is not carried in the completion notification");
    assert_eq!(
        info.items,
        vec![(PathBuf::from("C:\\test"), target_path)],
        "carried as exactly one pair `(parent, actual path of the created item)`"
    );
    assert!(!info.changed_any, "a creation does not involve a deletion");
}

/// "Restore all" **puts the results in the completion notification** (#1784).
///
/// This route has no pending context, so whether to push onto the history is decided by the
/// completion notification side. `success` therefore cannot stand in for an actual change — this
/// command can run even on an empty Recycle Bin, and `undelete` returns `Ok` even when the
/// conflict dialog is canceled. The case in which **it succeeds but no results are set** is
/// pinned here.
#[test]
fn restore_all_reports_whether_anything_actually_came_back() {
    for restored in [true, false] {
        let shell = MockFileSystem::new(vec![]).shell_actionable();
        let fs = Arc::new(if restored {
            shell
        } else {
            shell.shell_restore_nothing()
        });
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        let service = JobManager::new(notifier.clone());

        service.request_restore_all_items(fs.clone(), None);
        notifier.wait_for_completion(file_op::RESTORE_ITEMS);

        assert!(
            fs.get_calls().contains(&CallLog::RestoreAllItems),
            "restored={restored}: it did not reach the shell"
        );
        let completions = notifier.completions.lock().unwrap();
        assert!(
            completions[0].1.is_ok(),
            "restored={restored}: both runs return success (which is why the results are needed)"
        );
        let undos = notifier.transfer_undos.lock().unwrap();
        let info = undos
            .first()
            .and_then(|u| u.as_ref())
            .expect("restored={restored}: results missing from completion notification");
        assert_eq!(
            info.changed_any, restored,
            "restored={restored}: the actual-change mark disagrees with the results"
        );
        assert!(
            info.items.is_empty(),
            "a restore has no reverse operation (`Opaque`), so it carries no material"
        );
    }
}

/// A failed creation does not carry a created item (#1412). If it did, the following move would
/// be thrown at a place that does not exist.
#[test]
fn a_failed_create_dir_reports_no_created_item() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_should_fail(true);
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_create_dir(
        PathBuf::from("C:\\test"),
        "new_dir".to_string(),
        fs.clone(),
        None,
    );
    notifier.wait_for_completion(file_op::CREATE_DIR);

    let undos = notifier.transfer_undos.lock().unwrap();
    assert!(
        undos.first().map(|u| u.is_none()).unwrap_or(true),
        "a created item is carried even though it failed"
    );
}

#[test]
fn test_request_create_dir_nested() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let target_path = PathBuf::from("C:\\test\\a\\b\\c");
    service.request_create_dir(
        PathBuf::from("C:\\test\\a\\b"),
        "c".to_string(),
        fs.clone(),
        None,
    );

    notifier.wait_for_completion(file_op::CREATE_DIR);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::CreateDir(p, n) => assert_eq!(&p.join(n), &target_path),
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::CREATE_DIR
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_create_file() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let parent_path = PathBuf::from("C:\\test");
    // What is passed is the base name. There is no conflict, so it is used as is (#1079).
    service.request_create_file(
        parent_path.clone(),
        "New File".to_string(),
        fs.clone(),
        None,
    );

    notifier.wait_for_completion(file_op::CREATE_FILE);

    let calls = fs.get_calls();

    // If there is no conflict, it is created under the base name as is.
    let create_call = calls
        .iter()
        .find(|c| matches!(c, CallLog::CreateFile(_, _)));
    assert!(create_call.is_some());

    match create_call.unwrap() {
        CallLog::CreateFile(p, name) => {
            assert_eq!(p, &parent_path);
            assert_eq!(name, "New File");
        }
        _ => panic!("Should not happen"),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::CREATE_FILE
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_delete_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let targets = vec![
        PathBuf::from("C:\\test\\file1.txt"),
        PathBuf::from("C:\\test\\file2.txt"),
    ];
    service.request_delete_items(local_sources(targets.clone(), &fs), None);

    notifier.wait_for_completion(file_op::DELETE_ITEMS);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::DeleteItems(p) => assert_eq!(p, &targets),
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::DELETE_ITEMS
    );
    assert!(completions[0].1.is_ok());
}

/// A permanent deletion (#862) calls `delete_items_permanently`, and the completion notification
/// goes out under the same `DELETE_ITEMS` as a normal deletion (so as not to split the routing of
/// the progress dialog).
#[test]
fn test_request_delete_items_permanently() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let targets = vec![
        PathBuf::from("C:\\test\\file1.txt"),
        PathBuf::from("C:\\test\\file2.txt"),
    ];
    service.request_delete_items_permanently(local_sources(targets.clone(), &fs), None);

    notifier.wait_for_completion(file_op::DELETE_ITEMS);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::DeleteItemsPermanently(p) => assert_eq!(p, &targets),
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::DELETE_ITEMS
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_copy_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let srcs = vec![PathBuf::from("C:\\src\\file1.txt")];
    let dst = PathBuf::from("C:\\dst");
    service.request_copy_items(
        local_sources(srcs.clone(), &fs),
        dst.clone(),
        fs.clone(),
        None,
        Default::default(),
    );

    notifier.wait_for_completion(file_op::COPY_ITEMS);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::CopyItems(s, d) => {
            assert_eq!(s, &srcs);
            assert_eq!(d, &dst);
        }
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::COPY_ITEMS
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_move_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let srcs = vec![PathBuf::from("C:\\src\\file1.txt")];
    let dst = PathBuf::from("C:\\dst");
    service.request_move_items(
        local_sources(srcs.clone(), &fs),
        dst.clone(),
        fs.clone(),
        None,
        Default::default(),
    );

    notifier.wait_for_completion(file_op::MOVE_ITEMS);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::MoveItems(s, d) => {
            assert_eq!(s, &srcs);
            assert_eq!(d, &dst);
        }
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::MOVE_ITEMS
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_rename() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let target = PathBuf::from("C:\\test\\old.txt");
    let new_name = "new.txt".to_string();
    service.request_rename(
        target.clone(),
        new_name.clone(),
        crate::domain::file_system::RenameIntent::NewName,
        fs.clone(),
        None,
    );

    notifier.wait_for_completion(file_op::RENAME);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::Rename(t, n) => {
            assert_eq!(t, &target);
            assert_eq!(n, &new_name);
        }
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::RENAME
    );
    assert!(completions[0].1.is_ok());
}

/// #2366: The intent at submission time reaches the FS's `rename_batch` as is (both for a single
/// rename and for a batch).
#[test]
fn test_request_rename_passes_the_intent_to_the_fs() {
    use crate::application::batch_rename::{ExtensionScope, FixedStringReplace, build_plan};
    use crate::domain::file_system::{NameEquivalence, RenameIntent};

    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_rename(
        PathBuf::from("C:\\d\\dot._x"),
        "dot.".to_string(),
        RenameIntent::RestoreName,
        fs.clone(),
        None,
    );
    notifier.wait_for_completion(file_op::RENAME);

    let plan = build_plan(
        &[(PathBuf::from("C:\\d\\old1.txt"), "old1.txt".to_string())],
        &FixedStringReplace::new("old", "new"),
        ExtensionScope::Stem,
        &NameEquivalence::IgnoreCase,
        |_| false,
        &|_| crate::application::rename_tokens::TokenLookup::EMPTY,
    );
    service.request_batch_rename(plan, RenameIntent::RestoreName, fs.clone(), None);
    notifier.wait_for_completion(file_op::BATCH_RENAME);

    assert_eq!(
        fs.rename_batch_intents(),
        vec![RenameIntent::RestoreName, RenameIntent::RestoreName]
    );
}

#[test]
fn test_request_batch_rename() {
    use crate::application::batch_rename::{ExtensionScope, FixedStringReplace, build_plan};
    use crate::domain::file_system::NameEquivalence;

    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let rule = FixedStringReplace::new("old", "new");
    let items = vec![
        (PathBuf::from("C:\\d\\old1.txt"), "old1.txt".to_string()),
        (PathBuf::from("C:\\d\\keep.txt"), "keep.txt".to_string()), // Unchanged
        (PathBuf::from("C:\\d\\old2.txt"), "old2.txt".to_string()),
    ];
    let plan = build_plan(
        &items,
        &rule,
        ExtensionScope::Stem,
        &NameEquivalence::IgnoreCase,
        |_| false,
        &|_| crate::application::rename_tokens::TokenLookup::EMPTY,
    );
    service.request_batch_rename(
        plan,
        crate::domain::file_system::RenameIntent::NewName,
        fs.clone(),
        Some(crate::application::job_manager::WindowHandle(0x1234)),
    );

    notifier.wait_for_completion(file_op::BATCH_RENAME);

    // Only the execution targets (old1/old2) are renamed, and the Unchanged keep.txt is not
    // touched.
    let renames: Vec<_> = fs
        .get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::Rename(p, n) => Some((p, n)),
            _ => None,
        })
        .collect();
    assert_eq!(
        renames,
        vec![
            (PathBuf::from("C:\\d\\old1.txt"), "new1.txt".to_string()),
            (PathBuf::from("C:\\d\\old2.txt"), "new2.txt".to_string()),
        ]
    );

    // The parent window of the elevation confirmation (the hwnd at submission time) reaches the FS
    // from the job (#2346).
    assert_eq!(
        *fs.rename_owners.lock().unwrap(),
        vec![Some(0x1234), Some(0x1234)]
    );

    // The completion notification is BATCH_RENAME, success.
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::BATCH_RENAME
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_batch_rename_no_applicable_returns_none() {
    use crate::application::batch_rename::{ExtensionScope, FixedStringReplace, build_plan};
    use crate::domain::file_system::NameEquivalence;

    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    // A rule that hits nothing → every item Unchanged → 0 execution targets.
    let rule = FixedStringReplace::new("zzz", "yyy");
    let items = vec![(PathBuf::from("C:\\d\\a.txt"), "a.txt".to_string())];
    let plan = build_plan(
        &items,
        &rule,
        ExtensionScope::Stem,
        &NameEquivalence::IgnoreCase,
        |_| false,
        &|_| crate::application::rename_tokens::TokenLookup::EMPTY,
    );
    let job_id = service.request_batch_rename(
        plan,
        crate::domain::file_system::RenameIntent::NewName,
        fs.clone(),
        None,
    );

    // There are 0 execution targets, so no job is submitted (`request_batch_rename` decides
    // synchronously before handing off to the worker and returns `None`). There is nothing to wait
    // for, so no synchronization is needed either.

    assert!(job_id.is_none());
    assert!(fs.get_calls().is_empty());
    assert!(notifier.completions.lock().unwrap().is_empty());
}

#[test]
fn test_request_change_attributes() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let target = PathBuf::from("C:\\test\\file.txt");
    let attrs = 123;
    service.request_change_attributes(vec![(target.clone(), attrs, u32::MAX)], fs.clone());

    notifier.wait_for_completion(file_op::CHANGE_ATTRIBUTES);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::SetAttributes(t, a) => {
            assert_eq!(t, &target);
            assert_eq!(a, &attrs);
        }
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::CHANGE_ATTRIBUTES
    );
    assert!(completions[0].1.is_ok());
}

/// The job passes the entry's mask to the FS as is (#1464). If it regressed to dropping the mask
/// and going to `set_attributes` (treated as all bits = `u32::MAX` on the local FS), it would
/// roll back compression/encryption with the stale values of the listing. The existing tests pass
/// only `u32::MAX`, so this is the only one that catches that regression.
#[test]
fn test_request_change_attributes_passes_mask() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    service.request_change_attributes(
        vec![(a.clone(), 0x2, 0x2), (b.clone(), 0x800, 0x4800)],
        fs.clone(),
    );

    notifier.wait_for_completion(file_op::CHANGE_ATTRIBUTES);

    assert_eq!(
        *fs.attribute_masks.lock().unwrap(),
        vec![(a, 0x2), (b, 0x4800)]
    );
}

#[test]
fn test_request_change_attributes_multi() {
    // Multiple targets are processed in one job, and set_attributes is called for each path
    // (#939).
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    service.request_change_attributes(
        vec![(a.clone(), 1, u32::MAX), (b.clone(), 2, u32::MAX)],
        fs.clone(),
    );

    notifier.wait_for_completion(file_op::CHANGE_ATTRIBUTES);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], CallLog::SetAttributes(a, 1));
    assert_eq!(calls[1], CallLog::SetAttributes(b, 2));

    // Empty entries do not start a job.
    assert!(
        service
            .request_change_attributes(vec![], fs.clone())
            .is_none()
    );
}

/// Runs the attribute change job directly and returns the result and the applied set for Undo
/// (#2668). The completion notification carries only the message (`String`), so the contents of a
/// type such as `mixed` are examined here.
fn run_change_attributes(
    fs: &Arc<MockFileSystem>,
    paths: &[&PathBuf],
) -> (Result<(), AppError>, Vec<PathBuf>) {
    let token = std::sync::atomic::AtomicBool::new(false);
    let record = |_info: ProgressInfo| {};
    let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &record;
    let ui = crate::domain::job_ui::NoopJobUiDelegate;
    let ctx = JobContext {
        job_id: JobId::from_raw(0),
        progress,
        cancellation_token: &token,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let result = ChangeAttributesJob {
        entries: paths.iter().map(|p| ((*p).clone(), 1, u32::MAX)).collect(),
        fs: fs_dyn,
    }
    .execute(&ctx);
    let applied = ctx
        .transfer_undo
        .borrow()
        .as_ref()
        .map(|u| u.items.iter().map(|(_, d)| d.clone()).collect())
        .unwrap_or_default();
    (result, applied)
}

/// Even if one item in the middle fails, it continues with the rest and names only the failed
/// item (#2668). If it reverted to aborting at the first failure, `set_attributes` would not be
/// called for `c` and calls would be 2.
#[test]
fn change_attributes_continues_past_failure_and_names_it() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let c = PathBuf::from("C:\\test\\c.txt");
    fs.attribute_errors
        .lock()
        .unwrap()
        .insert(b.clone(), || AppError::Unsupported);
    service.request_change_attributes(
        vec![
            (a.clone(), 1, u32::MAX),
            (b.clone(), 1, u32::MAX),
            (c.clone(), 1, u32::MAX),
        ],
        fs.clone(),
    );
    notifier.wait_for_completion(file_op::CHANGE_ATTRIBUTES);

    let calls = fs.get_calls();
    assert_eq!(
        calls,
        vec![
            CallLog::SetAttributes(a, 1),
            CallLog::SetAttributes(b, 1),
            CallLog::SetAttributes(c, 1),
        ]
    );
    let completions = notifier.completions.lock().unwrap();
    let message = completions[0]
        .1
        .clone()
        .expect_err("it must complete as a failure");
    assert!(message.contains("b.txt"), "{message}");
    assert!(
        !message.contains("a.txt") && !message.contains("c.txt"),
        "{message}"
    );

    // The contents of the type (names / cause / mixed) are examined by running the job directly.
    let (result, _) = run_change_attributes(
        &fs,
        &[
            &PathBuf::from("C:\\test\\a.txt"),
            &PathBuf::from("C:\\test\\b.txt"),
            &PathBuf::from("C:\\test\\c.txt"),
        ],
    );
    match result {
        Err(AppError::AttributesNotChanged {
            names,
            cause,
            mixed,
        }) => {
            assert!(names.contains("b.txt"), "{names}");
            assert!(
                !names.contains("a.txt") && !names.contains("c.txt"),
                "{names}"
            );
            assert!(matches!(*cause, AppError::Unsupported));
            assert!(!mixed);
        }
        other => panic!("expected AttributesNotChanged: {other:?}"),
    }
}

/// A failed item does not enter the applied set for Undo (#2668). Only a and c, which could be
/// applied, are carried.
#[test]
fn change_attributes_failure_records_only_applied_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let c = PathBuf::from("C:\\test\\c.txt");
    fs.attribute_errors
        .lock()
        .unwrap()
        .insert(b.clone(), || AppError::Unsupported);
    service.request_change_attributes(
        vec![
            (a.clone(), 1, u32::MAX),
            (b.clone(), 1, u32::MAX),
            (c.clone(), 1, u32::MAX),
        ],
        fs.clone(),
    );
    notifier.wait_for_completion(file_op::CHANGE_ATTRIBUTES);

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos[0].as_ref().expect("the results must be carried");
    assert!(!info.clean, "partial failure, so clean=false");
    let applied: Vec<PathBuf> = info.items.iter().map(|(_, d)| d.clone()).collect();
    assert_eq!(applied, vec![a, c]);
}

/// If the causes of the failures do not match, `mixed` is set (#2668). The cause attached is that
/// of the first failure.
#[test]
fn change_attributes_mixed_causes_sets_mixed() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    {
        let mut errors = fs.attribute_errors.lock().unwrap();
        errors.insert(a.clone(), || AppError::Unsupported);
        errors.insert(b.clone(), || {
            AppError::Io(std::io::Error::from_raw_os_error(5))
        });
    }
    let (result, applied) = run_change_attributes(&fs, &[&a, &b]);
    match result {
        Err(AppError::AttributesNotChanged {
            names,
            cause,
            mixed,
        }) => {
            assert!(
                names.contains("a.txt") && names.contains("b.txt"),
                "{names}"
            );
            assert!(matches!(*cause, AppError::Unsupported));
            assert!(mixed);
        }
        other => panic!("expected AttributesNotChanged: {other:?}"),
    }
    assert!(applied.is_empty());
}

/// `Io` errors with the same key but different OS codes are different causes (#2668). Comparing
/// only by `message_key` would fold "gone" and "in use" into a single cause, and `mixed` would be
/// false.
#[test]
fn change_attributes_io_with_different_codes_is_mixed() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    {
        let mut errors = fs.attribute_errors.lock().unwrap();
        errors.insert(a.clone(), || {
            AppError::Io(std::io::Error::from_raw_os_error(2))
        });
        errors.insert(b.clone(), || {
            AppError::Io(std::io::Error::from_raw_os_error(32))
        });
    }
    let (result, _) = run_change_attributes(&fs, &[&a, &b]);
    assert!(
        matches!(
            result,
            Err(AppError::AttributesNotChanged { mixed: true, .. })
        ),
        "{result:?}"
    );

    // If the cause is the same, mixed is false.
    let fs = Arc::new(MockFileSystem::new(vec![]));
    {
        let mut errors = fs.attribute_errors.lock().unwrap();
        errors.insert(a.clone(), || AppError::Unsupported);
        errors.insert(b.clone(), || AppError::Unsupported);
    }
    let (result, _) = run_change_attributes(&fs, &[&a, &b]);
    assert!(
        matches!(
            result,
            Err(AppError::AttributesNotChanged { mixed: false, .. })
        ),
        "{result:?}"
    );
}

/// With a single target, the original error is returned without wrapping (#2668). The user knows
/// which item it is, and wrapping would turn the `Unsupported` toast into a modal.
#[test]
fn change_attributes_single_failure_returns_original_error() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    fs.attribute_errors
        .lock()
        .unwrap()
        .insert(a.clone(), || AppError::Unsupported);
    let (result, applied) = run_change_attributes(&fs, &[&a]);
    assert!(matches!(result, Err(AppError::Unsupported)), "{result:?}");
    assert!(applied.is_empty());
}

/// Runs the attribute change job, raising the cancellation at the `cancel_at`-th progress report
/// (#2668). Progress is reported just before each item is processed, and the cancellation takes
/// effect before the next item.
fn run_change_attributes_cancelling(
    fs: &Arc<MockFileSystem>,
    paths: &[&PathBuf],
    cancel_at: usize,
) -> (Result<(), AppError>, bool) {
    let token = std::sync::atomic::AtomicBool::new(cancel_at == 0);
    let reports = std::sync::atomic::AtomicUsize::new(0);
    let record = |_info: ProgressInfo| {
        let n = reports.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n == cancel_at {
            token.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    };
    let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &record;
    let ui = crate::domain::job_ui::NoopJobUiDelegate;
    let ctx = JobContext {
        job_id: JobId::from_raw(0),
        progress,
        cancellation_token: &token,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let result = ChangeAttributesJob {
        entries: paths.iter().map(|p| ((*p).clone(), 1, u32::MAX)).collect(),
        fs: fs_dyn,
    }
    .execute(&ctx);
    let clean = ctx.transfer_undo.borrow().as_ref().is_some_and(|u| u.clean);
    (result, clean)
}

/// Even if canceled after a failure, the failure notification takes priority (#2668). If the
/// cancellation check were placed first, the failed item would be buried in the Notice toast.
/// Items after the cancellation are not processed.
#[test]
fn change_attributes_cancel_after_failure_reports_failure() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let c = PathBuf::from("C:\\test\\c.txt");
    fs.attribute_errors
        .lock()
        .unwrap()
        .insert(a.clone(), || AppError::Unsupported);
    // Raised at the 2nd report (just before b) → b is processed, and it stops before c.
    let (result, clean) = run_change_attributes_cancelling(&fs, &[&a, &b, &c], 2);
    match result {
        Err(AppError::AttributesNotChanged { names, .. }) => {
            assert!(
                names.contains("a.txt") && !names.contains("b.txt"),
                "{names}"
            );
        }
        other => panic!("expected AttributesNotChanged: {other:?}"),
    }
    assert!(!clean);
    assert_eq!(
        fs.get_calls(),
        vec![CallLog::SetAttributes(a, 1), CallLog::SetAttributes(b, 1)]
    );
}

/// A cancellation without a failure is `OperationCancelled` as before (#2668).
#[test]
fn change_attributes_cancel_without_failure_is_cancelled() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let (result, clean) = run_change_attributes_cancelling(&fs, &[&a, &b], 0);
    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "{result:?}"
    );
    assert!(!clean);
    assert!(fs.get_calls().is_empty());
}

/// Unblocking (#1373) recurses into folders but does not descend into a folder that is a reparse
/// point. The folders themselves (both the origin and those below it) are also deletion targets.
#[test]
fn unblock_recurses_into_folders_but_not_into_reparse_points() {
    use crate::domain::file_system::{FileItem, FileType};
    use std::collections::HashSet;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

    let fs = Arc::new(MockFileSystem::new(vec![]).zone_identifier_removal());
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let root = PathBuf::from("C:\\r");
    let a = PathBuf::from("C:\\r\\a.txt");
    let sub = PathBuf::from("C:\\r\\sub");
    let b = PathBuf::from("C:\\r\\sub\\b.txt");
    let link = PathBuf::from("C:\\r\\link");
    let c = PathBuf::from("C:\\r\\link\\c.txt");

    fs.mark_as_dir(root.clone());
    fs.set_directory_listing(
        root.clone(),
        vec![
            FileItem::new("a.txt".to_string(), a.clone(), FileType::File, 0, None, 0),
            FileItem::new(
                "sub".to_string(),
                sub.clone(),
                FileType::Directory,
                0,
                None,
                0,
            ),
            FileItem::new(
                "link".to_string(),
                link.clone(),
                FileType::Directory,
                0,
                None,
                FILE_ATTRIBUTE_REPARSE_POINT,
            ),
        ],
    );
    fs.set_directory_listing(
        sub.clone(),
        vec![FileItem::new(
            "b.txt".to_string(),
            b.clone(),
            FileType::File,
            0,
            None,
            0,
        )],
    );
    // Below a reparse point. That it was not descended into is confirmed by this listing not being
    // called.
    fs.set_directory_listing(
        link.clone(),
        vec![FileItem::new(
            "c.txt".to_string(),
            c.clone(),
            FileType::File,
            0,
            None,
            0,
        )],
    );

    let removed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    service.request_unblock_items(vec![root.clone()], fs.clone(), removed.clone());

    notifier.wait_for_completion(file_op::UNBLOCK_ITEMS);

    let targets: HashSet<PathBuf> = fs
        .get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::RemoveZoneIdentifier(p) => Some(p),
            _ => None,
        })
        .collect();
    let expected: HashSet<PathBuf> = [root, a, sub, b, link].into_iter().collect();
    assert_eq!(targets, expected);
    assert!(
        !targets.contains(&c),
        "what is below a reparse point is not a target"
    );
    assert_eq!(removed.load(std::sync::atomic::Ordering::Relaxed), 5);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_ok());
}

/// Only the count that `remove_zone_identifier` actually removed is accumulated in `removed`.
#[test]
fn unblock_counts_only_removed_streams() {
    let fs = Arc::new(MockFileSystem::new(vec![]).zone_identifier_removal());
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let removed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    service.request_unblock_items(vec![a.clone(), b.clone()], fs.clone(), removed.clone());

    notifier.wait_for_completion(file_op::UNBLOCK_ITEMS);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], CallLog::RemoveZoneIdentifier(a));
    assert_eq!(calls[1], CallLog::RemoveZoneIdentifier(b));
    assert_eq!(removed.load(std::sync::atomic::Ordering::Relaxed), 2);
}

/// Even if one item in the middle fails, unblocking the other targets does not stop (it is an
/// operation without reversibility, so there is no reason to abort midway). The completion
/// notification, however, becomes an error.
#[test]
fn unblock_continues_after_a_failure_and_reports_it() {
    let fs = Arc::new(MockFileSystem::new(vec![]).zone_identifier_removal());
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    *fs.should_fail.lock().unwrap() = true;
    let removed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    service.request_unblock_items(vec![a.clone(), b.clone()], fs.clone(), removed.clone());

    notifier.wait_for_completion(file_op::UNBLOCK_ITEMS);

    let calls = fs.get_calls();
    assert_eq!(
        calls.len(),
        2,
        "it does not stop at the failure of the first item"
    );
    assert_eq!(calls[0], CallLog::RemoveZoneIdentifier(a));
    assert_eq!(calls[1], CallLog::RemoveZoneIdentifier(b));

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_err());
    assert_eq!(removed.load(std::sync::atomic::Ordering::Relaxed), 0);
}

/// Even if one of the origin folders cannot be enumerated (access denied, etc.), the folder itself
/// and **the other origins** are unblocked, and the failure is carried in the completion
/// notification. If, in this job with multiple origins, "an origin failure = job failure" were
/// used as in `ApplyViewPropsJob`, a user who selected 10 files and one unreadable folder would
/// see only an error with nothing unblocked (self-review finding).
#[test]
fn unblock_keeps_going_when_a_root_folder_cannot_be_listed() {
    let fs = Arc::new(MockFileSystem::new(vec![]).zone_identifier_removal());
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let bad = PathBuf::from("C:\\r\\bad");
    let a = PathBuf::from("C:\\r\\a.txt");
    fs.mark_as_dir(bad.clone());
    fs.set_error(bad.clone(), "access denied".to_string());
    let removed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    service.request_unblock_items(vec![bad.clone(), a.clone()], fs.clone(), removed.clone());

    notifier.wait_for_completion(file_op::UNBLOCK_ITEMS);

    let targets: Vec<PathBuf> = fs
        .get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::RemoveZoneIdentifier(p) => Some(p),
            _ => None,
        })
        .collect();
    assert_eq!(
        targets,
        vec![bad, a],
        "the unreadable folder itself and the files of the other origins must be unblocked"
    );
    assert_eq!(removed.load(std::sync::atomic::Ordering::Relaxed), 2);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(
        completions[0].1.is_err(),
        "an enumeration failure must not be silent and must be carried in the completion notification"
    );
}

/// Even when a folder **below** cannot be enumerated, it is not silently treated as a success
/// (PR#2180 review P1). No descendant of the branch that could not be read becomes a target, so
/// ending with `Ok` would make the completion side show an "unblocked" success toast, and the user
/// could not learn that the `Zone.Identifier` of that branch remained. The other branch (`a.txt`)
/// and the unreadable folder itself are unblocked, while the completion notification becomes
/// `Err`.
#[test]
fn unblock_reports_failure_when_a_subfolder_cannot_be_listed() {
    use crate::domain::file_system::{FileItem, FileType};
    let fs = Arc::new(MockFileSystem::new(vec![]).zone_identifier_removal());
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let root = PathBuf::from("C:\\r");
    let bad = PathBuf::from("C:\\r\\bad");
    let a = PathBuf::from("C:\\r\\a.txt");
    fs.mark_as_dir(root.clone());
    fs.set_directory_listing(
        root.clone(),
        vec![
            FileItem::new(
                "bad".to_string(),
                bad.clone(),
                FileType::Directory,
                0,
                None,
                0,
            ),
            FileItem::new("a.txt".to_string(), a.clone(), FileType::File, 0, None, 0),
        ],
    );
    // `bad` is not registered in the listing and is not in `exists` either, so `list_directory`
    // returns `PathNotFound`.
    let removed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    service.request_unblock_items(vec![root.clone()], fs.clone(), removed.clone());

    notifier.wait_for_completion(file_op::UNBLOCK_ITEMS);

    let targets: Vec<PathBuf> = fs
        .get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::RemoveZoneIdentifier(p) => Some(p),
            _ => None,
        })
        .collect();
    assert_eq!(
        targets,
        vec![root, bad, a],
        "everything except the unreadable branch must be unblocked"
    );
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(
        completions[0].1.is_err(),
        "an enumeration failure below must not be treated as a success"
    );
}

/// Empty `roots` do not start a job.
#[test]
fn unblock_with_no_roots_submits_nothing() {
    let fs = Arc::new(MockFileSystem::new(vec![]).zone_identifier_removal());
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());
    let removed = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    assert!(
        service
            .request_unblock_items(vec![], fs.clone(), removed)
            .is_none()
    );
}

/// On an FS where `supports_zone_identifier_removal()` is `false`, it fails without touching a
/// single item (the premise is that the UI side rejects it first, but the job side also checks as
/// the last line of defense).
#[test]
fn unblock_on_a_filesystem_without_the_capability_fails_without_touching_it() {
    let fs = Arc::new(MockFileSystem::new(vec![])); // does not call zone_identifier_removal()
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let a = PathBuf::from("C:\\test\\a.txt");
    let removed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    service.request_unblock_items(vec![a], fs.clone(), removed.clone());

    notifier.wait_for_completion(file_op::UNBLOCK_ITEMS);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_err());
    let calls = fs.get_calls();
    assert!(
        !calls
            .iter()
            .any(|c| matches!(c, CallLog::RemoveZoneIdentifier(_))),
        "an FS that does not support it is not touched at all"
    );
    assert_eq!(removed.load(std::sync::atomic::Ordering::Relaxed), 0);
}

#[test]
fn test_request_update_timestamps_multi() {
    // Multiple targets are processed in one job, and update_timestamps is called for each path
    // (#939).
    use crate::domain::file_system::FileTimestamps;
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let ts = FileTimestamps {
        modified: Some(std::time::UNIX_EPOCH),
        ..Default::default()
    };
    service.request_update_timestamps(
        vec![(a.clone(), ts), (b.clone(), ts)],
        vec![],
        fs.clone(),
        None,
    );

    notifier.wait_for_completion(file_op::UPDATE_TIMESTAMPS);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], CallLog::UpdateTimestamps(a));
    assert_eq!(calls[1], CallLog::UpdateTimestamps(b));

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::UPDATE_TIMESTAMPS
    );
    assert!(completions[0].1.is_ok());

    // Empty entries do not start a job.
    assert!(
        service
            .request_update_timestamps(vec![], vec![], fs.clone(), None)
            .is_none()
    );
}

#[test]
fn test_update_timestamps_partial_failure_reports_applied_subset() {
    // Even if it fails midway, "the part that could actually be applied" is carried in the
    // completion notification (#939). Without this, a partial change would not remain in the Undo
    // history, and the next `Z` (Undo) would cancel the unrelated previous operation.
    use crate::domain::file_system::FileTimestamps;
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let c = PathBuf::from("C:\\test\\c.txt");
    // Makes the 2nd item fail.
    fs.set_error(b.clone(), "boom".to_string());

    let ts = FileTimestamps {
        modified: Some(std::time::UNIX_EPOCH),
        ..Default::default()
    };
    service.request_update_timestamps(
        vec![(a.clone(), ts), (b.clone(), ts), (c.clone(), ts)],
        vec![],
        fs.clone(),
        None,
    );

    notifier.wait_for_completion(file_op::UPDATE_TIMESTAMPS);

    // Skips the failed 2nd item and also tries the 3rd (#2672).
    let calls = fs.get_calls();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0], CallLog::UpdateTimestamps(a.clone()));
    assert_eq!(calls[1], CallLog::UpdateTimestamps(b));
    assert_eq!(calls[2], CallLog::UpdateTimestamps(c.clone()));

    // The completion notification is an error. Only a and c, which could be applied, are carried as
    // the results.
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_err());

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos[0].as_ref().expect("the results must be carried");
    assert!(!info.clean, "partial failure, so clean=false");
    let applied: Vec<&PathBuf> = info.items.iter().map(|(p, _)| p).collect();
    assert_eq!(
        applied,
        vec![&a, &c],
        "only the successful a and c are applied"
    );
}

/// Runs the timestamp change job directly and returns the result and the applied set for Undo
/// (#2672). Raises the cancellation at the `cancel_at`-th progress report (0 raises it from the
/// start, `None` does not raise it). Progress is reported just before each item is processed, and
/// the cancellation takes effect before the next item.
fn run_update_timestamps(
    fs: &Arc<MockFileSystem>,
    paths: &[&PathBuf],
    cancel_at: Option<usize>,
) -> (Result<(), AppError>, Vec<PathBuf>, bool) {
    run_update_timestamps_named(fs, paths, vec![], cancel_at)
}

/// The version of [`run_update_timestamps`] that can be given display names (the names the
/// submission side carries).
fn run_update_timestamps_named(
    fs: &Arc<MockFileSystem>,
    paths: &[&PathBuf],
    names: Vec<String>,
    cancel_at: Option<usize>,
) -> (Result<(), AppError>, Vec<PathBuf>, bool) {
    let (result, applied, clean, _) =
        run_update_timestamps_with_progress(fs, paths, names, cancel_at);
    (result, applied, clean)
}

/// In addition to [`run_update_timestamps_named`], returns in order the `current_item_name` that
/// the progress reports received (#2674).
fn run_update_timestamps_with_progress(
    fs: &Arc<MockFileSystem>,
    paths: &[&PathBuf],
    names: Vec<String>,
    cancel_at: Option<usize>,
) -> (Result<(), AppError>, Vec<PathBuf>, bool, Vec<String>) {
    let token = std::sync::atomic::AtomicBool::new(cancel_at == Some(0));
    let reports = std::sync::atomic::AtomicUsize::new(0);
    let progress_names = std::sync::Mutex::new(Vec::new());
    let record = |info: ProgressInfo| {
        progress_names.lock().unwrap().push(info.current_item_name);
        let n = reports.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if Some(n) == cancel_at {
            token.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    };
    let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &record;
    let ui = crate::domain::job_ui::NoopJobUiDelegate;
    let ctx = JobContext {
        job_id: JobId::from_raw(0),
        progress,
        cancellation_token: &token,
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
        entries: paths.iter().map(|p| ((*p).clone(), ts)).collect(),
        names,
        fs: fs_dyn,
        hwnd: None,
    }
    .execute(&ctx);
    let undo = ctx.transfer_undo.borrow();
    let applied = undo
        .as_ref()
        .map(|u| u.items.iter().map(|(_, d)| d.clone()).collect())
        .unwrap_or_default();
    let clean = undo.as_ref().is_some_and(|u| u.clean);
    drop(undo);
    (result, applied, clean, progress_names.into_inner().unwrap())
}

/// Names only the failed items and does not put the other items in the names (#2672).
#[test]
fn update_timestamps_continues_past_failure_and_names_it() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let c = PathBuf::from("C:\\test\\c.txt");
    fs.set_error(b.clone(), "boom".to_string());
    let (result, applied, clean) = run_update_timestamps(&fs, &[&a, &b, &c], None);
    match result {
        Err(AppError::TimestampsNotChanged {
            names,
            cause,
            mixed,
        }) => {
            assert!(names.contains("b.txt"), "{names}");
            assert!(
                !names.contains("a.txt") && !names.contains("c.txt"),
                "{names}"
            );
            assert!(
                matches!(*cause, AppError::Unknown(ref m) if *m == crate::domain::error::ErrorDetail::from("boom"))
            );
            assert!(!mixed);
        }
        other => panic!("expected TimestampsNotChanged: {other:?}"),
    }
    assert_eq!(applied, vec![a, c]);
    assert!(!clean);
}

/// If the causes of the failures do not match, `mixed` is set. The cause attached is that of the
/// first failure (#2672).
#[test]
fn update_timestamps_mixed_causes_sets_mixed() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let c = PathBuf::from("C:\\test\\c.txt");
    fs.set_error(b.clone(), "boom-b".to_string());
    fs.set_error(c.clone(), "boom-c".to_string());
    let (result, applied, _) = run_update_timestamps(&fs, &[&a, &b, &c], None);
    match result {
        Err(AppError::TimestampsNotChanged {
            names,
            cause,
            mixed,
        }) => {
            assert!(
                names.contains("b.txt") && names.contains("c.txt"),
                "{names}"
            );
            assert!(
                matches!(*cause, AppError::Unknown(ref m) if *m == crate::domain::error::ErrorDetail::from("boom-b"))
            );
            assert!(mixed);
        }
        other => panic!("expected TimestampsNotChanged: {other:?}"),
    }
    assert_eq!(applied, vec![a]);
}

/// With a single target, the original error is returned without wrapping (#2672).
#[test]
fn update_timestamps_single_failure_returns_original_error() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    fs.set_error(a.clone(), "boom".to_string());
    let (result, applied, _) = run_update_timestamps(&fs, &[&a], None);
    assert!(
        matches!(result, Err(AppError::Unknown(ref m)) if *m == crate::domain::error::ErrorDetail::from("boom")),
        "{result:?}"
    );
    assert!(applied.is_empty());
}

/// Even if canceled after a failure, the failure notification takes priority (#2672). Items after
/// the cancellation are not processed.
#[test]
fn update_timestamps_cancel_after_failure_reports_failure() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let c = PathBuf::from("C:\\test\\c.txt");
    fs.set_error(a.clone(), "boom".to_string());
    // Raised at the 2nd report (just before b) → b is processed, and it stops before c.
    let (result, applied, clean) = run_update_timestamps(&fs, &[&a, &b, &c], Some(2));
    match result {
        Err(AppError::TimestampsNotChanged { names, .. }) => {
            assert!(
                names.contains("a.txt") && !names.contains("b.txt"),
                "{names}"
            );
        }
        other => panic!("expected TimestampsNotChanged: {other:?}"),
    }
    assert_eq!(applied, vec![b.clone()]);
    assert!(!clean);
    assert_eq!(
        fs.get_calls(),
        vec![CallLog::UpdateTimestamps(a), CallLog::UpdateTimestamps(b)]
    );
}

/// On a cloud flat-ID path, `file_name` becomes the ID. The failure notification shows the display
/// name that the submission side carried (#2672). If it regressed to `file_name`, `1AbCdEf` would
/// appear in names.
#[test]
fn update_timestamps_names_failure_by_display_name_not_flat_id() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("gdrive://1AbCdEf");
    let b = PathBuf::from("gdrive://2XyZ");
    fs.set_error(a.clone(), "boom".to_string());
    let (result, _, _) = run_update_timestamps_named(
        &fs,
        &[&a, &b],
        vec!["report.txt".to_string(), "memo.txt".to_string()],
        None,
    );
    match result {
        Err(AppError::TimestampsNotChanged { names, .. }) => {
            assert!(names.contains("report.txt"), "{names}");
            assert!(!names.contains("1AbCdEf"), "{names}");
            assert!(!names.contains("memo.txt"), "{names}");
        }
        other => panic!("expected TimestampsNotChanged: {other:?}"),
    }
}

/// The item name in the progress dialog is also shown with the display name that the submission
/// side carried (#2674). If it regressed to `report_item_progress(path)`, the file id derived from
/// `file_name` (`1AbCdEf`) would appear.
#[test]
fn update_timestamps_progress_shows_display_name_not_flat_id() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("gdrive://1AbCdEf");
    let b = PathBuf::from("gdrive://2XyZ");
    let (result, _, _, progress) = run_update_timestamps_with_progress(
        &fs,
        &[&a, &b],
        vec!["report.txt".to_string(), "memo.txt".to_string()],
        None,
    );
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(progress, vec!["report.txt", "memo.txt"]);
}

/// When no display name is carried (the index is out of range), the progress item name falls back
/// to the path's file name (#2674). If the fallback became an empty string, the item name in the
/// progress dialog would be empty.
#[test]
fn update_timestamps_progress_falls_back_to_file_name_without_names() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let (result, _, _, progress) =
        run_update_timestamps_with_progress(&fs, &[&a, &b], vec!["first.txt".to_string()], None);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(progress, vec!["first.txt", "b.txt"]);
}

/// If the connection itself is lost, the rest are not tried and are included among the items that
/// could not be changed (#2672). If it continued, every remaining item would try to reconnect and
/// re-authenticate one by one.
#[test]
fn update_timestamps_stops_on_connection_loss() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let c = PathBuf::from("C:\\test\\c.txt");
    fs.timestamp_errors.lock().unwrap().insert(b.clone(), || {
        AppError::Io(std::io::Error::from(std::io::ErrorKind::ConnectionReset))
    });
    let (result, applied, clean) = run_update_timestamps(&fs, &[&a, &b, &c], None);
    match result {
        Err(AppError::TimestampsNotChanged { names, cause, .. }) => {
            assert!(
                names.contains("b.txt") && names.contains("c.txt"),
                "{names}"
            );
            assert!(!names.contains("a.txt"), "{names}");
            assert!(matches!(*cause, AppError::Io(_)));
        }
        other => panic!("expected TimestampsNotChanged: {other:?}"),
    }
    assert_eq!(
        fs.get_calls(),
        vec![
            CallLog::UpdateTimestamps(a.clone()),
            CallLog::UpdateTimestamps(b)
        ]
    );
    assert_eq!(applied, vec![a]);
    assert!(!clean);
}

/// A cancellation without a failure is `OperationCancelled` as before (#2672).
#[test]
fn update_timestamps_cancel_without_failure_is_cancelled() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let (result, _, clean) = run_update_timestamps(&fs, &[&a, &b], Some(0));
    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "{result:?}"
    );
    assert!(!clean);
    assert!(fs.get_calls().is_empty());
}

/// Builds an item for submission from `(duplicate source, display name, name to generate)`
/// (#1427). The duplicate destination is the parent folder of the duplicate source — all the tests
/// in this file are in the form of a normal view that uses the same parent as the duplicate source
/// for the destination.
fn dup_item(source: &str, new_name: &str) -> crate::application::job_manager::DuplicateItem {
    let source = PathBuf::from(source);
    let dest_dir = crate::domain::virtual_path::VirtualPath::from_physical(
        source.parent().unwrap().to_path_buf(),
    );
    crate::application::job_manager::DuplicateItem {
        display_name: source.file_name().unwrap().to_string_lossy().into_owned(),
        source,
        new_name: new_name.to_string(),
        dest_dir,
    }
}

#[test]
fn test_request_duplicate_item() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let source = PathBuf::from("C:\\test\\source.txt");
    let dest_dir = PathBuf::from("C:\\test");
    let new_name = "copy.txt".to_string();
    service.request_duplicate_items(
        vec![dup_item("C:\\test\\source.txt", "copy.txt")],
        fs.clone(),
        None,
        Default::default(),
    );

    notifier.wait_for_completion(file_op::DUPLICATE_ITEM);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::DuplicateItem(s, d, n) => {
            assert_eq!(s, &source);
            assert_eq!(d, &dest_dir);
            assert_eq!(n, &new_name);
        }
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::DUPLICATE_ITEM
    );
    assert!(completions[0].1.is_ok());
}

/// #1427: Multiple targets are all duplicated in one job, and the results
/// (`(duplicate source, created item)`) are carried.
///
/// The path of the created item is built with `join_child(dest_dir, new_name)` —
/// `dest_dir.join()` inserts `\` into a URL / ID chain and breaks the convention of the FS
/// boundary (the same kind as #1086). This is what Undo goes to delete, so if the form is broken
/// `Z` cannot delete anything.
#[test]
fn duplicate_job_processes_every_item_and_reports_created_paths() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    // The destination is a URL equivalent to SharePoint. With `dest_dir.join(name)` it would be
    // `…/Folder1\a~1.txt`.
    const CLOUD_DIR: &str = "https://example.sharepoint.com/Shared%20Documents/Folder1";
    service.request_duplicate_items(
        vec![
            dup_item(&format!("{CLOUD_DIR}/a.txt"), "a~1.txt"),
            dup_item(&format!("{CLOUD_DIR}/b.txt"), "b~1.txt"),
        ],
        fs.clone(),
        None,
        Default::default(),
    );
    notifier.wait_for_completion(file_op::DUPLICATE_ITEM);

    let calls = fs.get_calls();
    assert_eq!(
        calls.len(),
        2,
        "as many items as were chosen must be duplicated"
    );
    assert!(matches!(&calls[1], CallLog::DuplicateItem(s, d, n)
        if s == &PathBuf::from(format!("{CLOUD_DIR}/b.txt"))
            && d == &PathBuf::from(CLOUD_DIR)
            && n == "b~1.txt"));

    let completions = notifier.completions.lock().unwrap();
    assert!(completions[0].1.is_ok());
    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos[0].as_ref().expect("the results must be carried");
    assert!(info.clean, "everything succeeded, so clean=true");
    // `==` on `PathBuf` treats `/` and `\` as the same on Windows, so it lets this through
    // (#958 / #1086). Compare as strings.
    let created: Vec<String> = info
        .items
        .iter()
        .map(|(_, dest)| dest.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        created,
        vec![
            format!("{CLOUD_DIR}/a~1.txt"),
            format!("{CLOUD_DIR}/b~1.txt")
        ],
        "a path at the FS boundary should be built with `/`"
    );
    let sources: Vec<&PathBuf> = info.items.iter().map(|(src, _)| src).collect();
    assert_eq!(
        sources,
        vec![
            &PathBuf::from(format!("{CLOUD_DIR}/a.txt")),
            &PathBuf::from(format!("{CLOUD_DIR}/b.txt"))
        ],
        "the duplicate source must return the value that was submitted as is (the matching key of the Undo record)"
    );
}

/// #1427: Even if one item fails, the rest are duplicated, **the part that could be created** is
/// carried in the results, and the items missed are named.
///
/// A duplication of multiple selections is N independent creations, so it makes no sense for
/// everything else to fail just because one abnormal name (trailing period, etc.) is mixed in. If
/// the results were not carried, the part that was created would not remain in the history and the
/// immediately following `Z` would cancel the unrelated previous operation (the lesson of #1720).
#[test]
fn duplicate_job_keeps_going_after_a_failure_and_names_the_skipped() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_error(PathBuf::from("C:\\test\\a.txt"), "boom".to_string());
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_duplicate_items(
        vec![
            dup_item("C:\\test\\a.txt", "a~1.txt"),
            dup_item("C:\\test\\b.txt", "b~1.txt"),
        ],
        fs.clone(),
        None,
        Default::default(),
    );
    notifier.wait_for_completion(file_op::DUPLICATE_ITEM);

    assert_eq!(
        fs.get_calls().len(),
        2,
        "the item after the failed one must also be tried"
    );
    let completions = notifier.completions.lock().unwrap();
    let err = completions[0]
        .1
        .as_ref()
        .expect_err("a partial failure is returned as Err");
    assert_eq!(
        err,
        &crate::domain::error::AppError::ItemsNotTransferred("a.txt".to_string()).to_string(),
        "the duplicate source that could not be created must be named"
    );
    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos[0].as_ref().expect("the results must be carried");
    assert!(!info.clean, "partial failure, so clean=false");
    let created: Vec<&PathBuf> = info.items.iter().map(|(src, _)| src).collect();
    assert_eq!(
        created,
        vec![&PathBuf::from("C:\\test\\b.txt")],
        "only the successful part must become the results"
    );
}

/// #2677: In a numbered series (a batch in which the same source appears multiple times), if one
/// item of that source fails, **the rest of that source are not tried** and are reported by
/// `new_name` as missed items. The other sources continue.
///
/// This is the form in which the **first** of the series `a` fails together with its duplicate
/// source (`b` succeeds first, and the results are the one item of `b`). The form in which one in
/// the middle fails is `duplicate_job_keeps_a_series_prefix_when_a_middle_copy_fails`. If the
/// abort rule is removed, `a~2` / `a~3` are also tried, calls become 4, and the test fails.
#[test]
fn duplicate_job_stops_the_rest_of_a_series_after_a_failure() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_error(PathBuf::from("C:\\test\\a.txt"), "boom".to_string());
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_duplicate_items(
        vec![
            dup_item("C:\\test\\b.txt", "b~1.txt"),
            dup_item("C:\\test\\a.txt", "a~1.txt"),
            dup_item("C:\\test\\a.txt", "a~2.txt"),
            dup_item("C:\\test\\a.txt", "a~3.txt"),
        ],
        fs.clone(),
        None,
        Default::default(),
    );
    notifier.wait_for_completion(file_op::DUPLICATE_ITEM);

    let calls = fs.get_calls();
    assert_eq!(
        calls.len(),
        2,
        "the rest of the failed series must not be tried"
    );
    assert!(
        !calls.iter().any(
            |c| matches!(c, CallLog::DuplicateItem(_, _, n) if n == "a~2.txt" || n == "a~3.txt")
        )
    );
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(
        completions[0]
            .1
            .as_ref()
            .expect_err("a partial failure is returned as Err"),
        &crate::domain::error::AppError::ItemsNotTransferred(
            "a~1.txt, a~2.txt, a~3.txt".to_string()
        )
        .to_string(),
        "the missed items of the series must be named by new_name"
    );
    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos[0].as_ref().expect("the results must be carried");
    assert_eq!(info.items.len(), 1);
    assert_eq!(info.items[0].0, PathBuf::from("C:\\test\\b.txt"));
}

/// #2677: If the **middle** of a series fails, the part created before it is kept and the part
/// after it is not tried — the results must be contiguous from the start of the sequence of items
/// of the duplicate source. The Undo side (`duplicate_actuals`) pairs the items of the same
/// duplicate source with the results in order of appearance, so if this breaks (`a~2` fails and
/// `a~3` is created), the created item of `a~3` gets tied to the record of `a~2`.
#[test]
fn duplicate_job_keeps_a_series_prefix_when_a_middle_copy_fails() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_error(
        crate::domain::fs_boundary_path::join_child(Path::new("C:\\test"), "a~2.txt"),
        "boom".to_string(),
    );
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_duplicate_items(
        vec![
            dup_item("C:\\test\\a.txt", "a~1.txt"),
            dup_item("C:\\test\\a.txt", "a~2.txt"),
            dup_item("C:\\test\\a.txt", "a~3.txt"),
        ],
        fs.clone(),
        None,
        Default::default(),
    );
    notifier.wait_for_completion(file_op::DUPLICATE_ITEM);

    let names: Vec<String> = fs
        .get_calls()
        .iter()
        .filter_map(|c| match c {
            CallLog::DuplicateItem(_, _, n) => Some(n.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        names,
        vec!["a~1.txt", "a~2.txt"],
        "nothing after the failure is tried"
    );
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(
        completions[0]
            .1
            .as_ref()
            .expect_err("a partial failure is returned as Err"),
        &crate::domain::error::AppError::ItemsNotTransferred("a~2.txt, a~3.txt".to_string())
            .to_string(),
    );
    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos[0].as_ref().expect("the results must be carried");
    let created: Vec<String> = info
        .items
        .iter()
        .map(|(_, d)| d.to_string_lossy().into_owned())
        .collect();
    assert_eq!(created.len(), 1);
    assert!(created[0].ends_with("a~1.txt"), "{created:?}");
}

/// #2066: The abort flag also reaches the **inside** of an item. If the flag is raised while the
/// first item is being duplicated, it does not go on to the second, carries only the one item
/// that could be created in the results, and ends with `OperationCancelled`.
///
/// If `DuplicateJob` does not pass `ctx.cancellation_token` to `duplicate_item`, the mock cannot
/// raise the flag, both items are created, and the result is `Ok`.
#[test]
fn duplicate_job_stops_inside_an_item_when_cancelled() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_raise_cancel_on_duplicate(true);
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_duplicate_items(
        vec![
            dup_item("C:\\test\\a.txt", "a~1.txt"),
            dup_item("C:\\test\\b.txt", "b~1.txt"),
        ],
        fs.clone(),
        None,
        Default::default(),
    );
    notifier.wait_for_completion(file_op::DUPLICATE_ITEM);

    let calls = fs.get_calls();
    assert_eq!(
        calls.len(),
        1,
        "it must stop inside the first item and not go on to the second"
    );
    assert!(matches!(&calls[0], CallLog::DuplicateItem(s, _, n)
        if s == &PathBuf::from("C:\\test\\a.txt") && n == "a~1.txt"));

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(
        completions[0].1,
        Err(crate::domain::error::AppError::OperationCancelled.to_string()),
        "it must end with an abort"
    );

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos[0].as_ref().expect("the results must be carried");
    assert!(!info.clean, "aborted, so clean=false");
    assert_eq!(
        info.items.len(),
        1,
        "only the one item that could be created must become the results"
    );
    assert_eq!(info.items[0].0, PathBuf::from("C:\\test\\a.txt"));
}

/// #2066 (PR#2067 review P1): If the job is aborted after the destination has been partially
/// created **inside** one item, that partially created item must be carried in the results. If
/// not, the partial duplicate would remain with no history pushed (`build_duplicate_record` does
/// not record when the results are empty), and the next `Z` would cancel the unrelated previous
/// operation.
///
/// The carried value must be **not the synthesized path but the actual id the FS returned as its
/// return value** (a sign that the attribution lies on the FS side; it is not pinned unless a
/// mutation that reverts to the synthesized path `join_child(dest_dir, new_name)` also turns the
/// test red). An implementation that does not push to `created` on abort leaves `items` empty and
/// turns the test red.
#[test]
fn duplicate_job_records_the_partial_product_of_a_cancelled_item() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_cancel_inside_duplicate_leaving_partial(true);
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_duplicate_items(
        vec![dup_item("C:\\test\\dir", "dir~1")],
        fs.clone(),
        None,
        Default::default(),
    );
    notifier.wait_for_completion(file_op::DUPLICATE_ITEM);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(
        completions[0].1,
        Err(crate::domain::error::AppError::OperationCancelled.to_string()),
        "the outcome remains an abort"
    );
    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos[0].as_ref().expect("the results must be carried");
    assert!(!info.clean, "aborted, so clean=false");
    assert_eq!(
        info.items,
        vec![(
            PathBuf::from("C:\\test\\dir"),
            PathBuf::from("mock-real-id:dir~1")
        )],
        "the actual id returned by the FS must be carried as the created item"
    );
}

/// #1427: When not a single item could be created, the first error is returned as is.
///
/// Rounding it into the form that lists names (`ItemsNotTransferred`) would make the failure of a
/// single duplicate coarser than it is now — the reason is the only clue, so it is not swallowed.
#[test]
fn duplicate_job_surfaces_the_original_error_when_nothing_was_created() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_error(PathBuf::from("C:\\test\\a.txt"), "boom".to_string());
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_duplicate_items(
        vec![dup_item("C:\\test\\a.txt", "a~1.txt")],
        fs.clone(),
        None,
        Default::default(),
    );
    notifier.wait_for_completion(file_op::DUPLICATE_ITEM);

    let completions = notifier.completions.lock().unwrap();
    let err = completions[0].1.as_ref().expect_err("fails with Err");
    assert!(
        err.contains("boom"),
        "the original error must be returned as is: {err}"
    );
    assert!(
        !err.contains(
            &crate::domain::error::AppError::ItemsNotTransferred(String::new()).to_string()
        ),
        "it must not be rounded into the form that lists names: {err}"
    );
}

/// #1427: If the targets are empty, nothing is submitted. If a job completed without touching a
/// single item, only the progress dialog and a re-enumeration would occur, and an empty record
/// would be pushed onto the history.
#[test]
fn duplicate_request_with_no_items_is_not_submitted() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    assert!(
        service
            .request_duplicate_items(vec![], fs.clone(), None, Default::default(),)
            .is_none()
    );
    assert!(fs.get_calls().is_empty());
}

/// Builds an item for submission from `(duplicate source, name to generate, duplicate
/// destination)` — unlike `dup_item`, the duplicate destination can be specified explicitly (to
/// create an item whose parent does not match the duplicate source, such as a duplicate from
/// search results, #2261).
fn dup_item_to(
    source: &str,
    new_name: &str,
    dest_dir: &str,
) -> crate::application::job_manager::DuplicateItem {
    let source = PathBuf::from(source);
    crate::application::job_manager::DuplicateItem {
        display_name: source.file_name().unwrap().to_string_lossy().into_owned(),
        source,
        new_name: new_name.to_string(),
        dest_dir: crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from(dest_dir)),
    }
}

/// #2261: Each item is duplicated to a different destination. In a mutation that reverts to the
/// implementation from when all items were passed together to a single `dest_dir`, the second
/// item is duplicated to the first item's destination and the test turns red.
#[test]
fn each_item_is_duplicated_into_its_own_dest_dir() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_duplicate_items(
        vec![
            dup_item_to("C:\\a\\x.txt", "x~1.txt", "C:\\a"),
            dup_item_to("C:\\b\\x.txt", "x~1.txt", "C:\\b"),
        ],
        fs.clone(),
        None,
        Default::default(),
    );
    notifier.wait_for_completion(file_op::DUPLICATE_ITEM);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 2);
    assert!(matches!(&calls[0], CallLog::DuplicateItem(s, d, n)
        if s == &PathBuf::from("C:\\a\\x.txt") && d == &PathBuf::from("C:\\a") && n == "x~1.txt"));
    assert!(matches!(&calls[1], CallLog::DuplicateItem(s, d, n)
        if s == &PathBuf::from("C:\\b\\x.txt") && d == &PathBuf::from("C:\\b") && n == "x~1.txt"));
}

/// An FS that declares a different `ResourceKey::Volume` for each first level of the destination
/// (`C:\a` / `C:\b`). `MockFileSystem` does not declare a `resource_key` (the default is `None` →
/// `Instance`, always folded into one), so this is a stand-in to create the same situation as the
/// real local FS dividing by volume.
struct PerTopSegmentVolumeFs(MockFileSystem);

impl FileSystem for PerTopSegmentVolumeFs {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.0.list_directory(path, sink, cancel)
    }
    fn exists(&self, path: &Path) -> bool {
        self.0.exists(path)
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.0.list_drives()
    }
    fn get_item(&self, path: &Path) -> Result<crate::domain::FileItem, AppError> {
        self.0.get_item(path)
    }
    fn resource_key(&self, path: &Path) -> Option<ResourceKey> {
        // A stand-in for a place whose volume cannot be resolved (subst, a junction target, etc.).
        if path.starts_with("C:\\unresolved") {
            return Some(ResourceKey::All);
        }
        let top: Vec<u16> = path
            .components()
            .take(3)
            .collect::<PathBuf>()
            .to_string_lossy()
            .encode_utf16()
            .collect();
        Some(ResourceKey::Volume(top))
    }
    fn as_writable(&self) -> Option<&dyn crate::domain::file_system::WritableFileSystem> {
        Some(&self.0)
    }
}

/// #2261: `resource_keys` includes both when there are multiple destinations, and does not contain
/// duplicates even when the same destination appears more than once. If reserved with the
/// duplicates left in, jobs that should hold the same resource key could wrongly run in parallel,
/// or conversely even unrelated resources could be serialized.
#[test]
fn resource_keys_cover_every_destination() {
    let fs: Arc<dyn FileSystem> = Arc::new(PerTopSegmentVolumeFs(MockFileSystem::new(vec![])));
    let job = DuplicateJob {
        items: vec![
            dup_item_to("C:\\a\\x.txt", "x~1.txt", "C:\\a"),
            dup_item_to("C:\\b\\x.txt", "x~1.txt", "C:\\b"),
            dup_item_to("C:\\b\\y.txt", "y~1.txt", "C:\\b"),
        ],
        probe_sources: Vec::new(),
        fs: fs.clone(),
        hwnd: None,
        acl: Default::default(),
    };
    let keys = job.resource_keys();
    assert_eq!(
        keys.len(),
        2,
        "it must be folded into keys for the 2 destinations: {keys:?}"
    );
    let expected_a =
        crate::domain::file_system::resource_key_of(fs.as_ref(), &PathBuf::from("C:\\a"));
    let expected_b =
        crate::domain::file_system::resource_key_of(fs.as_ref(), &PathBuf::from("C:\\b"));
    assert!(
        keys.iter()
            .any(|k| crate::application::job_manager::scheduler::conflicts(k, &expected_a)),
        "there is no key for C:\\a: {keys:?}"
    );
    assert!(
        keys.iter()
            .any(|k| crate::application::job_manager::scheduler::conflicts(k, &expected_b)),
        "there is no key for C:\\b: {keys:?}"
    );
}

/// #2261: If the volume of even one destination cannot be resolved (`All`), the whole job becomes
/// `All`. If duplicates are judged with `conflicts`, `All` conflicts with anything, so **if a
/// different key has already been put in, the `All` is discarded** and the job runs in parallel
/// with another job that uses the destination that could not be resolved (the form that
/// `transfer_keys` stepped on in a real run on 2026-09-13). The point is to put `All` at the
/// second or later position.
#[test]
fn resource_keys_fall_back_to_all_when_a_later_destination_is_unresolved() {
    let fs: Arc<dyn FileSystem> = Arc::new(PerTopSegmentVolumeFs(MockFileSystem::new(vec![])));
    let job = DuplicateJob {
        items: vec![
            dup_item_to("C:\\a\\x.txt", "x~1.txt", "C:\\a"),
            dup_item_to("C:\\unresolved\\y.txt", "y~1.txt", "C:\\unresolved"),
        ],
        probe_sources: Vec::new(),
        fs,
        hwnd: None,
        acl: Default::default(),
    };
    let keys = job.resource_keys();
    assert!(
        matches!(keys.as_slice(), [ResourceKey::All]),
        "if even one destination cannot be resolved, the whole job must be All: {keys:?}"
    );
}

/// #3465: a duplicate job asks the probes before duplicating and notes only the paths that are
/// certainly absent, owner decided by the probe's `item` (an item's `source`). Probes of the item
/// itself and of an unknown item are not asked; empty probes note nothing.
/// Fails when the probes are not put into `gone_sources` (empty), when a present path is noted,
/// when the item itself or an ownerless probe is noted, or when empty probes yield a row.
#[test]
fn duplicate_job_notes_probed_sources_that_are_gone() {
    let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\d\\F\\b.txt"]));
    let probe = |item: &str, path: &str| crate::application::job_manager::SourceProbe {
        item: PathBuf::from(item),
        path: PathBuf::from(path),
    };
    let run = |probes: Vec<crate::application::job_manager::SourceProbe>| {
        let token = std::sync::atomic::AtomicBool::new(false);
        let record = |_info: ProgressInfo| {};
        let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &record;
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: JobId::from_raw(0),
            progress,
            cancellation_token: &token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        DuplicateJob {
            items: vec![dup_item_to("C:\\d\\F", "F~1", "C:\\d")],
            probe_sources: probes,
            fs: fs.clone(),
            hwnd: None,
            acl: Default::default(),
        }
        .execute(&ctx)
        .expect("duplicate");
        let undo = ctx.transfer_undo.borrow();
        undo.as_ref()
            .expect("undo info")
            .gone_sources
            .iter()
            .map(|g| g.item.path.clone())
            .collect::<Vec<PathBuf>>()
    };

    let gone = run(vec![
        probe("C:\\d\\F", "C:\\d\\F\\a.txt"),
        probe("C:\\d\\F", "C:\\d\\F\\b.txt"),
        probe("C:\\d\\F", "C:\\d\\F"),
        probe("C:\\d\\other", "C:\\d\\other\\x.txt"),
    ]);
    assert_eq!(gone, vec![PathBuf::from("C:\\d\\F\\a.txt")]);
    assert!(run(Vec::new()).is_empty());
}

#[test]
fn test_request_compress_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let srcs = vec![PathBuf::from("C:\\src\\file1.txt")];
    // The destination's extension (`.zip`) and the chosen format (7z) are deliberately made to
    // differ, to confirm that the job carries **the format** (#866). If they matched, the test
    // would be green even if the two were mixed up.
    let dst = PathBuf::from("C:\\dst\\archive.zip");
    service.request_compress_items(
        srcs.clone(),
        fs.clone(),
        dst.clone(),
        fs.clone(),
        CompressOptions::new(
            ArchiveFormat::SevenZ,
            Some("hunter2".to_string()),
            CompressionLevel::default(),
        )
        .unwrap(),
    );

    notifier.wait_for_completion(file_op::COMPRESS_ITEMS);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::CompressItems(s, d, format, password, _level) => {
            assert_eq!(s, &srcs);
            assert_eq!(d, &dst);
            assert_eq!(*format, ArchiveFormat::SevenZ);
            // The key also travels through the job to the FS (#1650). Without checking this, even
            // if the job dropped the key, the test would be green with only "the compression ran".
            assert_eq!(password.as_deref(), Some("hunter2"));
        }
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::COMPRESS_ITEMS
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_extract_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let src = PathBuf::from("C:\\src\\archive.zip");
    let dst = PathBuf::from("C:\\dst");
    service.request_extract_items(
        src.clone(),
        fs.clone(),
        dst.clone(),
        fs.clone(),
        crate::domain::archive_format::ExtractOptions::default(),
    );

    notifier.wait_for_completion(file_op::EXTRACT_ITEMS);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::ExtractItems(s, d, _) => {
            assert_eq!(s, &src);
            assert_eq!(d, &dst);
        }
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::EXTRACT_ITEMS
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_create_file_resolves_unique_name() {
    // #1079: Resolving a unique name is done by the job (worker thread). If "New File" already
    // exists, it must be numbered to "New File (2)".
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\test\\New File"]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let parent_path = PathBuf::from("C:\\test");
    service.request_create_file(
        parent_path.clone(),
        "New File".to_string(),
        fs.clone(),
        None,
    );

    notifier.wait_for_completion(file_op::CREATE_FILE);

    let calls = fs.get_calls();
    let create_call = calls
        .iter()
        .find(|c| matches!(c, CallLog::CreateFile(_, _)));
    assert!(create_call.is_some());

    match create_call.unwrap() {
        CallLog::CreateFile(p, name) => {
            assert_eq!(p, &parent_path);
            assert_eq!(name, "New File (2)");
        }
        _ => panic!("Should not happen"),
    }
}

#[test]
fn test_request_empty_lists_no_call() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    // An empty list never submits a job (`request_*` rejects it synchronously before handing off
    // to the worker). There is nothing to wait for, so no synchronization is needed, but instead
    // "nothing was submitted" is pinned directly by the return value `None`. If only
    // `fs.get_calls()` being empty were checked, the test could be green merely because it read
    // before the worker ran, even if a job had been submitted.
    assert!(service.request_delete_items(vec![], None).is_none());
    assert!(
        service
            .request_copy_items(
                vec![],
                PathBuf::from("C:\\dst"),
                fs.clone(),
                None,
                Default::default(),
            )
            .is_none()
    );
    assert!(
        service
            .request_move_items(
                vec![],
                PathBuf::from("C:\\dst"),
                fs.clone(),
                None,
                Default::default(),
            )
            .is_none()
    );
    assert!(
        service
            .request_compress_items(
                vec![],
                fs.clone(),
                PathBuf::from("C:\\test.zip"),
                fs.clone(),
                CompressOptions::plain(ArchiveFormat::Zip),
            )
            .is_none()
    );

    let calls = fs.get_calls();
    // None of these should have resulted in a call to MockFileSystem
    assert!(
        calls.is_empty(),
        "Expected no calls for empty lists, but got {:?}",
        calls
    );
}

#[test]
fn test_job_manager_error_handling() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_should_fail(true);
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_create_dir(
        PathBuf::from("C:\\test"),
        "fail".to_string(),
        fs.clone(),
        None,
    );

    notifier.wait_for_completion(file_op::CREATE_DIR);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);

    // Check notification for error
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_err());
    assert_eq!(
        completions[0].1.as_ref().unwrap_err(),
        "Unknown error: Mock error: create_dir"
    );
}

#[test]
fn test_disk_full_error() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let target_path = PathBuf::from("C:\\test\\full_disk");
    fs.set_error(target_path.clone(), "Disk is full".to_string());

    service.request_create_dir(
        PathBuf::from("C:\\test"),
        "full_disk".to_string(),
        fs.clone(),
        None,
    );

    notifier.wait_for_completion(file_op::CREATE_DIR);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_err());
    assert_eq!(
        completions[0].1.as_ref().unwrap_err(),
        "Unknown error: Disk is full"
    );
}

#[test]
fn test_permission_denied_error() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let target_path = PathBuf::from("C:\\test\\protected");
    fs.set_error(target_path.clone(), "Permission denied".to_string());

    service.request_delete_items(local_sources(vec![target_path], &fs), None);

    notifier.wait_for_completion(file_op::DELETE_ITEMS);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_err());
    assert_eq!(
        completions[0].1.as_ref().unwrap_err(),
        "Unknown error: Permission denied"
    );
}

#[test]
fn test_path_too_long_error() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let long_name = "a".repeat(300);
    let long_path = PathBuf::from("C:\\test\\".to_string() + &long_name);
    fs.set_error(long_path.clone(), "Path too long".to_string());

    service.request_create_dir(PathBuf::from("C:\\test"), long_name, fs.clone(), None);

    notifier.wait_for_completion(file_op::CREATE_DIR);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_err());
    assert_eq!(
        completions[0].1.as_ref().unwrap_err(),
        "Unknown error: Path too long"
    );
}

#[test]
fn test_locked_file_error() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let locked_file = PathBuf::from("C:\\test\\locked.txt");
    fs.set_error(locked_file.clone(), "File is locked".to_string());

    service.request_delete_items(local_sources(vec![locked_file], &fs), None);

    notifier.wait_for_completion(file_op::DELETE_ITEMS);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_err());
    assert_eq!(
        completions[0].1.as_ref().unwrap_err(),
        "Unknown error: File is locked"
    );
}

#[test]
fn test_error_notification_op_types_for_critical_ops() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_should_fail(true);
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    // Rename error
    service.request_rename(
        PathBuf::from("C:\\old.txt"),
        "new.txt".to_string(),
        crate::domain::file_system::RenameIntent::NewName,
        fs.clone(),
        None,
    );

    // Copy error
    service.request_copy_items(
        local_sources(vec![PathBuf::from("C:\\src.txt")], &fs),
        PathBuf::from("C:\\dst"),
        fs.clone(),
        None,
        Default::default(),
    );

    // Move error
    service.request_move_items(
        local_sources(vec![PathBuf::from("C:\\src.txt")], &fs),
        PathBuf::from("C:\\dst"),
        fs.clone(),
        None,
        Default::default(),
    );

    // All 3 jobs are on the default Exclusive lane (a serial queue), so they complete in
    // submission order. To verify even the order of the notifications, it waits on the count
    // rather than on op_type.
    notifier.wait_for_completion_count(3);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 3);

    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::RENAME
    );
    assert!(completions[0].1.is_err());

    assert_eq!(
        completions[1].0,
        crate::application::job_manager::file_op::COPY_ITEMS
    );
    assert!(completions[1].1.is_err());

    assert_eq!(
        completions[2].0,
        crate::application::job_manager::file_op::MOVE_ITEMS
    );
    assert!(completions[2].1.is_err());
}

#[test]
fn test_cancellation_behavior() {
    use std::sync::atomic::{AtomicBool, Ordering};

    // A test job that signals the start of execution and spins until canceled. It lets the
    // cancellation be observed deterministically even under concurrent execution.
    struct SpinJob {
        started: Arc<AtomicBool>,
    }
    impl FileJob for SpinJob {
        fn op_type(&self) -> usize {
            crate::application::job_manager::file_op::DELETE_ITEMS
        }
        fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
            self.started.store(true, Ordering::SeqCst);
            while !ctx.cancellation_token.load(Ordering::Relaxed) {
                std::thread::yield_now();
            }
            Err(AppError::OperationCancelled)
        }

        fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
            None
        }
    }

    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let started = Arc::new(AtomicBool::new(false));
    let id = service.submit(Box::new(SpinJob {
        started: started.clone(),
    }));

    // Waits until the job starts executing (until the Exclusive worker picks it up).
    while !started.load(Ordering::SeqCst) {
        std::thread::yield_now();
    }

    // Cancels the running job by specifying its JobId.
    service.request_cancel(id);

    // Waits until the completion notification is recorded.
    // (The registry removal happens before notify_complete, so once the notification has arrived,
    //  job_status reliably returns `None`.)
    let mut waited = 0;
    loop {
        if notifier.completions.lock().unwrap().len() == 1 {
            break;
        }
        if waited >= 2000 {
            break;
        }
        thread::sleep(Duration::from_millis(1));
        waited += 1;
    }

    // A job that has completed (canceled) is removed from the registry (#450).
    assert_eq!(service.job_status(id), None);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    // OperationCancelled is recorded as is as an Err by notify_complete.
    assert!(completions[0].1.is_err());
}
