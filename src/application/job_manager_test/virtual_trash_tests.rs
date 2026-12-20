//! Setting aside into, and restoring from, the Virtual Trash (#1434).
//!
//! The source is a mock imitating "a storage location without a Recycle Bin"
//! (`set_virtual_trash_support(true)`), and the set-aside destination is the real local FS in a
//! temporary directory. The set-aside destination is made real because we want to measure what
//! the container, the manifest and the cleanup actually leave on disk (the mock's write record
//! cannot show "whether it disappeared").

use super::super::jobs::{DeleteJob, FileJob, JobContext, RestoreItemsJob};
use super::super::virtual_trash_jobs::RestoreVirtualTrashJob;
use crate::application::job_manager::TransferUndoInfo;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, FileType, ProgressInfo, TransferSource};
use crate::domain::job_ui::OverwriteChoice;
use crate::domain::virtual_path::VirtualPath;
use crate::domain::virtual_trash::{MANIFEST_FILE, Manifest, VirtualTrashPolicy, entry_name};
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, MockFileSystem};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Runs the job and returns the result and the results (a conflict always answers "Overwrite").
fn run(job: impl FileJob) -> (Result<(), AppError>, Option<TransferUndoInfo>) {
    run_choosing(job, OverwriteChoice::Overwrite)
}

/// Runs with the answer to a conflict chosen.
fn run_choosing(
    job: impl FileJob,
    choice: OverwriteChoice,
) -> (Result<(), AppError>, Option<TransferUndoInfo>) {
    // Cleaning up the set-aside destination (permanent deletion on the local FS) goes through
    // IFileOperation, so COM is required. The production job thread is already initialized.
    let _com = crate::infrastructure::com_scope::ComScope::new();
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
    let info = ctx.transfer_undo.borrow_mut().take();
    (res, info)
}

/// A mock imitating a storage location without a Recycle Bin. It holds `/r/a.txt` ("hello") and
/// `/r/d/b.txt` ("bb").
fn remote() -> (Arc<MockFileSystem>, Arc<dyn FileSystem>) {
    let mock = MockFileSystem::new(vec![]);
    mock.set_virtual_trash_support(true);
    mock.set_read_data(PathBuf::from("/r/a.txt"), b"hello".to_vec());
    mock.mark_as_dir(PathBuf::from("/r/d"));
    mock.set_directory_listing(
        PathBuf::from("/r/d"),
        vec![FileItem::new(
            "b.txt".into(),
            PathBuf::from("/r/d/b.txt"),
            FileType::File,
            2,
            None,
            0,
        )],
    );
    mock.set_read_data(PathBuf::from("/r/d/b.txt"), b"bb".to_vec());
    let mock = Arc::new(mock);
    let fs: Arc<dyn FileSystem> = mock.clone();
    (mock, fs)
}

fn policy(root: &Path, max_bytes: u64) -> VirtualTrashPolicy {
    VirtualTrashPolicy {
        root: root.to_path_buf(),
        local_fs: Arc::new(LocalFileSystem::new()),
        retention_days: 7,
        max_bytes,
        verify: false,
    }
}

fn delete_job(
    fs: &Arc<dyn FileSystem>,
    paths: &[&str],
    permanent: bool,
    policy: Option<VirtualTrashPolicy>,
) -> DeleteJob {
    let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
    DeleteJob {
        items: TransferSource::all_from(paths, Vec::new(), fs),
        hwnd: None,
        permanent,
        virtual_trash: policy,
    }
}

/// The set-aside units directly under the set-aside folder (folders that hold a manifest).
fn entries(root: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut v: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    v.sort();
    v
}

fn deletes(mock: &MockFileSystem) -> Vec<Vec<PathBuf>> {
    mock.calls
        .lock()
        .unwrap()
        .iter()
        .filter_map(|c| match c {
            CallLog::DeleteItems(p) => Some(p.clone()),
            _ => None,
        })
        .collect()
}

/// The target items are carried with their contents under a set-aside unit, disappear from the
/// source, and are recorded in the results as `(original, set-aside destination)`. It fails if
/// the set-aside destination has no entity, the source remains, or the results are empty.
#[test]
fn delete_job_moves_eligible_items_into_trash_entry() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let (mock, fs) = remote();

    let (res, info) = run(delete_job(
        &fs,
        &["/r/a.txt", "/r/d"],
        false,
        Some(policy(&root, 1024)),
    ));
    res.expect("setting aside succeeds");
    let info = info.expect("the deletion writes results");

    let es = entries(&root);
    assert_eq!(es.len(), 1, "one set-aside unit per deletion");
    let entry = &es[0];
    assert_eq!(
        std::fs::read(entry.join("0").join("a.txt")).unwrap(),
        b"hello"
    );
    assert_eq!(
        std::fs::read(entry.join("0").join("d").join("b.txt")).unwrap(),
        b"bb"
    );
    let manifest =
        Manifest::from_toml(&std::fs::read_to_string(entry.join(MANIFEST_FILE)).unwrap()).unwrap();
    let originals: Vec<&str> = manifest.items.iter().map(|i| i.original.as_str()).collect();
    assert_eq!(originals, vec!["/r/a.txt", "/r/d"]);

    assert_eq!(
        deletes(&mock),
        vec![vec![PathBuf::from("/r/a.txt"), PathBuf::from("/r/d")]],
        "the source is deleted exactly once, in the later stage of the move"
    );
    let srcs: Vec<&Path> = info
        .virtual_trashed
        .iter()
        .map(|(s, _)| s.as_path())
        .collect();
    assert_eq!(srcs, vec![Path::new("/r/a.txt"), Path::new("/r/d")]);
    assert!(
        info.virtual_trashed.iter().all(|(_, t)| t.exists()),
        "the set-aside destination in the results really exists"
    );
    assert!(info.changed_any);
    assert_eq!(info.deleted_paths.len(), 2);
    assert!(
        info.items.is_empty(),
        "no material for the shell's Recycle Bin"
    );
}

/// If the limit is exceeded, not a single item is moved. It fails if the deletion of the source
/// is called or a set-aside unit remains.
#[test]
fn delete_job_too_large_deletes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let (mock, fs) = remote();

    // a.txt 5 bytes + d/b.txt 2 bytes = 7 > 6.
    let (res, info) = run(delete_job(
        &fs,
        &["/r/a.txt", "/r/d"],
        false,
        Some(policy(&root, 6)),
    ));
    assert!(
        matches!(res, Err(AppError::VirtualTrashTooLarge { .. })),
        "{res:?}"
    );
    assert!(deletes(&mock).is_empty(), "the source is not touched");
    assert!(entries(&root).is_empty(), "no container is created either");
    let info = info.expect("results are written even on failure");
    assert!(!info.changed_any);
    assert!(info.virtual_trashed.is_empty());
}

/// It does not apply to permanent deletion. It fails if anything was set aside or a set-aside
/// unit was created.
#[test]
fn delete_job_permanent_bypasses_virtual_trash() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let (mock, fs) = remote();

    let (res, info) = run(delete_job(
        &fs,
        &["/r/a.txt"],
        true,
        Some(policy(&root, 1024)),
    ));
    res.expect("permanent deletion succeeds");
    assert!(entries(&root).is_empty());
    assert!(info.unwrap().virtual_trashed.is_empty());
    assert!(
        mock.calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| matches!(c, CallLog::DeleteItemsPermanently(_))),
        "reaches the route of permanent deletion"
    );
}

/// Without a policy (retention 0 days = disabled), the deletion is passed to the FS as before.
/// It fails if anything was set aside.
#[test]
fn delete_job_policy_none_keeps_legacy_path() {
    let (mock, fs) = remote();
    let (res, info) = run(delete_job(&fs, &["/r/a.txt"], false, None));
    res.expect("the conventional deletion succeeds");
    assert!(info.unwrap().virtual_trashed.is_empty());
    assert_eq!(deletes(&mock), vec![vec![PathBuf::from("/r/a.txt")]]);
}

/// Only expired set-aside units are cleaned up. Things the user placed and set-aside units
/// within their time are kept.
#[test]
fn delete_job_purges_expired_entries() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let old = root.join("20000101-000000-00000000");
    let notes = root.join("my-notes");
    let fresh = root.join(entry_name(std::time::SystemTime::now(), 7));
    for d in [&old, &notes, &fresh] {
        std::fs::create_dir_all(d.join("0")).unwrap();
        std::fs::write(d.join("0").join("x"), b"x").unwrap();
    }
    let (_mock, fs) = remote();

    let (res, _) = run(delete_job(
        &fs,
        &["/r/a.txt"],
        false,
        Some(policy(&root, 1024)),
    ));
    res.expect("setting aside succeeds");
    assert!(!old.exists(), "the expired one is deleted");
    assert!(notes.exists(), "an unparsable name is not deleted");
    assert!(fresh.exists(), "one within its time is not deleted");
    assert_eq!(
        entries(&root).len(),
        3,
        "my-notes, the one within its time, and this time's"
    );
}

/// An item whose deletion at the source failed is not recorded in the set-aside results, and no
/// copy remains at the set-aside destination.
#[test]
fn delete_job_retained_source_drops_trash_copy_and_record() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let (mock, fs) = remote();
    mock.set_error(PathBuf::from("/r/a.txt"), "locked".into());

    let (res, info) = run(delete_job(
        &fs,
        &["/r/a.txt"],
        false,
        Some(policy(&root, 1024)),
    ));
    assert!(res.is_err(), "the failure to delete the source is reported");
    let info = info.unwrap();
    assert!(
        info.virtual_trashed.is_empty(),
        "a source that remained is not treated as set aside"
    );
    assert!(!info.changed_any);
    assert!(
        entries(&root).is_empty(),
        "a set-aside unit holding only a copy is not left"
    );
}

/// Things under the set-aside folder are not set aside (no nested set-aside is created). The rest
/// of the same group is set aside.
#[test]
fn delete_job_does_not_trash_items_inside_the_trash_root() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let (mock, fs) = remote();
    let inside = root.join("x.txt");

    let (res, info) = run(delete_job(
        &fs,
        &["/r/a.txt", inside.to_str().unwrap()],
        false,
        Some(policy(&root, 1024)),
    ));
    res.expect("both succeed");
    let info = info.unwrap();
    assert_eq!(info.virtual_trashed.len(), 1);
    assert_eq!(info.virtual_trashed[0].0, PathBuf::from("/r/a.txt"));
    assert!(
        deletes(&mock).contains(&vec![inside.clone()]),
        "an item below goes to the conventional deletion"
    );
}

/// Returns the items that were set aside to their original location and cleans up the set-aside
/// units that became empty. It fails if they do not return or a set-aside unit remains.
#[test]
fn restore_virtual_trash_job_moves_back_and_removes_entry() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let (_mock, fs) = remote();
    let (res, info) = run(delete_job(
        &fs,
        &["/r/a.txt"],
        false,
        Some(policy(&root, 1024)),
    ));
    res.unwrap();
    let trashed = info.unwrap().virtual_trashed;

    // The restore target is a separate mock (a state where the original location is empty).
    let dest_mock = Arc::new(MockFileSystem::new(vec![]));
    let dest: Arc<dyn FileSystem> = dest_mock.clone();
    let (res, info) = run(RestoreVirtualTrashJob {
        items: trashed.clone(),
        fs: dest,
        local_fs: Arc::new(LocalFileSystem::new()),
        shell_paths: Vec::new(),
        hwnd: None,
    });
    res.expect("the restore succeeds");
    assert_eq!(
        dest_mock.get_write_data(Path::new("/r/a.txt")).as_deref(),
        Some(&b"hello"[..]),
        "returns to the original location with the same contents"
    );
    let info = info.unwrap();
    assert_eq!(
        info.items, trashed,
        "what could be restored is recorded in the results"
    );
    assert!(info.changed_any);
    assert!(
        entries(&root).is_empty(),
        "a set-aside unit that became empty is deleted"
    );
}

/// Sets aside one item, `/r/a.txt`, and returns its results.
fn trash_one(root: &Path) -> Vec<(PathBuf, PathBuf)> {
    let (_mock, fs) = remote();
    let (res, info) = run(delete_job(
        &fs,
        &["/r/a.txt"],
        false,
        Some(policy(root, 1024)),
    ));
    res.unwrap();
    info.unwrap().virtual_trashed
}

fn restore_job(
    items: Vec<(PathBuf, PathBuf)>,
    fs: Arc<dyn FileSystem>,
    shell_paths: Vec<PathBuf>,
) -> RestoreVirtualTrashJob {
    RestoreVirtualTrashJob {
        items,
        fs,
        local_fs: Arc::new(LocalFileSystem::new()),
        shell_paths,
        hwnd: None,
    }
}

/// If the restore target has a same-named item and "Skip" is chosen, the set-aside destination
/// remains and is not recorded in the restored results either. It fails if the set-aside
/// destination is deleted (an unrecoverable loss) or recorded in the results (the record would
/// say "restored").
#[test]
fn restore_skipped_on_conflict_keeps_the_trash_copy() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let trashed = trash_one(&root);
    let dest = Arc::new(MockFileSystem::new(vec!["/r/a.txt"]));
    let (res, info) = run_choosing(
        restore_job(trashed.clone(), dest.clone(), Vec::new()),
        OverwriteChoice::Skip,
    );
    let _ = res;
    assert!(
        trashed[0].1.exists(),
        "the set-aside destination of a skipped item is kept"
    );
    let info = info.unwrap();
    assert!(info.items.is_empty(), "nothing was restored");
    assert!(
        !info.changed_any,
        "a run that wrote nothing is not a real change"
    );
    assert!(dest.get_write_data(Path::new("/r/a.txt")).is_none());
}

/// For an item that "Overwrite"s an existing item at the restore target, the set-aside
/// destination is not deleted either (a landing mixed with the user's item cannot be called
/// "restored"). It fails if it is deleted.
#[test]
fn restore_overwriting_an_existing_item_keeps_the_trash_copy() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let trashed = trash_one(&root);
    let dest = Arc::new(MockFileSystem::new(vec!["/r/a.txt"]));
    let (_res, info) = run_choosing(
        restore_job(trashed.clone(), dest, Vec::new()),
        OverwriteChoice::Overwrite,
    );
    assert!(
        trashed[0].1.exists(),
        "the set-aside destination of an item that landed by overwrite is kept"
    );
    let info = info.unwrap();
    assert!(info.items.is_empty());
    // Even if it cannot be called "restored", the destination has changed. Without the real-change
    // mark, a restore without history context (the restore screen, #2714) would not push
    // `Opaque`, and the `Z` right after would go on to the previous operation (PR P2).
    assert!(
        info.changed_any,
        "a run restored by overwrite is also a real change"
    );
}

/// What the same deletion sent to the shell's Recycle Bin is restored by the same job through
/// `restore_items`, and once restored its in-bin path is recorded in the results. It fails if
/// that is not called or not recorded.
#[test]
fn restore_also_undeletes_the_shell_part_of_a_mixed_delete() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let trashed = trash_one(&root);
    let dest = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
    let bin = PathBuf::from("C:/$Recycle.Bin/S-1/$R1.txt");
    let (res, info) = run(restore_job(
        trashed.clone(),
        dest.clone(),
        vec![bin.clone()],
    ));
    res.expect("both are restored");
    assert!(
        dest.get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::RestoreItems(p) if p == &vec![bin.clone()])),
        "calls the shell's restore"
    );
    let items = info.unwrap().items;
    assert!(
        items.contains(&(bin.clone(), bin)),
        "records the shell side's completed ones in the results"
    );
    assert!(
        items.contains(&trashed[0]),
        "the set-aside side is restored too"
    );
}

/// The deletion of an **ancestor** of the set-aside folder is not set aside (it does not try to
/// carry something under itself).
#[test]
fn delete_job_does_not_trash_an_ancestor_of_the_trash_root() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("app").join("virtual-trash");
    let (mock, fs) = remote();
    let ancestor = dir.path().join("app");

    let (res, info) = run(delete_job(
        &fs,
        &[ancestor.to_str().unwrap()],
        false,
        Some(policy(&root, 1024)),
    ));
    res.expect("goes to the conventional deletion");
    assert!(info.unwrap().virtual_trashed.is_empty());
    assert_eq!(deletes(&mock), vec![vec![ancestor]]);
}

fn opened(mock: &MockFileSystem) -> bool {
    mock.calls
        .lock()
        .unwrap()
        .iter()
        .any(|c| matches!(c, CallLog::OpenRead(_)))
}

/// `request_delete_items` does not go through the Virtual Trash even when a policy is configured
/// (it is the entry point used by deleting the created items of an Undo and by deleting the
/// source of a move to the outside; if it set things aside, the limit would stop the undo or the
/// move). Only the entry point for the user's deletion sets things aside (positive control). It
/// fails if the former sets things aside (reads the source).
#[test]
fn only_the_user_delete_request_uses_the_virtual_trash() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let jm = crate::application::job_manager::JobManager::new(Arc::new(
        crate::tests::mocks::CapturingFileOperationNotifier::new(),
    ));
    jm.set_virtual_trash(Some(policy(&root, 1024)));

    let (plain, plain_fs) = remote();
    jm.request_delete_items(
        TransferSource::all_from(vec![PathBuf::from("/r/a.txt")], Vec::new(), &plain_fs),
        None,
    );
    crate::tests::wait::until(|| !deletes(&plain).is_empty(), "conventional deletion");
    assert!(
        !opened(&plain),
        "does not set aside (does not read the source)"
    );
    assert!(entries(&root).is_empty());

    let (user, user_fs) = remote();
    jm.request_delete_items_to_virtual_trash(
        TransferSource::all_from(vec![PathBuf::from("/r/a.txt")], Vec::new(), &user_fs),
        None,
        jm.virtual_trash(),
    );
    crate::tests::wait::until(|| !deletes(&user).is_empty(), "later-stage deletion");
    assert!(
        opened(&user),
        "the user's deletion sets aside (positive control)"
    );
    assert_eq!(entries(&root).len(), 1);
}

/// An item that chose "Keep both" on a conflict and landed under another name is recorded in the
/// results with the **path it landed at** (if the existing item at the original path were
/// recorded as "restored", Redo would go and delete it). It fails if it is recorded with the
/// original path.
#[test]
fn restore_kept_both_reports_the_actual_landing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let trashed = trash_one(&root);
    let dest = Arc::new(MockFileSystem::new(vec!["/r/a.txt"]));
    let (_res, info) = run_choosing(
        restore_job(trashed.clone(), dest, Vec::new()),
        OverwriteChoice::KeepBoth,
    );
    let items = info.unwrap().items;
    assert_eq!(items.len(), 1, "restored under another name");
    assert_ne!(
        items[0].0,
        PathBuf::from("/r/a.txt"),
        "not recorded with the original path"
    );
    assert_eq!(
        items[0].1, trashed[0].1,
        "can be matched by the set-aside destination"
    );
    assert!(
        !trashed[0].1.exists(),
        "the set-aside destination of what was restored is deleted"
    );
}

/// The set-aside destination of a **folder** whose deletion at the source stopped midway is kept
/// (it is the only copy of the children that disappeared). The container is not deleted, and it
/// is treated as a real change. It fails if the copy is deleted, the container is deleted, or it
/// is not made a real change.
#[test]
fn delete_job_keeps_the_trash_copy_of_a_partially_deleted_folder() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let (mock, fs) = remote();
    mock.set_error(PathBuf::from("/r/d"), "permission denied".into());

    let (res, info) = run(delete_job(&fs, &["/r/d"], false, Some(policy(&root, 1024))));
    assert!(res.is_err(), "the failure to delete the source is reported");
    let info = info.unwrap();
    assert!(
        info.virtual_trashed.is_empty(),
        "not recorded in the undo record"
    );
    assert!(
        info.changed_any,
        "treated as a real change because items below may have disappeared"
    );
    let es = entries(&root);
    assert_eq!(es.len(), 1, "the container is kept");
    assert_eq!(
        std::fs::read(es[0].join("0").join("d").join("b.txt")).unwrap(),
        b"bb",
        "the copy of the folder is kept"
    );
}

/// Each item of the manifest carries the canonical location (canonical URL) the FS returned. It
/// fails if it is not written or is written with a different spelling. When the FS returns no
/// location (the default), `location` is not written.
#[test]
fn manifest_records_item_location() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let (mock, fs) = remote();
    mock.set_item_location_base(Some(VirtualPath::Sftp {
        host: "h".into(),
        port: 22,
        user: "alice".into(),
        path: "/".into(),
    }));

    let (res, _) = run(delete_job(
        &fs,
        &["/r/a.txt", "/r/d"],
        false,
        Some(policy(&root, 1024)),
    ));
    res.expect("setting aside succeeds");
    let es = entries(&root);
    let manifest =
        Manifest::from_toml(&std::fs::read_to_string(es[0].join(MANIFEST_FILE)).unwrap()).unwrap();
    let locations: Vec<Option<&str>> = manifest
        .items
        .iter()
        .map(|i| i.location.as_deref())
        .collect();
    assert_eq!(
        locations,
        vec![
            Some("sftp://alice@h:22/r/a.txt"),
            Some("sftp://alice@h:22/r/d")
        ]
    );
    assert!(manifest.items.iter().all(|i| !i.partial));
}

/// Only the folder whose deletion at the source stopped midway gets `partial = true` in the
/// manifest. It fails if it is not rewritten, set on every item, or set on a different item.
#[test]
fn partial_folder_is_marked_in_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let (mock, fs) = remote();
    mock.set_error(PathBuf::from("/r/d"), "permission denied".into());

    let (res, _) = run(delete_job(
        &fs,
        &["/r/a.txt", "/r/d"],
        false,
        Some(policy(&root, 1024)),
    ));
    assert!(res.is_err(), "the failure to delete the source is reported");
    let es = entries(&root);
    assert_eq!(es.len(), 1, "the container is kept");
    let manifest =
        Manifest::from_toml(&std::fs::read_to_string(es[0].join(MANIFEST_FILE)).unwrap()).unwrap();
    let flags: Vec<(&str, bool)> = manifest
        .items
        .iter()
        .map(|i| (i.original.as_str(), i.partial))
        .collect();
    assert_eq!(flags, vec![("/r/a.txt", false), ("/r/d", true)]);
}

// ---- The list (catalog) and the cleanup job (#2714) ----

use super::super::virtual_trash_jobs::DiscardVirtualTrashJob;
use crate::application::virtual_trash_catalog::list_entries;
use crate::domain::virtual_trash::ManifestItem;

const OLD_ENTRY: &str = "20260101-000000-00000001";
const NEW_ENTRY: &str = "20260201-000000-00000002";

fn manifest_item(group: u32, original: &str, name: &str, location: Option<&str>) -> ManifestItem {
    ManifestItem {
        group,
        original: original.to_string(),
        name: name.to_string(),
        location: location.map(str::to_string),
        partial: false,
    }
}

/// Creates `<root>\<entry>` and places the manifest and the `present` entries of `(group, name,
/// contents or None = folder)`.
fn make_entry(
    root: &Path,
    entry: &str,
    items: Vec<ManifestItem>,
    present: &[(u32, &str, Option<&[u8]>)],
) -> PathBuf {
    let dir = root.join(entry);
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = Manifest {
        deleted_at: "2026-01-01T00:00:00Z".into(),
        source: String::new(),
        items,
    };
    std::fs::write(dir.join(MANIFEST_FILE), manifest.to_toml().unwrap()).unwrap();
    for (group, name, data) in present {
        let p = dir.join(group.to_string()).join(name);
        match data {
            Some(d) => {
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(&p, d).unwrap();
            }
            None => std::fs::create_dir_all(&p).unwrap(),
        }
    }
    dir
}

fn local() -> Arc<dyn FileSystem> {
    Arc::new(LocalFileSystem::new())
}

fn discard_job(root: &Path, targets: Vec<PathBuf>) -> DiscardVirtualTrashJob {
    DiscardVirtualTrashJob {
        root: root.to_path_buf(),
        local_fs: local(),
        targets,
        hwnd: None,
    }
}

/// The user's folders do not appear, items with no entity do not appear, and the order is newest
/// first.
#[test]
fn list_skips_foreign_names_and_missing_items() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    std::fs::create_dir_all(root.join("my-notes")).unwrap();
    make_entry(
        &root,
        OLD_ENTRY,
        vec![manifest_item(0, "C:\\x\\a.txt", "a.txt", None)],
        &[(0, "a.txt", Some(b"a"))],
    );
    make_entry(
        &root,
        NEW_ENTRY,
        vec![
            manifest_item(0, "C:\\x\\b.txt", "b.txt", None),
            manifest_item(0, "C:\\x\\gone.txt", "gone.txt", None),
        ],
        &[(0, "b.txt", Some(b"b"))],
    );
    let fs = local();
    let es = list_entries(fs.as_ref(), &root);
    let names: Vec<_> = es
        .iter()
        .map(|e| e.dir.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        vec![NEW_ENTRY, OLD_ENTRY],
        "newest first; my-notes does not appear"
    );
    let items: Vec<_> = es[0].items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(items, vec!["b.txt"], "items with no entity do not appear");
    assert!(es[0].deleted_at.is_some());
    assert!(list_entries(fs.as_ref(), &dir.path().join("nothing")).is_empty());
}

/// A folder whose name has the shape of a set-aside unit but a date before 1601 is the user's: it
/// is neither listed nor cleaned up, and the real units beside it still are (#3448). Reading its
/// date used to panic in both.
#[test]
fn a_folder_dated_before_1601_is_not_listed_nor_purged() {
    const ANCIENT: &str = "15000101-000000-abcdef01";
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let item = || vec![manifest_item(0, "C:\\x\\a.txt", "a.txt", None)];
    let present: &[(u32, &str, Option<&[u8]>)] = &[(0, "a.txt", Some(b"a"))];
    let ancient = make_entry(&root, ANCIENT, item(), present);
    let expired = make_entry(&root, "20000101-000000-00000000", item(), present);

    let listed: Vec<_> = list_entries(local().as_ref(), &root)
        .into_iter()
        .map(|e| e.dir)
        .collect();
    assert_eq!(listed, vec![expired.clone()]);

    let (_mock, fs) = remote();
    let (res, _) = run(delete_job(
        &fs,
        &["/r/a.txt"],
        false,
        Some(policy(&root, 1024)),
    ));
    res.expect("setting aside succeeds");
    assert!(!expired.exists(), "the cleanup did run");
    assert!(
        ancient.join("0").join("a.txt").exists(),
        "the folder is left alone"
    );
}

/// A container whose manifest is broken or missing is not discarded but returned as unreadable.
#[test]
fn unreadable_manifest_is_listed_not_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let broken = root.join(OLD_ENTRY);
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(broken.join(MANIFEST_FILE), "これは toml ではない = = =").unwrap();
    std::fs::create_dir_all(root.join(NEW_ENTRY)).unwrap();
    let fs = local();
    let es = list_entries(fs.as_ref(), &root);
    assert_eq!(es.len(), 2);
    assert!(es.iter().all(|e| e.unreadable && e.items.is_empty()));
}

/// The restore destination, partial and is_dir are carried on the item.
#[test]
fn list_resolves_targets_and_flags() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let mut part = manifest_item(0, "/r/d", "d", Some("sftp://h/r/d"));
    part.partial = true;
    make_entry(
        &root,
        NEW_ENTRY,
        vec![
            manifest_item(0, "/r/a.txt", "a.txt", Some("sftp://h/r/a.txt")),
            manifest_item(1, "/home/a", "old.txt", None),
            part,
        ],
        &[
            (0, "a.txt", Some(b"a")),
            (1, "old.txt", Some(b"o")),
            (0, "d", None),
        ],
    );
    let fs = local();
    let es = list_entries(fs.as_ref(), &root);
    let by = |n: &str| es[0].items.iter().find(|i| i.name == n).unwrap();
    assert!(by("a.txt").target.is_some());
    assert!(!by("a.txt").partial);
    assert!(
        by("old.txt").target.is_none(),
        "the old-format /home/a cannot be restored"
    );
    assert!(by("d").partial && by("d").target.is_some());
}

/// A unit whose manifest `name` is not a single real name (escapes with `..`, or an absolute
/// path) is treated as an unreadable unit without listing any item. If the path were built by
/// trusting the name, "Restore" would carry something outside the set-aside unit and permanently
/// delete it, and "Delete" would delete something outside (self-review medium).
#[test]
fn manifest_with_escaping_names_is_unreadable() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    // Something that really exists outside the set-aside unit (a place `join` could point at).
    let outside = dir.path().join("Documents");
    std::fs::create_dir_all(&outside).unwrap();
    for (entry, name) in [
        (OLD_ENTRY, r"..\..\Documents".to_string()),
        (NEW_ENTRY, outside.to_string_lossy().into_owned()),
    ] {
        make_entry(
            &root,
            entry,
            vec![manifest_item(0, r"C:\x\a.txt", &name, None)],
            &[],
        );
    }
    let fs = local();
    let es = list_entries(fs.as_ref(), &root);
    assert_eq!(es.len(), 2);
    assert!(
        es.iter().all(|e| e.unreadable && e.items.is_empty()),
        "{es:?}"
    );
}

/// Pointing at all items of a container deletes the container as well.
#[test]
fn discard_removes_items_and_emptied_entries() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let entry = make_entry(
        &root,
        NEW_ENTRY,
        vec![
            manifest_item(0, "C:\\x\\a.txt", "a.txt", None),
            manifest_item(0, "C:\\x\\b.txt", "b.txt", None),
        ],
        &[(0, "a.txt", Some(b"a")), (0, "b.txt", Some(b"b"))],
    );
    let (res, info) = run(discard_job(
        &root,
        vec![entry.join("0").join("a.txt"), entry.join("0").join("b.txt")],
    ));
    res.expect("the cleanup succeeds");
    assert!(!entry.exists(), "a container that became empty is deleted");
    assert!(root.exists());
    assert!(info.expect("writes results").changed_any);
}

/// Pointing at only some leaves the container and the rest.
#[test]
fn discard_keeps_entry_with_remaining_items() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let entry = make_entry(
        &root,
        NEW_ENTRY,
        vec![
            manifest_item(0, "C:\\x\\a.txt", "a.txt", None),
            manifest_item(0, "C:\\x\\b.txt", "b.txt", None),
        ],
        &[(0, "a.txt", Some(b"a")), (0, "b.txt", Some(b"b"))],
    );
    let (res, _) = run(discard_job(&root, vec![entry.join("0").join("a.txt")]));
    res.unwrap();
    assert!(!entry.join("0").join("a.txt").exists());
    assert!(entry.join("0").join("b.txt").exists(), "the rest remains");
    assert!(entry.join(MANIFEST_FILE).exists(), "the container remains");
}

/// Mixing in something outside root, or root itself, fails without deleting anything (the target
/// inside root is not deleted either).
#[test]
fn discard_refuses_paths_outside_root() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let entry = make_entry(
        &root,
        NEW_ENTRY,
        vec![manifest_item(0, "C:\\x\\a.txt", "a.txt", None)],
        &[(0, "a.txt", Some(b"a"))],
    );
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, b"x").unwrap();
    let inside = entry.join("0").join("a.txt");

    let (res, _) = run(discard_job(&root, vec![inside.clone(), outside.clone()]));
    assert!(matches!(res, Err(AppError::InvalidPath(_))));
    let (res, _) = run(discard_job(&root, vec![inside.clone(), root.clone()]));
    assert!(matches!(res, Err(AppError::InvalidPath(_))));
    let (res, _) = run(discard_job(
        &root,
        vec![inside.clone(), dir.path().to_path_buf()],
    ));
    assert!(
        matches!(res, Err(AppError::InvalidPath(_))),
        "an ancestor is rejected too"
    );
    // A form that passes the prefix match but escapes root with `..` (self-review medium).
    let escaping = entry
        .join("0")
        .join("..")
        .join("..")
        .join("..")
        .join("outside.txt");
    let (res, _) = run(discard_job(&root, vec![inside.clone(), escaping]));
    assert!(
        matches!(res, Err(AppError::InvalidPath(_))),
        "`..` is rejected too"
    );
    // Something not shaped like a set-aside unit directly under root (something the user placed).
    let notes = root.join("my-notes");
    std::fs::create_dir_all(&notes).unwrap();
    let (res, _) = run(discard_job(&root, vec![inside.clone(), notes.clone()]));
    assert!(
        matches!(res, Err(AppError::InvalidPath(_))),
        "the user's items are rejected too"
    );
    assert!(
        inside.exists(),
        "the target inside root is not deleted either"
    );
    assert!(outside.exists());
    assert!(notes.exists());
}

/// Pointing at the container folder itself deletes it ("Empty all").
#[test]
fn discard_accepts_entry_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let e1 = make_entry(
        &root,
        OLD_ENTRY,
        vec![manifest_item(0, "C:\\x\\a.txt", "a.txt", None)],
        &[(0, "a.txt", Some(b"a"))],
    );
    let e2 = make_entry(&root, NEW_ENTRY, vec![], &[]);
    let (res, _) = run(discard_job(&root, vec![e1.clone(), e2.clone()]));
    res.unwrap();
    assert!(!e1.exists() && !e2.exists());
}

// ─── Restoring from the server-side trash (#2712) ───────────────────────────────

/// The Undo of a Delete on an FS that has no shell and declares `supports_trash_restore`
/// (equivalent to Google Drive) calls `restore_trashed` once with `paths` and `names` as they
/// are. If the job stayed shell-only it would fail as "unsupported", and if `names` were
/// discarded the record would not match and it would fail.
#[test]
fn restore_items_job_uses_trash_restore_without_shell() {
    let mock = Arc::new(MockFileSystem::new(vec![]));
    mock.set_trash_restore_support(true);
    assert!(mock.as_shell_actionable().is_none());
    let paths = vec![PathBuf::from("gdrive://A"), PathBuf::from("gdrive://B")];
    let names = vec!["a.txt".to_string(), "b.txt".to_string()];
    let (res, info) = run(RestoreItemsJob {
        paths: paths.clone(),
        origins: paths.clone(),
        names: Some(names.clone()),
        fs: mock.clone(),
        hwnd: None,
    });
    res.expect("trash restore should succeed");
    // Passed in the reverse order of the deletion (#2713). The display names must be reordered
    // the same way.
    let rev_paths: Vec<PathBuf> = paths.iter().rev().cloned().collect();
    let rev_names: Vec<String> = names.iter().rev().cloned().collect();
    let info = info.expect("records results");
    assert_eq!(
        info.items,
        rev_paths
            .iter()
            .map(|p| (p.clone(), p.clone()))
            .collect::<Vec<_>>()
    );
    assert!(info.trash_gone.is_empty());
    assert!(info.changed_any);
    let calls: Vec<_> = mock
        .get_calls()
        .into_iter()
        .filter(|c| matches!(c, CallLog::RestoreTrashed(..)))
        .collect();
    assert_eq!(calls.len(), 1, "restore_trashed is called once");
    assert!(matches!(
        &calls[0],
        CallLog::RestoreTrashed(p, n) if p == &rev_paths && n.as_ref() == Some(&rev_names)
    ));
}

/// On an FS with neither a shell nor `supports_trash_restore`, an unsupported error is returned
/// and nothing is called.
#[test]
fn restore_items_job_rejects_fs_without_any_restore() {
    let mock = Arc::new(MockFileSystem::new(vec![]));
    let (res, _info) = run(RestoreItemsJob {
        paths: vec![PathBuf::from("/r/a.txt")],
        origins: vec![],
        names: None,
        fs: mock.clone(),
        hwnd: None,
    });
    assert!(res.is_err());
    assert!(
        !mock
            .get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::RestoreTrashed(..)))
    );
}

/// An item that is not in the trash either is recorded in `trash_gone`, and only the items that
/// could be restored are recorded in `items`. The job returns with an error (for the toast). It
/// fails if the results are not recorded or `gone` is mixed into `items`.
#[test]
fn restore_items_job_reports_gone_items() {
    let mock = Arc::new(MockFileSystem::new(vec![]));
    mock.set_trash_restore_support(true);
    mock.set_trash_restore_gone(vec![PathBuf::from("gdrive://B")]);
    let (res, info) = run(RestoreItemsJob {
        paths: vec![PathBuf::from("gdrive://A"), PathBuf::from("gdrive://B")],
        origins: vec![],
        names: None,
        fs: mock.clone(),
        hwnd: None,
    });
    assert!(matches!(res, Err(AppError::PathNotFound(_))));
    let info = info.expect("records results even on failure");
    assert_eq!(
        info.items,
        vec![(PathBuf::from("gdrive://A"), PathBuf::from("gdrive://A"))]
    );
    assert_eq!(info.trash_gone, vec![PathBuf::from("gdrive://B")]);
}

/// `origins` is passed as `TrashedItem::src` of `restore_trashed`, and `paths` as `trash` (the
/// key) (#2713). It fails if they are swapped or `origins` is discarded. For a record whose
/// lengths do not match, the key is put into `src`.
#[test]
fn restore_job_passes_origins_to_restore_trashed() {
    use crate::domain::file_system::TrashedItem;
    let mock = Arc::new(MockFileSystem::new(vec![]));
    mock.set_trash_restore_support(true);
    let (res, info) = run(RestoreItemsJob {
        paths: vec![PathBuf::from("key://1"), PathBuf::from("key://2")],
        origins: vec![PathBuf::from("/orig/a.txt"), PathBuf::from("/orig/b.txt")],
        names: None,
        fs: mock.clone(),
        hwnd: None,
    });
    res.expect("trash restore should succeed");
    let batches = mock.restored_items.lock().unwrap().clone();
    // Passed in the reverse order of the deletion (#2713; when a parent and a child are in the same
    // deletion, restoring the parent first is required, otherwise the child hits 404 and falls
    // into "can no longer be restored"). Fails when: an implementation passes them in the
    // recorded order.
    assert_eq!(
        batches,
        vec![vec![
            TrashedItem {
                src: PathBuf::from("/orig/b.txt"),
                trash: PathBuf::from("key://2"),
            },
            TrashedItem {
                src: PathBuf::from("/orig/a.txt"),
                trash: PathBuf::from("key://1"),
            },
        ]]
    );
    // History matching is done by key, so the results are keyed as well.
    let info = info.expect("records results");
    assert_eq!(
        info.items,
        vec![
            (PathBuf::from("key://2"), PathBuf::from("key://2")),
            (PathBuf::from("key://1"), PathBuf::from("key://1")),
        ]
    );

    // An origins whose length does not match is ignored, and the key is put into `src`.
    let mock = Arc::new(MockFileSystem::new(vec![]));
    mock.set_trash_restore_support(true);
    let (res, _info) = run(RestoreItemsJob {
        paths: vec![PathBuf::from("key://1")],
        origins: vec![],
        names: None,
        fs: mock.clone(),
        hwnd: None,
    });
    res.expect("trash restore should succeed");
    let batches = mock.restored_items.lock().unwrap().clone();
    assert_eq!(batches[0][0].src, PathBuf::from("key://1"));
}

// ---- Names that collide in the local folder, and the copy-aside (#3088) ----

use super::super::virtual_trash_jobs::{copy_into_virtual, trash_into_virtual, unfinished_names};
use crate::application::job_manager::TransferReport;
use crate::domain::file_system::{UnfinishedItem, UnfinishedKind};

/// A mock holding `/r/a.txt` ("lower") and `/r/A.txt` ("UPPER"): names that differ only by case,
/// as on a case-sensitive file system.
fn case_pair() -> (Arc<MockFileSystem>, Arc<dyn FileSystem>) {
    let mock = MockFileSystem::new(vec![]);
    mock.set_virtual_trash_support(true);
    mock.set_read_data(PathBuf::from("/r/a.txt"), b"lower".to_vec());
    mock.set_read_data(PathBuf::from("/r/A.txt"), b"UPPER".to_vec());
    let mock = Arc::new(mock);
    let fs: Arc<dyn FileSystem> = mock.clone();
    (mock, fs)
}

/// Asserts that each manifest item's `<group>\<name>` exists in `entry` with its own bytes, and
/// that the two items sit in different groups.
fn assert_case_pair_stored_apart(entry: &Path) {
    let manifest =
        Manifest::from_toml(&std::fs::read_to_string(entry.join(MANIFEST_FILE)).unwrap()).unwrap();
    assert_eq!(manifest.items.len(), 2);
    assert_ne!(
        manifest.items[0].group, manifest.items[1].group,
        "names that collide locally must not share a group"
    );
    for item in &manifest.items {
        let stored = entry.join(item.group.to_string()).join(&item.name);
        let expected: &[u8] = if item.name == "a.txt" {
            b"lower"
        } else {
            b"UPPER"
        };
        assert_eq!(
            std::fs::read(&stored).unwrap_or_default(),
            expected,
            "{} must be stored with its own bytes",
            stored.display()
        );
    }
}

/// Runs `f` with a fresh job context (COM initialized, nothing cancelled).
fn with_ctx<T>(f: impl FnOnce(&JobContext) -> T) -> T {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    f(&ctx)
}

/// Two items of one parent whose names differ only by case are stored in different groups of the
/// unit, by both the copy variant and the move variant, so neither overwrites the other in the
/// local folder. Fails when they share a group (one copy is lost while both sources count as
/// carried), when a stored file has the other item's bytes, or when a manifest item's
/// `<group>\<name>` does not exist.
#[test]
fn set_aside_unit_separates_names_that_collide_locally() {
    let paths = [PathBuf::from("/r/a.txt"), PathBuf::from("/r/A.txt")];
    let names = ["a.txt".to_string(), "A.txt".to_string()];

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let (_mock, fs) = case_pair();
    let unit =
        with_ctx(|ctx| copy_into_virtual(ctx, &policy(&root, 1024), &fs, &paths, &names, None))
            .expect("the copy succeeds")
            .expect("a unit is made");
    assert_case_pair_stored_apart(&unit);

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let (_mock, fs) = case_pair();
    let (outcome, res) =
        with_ctx(|ctx| trash_into_virtual(ctx, &policy(&root, 1024), &fs, &paths, &names, None));
    res.expect("the move succeeds");
    assert_eq!(outcome.trashed.len(), 2);
    assert_case_pair_stored_apart(&entries(&root)[0]);
}

/// A row left unfinished by the copy (what a failed verification produces) is read as a problem
/// by the copy-aside, and an empty report is not. Fails when `unfinished_names` ignores the rows,
/// which would let a broken copy count as success before the original is overwritten.
#[test]
fn copy_into_virtual_fails_on_a_verification_problem() {
    let report = TransferReport {
        unfinished: vec![UnfinishedItem::from_path(
            PathBuf::from("/r/a.txt"),
            UnfinishedKind::Unknown,
        )],
        ..Default::default()
    };
    assert_eq!(unfinished_names(&report), vec!["a.txt".to_string()]);
    assert!(unfinished_names(&TransferReport::default()).is_empty());
}
