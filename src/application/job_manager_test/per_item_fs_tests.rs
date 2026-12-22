//! Verification of the per-item FS conversion (Issue #457).
//!
//! `CopyJob` / `MoveJob` receive `items: Vec<(PathBuf, Arc<dyn FileSystem>)>`, group them by the
//! instance identity of the source FS, and route them to "native batch" / "streaming one by one".
//! A single `ConflictResolver` is shared per job, and the per-item outcomes (`ItemOutcome`) are
//! recorded.

use super::super::{
    CopyJob, DeleteJob, FileJob, ItemOutcome, ItemOutcomeKind, JobContext, MoveJob,
    TransferUndoInfo, cross_fs_copy_items,
};
use crate::domain::error::AppError;
use crate::domain::file_system::{
    FileItem, FileSystem, FileType, NativeCopyOutcome, ProgressInfo, TransferDest, TransferSource,
    TrashedItem, WritableFileSystem,
};
use crate::domain::job_ui::{ConflictResolver, JobUiDelegate, OverwriteChoice};
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, MockFileSystem};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// A test delegate that counts the number of calls and returns a fixed choice.
struct CountingDelegate {
    choice: OverwriteChoice,
    calls: AtomicUsize,
}

impl CountingDelegate {
    fn new(choice: OverwriteChoice) -> Self {
        Self {
            choice,
            calls: AtomicUsize::new(0),
        }
    }
    fn count(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }
}

impl JobUiDelegate for CountingDelegate {
    fn ask_overwrite(
        &self,
        _conflict: &crate::domain::job_ui::ConflictInfo,
        _multiple: bool,
    ) -> OverwriteChoice {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.choice
    }
}

/// Converts a sequence of `(path, display name, source FS)` tuples into a sequence of transfer
/// items (for readability of the tests).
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

/// Runs one job (progress is a no-op, no cancellation).
fn run_job(job: impl FileJob, ui: &dyn JobUiDelegate) -> Result<(), AppError> {
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx)
}

/// Runs a job and returns both the result and the captured `transfer_undo` (for verifying the
/// partial failure of #544).
fn run_job_capture(
    job: impl FileJob,
    ui: &dyn JobUiDelegate,
) -> (Result<(), AppError>, Option<TransferUndoInfo>) {
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let res = job.execute(&ctx);
    let undo = ctx.transfer_undo.borrow_mut().take();
    (res, undo)
}

/// An FS whose native transfer **partially succeeds and then fails** (#1720 / review P1 of
/// PR#1729).
///
/// The real one (`LocalFileSystem`) returns `Err` when something is missed, while bringing back
/// the `TransferDest` that was already transferred. Only that shape is imitated here —
/// `copy_items` / `move_items` (the side that discards the results) not being called is itself
/// what is verified, so **they panic if called, to pin the route**.
struct PartialFailureFs {
    inner: MockFileSystem,
    /// The one item that could be transferred (`copy_items_partial` returns it as the results).
    transferred: TransferDest,
}

impl FileSystem for PartialFailureFs {
    fn list_directory(
        &self,
        path: &std::path::Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.inner.list_directory(path, sink, cancel)
    }
    fn exists(&self, path: &std::path::Path) -> bool {
        self.inner.exists(path)
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.inner.list_drives()
    }
    fn get_item(&self, path: &std::path::Path) -> Result<FileItem, AppError> {
        self.inner.get_item(path)
    }
    fn open_read(&self, path: &std::path::Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.inner.open_read(path)
    }
    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }
}

impl WritableFileSystem for PartialFailureFs {
    fn create_dir_impl(
        &self,
        parent_path: &std::path::Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.inner.create_dir(parent_path, name, owner)
    }
    fn create_file(
        &self,
        parent_path: &std::path::Path,
        base_name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.inner.create_file(parent_path, base_name, owner)
    }
    fn rename(
        &self,
        target: &std::path::Path,
        new_name: &str,
        owner: Option<isize>,
    ) -> Result<(), AppError> {
        self.inner.rename(target, new_name, owner)
    }
    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        self.inner
            .delete_items(paths, names, owner, progress, cancel)
    }
    fn copy_items(
        &self,
        _srcs: &[PathBuf],
        _names: Option<&[String]>,
        _dest_names: Option<&[Option<String>]>,
        _dest: &std::path::Path,
        _owner: Option<isize>,
        _conflict: &mut ConflictResolver,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        panic!(
            "the job layer must call copy_items_partial, not copy_items which discards the results (#1720)"
        );
    }
    fn move_items(
        &self,
        _srcs: &[PathBuf],
        _names: Option<&[String]>,
        _dest_names: Option<&[Option<String>]>,
        _dest: &std::path::Path,
        _owner: Option<isize>,
        _conflict: &mut ConflictResolver,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        panic!(
            "the job layer must call move_items_partial, not move_items which discards the results (#1720)"
        );
    }
    fn copy_items_partial(
        &self,
        _srcs: &[PathBuf],
        _names: Option<&[String]>,
        _dest_names: Option<&[Option<String>]>,
        _dest: &std::path::Path,
        _owner: Option<isize>,
        _conflict: &mut ConflictResolver,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&AtomicBool>,
        _collect_verify_pairs: bool,
    ) -> (NativeCopyOutcome, Result<(), AppError>) {
        (
            NativeCopyOutcome::from_dests(vec![self.transferred.clone()]),
            Err(AppError::ItemsNotTransferred("dot.".into())),
        )
    }
    fn move_items_partial(
        &self,
        _srcs: &[PathBuf],
        _names: Option<&[String]>,
        _dest_names: Option<&[Option<String>]>,
        _dest: &std::path::Path,
        _owner: Option<isize>,
        _conflict: &mut ConflictResolver,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&AtomicBool>,
    ) -> (NativeCopyOutcome, Result<(), AppError>) {
        (
            NativeCopyOutcome::from_dests(vec![self.transferred.clone()]),
            Err(AppError::ItemsNotTransferred("dot.".into())),
        )
    }
    fn duplicate_item(
        &self,
        src: &std::path::Path,
        dest_dir: &std::path::Path,
        new_name: &str,
        owner: Option<isize>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        self.inner
            .duplicate_item(src, dest_dir, new_name, owner, cancellation_token)
    }
    fn update_timestamps(
        &self,
        path: &std::path::Path,
        created: Option<std::time::SystemTime>,
        modified: Option<std::time::SystemTime>,
        accessed: Option<std::time::SystemTime>,
        owner: Option<isize>,
    ) -> Result<(), AppError> {
        self.inner
            .update_timestamps(path, created, modified, accessed, owner)
    }
    fn set_attributes(&self, path: &std::path::Path, attributes: u32) -> Result<(), AppError> {
        self.inner.set_attributes(path, attributes)
    }
    fn open_write(
        &self,
        path: &std::path::Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        self.inner
            .open_write(path, size_hint, progress_callback, cancellation_token)
    }
}

/// For a transfer that partially succeeded, the results are carried in `TransferUndoInfo`
/// **even if the job fails** (#1720 / review P1 of PR#1729).
///
/// If this is dropped, `undo_info.items` becomes empty, and the failure route of
/// `UndoState::apply_completion` judges "no actual change" and records nothing — the immediately
/// following `Z` cancels **the unrelated previous operation**.
#[test]
fn a_partially_failed_native_transfer_still_records_what_moved() {
    let src = PathBuf::from("C:\\src\\normal.txt");
    let dest_dir = PathBuf::from("C:\\dest");
    let transferred = TransferDest {
        src: src.clone(),
        dest: dest_dir.join("normal.txt"),
        overwrote: false,
    };
    let fs: Arc<dyn FileSystem> = Arc::new(PartialFailureFs {
        inner: MockFileSystem::new(vec![]),
        transferred: transferred.clone(),
    });

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    for is_move in [false, true] {
        let items = srcs(vec![(src.clone(), String::new(), fs.clone())]);
        let (res, undo) = if is_move {
            run_job_capture(
                MoveJob {
                    probe_sources: Vec::new(),
                    verify: false,
                    acl: Default::default(),
                    preserve_dir_timestamps: false,
                    unattended: None,
                    timestamp_tolerance: Default::default(),
                    items,
                    dest: dest_dir.clone(),
                    dest_fs: fs.clone(),
                    hwnd: None,
                },
                &ui,
            )
        } else {
            run_job_capture(
                CopyJob {
                    probe_sources: Vec::new(),
                    acl: Default::default(),
                    preserve_dir_timestamps: false,
                    unattended: None,
                    timestamp_tolerance: Default::default(),
                    items,
                    dest: dest_dir.clone(),
                    dest_fs: fs.clone(),
                    hwnd: None,
                    verify: false,
                },
                &ui,
            )
        };

        assert!(
            matches!(res, Err(AppError::ItemsNotTransferred(_))),
            "missed items must propagate as a job failure (is_move={is_move}): {res:?}"
        );
        let undo = undo.expect("TransferUndoInfo must be written out even on failure");
        assert_eq!(
            undo.items,
            vec![(transferred.src.clone(), transferred.dest.clone())],
            "the part that could be transferred must go onto the history (is_move={is_move})"
        );
        assert!(
            !undo.overwrote,
            "results without an overwrite stay reversible (is_move={is_move})"
        );
    }
}

fn delete_call_paths(calls: &[CallLog]) -> Vec<Vec<PathBuf>> {
    calls
        .iter()
        .filter_map(|c| match c {
            CallLog::DeleteItems(p) => Some(p.clone()),
            _ => None,
        })
        .collect()
}

// -------------------------------------------------------------------------
// Grouping and routing: "native" and "streaming" are used together within the same job
// -------------------------------------------------------------------------
#[test]
fn copy_job_groups_by_src_fs_and_dispatches() {
    // fs_a is the same instance as the destination (→ native copy_items).
    // fs_b is a different instance (→ streaming: open_read on fs_b, open_write on the destination
    // fs_a).
    let fs_a_inner = MockFileSystem::new(vec![]);
    let fs_a_calls = fs_a_inner.calls.clone();
    let fs_a: Arc<dyn FileSystem> = Arc::new(fs_a_inner);

    let fs_b_inner = MockFileSystem::new(vec![]);
    let p_native = PathBuf::from("C:\\a\\native.txt");
    let p_stream = PathBuf::from("C:\\b\\stream.txt");
    fs_b_inner.set_read_data(p_stream.clone(), b"streamed".to_vec());
    let fs_b_calls = fs_b_inner.calls.clone();
    let fs_b: Arc<dyn FileSystem> = Arc::new(fs_b_inner);

    let items = srcs(vec![
        (p_native.clone(), String::new(), fs_a.clone()),
        (p_stream.clone(), String::new(), fs_b.clone()),
    ]);
    let job = CopyJob {
        probe_sources: Vec::new(),
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items,
        dest: PathBuf::from("C:\\dest"),
        dest_fs: fs_a.clone(),
        hwnd: None,
        verify: false,
    };

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let res = run_job(job, &ui);
    assert!(res.is_ok(), "copy job failed: {:?}", res);

    let a = fs_a_calls.lock().unwrap();
    assert!(
        a.iter()
            .any(|c| matches!(c, CallLog::CopyItems(srcs, _) if srcs == &vec![p_native.clone()])),
        "the native group should call copy_items([native]): {:?}",
        *a
    );
    assert!(
        a.iter().any(|c| matches!(c, CallLog::OpenWrite(..))),
        "the streaming group should open_write on the destination FS: {:?}",
        *a
    );

    let b = fs_b_calls.lock().unwrap();
    assert!(
        b.iter()
            .any(|c| matches!(c, CallLog::OpenRead(p) if p == &p_stream)),
        "the streaming group should open_read on the source FS: {:?}",
        *b
    );
    assert!(
        !b.iter().any(|c| matches!(c, CallLog::CopyItems(_, _))),
        "native copy_items should not be called on the different instance fs_b: {:?}",
        *b
    );
}

// -------------------------------------------------------------------------
// Shared ConflictResolver: "overwrite all" is consistent across multiple groups and multiple FSs
// -------------------------------------------------------------------------
#[test]
fn overwrite_all_is_shared_across_streaming_groups() {
    // Both files already exist at the destination → both conflict.
    let dest_inner = MockFileSystem::new(vec!["C:\\dest\\one.txt", "C:\\dest\\two.txt"]);
    let dest_calls = dest_inner.calls.clone();
    let dest_fs: Arc<dyn FileSystem> = Arc::new(dest_inner);

    // p1 and p2 are on separate source FS instances → they become two streaming groups.
    let src_b = MockFileSystem::new(vec![]);
    let p1 = PathBuf::from("C:\\b\\one.txt");
    src_b.set_read_data(p1.clone(), b"one".to_vec());
    let fs_b: Arc<dyn FileSystem> = Arc::new(src_b);

    let src_c = MockFileSystem::new(vec![]);
    let p2 = PathBuf::from("C:\\c\\two.txt");
    src_c.set_read_data(p2.clone(), b"two".to_vec());
    let fs_c: Arc<dyn FileSystem> = Arc::new(src_c);

    let items = srcs(vec![(p1, String::new(), fs_b), (p2, String::new(), fs_c)]);
    let job = CopyJob {
        probe_sources: Vec::new(),
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items,
        dest: PathBuf::from("C:\\dest"),
        dest_fs: dest_fs.clone(),
        hwnd: None,
        verify: false,
    };

    let ui = CountingDelegate::new(OverwriteChoice::OverwriteAll);
    let res = run_job(job, &ui);
    assert!(res.is_ok(), "copy job failed: {:?}", res);

    assert_eq!(
        ui.count(),
        1,
        "OverwriteAll should ask only the first time and be shared across groups"
    );

    let d = dest_calls.lock().unwrap();
    let writes = d
        .iter()
        .filter(|c| matches!(c, CallLog::OpenWrite(..)))
        .count();
    assert_eq!(
        writes, 2,
        "both files should be overwritten (written): {:?}",
        *d
    );
}

// -------------------------------------------------------------------------
// Move partial failure: only the items whose copy succeeded are deleted
// -------------------------------------------------------------------------
#[test]
fn move_deletes_only_copied_items_on_partial_failure() {
    let dest_inner = MockFileSystem::new(vec![]);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(dest_inner);

    let src_inner = MockFileSystem::new(vec![]);
    let ok_item = PathBuf::from("C:\\src\\ok.txt");
    let bad_item = PathBuf::from("C:\\src\\bad.txt");
    // ok_item has read_data → the copy succeeds. bad_item has no read_data → open_read fails.
    src_inner.set_read_data(ok_item.clone(), b"ok".to_vec());
    let src_calls = src_inner.calls.clone();
    let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);

    let items = srcs(vec![
        (ok_item.clone(), String::new(), src_fs.clone()),
        (bad_item.clone(), String::new(), src_fs.clone()),
    ]);
    let job = MoveJob {
        probe_sources: Vec::new(),
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items,
        dest: PathBuf::from("C:\\dest"),
        dest_fs: dest_fs.clone(),
        hwnd: None,
    };

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let res = run_job(job, &ui);
    assert!(
        res.is_err(),
        "move should be Err because the copy of the bad item failed"
    );

    let deletes = delete_call_paths(&src_calls.lock().unwrap());
    assert_eq!(
        deletes,
        vec![vec![ok_item.clone()]],
        "only the ok_item whose copy succeeded should be deleted: {:?}",
        deletes
    );
    assert!(
        !deletes.iter().any(|d| d.contains(&bad_item)),
        "the bad_item whose copy failed must not be deleted: {:?}",
        deletes
    );
}

// -------------------------------------------------------------------------
// Move data-loss prevention: a source directory whose contained file was skipped is not deleted
// (items that were not copied must not be lost in a cross-FS move. Regression test for review P1)
// -------------------------------------------------------------------------
#[test]
fn move_does_not_delete_directory_when_child_is_skipped() {
    // C:\dest\dir\same.txt already exists at the destination → the contained same.txt conflicts.
    let dest_inner = MockFileSystem::new(vec!["C:\\dest\\dir\\same.txt"]);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(dest_inner);

    let src_inner = MockFileSystem::new(vec![]);
    let dir = PathBuf::from("C:\\src\\dir");
    let child = PathBuf::from("C:\\src\\dir\\same.txt");
    src_inner.mark_as_dir(dir.clone());
    src_inner.set_directory_listing(
        dir.clone(),
        vec![FileItem::new(
            "same.txt".to_string(),
            child.clone(),
            FileType::File,
            4,
            None,
            0,
        )],
    );
    src_inner.set_read_data(child.clone(), b"data".to_vec());
    let src_calls = src_inner.calls.clone();
    let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);

    let items = srcs(vec![(dir.clone(), String::new(), src_fs.clone())]);
    let job = MoveJob {
        probe_sources: Vec::new(),
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items,
        dest: PathBuf::from("C:\\dest"),
        dest_fs: dest_fs.clone(),
        hwnd: None,
    };

    // Choose Skip for the conflict of the contained file.
    let ui = FixedChoiceDelegate(OverwriteChoice::Skip);
    let res = run_job(job, &ui);
    assert!(
        res.is_ok(),
        "skip should be treated as a success: {:?}",
        res
    );

    let deletes = delete_call_paths(&src_calls.lock().unwrap());
    assert!(
        deletes.is_empty(),
        "a source directory whose contained file was skipped must not be deleted: {:?}",
        deletes
    );
}

// -------------------------------------------------------------------------
// Move data-loss prevention: a reparse point that the scan skipped is also treated as an "item
// not copied" (#1516)
// -------------------------------------------------------------------------

/// A source directory whose link was skipped is not deleted either (#1516).
///
/// The same rule as the immediately preceding
/// `move_does_not_delete_directory_when_child_is_skipped` — "if something that could not be
/// carried remains under it, the source is not deleted" — is pinned here for the case where **the
/// scan skipped a reparse point** rather than a conflict skip. If the skipped link were ignored
/// and the source deleted, the junction itself would silently vanish even though the entity it
/// points to is intact.
///
/// What is checked here is only the wiring of the deletion decision. That the local FS really
/// enumerates a junction as `FileType::Directory` + attribute bits is confirmed by
/// `cross_fs_reparse_tests`, which creates a real junction.
#[test]
fn move_does_not_delete_directory_when_a_link_is_skipped() {
    /// `FILE_ATTRIBUTE_REPARSE_POINT`. As with `FileItem::is_reparse_point`, it is matched by the
    /// constant value.
    const REPARSE: u32 = 0x0000_0400;

    let dest_inner = MockFileSystem::new(vec![]);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(dest_inner);

    let src_inner = MockFileSystem::new(vec![]);
    let dir = PathBuf::from("C:\\src\\dir");
    let link = PathBuf::from("C:\\src\\dir\\link");
    src_inner.mark_as_dir(dir.clone());
    // The link itself is also made to behave as a directory. Otherwise, the failure when the guard
    // is removed would be "`open_read` failed trying to read the link as a file", and the test
    // would turn red without hitting **what really matters** — the source directory being deleted.
    src_inner.mark_as_dir(link.clone());
    // A junction is enumerated as "directory + reparse attribute" (the same form as on the local
    // FS).
    src_inner.set_directory_listing(
        dir.clone(),
        vec![FileItem::new(
            "link".to_string(),
            link.clone(),
            FileType::Directory,
            0,
            None,
            REPARSE,
        )],
    );
    let src_calls = src_inner.calls.clone();
    let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);

    let items = srcs(vec![(dir.clone(), String::new(), src_fs.clone())]);
    let job = MoveJob {
        probe_sources: Vec::new(),
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items,
        dest: PathBuf::from("C:\\dest"),
        dest_fs: dest_fs.clone(),
        hwnd: None,
    };

    // No conflict occurs (the destination is empty). Skipping the link is a rule, not a failure,
    // so the result is Ok.
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let res = run_job(job, &ui);
    assert!(res.is_ok(), "skipping a link is not a failure: {:?}", res);

    let deletes = delete_call_paths(&src_calls.lock().unwrap());
    assert!(
        deletes.is_empty(),
        "a source directory whose link was skipped must not be deleted: {:?}",
        deletes
    );
}

// -------------------------------------------------------------------------
// Per-item outcome recording: cross_fs_copy_items returns Copied / Skipped
// -------------------------------------------------------------------------
#[test]
fn cross_fs_records_per_item_outcomes() {
    // dup.txt already exists at the destination → conflict (Skip chosen). fresh.txt has no conflict
    // → copied.
    let dest_inner = MockFileSystem::new(vec!["C:\\dest\\dup.txt"]);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(dest_inner);

    let src_inner = MockFileSystem::new(vec![]);
    let dup = PathBuf::from("C:\\src\\dup.txt");
    let fresh = PathBuf::from("C:\\src\\fresh.txt");
    src_inner.set_read_data(dup.clone(), b"dup".to_vec());
    src_inner.set_read_data(fresh.clone(), b"fresh".to_vec());
    let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);

    let ui = FixedChoiceDelegate(OverwriteChoice::Skip);
    let mut conflict = ConflictResolver::new(&ui, true);
    let (outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![dup.clone(), fresh.clone()],
        None,
        None,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &|_| {},
        None,
        &mut conflict,
        false,
        None,
        None,
    );

    assert!(result.is_ok(), "copy failed: {:?}", result);
    assert_eq!(
        outcomes,
        vec![
            ItemOutcome {
                src: dup,
                kind: ItemOutcomeKind::Skipped,
                descendants: Vec::new(),
            },
            ItemOutcome {
                src: fresh,
                kind: ItemOutcomeKind::Copied {
                    dest: PathBuf::from("C:\\dest\\fresh.txt"),
                },
                descendants: Vec::new(),
            },
        ],
        "the per-item outcomes (Skipped / Copied) should be recorded in order"
    );
}

// -------------------------------------------------------------------------
// #542 Undo foundation for a cross-FS move: on complete success, clean=true and the actual
// destination (src, dest) are output to transfer_undo, and an Undo record (Move) can be built.
// -------------------------------------------------------------------------
#[test]
fn cross_fs_move_emits_clean_transfer_undo() {
    // Make dest a different instance so the cross_fs (streaming) route is taken.
    let dest_inner = MockFileSystem::new(vec![]);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(dest_inner);

    let src_inner = MockFileSystem::new(vec![]);
    let file = PathBuf::from("C:\\src\\doc.txt");
    src_inner.set_read_data(file.clone(), b"payload".to_vec());
    let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);

    let job = MoveJob {
        probe_sources: Vec::new(),
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(vec![(file.clone(), String::new(), src_fs.clone())]),
        dest: PathBuf::from("C:\\dest"),
        dest_fs: dest_fs.clone(),
        hwnd: None,
    };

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
    let res = job.execute(&ctx);
    assert!(res.is_ok(), "cross-fs move failed: {:?}", res);

    let undo = ctx
        .transfer_undo
        .borrow()
        .clone()
        .expect("the move job should output transfer_undo");
    assert!(undo.clean, "a fully successful cross-fs move is clean=true");
    assert_eq!(
        undo.items,
        vec![(file.clone(), PathBuf::from("C:\\dest\\doc.txt"))],
        "the actual destination (src, dest) should be recorded"
    );
}

// -------------------------------------------------------------------------
// #542 Phase 2: Safety of the Undo (reverse transfer) of a cross-FS move
//
// Undo reuses the existing cross_fs MoveJob as a reverse move (a restoring transfer from the
// move destination back to the original place). The order is "restoring transfer of all items →
// delete the move destination only for the items that could be restored (Copied)", and it is
// fail-fast. Here reverse-source = the "move destination" (cloud equivalent) and reverse-dest =
// the "original place" (local equivalent) are modeled, and it is verified that the move
// destination is handled safely depending on whether the restoring transfer succeeds.
// -------------------------------------------------------------------------

/// If the restoring transfer succeeds for every item, the items are deleted from the move
/// destination (reverse-source) and return to the original place.
#[test]
fn undo_of_cross_fs_move_restores_and_removes_destination() {
    // reverse-dest = the original place (local equivalent).
    let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    // reverse-source = the move destination (cloud equivalent). It holds the data to be restored.
    let cloud_inner = MockFileSystem::new(vec![]);
    let moved = PathBuf::from("gdrive://file_a");
    cloud_inner.set_read_data(moved.clone(), b"restore me".to_vec());
    let cloud_calls = cloud_inner.calls.clone();
    let cloud_fs: Arc<dyn FileSystem> = Arc::new(cloud_inner);

    // Reverse move: items are the move destination (cloud), and the restore destination dest is
    // the original parent (local).
    let job = MoveJob {
        probe_sources: Vec::new(),
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(vec![(moved.clone(), "a.txt".to_string(), cloud_fs.clone())]),
        dest: PathBuf::from("C:\\src"),
        dest_fs: local_fs.clone(),
        hwnd: None,
    };

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let res = run_job(job, &ui);
    assert!(
        res.is_ok(),
        "Undo is ok when the restoring transfer succeeds: {:?}",
        res
    );

    // It could be restored, so it has been deleted from the move destination (cloud) (order:
    // restoring transfer succeeds → move destination deleted).
    let deletes = delete_call_paths(&cloud_calls.lock().unwrap());
    assert_eq!(
        deletes,
        vec![vec![moved.clone()]],
        "only the items that could be restored should be deleted from the move destination: {:?}",
        deletes
    );
}

/// If the restoring transfer fails, the move destination (reverse-source) is not deleted (data
/// preservation).
#[test]
fn undo_of_cross_fs_move_failure_preserves_destination() {
    let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    // The move destination (cloud) has no read_data → the restoring transfer (open_read) fails.
    let cloud_inner = MockFileSystem::new(vec![]);
    let moved = PathBuf::from("gdrive://file_a");
    let cloud_calls = cloud_inner.calls.clone();
    let cloud_fs: Arc<dyn FileSystem> = Arc::new(cloud_inner);

    let job = MoveJob {
        probe_sources: Vec::new(),
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(vec![(moved.clone(), "a.txt".to_string(), cloud_fs.clone())]),
        dest: PathBuf::from("C:\\src"),
        dest_fs: local_fs.clone(),
        hwnd: None,
    };

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let res = run_job(job, &ui);
    assert!(
        res.is_err(),
        "Undo should be Err when the restoring transfer fails"
    );

    // It could not be restored, so the move destination is not deleted and is kept (the success
    // of the restore is confirmed before deleting the move destination).
    let deletes = delete_call_paths(&cloud_calls.lock().unwrap());
    assert!(
        deletes.is_empty(),
        "a move destination that could not be restored must not be deleted (data preservation): {:?}",
        deletes
    );
}

/// Partial success: only the items that could be restored are deleted from the move destination,
/// and the items that could not be restored are kept at the move destination.
#[test]
fn undo_of_cross_fs_move_partial_restore_is_safe() {
    let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    let cloud_inner = MockFileSystem::new(vec![]);
    let ok = PathBuf::from("gdrive://file_ok");
    let bad = PathBuf::from("gdrive://file_bad");
    // ok has read_data → the restore succeeds. bad has none → the restore fails.
    cloud_inner.set_read_data(ok.clone(), b"ok".to_vec());
    let cloud_calls = cloud_inner.calls.clone();
    let cloud_fs: Arc<dyn FileSystem> = Arc::new(cloud_inner);

    let job = MoveJob {
        probe_sources: Vec::new(),
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(vec![
            (ok.clone(), "ok.txt".to_string(), cloud_fs.clone()),
            (bad.clone(), "bad.txt".to_string(), cloud_fs.clone()),
        ]),
        dest: PathBuf::from("C:\\src"),
        dest_fs: local_fs.clone(),
        hwnd: None,
    };

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let res = run_job(job, &ui);
    assert!(res.is_err(), "the whole Undo is Err on a partial failure");

    let deletes = delete_call_paths(&cloud_calls.lock().unwrap());
    assert_eq!(
        deletes,
        vec![vec![ok.clone()]],
        "only the ok that could be restored should be deleted from the move destination: {:?}",
        deletes
    );
    assert!(
        !deletes.iter().any(|d| d.contains(&bad)),
        "the bad that could not be restored should be kept at the move destination: {:?}",
        deletes
    );
}

// -------------------------------------------------------------------------
// #544: Even if a batch fails midway, the items already completed are carried to transfer_undo
// (the foundation for a manual Undo of a partial failure)
// -------------------------------------------------------------------------

#[test]
fn copy_partial_failure_carries_completed_items() {
    // With two streaming copies, the 2nd is made to fail (read_data not set → open_read NotFound).
    // The 1st is carried in transfer_undo as completed, so even on failure the partial outcome is
    // carried to the Undo foundation.
    let src_inner = MockFileSystem::new(vec![]);
    let good = PathBuf::from("C:\\src\\good.txt");
    let bad = PathBuf::from("C:\\src\\bad.txt");
    src_inner.set_read_data(good.clone(), b"ok".to_vec());
    let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);
    // dest is a different instance → it is routed to the streaming route.
    let dest_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    let job = CopyJob {
        probe_sources: Vec::new(),
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(vec![
            (good.clone(), String::new(), src_fs.clone()),
            (bad.clone(), String::new(), src_fs.clone()),
        ]),
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
        verify: false,
    };

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(res.is_err(), "the whole job is Err when the 2nd item fails");
    let undo = undo.expect("transfer_undo should be carried even on failure (#544)");
    assert_eq!(
        undo.items.len(),
        1,
        "only the 1 item good is completed: {:?}",
        undo.items
    );
    assert_eq!(undo.items[0].0, good, "the completed src is good");
    assert!(!undo.overwrote, "no overwrite occurred");
    assert!(!undo.clean, "partial failure, so not clean");
}

#[test]
fn move_partial_failure_carries_completed_items() {
    // A move likewise carries the completed items (copy succeeded + source deleted) to
    // transfer_undo.
    let src_inner = MockFileSystem::new(vec![]);
    let good = PathBuf::from("C:\\src\\good.txt");
    let bad = PathBuf::from("C:\\src\\bad.txt");
    src_inner.set_read_data(good.clone(), b"ok".to_vec());
    let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    let job = MoveJob {
        probe_sources: Vec::new(),
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(vec![
            (good.clone(), String::new(), src_fs.clone()),
            (bad.clone(), String::new(), src_fs.clone()),
        ]),
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
    };

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(res.is_err(), "the whole job is Err when the 2nd item fails");
    let undo = undo.expect("transfer_undo should be carried even on failure (#544)");
    assert_eq!(
        undo.items.len(),
        1,
        "only the 1 item good is completed: {:?}",
        undo.items
    );
    assert_eq!(undo.items[0].0, good, "the completed src is good");
    assert!(!undo.overwrote, "no overwrite occurred");
}

#[test]
fn move_partial_failure_source_delete_fails_marks_retained() {
    // The copy fully succeeds but the source deletion fails → the intermediate state "copied but
    // the source also remains" (#544 Phase 2). move_source_retained is set, and a reversible Move
    // record is suppressed downstream (the intermediate state is not left unattended).
    let src_inner = MockFileSystem::new(vec![]);
    let a = PathBuf::from("C:\\src\\a.txt");
    let b = PathBuf::from("C:\\src\\b.txt");
    src_inner.set_read_data(a.clone(), b"a".to_vec());
    src_inner.set_read_data(b.clone(), b"b".to_vec());
    // Makes the source deletion fail (if an error is planted on a, delete_items returns Err).
    src_inner.set_error(a.clone(), "delete denied".to_string());
    let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    let job = MoveJob {
        probe_sources: Vec::new(),
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(vec![
            (a.clone(), String::new(), src_fs.clone()),
            (b.clone(), String::new(), src_fs.clone()),
        ]),
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
    };

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(
        res.is_err(),
        "the job is Err when the source deletion fails"
    );
    let undo = undo.expect("transfer_undo is carried even on failure");
    assert!(
        undo.move_source_retained,
        "move_source_retained should be set when the source deletion fails (#544 Phase 2)"
    );
}

/// When the bulk deletion of the sources fails midway, **only the items that were not deleted** are
/// recorded as having their source remain (#2543). `a` is deleted and it stops at `b` —
/// `retained_sources` is `[(source FS, b)]`, and the mark for the whole job is also set.
///
/// Fails when: every item for which deletion was attempted is counted as remaining (even `a` is
/// included, and the tags under a deleted item become leftovers) / the results are discarded with
/// the old `delete_items` (`a` and `b` cannot be told apart, and it becomes all or none).
#[test]
fn move_marks_only_the_sources_the_partial_delete_left_behind() {
    let src_inner = MockFileSystem::new(vec![]);
    let a = PathBuf::from("C:\\src\\a.txt");
    let b = PathBuf::from("C:\\src\\b.txt");
    src_inner.set_read_data(a.clone(), b"a".to_vec());
    src_inner.set_read_data(b.clone(), b"b".to_vec());
    // The mock's `delete_items_partial` deletes `a` and stops at `b`.
    src_inner.set_error(b.clone(), "delete denied".to_string());
    let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    let job = MoveJob {
        probe_sources: Vec::new(),
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(vec![
            (a.clone(), String::new(), src_fs.clone()),
            (b.clone(), String::new(), src_fs.clone()),
        ]),
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
    };

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(
        res.is_err(),
        "the job is Err when the source deletion fails"
    );
    let undo = undo.expect("transfer_undo is carried even on failure");
    assert_eq!(
        undo.retained_sources.len(),
        1,
        "only b, which was not deleted, is an item whose source remains (the deleted a is not included): {:?}",
        undo.retained_sources
    );
    let retained = &undo.retained_sources[0];
    assert_eq!(retained.1, b, "what remained is b");
    assert!(
        crate::domain::file_system::is_same_filesystem(retained.0.0.as_ref(), src_fs.as_ref()),
        "the key carries the source FS"
    );
    assert!(
        undo.move_source_retained,
        "if even one item remains, the mark for the whole job is also set"
    );
}

// -------------------------------------------------------------------------
// Per-item FS conversion of deletion (#1757)
// -------------------------------------------------------------------------

/// Extracts the permanent-deletion calls (the permanent version of [`delete_call_paths`]).
fn permanent_delete_call_paths(calls: &[CallLog]) -> Vec<Vec<PathBuf>> {
    calls
        .iter()
        .filter_map(|c| match c {
            CallLog::DeleteItemsPermanently(p) => Some(p.clone()),
            _ => None,
        })
        .collect()
}

/// A deletion spanning multiple FSs **is regrouped per FS** and reaches each one's `delete_items`
/// (#1757).
///
/// A single selection in the cross-aggregation list (`tag://{id}`, #1318) can span local and cloud.
/// If all paths were thrown at one representative FS, that FS would go and delete paths of a
/// different FS (the accident shape of #1545).
#[test]
fn delete_job_groups_by_src_fs() {
    let fs_a_inner = MockFileSystem::new(vec![]);
    let fs_a_calls = fs_a_inner.calls.clone();
    let fs_a: Arc<dyn FileSystem> = Arc::new(fs_a_inner);
    let fs_b_inner = MockFileSystem::new(vec![]);
    let fs_b_calls = fs_b_inner.calls.clone();
    let fs_b: Arc<dyn FileSystem> = Arc::new(fs_b_inner);

    let a1 = PathBuf::from("C:\\a\\1.txt");
    let b1 = PathBuf::from("gdrive://b1");
    let a2 = PathBuf::from("C:\\a\\2.txt");

    // Even when arranged alternately, what arrives is grouped per FS (once per FS).
    let job = DeleteJob {
        virtual_trash: None,
        items: srcs(vec![
            (a1.clone(), "1.txt".into(), fs_a.clone()),
            (b1.clone(), "報告書".into(), fs_b.clone()),
            (a2.clone(), "2.txt".into(), fs_a.clone()),
        ]),
        hwnd: None,
        permanent: false,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    run_job(job, &ui).expect("both FSs succeed");

    assert_eq!(
        delete_call_paths(&fs_a_calls.lock().unwrap()),
        vec![vec![a1, a2]],
        "fs_a receives only its own share, in one call"
    );
    assert_eq!(
        delete_call_paths(&fs_b_calls.lock().unwrap()),
        vec![vec![b1]],
        "fs_b receives only its own share, in one call"
    );
}

/// A permanent deletion likewise reaches `delete_items_permanently` per group (#862 / #1757).
#[test]
fn permanent_delete_job_groups_by_src_fs() {
    let fs_a_inner = MockFileSystem::new(vec![]);
    let fs_a_calls = fs_a_inner.calls.clone();
    let fs_a: Arc<dyn FileSystem> = Arc::new(fs_a_inner);
    let fs_b_inner = MockFileSystem::new(vec![]);
    let fs_b_calls = fs_b_inner.calls.clone();
    let fs_b: Arc<dyn FileSystem> = Arc::new(fs_b_inner);

    let a1 = PathBuf::from("C:\\a\\1.txt");
    let b1 = PathBuf::from("gdrive://b1");
    let job = DeleteJob {
        virtual_trash: None,
        items: srcs(vec![
            (a1.clone(), "1.txt".into(), fs_a.clone()),
            (b1.clone(), "報告書".into(), fs_b.clone()),
        ]),
        hwnd: None,
        permanent: true,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    run_job(job, &ui).expect("both FSs succeed");

    assert_eq!(
        permanent_delete_call_paths(&fs_a_calls.lock().unwrap()),
        vec![vec![a1]]
    );
    assert_eq!(
        permanent_delete_call_paths(&fs_b_calls.lock().unwrap()),
        vec![vec![b1]]
    );
}

/// **Even if it fails midway through a group, the part deleted up to that point is carried in
/// `transfer_undo`** (the pattern of #1720).
///
/// If this is dropped, `undo_info.items` becomes empty and there is no way to convey the items
/// that were actually deleted. **No consumer yet reads this on the failure route** (the
/// `ForwardDelete` arm of `apply_completion` pushes only on `success`) — fixing that is #1764, and
/// what this test pins is only "that the material is not lost in the job layer".
#[test]
fn a_partially_failed_delete_still_records_what_was_trashed() {
    let fs_a_inner = MockFileSystem::new(vec![]);
    fs_a_inner.set_trash_capture(true); // local equivalent (supports capture)
    let fs_a: Arc<dyn FileSystem> = Arc::new(fs_a_inner);
    let b1 = PathBuf::from("gdrive://b1");
    let fs_b_inner = MockFileSystem::new(vec![]);
    fs_b_inner.set_error(b1.clone(), "delete denied".to_string());
    let fs_b: Arc<dyn FileSystem> = Arc::new(fs_b_inner);

    let a1 = PathBuf::from("C:\\a\\1.txt");
    let job = DeleteJob {
        virtual_trash: None,
        items: srcs(vec![
            (a1.clone(), "1.txt".into(), fs_a),
            (b1, "報告書".into(), fs_b),
        ]),
        hwnd: None,
        permanent: false,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(res.is_err(), "the job is Err if the second group fails");
    let undo = undo.expect("transfer_undo is carried even on failure (#1720)");
    assert_eq!(
        undo.items.iter().map(|(src, _)| src).collect::<Vec<_>>(),
        vec![&a1],
        "only the part that was deleted must be carried as the results"
    );
    assert!(
        undo.changed_any,
        "items were deleted, so the actual-change mark is set"
    );
    assert!(!undo.clean, "a failed deletion is not made reversible");
}

/// **Even for a deletion that succeeded first on an FS that does not support capture, it is
/// conveyed that the items "were deleted"** (re-flagged in review P1 of PR#1773).
///
/// A cloud FS's `delete_items` returns `Ok(Vec::new())` even on success, so measuring "was it
/// deleted" by the captured count reads 0 items = nothing happened. In fact the items have already
/// been moved to the server-side trash, and if a later group fails, nothing is carried in the
/// history and the immediately following `Z` cancels the previous operation. The order (the
/// non-capturing one first) is pinned as well.
#[test]
fn a_failed_delete_reports_the_change_even_when_the_first_group_captured_nothing() {
    // Does not support capture (the default mock) = returns `Ok(Vec::new())`.
    let fs_cloud: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
    let local_path = PathBuf::from("C:\\a\\1.txt");
    let local_inner = MockFileSystem::new(vec![]);
    local_inner.set_trash_capture(true);
    local_inner.set_error(local_path.clone(), "delete denied".to_string());
    let fs_local: Arc<dyn FileSystem> = Arc::new(local_inner);

    let job = DeleteJob {
        virtual_trash: None,
        items: srcs(vec![
            (PathBuf::from("gdrive://x"), "報告書".into(), fs_cloud),
            (local_path, "1.txt".into(), fs_local),
        ]),
        hwnd: None,
        permanent: false,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(res.is_err(), "the job is Err if the second group fails");
    let undo = undo.expect("transfer_undo is carried even on failure");
    assert!(
        undo.items.is_empty(),
        "precondition: capture is not supported, so there is no restoration material at all"
    );
    assert!(
        undo.changed_any,
        "even if nothing was captured, items were deleted, so the actual-change mark is set"
    );
}

/// A permanent deletion **conveys that something was "lost" even if it fails midway** (#1757 /
/// review P1 of PR#1773).
///
/// A permanent deletion produces no path inside the Recycle Bin, so whether `items` is empty or
/// not cannot express "was deleted". If [`TransferUndoInfo::changed_any`] is not set, the
/// completion notification looks only at `success == false` and pushes nothing to the history, and
/// the immediately following `Z` cancels the previous operation **even though the items are gone
/// in a way that cannot be restored**.
#[test]
fn a_partially_failed_permanent_delete_reports_that_something_was_destroyed() {
    let fs_a: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
    let b1 = PathBuf::from("sftp://host/b1");
    let fs_b_inner = MockFileSystem::new(vec![]);
    fs_b_inner.set_error(b1.clone(), "delete denied".to_string());
    let fs_b: Arc<dyn FileSystem> = Arc::new(fs_b_inner);

    let job = DeleteJob {
        virtual_trash: None,
        items: srcs(vec![
            (PathBuf::from("C:\\a\\1.txt"), "1.txt".into(), fs_a),
            (b1, "b1".into(), fs_b),
        ]),
        hwnd: None,
        permanent: true,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(res.is_err(), "the job is Err if the second group fails");
    let undo = undo.expect("the results of what was lost are carried even on failure");
    assert!(
        undo.changed_any,
        "if even one group was deleted, changed_any is set"
    );
    assert!(
        undo.items.is_empty() && !undo.clean,
        "a permanent deletion has no restoration material"
    );
}

/// A permanent deletion that failed in the first group does not say "lost" (there is no actual
/// change).
#[test]
fn a_permanent_delete_that_destroyed_nothing_reports_nothing() {
    let a1 = PathBuf::from("C:\\a\\1.txt");
    let inner = MockFileSystem::new(vec![]);
    inner.set_error(a1.clone(), "delete denied".to_string());
    let fs: Arc<dyn FileSystem> = Arc::new(inner);

    let job = DeleteJob {
        virtual_trash: None,
        items: srcs(vec![(a1, "1.txt".into(), fs)]),
        hwnd: None,
        permanent: true,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(res.is_err());
    assert!(
        undo.is_none_or(|u| !u.changed_any),
        "if nothing was deleted, changed_any is not set"
    );
}

/// **A deletion that partially fails within a single FS also carries the part that was deleted as
/// the results** (#1764).
///
/// The FS boundary's `delete_items` has the contract "if `Ok`, all items", so a partial failure
/// within a group cannot be expressed as a `Result` — returning `Err` would keep the
/// [`TrashedItem`] of the deleted items from reaching the job layer, nothing would be carried in
/// the history, and the immediately following `Z` would cancel the unrelated previous operation.
/// That is why `delete_items_partial`, which bundles the results, is called. **This is a different
/// hole from a failure between groups (#1757)**, and a normal deletion that uses only a single FS
/// passes only through this one.
#[test]
fn a_delete_that_fails_midway_through_one_fs_still_reports_what_it_removed() {
    let gone = PathBuf::from("C:\\a\\gone.txt");
    let locked = PathBuf::from("C:\\a\\locked.txt");
    let inner = MockFileSystem::new(vec![]);
    inner.set_trash_capture(true);
    inner.set_error(locked.clone(), "delete denied".to_string());
    let fs: Arc<dyn FileSystem> = Arc::new(inner);

    let job = DeleteJob {
        virtual_trash: None,
        items: srcs(vec![
            (gone.clone(), "gone.txt".into(), fs.clone()),
            (locked, "locked.txt".into(), fs),
        ]),
        hwnd: None,
        permanent: false,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(res.is_err(), "the job is Err if anything was missed");
    let undo = undo.expect("the results are carried even on failure");
    assert_eq!(
        undo.items.iter().map(|(src, _)| src).collect::<Vec<_>>(),
        vec![&gone],
        "the path inside the Recycle Bin of the deleted side arrives as the restoration material"
    );
    assert_eq!(
        undo.deleted_paths,
        vec![gone],
        "which ones were deleted is also carried (the history filtering and the tag follow-up read this)"
    );
    assert!(undo.changed_any, "the actual-change mark is also set");
    assert!(
        undo.clean,
        "there is one source FS (a different axis from missed items)"
    );
}

/// The same for a permanent deletion — if items were deleted partway within a single FS, that is
/// conveyed (#1764).
///
/// No restoration material is produced, so all that is conveyed is
/// [`TransferUndoInfo::changed_any`]. If it is not set, nothing is pushed to the history **even
/// though the items are gone in a way that cannot be restored** (a pillar of #1758 / #541).
#[test]
fn a_permanent_delete_that_fails_midway_through_one_fs_reports_the_destruction() {
    let gone = PathBuf::from("sftp://host/gone");
    let locked = PathBuf::from("sftp://host/locked");
    let inner = MockFileSystem::new(vec![]);
    inner.set_error(locked.clone(), "delete denied".to_string());
    let fs: Arc<dyn FileSystem> = Arc::new(inner);

    let job = DeleteJob {
        virtual_trash: None,
        items: srcs(vec![
            (gone.clone(), "gone".into(), fs.clone()),
            (locked, "locked".into(), fs),
        ]),
        hwnd: None,
        permanent: true,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(res.is_err());
    let undo = undo.expect("the results of what was lost are carried even on failure");
    assert!(
        undo.changed_any,
        "if even one item was permanently deleted, it conveys \"lost\""
    );
    assert!(
        undo.items.is_empty(),
        "a permanent deletion has no restoration material"
    );
    assert_eq!(
        undo.deleted_paths,
        vec![gone],
        "even without material, **which ones** were deleted is carried (the tag follow-up narrows by this)"
    );
}

/// If there are multiple source FSs, it is not made reversible **even if every item was
/// captured** (#1757).
///
/// Both the reverse operation (`restore_items`) and a re-deletion are thrown at a single FS, so a
/// deletion across multiple FSs cannot be put into a reversible record. It is also tipped over on
/// the submission side (`PendingDelete::from_sources`), making it doubly safe.
#[test]
fn a_multi_fs_delete_is_never_clean() {
    let fs_a_inner = MockFileSystem::new(vec![]);
    fs_a_inner.set_trash_capture(true);
    let fs_a: Arc<dyn FileSystem> = Arc::new(fs_a_inner);
    let fs_b_inner = MockFileSystem::new(vec![]);
    fs_b_inner.set_trash_capture(true);
    let fs_b: Arc<dyn FileSystem> = Arc::new(fs_b_inner);

    let job = DeleteJob {
        virtual_trash: None,
        items: srcs(vec![
            (PathBuf::from("C:\\a\\1.txt"), "1.txt".into(), fs_a),
            (PathBuf::from("D:\\b\\1.txt"), "1.txt".into(), fs_b),
        ]),
        hwnd: None,
        permanent: false,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(res.is_ok(), "both succeed");
    let undo = undo.expect("transfer_undo is carried");
    assert_eq!(undo.items.len(), 2, "the results cover both FSs");
    assert!(
        !undo.clean,
        "a deletion with multiple source FSs is not made reversible"
    );
}

/// A deletion on a single FS is as before — in one call, it is reversible if every item was
/// captured (#563).
#[test]
fn a_single_fs_delete_stays_reversible() {
    let inner = MockFileSystem::new(vec![]);
    inner.set_trash_capture(true);
    let calls = inner.calls.clone();
    let fs: Arc<dyn FileSystem> = Arc::new(inner);
    let a1 = PathBuf::from("C:\\a\\1.txt");
    let a2 = PathBuf::from("C:\\a\\2.txt");

    let job = DeleteJob {
        virtual_trash: None,
        items: srcs(vec![
            (a1.clone(), "1.txt".into(), fs.clone()),
            (a2.clone(), "2.txt".into(), fs.clone()),
        ]),
        hwnd: None,
        permanent: false,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(res.is_ok());
    assert_eq!(
        delete_call_paths(&calls.lock().unwrap()),
        vec![vec![a1, a2]],
        "with a single FS, the call stays at one"
    );
    let undo = undo.expect("transfer_undo is carried");
    assert!(
        undo.clean,
        "reversible if every item was captured on a single FS"
    );
}

// -------------------------------------------------------------------------
// #2073: The source FS of the results (`item_src_fs` / `deleted_src_fs`)
// -------------------------------------------------------------------------

/// Two items transferred from **source FSs that are different instances with the same boundary
/// path** carry, in `TransferUndoInfo`'s `item_src_fs`, which FS each came from, in the same order
/// and count as `items` (#2073).
///
/// In the cross-aggregation list (`tag://{id}`), the boundary paths of
/// `sftp://host-a/home/a.txt` and `sftp://host-b/home/a.txt` are both `/home/a.txt`, so the items
/// cannot be told apart by path alone — here the same situation is reproduced with two separate
/// instances of `MockFileSystem`. By passing the first through the native transfer (`add_native`)
/// and the second through the streaming transfer (`add_streaming`), it detects a mutation that
/// forgets to push the FS column at either of the two merge points of `TransferUndoAccumulator`,
/// or that mixes up the order of correspondence with `items`.
#[test]
fn transfer_outcome_carries_the_source_fs_of_each_item() {
    use crate::application::job_manager::SourceFs;
    use crate::domain::file_system::is_same_filesystem;

    let p = PathBuf::from("/home/a.txt");

    // fs_a is the same instance as the destination (→ native copy_items_partial).
    let fs_a_inner = MockFileSystem::new(vec![]).capture_transfer_dests();
    let fs_a: Arc<dyn FileSystem> = Arc::new(fs_a_inner);

    // fs_b is a different instance (→ streaming). Its boundary path is exactly the same as fs_a's.
    let fs_b_inner = MockFileSystem::new(vec![]);
    fs_b_inner.set_read_data(p.clone(), b"from fs_b".to_vec());
    let fs_b: Arc<dyn FileSystem> = Arc::new(fs_b_inner);

    let items = srcs(vec![
        (p.clone(), "a.txt".into(), fs_a.clone()),
        (p.clone(), "a.txt".into(), fs_b.clone()),
    ]);
    let job = CopyJob {
        probe_sources: Vec::new(),
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items,
        dest: PathBuf::from("C:\\dest"),
        dest_fs: fs_a.clone(),
        hwnd: None,
        verify: false,
    };

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);
    assert!(res.is_ok(), "copy job failed: {:?}", res);
    let undo = undo.expect("transfer_undo is carried");

    assert_eq!(
        undo.items.len(),
        2,
        "both items with the same boundary path must be carried in the results"
    );
    assert_eq!(
        undo.item_src_fs.len(),
        undo.items.len(),
        "item_src_fs must be in the same order and count as items"
    );
    let SourceFs(first) = &undo.item_src_fs[0];
    let SourceFs(second) = &undo.item_src_fs[1];
    assert!(
        is_same_filesystem(first.as_ref(), fs_a.as_ref()),
        "the 1st item (native transfer group) must have come from fs_a"
    );
    assert!(
        !is_same_filesystem(first.as_ref(), fs_b.as_ref()),
        "the 1st item must not be mistaken for fs_b"
    );
    assert!(
        is_same_filesystem(second.as_ref(), fs_b.as_ref()),
        "the 2nd item (streaming transfer group) must have come from fs_b"
    );
    assert!(
        !is_same_filesystem(second.as_ref(), fs_a.as_ref()),
        "the 2nd item must not be mistaken for fs_a"
    );
}

/// Two items permanently deleted from **source FSs that are different instances with the same
/// boundary path** carry, in `TransferUndoInfo::deleted_src_fs`, which FS each came from, in the
/// same order and count as `deleted_paths` (#2073).
///
/// `DeleteJob::execute` extends `deleted_src_fs` just before it does
/// `deleted_paths.extend(outcome.deleted)` per group — this test fails if that is forgotten or if
/// the order of the groups is mixed up.
#[test]
fn delete_outcome_carries_the_source_fs_of_each_deleted_path() {
    use crate::application::job_manager::SourceFs;
    use crate::domain::file_system::is_same_filesystem;

    let p = PathBuf::from("/home/a.txt");

    let fs_a: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
    let fs_b: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    let job = DeleteJob {
        virtual_trash: None,
        items: srcs(vec![
            (p.clone(), "a.txt".into(), fs_a.clone()),
            (p.clone(), "a.txt".into(), fs_b.clone()),
        ]),
        hwnd: None,
        permanent: true,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);
    assert!(res.is_ok(), "delete job failed: {:?}", res);
    let undo = undo.expect("transfer_undo is carried");

    assert_eq!(
        undo.deleted_paths.len(),
        2,
        "both items with the same boundary path must be carried in the results of what was deleted"
    );
    assert_eq!(
        undo.deleted_src_fs.len(),
        undo.deleted_paths.len(),
        "deleted_src_fs must be in the same order and count as deleted_paths"
    );
    let SourceFs(first) = &undo.deleted_src_fs[0];
    let SourceFs(second) = &undo.deleted_src_fs[1];
    assert!(
        is_same_filesystem(first.as_ref(), fs_a.as_ref()),
        "the 1st item must have been deleted from fs_a"
    );
    assert!(
        !is_same_filesystem(first.as_ref(), fs_b.as_ref()),
        "the 1st item must not be mistaken for fs_b"
    );
    assert!(
        is_same_filesystem(second.as_ref(), fs_b.as_ref()),
        "the 2nd item must have been deleted from fs_b"
    );
    assert!(
        !is_same_filesystem(second.as_ref(), fs_a.as_ref()),
        "the 2nd item must not be mistaken for fs_a"
    );
}

/// An FS imitating a server-side copy (#1387). `copy_items_partial` returns success and reports,
/// as per `sent`, only the note of the items actually sent (`server_copied`).
struct ServerCopyFs {
    inner: MockFileSystem,
    sent: Option<Vec<PathBuf>>,
}

impl FileSystem for ServerCopyFs {
    fn list_directory(
        &self,
        path: &std::path::Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.inner.list_directory(path, sink, cancel)
    }
    fn exists(&self, path: &std::path::Path) -> bool {
        self.inner.exists(path)
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.inner.list_drives()
    }
    fn get_item(&self, path: &std::path::Path) -> Result<FileItem, AppError> {
        self.inner.get_item(path)
    }
    fn open_read(&self, path: &std::path::Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.inner.open_read(path)
    }
    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }
}

impl WritableFileSystem for ServerCopyFs {
    fn create_dir_impl(
        &self,
        parent_path: &std::path::Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.inner.create_dir(parent_path, name, owner)
    }
    fn create_file(
        &self,
        parent_path: &std::path::Path,
        base_name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.inner.create_file(parent_path, base_name, owner)
    }
    fn rename(
        &self,
        target: &std::path::Path,
        new_name: &str,
        owner: Option<isize>,
    ) -> Result<(), AppError> {
        self.inner.rename(target, new_name, owner)
    }
    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        self.inner
            .delete_items(paths, names, owner, progress, cancel)
    }
    fn copy_items(
        &self,
        _srcs: &[PathBuf],
        _names: Option<&[String]>,
        _dest_names: Option<&[Option<String>]>,
        _dest: &std::path::Path,
        _owner: Option<isize>,
        _conflict: &mut ConflictResolver,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        panic!("the job layer must call copy_items_partial (#1720)");
    }
    fn move_items(
        &self,
        _srcs: &[PathBuf],
        _names: Option<&[String]>,
        _dest_names: Option<&[Option<String>]>,
        _dest: &std::path::Path,
        _owner: Option<isize>,
        _conflict: &mut ConflictResolver,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        panic!("this test does not move");
    }
    fn duplicate_item(
        &self,
        src: &std::path::Path,
        dest_dir: &std::path::Path,
        new_name: &str,
        owner: Option<isize>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        self.inner
            .duplicate_item(src, dest_dir, new_name, owner, cancellation_token)
    }
    fn update_timestamps(
        &self,
        path: &std::path::Path,
        created: Option<std::time::SystemTime>,
        modified: Option<std::time::SystemTime>,
        accessed: Option<std::time::SystemTime>,
        owner: Option<isize>,
    ) -> Result<(), AppError> {
        self.inner
            .update_timestamps(path, created, modified, accessed, owner)
    }
    fn set_attributes(&self, path: &std::path::Path, attributes: u32) -> Result<(), AppError> {
        self.inner.set_attributes(path, attributes)
    }
    fn open_write(
        &self,
        path: &std::path::Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        self.inner
            .open_write(path, size_hint, progress_callback, cancellation_token)
    }
    fn copy_items_partial(
        &self,
        _srcs: &[PathBuf],
        _names: Option<&[String]>,
        _dest_names: Option<&[Option<String>]>,
        _dest: &std::path::Path,
        _owner: Option<isize>,
        _conflict: &mut ConflictResolver,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&AtomicBool>,
        _collect_verify_pairs: bool,
    ) -> (NativeCopyOutcome, Result<(), AppError>) {
        (
            NativeCopyOutcome {
                server_copied: self.sent.clone(),
                ..NativeCopyOutcome::default()
            },
            Ok(()),
        )
    }
}

/// Runs one copy with verification ON on the server-side copy FS, and returns the sources of the
/// `NotVerified` list.
fn not_verified_srcs(sent: Option<Vec<PathBuf>>, srcs_in: &[&str]) -> Vec<PathBuf> {
    let fs: Arc<dyn FileSystem> = Arc::new(ServerCopyFs {
        inner: MockFileSystem::new(vec![]),
        sent,
    });
    let items = srcs(
        srcs_in
            .iter()
            .map(|p| (PathBuf::from(p), p.to_string(), fs.clone()))
            .collect(),
    );
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let res = CopyJob {
        probe_sources: Vec::new(),
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items,
        dest: PathBuf::from("C:\\dest"),
        dest_fs: fs.clone(),
        hwnd: None,
        verify: true,
    }
    .execute(&ctx);
    assert!(res.is_ok(), "{res:?}");
    let report = ctx.transfer_report.borrow_mut().take();
    report
        .map(|r| {
            r.unfinished
                .into_iter()
                .filter(|u| u.kind == crate::domain::file_system::UnfinishedKind::NotVerified)
                .map(|u| u.src)
                .collect()
        })
        .unwrap_or_default()
}

/// A server-side copy on an FS that does not note the items it sent (`server_copied: None`)
/// **reports every item as "unverified"** when verification is ON (#1387). If it silently
/// succeeded, it would look as if verification had been done, with neither a comparison nor an
/// "unverified" row. `Some(empty)` (noted, and every item skipped) reports nothing.
///
/// It fails with a mutation that tips `None` over to "report nothing", and also with a mutation
/// that treats `Some(empty)` as every item.
#[test]
fn server_copy_without_records_reports_every_item_as_not_verified() {
    let a = "C:\\src\\a.txt";
    let b = "C:\\src\\b.txt";
    assert_eq!(
        not_verified_srcs(None, &[a, b]),
        vec![PathBuf::from(a), PathBuf::from(b)],
        "an FS without a note marks every item as unverified"
    );
    assert!(
        not_verified_srcs(Some(vec![]), &[a, b]).is_empty(),
        "if noted and 0 items, nothing is reported"
    );
    assert_eq!(
        not_verified_srcs(Some(vec![PathBuf::from(b)]), &[a, b]),
        vec![PathBuf::from(b)],
        "if there is a note, only the items sent"
    );
}

/// In a copy with verification ON, the "unverified" (`NotVerifiable`) rows and the comparison rows
/// are carried in the report paired with **their respective source FSs** (#2648). The same
/// boundary path `/home/a.txt` is produced from a server-side copy FS (the same as the destination
/// = the native route, no note = `NotVerifiable`) and from an FS of a different instance
/// (streaming).
///
/// Fails when: `NotVerifiable` has no source FS / the FS of a different group is attached to a
/// comparison row.
#[test]
fn verify_rows_carry_the_fs_of_their_group() {
    let p = PathBuf::from("/home/a.txt");
    let fs_a: Arc<dyn FileSystem> = Arc::new(ServerCopyFs {
        inner: MockFileSystem::new(vec![]),
        sent: None,
    });
    let fs_b_inner = MockFileSystem::new(vec![]);
    fs_b_inner.set_read_data(p.clone(), b"from fs_b".to_vec());
    let fs_b: Arc<dyn FileSystem> = Arc::new(fs_b_inner);
    let items = srcs(vec![
        (p.clone(), "a.txt".into(), fs_a.clone()),
        (p.clone(), "a.txt".into(), fs_b.clone()),
    ]);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let res = CopyJob {
        probe_sources: Vec::new(),
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items,
        dest: PathBuf::from("C:\\dest"),
        dest_fs: fs_a.clone(),
        hwnd: None,
        verify: true,
    }
    .execute(&ctx);
    assert!(res.is_ok(), "{res:?}");
    let report = ctx.transfer_report.borrow_mut().take().expect("report");

    assert_eq!(report.unfinished_src_fs.len(), report.unfinished.len());
    let not_verified: Vec<usize> = report
        .unfinished
        .iter()
        .enumerate()
        .filter(|(_, u)| u.kind == crate::domain::file_system::UnfinishedKind::NotVerified)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(not_verified.len(), 1, "{:?}", report.unfinished);
    for (i, row) in report.unfinished.iter().enumerate() {
        let want = if i == not_verified[0] { &fs_a } else { &fs_b };
        assert!(
            crate::domain::file_system::is_same_filesystem(
                report.unfinished_src_fs[i].0.as_ref(),
                want.as_ref()
            ),
            "the FS of a different group is attached to row {row:?}"
        );
    }
}
