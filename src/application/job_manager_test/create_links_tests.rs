//! The link creation job (`CreateLinksJob`, #1342).
//!
//! Checks that the way `LinkMode` is lowered to `LinkKind`, the conflict resolution
//! (`ConflictResolver`), cancellation and the results (`TransferUndoInfo`) reach the FS's
//! `create_link` correctly, from the submission entry point (`request_create_links`) through the
//! job.

use super::super::*;
use crate::domain::job_ui::OverwriteChoice;
use crate::domain::link::{LinkKind, LinkMode};
use crate::domain::timestamp_tolerance::TimestampTolerance;
use crate::tests::mocks::file_system_mock::GetItemStep;
use crate::tests::mocks::{
    CallLog, CapturingFileOperationNotifier, FixedChoiceDelegate, MockFileSystem,
};
use std::path::PathBuf;
use std::sync::Arc;

/// Builds a `TransferSource` from a sequence of `(path, name)`. All items are on the same FS.
fn sources(fs: &Arc<MockFileSystem>, paths: &[(&str, &str)]) -> Vec<TransferSource> {
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let (ps, names): (Vec<PathBuf>, Vec<String>) = paths
        .iter()
        .map(|(p, n)| (PathBuf::from(p), n.to_string()))
        .unzip();
    TransferSource::all_from(ps, names, &fs_dyn)
}

/// Builds a `JobManager` with a UI delegate that returns a fixed overwrite choice. In tests where
/// no conflict occurs, `choice` is never read.
fn manager(choice: OverwriteChoice) -> (JobManager, Arc<CapturingFileOperationNotifier>) {
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let ui: Arc<dyn crate::domain::job_ui::JobUiDelegate> = Arc::new(FixedChoiceDelegate(choice));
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
    (mgr, notifier)
}

/// Extracts only `CallLog::CreateLink`, in the order recorded.
fn create_link_calls(calls: &[CallLog]) -> Vec<&CallLog> {
    calls
        .iter()
        .filter(|c| matches!(c, CallLog::CreateLink(..)))
        .collect()
}

#[test]
fn hard_or_junction_mode_dispatches_by_kind() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.dir_paths
        .lock()
        .unwrap()
        .push(PathBuf::from("C:\\src\\dir"));
    let items = sources(&fs, &[("C:\\src\\a.txt", "a.txt"), ("C:\\src\\dir", "dir")]);

    let (mgr, notifier) = manager(OverwriteChoice::Cancel);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    let links = create_link_calls(&calls);
    assert_eq!(
        links,
        vec![
            &CallLog::CreateLink(
                PathBuf::from("C:\\dst"),
                "a.txt".to_string(),
                PathBuf::from("C:\\src\\a.txt"),
                LinkKind::Hard,
            ),
            &CallLog::CreateLink(
                PathBuf::from("C:\\dst"),
                "dir".to_string(),
                PathBuf::from("C:\\src\\dir"),
                LinkKind::Junction,
            ),
        ],
        "a file must arrive as Hard and a folder as Junction, in this order"
    );

    let completions = notifier.completions.lock().unwrap();
    assert!(matches!(
        completions.last(),
        Some((op, Ok(()))) if *op == file_op::CREATE_LINKS
    ));

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .unwrap()
        .as_ref()
        .expect("the results must have been written");
    assert_eq!(
        info.items,
        vec![
            (
                PathBuf::from("C:\\src\\a.txt"),
                PathBuf::from("C:\\dst\\a.txt")
            ),
            (PathBuf::from("C:\\src\\dir"), PathBuf::from("C:\\dst\\dir")),
        ]
    );
    assert!(info.clean);
    assert!(!info.overwrote);
}

#[test]
fn symbolic_mode_carries_the_relative_flag() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let items = sources(&fs, &[("C:\\src\\a.txt", "a.txt")]);

    let (mgr, notifier) = manager(OverwriteChoice::Cancel);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::Symbolic { relative: true },
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    let links = create_link_calls(&calls);
    assert_eq!(
        links,
        vec![&CallLog::CreateLink(
            PathBuf::from("C:\\dst"),
            "a.txt".to_string(),
            PathBuf::from("C:\\src\\a.txt"),
            LinkKind::Symbolic { relative: true },
        )]
    );
}

#[test]
fn a_dest_name_overrides_the_source_name() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let items: Vec<TransferSource> = sources(&fs, &[("C:\\src\\a.txt", "a.txt")])
        .into_iter()
        .map(|s| s.with_new_name("renamed.txt").expect("creatable name"))
        .collect();

    let (mgr, notifier) = manager(OverwriteChoice::Cancel);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    let links = create_link_calls(&calls);
    assert_eq!(
        links,
        vec![&CallLog::CreateLink(
            PathBuf::from("C:\\dst"),
            "renamed.txt".to_string(),
            PathBuf::from("C:\\src\\a.txt"),
            LinkKind::Hard,
        )]
    );
}

#[test]
fn a_conflict_asks_the_resolver_and_keep_both_renames() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
    let items = sources(&fs, &[("C:\\src\\a.txt", "a.txt")]);

    let (mgr, notifier) = manager(OverwriteChoice::KeepBoth);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    let links = create_link_calls(&calls);
    assert_eq!(
        links,
        vec![&CallLog::CreateLink(
            PathBuf::from("C:\\dst"),
            "a~1.txt".to_string(),
            PathBuf::from("C:\\src\\a.txt"),
            LinkKind::Hard,
        )]
    );

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .unwrap()
        .as_ref()
        .expect("the results must have been written");
    assert!(info.clean);
}

#[test]
fn skip_leaves_the_item_out_of_the_undo_info() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
    let items = sources(
        &fs,
        &[("C:\\src\\a.txt", "a.txt"), ("C:\\src\\b.txt", "b.txt")],
    );

    let (mgr, notifier) = manager(OverwriteChoice::Skip);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    let links = create_link_calls(&calls);
    assert_eq!(
        links,
        vec![&CallLog::CreateLink(
            PathBuf::from("C:\\dst"),
            "b.txt".to_string(),
            PathBuf::from("C:\\src\\b.txt"),
            LinkKind::Hard,
        )],
        "the conflicting a.txt must be skipped and only b.txt created"
    );

    let completions = notifier.completions.lock().unwrap();
    assert!(matches!(
        completions.last(),
        Some((op, Ok(()))) if *op == file_op::CREATE_LINKS
    ));

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .unwrap()
        .as_ref()
        .expect("the results must have been written");
    assert_eq!(info.items.len(), 1);
    assert!(info.clean);
}

#[test]
fn cancel_stops_and_still_reports_created_items() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
    // b.txt (no conflict) comes first, then a.txt (conflict → Cancel).
    let items = sources(
        &fs,
        &[("C:\\src\\b.txt", "b.txt"), ("C:\\src\\a.txt", "a.txt")],
    );

    let (mgr, notifier) = manager(OverwriteChoice::Cancel);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    let links = create_link_calls(&calls);
    assert_eq!(
        links,
        vec![&CallLog::CreateLink(
            PathBuf::from("C:\\dst"),
            "b.txt".to_string(),
            PathBuf::from("C:\\src\\b.txt"),
            LinkKind::Hard,
        )]
    );

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(
        completions.last().map(|(op, res)| (*op, res.clone())),
        Some((
            file_op::CREATE_LINKS,
            Err(crate::domain::error::AppError::OperationCancelled.to_string())
        ))
    );

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .unwrap()
        .as_ref()
        .expect("the results must have been written");
    assert_eq!(info.items.len(), 1);
    assert!(!info.clean);
}

/// An overwrite replacement goes in the order **set aside → create → delete the set-aside** (PR#2095
/// review P1).
///
/// With an order that deletes the existing item first, a failure of `create_link` (insufficient
/// privilege, a different volume, I/O) would mean "just by choosing overwrite, the existing item
/// is gone and nothing remains at the destination". Here the call order itself is pinned.
#[test]
fn an_overwrite_replaces_the_file_and_marks_the_undo_info_unclean() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
    let items = sources(&fs, &[("C:\\src\\a.txt", "a.txt")]);

    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    let rename_index = calls
        .iter()
        .position(|c| matches!(c, CallLog::RenameWithoutElevation(..)))
        .expect("the rename that sets the existing item aside under a temp name must be called");
    let link_index = calls
        .iter()
        .position(|c| matches!(c, CallLog::CreateLink(..)))
        .expect("CreateLink must be called");
    let delete_index = calls
        .iter()
        .position(|c| matches!(c, CallLog::DeletePermanentlyWithoutElevation(_)))
        .expect("DeletePermanentlyWithoutElevation, which deletes the set-aside, must be called");
    assert!(
        rename_index < link_index && link_index < delete_index,
        "the order must be set aside → create → delete the set-aside: {calls:?}"
    );
    assert_eq!(
        calls[rename_index],
        CallLog::RenameWithoutElevation(
            PathBuf::from("C:\\dst\\a.txt"),
            "a.txt.replaced".to_string()
        )
    );
    assert_eq!(
        calls[delete_index],
        CallLog::DeletePermanentlyWithoutElevation(vec![PathBuf::from("C:\\dst\\a.txt.replaced")]),
        "what is deleted is the item that was set aside, not the link that was created"
    );

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .unwrap()
        .as_ref()
        .expect("the results must have been written");
    assert!(info.overwrote);
    assert!(!info.clean);
}

/// If creating the link fails, the existing item that was set aside is restored to its original
/// name (PR#2095 review P1).
#[test]
fn a_failed_replacement_restores_the_existing_item() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
    fs.errors.lock().unwrap().insert(
        PathBuf::from("C:\\src\\a.txt"),
        "privilege not held".to_string(),
    );
    let items = sources(&fs, &[("C:\\src\\a.txt", "a.txt")]);

    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::Symbolic { relative: false },
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    let renames: Vec<&CallLog> = calls
        .iter()
        .filter(|c| matches!(c, CallLog::RenameWithoutElevation(..)))
        .collect();
    assert_eq!(
        renames,
        vec![
            &CallLog::RenameWithoutElevation(
                PathBuf::from("C:\\dst\\a.txt"),
                "a.txt.replaced".to_string()
            ),
            &CallLog::RenameWithoutElevation(
                PathBuf::from("C:\\dst\\a.txt.replaced"),
                "a.txt".to_string()
            ),
        ],
        "the existing item must be set aside and then restored to its original name: {calls:?}"
    );
    assert!(
        !calls.iter().any(|c| matches!(
            c,
            CallLog::DeleteItemsPermanently(_)
                | CallLog::DeletePermanentlyWithoutElevation(_)
                | CallLog::RemoveEmptyDir(_)
        )),
        "something was deleted even though the creation failed: {calls:?}"
    );
    let completions = notifier.completions.lock().unwrap();
    match completions.last() {
        Some((_, Err(message))) => assert!(
            message.contains("privilege not held") && !message.starts_with("Could not put"),
            "if the restore succeeded, the original failure is returned as is (not wrapped): {message}"
        ),
        other => panic!("it must end in failure: {other:?}"),
    }
    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .cloned()
        .flatten()
        .expect("the results are recorded whether it succeeds or not");
    assert!(info.items.is_empty());
    assert!(
        !info.overwrote,
        "nothing was replaced, so it is not counted as an overwrite either"
    );
}

/// If the restore fails, the failure is returned with **the name under which the existing item
/// remains** attached to the original failure (#2359).
///
/// Previously a restore failure was only logged, and all that reached the user was the original
/// failure (the creation failure / the existing item could not be deleted) — there was no way to
/// learn that their own file had turned into `a.txt.replaced`. Both of the two entry points of
/// the rollback (the creation failure and the existing item not being deletable) are measured.
#[test]
fn a_failed_restore_reports_where_the_existing_was_kept() {
    for remove_fails in [false, true] {
        let (existing, backup) = if remove_fails {
            ("C:\\dst\\dir", "C:\\dst\\dir.replaced")
        } else {
            ("C:\\dst\\a.txt", "C:\\dst\\a.txt.replaced")
        };
        let fs = Arc::new(MockFileSystem::new(vec![existing]));
        let items = if remove_fails {
            fs.dir_paths.lock().unwrap().push(PathBuf::from(existing));
            fs.dir_paths
                .lock()
                .unwrap()
                .push(PathBuf::from("C:\\src\\dir"));
            // Creation goes through, and it is made to fail at the step that deletes the set-aside
            // (a non-empty folder).
            fs.set_nonempty_dir(PathBuf::from(backup));
            sources(&fs, &[("C:\\src\\dir", "dir")])
        } else {
            fs.errors.lock().unwrap().insert(
                PathBuf::from("C:\\src\\a.txt"),
                "privilege not held".to_string(),
            );
            sources(&fs, &[("C:\\src\\a.txt", "a.txt")])
        };
        // Makes the restoring rename (set-aside name → original name) fail.
        fs.errors
            .lock()
            .unwrap()
            .insert(PathBuf::from(backup), "name is taken".to_string());

        let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
        let dest_fs: Arc<dyn FileSystem> = fs.clone();
        mgr.request_create_links(
            items,
            PathBuf::from("C:\\dst"),
            dest_fs,
            LinkMode::HardOrJunction,
            None,
            TimestampTolerance::default(),
        );
        notifier.wait_for_completion(file_op::CREATE_LINKS);

        let completions = notifier.completions.lock().unwrap();
        let message = match completions.last() {
            Some((_, Err(message))) => message.clone(),
            other => panic!("it must end in failure (remove_fails={remove_fails}): {other:?}"),
        };
        let expected = if remove_fails {
            "Could not put dir back; it was kept as dir.replaced"
        } else {
            "Could not put a.txt back; it was kept as a.txt.replaced: "
        };
        assert!(
            message.starts_with(expected),
            "the name under which the existing item remained must be reported (remove_fails={remove_fails}): {message}"
        );
        let cause = if remove_fails {
            "not empty"
        } else {
            "privilege not held"
        };
        assert!(
            message.contains(cause),
            "the original failure must not be dropped either (remove_fails={remove_fails}): {message}"
        );
    }
}

/// If the link created is not deletable during the rollback, that link is **recorded in the
/// results even on failure** (#2362).
///
/// When the existing item cannot be deleted (in use) and the link created cannot be deleted either
/// (an ACL under which creating is possible but deleting is not; measured in
/// `elevation_probe::probe_link_replace_both_deletes_fail`), the link remains under the original
/// name. Previously there was a single return value, so this link could not be handed back to the
/// caller, and a link that cannot be undone was left behind. The opposite direction (recording
/// what must not be recorded) is measured in the same test:
///
/// - The link could be deleted but the restore failed: there is no link under the original name.
/// - The deletion of the link returned `Err` but the restore succeeded: an `Err` from deletion
///   does not mean it is not gone (a shell failure is returned before the check of what remains).
///   If the restore succeeded, what is under that name is **the user's existing item**, and
///   recording it would make Undo send the existing item to the Recycle Bin (self-review M1).
#[test]
fn a_link_left_by_a_failed_rollback_is_recorded_for_undo() {
    for (link_removal_fails, restore_fails) in [(true, true), (false, true), (true, false)] {
        let label =
            format!("link_removal_fails={link_removal_fails}, restore_fails={restore_fails}");
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
        let backup = PathBuf::from("C:\\dst\\a.txt.replaced");
        if restore_fails {
            // Makes both the deletion of the set-aside and the restoring rename fail. The mock does
            // not simulate a name being occupied, so the case where the link blocks the original
            // name and the restore fails is also expressed by this setup.
            fs.set_error(backup, "in use".to_string());
        } else {
            // Makes only the deletion of the set-aside fail, and lets the restore through.
            fs.set_permanent_delete_error(backup, "in use".to_string());
        }
        if link_removal_fails {
            fs.set_permanent_delete_error(
                PathBuf::from("C:\\dst\\a.txt"),
                "access denied".to_string(),
            );
        }
        // A link that remains is recorded only after being matched against the note taken right
        // after creation (the matching is in `a_surviving_link_is_matched_against_what_was_created`).
        // Here it is the form in which the same link remained.
        {
            use crate::tests::mocks::GetItemStep::Created;
            let at = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(2);
            fs.script_get_item(
                PathBuf::from("C:\\dst\\a.txt"),
                vec![Created(at), Created(at), Created(at)],
            );
        }
        let items = sources(&fs, &[("C:\\src\\a.txt", "a.txt")]);

        let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
        let dest_fs: Arc<dyn FileSystem> = fs.clone();
        mgr.request_create_links(
            items,
            PathBuf::from("C:\\dst"),
            dest_fs,
            LinkMode::Symbolic { relative: false },
            None,
            TimestampTolerance::default(),
        );
        notifier.wait_for_completion(file_op::CREATE_LINKS);

        let completions = notifier.completions.lock().unwrap();
        match completions.last() {
            Some((_, Err(message))) => {
                assert_eq!(
                    message.starts_with("Could not put a.txt back; it was kept as a.txt.replaced"),
                    restore_fails,
                    "the name under which the existing item remained must be reported only when the restore failed ({label}): {message}"
                );
                // Only when it is recorded in the results, the message also states that the link
                // remains under the original name and why it could not be deleted (#2365). It does
                // not say "can be removed with Undo" when it is not recorded.
                let left = link_removal_fails && restore_fails;
                assert_eq!(
                    message.contains("the created link is left under the original name"),
                    left,
                    "the remaining link must be reported only when it is recorded in the results ({label}): {message}"
                );
                assert_eq!(
                    message.contains("access denied"),
                    left,
                    "the reason the link could not be deleted must also be included ({label}): {message}"
                );
            }
            other => panic!("it must end in failure ({label}): {other:?}"),
        }
        let undos = notifier.transfer_undos.lock().unwrap();
        let info = undos
            .last()
            .cloned()
            .flatten()
            .expect("the results are recorded whether it succeeds or not");
        let expected: Vec<(PathBuf, PathBuf)> = if link_removal_fails && restore_fails {
            vec![(
                PathBuf::from("C:\\src\\a.txt"),
                PathBuf::from("C:\\dst\\a.txt"),
            )]
        } else {
            Vec::new()
        };
        assert_eq!(
            info.items, expected,
            "only the link that remained must be recorded in the results ({label})"
        );
        assert!(
            !info.overwrote,
            "the existing item remains under a temporary name, so it is not counted as an overwrite"
        );
        assert!(!info.clean);
    }
}

/// Even in a job where the replacement succeeded for an earlier item, a link that remained for a
/// later item **says "can be removed with Undo"** (#2380. In #2365 it was not promised because the
/// whole Undo record became `Opaque`).
///
/// The history removes only the replaced link (a.txt in `links.overwritten`) from the record
/// (`undo_controller::build_link_record`), and the remaining link (b.txt) can be removed with
/// Undo. The remaining link does not enter the list of replaced links.
#[test]
fn a_left_link_is_promised_to_undo_even_after_an_earlier_replacement() {
    let fs = Arc::new(MockFileSystem::new(vec![
        "C:\\dst\\a.txt",
        "C:\\dst\\b.txt",
    ]));
    // For a.txt the replacement goes through. For b.txt the deletion of the set-aside, the restore
    // and the removal of the link all fail.
    fs.set_error(
        PathBuf::from("C:\\dst\\b.txt.replaced"),
        "in use".to_string(),
    );
    fs.set_permanent_delete_error(PathBuf::from("C:\\dst\\b.txt"), "access denied".to_string());
    {
        use crate::tests::mocks::GetItemStep::Created;
        let at = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(2);
        fs.script_get_item(
            PathBuf::from("C:\\dst\\b.txt"),
            vec![Created(at), Created(at), Created(at)],
        );
    }
    let items = sources(
        &fs,
        &[("C:\\src\\a.txt", "a.txt"), ("C:\\src\\b.txt", "b.txt")],
    );

    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::Symbolic { relative: false },
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let completions = notifier.completions.lock().unwrap();
    let message = match completions.last() {
        Some((_, Err(message))) => message.clone(),
        other => panic!("it must end in failure: {other:?}"),
    };
    assert!(
        message.starts_with("Could not put b.txt back; it was kept as b.txt.replaced")
            && message.contains("the created link is left under the original name")
            && message.contains("access denied"),
        "the remaining link and the reason must be reported: {message}"
    );
    assert!(
        message.contains("undo removes it"),
        "the remaining link enters the history, so it must be promised that Undo can remove it: {message}"
    );
    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .cloned()
        .flatten()
        .expect("the results are recorded whether it succeeds or not");
    assert!(
        info.overwrote,
        "precondition: an overwrite occurred for the earlier item"
    );
    assert_eq!(
        info.items.len(),
        2,
        "precondition: the remaining link is also recorded in the results"
    );
    assert_eq!(
        info.links.overwritten,
        vec![PathBuf::from("C:\\dst\\a.txt")],
        "only the replaced link is in overwritten (the remaining link is not included)"
    );
}

/// Only the replaced link goes into `links.overwritten`, and a newly created link does not (#2380).
#[test]
fn a_mixed_job_reports_only_the_replaced_links_as_overwritten() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
    let items = sources(
        &fs,
        &[("C:\\src\\a.txt", "a.txt"), ("C:\\src\\b.txt", "b.txt")],
    );

    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .unwrap()
        .as_ref()
        .expect("the results must have been written");
    assert_eq!(info.items.len(), 2);
    assert!(info.overwrote);
    assert_eq!(
        info.links.overwritten,
        vec![PathBuf::from("C:\\dst\\a.txt")],
        "only the replaced a.txt. The newly created b.txt is not included"
    );
}

/// Even if two sources with the same name are selected and the second replaces a link that this job
/// itself created, it is not counted as an overwrite that cannot be undone (#2380). All that was
/// lost is a link it created itself, and deleting the link that exists now restores the original
/// state.
#[test]
fn replacing_a_link_made_by_the_same_job_is_not_reported_as_overwritten() {
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    // The mock's `create_link` does not add an item and the second does not conflict, so this is
    // measured on a real FS.
    let dir = tempfile::tempdir().expect("temp dir");
    let (src1, src2, dst_dir) = (
        dir.path().join("src1"),
        dir.path().join("src2"),
        dir.path().join("dst"),
    );
    for d in [&src1, &src2, &dst_dir] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(src1.join("a.txt"), b"one").unwrap();
    std::fs::write(src2.join("a.txt"), b"two").unwrap();

    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let items = TransferSource::all_from(
        vec![src1.join("a.txt"), src2.join("a.txt")],
        vec!["a.txt".to_string(), "a.txt".to_string()],
        &fs,
    );
    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    mgr.request_create_links(
        items,
        dst_dir.clone(),
        fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);
    assert_eq!(
        std::fs::read(dst_dir.join("a.txt")).unwrap(),
        b"two",
        "precondition: the second link replaces the first"
    );

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .unwrap()
        .as_ref()
        .expect("the results must have been written");
    assert!(
        info.overwrote,
        "precondition: the second replaces the first's link"
    );
    assert_eq!(info.items.len(), 2);
    assert!(
        info.links.overwritten.is_empty(),
        "replacing its own link is not counted as an overwrite: {:?}",
        info.links.overwritten
    );
}

/// A link that remained during a Redo also **does not say "can be removed with Undo"** (#2365,
/// PR#2378 review P2).
///
/// A failed Redo only puts the record back on the redo side
/// (`undo_controller::split_history_outcome`), so the remaining link does not enter the Undo
/// history. The same holds for the first item, where no overwrite occurred. It also measures that
/// the promise is made for a normal creation with the same setup (the control).
#[test]
fn a_left_link_from_a_failed_redo_is_not_promised_to_undo() {
    for redo in [false, true] {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
        fs.set_error(
            PathBuf::from("C:\\dst\\a.txt.replaced"),
            "in use".to_string(),
        );
        fs.set_permanent_delete_error(PathBuf::from("C:\\dst\\a.txt"), "access denied".to_string());
        {
            use crate::tests::mocks::GetItemStep::Created;
            let at = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(2);
            fs.script_get_item(
                PathBuf::from("C:\\dst\\a.txt"),
                vec![Created(at), Created(at), Created(at)],
            );
        }
        let items = sources(&fs, &[("C:\\src\\a.txt", "a.txt")]);

        let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
        let dest_fs: Arc<dyn FileSystem> = fs.clone();
        let mode = LinkMode::Symbolic { relative: false };
        if redo {
            mgr.request_redo_create_links(items, PathBuf::from("C:\\dst"), dest_fs, mode);
        } else {
            mgr.request_create_links(
                items,
                PathBuf::from("C:\\dst"),
                dest_fs,
                mode,
                None,
                TimestampTolerance::default(),
            );
        }
        notifier.wait_for_completion(file_op::CREATE_LINKS);

        let completions = notifier.completions.lock().unwrap();
        let message = match completions.last() {
            Some((_, Err(message))) => message.clone(),
            other => panic!("it must end in failure (redo={redo}): {other:?}"),
        };
        assert!(
            message.contains("the created link is left under the original name"),
            "the remaining link must be reported (redo={redo}): {message}"
        );
        assert_eq!(
            message.contains("undo removes it"),
            !redo,
            "Undo is promised only for a normal creation that enters the history (redo={redo}): {message}"
        );
    }
}

/// When both the removal and the restore fail, whether what is under the original name is **the
/// link that was created itself** is matched against the note taken right after creation before
/// it is recorded in the results (#2362, PR#2364 review P2×2).
///
/// - It had been replaced by a different item (even with an `Err` from deletion it was in fact
///   gone, and another process created something under the same name) → not recorded. Recording
///   it would make Undo send someone else's item to the Recycle Bin.
/// - Definitely absent → not recorded.
/// - The lookup failed (an SMB outage, etc.) → **recorded** if there is a note taken right after
///   creation (#2369). The note is carried in `links.identities` and matched again at Undo time.
///   The wording is "may remain".
/// - No note could be taken × the lookup failed → identity cannot be shown, so **not recorded**
///   (PR#2364 re-review). Undo does not re-match the recorded path, so recording it without a
///   note would delete someone else's item if it had been replaced by a different item of the
///   same name.
/// - No note × replaced by a different item (named in the re-review) is not recorded either.
#[test]
fn a_surviving_link_is_matched_against_what_was_created() {
    use crate::tests::mocks::GetItemStep::{Created, Fail, NotFound};
    use std::time::{Duration, SystemTime};
    let at = |s: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
    // `get_item` on `C:\dst\a.txt` is called 3 times: the existing item for the conflict check, the
    // note taken right after creation, and the matching after the removal failed. The shape of
    // the record: `None` is not recorded, `Some(true)` is recorded because it could be matched,
    // and `Some(false)` is recorded because there is a note although it cannot be judged (#2369).
    let cases = [
        (
            "the same link",
            vec![Created(at(1)), Created(at(2)), Created(at(2))],
            Some(true),
        ),
        (
            "replaced",
            vec![Created(at(1)), Created(at(2)), Created(at(3))],
            None,
        ),
        (
            "definitely absent",
            vec![Created(at(1)), Created(at(2)), NotFound],
            None,
        ),
        (
            "the lookup failed",
            vec![Created(at(1)), Created(at(2)), Fail("network".into())],
            Some(false),
        ),
        (
            "no note × the lookup failed",
            vec![
                Created(at(1)),
                Fail("network".into()),
                Fail("network".into()),
            ],
            None,
        ),
        (
            "no note × replaced by a different item",
            vec![Created(at(1)), Fail("network".into()), Created(at(3))],
            None,
        ),
        (
            // From the 2nd call on, the setup runs out and a default item (with neither creation
            // nor modification time) is returned. Items without a timestamp are no basis for
            // identity even if they look identical.
            "neither the note nor the current item has a timestamp",
            vec![Created(at(1))],
            None,
        ),
    ];
    for (label, steps, recorded) in cases {
        let identity_at_2 = {
            let probe = MockFileSystem::new(vec![]);
            probe.script_get_item(PathBuf::from("C:\\dst\\a.txt"), vec![Created(at(2))]);
            crate::domain::link::LinkIdentity::of(
                &probe.get_item(&PathBuf::from("C:\\dst\\a.txt")).unwrap(),
            )
            .expect("a note can be taken from an item that has a timestamp")
        };
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
        fs.set_error(
            PathBuf::from("C:\\dst\\a.txt.replaced"),
            "in use".to_string(),
        );
        fs.set_permanent_delete_error(PathBuf::from("C:\\dst\\a.txt"), "access denied".to_string());
        fs.script_get_item(PathBuf::from("C:\\dst\\a.txt"), steps);
        let items = sources(&fs, &[("C:\\src\\a.txt", "a.txt")]);

        let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
        let dest_fs: Arc<dyn FileSystem> = fs.clone();
        mgr.request_create_links(
            items,
            PathBuf::from("C:\\dst"),
            dest_fs,
            LinkMode::Symbolic { relative: false },
            None,
            TimestampTolerance::default(),
        );
        notifier.wait_for_completion(file_op::CREATE_LINKS);

        let remaining = fs
            .get_item_script
            .lock()
            .unwrap()
            .get(&PathBuf::from("C:\\dst\\a.txt"))
            .map_or(0, |q| q.len());
        assert_eq!(
            remaining, 0,
            "all the lookups that were set up must be used ({label})"
        );
        // The remaining-link wording in the message is shown under the same condition as the results
        // (#2365). If a link that could not be matched and was not recorded were described as
        // "can be removed with Undo", the user would look for an Undo that cannot remove it.
        match notifier.completions.lock().unwrap().last() {
            Some((_, Err(message))) => {
                assert_eq!(
                    message.contains("the created link is left under the original name"),
                    recorded == Some(true),
                    "{label}: {message}"
                );
                assert_eq!(
                    message.contains("the created link may be left under the original name"),
                    recorded == Some(false),
                    "{label}: {message}"
                );
            }
            other => panic!("it must end in failure ({label}): {other:?}"),
        }
        let undos = notifier.transfer_undos.lock().unwrap();
        let info = undos
            .last()
            .cloned()
            .flatten()
            .expect("the results are recorded whether it succeeds or not");
        let expected: Vec<(PathBuf, PathBuf)> = if recorded.is_some() {
            vec![(
                PathBuf::from("C:\\src\\a.txt"),
                PathBuf::from("C:\\dst\\a.txt"),
            )]
        } else {
            Vec::new()
        };
        assert_eq!(info.items, expected, "{label}");
        let expected_identities: std::collections::HashMap<_, _> = if recorded.is_some() {
            [(PathBuf::from("C:\\dst\\a.txt"), identity_at_2)].into()
        } else {
            std::collections::HashMap::new()
        };
        assert_eq!(info.links.identities, expected_identities, "{label}");
    }
}

/// When a link at the same path is recreated from a source with the same name and the note for the
/// later link could not be taken, the note for the earlier link is not kept (#2380, PR#2400 P2).
/// If it were kept, Undo's matching would judge the link that exists now as "replaced" and drop
/// it from the history without deleting it.
#[test]
fn a_later_link_without_identity_drops_the_earlier_identity_of_the_same_path() {
    use crate::tests::mocks::GetItemStep::{Created, Fail};
    use std::time::{Duration, SystemTime};
    let at = |s: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(s);

    // The mock's `create_link` does not add an item, so a.txt is placed as existing in order to
    // make the second one conflict as well.
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
    // First: the existing item for the conflict check and the note taken right after creation.
    // Second: the existing item for the conflict check (the first link) and the failure of the
    // note.
    fs.script_get_item(
        PathBuf::from("C:\\dst\\a.txt"),
        vec![
            Created(at(1)),
            Created(at(2)),
            Created(at(2)),
            Fail("network".into()),
        ],
    );
    let items = sources(
        &fs,
        &[("C:\\src1\\a.txt", "a.txt"), ("C:\\src2\\a.txt", "a.txt")],
    );

    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::Symbolic { relative: false },
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .cloned()
        .flatten()
        .expect("the results are recorded");
    assert_eq!(info.items.len(), 2, "precondition: both could be created");
    assert!(
        !info
            .links
            .identities
            .contains_key(&PathBuf::from("C:\\dst\\a.txt")),
        "if the note for the later link cannot be taken, the note for the earlier link is not kept either: {:?}",
        info.links.identities
    );
}

/// A link that was created carries the note taken right after creation in the results
/// (`links.identities`), whether it was Fresh or a successful Replace (#2369). A link whose note
/// could not be taken has no key (its identity cannot be verified at Undo time).
#[test]
fn created_links_carry_their_identity() {
    use crate::tests::mocks::GetItemStep::{Created, Fail};
    use std::time::{Duration, SystemTime};
    let at = |s: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
    let identity = |path: &str, t: SystemTime| {
        let probe = MockFileSystem::new(vec![]);
        probe.script_get_item(PathBuf::from(path), vec![Created(t)]);
        crate::domain::link::LinkIdentity::of(&probe.get_item(&PathBuf::from(path)).unwrap())
            .expect("a note can be taken from an item that has a timestamp")
    };

    // a.txt exists (Replace, success), b.txt does not (Fresh), and c.txt does not (Fresh, no note
    // can be taken).
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
    // a.txt: the existing item for the conflict check and the note taken right after creation.
    fs.script_get_item(
        PathBuf::from("C:\\dst\\a.txt"),
        vec![Created(at(1)), Created(at(2))],
    );
    fs.script_get_item(PathBuf::from("C:\\dst\\b.txt"), vec![Created(at(3))]);
    fs.script_get_item(
        PathBuf::from("C:\\dst\\c.txt"),
        vec![Fail("network".into())],
    );
    let items = sources(
        &fs,
        &[
            ("C:\\src\\a.txt", "a.txt"),
            ("C:\\src\\b.txt", "b.txt"),
            ("C:\\src\\c.txt", "c.txt"),
        ],
    );

    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::Symbolic { relative: false },
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .cloned()
        .flatten()
        .expect("the results are recorded");
    assert_eq!(info.items.len(), 3);
    let expected: std::collections::HashMap<_, _> = [
        (
            PathBuf::from("C:\\dst\\a.txt"),
            identity("C:\\dst\\a.txt", at(2)),
        ),
        (
            PathBuf::from("C:\\dst\\b.txt"),
            identity("C:\\dst\\b.txt", at(3)),
        ),
    ]
    .into();
    assert_eq!(info.links.identities, expected);
    assert!(info.links.settled.is_empty());
}

/// The set-aside and the restore of a replacement **do not use a rename (`rename`) that can show
/// an elevation UI** (#2347).
///
/// Creating a link cannot be elevated, so if the existing item is set aside with the local FS's
/// `rename` (through the shell), in a place that needs administrator rights the confirmation and
/// UAC are shown twice, for the set-aside and the restore, and then the creation fails. Both the
/// run in which it succeeds (set aside → create → delete) and the run in which the creation fails
/// (set aside → create → restore) are measured.
#[test]
fn a_replacement_never_goes_through_the_elevating_rename() {
    for fail_create in [false, true] {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
        if fail_create {
            fs.errors
                .lock()
                .unwrap()
                .insert(PathBuf::from("C:\\src\\a.txt"), "access denied".to_string());
        }
        let items = sources(&fs, &[("C:\\src\\a.txt", "a.txt")]);

        let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
        let dest_fs: Arc<dyn FileSystem> = fs.clone();
        mgr.request_create_links(
            items,
            PathBuf::from("C:\\dst"),
            dest_fs,
            LinkMode::Symbolic { relative: false },
            None,
            TimestampTolerance::default(),
        );
        notifier.wait_for_completion(file_op::CREATE_LINKS);

        let calls = fs.get_calls();
        let unelevated = calls
            .iter()
            .filter(|c| matches!(c, CallLog::RenameWithoutElevation(..)))
            .count();
        assert_eq!(
            unelevated,
            if fail_create { 2 } else { 1 },
            "the set-aside (and the restore on failure) must use a rename that does not elevate (fail_create={fail_create}): {calls:?}"
        );
        assert!(
            !calls.iter().any(|c| matches!(c, CallLog::Rename(..))),
            "a rename that can show an elevation UI is being used (fail_create={fail_create}): {calls:?}"
        );
    }
}

/// The deletion of the set-aside in a replacement and the link removal in a rollback **do not use
/// a permanent deletion that can elevate (`delete_items_permanently`)** (#2368).
///
/// The local FS's `delete_items_permanently` retries an item left behind by an access denial with
/// an elevation confirmation (UAC) (#1450). Creating a link cannot be elevated, so having the user
/// approve it here is meaningless. Both the run in which it succeeds (one deletion of the
/// set-aside) and the run in which the deletion of the set-aside fails (two: the deletion of the
/// set-aside → the removal of the link that was created) are measured.
#[test]
fn a_replacement_never_goes_through_the_elevating_delete() {
    for fail_backup_delete in [false, true] {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
        if fail_backup_delete {
            fs.set_permanent_delete_error(
                PathBuf::from("C:\\dst\\a.txt.replaced"),
                "in use".to_string(),
            );
        }
        let items = sources(&fs, &[("C:\\src\\a.txt", "a.txt")]);

        let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
        let dest_fs: Arc<dyn FileSystem> = fs.clone();
        mgr.request_create_links(
            items,
            PathBuf::from("C:\\dst"),
            dest_fs,
            LinkMode::Symbolic { relative: false },
            None,
            TimestampTolerance::default(),
        );
        notifier.wait_for_completion(file_op::CREATE_LINKS);

        let calls = fs.get_calls();
        let unelevated = calls
            .iter()
            .filter(|c| matches!(c, CallLog::DeletePermanentlyWithoutElevation(_)))
            .count();
        assert_eq!(
            unelevated,
            if fail_backup_delete { 2 } else { 1 },
            "the deletion of the set-aside (and the link removal on failure) must use a deletion that does not elevate (fail_backup_delete={fail_backup_delete}): {calls:?}"
        );
        assert!(
            !calls
                .iter()
                .any(|c| matches!(c, CallLog::DeleteItemsPermanently(_))),
            "a permanent deletion that can show an elevation UI is being used (fail_backup_delete={fail_backup_delete}): {calls:?}"
        );
    }
}

/// If the existing item is the link target itself, "overwrite" is refused (PR#2095 review P1).
///
/// With a single pane, the initial destination is the source folder itself. If overwrite is chosen
/// with that default, a hard link deletes the original and fails to be created, and a symbolic
/// link replaces the original with a self-reference. Either way the original data is lost.
#[test]
fn an_overwrite_onto_the_link_target_itself_is_refused() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
    let items = sources(&fs, &[("C:\\dst\\a.txt", "a.txt")]);

    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::Symbolic { relative: false },
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    assert!(
        !calls.iter().any(|c| matches!(
            c,
            CallLog::Rename(..)
                | CallLog::RenameWithoutElevation(..)
                | CallLog::CreateLink(..)
                | CallLog::DeleteItemsPermanently(_)
                | CallLog::DeletePermanentlyWithoutElevation(_)
                | CallLog::RemoveEmptyDir(_)
        )),
        "something was touched by an overwrite onto itself: {calls:?}"
    );
    let completions = notifier.completions.lock().unwrap();
    let (_, result) = completions.last().expect("completion notification");
    let msg = result.as_ref().expect_err("it must end in Err");
    assert!(
        msg.contains("replace the link target"),
        "it must be refused with the LinkReplacesSource reason: {msg}"
    );
}

#[test]
fn an_overwrite_of_a_directory_uses_remove_empty_dir() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\dir"]));
    fs.dir_paths
        .lock()
        .unwrap()
        .push(PathBuf::from("C:\\dst\\dir"));
    fs.dir_paths
        .lock()
        .unwrap()
        .push(PathBuf::from("C:\\src\\dir"));
    let items = sources(&fs, &[("C:\\src\\dir", "dir")]);

    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    let rename_index = calls
        .iter()
        .position(|c| matches!(c, CallLog::RenameWithoutElevation(..)))
        .expect("the rename that sets the existing item aside must be called");
    let link_index = calls
        .iter()
        .position(|c| matches!(c, CallLog::CreateLink(..)))
        .expect("CreateLink must be called");
    let remove_index = calls
        .iter()
        .position(|c| matches!(c, CallLog::RemoveEmptyDir(_)))
        .expect("RemoveEmptyDir, which deletes the set-aside, must be called (not a permanent deletion)");
    assert!(
        rename_index < link_index && link_index < remove_index,
        "the order must be set aside → create → delete the set-aside: {calls:?}"
    );
    assert_eq!(
        calls[remove_index],
        CallLog::RemoveEmptyDir(PathBuf::from("C:\\dst\\dir.replaced"))
    );
    assert!(
        !calls.iter().any(|c| matches!(
            c,
            CallLog::DeleteItemsPermanently(_) | CallLog::DeletePermanentlyWithoutElevation(_)
        )),
        "overwriting a folder must not go through DeleteItemsPermanently / DeletePermanentlyWithoutElevation"
    );
}

/// **A folder with contents is not deleted even by "overwrite"** (PR review finding).
///
/// The replacement for an overwrite leaves a real folder to `remove_empty_dir`, so if it is not
/// empty it fails there. When it fails, **the link that was created is deleted and the set-aside
/// is restored to its original name** — the destination returns to its pre-operation state and
/// the folder tree remains. If this were changed to "swallow the failure and continue" or "fall
/// back to a permanent deletion", the whole tree would vanish for the sake of one link.
#[test]
fn an_overwrite_of_a_nonempty_directory_fails_without_deleting_it() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\dir"]));
    fs.dir_paths
        .lock()
        .unwrap()
        .push(PathBuf::from("C:\\dst\\dir"));
    fs.dir_paths
        .lock()
        .unwrap()
        .push(PathBuf::from("C:\\src\\dir"));
    // Makes it answer "not empty" for the name after the set-aside (`remove_empty_dir` goes to
    // delete the set-aside destination).
    fs.set_nonempty_dir(PathBuf::from("C:\\dst\\dir.replaced"));
    let items = sources(&fs, &[("C:\\src\\dir", "dir")]);

    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    assert!(
        calls.iter().any(
            |c| matches!(c, CallLog::RemoveEmptyDir(p) if p == &PathBuf::from("C:\\dst\\dir.replaced"))
        ),
        "the folder that was set aside is attempted to be deleted with remove_empty_dir (and fails there): {calls:?}"
    );
    // Rollback: deletes only the link that was created, and restores the set-aside to its
    // original name.
    let deletes: Vec<&CallLog> = calls
        .iter()
        .filter(|c| matches!(c, CallLog::DeletePermanentlyWithoutElevation(_)))
        .collect();
    assert_eq!(
        deletes,
        vec![&CallLog::DeletePermanentlyWithoutElevation(vec![
            PathBuf::from("C:\\dst\\dir")
        ])],
        "the only target of permanent deletion is the link that was created (sitting under the original name), not the folder that was set aside: {calls:?}"
    );
    let renames: Vec<&CallLog> = calls
        .iter()
        .filter(|c| matches!(c, CallLog::RenameWithoutElevation(..)))
        .collect();
    assert_eq!(
        renames,
        vec![
            &CallLog::RenameWithoutElevation(
                PathBuf::from("C:\\dst\\dir"),
                "dir.replaced".to_string()
            ),
            &CallLog::RenameWithoutElevation(
                PathBuf::from("C:\\dst\\dir.replaced"),
                "dir".to_string()
            ),
        ],
        "the existing item must be set aside and then restored to its original name: {calls:?}"
    );
    let completions = notifier.completions.lock().unwrap();
    assert!(
        matches!(completions.last(), Some((op, Err(_))) if *op == file_op::CREATE_LINKS),
        "the completion notification should be Err: {completions:?}"
    );
    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .cloned()
        .flatten()
        .expect("the results are recorded whether it succeeds or not");
    assert!(info.items.is_empty(), "no link could be created");
    assert!(!info.clean);
    assert!(
        !info.overwrote,
        "nothing was replaced, so it is not counted as an overwrite either"
    );
}

#[test]
fn an_fs_without_link_support_fails_with_unsupported() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    *fs.link_creation_supported.lock().unwrap() = false;
    let items = sources(&fs, &[("C:\\src\\a.txt", "a.txt")]);

    let (mgr, notifier) = manager(OverwriteChoice::Cancel);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    assert!(!calls.iter().any(|c| matches!(c, CallLog::CreateLink(..))));

    let completions = notifier.completions.lock().unwrap();
    assert!(matches!(
        completions.last(),
        Some((op, Err(_))) if *op == file_op::CREATE_LINKS
    ));
}

#[test]
fn a_failing_create_link_stops_and_keeps_the_created_ones() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.errors.lock().unwrap().insert(
        PathBuf::from("C:\\src\\b.txt"),
        "mock create_link failure".to_string(),
    );
    let items = sources(
        &fs,
        &[("C:\\src\\a.txt", "a.txt"), ("C:\\src\\b.txt", "b.txt")],
    );

    let (mgr, notifier) = manager(OverwriteChoice::Cancel);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let completions = notifier.completions.lock().unwrap();
    assert!(matches!(
        completions.last(),
        Some((op, Err(_))) if *op == file_op::CREATE_LINKS
    ));

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .unwrap()
        .as_ref()
        .expect("the results must have been written");
    assert_eq!(info.items.len(), 1);
    assert!(!info.clean);
}

/// The "overwrite" replacement goes through on a real local FS (the rename that sets the item
/// aside is the direct API `MoveFileExW` (#2347), so it cannot be measured with the mock). The
/// existing `dst\a.txt` is replaced by a hard link, the set-aside name `a.txt.replaced` does not
/// remain, and the source is intact.
#[test]
fn an_overwrite_on_the_real_local_fs_replaces_the_file_with_a_hard_link() {
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    let dir = tempfile::tempdir().expect("temp dir");
    let src_dir = dir.path().join("src");
    let dst_dir = dir.path().join("dst");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();
    std::fs::write(src_dir.join("a.txt"), b"source").unwrap();
    std::fs::write(dst_dir.join("a.txt"), b"existing").unwrap();

    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let items =
        TransferSource::all_from(vec![src_dir.join("a.txt")], vec!["a.txt".to_string()], &fs);
    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    mgr.request_create_links(
        items,
        dst_dir.clone(),
        fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let completions = notifier.completions.lock().unwrap();
    assert!(
        matches!(completions.last(), Some((_, Ok(())))),
        "the replacement must succeed: {completions:?}"
    );
    assert_eq!(
        std::fs::read(dst_dir.join("a.txt")).unwrap(),
        b"source",
        "the destination is replaced by a hard link (with the same content as the source)"
    );
    assert!(
        !dst_dir.join("a.txt.replaced").exists(),
        "the existing item that was set aside must be gone"
    );
    assert_eq!(std::fs::read(src_dir.join("a.txt")).unwrap(), b"source");
    let names: Vec<String> = std::fs::read_dir(&dst_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        vec!["a.txt".to_string()],
        "only the one replaced item at the destination"
    );
}

/// The replacement goes through even when the typed destination contains `..` (`dst\..\dst`)
/// (#2347 self-review M1).
///
/// The string from the destination dialog becomes `dest_dir` without being normalized. If it is
/// passed in verbatim form to the set-aside rename (`MoveFileExW`), `..` is not resolved, and a
/// replacement that went through before, when it went via the shell, fails.
#[test]
fn an_overwrite_into_a_dest_dir_with_dot_dot_replaces_the_file() {
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    let dir = tempfile::tempdir().expect("temp dir");
    let src_dir = dir.path().join("src");
    let dst_dir = dir.path().join("dst");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();
    std::fs::write(src_dir.join("a.txt"), b"source").unwrap();
    std::fs::write(dst_dir.join("a.txt"), b"existing").unwrap();

    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let items =
        TransferSource::all_from(vec![src_dir.join("a.txt")], vec!["a.txt".to_string()], &fs);
    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    mgr.request_create_links(
        items,
        dst_dir.join("..").join("dst"),
        fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let completions = notifier.completions.lock().unwrap();
    assert!(
        matches!(completions.last(), Some((_, Ok(())))),
        "the replacement must succeed: {completions:?}"
    );
    assert_eq!(std::fs::read(dst_dir.join("a.txt")).unwrap(), b"source");
    assert!(!dst_dir.join("a.txt.replaced").exists());
}

/// The **restore** goes through on a real local FS (#2347 self-review low).
///
/// When it tries to replace a folder with contents by a junction: set aside (`MoveFileExW`) →
/// create the junction → `remove_empty_dir` on the set-aside fails because it is not empty →
/// delete the junction that was created and restore the set-aside to its original name
/// (`MoveFileExW`). The folder remains under its original name with its original contents.
#[test]
fn a_failed_replacement_on_the_real_local_fs_restores_the_folder() {
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    let dir = tempfile::tempdir().expect("temp dir");
    let src_dir = dir.path().join("src");
    let dst_dir = dir.path().join("dst");
    std::fs::create_dir_all(src_dir.join("d")).unwrap();
    std::fs::create_dir_all(dst_dir.join("d")).unwrap();
    std::fs::write(dst_dir.join("d").join("child.txt"), b"child").unwrap();

    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let items = TransferSource::all_from(vec![src_dir.join("d")], vec!["d".to_string()], &fs);
    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    mgr.request_create_links(
        items,
        dst_dir.clone(),
        fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let completions = notifier.completions.lock().unwrap();
    assert!(
        matches!(completions.last(), Some((_, Err(_)))),
        "a folder with contents must fail without being replaced: {completions:?}"
    );
    let meta = std::fs::symlink_metadata(dst_dir.join("d"))
        .expect("it must remain under the original name");
    assert!(
        meta.is_dir() && !meta.file_type().is_symlink(),
        "what remains is a real folder (not a junction)"
    );
    assert_eq!(
        std::fs::read(dst_dir.join("d").join("child.txt")).unwrap(),
        b"child"
    );
    let names: Vec<String> = std::fs::read_dir(&dst_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        vec!["d".to_string()],
        "the set-aside name does not remain"
    );
}

/// Removes the deny ACE before letting the tempdir be deleted. If it were left on, the container
/// could not be deleted and cleanup would be left over.
struct DenyAceGuard {
    dir: PathBuf,
    sid: &'static str,
}

impl Drop for DenyAceGuard {
    fn drop(&mut self) {
        let remove = |p: &std::path::Path| {
            let _ = std::process::Command::new("icacls")
                .args([
                    &*p.to_string_lossy(),
                    "/remove:d",
                    &format!("*{}", self.sid),
                ])
                .output();
        };
        remove(&self.dir);
        if let Ok(entries) = std::fs::read_dir(&self.dir) {
            for e in entries.flatten() {
                remove(&e.path());
            }
        }
    }
}

/// If the destination of the rollback's restore is occupied, it is reported that the existing item
/// remained under a temporary name (#2359).
///
/// The measured route is assembled as is: "overwrite" the existing file `j` with a junction →
/// set aside (`j.replaced`) → create the container `j` but be unable to write the reparse point
/// (writes to the child folder are denied) → the container cannot be deleted either (the child's
/// DELETE and the parent's FILE_DELETE_CHILD are denied) → the rollback's rename destination `j`
/// is occupied by the container. The restore is a rename that does not overwrite (#2347), so it
/// fails with `AlreadyExists`, and the existing item remains as `j.replaced`. Previously the
/// completion notification said only `アクセスが拒否されました`, and nowhere did it show that the
/// name of the existing item had changed (before #2347, when the rename went via the shell, it
/// silently became `j (2)` through `FOF_RENAMEONCOLLISION`).
#[test]
fn a_junction_residue_does_not_silently_leave_the_existing_renamed() {
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    let sid = crate::infrastructure::user_sid::current_user_sid().expect("user SID");
    let dir = tempfile::tempdir().expect("temp dir");
    let src_dir = dir.path().join("src");
    let dst_dir = dir.path().join("dst");
    std::fs::create_dir_all(src_dir.join("j")).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();
    std::fs::write(dst_dir.join("j"), b"existing").unwrap();

    let _guard = DenyAceGuard {
        dir: dst_dir.clone(),
        sid,
    };
    let icacls = |spec: String| {
        let out = std::process::Command::new("icacls")
            .args([&*dst_dir.to_string_lossy(), "/deny", &spec])
            .output()
            .expect("failed to launch icacls");
        assert!(out.status.success(), "icacls {spec} failed");
    };
    // A deny that takes effect only on child folders (= the container) created from now on. The
    // existing `j` is a file, so it is outside (CI).
    icacls(format!("*{sid}:(CI)(IO)(WA,WEA,WD,DE)"));
    icacls(format!("*{sid}:(DC)"));

    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let items = TransferSource::all_from(vec![src_dir.join("j")], vec!["j".to_string()], &fs);
    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    mgr.request_create_links(
        items,
        dst_dir.clone(),
        fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let completions = notifier.completions.lock().unwrap();
    let message = match completions.last() {
        Some((op, Err(message))) if *op == file_op::CREATE_LINKS => message.clone(),
        other => panic!("the replacement must end in failure: {other:?}"),
    };
    assert!(
        message.starts_with("Could not put j back; it was kept as j.replaced"),
        "it must be reported that the existing item remained under a temporary name: {message}"
    );
    assert_eq!(
        std::fs::read(dst_dir.join("j.replaced")).unwrap(),
        b"existing",
        "the content of the existing item must not be lost"
    );
}

/// Runs one link creation on the real local FS in `HardOrJunction` mode and returns the result of
/// the completion notification.
fn create_links_on_local_fs(sources: Vec<PathBuf>, dest_dir: PathBuf) -> Result<(), String> {
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let names = sources
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    let items = TransferSource::all_from(sources, names, &fs);
    let (mgr, notifier) = manager(OverwriteChoice::Cancel);
    mgr.request_create_links(
        items,
        dest_dir,
        fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);
    let completions = notifier.completions.lock().unwrap();
    completions.last().expect("a completion").1.clone()
}

/// A link into a folder that does not exist creates the folder with its parents, as copy / move
/// and extraction do (#3097). Before the fix the hard link failed with os error 3.
#[test]
fn a_link_into_a_missing_folder_creates_it_with_its_parents() {
    let dir = tempfile::tempdir().expect("temp dir");
    let src = dir.path().join("a.txt");
    std::fs::write(&src, b"source").unwrap();
    let dest = dir.path().join("new").join("sub");

    let result = create_links_on_local_fs(vec![src], dest.clone());

    assert!(result.is_ok(), "the link creation must succeed: {result:?}");
    assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"source");
}

/// The same for a folder source, which becomes a junction: its container is made with
/// `create_dir(link_path)`, which also fails without the parent (#3097).
#[test]
fn a_folder_link_into_a_missing_folder_creates_it_as_a_junction() {
    use std::os::windows::fs::MetadataExt;

    let dir = tempfile::tempdir().expect("temp dir");
    let src = dir.path().join("d");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("inner.txt"), b"inner").unwrap();
    let dest = dir.path().join("new").join("sub");

    let result = create_links_on_local_fs(vec![src], dest.clone());

    assert!(
        result.is_ok(),
        "the junction creation must succeed: {result:?}"
    );
    let link = dest.join("d");
    // FILE_ATTRIBUTE_REPARSE_POINT
    assert_ne!(
        std::fs::symlink_metadata(&link).unwrap().file_attributes() & 0x400,
        0,
        "the item at the destination is a reparse point"
    );
    assert_eq!(std::fs::read(link.join("inner.txt")).unwrap(), b"inner");
}

/// The folder is created right before the first link, not up front: a run that stops on its first
/// source leaves no empty folder behind (#3097).
#[test]
fn a_first_source_failure_leaves_no_destination_folder() {
    let dir = tempfile::tempdir().expect("temp dir");
    let missing_src = dir.path().join("missing.txt");
    let dest = dir.path().join("new");

    let result = create_links_on_local_fs(vec![missing_src], dest.clone());

    assert!(result.is_err(), "a missing source must fail");
    assert!(!dest.exists(), "no destination folder is created");
}

/// Runs one link creation of `a.txt` and `b.txt` into `C:\dst` on the mock and returns its calls
/// and the result of the completion notification. The test prepares how `get_item(C:\dst)` and
/// `create_dir(C:\, dst)` answer beforehand.
fn create_links_into_mock_dst(fs: &Arc<MockFileSystem>) -> (Vec<CallLog>, Result<(), String>) {
    let items = sources(
        fs,
        &[("C:\\src\\a.txt", "a.txt"), ("C:\\src\\b.txt", "b.txt")],
    );
    let (mgr, notifier) = manager(OverwriteChoice::Cancel);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);
    let result = notifier
        .completions
        .lock()
        .unwrap()
        .last()
        .expect("a completion")
        .1
        .clone();
    (fs.get_calls(), result)
}

fn create_dir_calls(calls: &[CallLog]) -> Vec<&CallLog> {
    calls
        .iter()
        .filter(|c| matches!(c, CallLog::CreateDir(..)))
        .collect()
}

/// A destination whose lookup succeeds (the mock answers `Ok` for `C:\dst`) gets no `create_dir`
/// call (#3097) — an existing destination gets no extra write.
#[test]
fn an_existing_destination_is_not_created_again() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.dir_paths.lock().unwrap().push(PathBuf::from("C:\\dst"));

    let (calls, result) = create_links_into_mock_dst(&fs);

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(create_link_calls(&calls).len(), 2, "both links are created");
    assert!(
        create_dir_calls(&calls).is_empty(),
        "no folder is created at an existing destination: {calls:?}"
    );
}

/// A certainly absent destination (`PathNotFound`) is created exactly once, before the first link,
/// even for several items (#3097).
#[test]
fn a_certainly_absent_destination_is_created_once_before_the_first_link() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.script_get_item(PathBuf::from("C:\\dst"), vec![GetItemStep::NotFound]);

    let (calls, result) = create_links_into_mock_dst(&fs);

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        create_dir_calls(&calls),
        vec![&CallLog::CreateDir(
            PathBuf::from("C:\\"),
            "dst".to_string()
        )],
        "the destination is created once: {calls:?}"
    );
    let mkdir_at = calls
        .iter()
        .position(|c| matches!(c, CallLog::CreateDir(..)))
        .unwrap();
    let first_link_at = calls
        .iter()
        .position(|c| matches!(c, CallLog::CreateLink(..)))
        .expect("a link is created");
    assert!(mkdir_at < first_link_at, "created before the first link");
    assert_eq!(create_link_calls(&calls).len(), 2);
}

/// A lookup that cannot decide (an error other than `PathNotFound`) does not create anything and
/// leaves the outcome to `create_link`, as before (#3097). Widening the check to any error would
/// write a folder on a lookup that merely failed.
#[test]
fn an_undecided_destination_lookup_creates_nothing() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.script_get_item(
        PathBuf::from("C:\\dst"),
        vec![GetItemStep::Fail("lookup failed".to_string())],
    );

    let (calls, _) = create_links_into_mock_dst(&fs);

    assert!(create_dir_calls(&calls).is_empty(), "{calls:?}");
    assert_eq!(
        create_link_calls(&calls).len(),
        2,
        "the links are attempted"
    );
}

/// A destination created by someone else between the lookup and the creation (`AlreadyExists`) is
/// not a failure (#3097).
#[test]
fn a_destination_created_meanwhile_is_not_a_failure() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.script_get_item(PathBuf::from("C:\\dst"), vec![GetItemStep::NotFound]);
    fs.create_dir_errors
        .lock()
        .unwrap()
        .insert(PathBuf::from("C:\\dst"), || {
            AppError::AlreadyExists("dst".to_string())
        });

    let (calls, result) = create_links_into_mock_dst(&fs);

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(create_link_calls(&calls).len(), 2);
}

/// A failure to create the destination stops the job with that error before any link (#3097).
#[test]
fn a_failure_to_create_the_destination_stops_before_any_link() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.script_get_item(PathBuf::from("C:\\dst"), vec![GetItemStep::NotFound]);
    fs.create_dir_errors
        .lock()
        .unwrap()
        .insert(PathBuf::from("C:\\dst"), || {
            AppError::Unknown("mkdir failed".to_string().into())
        });

    let (calls, result) = create_links_into_mock_dst(&fs);

    assert!(result.is_err(), "the job fails");
    assert!(create_link_calls(&calls).is_empty(), "{calls:?}");
}
