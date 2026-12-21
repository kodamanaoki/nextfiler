//! Test module of LocalFileSystem

use super::*;
use crate::domain::archive_format::{ArchiveFormat, ExtractOptions};
use crate::domain::file_system::{FileSystem, FileType, collect_directory};
use crate::domain::job_ui::{ConflictResolver, NoopJobUiDelegate};
use crate::infrastructure::com_scope::ComScope;
use crate::tests::recycle_bin::{self, Recycled};
use std::fs::File;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

#[test]
fn test_list_directory() {
    // list_directory uses FindFirstFileW which doesn't need COM, but good to have consistency if it changes.
    // Actually it doesn't need it right now.
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let file_path = temp_path.join("test_file.txt");
    File::create(&file_path).expect("Failed to create test file");
    let dir_path = temp_path.join("test_subdir");
    std::fs::create_dir(&dir_path).expect("Failed to create test subdir");

    let fs = LocalFileSystem::new();
    let items = collect_directory(&fs, temp_path).expect("Failed to list directory");

    let mut found_file = false;
    let mut found_dir = false;

    for item in items {
        if item.name == "test_file.txt" {
            assert_eq!(item.file_type, FileType::File);
            assert!(item.last_modified.is_some());
            found_file = true;
        } else if item.name == "test_subdir" {
            assert_eq!(item.file_type, FileType::Directory);
            found_dir = true;
        }
    }
    assert!(found_file);
    assert!(found_dir);

    // Test listing subdirectory to verify ".." exists and points to parent
    let sub_items = collect_directory(&fs, &dir_path).expect("Failed to list subdirectory");

    // Find ".."
    let parent_entry = sub_items.iter().find(|i| i.name == "..");
    assert!(
        parent_entry.is_some(),
        "'..' entry not found in subdirectory"
    );
    let parent_entry = parent_entry.unwrap();
    assert_eq!(parent_entry.file_type, FileType::ParentDir);
    assert_eq!(parent_entry.path, temp_path.to_path_buf());
}

/// When the cancel token is set in the middle of a scan, it returns `OperationCancelled` at a
/// batch boundary and stops without scanning everything (#533 Phase 2).
#[test]
fn test_list_directory_cancellation_stops_midscan() {
    use crate::domain::error::AppError;
    use crate::domain::file_system::{ListingSink, VecSink};
    use std::sync::atomic::{AtomicBool, Ordering};

    // Prepare a number of files well above the batch size (256) so that they span several
    // batches.
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    for i in 0..600 {
        File::create(temp_path.join(format!("f{i:04}.txt"))).expect("create file");
    }

    // A sink that sets the cancel the moment it receives the first batch.
    // It imitates the situation where the token is raised in the middle of a scan by a
    // navigation switch.
    struct CancelOnFirstBatch {
        cancel: std::sync::Arc<AtomicBool>,
        received: usize,
    }
    impl ListingSink for CancelOnFirstBatch {
        fn push_batch(&mut self, items: Vec<crate::domain::file_system::FileItem>) {
            self.received += items.len();
            self.cancel.store(true, Ordering::Relaxed);
        }
    }

    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let mut sink = CancelOnFirstBatch {
        cancel: cancel.clone(),
        received: 0,
    };

    let res = super::query::list_directory(temp_path, &mut sink, Some(&cancel));

    assert!(
        matches!(res, Err(AppError::OperationCancelled)),
        "expected OperationCancelled, got {res:?}"
    );
    // Not all 600 arrive; it stops by the next batch boundary (around 512 items).
    assert!(
        sink.received < 600,
        "scan should stop mid-way, received {}",
        sink.received
    );

    // Also confirm that without a cancel, everything + ".." gathers in the VecSink.
    let mut all = VecSink::default();
    super::query::list_directory(temp_path, &mut all, None).expect("full scan");
    assert_eq!(all.items.len(), 601); // 600 files + ".."
}

#[test]
fn test_create_dir() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let fs = LocalFileSystem::new();

    // Create with the path specified explicitly
    let new_folder_path = temp_path.join("Custom Folder");
    fs.create_dir(temp_path, "Custom Folder", None)
        .expect("Failed to create directory");

    assert!(new_folder_path.exists());
}

/// When the same name already exists, it returns [`AppError::AlreadyExists`] and **does not
/// create another name on its own** (#1705).
///
/// The old implementation (`IFileOperation::NewItem`) silently created `dup (2)` and returned
/// `Ok`. This function has the contract of returning the input path (#958), so the return value
/// and the real item disagreed, and Undoing its `OperationRecord::Create` sent **the existing
/// `dup`** to the Recycle Bin. The "number created" is checked here because looking only at the
/// type would not notice if the numbering came back.
#[test]
fn create_dir_reports_a_collision_instead_of_renaming() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let fs = LocalFileSystem::new();
    fs.create_dir(temp_dir.path(), "dup", None)
        .expect("the first one can be created");

    let err = fs
        .create_dir(temp_dir.path(), "dup", None)
        .expect_err("the second one fails");
    assert!(
        matches!(&err, AppError::AlreadyExists(name) if name == "dup"),
        "a collision with an existing name is returned as AlreadyExists: {err:?}"
    );

    let dups: Vec<String> = std::fs::read_dir(temp_dir.path())
        .expect("read_dir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("dup"))
        .collect();
    assert_eq!(dups, vec!["dup".to_string()], "no other name was created");
}

/// An empty name is refused **without showing a name that was not typed** (#1871).
///
/// If let through, `C:\a`.join("") becomes `C:\a\` and `file_name()` turns into the parent's name
/// `a`, producing a toast "a already exists" with **the name of a different item**. The test
/// even checks that the name does not appear because the type (`InvalidPath`) alone would not
/// notice a recurrence of the turned-into name.
#[test]
fn create_dir_with_an_empty_name_is_rejected_without_naming_the_parent() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let parent = temp_dir.path().join("a");
    let fs = LocalFileSystem::new();
    fs.create_dir(temp_dir.path(), "a", None)
        .expect("create the parent");

    let err = fs
        .create_dir(&parent, "", None)
        .expect_err("an empty name fails");
    assert!(
        matches!(err, AppError::InvalidPath(_)),
        "it is returned as InvalidPath: {err:?}"
    );
    assert!(
        !matches!(&err, AppError::AlreadyExists(name) if name == "a"),
        "a collision must not be reported with the parent's name: {err:?}"
    );

    let children: Vec<String> = std::fs::read_dir(&parent)
        .expect("read_dir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(children.is_empty(), "nothing was created: {children:?}");
}

#[test]
fn test_create_dir_recursive() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let fs = LocalFileSystem::new();

    // Create with the path specified recursively
    let new_folder_path = temp_path.join("a").join("b").join("c");
    fs.create_dir(&temp_path.join("a").join("b"), "c", None)
        .expect("Failed to create directory recursively");

    assert!(new_folder_path.exists());
    assert!(temp_path.join("a").exists());
    assert!(temp_path.join("a").join("b").exists());
}

#[test]
fn test_create_dir_forward_slashes() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let fs = LocalFileSystem::new();

    // Create with a name containing slashes (expected to be rejected by validation).
    // Even after names became passable as they are, locally `/` is a real separator, so it is
    // rejected (#1855) — by the name check, before the name is joined (#3211).
    let result = fs.create_dir(temp_path, "x/y/z", None);

    assert!(result.is_err());
    if let Err(e) = result {
        let msg = e.to_string();
        assert!(
            msg.contains(
                &crate::domain::error::ErrorDetail::key_with(
                    "error-detail-name-forbidden-chars",
                    vec![("name", "x/y/z".to_string())]
                )
                .to_string()
            ),
            "Error message should name the forbidden-characters key, but was: {}",
            msg
        );
    }
    assert!(!temp_path.join("x").exists());
}

#[test]
fn test_create_file() {
    let _com = ComScope::new(); // create_file uses basic fs IO but keeping structure
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let fs = LocalFileSystem::new();

    let new_file_path = fs
        .create_file(temp_path, "new_file.txt", None)
        .expect("Failed to create file");

    assert!(new_file_path.exists());
    assert_eq!(new_file_path.file_name().unwrap(), "new_file.txt");
}

/// A date before 1970 is written, not dropped (#3457): all three kinds read back as set. Before
/// the fix each conversion failed, `SetFileTime` got no time to change and still succeeded, so
/// the file kept its times while the change reported success.
#[test]
fn update_timestamps_writes_a_date_before_1970() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let file = temp_dir.path().join("old.txt");
    std::fs::write(&file, b"x").unwrap();
    // 1960-01-01 12:00:00 UTC, and two other dates before 1970 so that each kind is told apart.
    let modified = SystemTime::UNIX_EPOCH - Duration::from_secs(315_576_000);
    let created = modified - Duration::from_secs(86_400);
    let accessed = modified + Duration::from_secs(86_400);

    LocalFileSystem::new()
        .update_timestamps(&file, Some(created), Some(modified), Some(accessed), None)
        .expect("a date before 1970 is a FILETIME");

    let meta = std::fs::metadata(&file).unwrap();
    assert_eq!(meta.modified().unwrap(), modified);
    assert_eq!(meta.created().unwrap(), created);
    assert_eq!(meta.accessed().unwrap(), accessed);
}

/// A file dated before 1970 keeps its modified and created times in the listing and in
/// `get_item` (#3460). Both used to be `None`, which the list showed as empty columns.
#[test]
fn listing_keeps_a_date_before_1970() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let file = temp_dir.path().join("old.txt");
    std::fs::write(&file, b"x").unwrap();
    // 1960-01-01 12:00:00 UTC, and a created time one day earlier so the two are told apart.
    let modified = SystemTime::UNIX_EPOCH - Duration::from_secs(315_576_000);
    let created = modified - Duration::from_secs(86_400);
    let fs = LocalFileSystem::new();
    fs.update_timestamps(&file, Some(created), Some(modified), None, None)
        .unwrap();

    let items = crate::domain::file_system::collect_directory(&fs, temp_dir.path()).unwrap();
    let listed = items.iter().find(|i| i.name == "old.txt").expect("listed");
    assert_eq!(listed.last_modified, Some(modified));
    assert_eq!(listed.created, Some(created));

    let item = fs.get_item(&file).unwrap();
    assert_eq!(item.last_modified, Some(modified));
    assert_eq!(item.created, Some(created));
}

/// The first instant of 1601 is refused, and the file keeps its time: `SetFileTime` reads that
/// FILETIME (0) as "unchanged" and would report success without writing (#3457). The next tick
/// is written.
#[test]
fn update_timestamps_refuses_the_first_instant_of_1601() {
    use crate::infrastructure::filetime_utils::ticks_since_1601_to_system_time;
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let file = temp_dir.path().join("first.txt");
    std::fs::write(&file, b"x").unwrap();
    let before = std::fs::metadata(&file).unwrap().modified().unwrap();
    let fs = LocalFileSystem::new();

    let first = ticks_since_1601_to_system_time(0).unwrap();
    assert!(
        fs.update_timestamps(&file, None, Some(first), None, None)
            .is_err()
    );
    assert_eq!(
        std::fs::metadata(&file).unwrap().modified().unwrap(),
        before
    );

    let next = ticks_since_1601_to_system_time(1).unwrap();
    fs.update_timestamps(&file, None, Some(next), None, None)
        .unwrap();
    assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), next);
}

#[test]
fn test_rename() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let file_path = temp_path.join("old_name.txt");
    File::create(&file_path).expect("Failed to create file");

    let fs = LocalFileSystem::new();
    fs.rename(&file_path, "new_name.txt", None)
        .expect("Failed to rename");

    assert!(!file_path.exists());
    assert!(temp_path.join("new_name.txt").exists());
}

#[test]
fn test_copy_items() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let source_dir = temp_path.join("source");
    std::fs::create_dir(&source_dir).expect("Failed to create source dir");
    let file_path = source_dir.join("test_copy.txt");
    File::create(&file_path).expect("Failed to create file");

    let dest_dir = temp_path.join("dest");
    std::fs::create_dir(&dest_dir).expect("Failed to create dest dir");

    let fs = LocalFileSystem::new();
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    fs.copy_items(
        std::slice::from_ref(&file_path),
        None,
        None,
        &dest_dir,
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("Failed to copy items");

    assert!(file_path.exists()); // Original should still exist
    assert!(dest_dir.join("test_copy.txt").exists());
}

/// The destination name of a flatten copy / flatten move (#1479) **takes effect all the way to the
/// shell transfer**.
///
/// It is passed as `pszCopyName` of `IFileOperation::CopyItem` / `MoveItem`, so it can only be
/// confirmed on a real FS — a mock sees only that it "passed" the value, and **whether the shell
/// uses the passed value** is a separate claim.
///
/// That 2 files of the same name from different folders do not collide when carried to a single
/// destination (the purpose of this Issue) is established here as a real thing for the first
/// time. No confirmation UI appears (nothing collides, so it does not go through the
/// `ConflictResolver`).
#[test]
fn copy_and_move_place_items_under_the_given_dest_name() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let a = temp_path.join("a");
    let b = temp_path.join("b");
    std::fs::create_dir(&a).expect("create a");
    std::fs::create_dir(&b).expect("create b");
    let from_a = a.join("x.txt");
    let from_b = b.join("x.txt");
    std::fs::write(&from_a, b"a").expect("write a");
    std::fs::write(&from_b, b"b").expect("write b");

    let dest_dir = temp_path.join("out");
    std::fs::create_dir(&dest_dir).expect("create dest");

    let fs = LocalFileSystem::new();
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, true);
    fs.copy_items(
        &[from_a.clone(), from_b.clone()],
        None,
        Some(&[Some("a_x.txt".to_string()), Some("b_x.txt".to_string())]),
        &dest_dir,
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("Failed to copy items");

    assert_eq!(
        std::fs::read(dest_dir.join("a_x.txt")).expect("a_x.txt"),
        b"a",
        "placed under the folded name, with the contents of the source"
    );
    assert_eq!(
        std::fs::read(dest_dir.join("b_x.txt")).expect("b_x.txt"),
        b"b",
        "files of the same name from different folders sit side by side without colliding"
    );
    assert!(
        !dest_dir.join("x.txt").exists(),
        "not placed under the source's name"
    );

    // The move is the same. **Fixing only the copy and forgetting the move** is the most common
    // way to drop one of a pair of verbs.
    let moved_dest = temp_path.join("moved");
    std::fs::create_dir(&moved_dest).expect("create moved");
    fs.move_items(
        std::slice::from_ref(&from_a),
        None,
        Some(&[Some("a_x.txt".to_string())]),
        &moved_dest,
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("Failed to move items");

    assert!(
        moved_dest.join("a_x.txt").exists(),
        "lands under the folded name"
    );
    assert!(!from_a.exists(), "the source is gone");
}

#[test]
fn test_copy_items_to_nonexistent_dest() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let source_dir = temp_path.join("source_nonexistent");
    std::fs::create_dir(&source_dir).expect("Failed to create source dir");
    let file_path = source_dir.join("test_copy.txt");
    File::create(&file_path).expect("Failed to create file");

    let dest_dir = temp_path.join("dest_new");
    // Do not create dest_dir beforehand

    let fs = LocalFileSystem::new();
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    let result = fs.copy_items(
        std::slice::from_ref(&file_path),
        None,
        None,
        &dest_dir,
        None,
        &mut conflict,
        None,
        None,
    );

    result.expect("Failed to copy items to nonexistent dest");

    assert!(file_path.exists());
    assert!(dest_dir.join("test_copy.txt").exists());
}

#[test]
fn test_copy_items_to_nonexistent_dest_with_trailing_slash() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let source_dir = temp_path.join("source_trailing");
    std::fs::create_dir(&source_dir).expect("Failed to create source dir");
    let file_path = source_dir.join("test_copy.txt");
    File::create(&file_path).expect("Failed to create file");

    let dest_dir_str = format!("{}\\", temp_path.join("dest_trailing").display());
    let dest_dir = std::path::PathBuf::from(dest_dir_str);

    let fs = LocalFileSystem::new();
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    let result = fs.copy_items(
        std::slice::from_ref(&file_path),
        None,
        None,
        &dest_dir,
        None,
        &mut conflict,
        None,
        None,
    );

    result.expect("Failed to copy items to nonexistent dest with trailing slash");
}

/// If the source has already disappeared, it is returned as an **error whose reason is clear**
/// (#1720).
///
/// It cannot be screened out by the shape of the name (an ordinary name), so this is the route
/// that gathers at run time as a failure of `SHCreateItemFromParsingName`. Calling
/// `PerformOperations()` without being able to queue even one item gives `E_UNEXPECTED`
/// (0x8000FFFF = "Catastrophic failure"), and the reason does not reach the user.
///
/// This is a situation that happens normally with a selection where the listing and the real
/// items have drifted apart (right after another app deleted them), and with
/// `ItemsNotTransferred` it arrives by name as "that item was not transferred".
#[test]
fn test_copy_items_with_a_vanished_source_reports_it() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let dest = temp_dir.path().join("dest");
    std::fs::create_dir(&dest).expect("dest");
    let ghost = temp_dir.path().join("ghost.txt"); // Not created

    let result = transfer::copy_items(
        std::slice::from_ref(&ghost),
        &dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    );
    assert!(
        matches!(result, Err(AppError::ItemsNotTransferred(ref names)) if names.contains("ghost.txt")),
        "it is named by ItemsNotTransferred: {result:?}"
    );
}

#[test]
fn test_move_items() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let source_dir = temp_path.join("source");
    std::fs::create_dir(&source_dir).expect("Failed to create source dir");
    let file_path = source_dir.join("test_move.txt");
    File::create(&file_path).expect("Failed to create file");

    let dest_dir = temp_path.join("dest");
    std::fs::create_dir(&dest_dir).expect("Failed to create dest dir");

    let fs = LocalFileSystem::new();
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    fs.move_items(
        std::slice::from_ref(&file_path),
        None,
        None,
        &dest_dir,
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("Failed to move items");

    assert!(!file_path.exists()); // Original should be gone
    assert!(dest_dir.join("test_move.txt").exists());
}

#[test]
fn test_copy_items_tracked_reports_dest_without_overwrite() {
    // A copy without a collision captures the actual destination and returns overwrote=false
    // (#560).
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();
    let source_dir = temp_path.join("source");
    std::fs::create_dir(&source_dir).expect("source dir");
    let file_path = source_dir.join("tracked.txt");
    File::create(&file_path).expect("file");
    let dest_dir = temp_path.join("dest");
    std::fs::create_dir(&dest_dir).expect("dest dir");

    let dests = transfer::copy_items(
        std::slice::from_ref(&file_path),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::ASK,
    )
    .expect("tracked copy");

    assert_eq!(dests.len(), 1);
    // The captured actual destination is the shell's long-form path while the expected value can
    // be tempfile's short-name path, so verify by file_name and the existence of the real item
    // rather than by the full path string (a measure for the 8.3 names of the CI runner).
    assert_eq!(
        dests[0].dest.file_name().and_then(|n| n.to_str()),
        Some("tracked.txt")
    );
    assert!(dests[0].dest.exists());
    assert!(!dests[0].overwrote);
    assert!(dest_dir.join("tracked.txt").exists());
}

// The overwrite judgment (copying to a destination that already exists) by default makes Win32
// show the OS confirmation dialog and blocks the test, so it is not done with
// `preapproved = false`. The judgment logic is verified by the unit tests of the pure function
// `build_outcomes` in transfer.rs (build_outcomes_existing_dest_is_overwrite etc.).

#[test]
fn copy_items_preapproved_overwrites_without_a_confirmation_dialog() {
    // Folder sync (#940) has the overwrite approved before execution, so the OS confirmation
    // dialog is suppressed (`FOF_NOCONFIRMATION`). If it is not suppressed, the test blocks
    // here, and in the real app it becomes the state "the sync stops waiting for a response
    // although the preview was approved".
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();
    let source_dir = temp_path.join("source");
    std::fs::create_dir(&source_dir).expect("source dir");
    let file_path = source_dir.join("dup.txt");
    std::fs::write(&file_path, b"NEW").expect("write src");
    let dest_dir = temp_path.join("dest");
    std::fs::create_dir(&dest_dir).expect("dest dir");
    std::fs::write(dest_dir.join("dup.txt"), b"OLD").expect("write dest");

    let dests = transfer::copy_items(
        std::slice::from_ref(&file_path),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("preapproved copy");

    assert_eq!(
        std::fs::read(dest_dir.join("dup.txt")).expect("read dest"),
        b"NEW",
        "a pre-approved overwrite should be executed without a confirmation"
    );
    assert_eq!(dests.len(), 1);
    assert!(
        dests[0].overwrote,
        "it should report that an overwrite happened"
    );
}

/// The result that the 4 policies of unattended mode give the destination without showing a
/// confirmation dialog (#1448).
///
/// **If a dialog is shown, this test blocks**, so it also measures at the same time that "the
/// confirmation is suppressed" (the same stance as
/// `copy_items_preapproved_overwrites_without_a_confirmation_dialog`). The contents of the
/// destination are checked because what happens when a policy is mixed up is not "a
/// confirmation appears" but "a different action runs silently" — even if only
/// `FOF_NOCONFIRMATION` is set and the bits for rename or timestamp comparison are dropped,
/// everything passes as "success" unless the contents are looked at.
#[test]
fn unattended_policies_land_their_own_result_without_a_dialog() {
    use crate::domain::job_ui::UnattendedPolicy;

    let _com = ComScope::new();

    // Make the source **newer** than the destination (the direction in which `KeepNewer` falls
    // to the overwrite side).
    //
    // Separate the modification times **explicitly**. If we rely on the order of writing, the 2
    // writes get the same timestamp (the system clock's update interval is about 15.6ms by
    // measurement) and `FOFX_KEEPNEWERFILE` judges it "not newer" and leaves the existing one —
    // it would fail because of how the measurement is made, not because of the policy's
    // implementation.
    let fixture = |name: &str| {
        let temp_dir = TempDir::new().expect("temp dir");
        let source_dir = temp_dir.path().join("source");
        let dest_dir = temp_dir.path().join("dest");
        std::fs::create_dir(&source_dir).expect("source dir");
        std::fs::create_dir(&dest_dir).expect("dest dir");
        let src = source_dir.join(name);
        let dest = dest_dir.join(name);
        std::fs::write(&dest, b"OLD").expect("write dest");
        std::fs::write(&src, b"NEW").expect("write src");
        let day = std::time::Duration::from_secs(24 * 60 * 60);
        let now = std::time::SystemTime::now();
        std::fs::File::options()
            .write(true)
            .open(&dest)
            .expect("open dest")
            .set_modified(now - day * 2)
            .expect("set dest mtime");
        std::fs::File::options()
            .write(true)
            .open(&src)
            .expect("open src")
            .set_modified(now - day)
            .expect("set src mtime");
        (temp_dir, src, dest_dir)
    };

    // Overwrite: the contents of the destination are replaced.
    let (_tmp, src, dest_dir) = fixture("dup.txt");
    transfer::copy_items(
        std::slice::from_ref(&src),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::Overwrite),
    )
    .expect("overwrite");
    assert_eq!(
        std::fs::read(dest_dir.join("dup.txt")).expect("read dest"),
        b"NEW",
        "overwrite was chosen but the destination is still old"
    );

    // Skip: the destination stays as it is and nothing is added next to it (it is not
    // substituted by a rename).
    let (_tmp, src, dest_dir) = fixture("dup.txt");
    transfer::copy_items(
        std::slice::from_ref(&src),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::Skip),
    )
    .expect("skip");
    assert_eq!(
        std::fs::read(dest_dir.join("dup.txt")).expect("read dest"),
        b"OLD",
        "skip was chosen but the destination was rewritten"
    );
    assert_eq!(
        std::fs::read_dir(&dest_dir).expect("read dir").count(),
        1,
        "skip was chosen but a duplicate under another name was made"
    );

    // Keep both: the destination stays as it is and a second item under another name is made.
    let (_tmp, src, dest_dir) = fixture("dup.txt");
    transfer::copy_items(
        std::slice::from_ref(&src),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::KeepBoth),
    )
    .expect("keep both");
    assert_eq!(
        std::fs::read(dest_dir.join("dup.txt")).expect("read dest"),
        b"OLD",
        "keep both was chosen but the existing one was overwritten"
    );
    assert_eq!(
        std::fs::read_dir(&dest_dir).expect("read dir").count(),
        2,
        "keep both was chosen but there is only 1 item"
    );

    // "Keep the newer one": the source is newer, so it is replaced. **It does not become 2 items by
    // renaming.**
    let (_tmp, src, dest_dir) = fixture("dup.txt");
    transfer::copy_items(
        std::slice::from_ref(&src),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::KeepNewer),
    )
    .expect("keep newer");
    assert_eq!(
        std::fs::read(dest_dir.join("dup.txt")).expect("read dest"),
        b"NEW",
        "the source is newer but it did not remain"
    );
    assert_eq!(
        std::fs::read_dir(&dest_dir).expect("read dir").count(),
        1,
        "\"Keep the newer one\" was chosen but a duplicate under another name was made"
    );
}

/// When the **destination** is locked in an unattended-mode overwrite, the row for the miss
/// names the holder (#1348).
///
/// `COPYENGINE_E_SHARING_VIOLATION_DEST` carries only `src` in the Post event, so the target to
/// query for the holder is the expected destination that `expected_dest` builds — here the
/// process itself is the holder (it keeps it open with `share_mode(0)`).
#[test]
fn unattended_copy_onto_a_locked_dest_names_the_holder() {
    use crate::domain::file_system::{FailureDetail, UnfinishedKind};
    use crate::domain::job_ui::UnattendedPolicy;
    use std::os::windows::fs::OpenOptionsExt;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let source_dir = temp_dir.path().join("source");
    let dest_dir = temp_dir.path().join("dest");
    std::fs::create_dir(&source_dir).expect("source dir");
    std::fs::create_dir(&dest_dir).expect("dest dir");
    let src = source_dir.join("dup.txt");
    let dest = dest_dir.join("dup.txt");
    std::fs::write(&src, b"NEW").expect("write src");
    std::fs::write(&dest, b"OLD").expect("write dest");
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&dest)
        .expect("lock dest");

    let (outcome, _result) = transfer::copy_items_partial(
        std::slice::from_ref(&src),
        None,
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::Overwrite),
        false,
    );

    assert_eq!(
        outcome.unfinished.len(),
        1,
        "the locked destination should remain as a miss: {:?}",
        outcome.unfinished
    );
    let item = &outcome.unfinished[0];
    assert_eq!(item.src, src);
    let UnfinishedKind::Failed { detail } = &item.kind else {
        panic!(
            "the locked destination should be reported as Failed: {:?}",
            item.kind
        );
    };
    let FailureDetail::Localized { key, args } = detail else {
        panic!("the in-use detail should be Localized: {detail:?}");
    };
    assert_eq!(*key, transfer::TRANSFER_REPORT_DETAIL_IN_USE_KEY);
    let apps = args
        .iter()
        .find(|(name, _)| *name == "apps")
        .map(|(_, value)| value.clone())
        .expect("there should be an apps argument");
    let expected_pid = format!("PID {}", std::process::id());
    match apps {
        crate::domain::error::ErrorDetail::Raw(text) => {
            assert!(
                text.contains(&expected_pid),
                "the own process should be named as the holder: {text}"
            );
        }
        other => panic!("apps should be Raw: {other:?}"),
    }
}

/// When the **source** is locked in an unattended-mode move, the row for the miss names the
/// holder (#1348).
///
/// `COPYENGINE_E_SHARING_VIOLATION_SRC` (or the equivalent in-use code) is the route that
/// queries `src` as it is.
#[test]
fn unattended_move_of_a_locked_source_names_the_holder() {
    use crate::domain::file_system::{FailureDetail, UnfinishedKind};
    use crate::domain::job_ui::UnattendedPolicy;
    use std::os::windows::fs::OpenOptionsExt;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let source_dir = temp_dir.path().join("source");
    let dest_dir = temp_dir.path().join("dest");
    std::fs::create_dir(&source_dir).expect("source dir");
    std::fs::create_dir(&dest_dir).expect("dest dir");
    let src = source_dir.join("locked.txt");
    std::fs::write(&src, b"NEW").expect("write src");
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&src)
        .expect("lock src");

    let (outcome, _result) = transfer::move_items_partial(
        std::slice::from_ref(&src),
        None,
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::Overwrite),
    );

    assert_eq!(
        outcome.unfinished.len(),
        1,
        "the locked source should remain as a miss: {:?}",
        outcome.unfinished
    );
    let item = &outcome.unfinished[0];
    assert_eq!(item.src, src);
    let UnfinishedKind::Failed { detail } = &item.kind else {
        panic!(
            "the locked source should be reported as Failed: {:?}",
            item.kind
        );
    };
    let FailureDetail::Localized { key, args } = detail else {
        panic!("the measured hr was not treated as an in-use code (arrived as Raw): {detail:?}");
    };
    assert_eq!(*key, transfer::TRANSFER_REPORT_DETAIL_IN_USE_KEY);
    let apps = args
        .iter()
        .find(|(name, _)| *name == "apps")
        .map(|(_, value)| value.clone())
        .expect("there should be an apps argument");
    let expected_pid = format!("PID {}", std::process::id());
    match apps {
        crate::domain::error::ErrorDetail::Raw(text) => {
            assert!(
                text.contains(&expected_pid),
                "the own process should be named as the holder: {text}"
            );
        }
        other => panic!("apps should be Raw: {other:?}"),
    }
    assert!(src.exists(), "the locked source remains");
}

/// With "Keep the newer one", **the existing item remains when the source is older** (#1448).
///
/// Only paired with the forward direction above (the source is newer) can it be said that
/// `FOFX_KEEPNEWERFILE` looks at the timestamps — with the forward direction alone it cannot be
/// told apart from something that overwrites unconditionally with `FOF_NOCONFIRMATION`. If this
/// falls to the overwrite side, it becomes an accident that pours an old backup over new real
/// data.
#[test]
fn keep_newer_leaves_a_newer_destination_alone() {
    use crate::domain::job_ui::UnattendedPolicy;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let source_dir = temp_dir.path().join("source");
    let dest_dir = temp_dir.path().join("dest");
    std::fs::create_dir(&source_dir).expect("source dir");
    std::fs::create_dir(&dest_dir).expect("dest dir");

    let src = source_dir.join("dup.txt");
    let dest = dest_dir.join("dup.txt");
    std::fs::write(&src, b"OLD").expect("write src");
    std::fs::write(&dest, b"NEW").expect("write dest");
    let day = std::time::Duration::from_secs(24 * 60 * 60);
    let now = std::time::SystemTime::now();
    std::fs::File::options()
        .write(true)
        .open(&src)
        .expect("open src")
        .set_modified(now - day * 2)
        .expect("set src mtime");
    std::fs::File::options()
        .write(true)
        .open(&dest)
        .expect("open dest")
        .set_modified(now - day)
        .expect("set dest mtime");

    transfer::copy_items(
        std::slice::from_ref(&src),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::KeepNewer),
    )
    .expect("keep newer");

    assert_eq!(
        std::fs::read(&dest).expect("read dest"),
        b"NEW",
        "the destination is newer but it was overwritten"
    );
    assert_eq!(
        std::fs::read_dir(&dest_dir).expect("read dir").count(),
        1,
        "the side that should remain was multiplied under another name"
    );
}

/// The 4 policies when carrying into an existing folder (#1448). **The granularity matches the
/// cross-FS route.**
///
/// The cross-FS streaming route merges folders with `create_dir` and applies the policy per
/// colliding file. If only the local one dropped whole top-level folders, then merely because a
/// folder of the same name exists at the destination, nothing below it would be carried and it
/// would return success, so **the same setting and the same operation would differ by the kind
/// of destination**.
#[test]
fn unattended_policies_merge_into_an_existing_folder() {
    use crate::domain::job_ui::UnattendedPolicy;

    let _com = ComScope::new();

    // Create `source/box/{dup.txt, fresh.txt}` and `dest/box/dup.txt`.
    let fixture = || {
        let temp_dir = TempDir::new().expect("temp dir");
        let src_box = temp_dir.path().join("source").join("box");
        let dest_dir = temp_dir.path().join("dest");
        let dest_box = dest_dir.join("box");
        std::fs::create_dir_all(&src_box).expect("source box");
        std::fs::create_dir_all(&dest_box).expect("dest box");
        std::fs::write(dest_box.join("dup.txt"), b"OLD").expect("write dest dup");
        std::fs::write(src_box.join("dup.txt"), b"NEW").expect("write src dup");
        std::fs::write(src_box.join("fresh.txt"), b"NEW").expect("write src fresh");
        (temp_dir, src_box, dest_dir, dest_box)
    };

    // Skip: the colliding `dup.txt` stays as at the destination, and the non-colliding
    // `fresh.txt` is carried.
    let (_tmp, src_box, dest_dir, dest_box) = fixture();
    transfer::copy_items(
        std::slice::from_ref(&src_box),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::Skip),
    )
    .expect("skip");
    assert_eq!(
        std::fs::read(dest_box.join("dup.txt")).expect("read dup"),
        b"OLD",
        "the colliding file was overwritten"
    );
    assert!(
        dest_box.join("fresh.txt").exists(),
        "even the non-colliding file was dropped (is the whole folder being skipped?)"
    );

    // Overwrite: merge and replace the colliding file.
    let (_tmp, src_box, dest_dir, dest_box) = fixture();
    transfer::copy_items(
        std::slice::from_ref(&src_box),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::Overwrite),
    )
    .expect("overwrite");
    assert_eq!(
        std::fs::read(dest_box.join("dup.txt")).expect("read dup"),
        b"NEW"
    );
    assert!(dest_box.join("fresh.txt").exists());
}

/// "Keep both" also merges into the existing folder, and **only files are renamed** (#1448).
///
/// Passed as it is, `FOF_RENAMEONCOLLISION` **creates the whole folder under another name and
/// adds not one item to the existing one** (found by in-app measurement: when `box` exists,
/// `box - コピー` is made and `box\fresh.txt` is not created). `expand_colliding_folders` opens
/// the colliding folder and passes the leaves to the shell, aligning it to the same merge
/// granularity as the other policies.
///
/// **The spelling of the other name is not checked.** The OS and the locale decide it; the
/// measurement on Japanese Windows was `dup - コピー.txt`, and the spelling the OS confirmation
/// dialog of the same environment gives is `dup (2).txt` — even those two did not match. What
/// is checked is 3 points: "the existing one is as it was", "it was merged" and "one item was
/// added".
#[test]
fn keep_both_merges_and_renames_only_the_colliding_file() {
    use crate::domain::job_ui::UnattendedPolicy;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let src_box = temp_dir.path().join("source").join("box");
    let dest_dir = temp_dir.path().join("dest");
    let dest_box = dest_dir.join("box");
    std::fs::create_dir_all(&src_box).expect("source box");
    std::fs::create_dir_all(&dest_box).expect("dest box");
    std::fs::write(dest_box.join("dup.txt"), b"OLD").expect("write dest dup");
    std::fs::write(src_box.join("dup.txt"), b"NEW").expect("write src dup");
    std::fs::write(src_box.join("fresh.txt"), b"NEW").expect("write src fresh");

    transfer::copy_items(
        std::slice::from_ref(&src_box),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::KeepBoth),
    )
    .expect("keep both");

    assert_eq!(
        std::fs::read(dest_box.join("dup.txt")).expect("read dup"),
        b"OLD",
        "the existing one was overwritten"
    );
    assert!(
        dest_box.join("fresh.txt").exists(),
        "it did not merge into the existing folder (is the whole folder renamed?)"
    );
    let folders = std::fs::read_dir(&dest_dir)
        .expect("read dest")
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .count();
    assert_eq!(folders, 1, "the folder was multiplied under another name");
    // It grows by the amount of the colliding `dup.txt` (existing 1 + renamed 1 + new 1).
    let files = std::fs::read_dir(&dest_box)
        .expect("read dest box")
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_file())
        .count();
    assert_eq!(
        files, 3,
        "the colliding file did not remain under another name"
    );
}

/// "Keep the newer one" **merges** (#1448; paired with the above to pin the difference in
/// granularity).
///
/// `FOFX_KEEPNEWERFILE` compares timestamps instead of renaming, so it mixes what is below into
/// the existing folder and keeps the newer side per file. If this behaves the same as
/// `FOF_RENAMEONCOLLISION`, the mapping of the policies has been folded into one.
#[test]
fn keep_newer_merges_into_a_colliding_folder() {
    use crate::domain::job_ui::UnattendedPolicy;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let src_box = temp_dir.path().join("source").join("box");
    let dest_dir = temp_dir.path().join("dest");
    let dest_box = dest_dir.join("box");
    std::fs::create_dir_all(&src_box).expect("source box");
    std::fs::create_dir_all(&dest_box).expect("dest box");
    let dest_dup = dest_box.join("dup.txt");
    let src_dup = src_box.join("dup.txt");
    std::fs::write(&dest_dup, b"OLD").expect("write dest dup");
    std::fs::write(&src_dup, b"NEW").expect("write src dup");
    std::fs::write(src_box.join("fresh.txt"), b"NEW").expect("write src fresh");
    // Separate the timestamps explicitly (relying on the order of writing can give the same
    // timestamp; see the other tests in the same file).
    let day = std::time::Duration::from_secs(24 * 60 * 60);
    let now = std::time::SystemTime::now();
    std::fs::File::options()
        .write(true)
        .open(&dest_dup)
        .expect("open dest dup")
        .set_modified(now - day * 2)
        .expect("set dest mtime");
    std::fs::File::options()
        .write(true)
        .open(&src_dup)
        .expect("open src dup")
        .set_modified(now - day)
        .expect("set src mtime");

    transfer::copy_items(
        std::slice::from_ref(&src_box),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::KeepNewer),
    )
    .expect("keep newer");

    assert_eq!(
        std::fs::read(&dest_dup).expect("read dup"),
        b"NEW",
        "the source is newer but it did not remain"
    );
    assert!(
        dest_box.join("fresh.txt").exists(),
        "it did not merge into the existing folder"
    );
    let folders = std::fs::read_dir(&dest_dir)
        .expect("read dest")
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .count();
    assert_eq!(folders, 1, "the folder was multiplied under another name");
}

/// The same policy takes effect for a move too (#1448). The flag mapping is shared with copy,
/// but if the `move_items` route does not pass the policy, this fails.
///
/// It also checks that **a skipped item remains at the source** — a move is "carry and delete",
/// so if something that was not carried has been deleted, that is a loss.
#[test]
fn unattended_skip_keeps_the_source_of_what_it_did_not_move() {
    use crate::domain::job_ui::UnattendedPolicy;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let source_dir = temp_dir.path().join("source");
    let dest_dir = temp_dir.path().join("dest");
    std::fs::create_dir(&source_dir).expect("source dir");
    std::fs::create_dir(&dest_dir).expect("dest dir");

    let hit = source_dir.join("hit.txt");
    let fresh = source_dir.join("fresh.txt");
    std::fs::write(dest_dir.join("hit.txt"), b"OLD").expect("write dest");
    std::fs::write(&hit, b"NEW").expect("write hit");
    std::fs::write(&fresh, b"NEW").expect("write fresh");

    transfer::move_items(
        &[hit.clone(), fresh.clone()],
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::Skip),
    )
    .expect("a skipped item is not reported as a miss");

    assert!(
        hit.exists(),
        "an item that was not carried was deleted from the source"
    );
    assert_eq!(
        std::fs::read(dest_dir.join("hit.txt")).expect("read dest"),
        b"OLD"
    );
    assert!(
        !fresh.exists(),
        "an item that was carried remains at the source"
    );
    assert!(dest_dir.join("fresh.txt").exists());
}

/// **Rows under a folder carried under another name point under that other name** (#2246).
///
/// Copy under another name (#1473) takes effect for folders too. If it is merged by an
/// unattended-mode skip into the container `dest\renamed`, which already exists at the
/// destination under another name, and the colliding `hit.txt` inside it is left out, 1 row
/// remains in the listing. If that row's `rel_dir` starts from the real name `box`, the retry
/// creates a nonexistent `dest\box\` and drops it there, instead of `dest\renamed\` made under
/// the other name.
#[test]
fn renamed_folder_skip_rows_are_placed_under_the_dest_name() {
    use crate::domain::job_ui::UnattendedPolicy;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let src_box = temp_dir.path().join("source").join("box");
    let dest_dir = temp_dir.path().join("dest");
    let dest_renamed = dest_dir.join("renamed");
    std::fs::create_dir_all(&src_box).expect("source box");
    std::fs::create_dir_all(&dest_renamed).expect("dest renamed");
    let hit = src_box.join("hit.txt");
    std::fs::write(&hit, b"NEW").expect("write hit");
    std::fs::write(src_box.join("fresh.txt"), b"NEW").expect("write fresh");
    std::fs::write(dest_renamed.join("hit.txt"), b"OLD").expect("write dest hit");

    let (outcome, result) = transfer::copy_items_partial(
        std::slice::from_ref(&src_box),
        Some(&[Some("renamed".to_string())]),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::Skip),
        false,
    );
    result.expect("a skipped item is not reported as a miss");

    // Precondition: it was merged into the container under the other name, and the container
    // under the real name was not created.
    assert!(dest_renamed.join("fresh.txt").exists());
    assert!(
        !dest_dir.join("box").exists(),
        "the container under the real name was created"
    );

    let row = outcome
        .unfinished
        .iter()
        .find(|u| u.name == "hit.txt")
        .unwrap_or_else(|| {
            panic!(
                "the skipped hit.txt is not in the listing: {:?}",
                outcome.unfinished
            )
        });
    assert_eq!(row.top_src, src_box, "the owner is the submitted folder");
    assert_eq!(
        row.rel_dir,
        vec!["renamed".to_string()],
        "the head of the placement is the name the container goes by at the destination"
    );
}

/// **The `(source, actual destination)` pairs the shell really wrote, including those below,
/// are listed in `verify_pairs`** (#1387).
///
/// Copies 1 file and a folder holding 2 items below it, and checks that the pairs for the 3
/// files line up with their actual destinations. It fails with a mutation that makes the capture
/// `None`/empty and with one that drops what is below (queues only the top level). The folder's
/// own pair may also be included (the narrowing is on the verification side), so it is checked
/// by "contains" rather than by count.
#[test]
fn copy_items_partial_reports_every_written_file_in_verify_pairs() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let src_dir = temp_dir.path().join("source");
    let dest_dir = temp_dir.path().join("dest");
    let folder = src_dir.join("box");
    std::fs::create_dir_all(&folder).expect("source box");
    std::fs::create_dir_all(&dest_dir).expect("dest");
    let solo = src_dir.join("solo.txt");
    let a = folder.join("a.txt");
    let b = folder.join("b.txt");
    for p in [&solo, &a, &b] {
        std::fs::write(p, b"DATA").expect("write source file");
    }

    let (outcome, result) = transfer::copy_items_partial(
        &[solo.clone(), folder.clone()],
        None,
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(crate::domain::job_ui::UnattendedPolicy::Skip),
        true,
    );
    result.expect("the copy should succeed");

    let pairs = outcome
        .verify_pairs
        .expect("a local transfer can name the landing, so Some");
    let lower = |p: &Path| p.to_string_lossy().to_lowercase();
    for (src, dest) in [
        (&solo, dest_dir.join("solo.txt")),
        (&a, dest_dir.join("box").join("a.txt")),
        (&b, dest_dir.join("box").join("b.txt")),
    ] {
        assert!(
            pairs
                .iter()
                .any(|p| lower(&p.src) == lower(src) && lower(&p.dest) == lower(&dest)),
            "({}, {}) is not in verify_pairs: {pairs:?}",
            src.display(),
            dest.display()
        );
        assert!(dest.exists(), "precondition: it was actually written");
    }
    // A pair below carries the material by which the listing's retry can put it back into the
    // original hierarchy (the same attribution as an unfinished row). If built with
    // `from_paths`, `top_src` becomes itself and `rel_dir` is empty, and the retry places it
    // again directly under the destination.
    let inner = pairs
        .iter()
        .find(|p| lower(&p.src) == lower(&a))
        .expect("a.txt below");
    assert_eq!(lower(&inner.top_src), lower(&folder));
    assert_eq!(inner.rel_dir, vec!["box".to_string()]);
    assert_eq!(inner.name, "a.txt");
}

/// A copy that does not request verification does not build the landing pairs (`None`). It fails
/// with a mutation that ignores the flag and always builds them — that would make a transfer
/// that does no verification pay for the attribution computation of everything captured (on a
/// NAS, the round trips of `match_key`).
#[test]
fn copy_items_partial_without_verify_builds_no_pairs() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let src_dir = temp_dir.path().join("source");
    let dest_dir = temp_dir.path().join("dest");
    std::fs::create_dir_all(&src_dir).expect("source");
    std::fs::create_dir_all(&dest_dir).expect("dest");
    let solo = src_dir.join("solo.txt");
    std::fs::write(&solo, b"DATA").expect("write source file");

    let (outcome, result) = transfer::copy_items_partial(
        std::slice::from_ref(&solo),
        None,
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(crate::domain::job_ui::UnattendedPolicy::Skip),
        false,
    );
    result.expect("the copy should succeed");

    assert!(
        dest_dir.join("solo.txt").exists(),
        "precondition: it was actually written"
    );
    assert!(outcome.verify_pairs.is_none());
}

/// Carries a folder that **the shell made under another name, container and all**, with "keep
/// both", and makes 1 item below it fail (#2257). `prepare` decides the shape of the collision
/// (what already exists on the destination side, how the source is made).
///
/// `spell` is the spelling of the source to submit (the real item is the same `box`). It is used
/// to check that the owner can be looked up even when passed in a spelling different from the
/// one the shell reports.
///
/// It returns `(destination folder, name of the actual destination, rel_dir of the failed
/// row)`. The spelling of the rename is decided by the OS and the locale, so the name of the
/// actual destination is taken from `dests` (the capture) and compared.
fn keep_both_renamed_box_with_a_failed_descendant(
    spell: impl FnOnce(&Path) -> PathBuf,
    prepare: impl FnOnce(&Path, &Path, &Path),
) -> (TempDir, PathBuf, String, Vec<String>) {
    use crate::domain::job_ui::UnattendedPolicy;
    use std::os::windows::fs::OpenOptionsExt;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let content = temp_dir.path().join("content");
    let src_box = temp_dir.path().join("source").join("box");
    let dest_dir = temp_dir.path().join("dest");
    std::fs::create_dir_all(content.join("inner")).expect("content");
    std::fs::create_dir_all(src_box.parent().unwrap()).expect("source");
    std::fs::create_dir_all(&dest_dir).expect("dest");
    std::fs::write(content.join("ok.txt"), b"x").expect("write ok");
    std::fs::write(content.join("inner").join("locked.txt"), b"x").expect("write locked");
    prepare(&content, &src_box, &dest_dir);
    // Keep open a handle that allows no sharing at all = the shell cannot read and fails.
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(src_box.join("inner").join("locked.txt"))
        .expect("lock");

    let submitted = spell(&src_box);
    let (outcome, result) = transfer::copy_items_partial(
        std::slice::from_ref(&submitted),
        None,
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::KeepBoth),
        false,
    );
    assert!(
        result.is_err(),
        "precondition: the one locked item is returned as a failure"
    );

    // Precondition: the shell made the container under another name (the captured actual
    // destination is not the requested `box`).
    let placed = outcome
        .dests
        .iter()
        .find(|d| d.src == submitted)
        .unwrap_or_else(|| panic!("container's actual dest not captured: {:?}", outcome.dests));
    let placed_name = placed
        .dest
        .file_name()
        .expect("name of the actual destination")
        .to_string_lossy()
        .into_owned();
    assert_ne!(
        placed_name, "box",
        "precondition: the shell did not make the container under another name"
    );
    assert!(
        dest_dir.join(&placed_name).join("ok.txt").exists(),
        "precondition: the side that could be carried is inside the container under the other name"
    );

    let row = outcome
        .unfinished
        .iter()
        .find(|u| u.name == "locked.txt")
        .unwrap_or_else(|| panic!("locked.txt (failed) not in list: {:?}", outcome.unfinished));
    assert_eq!(row.top_src, submitted, "the owner is the submitted folder");
    let rel_dir = row.rel_dir.clone();
    (temp_dir, dest_dir, placed_name, rel_dir)
}

/// A collision of **source folder × destination file** (#2257). Both sides are not folders, so
/// `expand_colliding_folders` does not descend, and the shell makes the container under another
/// name. If the row starts from `box`, the retry tries to dig under the destination's **file**
/// `box` and fails.
#[test]
fn keep_both_rows_under_a_folder_renamed_past_a_file_use_the_real_name() {
    let (_tmp, dest_dir, placed_name, rel_dir) = keep_both_renamed_box_with_a_failed_descendant(
        Path::to_path_buf,
        |content, src_box, dest_dir| {
            std::fs::rename(content, src_box).expect("move content into box");
            std::fs::write(dest_dir.join("box"), b"FILE").expect("dest file");
        },
    );
    assert_eq!(rel_dir, vec![placed_name.clone(), "inner".to_string()]);
    assert!(dest_dir.join(&placed_name).join("inner").is_dir());
}

/// Carries the same shape as above, **passing the source with letter case different from the
/// real item** (the review of PR#2259). The failure row the shell reports arrives in the actual
/// spelling (`...\source\box\inner\locked.txt`), so the owner cannot be found by a literal
/// containment check against the submitted `...\SOURCE\BOX`. If it cannot be looked up through
/// `match_key`, `top_src` disagrees with the submitted item and the retry discards this row.
#[test]
fn keep_both_rows_find_their_owner_when_the_source_is_spelled_differently() {
    let (_tmp, _dest_dir, placed_name, rel_dir) = keep_both_renamed_box_with_a_failed_descendant(
        // `<temp>\source\box` → `<temp>\SOURCE\BOX` (the real item is the same).
        |src_box| {
            src_box
                .parent()
                .unwrap()
                .with_file_name("SOURCE")
                .join("BOX")
        },
        |content, src_box, dest_dir| {
            std::fs::rename(content, src_box).expect("move content into box");
            std::fs::write(dest_dir.join("box"), b"FILE").expect("dest file");
        },
    );
    assert_eq!(rel_dir, vec![placed_name, "inner".to_string()]);
}

/// A collision of **source junction × a folder of the same name at the destination** (#2257).
/// A reparse point is not descended into (#1516), so it is not merged, and the shell makes the
/// container under another name and copies the contents over. If the row starts from `box`, the
/// retry **silently mixes into the user's existing `dest\box\`** — the most harmful shape.
#[test]
fn keep_both_rows_under_a_renamed_junction_do_not_point_into_the_existing_folder() {
    let (_tmp, dest_dir, placed_name, rel_dir) = keep_both_renamed_box_with_a_failed_descendant(
        Path::to_path_buf,
        |content, src_box, dest_dir| {
            crate::tests::links::make_junction(src_box, content);
            std::fs::create_dir(dest_dir.join("box")).expect("dest box");
            std::fs::write(dest_dir.join("box").join("mine.txt"), b"MINE").expect("mine");
        },
    );
    assert_eq!(rel_dir, vec![placed_name.clone(), "inner".to_string()]);
    assert!(
        !dest_dir.join("box").join("inner").exists(),
        "precondition: nothing was added to the existing box"
    );
}

/// When **moving** into an existing folder, no empty source folder is left (P2 of PR#1909).
///
/// For a folder descended into for the merge, only the children are queued into `MoveItem`, and
/// the folder itself is not moved. If it is not cleaned up, an empty shell remains at the source
/// even after everything is carried, and to the user it looks like **it was only copied although
/// it was moved**.
#[test]
fn moving_into_an_existing_folder_leaves_no_empty_source() {
    use crate::domain::job_ui::UnattendedPolicy;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let src_box = temp_dir.path().join("source").join("box");
    let dest_dir = temp_dir.path().join("dest");
    let dest_box = dest_dir.join("box");
    std::fs::create_dir_all(&src_box).expect("source box");
    std::fs::create_dir_all(&dest_box).expect("dest box");
    // There is no collision at all, so all the children below are carried and the source becomes
    // empty.
    std::fs::write(src_box.join("fresh.txt"), b"NEW").expect("write src fresh");
    std::fs::write(dest_box.join("other.txt"), b"OLD").expect("write dest other");

    transfer::move_items(
        std::slice::from_ref(&src_box),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::Skip),
    )
    .expect("move");

    assert!(
        dest_box.join("fresh.txt").exists(),
        "the child was not carried"
    );
    assert!(
        dest_box.join("other.txt").exists(),
        "something that was originally at the destination was deleted"
    );
    assert!(
        !src_box.exists(),
        "the emptied source folder remains (the move looks like a copy)"
    );
}

/// **A source folder that still holds a skipped child is not deleted** (P2 of PR#1909).
///
/// If this were wrapped up with `remove_dir_all` or the like, the file the user decided "not to
/// carry" would be deleted along with it. `remove_dir` fails unless the folder is empty, so this
/// invariant holds without adding a check — this test **measures that it holds**.
#[test]
fn moving_keeps_a_source_folder_that_still_holds_a_skipped_child() {
    use crate::domain::job_ui::UnattendedPolicy;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let src_box = temp_dir.path().join("source").join("box");
    let dest_dir = temp_dir.path().join("dest");
    let dest_box = dest_dir.join("box");
    std::fs::create_dir_all(&src_box).expect("source box");
    std::fs::create_dir_all(&dest_box).expect("dest box");
    std::fs::write(dest_box.join("dup.txt"), b"OLD").expect("write dest dup");
    std::fs::write(src_box.join("dup.txt"), b"NEW").expect("write src dup");
    std::fs::write(src_box.join("fresh.txt"), b"NEW").expect("write src fresh");

    transfer::move_items(
        std::slice::from_ref(&src_box),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::Skip),
    )
    .expect("move");

    assert!(
        src_box.join("dup.txt").exists(),
        "the skipped child was deleted"
    );
    assert_eq!(
        std::fs::read(src_box.join("dup.txt")).expect("read skipped"),
        b"NEW"
    );
    assert!(
        !src_box.join("fresh.txt").exists(),
        "the child that was carried remains at the source"
    );
    assert!(dest_box.join("fresh.txt").exists());
    assert_eq!(
        std::fs::read(dest_box.join("dup.txt")).expect("read dest dup"),
        b"OLD",
        "the colliding destination was overwritten"
    );
}

/// Skip drops **only the colliding item** (#1448).
///
/// If even non-colliding items were dropped, an unattended-mode bulk copy would become
/// "succeeded but nothing was carried". It also checks at the same time that the dropped items
/// are not reported as misses (`ItemsNotTransferred` #1720) — the transfer simply did not happen
/// as the user chose, which is not a failure.
#[test]
fn unattended_skip_drops_only_the_colliding_item() {
    use crate::domain::job_ui::UnattendedPolicy;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let source_dir = temp_dir.path().join("source");
    let dest_dir = temp_dir.path().join("dest");
    std::fs::create_dir(&source_dir).expect("source dir");
    std::fs::create_dir(&dest_dir).expect("dest dir");

    let hit = source_dir.join("hit.txt");
    let fresh = source_dir.join("fresh.txt");
    std::fs::write(dest_dir.join("hit.txt"), b"OLD").expect("write dest");
    std::fs::write(&hit, b"NEW").expect("write hit");
    std::fs::write(&fresh, b"NEW").expect("write fresh");

    let dests = transfer::copy_items(
        &[hit, fresh],
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::Skip),
    )
    .expect("a skipped item is not reported as a miss");

    assert_eq!(
        std::fs::read(dest_dir.join("hit.txt")).expect("read hit"),
        b"OLD",
        "the colliding item is not carried"
    );
    assert!(
        dest_dir.join("fresh.txt").exists(),
        "the non-colliding item is carried"
    );
    assert_eq!(
        dests.len(),
        1,
        "only the 1 item actually carried is in the results"
    );
}

/// Confirms that a local transfer (`IFileOperation`) notifies real byte progress, which is the
/// material for the transfer speed and the remaining time (#904).
///
/// `IFileOperation` itself does not tell the byte count and gives only the work units of
/// `UpdateProgress`, so the notifying side maps them to "the sum of the real sizes of the top
/// level × the progress ratio". If this breaks, the byte bar and the speed display of the
/// progress dialog silently die at the same time.
#[test]
fn copy_items_reports_real_byte_progress_for_plain_files() {
    use crate::domain::file_system::{ByteProgressScope, ProgressInfo};
    use std::sync::{Arc, Mutex};

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let source_dir = temp_dir.path().join("source");
    let dest_dir = temp_dir.path().join("dest");
    std::fs::create_dir(&source_dir).expect("source dir");
    std::fs::create_dir(&dest_dir).expect("dest dir");

    // Make them larger than 32 KiB (the granularity of the work unit) so that intermediate
    // notifications other than completion are also produced.
    let sizes = [4 * 1024 * 1024usize, 2 * 1024 * 1024];
    let srcs: Vec<PathBuf> = sizes
        .iter()
        .enumerate()
        .map(|(i, size)| {
            let p = source_dir.join(format!("f{i}.bin"));
            std::fs::write(&p, vec![7u8; *size]).expect("write src");
            p
        })
        .collect();
    let expected_total: u64 = sizes.iter().map(|s| *s as u64).sum();

    let seen: Arc<Mutex<Vec<(u64, u64, ByteProgressScope)>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let cb = move |info: ProgressInfo| {
        sink.lock()
            .unwrap()
            .push((info.total_bytes, info.processed_bytes, info.byte_scope));
    };
    let logged: &(dyn Fn(ProgressInfo) + Send + Sync) = &cb;

    // The total is computed on another thread even for a flat transfer (#1234; even the
    // top-level stat is not placed before the start of the transfer), so instead of letting the
    // amount win the race, wait for the settling and then transfer (#2312: under load, the start
    // of the scan thread lagged behind the whole copy and every notification became
    // `Calculating`).
    let settled = total_bytes::settle_scans_before_transfer();
    transfer::copy_items(
        &srcs,
        &dest_dir,
        None,
        Some(logged),
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("copy");

    // If the seam does not take effect (for example `ScanGuard::start` moved to another thread),
    // it goes back to a race, but with no load the scan wins, so the assertions below stay green.
    // Pin it directly by the number of waits.
    assert_eq!(
        settled.waited(),
        1,
        "transferred without waiting for the scan to settle"
    );
    let rows = seen.lock().unwrap().clone();
    assert!(
        rows.iter().all(|r| r.2 != ByteProgressScope::Calculating),
        "transferred without waiting for the scan to settle: {rows:?}"
    );
    let with_bytes: Vec<_> = rows.iter().filter(|r| r.0 > 0).collect();
    assert!(
        !with_bytes.is_empty(),
        "no byte progress was notified at all: {rows:?}"
    );
    for (total, processed, scope) in &with_bytes {
        assert_eq!(
            *total, expected_total,
            "the total bytes differ from the sum of the real sizes"
        );
        assert_eq!(
            *scope,
            ByteProgressScope::Job,
            "whole-job amount: without the Job scope the remaining time cannot be shown"
        );
        assert!(processed <= total, "processed exceeds the total");
    }
    assert_eq!(
        with_bytes.last().map(|r| r.1),
        Some(expected_total),
        "the last notification did not reach the total bytes: {with_bytes:?}"
    );
}

/// Even for a transfer that includes folders, what is below is scanned to get the total byte
/// amount, and byte progress with the `Job` scope, which is the material for the speed and the
/// remaining time, is notified (#1234).
///
/// **The point is to pass files and folders mixed.** With a folder alone, `metadata().len()`
/// returns 0, so even if what is below is not counted it cannot be told apart from "the
/// top-level sum is 0". Here a plain file of 8 MiB and 4 MiB below a folder are mixed, and a
/// **total of 12 MiB** is expected.
///
/// The scan is on another thread, so the settling can come after the start of the transfer
/// (that is the aim of #1234). In a race with the real transfer the scan loses under load
/// (#2312: the start of the scan thread alone lagged behind the whole copy), so here the test
/// waits for the settling and then transfers, and looks only at the mapping to the total that
/// counted what is below. The switch away from `Calculating` is pinned deterministically by the
/// unit tests on the `progress_sink` side.
#[test]
fn copy_items_reports_byte_progress_for_a_tree() {
    use crate::domain::file_system::{ByteProgressScope, ProgressInfo};
    use std::sync::{Arc, Mutex};

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let source_dir = temp_dir.path().join("source");
    let dest_dir = temp_dir.path().join("dest");
    let tree = source_dir.join("tree");
    let nested = tree.join("nested");
    std::fs::create_dir_all(&nested).expect("tree");
    std::fs::create_dir(&dest_dir).expect("dest dir");
    // Put what is below one level deeper, so as to also check that only the direct children of
    // the top level are not being counted.
    std::fs::write(nested.join("inner.bin"), vec![7u8; 4 * 1024 * 1024]).expect("write inner");
    let plain = source_dir.join("plain.bin");
    std::fs::write(&plain, vec![7u8; 8 * 1024 * 1024]).expect("write plain");
    let expected_total = 12 * 1024 * 1024u64;

    let seen: Arc<Mutex<Vec<(u64, u64, ByteProgressScope)>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let cb = move |info: ProgressInfo| {
        sink.lock()
            .unwrap()
            .push((info.total_bytes, info.processed_bytes, info.byte_scope));
    };
    let logged: &(dyn Fn(ProgressInfo) + Send + Sync) = &cb;

    let settled = total_bytes::settle_scans_before_transfer();
    transfer::copy_items(
        &[plain.clone(), tree.clone()],
        &dest_dir,
        None,
        Some(logged),
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("copy");

    assert_eq!(
        settled.waited(),
        1,
        "transferred without waiting for the scan to settle"
    );
    let rows = seen.lock().unwrap().clone();
    assert!(
        rows.iter().all(|r| r.2 != ByteProgressScope::Calculating),
        "transferred without waiting for the scan to settle: {rows:?}"
    );
    let with_bytes: Vec<_> = rows.iter().filter(|r| r.0 > 0).collect();
    assert!(
        !with_bytes.is_empty(),
        "no byte progress was notified at all for a transfer that includes a folder: {rows:?}"
    );
    for (total, processed, scope) in &with_bytes {
        assert_eq!(
            *total, expected_total,
            "the total bytes differ from the sum of the real sizes counted down into what is below"
        );
        assert_eq!(
            *scope,
            ByteProgressScope::Job,
            "whole-job amount: without the Job scope the remaining time cannot be shown"
        );
        assert!(processed <= total, "processed exceeds the total");
    }
    assert_eq!(
        with_bytes.last().map(|r| r.1),
        Some(expected_total),
        "the last notification did not reach the total bytes: {with_bytes:?}"
    );
}

#[test]
fn test_move_items_tracked_reports_dest() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();
    let source_dir = temp_path.join("source");
    std::fs::create_dir(&source_dir).expect("source dir");
    let file_path = source_dir.join("mv.txt");
    File::create(&file_path).expect("file");
    let dest_dir = temp_path.join("dest");
    std::fs::create_dir(&dest_dir).expect("dest dir");

    let dests = transfer::move_items(
        std::slice::from_ref(&file_path),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::ASK,
    )
    .expect("tracked move");

    assert_eq!(dests.len(), 1);
    assert!(!dests[0].overwrote);
    assert!(!file_path.exists());
    assert!(dest_dir.join("mv.txt").exists());
}

#[test]
fn copy_tracked_existing_folder_merges_keeping_dest_only_files() {
    // Copying into a folder of the same name is merged by the OS, as in Explorer (#576). Files
    // specific to the destination folder (ones the source lacks) are preserved, and the source's
    // files are added. The inner files do not collide (keep.txt and new.txt), so the OS overwrite
    // confirmation does not appear and the test does not block.
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp");
    let temp_path = temp_dir.path();

    // Source: src/folder/new.txt
    let src_folder = temp_path.join("src").join("folder");
    std::fs::create_dir_all(&src_folder).expect("src folder");
    std::fs::write(src_folder.join("new.txt"), b"NEW").expect("write new");

    // Destination: dest/folder/keep.txt (a file specific to the destination folder)
    let dest_dir = temp_path.join("dest");
    let dest_folder = dest_dir.join("folder");
    std::fs::create_dir_all(&dest_folder).expect("dest folder");
    std::fs::write(dest_folder.join("keep.txt"), b"KEEP").expect("write keep");

    let dests = transfer::copy_items(
        std::slice::from_ref(&src_folder),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::ASK,
    )
    .expect("tracked copy");

    // It is merged, the destination-specific keep.txt remains, and the source's new.txt is added.
    assert!(
        dest_folder.join("keep.txt").exists(),
        "a file specific to the destination folder should be preserved by the merge (#576)"
    );
    assert!(
        dest_folder.join("new.txt").exists(),
        "the source's file should be added by the merge"
    );
    // A merge into a folder of the same name is overwrote=true (the old contents may be lost, so
    // it is excluded from Undo).
    assert_eq!(dests.len(), 1);
    assert!(dests[0].overwrote);
}

#[test]
fn test_delete_items() {
    let _com = ComScope::new();
    let temp_dir = recycle_bin::temp_dir();
    let temp_path = temp_dir.path();
    let file_path = temp_path.join("test_delete.txt");
    File::create(&file_path).expect("Failed to create file");

    let fs = LocalFileSystem::new();
    let (_trash, result) = Recycled::send(&fs, std::slice::from_ref(&file_path));
    result.expect("Failed to delete items");

    // Wait a bit for async operation? IFileOperation PerformOperations is synchronous usually.
    assert!(!file_path.exists());
}

/// Permanent deletion (#862) removes files and folders without going through the Recycle Bin.
#[test]
fn test_delete_items_permanently() {
    // The local FS can drop FOF_ALLOWUNDO, so it declares permanent deletion.
    assert!(LocalFileSystem::new().supports_permanent_delete());
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();

    let file_path = temp_path.join("permanent.txt");
    std::fs::write(&file_path, "bye").expect("Failed to create file");

    let sub_dir = temp_path.join("permanent_dir");
    std::fs::create_dir(&sub_dir).expect("Failed to create dir");
    std::fs::write(sub_dir.join("child.txt"), "bye").expect("Failed to create child file");

    let fs = LocalFileSystem::new();
    fs.delete_items_permanently(
        &[file_path.clone(), sub_dir.clone()],
        None,
        None,
        None,
        None,
    )
    .expect("Failed to permanently delete");

    assert!(!file_path.exists());
    assert!(!sub_dir.exists());
}

/// If permanent deletion tries to delete just 1 locked item, it fails with
/// `ItemsNotDeletedInUse` and the file remains (#1348).
#[test]
fn permanently_deleting_a_single_locked_item_is_not_ok() {
    use crate::domain::error::AppError;
    use std::os::windows::fs::OpenOptionsExt;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();

    let locked = temp_path.join("locked.txt");
    std::fs::write(&locked, "bye").expect("Failed to create file");
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&locked)
        .expect("Failed to lock file");

    let fs = LocalFileSystem::new();
    let result = fs.delete_items_permanently(std::slice::from_ref(&locked), None, None, None, None);

    let Err(AppError::ItemsNotDeletedInUse { names, apps }) = &result else {
        panic!("permanent deletion of a locked item should fail naming it as in use: {result:?}");
    };
    assert!(names.contains("locked.txt"), "names={names}");
    assert!(
        apps.contains(&format!("PID {}", std::process::id())),
        "apps={apps}"
    );
    assert!(locked.exists(), "the locked item remains");
}

#[test]
fn test_update_last_modified() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let file_path = temp_path.join("test_timestamp.txt");
    File::create(&file_path).expect("Failed to create file");

    let fs = LocalFileSystem::new();

    // Define a time clearly in the past/future
    // Note: Windows FILETIME resolution is high, but SystemTime might vary.
    // Let's use SystemTime::now() + 1 hour.
    let new_time = SystemTime::now() + std::time::Duration::from_secs(3600);

    fs.update_timestamps(&file_path, None, Some(new_time), None, None)
        .expect("Failed to update last modified time");

    let metadata = std::fs::metadata(&file_path).expect("Failed to get metadata");
    let modified = metadata.modified().expect("Failed to get modified time");

    // Check difference. It should be very close to new_time.
    let diff = modified
        .duration_since(new_time)
        .unwrap_or_else(|e| e.duration());

    assert!(diff.as_secs() < 2, "Time difference too large: {:?}", diff);

    // Test Directory
    let dir_path = temp_path.join("test_timestamp_dir");
    std::fs::create_dir(&dir_path).expect("Failed to create dir");

    let new_time_dir = SystemTime::now() - std::time::Duration::from_secs(3600);
    fs.update_timestamps(&dir_path, None, Some(new_time_dir), None, None)
        .expect("Failed to update dir last modified time");

    let metadata_dir = std::fs::metadata(&dir_path).expect("Failed to get dir metadata");
    let modified_dir = metadata_dir
        .modified()
        .expect("Failed to get dir modified time");

    let diff_dir = modified_dir
        .duration_since(new_time_dir)
        .unwrap_or_else(|e| e.duration());

    assert!(
        diff_dir.as_secs() < 2,
        "Dir time difference too large: {:?}",
        diff_dir
    );
}

#[test]
fn test_read_timestamps_roundtrips_created_and_modified() {
    // The created/modified timestamps set by update_timestamps can be read back with
    // read_timestamps (#939).
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let file_path = temp_dir.path().join("ts.txt");
    File::create(&file_path).expect("Failed to create file");

    let fs = LocalFileSystem::new();
    let created = SystemTime::now() - std::time::Duration::from_secs(7200);
    let modified = SystemTime::now() - std::time::Duration::from_secs(3600);
    fs.update_timestamps(&file_path, Some(created), Some(modified), None, None)
        .expect("Failed to set timestamps");

    let read = fs
        .read_timestamps(&file_path)
        .expect("Failed to read timestamps");

    let c_diff = read
        .created
        .expect("created should be present")
        .duration_since(created)
        .unwrap_or_else(|e| e.duration());
    assert!(c_diff.as_secs() < 2, "created diff too large: {:?}", c_diff);

    let m_diff = read
        .modified
        .expect("modified should be present")
        .duration_since(modified)
        .unwrap_or_else(|e| e.duration());
    assert!(
        m_diff.as_secs() < 2,
        "modified diff too large: {:?}",
        m_diff
    );
}

#[test]
fn test_duplicate_item() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let file_path = temp_path.join("original.txt");
    File::create(&file_path).expect("Failed to create file");

    let fs = LocalFileSystem::new();
    let new_name = "duplicate.txt";

    fs.duplicate_item(&file_path, temp_path, new_name, None, None)
        .1
        .expect("Failed to duplicate item");

    assert!(file_path.exists()); // Original should exist
    assert!(temp_path.join(new_name).exists()); // Duplicate should exist
}

/// #2066: The abort flag also reaches the **inside** of a duplicate (the shell transfer), ends
/// with `OperationCancelled` and creates no destination.
///
/// The flag is raised first and then passed — it is interrupted at the sink's first callback, so
/// it is deterministic regardless of the size of what is duplicated. In the earlier
/// implementation that did not `Advise` the `ProgressSink` there was no place to look at the
/// flag, and the destination was made with `Ok` (the form in which "cancel job" in the job list
/// did not work for 2 GB or for 20000 items).
///
/// Whether the outcome arrives as `Err(cancelled)` or as `Ok` + `GetAnyOperationsAborted` is up
/// to the shell, and either way it is folded into `OperationCancelled` (the doc of the body).
/// Only the outside of that is pinned here.
#[test]
fn duplicate_item_stops_when_the_cancel_flag_is_raised() {
    use std::sync::atomic::AtomicBool;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let file_path = temp_path.join("original.txt");
    std::fs::write(&file_path, b"payload").expect("Failed to create file");

    let fs = LocalFileSystem::new();
    let cancel = AtomicBool::new(true);
    let (made, res) =
        fs.duplicate_item(&file_path, temp_path, "duplicate.txt", None, Some(&cancel));

    assert!(
        matches!(res, Err(AppError::OperationCancelled)),
        "it ends with an abort if the flag is raised: {res:?}"
    );
    assert_eq!(
        made, None,
        "the flag is raised first, so nothing is created"
    );
    assert!(file_path.exists(), "the source is untouched");
    assert!(
        !temp_path.join("duplicate.txt").exists(),
        "an aborted duplicate creates no destination"
    );

    // Control: if the flag is lowered, the same call makes the duplicate (the only difference is
    // the flag).
    cancel.store(false, std::sync::atomic::Ordering::Relaxed);
    let (made, res) =
        fs.duplicate_item(&file_path, temp_path, "duplicate.txt", None, Some(&cancel));
    res.expect("it can duplicate if the flag is lowered");
    assert!(temp_path.join("duplicate.txt").exists());
    assert_eq!(
        made,
        Some(temp_path.join("duplicate.txt")),
        "on success it returns the path of the created item"
    );
}

/// #2066 (PR#2067 review P1): it does not duplicate onto a **destination that existed before**
/// — it returns `AlreadyExists`, there is no created item, and the existing item is untouched.
///
/// The name input dialog does not reject existing names, so if it is not stopped here it reaches
/// the shell's overwrite confirmation, and if "Replace" is chosen the previously existing item
/// is recorded as a created item and Undo sends it to the Recycle Bin. The duplicates of the
/// other FSs (S3 / WebDAV / Graph) also reject existing names, so only the local one must not be
/// made overwritable. With a mutation that removes the check, either the shell shows the
/// overwrite confirmation (with no owner, the default is to replace) or the destination is
/// overwritten, and it goes red.
#[test]
fn duplicate_item_refuses_a_dest_that_existed_before_the_call() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let file_path = temp_path.join("original.txt");
    std::fs::write(&file_path, b"payload").expect("Failed to create file");
    let existing = temp_path.join("taken.txt");
    std::fs::write(&existing, b"theirs").expect("pre-existing dest");

    let fs = LocalFileSystem::new();
    let (made, res) = fs.duplicate_item(&file_path, temp_path, "taken.txt", None, None);

    assert!(
        matches!(res, Err(AppError::AlreadyExists(ref n)) if n == "taken.txt"),
        "no duplicate onto an existing name, AlreadyExists: {res:?}"
    );
    assert_eq!(
        made, None,
        "a destination that existed before is not returned as this operation's created item"
    );
    assert_eq!(
        std::fs::read(&existing).expect("read"),
        b"theirs",
        "the destination that existed before is untouched"
    );
    let names: Vec<String> = std::fs::read_dir(temp_path)
        .expect("read_dir")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names.len(),
        2,
        "no remnant of a temporary name is left: {names:?}"
    );
}

/// #2066 (PR#2067 review P1): a successful duplicate exists under its **intended name** and
/// leaves no remnant of the temporary name.
///
/// The shell is made to create it under a temporary name (`name.nfdup-…`), and after success it
/// is renamed without replacement. With a mutation that forgets the rename, the destination
/// remains under the temporary name and it goes red.
#[test]
fn duplicate_item_leaves_no_temp_name_behind_on_success() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let file_path = temp_path.join("original.txt");
    std::fs::write(&file_path, b"payload").expect("Failed to create file");

    let fs = LocalFileSystem::new();
    let (made, res) = fs.duplicate_item(&file_path, temp_path, "copy.txt", None, None);
    res.expect("it can duplicate");
    assert_eq!(made, Some(temp_path.join("copy.txt")));
    let mut names: Vec<String> = std::fs::read_dir(temp_path)
        .expect("read_dir")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec!["copy.txt", "original.txt"],
        "no temporary name is left"
    );
    assert_eq!(
        std::fs::read(temp_path.join("copy.txt")).expect("read"),
        b"payload"
    );
}

/// **A local duplicate keeps the modification time** (#1835).
///
/// The cloud-side duplicate (`RestCloudFileSystem::duplicate_item`) was aligned to the source's
/// timestamp because the local one behaves this way — **this premise is pinned here**. It is
/// left to the shell transfer, so normally nobody checks it, and it would go unnoticed if the
/// thing being aligned to moved.
///
/// Only the modification time is checked. The creation time becomes the time of the duplicate
/// (the same treatment as a copy).
#[test]
fn duplicate_item_keeps_the_modified_time() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let file_path = temp_path.join("original.txt");
    File::create(&file_path).expect("Failed to create file");

    // Make it a past time that cannot be confused with the time of the duplicate. With a value
    // close to "now", no difference would show even if it were not kept.
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(981_173_106);
    let fs = LocalFileSystem::new();
    fs.update_timestamps(&file_path, None, Some(old), None, None)
        .expect("set the source modified time");

    fs.duplicate_item(&file_path, temp_path, "duplicate.txt", None, None)
        .1
        .expect("Failed to duplicate item");

    let copied = fs
        .get_item(&temp_path.join("duplicate.txt"))
        .expect("get the duplicate");
    let diff = copied
        .last_modified
        .expect("the duplicate has a modification time")
        .duration_since(old)
        .expect("the duplicate's modification time is not earlier than the source's");
    assert!(
        diff < Duration::from_secs(2),
        "a duplicate should keep the source's modification time (difference {diff:?})"
    );
}

#[test]
fn test_compress_items() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();

    // Create source files
    let src1 = temp_path.join("file1.txt");
    let src2 = temp_path.join("file2.txt");
    {
        use std::io::Write;
        let mut f1 = File::create(&src1).unwrap();
        f1.write_all(b"Hello").unwrap();
        let mut f2 = File::create(&src2).unwrap();
        f2.write_all(b"World").unwrap();
    }

    let zip_path = temp_path.join("archive.zip");
    let fs = LocalFileSystem::new();

    fs.compress_items(
        &[src1.clone(), src2.clone()],
        &zip_path,
        &CompressOptions::plain(ArchiveFormat::Zip),
        None,
        None,
        None,
    )
    .expect("Failed to compress items");

    assert!(zip_path.exists());

    // Verify zip content using zip crate
    let file = File::open(&zip_path).unwrap();
    let mut archive = zip::ZipArchive::new(file).unwrap();
    assert_eq!(archive.len(), 2);
    assert!(archive.by_name("file1.txt").is_ok());
    assert!(archive.by_name("file2.txt").is_ok());
}

#[test]
fn test_extract_items() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();

    // Create a zip file
    let zip_path = temp_path.join("test.zip");
    {
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        let file = File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);

        zip.start_file("hello.txt", options).unwrap();
        zip.write_all(b"Hello World").unwrap();
        zip.finish().unwrap();
    }

    let extract_dir = temp_path.join("extracted");
    std::fs::create_dir(&extract_dir).unwrap();

    let fs = LocalFileSystem::new();
    fs.extract_items(
        &zip_path,
        &extract_dir,
        None,
        None,
        ExtractOptions::default(),
        None,
        None,
    )
    .expect("Failed to extract items");

    let extracted_file = extract_dir.join("hello.txt");
    assert!(extracted_file.exists());

    let content = std::fs::read_to_string(extracted_file).unwrap();
    assert_eq!(content, "Hello World");
}

/// Extraction decodes ZIP entry names with the code page that `LocalFileSystem` holds (#1283).
///
/// The decoding itself is checked on the `archive.rs` side, but **whether the route that
/// receives the setting is connected** is a separate matter: unless the value of
/// `with_zip_code_page` reaches `archive::extract_items`, nothing is fixed in the app. The
/// difference from the default (`new()`) is also checked.
#[test]
fn extract_items_uses_the_code_page_given_to_the_filesystem() {
    use crate::tests::zip_fixtures::{SJIS_NIHONGO_TXT, make_zip_with_raw_entry_names};

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let zip_path = temp_dir.path().join("sjis.zip");
    make_zip_with_raw_entry_names(&zip_path, &[(SJIS_NIHONGO_TXT, b"content")]);

    let dest_932 = temp_dir.path().join("cp932");
    std::fs::create_dir(&dest_932).unwrap();
    LocalFileSystem::with_zip_code_page(932)
        .extract_items(
            &zip_path,
            &dest_932,
            None,
            None,
            ExtractOptions::default(),
            None,
            None,
        )
        .expect("Failed to extract items");
    assert_eq!(
        std::fs::read_to_string(dest_932.join("日本語.txt"))
            .expect("not written under the CP932 name"),
        "content"
    );

    // **Control**: the default (UTF-8) does not read it as CP932, so it becomes a different
    // name. Without this, even an implementation that ignores the code page and always decodes
    // as CP932 would be green.
    // (As with `ZipArchiveProvider::default()` on the viewing side, the result is the one decoded
    //  as UTF-8. It does not go back to the CP437 decoding result of the `zip` crate.)
    let dest_default = temp_dir.path().join("default");
    std::fs::create_dir(&dest_default).unwrap();
    LocalFileSystem::new()
        .extract_items(
            &zip_path,
            &dest_default,
            None,
            None,
            ExtractOptions::default(),
            None,
            None,
        )
        .expect("Failed to extract items");
    let default_names: Vec<String> = std::fs::read_dir(&dest_default)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(default_names.len(), 1, "exactly 1 item should be extracted");
    assert_ne!(
        default_names[0], "日本語.txt",
        "the default code page (UTF-8) should not decode it as CP932"
    );
}

/// Extraction looks up the **per-archive override** (#1502).
///
/// It checks as a pair that the override takes effect and that **it does not take effect for
/// another archive sharing the same `ArchiveEncoding`**. Without the latter, even an
/// implementation that applies the override to all archives would be green — the acceptance
/// condition "per archive" itself would be dropped.
#[test]
fn extract_items_uses_the_per_archive_override() {
    use crate::application::archive_encoding::ArchiveEncoding;
    use crate::tests::zip_fixtures::{SJIS_NIHONGO_TXT, make_zip_with_raw_entry_names};
    use std::sync::Arc;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    // Two archives with the same contents. The only difference is "which one has the override
    // set".
    let overridden = temp_dir.path().join("overridden.zip");
    let untouched = temp_dir.path().join("untouched.zip");
    make_zip_with_raw_entry_names(&overridden, &[(SJIS_NIHONGO_TXT, b"content")]);
    make_zip_with_raw_entry_names(&untouched, &[(SJIS_NIHONGO_TXT, b"content")]);

    // The default is UTF-8. CP932 is made to take effect for only one of the archives.
    let encoding = Arc::new(ArchiveEncoding::default());
    encoding.set_override(&overridden, Some(932));
    let fs = LocalFileSystem::with_zip_encoding(encoding);

    let dest_overridden = temp_dir.path().join("overridden");
    std::fs::create_dir(&dest_overridden).unwrap();
    fs.extract_items(
        &overridden,
        &dest_overridden,
        None,
        None,
        ExtractOptions::default(),
        None,
        None,
    )
    .expect("Failed to extract items");
    assert_eq!(
        std::fs::read_to_string(dest_overridden.join("日本語.txt"))
            .expect("not written under the overridden CP932 name"),
        "content"
    );

    let dest_untouched = temp_dir.path().join("untouched");
    std::fs::create_dir(&dest_untouched).unwrap();
    fs.extract_items(
        &untouched,
        &dest_untouched,
        None,
        None,
        ExtractOptions::default(),
        None,
        None,
    )
    .expect("Failed to extract items");
    let names: Vec<String> = std::fs::read_dir(&dest_untouched)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 1, "exactly 1 item should be extracted");
    assert_ne!(
        names[0], "日本語.txt",
        "even the archive with no override set was decoded as CP932"
    );
}

/// Even with an override set, **the names in the listing and in the extraction keep agreeing**
/// (the invariant of #1283 × #1502).
///
/// #1283 protected it by "`main.rs` hands one value to both sides". Once a per-archive override
/// comes in, the value is no longer a single one, so it was moved to the form where **handing
/// the same `ArchiveEncoding` to both sides gives the same answer**. This is the guard that the
/// move holds, and it fails an implementation where only one side sees the override (for
/// example, only viewing is fixed and extraction stays at the default).
#[test]
fn a_per_archive_override_keeps_listing_and_extraction_in_agreement() {
    use crate::application::archive_encoding::ArchiveEncoding;
    use crate::domain::archive_provider::ArchiveProvider;
    use crate::infrastructure::zip_provider::ZipArchiveProvider;
    use crate::tests::zip_fixtures::{SJIS_HYOU, SJIS_NIHONGO_TXT, make_zip_with_raw_entry_names};
    use std::sync::Arc;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let archive_path = temp_dir.path().join("sjis.zip");
    // Mix in `表` (0x95 0x5C). The second byte is `\`, so if the decoding goes off, even the
    // kind turns into something else.
    make_zip_with_raw_entry_names(
        &archive_path,
        &[(SJIS_NIHONGO_TXT, b"top"), (SJIS_HYOU, b"hyou")],
    );

    let encoding = Arc::new(ArchiveEncoding::default());
    encoding.set_override(&archive_path, Some(932));

    let dest = temp_dir.path().join("dest");
    std::fs::create_dir(&dest).unwrap();
    LocalFileSystem::with_zip_encoding(encoding.clone())
        .extract_items(
            &archive_path,
            &dest,
            None,
            None,
            ExtractOptions::default(),
            None,
            None,
        )
        .expect("Failed to extract items");
    let mut extracted: Vec<String> = std::fs::read_dir(&dest)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    extracted.sort();

    let mut listed: Vec<String> = ZipArchiveProvider::new(encoding)
        .list_entries(&archive_path, None)
        .expect("listing failed")
        .into_iter()
        .map(|e| e.path)
        .collect();
    listed.sort();

    // The expected value is also written alongside. If both sides break in the same way, matching
    // alone cannot notice it (#1283).
    assert_eq!(
        listed,
        vec!["日本語.txt".to_string(), "表".to_string()],
        "the listing was not decoded with the overridden CP932"
    );
    assert_eq!(
        extracted, listed,
        "under the override, the names in the listing and the extracted file names disagree"
    );
}

/// The positive/negative of `FileSystem::exists`. It goes through the implementation's judgment,
/// not `Path::exists()`. The overwrite confirmation (`job_manager`) and the unique-name
/// generation (`unique_name`) branch on the result of this method, so the 3 cases of directory,
/// file and absent are pinned.
#[test]
fn test_exists() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let dir_path = temp_path.join("exists_dir");
    std::fs::create_dir(&dir_path).expect("Failed to create dir");
    let file_path = dir_path.join("exists_file.txt");
    File::create(&file_path).expect("Failed to create file");

    let fs = LocalFileSystem::new();
    assert!(
        fs.exists(&dir_path),
        "the directory is not treated as existing"
    );
    assert!(fs.exists(&file_path), "the file is not treated as existing");
    assert!(
        !fs.exists(&temp_path.join("nonexistent")),
        "an absent path is treated as existing"
    );
}

/// The normal case of `get_item`. The name, kind, path and size are filled in as the real item
/// has them (for an absent path, see `test_get_item_non_existent`).
#[test]
fn test_get_item() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let file_path = temp_path.join("item.txt");
    std::fs::write(&file_path, b"hello").expect("Failed to create file");
    let dir_path = temp_path.join("item_dir");
    std::fs::create_dir(&dir_path).expect("Failed to create dir");

    let fs = LocalFileSystem::new();

    let file_item = fs.get_item(&file_path).expect("Failed to get file item");
    assert_eq!(file_item.name, "item.txt");
    assert_eq!(file_item.file_type, FileType::File);
    assert_eq!(file_item.path, file_path);
    assert_eq!(file_item.size, 5);

    let dir_item = fs.get_item(&dir_path).expect("Failed to get dir item");
    assert_eq!(dir_item.name, "item_dir");
    assert_eq!(dir_item.file_type, FileType::Directory);
    assert_eq!(dir_item.path, dir_path);
}

/// `get_item` on an absent path is classified as [`AppError::PathNotFound`] (#1673).
///
/// **Looking only at `is_err()` let this hole through.** The failure of `FindFirstFileW` was
/// compared with `2` / `3` as an HRESULT, so the classification never matched, and the user saw
/// a raw HRESULT: `I/O error occurred: … (os error -2147024893)`.
#[test]
fn test_get_item_non_existent() {
    let fs = LocalFileSystem::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let missing = temp_dir.path().join("non_existent_path_lkjasdf_123456789");

    let res = fs.get_item(&missing);
    assert!(
        matches!(res, Err(crate::domain::error::AppError::PathNotFound(_))),
        "expected PathNotFound, got {res:?}"
    );

    // A drive with no assignment is the same (this one takes a different route and can become
    // `ERROR_INVALID_DRIVE` etc. instead of `ERROR_PATH_NOT_FOUND`, so only the failure is
    // checked).
    assert!(
        fs.get_item(Path::new("Z:\\non_existent_path_lkjasdf_123456789"))
            .is_err()
    );
}

/// Enumerating an absent path likewise gives [`AppError::PathNotFound`] (#1673).
///
/// Tests of the helper alone are not enough. Even if the caller keeps comparing raw HRESULTs the
/// helper's tests stay green, so the classification is pinned on this route, which **really
/// makes `FindFirstFileW` fail**.
#[test]
fn test_list_directory_non_existent() {
    let fs = LocalFileSystem::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let missing = temp_dir.path().join("non_existent_path_lkjasdf_123456789");

    let res = collect_directory(&fs, &missing);
    assert!(
        matches!(res, Err(crate::domain::error::AppError::PathNotFound(_))),
        "expected PathNotFound, got {:?}",
        res.map(|items| items.len())
    );

    let res = collect_directory(&fs, Path::new("Z:\\non_existent_path_lkjasdf_123456789"));
    assert!(res.is_err());
}

#[test]
fn test_rename_collision_auto_renames() {
    // Thanks to FOF_RENAMEONCOLLISION, even if a file of the same name exists at the move
    // destination the operation succeeds and another name is assigned automatically (no
    // overwrite)
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();

    let source = temp_path.join("original.txt");
    std::fs::write(&source, b"source content").expect("Failed to create source file");
    let collision = temp_path.join("new_name.txt");
    std::fs::write(&collision, b"original content").expect("Failed to create collision file");

    let fs = LocalFileSystem::new();
    let result = fs.rename(&source, "new_name.txt", None);
    assert!(
        result.is_ok(),
        "rename with collision should succeed via FOF_RENAMEONCOLLISION: {:?}",
        result
    );
    assert!(
        !source.exists(),
        "source file should no longer exist after rename"
    );

    // Confirm by the contents that the existing new_name.txt was not overwritten
    let collision_content = std::fs::read(&collision).expect("Failed to read collision file");
    assert_eq!(
        collision_content, b"original content",
        "pre-existing collision file must not be overwritten"
    );

    // Confirm that the automatically renamed file exists in the directory
    let entries: Vec<_> = std::fs::read_dir(temp_path)
        .expect("Failed to read dir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    let auto_renamed = entries
        .iter()
        .any(|name| name.starts_with("new_name") && name != "new_name.txt");
    assert!(
        auto_renamed,
        "an auto-renamed file should exist in the directory; found: {:?}",
        entries
    );
}

#[test]
fn test_rename_case_only_change_succeeds() {
    // A rename that changes only the letter case (`photo.jpg` -> `PHOTO.JPG`). The Windows file
    // system does not distinguish case, so the destination is "itself" and not a collision. If
    // this were judged a collision by `FOF_RENAMEONCOLLISION`, `PHOTO (2).JPG` would be made and
    // the case conversion of batch rename (#938) would break entirely. That regression is pinned
    // at the FS layer.
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();

    let source = temp_path.join("photo.jpg");
    std::fs::write(&source, b"content").expect("Failed to create source file");

    let fs = LocalFileSystem::new();
    let result = fs.rename(&source, "PHOTO.JPG", None);
    assert!(
        result.is_ok(),
        "case-only rename should succeed: {:?}",
        result
    );

    let entries: Vec<_> = std::fs::read_dir(temp_path)
        .expect("Failed to read dir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(
        entries,
        vec!["PHOTO.JPG".to_string()],
        "case-only rename must not produce an extra auto-renamed copy"
    );
}

#[test]
fn test_rename_nonexistent_source_returns_error() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();

    let nonexistent = temp_path.join("does_not_exist.txt");
    let fs = LocalFileSystem::new();

    let result = fs.rename(&nonexistent, "new_name.txt", None);
    assert!(
        result.is_err(),
        "rename of nonexistent file should return an error"
    );
}

#[test]
fn test_delete_items_only_nonexistent_path_returns_error() {
    // An absent path fails already at `SHCreateItemFromParsingName`, so not even one item can be
    // queued, and **this deletion has caused nothing**. Even if the real item was gone, the fact
    // that not a single request went through is communicated (#1706). Previously this relied on
    // the `E_UNEXPECTED`(0x8000FFFF) returned by an empty `PerformOperations()`, and the user saw
    // only an error whose reason they could not understand. In a mixed case where even 1 item
    // could be queued, it succeeds as in `..._continues_after_nonexistent_path` below.
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();

    let nonexistent = temp_path.join("does_not_exist.txt");
    let fs = LocalFileSystem::new();

    let (_trash, result) = Recycled::send(&fs, &[nonexistent]);
    assert!(
        result.is_err(),
        "delete of only nonexistent path should return an error"
    );
}

#[test]
fn test_delete_items_continues_after_nonexistent_path() {
    // When nonexistent and existing paths are mixed, PerformOperations succeeds and the existing
    // file is deleted (an individual failure does not cause an overall error)
    let _com = ComScope::new();
    let temp_dir = recycle_bin::temp_dir();
    let temp_path = temp_dir.path();

    let existing = temp_path.join("to_delete.txt");
    File::create(&existing).expect("Failed to create file");
    let nonexistent = temp_path.join("nonexistent.txt");

    let fs = LocalFileSystem::new();
    let (_trash, result) = Recycled::send(&fs, &[nonexistent, existing.clone()]);

    assert!(
        result.is_ok(),
        "delete should succeed even with nonexistent path mixed in: {:?}",
        result
    );
    assert!(!existing.exists(), "existing file should be deleted");
}

/// **Even if 1 item remains because of a lock, the results of the side that disappeared are
/// returned** (#1764).
///
/// A shell deletion queues several items into a single `IFileOperation`, so **if even 1 item
/// could be queued, `PerformOperations()` succeeds** — an item that could not be deleted because
/// of a lock only makes `hrDelete` of `PostDeleteItem` an error, and the whole returns `Ok`. If
/// the captured count being below the submitted count were read here as "all failed", even the
/// side that went into the Recycle Bin could no longer be restored (the old implementation
/// dropped `clean` and emptied `trash_paths`).
///
/// The lock is made with `share_mode(0)` — the default of `File::open` includes
/// `FILE_SHARE_DELETE`, so it cannot stop a deletion.
///
/// **Since #1348 it is not silently made a success.** It used to pin, as `result.is_ok()`, that
/// `PerformOperations` returns success if even 1 item could be queued under `FOF_NOERRORUI`, but
/// that was a defect that did not tell the user "the locked file was not deleted". Now Restart
/// Manager can name the holder (this test process itself), so it returns
/// `ItemsNotDeletedInUse`.
#[test]
fn delete_items_partial_returns_what_it_trashed_when_one_item_is_locked() {
    use crate::domain::error::AppError;
    use std::os::windows::fs::OpenOptionsExt;

    let _com = ComScope::new();
    let temp_dir = recycle_bin::temp_dir();
    let temp_path = temp_dir.path();

    let gone = temp_path.join("gone.txt");
    File::create(&gone).expect("Failed to create file");
    let locked = temp_path.join("locked.txt");
    File::create(&locked).expect("Failed to create file");
    // Keep open a handle that allows no sharing at all = it cannot be deleted from the shell.
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&locked)
        .expect("Failed to lock file");

    let fs = LocalFileSystem::new();
    // A partial failure is made, so `send_partial` — even with `Err` the results (= the material
    // for restoring) are returned, and the guard can hold the side that went into the Recycle Bin
    // (`send` cannot receive the material on `Err`).
    let (_trash, outcome, result) = Recycled::send_partial(&fs, &[gone.clone(), locked.clone()]);

    let Err(AppError::ItemsNotDeletedInUse { names, apps }) = &result else {
        panic!("a locked item should fail naming it as in use: {result:?}");
    };
    assert!(names.contains("locked.txt"), "names={names}");
    assert!(!names.contains("gone.txt"), "names={names}");
    assert!(
        apps.contains(&format!("PID {}", std::process::id())),
        "the own process should be named as the holder: apps={apps}"
    );
    assert!(!gone.exists(), "the side that is not locked is gone");
    assert!(locked.exists(), "precondition: the locked side remains");
    assert_eq!(
        outcome
            .trashed
            .iter()
            .map(|t| t.src.clone())
            .collect::<Vec<_>>(),
        vec![gone],
        "only the Recycle Bin paths of the deleted side are returned as restore material"
    );
    assert!(outcome.deleted_any, "the real items have changed");
}

/// When sending to the Recycle Bin and there is a locked item under a folder, **the whole folder
/// fails as a unit** and nothing changes, including the deletable items below it (the actual
/// behavior found when verifying #1348 self-review H1).
///
/// The review finding of H1 was "`deleted_any` becomes false in the case where only what is
/// below disappears and the folder itself remains", but **when this was checked on the real
/// machine with sending to the Recycle Bin (`FOF_ALLOWUNDO`), the shell treats a folder as a
/// single unit, and if even one item below is locked it does not touch even an item that should
/// be deletable, such as `a.txt`** (measured; `captured` stays empty). Permanent deletion
/// ([`permanently_deleting_a_folder_with_a_locked_child_reports_the_partial_change`]) on the
/// contrary processes what is below item by item, so partial results remain — even in the same
/// situation "a folder with a locked item below it", the shell's behavior itself differs by
/// mode.
///
/// What is checked here is "not wrongly raising `deleted_any` when nothing has changed" (that
/// the fix of H1 did not cause a regression as a side effect).
#[test]
fn deleting_a_folder_with_a_locked_child_via_trash_changes_nothing() {
    use crate::domain::error::AppError;
    use std::os::windows::fs::OpenOptionsExt;

    let _com = ComScope::new();
    let temp_dir = recycle_bin::temp_dir();
    let temp_path = temp_dir.path();

    let box_dir = temp_path.join("box");
    std::fs::create_dir(&box_dir).expect("Failed to create box dir");
    let a = box_dir.join("a.txt");
    File::create(&a).expect("Failed to create a.txt");
    let locked = box_dir.join("locked.txt");
    File::create(&locked).expect("Failed to create locked.txt");
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&locked)
        .expect("Failed to lock file");

    let fs = LocalFileSystem::new();
    let (_trash, outcome, result) = Recycled::send_partial(&fs, std::slice::from_ref(&box_dir));

    let Err(AppError::ItemsNotDeleted(names)) = &result else {
        panic!("it should fail naming that the whole folder could not be deleted: {result:?}");
    };
    assert!(names.contains("box"), "names={names}");
    assert!(
        a.exists(),
        "nothing is gone, including what is below (the measured behavior)"
    );
    assert!(locked.exists(), "the locked item below remains");
    assert!(box_dir.exists(), "the folder itself also remains");
    assert!(
        !outcome.deleted_any,
        "nothing has changed, so deleted_any must not be raised"
    );
    assert!(
        outcome.trashed.is_empty(),
        "there is no item that could be captured"
    );
}

/// The permanent deletion version (#1348 self-review H1). Since it does not go through the
/// Recycle Bin, what disappeared below cannot be restored, but `deleted_any` should still be
/// raised.
#[test]
fn permanently_deleting_a_folder_with_a_locked_child_reports_the_partial_change() {
    use crate::domain::error::AppError;
    use std::os::windows::fs::OpenOptionsExt;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();

    let box_dir = temp_path.join("box");
    std::fs::create_dir(&box_dir).expect("Failed to create box dir");
    let a = box_dir.join("a.txt");
    std::fs::write(&a, "hi").expect("Failed to create a.txt");
    let locked = box_dir.join("locked.txt");
    std::fs::write(&locked, "bye").expect("Failed to create locked.txt");
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&locked)
        .expect("Failed to lock file");

    let fs = LocalFileSystem::new();
    let (outcome, result) =
        fs.delete_items_permanently_partial(std::slice::from_ref(&box_dir), None, None, None, None);

    let Err(AppError::ItemsNotDeletedInUse { names, apps }) = &result else {
        panic!(
            "permanently deleting a folder with a locked child should fail as in use: {result:?}"
        );
    };
    assert!(names.contains("box"), "names={names}");
    assert!(
        apps.contains(&format!("PID {}", std::process::id())),
        "apps={apps}"
    );
    assert!(!a.exists(), "the unlocked item below is gone");
    assert!(locked.exists(), "the locked item below remains");
    assert!(
        box_dir.exists(),
        "precondition: the folder itself, which did not become empty, remains"
    );
    assert!(
        outcome.deleted_any,
        "if even what is below disappeared, the real items should have changed"
    );
}

/// If just 1 item is deleted by sending to the Recycle Bin and it is locked, it fails with
/// `ItemsNotDeletedInUse` and the file remains (#1348).
#[test]
fn deleting_a_single_locked_item_is_not_ok() {
    use crate::domain::error::AppError;
    use std::os::windows::fs::OpenOptionsExt;

    let _com = ComScope::new();
    let temp_dir = recycle_bin::temp_dir();
    let temp_path = temp_dir.path();

    let locked = temp_path.join("locked.txt");
    File::create(&locked).expect("Failed to create file");
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&locked)
        .expect("Failed to lock file");

    let fs = LocalFileSystem::new();
    let (_trash, result) = Recycled::send(&fs, std::slice::from_ref(&locked));

    let Err(AppError::ItemsNotDeletedInUse { names, apps }) = &result else {
        panic!("deleting a single locked item should fail naming it as in use: {result:?}");
    };
    assert!(names.contains("locked.txt"), "names={names}");
    assert!(
        apps.contains(&format!("PID {}", std::process::id())),
        "apps={apps}"
    );
    assert!(locked.exists(), "the locked item remains");
}

/// When `open_write` tries to write to a locked existing file, it fails with
/// `AppError::FileInUse` naming the holder through Restart Manager (#1348).
///
/// `File::create` returns `ERROR_SHARING_VIOLATION` for a file opened with `share_mode(0)`.
/// Previously this collapsed into a raw `AppError::Io`.
#[test]
fn open_write_on_a_locked_file_is_file_in_use() {
    use crate::domain::error::AppError;
    use std::os::windows::fs::OpenOptionsExt;

    let temp_dir = TempDir::new().expect("temp dir");
    let path = temp_dir.path().join("locked.txt");
    std::fs::write(&path, b"x").expect("write");
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .expect("lock file");

    let fs = LocalFileSystem::new();
    let result = fs.open_write(&path, None, None, None);

    let Err(AppError::FileInUse { name, apps }) = result else {
        panic!("writing to a locked file should fail as in use");
    };
    assert_eq!(name, "locked.txt");
    assert!(
        apps.contains(&format!("PID {}", std::process::id())),
        "apps={apps}"
    );
}

/// `open_write` on a read-only existing file gives Win32 5 and is returned as the dedicated
/// `AppError::WriteAccessDenied` (with the path of the written target) (#2343).
#[test]
fn open_write_on_a_read_only_file_is_write_access_denied() {
    use crate::domain::error::AppError;

    let temp_dir = TempDir::new().expect("temp dir");
    let path = temp_dir.path().join("ro.txt");
    std::fs::write(&path, b"x").expect("write");
    let mut perms = std::fs::metadata(&path).expect("meta").permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&path, perms).expect("set readonly");

    let fs = LocalFileSystem::new();
    let result = fs.open_write(&path, None, None, None);

    // For cleanup, restore the attribute before the assertion.
    let mut perms = std::fs::metadata(&path).expect("meta").permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    std::fs::set_permissions(&path, perms).expect("clear readonly");

    let Err(AppError::WriteAccessDenied(p)) = result else {
        panic!("writing to a read-only file should give WriteAccessDenied");
    };
    assert!(p.ends_with("ro.txt"), "p={p}");
}

#[test]
fn test_update_timestamps_nonexistent_file_returns_error() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();

    let nonexistent = temp_path.join("nonexistent.txt");
    let fs = LocalFileSystem::new();

    let result = fs.update_timestamps(&nonexistent, None, Some(SystemTime::now()), None, None);
    assert!(
        result.is_err(),
        "update_timestamps on nonexistent file should return an error"
    );
}

/// End-to-end verification of the `as_watchable()` capability route (#693). It drives the same
/// `file_system.as_watchable().watch(...)` route that the GUI (the pane/tree controller) uses
/// against a real local folder, and confirms that a file creation from outside reaches the
/// shared buffer as a normalized [`FsEvent::Added`] and that the `on_change` callback (which
/// posts a notification to the UI in the GUI) fires.
#[test]
fn as_watchable_watch_detects_real_file_creation() {
    use crate::domain::watcher::FsEvent;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let watched = temp_dir.path().to_path_buf();

    let fs = LocalFileSystem::new();
    // The same entry point as the GUI: obtain watchable as a capability of FileSystem.
    let watchable = fs
        .as_watchable()
        .expect("LocalFileSystem must expose the watchable capability");

    let notified = Arc::new(AtomicBool::new(false));
    let events: Arc<Mutex<Vec<FsEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let notified_cb = notified.clone();
    let watch = watchable
        .watch(
            &watched,
            Box::new(move || notified_cb.store(true, Ordering::SeqCst)),
            Some(events.clone()),
            Duration::from_millis(150),
        )
        .expect("watch() should start on a real directory");

    // Wait until the watch is really set up (arming complete) before causing the external
    // change. With a fixed sleep, under high load the issuing is not in time and the creation
    // event is missed, and the later polling comes up empty and fails (#1155).
    assert!(
        watch.wait_until_armed(crate::tests::wait::ASYNC_RESULT_TIMEOUT),
        "watch() did not arm: the creation below would be missed"
    );
    File::create(watched.join("created.txt")).expect("create file");

    // Wait by polling until the debounce expires + the notification.
    crate::tests::wait::until(
        || notified.load(Ordering::SeqCst),
        "on_change notification for a file creation from outside",
    );
    let collected = events.lock().unwrap();
    assert!(
        collected
            .iter()
            .any(|e| matches!(e, FsEvent::Added(name) if name == "created.txt")),
        "shared buffer should contain Added(created.txt); got {collected:?}"
    );
}

/// Pins the return value format of `list_drives()` (`"X:\"`).
///
/// This string is passed as it is to `add_drive` as an item of the drive bar, and becomes the
/// target of the matching in `presentation::components::drive_bar::drive_index_for_path`. If the
/// format changes, the matching silently stops agreeing and the drive bar no longer follows the
/// current path (a recurrence of #972). The unit tests on the matching side use their own
/// fixtures and cannot detect a change in the supplier, so the format is pinned here from the
/// supplier's side.
#[test]
fn test_list_drives_returns_drive_root_form() {
    let fs = LocalFileSystem::new();
    let drives = fs.list_drives().expect("list_drives should succeed");
    assert!(!drives.is_empty(), "at least one drive must exist");
    for d in &drives {
        let chars: Vec<char> = d.chars().collect();
        assert_eq!(chars.len(), 3, "drive entry must be 3 chars: {d:?}");
        assert!(
            chars[0].is_ascii_uppercase(),
            "drive letter must be uppercase: {d:?}"
        );
        assert_eq!(chars[1], ':', "second char must be a colon: {d:?}");
        assert_eq!(chars[2], '\\', "entry must end with a separator: {d:?}");
    }
}

/// Drops only the root separator from the absolute path `X:\a\b` to make the drive-relative form
/// `X:a\b` (#958).
fn to_drive_relative(path: &Path) -> PathBuf {
    let s = path.to_string_lossy().into_owned();
    let bytes = s.as_bytes();
    assert!(
        bytes.len() > 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\',
        "a path that is not of the `X:\\` form: {}",
        s
    );
    PathBuf::from(format!("{}{}", &s[..2], &s[3..]))
}

// #958: Even when enumerating with a drive-relative path (`X:foo\bar`), the item paths become
// absolute paths based on the drive root. Before the fix, only the enumeration pattern was
// resolved to the equivalent of `X:\*`, while the item paths became `X:name` (no separator) via
// `path.join(name)`, so although the listing showed correctly, every operation that used a path
// taken from it (rename, delete, copy) failed.
#[test]
fn test_list_directory_drive_relative_path() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let root = temp_dir.path().to_path_buf();
    std::fs::write(root.join("a.txt"), "a").expect("Failed to create file");
    std::fs::create_dir(root.join("sub")).expect("Failed to create dir");

    let drive_relative = to_drive_relative(&root);

    let fs = LocalFileSystem::new();
    let items = collect_directory(&fs, &drive_relative)
        .unwrap_or_else(|e| panic!("enumeration of {:?} failed: {:?}", drive_relative, e));

    // `..` is an entry that points at the parent directory itself, so it is looked at apart from
    // the real items
    let mut paths: Vec<PathBuf> = items
        .iter()
        .filter(|i| i.name != "..")
        .map(|i| i.path.clone())
        .collect();
    paths.sort();
    let mut expected = vec![root.join("a.txt"), root.join("sub")];
    expected.sort();
    assert_eq!(
        paths, expected,
        "the drive-relative path leaked into the item paths"
    );

    // The `..` entry must also point at a normalized path. If it is not normalized, the same
    // problem (a child joined from `X:` becomes `X:name`) recurs after going up.
    let parent_entry = items
        .iter()
        .find(|i| i.name == "..")
        .expect("there is no `..` entry");
    assert_eq!(
        parent_entry.path,
        root.parent()
            .expect("the temporary directory has no parent"),
        "the drive-relative path leaked into the `..` entry"
    );
}

// #958: Even with a bare drive letter (`C:`), the item paths are based on the drive root.
// This directly checks the acceptance condition "even when `X:` is passed, the item paths become
// `X:\name`".
#[test]
fn test_list_directory_drive_letter_only() {
    let _com = ComScope::new();
    let fs = LocalFileSystem::new();

    // Use the drive letter of the execution environment (do not depend on the CI's own drive
    // layout)
    let cwd = std::env::current_dir().expect("current_dir");
    let drive = match cwd.components().next() {
        Some(std::path::Component::Prefix(prefix)) => {
            prefix.as_os_str().to_string_lossy().into_owned()
        }
        other => panic!("a current path with no drive letter: {:?}", other),
    };
    let drive_root = format!("{}\\", drive);

    let items = collect_directory(&fs, Path::new(&drive))
        .unwrap_or_else(|e| panic!("enumeration of {} failed: {:?}", drive, e));
    assert!(
        !items.is_empty(),
        "the enumeration of {} came back empty",
        drive
    );
    for item in &items {
        let path = item.path.to_string_lossy();
        assert!(
            path.starts_with(&drive_root),
            "the drive-relative path leaked into the item paths: {}",
            path
        );
    }
}

// #958: Even when creating with a drive-relative path, the return value is an absolute path based
// on the drive root. The return value of `create_dir` propagates as the parent path of child
// items in a cross-FS copy, so returning it without the separator would break the downstream
// writes.
#[test]
fn test_create_returns_normalized_path() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let root = temp_dir.path().to_path_buf();
    let fs = LocalFileSystem::new();

    let new_dir = root.join("created");
    let created_dir = fs
        .create_dir(&to_drive_relative(&root), "created", None)
        .expect("Failed to create dir");
    assert_eq!(created_dir, new_dir);
    assert!(new_dir.is_dir());

    let created_file = fs
        .create_file(&to_drive_relative(&root), "n.txt", None)
        .expect("Failed to create file");
    assert_eq!(created_file, root.join("n.txt"));
    assert!(created_file.is_file());
}

// #958: A relative path with no prefix is excluded from entry normalization. `normalize_path_buf`
// resolves `..`, so passing it through unconditionally makes `..` lose its meaning of being
// relative to the process's current directory (`..` → empty → pattern `\*`) and enumerates a
// completely different directory.
#[test]
fn test_list_directory_keeps_relative_path_meaning() {
    let _com = ComScope::new();
    let fs = LocalFileSystem::new();

    let cwd = std::env::current_dir().expect("current_dir");
    assert!(
        cwd.parent().is_some(),
        "this test does not hold because the current directory is a drive root: {:?}",
        cwd
    );

    let items = collect_directory(&fs, Path::new(".."))
        .unwrap_or_else(|e| panic!("enumeration of .. failed: {:?}", e));
    // Look at the real items, excluding the leading `..` entry (the parent directory itself).
    // The current directory itself is always included, so it is never empty.
    let entries: Vec<_> = items.iter().filter(|i| i.name != "..").collect();
    assert!(!entries.is_empty(), "the enumeration of .. came back empty");
    for item in entries {
        let path = item.path.to_string_lossy();
        assert!(
            path.starts_with(r"..\"),
            "the meaning of the relative path was lost (`..` was resolved): {}",
            path
        );
    }
}

// ---------------------------------------------------------------------------
// #1563: Do not drop a name that is not valid UTF-16 (a lone surrogate) into a `String`
//
// A Windows file name is a sequence of UTF-16 code units and does not have to be valid UTF-16.
// If `String::from_utf16_lossy` / `to_string_lossy()` is put in between, such a name collapses
// into U+FFFD, and a path built from it becomes **a path that does not exist**. The
// `FileItem.path` that the listing returns is the basis of identity, so the moment it collapses,
// every operation on that item (execute, copy/move, delete, properties) fails. Here we check
// that each operation reaches Win32 with the original UTF-16.
// ---------------------------------------------------------------------------

/// A name that starts with the lone high surrogate `U+D83D`.
fn lone_surrogate_name(suffix: &str) -> std::ffi::OsString {
    lone_surrogate_name_with(0xD83D, suffix)
}

/// A name that starts with the specified lone surrogate. By changing `lead`, separate files can
/// be made that, in an implementation going through `String`, **collapse into the same U+FFFD
/// and can no longer be told apart**.
fn lone_surrogate_name_with(lead: u16, suffix: &str) -> std::ffi::OsString {
    let mut wide = vec![lead];
    wide.extend(suffix.encode_utf16());
    std::ffi::OsString::from_wide(&wide)
}

fn wide_of(value: &std::ffi::OsStr) -> Vec<u16> {
    value.encode_wide().collect()
}

/// Creates a file with a lone-surrogate name. In an environment where it cannot be created (a
/// future Windows / a special FS) the premise of the test collapses, so fail on the spot to make
/// it noticeable.
fn create_lone_surrogate_file(dir: &Path, suffix: &str) -> PathBuf {
    let path = dir.join(lone_surrogate_name(suffix));
    File::create(&path)
        .unwrap_or_else(|e| panic!("cannot create a file with a lone-surrogate name: {e:?}"));
    path
}

// The `FileItem.path` that the listing returns is a path that exists (the core of this Issue).
#[test]
fn test_list_directory_keeps_lone_surrogate_in_path() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let root = temp_dir.path();
    let created = create_lone_surrogate_file(root, "item.txt");

    let fs = LocalFileSystem::new();
    let items = collect_directory(&fs, root).expect("Failed to list directory");

    let entries: Vec<_> = items.iter().filter(|i| i.name != "..").collect();
    assert_eq!(
        entries.len(),
        1,
        "the enumeration result differs from the expectation: {:?}",
        entries
    );
    let item = entries[0];

    // The display name may stay a lossy `String` (it becomes U+FFFD). It is enough that only the
    // path is lossless.
    assert!(
        item.name.contains('\u{FFFD}'),
        "the premise collapsed: the display name is not lossy: {:?}",
        item.name
    );

    assert_eq!(
        item.path.file_name().map(wide_of),
        Some(wide_of(&lone_surrogate_name("item.txt"))),
        "the name of the item path differs from the original UTF-16"
    );
    assert_eq!(item.path, created);
    assert!(
        std::fs::metadata(&item.path).is_ok(),
        "the path the listing returned does not exist: {:?}",
        item.path
    );
}

// The contents of a **folder** whose name has a lone surrogate can be enumerated. If the
// enumeration pattern (`<dir>\*`) were built with a `String`, it would look at a nonexistent
// directory here.
#[test]
fn test_list_directory_inside_lone_surrogate_directory() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let dir = temp_dir.path().join(lone_surrogate_name("dir"));
    std::fs::create_dir(&dir).expect("Failed to create dir");
    std::fs::write(dir.join("child.txt"), "x").expect("Failed to create child");

    let fs = LocalFileSystem::new();
    let items = collect_directory(&fs, &dir)
        .unwrap_or_else(|e| panic!("enumeration of {:?} failed: {:?}", dir, e));

    let names: Vec<&str> = items
        .iter()
        .filter(|i| i.name != "..")
        .map(|i| i.name.as_str())
        .collect();
    assert_eq!(names, vec!["child.txt"]);
}

// `get_item` / `set_attributes` / `update_timestamps` work with the same name.
#[test]
fn test_query_and_attribute_ops_on_lone_surrogate() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let path = create_lone_surrogate_file(temp_dir.path(), "attr.txt");
    let fs = LocalFileSystem::new();

    let item = fs
        .get_item(&path)
        .unwrap_or_else(|e| panic!("get_item failed: {:?}", e));
    assert_eq!(item.path, path);
    assert_eq!(item.file_type, FileType::File);

    let hidden = windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN.0;
    fs.set_attributes(&path, hidden)
        .unwrap_or_else(|e| panic!("set_attributes failed: {:?}", e));
    assert_eq!(
        fs.get_item(&path).expect("get_item").attributes & hidden,
        hidden,
        "the attribute was not reflected in the real item"
    );

    let stamp = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    fs.update_timestamps(&path, None, Some(stamp), None, None)
        .unwrap_or_else(|e| panic!("update_timestamps failed: {:?}", e));
    assert_eq!(
        fs.get_item(&path).expect("get_item").last_modified,
        Some(stamp),
        "the modification time was not reflected in the real item"
    );
}

// The name must not be lost in the round trip of `GetLongPathNameW`. Long-form conversion is the
// foundation of the collation key for copy/delete, and if it collapses here, the capture for Undo
// (`TransferDest` / `TrashedItem`) fails at matching.
#[test]
fn test_get_long_path_name_keeps_lone_surrogate() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let path = create_lone_surrogate_file(temp_dir.path(), "long.txt");

    let long = query::get_long_path_name(&path);
    assert_eq!(
        long.file_name().map(wide_of),
        Some(wide_of(&lone_surrogate_name("long.txt"))),
        "the name was lost in the long-form conversion: {:?}",
        long
    );
    // The uppercasing of the drive letter (done in UTF-16 as it is) takes effect.
    let head: Vec<u16> = wide_of(long.as_os_str()).into_iter().take(2).collect();
    if head.len() == 2 && head[1] == u16::from(b':') {
        assert!(
            u8::try_from(head[0]).is_ok_and(|c| c.is_ascii_uppercase()),
            "the drive letter was not uppercased: {:?}",
            long
        );
    }
}

// A name that does not fit in 8.3 is also corrected to the real spelling (#2264).
// `GetLongPathNameW` corrects only the components that matched as a short name, so when a long
// name was passed in a different case, the spelling came back as typed. The current path settled
// on that spelling and the per-folder settings of `folder_views` could not be looked up.
#[test]
fn real_case_path_fixes_long_names_typed_in_other_case() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let root = query::real_case_path(temp_dir.path());
    std::fs::create_dir_all(root.join("NfLongParent").join("ChildFolderName"))
        .expect("Failed to create dirs");

    let typed = root.join("nflongparent").join("CHILDFOLDERNAME");
    assert_eq!(
        query::real_case_path(&typed),
        root.join("NfLongParent").join("ChildFolderName")
    );
    // The drive root does not look up components; only the drive letter is aligned.
    assert_eq!(
        query::real_case_path(Path::new(r"c:\")),
        PathBuf::from(r"C:\")
    );
}

// A path through a junction is corrected to the real spelling while keeping the link's position
// (#2264). If it were resolved to the link target, a place different from the folder the user
// entered would become the current path.
#[test]
fn real_case_path_keeps_the_junction_position() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let root = query::real_case_path(temp_dir.path());
    let target = root.join("NfTargetDir");
    std::fs::create_dir_all(target.join("ChildFolderName")).expect("Failed to create dirs");
    let link = root.join("NfJunctionName");
    crate::tests::links::make_junction(&link, &target);

    let typed = root.join("nfjunctionname").join("childfoldername");
    assert_eq!(
        query::real_case_path(&typed),
        link.join("ChildFolderName"),
        "corrected to the real spelling keeping the link's name (does not jump to the target)"
    );
}

// Input containing a wildcard must not be swapped for a different existing folder that matched
// the pattern. Components are passed to `FindFirstFileW` as a pattern. There are 2 stages of
// protection — the existence check (cut off by the failure of `GetLongPathNameW`) and the
// judgment of a match ignoring case — and removing both makes this fail.
#[test]
fn real_case_path_does_not_expand_wildcards() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let root = query::real_case_path(temp_dir.path());
    std::fs::create_dir(root.join("Alpha123456")).expect("Failed to create dir");

    for pattern in ["alph*", "alpha12345?", "alph<"] {
        let typed = root.join(pattern);
        assert_eq!(query::real_case_path(&typed), typed, "{pattern}");
    }
}

// A nonexistent path is returned as typed (the same contract as on failure of
// `GetLongPathNameW`). Even for a path that exists partway, the part where the existing first
// half was written in a different case is not corrected — correcting it would mean the
// components were looked up, and on an unreachable share the waits would pile up by the number
// of components (it is not being cut off by the failure of `GetLongPathNameW`).
#[test]
fn real_case_path_returns_missing_paths_unchanged() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let root = query::real_case_path(temp_dir.path());
    std::fs::create_dir(root.join("NfExistingDir")).expect("Failed to create dir");

    let typed = root.join("nfexistingdir").join("no_such_dir_2264");
    assert_eq!(query::real_case_path(&typed), typed);
}

// A path passed with 8.3 short names is also corrected to the real spelling of the long names
// (the 8.3 expansion is not lost even if the substance of `canonicalize_path` is replaced by
// `real_case_path`).
#[test]
fn real_case_path_expands_short_names() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let root = query::real_case_path(temp_dir.path());
    let long = root.join("NfShortNameExpand");
    std::fs::create_dir(&long).expect("Failed to create dir");
    let Some(short) = crate::infrastructure::win32_path::short_path(&long) else {
        eprintln!("skip: a volume that does not generate 8.3 short names");
        return;
    };
    if short == long {
        eprintln!("skip: a volume that does not generate 8.3 short names");
        return;
    }
    assert_eq!(query::real_case_path(&short), long, "{short:?}");
}

// A name containing a lone surrogate is also corrected to the real spelling without being lost
// (the contract of #1563).
#[test]
fn real_case_path_keeps_lone_surrogate() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let root = query::real_case_path(temp_dir.path());
    create_lone_surrogate_file(&root, "MixedCaseName.txt");

    let got = query::real_case_path(&root.join(lone_surrogate_name("mixedcasename.TXT")));
    assert_eq!(
        got.file_name().map(wide_of),
        Some(wide_of(&lone_surrogate_name("MixedCaseName.txt"))),
        "{got:?}"
    );
}

// A copy (`IFileOperation`) works with the same name, and even the actual destination for Undo
// can be captured.
#[test]
fn test_copy_lone_surrogate_item() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let src = create_lone_surrogate_file(temp_dir.path(), "copy.txt");
    let dest_dir = temp_dir.path().join("dest");
    std::fs::create_dir(&dest_dir).expect("Failed to create dest dir");

    let fs = LocalFileSystem::new();
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    let outcomes = fs
        .copy_items(
            std::slice::from_ref(&src),
            None,
            None,
            &dest_dir,
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap_or_else(|e| panic!("copy_items failed: {:?}", e));

    let copied = dest_dir.join(lone_surrogate_name("copy.txt"));
    assert!(copied.is_file(), "the copy was not created: {:?}", copied);
    assert_eq!(
        outcomes.len(),
        1,
        "the captured count of actual destinations differs: {:?}",
        outcomes
    );
    assert_eq!(outcomes[0].src, src);
    assert_eq!(
        outcomes[0].dest.file_name().map(wide_of),
        copied.file_name().map(wide_of)
    );
    // If the display name of `IShellItem` is received with a strict UTF-16 decode, it becomes an
    // empty string for this name and the actual destination cannot be captured. A missed capture
    // falls to the safe side and is regarded as "overwritten", and that item is silently dropped
    // from the Undo targets — the destination path itself becomes the same value through the
    // fallback, so a missed capture goes unnoticed unless this is checked.
    assert!(
        !outcomes[0].overwrote,
        "actual destination not captured (treated as an overwrite, dropped from Undo targets)"
    );
}

// When 2 items that differ **only** in the lone surrogate are copied at once, the actual
// destinations must not be mixed up (PR#1567 review P2). If the collation key (`match_key`) goes
// through `String`, both collapse into the same U+FFFD key, and the `find` of `build_outcomes`
// returns the capture result of the 1st item for the 2nd as well — Undo goes to delete a
// different file.
#[test]
fn test_copy_two_items_differing_only_in_lone_surrogate() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let src_dir = temp_dir.path().join("src");
    std::fs::create_dir(&src_dir).expect("Failed to create src dir");
    let dest_dir = temp_dir.path().join("dest");
    std::fs::create_dir(&dest_dir).expect("Failed to create dest dir");

    // The only difference in the names is the leading lone surrogate. Made lossy, both are
    // "\u{FFFD}pair.txt".
    let a = src_dir.join(lone_surrogate_name_with(0xD83D, "pair.txt"));
    let b = src_dir.join(lone_surrogate_name_with(0xD83E, "pair.txt"));
    File::create(&a).unwrap_or_else(|e| panic!("cannot create a: {e:?}"));
    File::create(&b).unwrap_or_else(|e| panic!("cannot create b: {e:?}"));
    assert_ne!(wide_of(a.as_os_str()), wide_of(b.as_os_str()));
    assert_eq!(
        a.to_string_lossy(),
        b.to_string_lossy(),
        "the premise collapsed: the 2 items can be told apart even when made lossy"
    );

    let fs = LocalFileSystem::new();
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    let outcomes = fs
        .copy_items(
            &[a.clone(), b.clone()],
            None,
            None,
            &dest_dir,
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap_or_else(|e| panic!("copy_items failed: {:?}", e));

    assert_eq!(
        outcomes.len(),
        2,
        "the captured count differs: {:?}",
        outcomes
    );
    for (src, expected_name) in [
        (&a, lone_surrogate_name_with(0xD83D, "pair.txt")),
        (&b, lone_surrogate_name_with(0xD83E, "pair.txt")),
    ] {
        let o = outcomes
            .iter()
            .find(|o| wide_of(o.src.as_os_str()) == wide_of(src.as_os_str()))
            .unwrap_or_else(|| panic!("there is no result for {:?}", src));
        assert_eq!(
            o.dest.file_name().map(wide_of),
            Some(wide_of(&expected_name)),
            "the actual destinations were mixed up (Undo deletes a different file)"
        );
        assert!(!o.overwrote, "it is treated as an overwrite: {:?}", o);
        assert!(o.dest.is_file(), "there is no copy: {:?}", o.dest);
    }
}

// Even when sending to the Recycle Bin, `(original path, path inside the Recycle Bin)` can be
// captured = Undo (restore) works. The parsing name of an item inside the Recycle Bin is also
// received through the same route, so this is looked at from the deletion side.
#[test]
fn test_trash_lone_surrogate_item_is_undoable() {
    let _com = ComScope::new();
    let temp_dir = recycle_bin::temp_dir();
    let path = create_lone_surrogate_file(temp_dir.path(), "trash.txt");

    let fs = LocalFileSystem::new();
    let (_trash, result) = Recycled::send(&fs, std::slice::from_ref(&path));
    let trashed = result.unwrap_or_else(|e| panic!("delete_items failed: {:?}", e));

    assert!(std::fs::metadata(&path).is_err(), "it was not deleted");
    assert_eq!(
        trashed.len(),
        1,
        "the path inside the Recycle Bin was not captured (cannot Undo): {:?}",
        trashed
    );
    assert_eq!(trashed[0].src, path);
}

// Permanent deletion works with the same name (looked at from the side that does not dirty the
// Recycle Bin).
#[test]
fn test_permanently_delete_lone_surrogate_item() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let path = create_lone_surrogate_file(temp_dir.path(), "delete.txt");

    let fs = LocalFileSystem::new();
    fs.delete_items_permanently(std::slice::from_ref(&path), None, None, None, None)
        .unwrap_or_else(|e| panic!("delete_items_permanently failed: {:?}", e));

    assert!(
        std::fs::metadata(&path).is_err(),
        "it was not deleted: {:?}",
        path
    );
}

/// `get_item` cannot read the attributes of a drive root (#1620).
///
/// This is the very basis for the tree's `A` (attribute change) **not targeting the root of a
/// drive**. The implementation relies on `FindFirstFileW` alone, and by the Win32 specification
/// a root directory cannot be searched (measured: `FindFirstFileW(r"C:\")` gives
/// `ERROR_FILE_NOT_FOUND`). The tree lines up nodes of real drives, so this route, where the
/// only supplier of the old attributes falls, is blocked at the entry point
/// ([`FilePropertiesController::handle_show_tree_attributes`](crate::presentation::windows::window_state::FilePropertiesController)).
///
/// If this premise collapses (= the root becomes readable too), the guard at the entry point can
/// be reviewed, so this fails. It also measures that it can be read by the equivalent of
/// `GetFileAttributesW` (`std::fs::metadata` succeeds), leaving it on record that it is not "there
/// is no means of reading" but "this implementation cannot read it".
#[test]
fn get_item_cannot_read_a_drive_root() {
    let fs = LocalFileSystem::new();
    let root = std::path::Path::new("C:\\");

    assert!(
        std::fs::metadata(root).is_ok(),
        "precondition: the root itself exists, and its attributes can be read through another API"
    );
    let res = fs.get_item(root);
    assert!(
        res.is_err(),
        "FindFirstFileW cannot search the root (if it becomes readable, review the entry guard)"
    );
    // However it **does not claim `PathNotFound`** (#1673). The root fails with
    // `ERROR_FILE_NOT_FOUND` but does exist, and `PathNotFound` is, across the codebase, the
    // contract of "certainly absent" (`exists_from_lookup` / `presence_from_app_error` map only
    // that to "absent", which becomes the basis of irreversible actions). If classified by the
    // code alone, that falls to the "gone" side.
    assert!(
        !matches!(res, Err(crate::domain::error::AppError::PathNotFound(_))),
        "an existing root must not be classified as absent"
    );
}

/// The attributes returned by the enumeration are never 0 (#1621).
///
/// This is the very basis for the Undo of a bulk attribute change **not** judging "is the old
/// value empty". The only way to reach the attribute dialog is `supports_attribute_change()`
/// being true = the local FS only, and the supplier of the old attributes is the
/// `dwFileAttributes` of `FindFirstFileW` measured here. **Even if all attributes are dropped,
/// `FILE_ATTRIBUTE_NORMAL` (0x80) is set**, so the state "empty old attributes" cannot be made
/// (on the timestamp side the `Option` can be empty, so `is_undoable` looks at the old value,
/// #1621).
///
/// It also measures that `set_attributes(_, 0)` is a **real change** (clearing all attributes).
/// An Undo that writes back 0 does not become a silent no-op like the timestamp side. If this
/// premise collapses, this fails.
#[test]
fn enumerated_attributes_are_never_zero() {
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let cleared = temp_path.join("cleared.txt");
    File::create(&cleared).expect("Failed to create test file");
    std::fs::create_dir(temp_path.join("subdir")).expect("Failed to create test subdir");

    let fs = LocalFileSystem::new();
    fs.set_attributes(&cleared, 0)
        .unwrap_or_else(|e| panic!("set_attributes(0) failed: {:?}", e));

    assert_eq!(
        fs.get_item(&cleared).expect("get_item").attributes,
        FILE_ATTRIBUTE_NORMAL,
        "even when all attributes are dropped it does not become 0, and NORMAL is set"
    );

    let items = collect_directory(&fs, temp_path).expect("Failed to list directory");
    let zero: Vec<&str> = items
        .iter()
        .filter(|i| i.attributes == 0)
        .map(|i| i.name.as_str())
        .collect();
    assert!(
        zero.is_empty(),
        "an item with attribute 0 was enumerated (old attributes could be \"empty\"): {:?}",
        zero
    );
}

/// An empty folder can be removed with `remove_empty_dir` (#2029).
#[test]
fn remove_empty_dir_removes_an_empty_folder() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let target = temp_dir.path().join("empty");
    std::fs::create_dir(&target).expect("create the folder");

    let fs = LocalFileSystem::new();
    let outcome = fs
        .remove_empty_dir(&target)
        .expect("an empty folder can be removed");

    assert_eq!(
        outcome,
        crate::domain::file_system::EmptyDirRemoval::Removed
    );
    assert!(!target.exists(), "the folder remains");
}

/// `remove_empty_dir` refuses a folder with a child, and both the folder and the child remain
/// (#2029).
///
/// This match detects the mutation where changing `std::fs::remove_dir` to the equivalent of
/// `remove_dir_all` deletes the child along with it.
#[test]
fn remove_empty_dir_refuses_a_folder_with_a_child_and_keeps_it() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let target = temp_dir.path().join("not_empty");
    std::fs::create_dir(&target).expect("create the folder");
    let child = target.join("child.txt");
    File::create(&child).expect("create the child file");

    let fs = LocalFileSystem::new();
    let result = fs.remove_empty_dir(&target);

    assert!(result.is_err(), "a non-empty folder must not be removable");
    assert!(target.exists(), "the folder itself was removed");
    assert!(child.exists(), "the child file was removed");
}

/// `remove_zone_identifier` removes the real stream through the `WritableFileSystem` contract
/// reached via `FileSystem::as_writable()` (#1373).
#[test]
fn remove_zone_identifier_goes_through_the_writable_contract() {
    use crate::domain::file_system::WritableFileSystem;

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let path = temp_dir.path().join("downloaded.txt");
    std::fs::write(&path, b"x").expect("create the file");
    let stream_path = format!("{}:Zone.Identifier", path.display());
    std::fs::write(&stream_path, b"[ZoneTransfer]\r\nZoneId=3\r\n").expect("create the stream");

    let fs = LocalFileSystem::new();
    let writable: &dyn WritableFileSystem =
        FileSystem::as_writable(&fs).expect("LocalFileSystem has WritableFileSystem");

    assert!(writable.supports_zone_identifier_removal());
    assert!(
        writable
            .remove_zone_identifier(&path)
            .expect("remove_zone_identifier failed")
    );
    assert!(
        std::fs::metadata(&stream_path).is_err(),
        "the Zone.Identifier stream remains"
    );
}

/// `query::direct_modified` can follow a change of the contents by a direct stat (#2327). This
/// is the very role of a direct stat, as opposed to the listing (`FindFirstFileW`) and
/// `get_item`, which stay stale indefinitely.
#[test]
fn direct_modified_sees_a_change_inside_the_folder() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let child = temp_dir.path().join("child");
    std::fs::create_dir(&child).expect("create the child folder");

    let t0 = query::direct_modified(&child).expect("a direct stat should be possible");

    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(child.join("new.txt"), b"x").expect("write into the child folder");

    let t1 = query::direct_modified(&child).expect("a direct stat should be possible");
    assert!(
        t1 > t0,
        "a write to the child folder should show in the direct stat: t0={t0:?}, t1={t1:?}"
    );

    let missing = temp_dir.path().join("no-such-child");
    assert_eq!(
        query::direct_modified(&missing),
        None,
        "a nonexistent path should be None"
    );
}

/// The display name of the real-path known folder (Downloads) is the same shell display name as
/// Explorer's (#2320). In a Japanese environment it is `ダウンロード`, and in an English
/// environment both are `Downloads`, so they match regardless of the environment. If the wiring
/// comes off, it becomes `Downloads` in a Japanese environment and this fails.
#[test]
fn display_name_of_known_folder_matches_shell_display_name() {
    use windows::Win32::UI::Shell::{FOLDERID_Downloads, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    let _com = ComScope::new();
    // SAFETY: on success the PWSTR is allocated with CoTaskMemAlloc, and is freed after being
    // copied into a string.
    let downloads = unsafe {
        let pwstr = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None)
            .expect("FOLDERID_Downloads should be resolvable");
        let path = pwstr.to_string().expect("should be readable as UTF-16");
        windows::Win32::System::Com::CoTaskMemFree(Some(pwstr.0 as *const _));
        std::path::PathBuf::from(path)
    };
    if crate::infrastructure::network_path::is_network_path(&downloads) {
        // In an environment redirected to a NAS, it is by design not put into the table (it
        // stays the English name).
        return;
    }
    let expected = crate::infrastructure::drives_root_filesystem::shell_display_name(
        &downloads.to_string_lossy(),
    )
    .expect("the shell display name of Downloads should be obtainable");
    assert_eq!(
        LocalFileSystem::new().get_display_name(&downloads),
        Some(expected)
    );
}

/// The name of a known folder takes precedence over `file_name()` (#2320). The table is decided
/// by the language of the real machine (empty in an English environment), so a fake table is
/// used to assert regardless of the environment. Places the table does not answer for are as
/// before.
#[test]
fn display_name_prefers_known_folder_name_over_file_name() {
    let known = |path: &Path| {
        (path == Path::new(r"C:\Users\u\Downloads")).then(|| "ダウンロード".to_string())
    };
    assert_eq!(
        display_name_of(Path::new(r"C:\Users\u\Downloads"), known).as_deref(),
        Some("ダウンロード")
    );
    assert_eq!(
        display_name_of(Path::new(r"C:\Users\u\Downloads\sub"), known).as_deref(),
        Some("sub")
    );
    assert_eq!(
        display_name_of(Path::new(r"C:\"), known).as_deref(),
        Some("C:")
    );
}

/// The display name of a place that is not a known folder is as before (preventing a regression
/// of #2320). An ordinary folder gets the folder name (even if it has the same name as a known
/// folder), and a drive root gets `C:`.
#[test]
fn display_name_of_ordinary_folder_and_drive_root_unchanged() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let dir = temp_dir.path().join("Downloads");
    std::fs::create_dir(&dir).unwrap();
    let fs = LocalFileSystem::new();
    assert_eq!(fs.get_display_name(&dir).as_deref(), Some("Downloads"));
    assert_eq!(
        fs.get_display_name(Path::new(r"C:\")).as_deref(),
        Some("C:")
    );
}

/// The judgment of volumes (#2621). If even 1 source is on a volume different from the
/// destination, it "rewrites".
///
/// It fails with a mutation that looks only at the first item (overlooking that a sibling
/// resolves to another volume through a junction) and with a mutation that falls to false when
/// it cannot be resolved (which could delete the source by skipping the verification).
#[test]
fn move_rewrites_data_checks_every_source_and_fails_safe() {
    let identity = |p: &Path| -> Option<Vec<u16>> {
        let s = p.to_string_lossy();
        if s.starts_with("C:") {
            Some(vec![1])
        } else if s.starts_with("D:") {
            Some(vec![2])
        } else {
            None
        }
    };
    let c = |s: &str| PathBuf::from(s);
    assert!(!move_rewrites_data(
        &[c("C:\\a"), c("C:\\b")],
        Path::new("C:\\dest"),
        &identity
    ));
    assert!(move_rewrites_data(
        &[c("C:\\a"), c("D:\\b")],
        Path::new("C:\\dest"),
        &identity
    ));
    assert!(move_rewrites_data(
        &[c("C:\\a")],
        Path::new("D:\\dest"),
        &identity
    ));
    assert!(move_rewrites_data(
        &[c("X:\\a")],
        Path::new("C:\\dest"),
        &identity
    ));
    assert!(move_rewrites_data(
        &[c("C:\\a")],
        Path::new("X:\\dest"),
        &identity
    ));
}

/// A move within the same volume does not rewrite (resolved with the real volume).
#[test]
fn native_move_within_one_volume_does_not_rewrite_data() {
    let temp = TempDir::new().unwrap();
    let src = temp.path().join("a.txt");
    File::create(&src).unwrap();
    let dest = temp.path().join("dest");
    std::fs::create_dir(&dest).unwrap();
    let fs = LocalFileSystem::new();
    assert!(!WritableFileSystem::native_move_rewrites_data(
        &fs,
        &[src],
        &dest
    ));
}

/// Backs the declaration of `supports_exclusive_create` (#1391) with a real FS. Creating a
/// checksum file protects other people's files by relying on "`create_file` refuses an existing
/// one", so if the declaration is true but `create_file` changes to truncate an existing file,
/// this fails.
#[test]
fn exclusive_create_declaration_matches_create_file() {
    let fs = LocalFileSystem::new();
    let writable = fs.as_writable().expect("LocalFileSystem is writable");
    assert!(writable.supports_exclusive_create());

    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("out.sha256"), b"someone else's").unwrap();
    let r = writable.create_file(tmp.path(), "out.sha256", None);
    assert!(
        matches!(&r, Err(AppError::AlreadyExists(n)) if n == "out.sha256"),
        "{r:?}"
    );
    assert_eq!(
        std::fs::read(tmp.path().join("out.sha256")).unwrap(),
        b"someone else's",
        "the existing contents are not changed"
    );
}

// ---- #1464 attribute changes for compression / encryption / not-indexed ----

pub(super) mod ntfs_attribute_tests {
    use super::*;
    use crate::domain::error::AppError;
    use std::os::windows::fs::MetadataExt;

    const R: u32 = 0x1;
    const C: u32 = 0x800;
    const N: u32 = 0x2000;
    const E: u32 = 0x4000;

    fn attrs(path: &Path) -> u32 {
        std::fs::metadata(path).expect("metadata").file_attributes()
    }

    /// Whether the volume of `path` reports compression (`FILE_FILE_COMPRESSION`). Only when it
    /// does not report it, log and return `false` (skip the test). If it reports it, return
    /// `true`, and a later `Unsupported` is failed as a regression — it is not silently made
    /// green.
    pub(in crate::infrastructure::local_filesystem) fn compression_available(
        path: &Path,
        what: &str,
    ) -> bool {
        use windows::Win32::Storage::FileSystem::{GetVolumeInformationW, GetVolumePathNameW};
        use windows::core::PCWSTR;
        const FILE_FILE_COMPRESSION: u32 = 0x10;

        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut root = vec![0u16; 261];
        // SAFETY: `wide` is NUL-terminated, and `root` is a mutable buffer to write into.
        let got_root = unsafe { GetVolumePathNameW(PCWSTR(wide.as_ptr()), &mut root) }.is_ok();
        let mut flags = 0u32;
        let supported = got_root
            // SAFETY: `root` is the path that `GetVolumePathNameW` wrote NUL-terminated.
            && unsafe {
                GetVolumeInformationW(
                    PCWSTR(root.as_ptr()),
                    None,
                    None,
                    None,
                    Some(&mut flags),
                    None,
                )
            }
            .is_ok()
            && flags & FILE_FILE_COMPRESSION != 0;
        if !supported {
            eprintln!(
                "skip {what}: the volume of the temporary directory does not report compression"
            );
        }
        supported
    }

    #[test]
    fn set_attributes_compresses_and_decompresses_file_and_dir() {
        let tmp = TempDir::new().expect("tempdir");
        let file = tmp.path().join("big.txt");
        std::fs::write(&file, vec![b'a'; 64 * 1024]).expect("write");
        let dir = tmp.path().join("sub");
        std::fs::create_dir(&dir).expect("mkdir");
        let fs = LocalFileSystem::new();
        if !compression_available(tmp.path(), "compress") {
            return;
        }

        for target in [&file, &dir] {
            let cur = attrs(target);
            fs.set_attributes(target, cur | C).expect("compress");
            assert_eq!(attrs(target) & C, C, "C is set on {target:?}");
            let cur = attrs(target);
            fs.set_attributes(target, cur & !C).expect("decompress");
            assert_eq!(attrs(target) & C, 0, "C is cleared from {target:?}");
        }
    }

    #[test]
    fn set_attributes_compresses_readonly_file() {
        let tmp = TempDir::new().expect("tempdir");
        let file = tmp.path().join("ro.txt");
        std::fs::write(&file, vec![b'b'; 32 * 1024]).expect("write");
        let fs = LocalFileSystem::new();
        if !compression_available(tmp.path(), "compress readonly") {
            return;
        }
        let base = attrs(&file);
        fs.set_attributes(&file, base | R).expect("readonly");

        fs.set_attributes(&file, attrs(&file) | C)
            .expect("compress readonly");
        let a = attrs(&file);
        assert_eq!(a & (R | C), R | C, "both R and C are set: {a:#x}");
        // Cleanup (if it stays read-only, deleting the TempDir can fail).
        fs.set_attributes(&file, a & !R & !C).expect("cleanup");
    }

    #[test]
    fn set_attributes_toggles_not_content_indexed() {
        let tmp = TempDir::new().expect("tempdir");
        let file = tmp.path().join("n.txt");
        std::fs::write(&file, b"x").expect("write");
        let fs = LocalFileSystem::new();
        fs.set_attributes(&file, attrs(&file) | N).expect("set N");
        assert_eq!(attrs(&file) & N, N);
        fs.set_attributes(&file, attrs(&file) & !N)
            .expect("clear N");
        assert_eq!(attrs(&file) & N, 0);
    }

    /// A bit outside the mask (compression C) stays as the real attribute even if the passed
    /// value is 0 (#1464). It fails when C disappears in a regression (making the outside of the
    /// mask 0 as given and decompressing).
    #[test]
    fn set_attributes_masked_keeps_bits_outside_mask() {
        const H: u32 = 0x2;
        let tmp = TempDir::new().expect("tempdir");
        let file = tmp.path().join("m.txt");
        std::fs::write(&file, vec![b'c'; 64 * 1024]).expect("write");
        let fs = LocalFileSystem::new();
        if !compression_available(tmp.path(), "masked keeps compressed") {
            return;
        }
        fs.set_attributes(&file, attrs(&file) | C)
            .expect("compress");
        assert_eq!(attrs(&file) & C, C, "precondition: C is set");

        // Apply an old value (without C) + H with mask=H.
        let stale = attrs(&file) & !C;
        fs.set_attributes_masked(&file, stale | H, H)
            .expect("masked");
        let a = attrs(&file);
        assert_eq!(a & C, C, "C outside the mask remains: {a:#x}");
        assert_eq!(a & H, H, "H is attached: {a:#x}");

        fs.set_attributes_masked(&file, 0, H | C).expect("cleanup");
    }

    /// Only the masked bit is cleared, and the others (read-only R) remain.
    #[test]
    fn set_attributes_masked_clears_only_masked_bit() {
        const H: u32 = 0x2;
        let tmp = TempDir::new().expect("tempdir");
        let file = tmp.path().join("hr.txt");
        std::fs::write(&file, b"x").expect("write");
        let fs = LocalFileSystem::new();
        fs.set_attributes(&file, attrs(&file) | H | R).expect("H|R");

        fs.set_attributes_masked(&file, 0, H).expect("clear H");
        let a = attrs(&file);
        assert_eq!(a & H, 0, "H is cleared: {a:#x}");
        assert_eq!(a & R, R, "R remains: {a:#x}");

        fs.set_attributes(&file, a & !R).expect("cleanup");
    }

    #[ignore = "EncryptFileW automatically generates an EFS certificate in the user's certificate store on first use and permanently changes the execution environment, so it is run manually only"]
    #[test]
    fn set_attributes_encrypt_ok_or_unsupported() {
        let tmp = TempDir::new().expect("tempdir");
        let file = tmp.path().join("enc.txt");
        std::fs::write(&file, b"secret").expect("write");
        let fs = LocalFileSystem::new();
        match fs.set_attributes(&file, attrs(&file) | E) {
            Ok(()) => {
                assert_eq!(
                    attrs(&file) & E,
                    E,
                    "E is not set although Ok (a silent no-op)"
                );
                fs.set_attributes(&file, attrs(&file) & !E)
                    .expect("decrypt");
                assert_eq!(attrs(&file) & E, 0, "E is cleared by the unblock");
            }
            Err(AppError::Unsupported) => {
                eprintln!("encrypt: not supported in this environment (Unsupported)");
            }
            Err(e) => panic!("neither Ok nor Unsupported: {e:?}"),
        }
    }
}

// ─── open_overwrite_existing (#1369) ───────────────────────────────────────

/// A file with the hidden attribute can be replaced, and the hidden attribute remains. If
/// implemented with `File::create` (CREATE_ALWAYS), it fails with access denied (or the
/// attribute disappears even on success).
#[test]
fn open_overwrite_existing_keeps_hidden_attribute() {
    use std::io::Write;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("hidden.txt");
    std::fs::write(&path, b"old old old").expect("write");
    let fs = LocalFileSystem::new();
    let hidden = FILE_ATTRIBUTE_HIDDEN.0;
    fs.set_attributes(&path, hidden).expect("set hidden");

    let mut w = fs
        .open_overwrite_existing(&path)
        .unwrap_or_else(|e| panic!("cannot open a file with the hidden attribute: {e:?}"));
    w.write_all(b"new").expect("write");
    w.flush().expect("flush");
    drop(w);

    assert_eq!(std::fs::read(&path).expect("read"), b"new");
    assert_eq!(
        fs.get_item(&path).expect("get_item").attributes & hidden,
        hidden,
        "the hidden attribute disappeared"
    );
}

/// A path that does not exist fails without being created (it is a replace-only entry, and does
/// not turn into a new creation).
#[test]
fn open_overwrite_existing_does_not_create() {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("missing.txt");
    let fs = LocalFileSystem::new();
    assert!(fs.open_overwrite_existing(&path).is_err());
    assert!(
        !path.exists(),
        "a file was created at a path that did not exist"
    );
}

/// Virtual Trash (#1434): a UNC path is a target by the shape of the string alone (the extended
/// notation `\\?\UNC\` too).
#[test]
fn unc_paths_support_virtual_trash() {
    let fs = LocalFileSystem::new();
    assert!(fs.supports_virtual_trash(Path::new(r"\\server\share\a")));
    assert!(fs.supports_virtual_trash(Path::new(r"\\?\UNC\server\share\a")));
}

/// Virtual Trash (#1434): a fixed disk (the system drive of the real machine) uses the shell's
/// Recycle Bin, so it is out of scope.
#[test]
fn fixed_system_drive_does_not_support_virtual_trash() {
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
    let fs = LocalFileSystem::new();
    assert!(!fs.supports_virtual_trash(Path::new(&format!(r"{drive}\Windows\a.txt"))));
}

/// The classification rule of the Virtual Trash (#1434). With the drive type swapped out, it
/// guards that only removable and network drives are true, that the long form `\\?\C:\` is also
/// treated as a drive letter, and that a form that cannot be judged is false.
#[test]
fn virtual_trash_location_rule_depends_on_drive_type() {
    let types = |letter: char| match letter.to_ascii_lowercase() {
        'r' => DRIVE_REMOVABLE,
        'n' => DRIVE_REMOTE,
        _ => 3, // DRIVE_FIXED
    };
    assert!(location_lacks_recycle_bin(r"R:\a", types));
    assert!(location_lacks_recycle_bin(r"n:\a", types));
    assert!(location_lacks_recycle_bin(r"\\?\N:\a", types));
    assert!(!location_lacks_recycle_bin(r"C:\a", types));
    assert!(!location_lacks_recycle_bin(r"\\?\C:\a", types));
    assert!(location_lacks_recycle_bin("//server/share/a", types));
    assert!(!location_lacks_recycle_bin(r"relative\a", types));
    assert!(!location_lacks_recycle_bin("::{GUID}", types));
    assert_eq!(classify_location(r"\\?\unc\s\x"), PathLocation::Unc);
    assert_eq!(classify_location(r"\\?\C:\x"), PathLocation::Drive('C'));
}

/// A path the Recycle Bin would silently destroy (#3048) is not offered to it — but only where the
/// shell's Recycle Bin is the route. On a location without one the Virtual Trash takes the item, so
/// the answer stays `true` there; refusing it would leave only permanent deletion.
#[test]
fn can_move_to_trash_rejects_a_local_path_at_max_path() {
    let types = |letter: char| match letter.to_ascii_lowercase() {
        'n' => DRIVE_REMOTE,
        _ => 3, // DRIVE_FIXED
    };
    let of_len =
        |prefix: &str, n: usize| PathBuf::from(format!("{prefix}{}", "a".repeat(n - prefix.len())));

    assert!(can_move_to_trash_with(&of_len(r"C:\", 259), types));
    assert!(!can_move_to_trash_with(&of_len(r"C:\", 260), types));
    assert!(can_move_to_trash_with(&of_len(r"N:\", 260), types));
    assert!(can_move_to_trash_with(
        &of_len(r"\\server\share\", 300),
        types
    ));
    // The abnormal-name rule (#1706) still wins at any length.
    assert!(!can_move_to_trash_with(Path::new(r"C:\dir\dot."), types));
    assert!(!can_move_to_trash_with(Path::new(r"N:\dir\dot."), types));
}

/// The local `item_location` makes the boundary path a physical path as it is (UNC likewise).
#[test]
fn item_location_matches_resolver_identity() {
    let fs = LocalFileSystem::new();
    for p in [r"C:\x\a.txt", r"\\srv\share\a.txt"] {
        assert_eq!(
            fs.item_location(Path::new(p)),
            Some(crate::domain::virtual_path::VirtualPath::Physical(
                PathBuf::from(p)
            ))
        );
    }
}

/// The zone of a fetched copy returns the file's own mark as it is (#2896).
#[test]
fn fetched_copy_zone_reads_the_file_itself() {
    use crate::domain::zone_identifier::ZoneId;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, b"x").unwrap();
    let fs = LocalFileSystem::new();
    assert_eq!(fs.fetched_copy_zone(&path), None);

    std::fs::write(
        format!("{}:Zone.Identifier", path.display()),
        "[ZoneTransfer]\r\nZoneId=3\r\n",
    )
    .unwrap();
    assert_eq!(fs.fetched_copy_zone(&path), Some(ZoneId::Internet));
}

/// Every file and folder under `root`, relative to it, sorted (#3211).
fn entries_under(root: &Path) -> Vec<String> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            out.push(
                path.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
            );
            if path.is_dir() {
                walk(&path, root, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

/// `create_dir` / `create_file` refuse a name that would not stay directly under the parent
/// (#3211). The second line behind the transfer's own check: `Path::join` with `..\x` climbs out
/// and with `C:x` lands in the current directory of drive C.
#[test]
fn create_dir_and_create_file_reject_names_that_leave_the_parent() {
    let temp = TempDir::new().unwrap();
    let parent = temp.path().join("a").join("parent");
    std::fs::create_dir_all(&parent).unwrap();
    let fs = LocalFileSystem::new();
    let w = fs.as_writable().unwrap();
    for name in [
        "..",
        ".",
        "..\\escaped3211",
        "x/../../escaped3211",
        "C:escaped3211",
    ] {
        assert!(
            w.create_dir(&parent, name, None).is_err(),
            "create_dir must refuse {name:?}"
        );
        assert!(
            w.create_file(&parent, name, None).is_err(),
            "create_file must refuse {name:?}"
        );
    }
    assert_eq!(
        entries_under(temp.path()),
        vec!["a".to_string(), "a\\parent".to_string()],
        "nothing may be created anywhere"
    );
    assert!(
        !std::env::current_dir()
            .unwrap()
            .join("escaped3211")
            .exists()
    );
}

/// `open_write` refuses a path with a `..` segment and a drive-relative path (#3211) — the two
/// spellings a joined source name leaves behind.
#[test]
fn open_write_rejects_dot_dot_segments_and_drive_relative_paths() {
    let temp = TempDir::new().unwrap();
    let dest = temp.path().join("a").join("out");
    std::fs::create_dir_all(dest.join("x")).unwrap();
    let fs = LocalFileSystem::new();
    let w = fs.as_writable().unwrap();

    let climbing = dest.join("x").join("..").join("..").join("escaped3211.txt");
    assert!(w.open_write(&climbing, None, None, None).is_err());
    let drive_relative = dest.join("x").join("C:escaped3211.txt");
    assert_eq!(drive_relative, PathBuf::from("C:escaped3211.txt"));
    assert!(w.open_write(&drive_relative, None, None, None).is_err());

    assert_eq!(
        entries_under(temp.path()),
        vec![
            "a".to_string(),
            "a\\out".to_string(),
            "a\\out\\x".to_string()
        ]
    );
    assert!(
        !std::env::current_dir()
            .unwrap()
            .join("escaped3211.txt")
            .exists()
    );
    // An ordinary absolute path still opens.
    assert!(
        w.open_write(&dest.join("x").join("ok.txt"), None, None, None)
            .is_ok()
    );
}

/// `write_zone_identifier` writes the real stream through the `WritableFileSystem` contract (#3213).
#[test]
fn write_zone_identifier_writes_the_mark() {
    use crate::domain::file_system::WritableFileSystem;
    use crate::domain::zone_identifier::ZoneId;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, b"x").unwrap();
    let fs = LocalFileSystem::new();
    assert_eq!(crate::infrastructure::zone_identifier::read(&path), None);

    WritableFileSystem::write_zone_identifier(&fs, &path, ZoneId::Trusted)
        .expect("write_zone_identifier failed");

    assert_eq!(
        crate::infrastructure::zone_identifier::read(&path),
        Some(ZoneId::Trusted)
    );
}

/// A mark that cannot be read (here a sharing violation) is not "no mark": the streaming copy
/// would drop it (PR#3237 review). Fails when: `fetched_copy_zone` uses `zone_identifier::read`,
/// which folds the failure into `None`.
#[test]
fn fetched_copy_zone_reads_an_unreadable_mark_as_internet() {
    use crate::domain::zone_identifier::ZoneId;
    use std::os::windows::fs::OpenOptionsExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, b"x").unwrap();
    crate::infrastructure::zone_identifier::write(&path, ZoneId::Trusted).unwrap();
    let holder = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(format!("{}:Zone.Identifier", path.display()))
        .expect("hold the mark stream exclusively");

    let zone = LocalFileSystem::new().fetched_copy_zone(&path);

    drop(holder);
    assert_eq!(zone, Some(ZoneId::Internet));
}
