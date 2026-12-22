use super::super::{JobManager, cross_fs_copy_items, file_op};
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, TransferSource};
use crate::domain::job_ui::ConflictResolver;
use crate::domain::job_ui::OverwriteChoice;
use crate::tests::mocks::{
    CallLog, CapturingFileOperationNotifier, FixedChoiceDelegate, MockFileSystem, MockReadOnlyFs,
};
use std::path::PathBuf;
use std::sync::Arc;

/// For tests: calls `cross_fs_copy_items` with a fixed overwrite choice. Discards the outcomes
/// and returns the Result.
fn run_cross_fs_copy(
    srcs: Vec<PathBuf>,
    src_fs: Arc<dyn FileSystem>,
    dest_dir: PathBuf,
    dest_fs: Arc<dyn FileSystem>,
    choice: OverwriteChoice,
) -> Result<(), AppError> {
    let ui = FixedChoiceDelegate(choice);
    let mut conflict = ConflictResolver::new(&ui, srcs.len() > 1);
    let (_outcomes, _unfinished, result) = cross_fs_copy_items(
        srcs,
        None,
        None,
        src_fs,
        dest_dir,
        dest_fs,
        &|_| {},
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    result
}

/// A wrapper that makes it a separate instance from src to force the cross-FS route.
/// `is_same_filesystem` is instance identity (`Arc::ptr_eq`), so a separate instance is always
/// treated as a different FS.
struct DestMockFs(Arc<MockFileSystem>);

impl FileSystem for DestMockFs {
    fn list_directory(
        &self,
        p: &std::path::Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.0.list_directory(p, sink, cancel)
    }
    fn exists(&self, p: &std::path::Path) -> bool {
        self.0.exists(p)
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.0.list_drives()
    }
    fn get_item(&self, p: &std::path::Path) -> Result<FileItem, AppError> {
        self.0.get_item(p)
    }
    fn open_read(&self, p: &std::path::Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.0.open_read(p)
    }
    fn as_writable(&self) -> Option<&dyn crate::domain::file_system::WritableFileSystem> {
        Some(self.0.as_ref())
    }
}

fn open_write_paths(calls: &[CallLog]) -> Vec<PathBuf> {
    calls
        .iter()
        .filter_map(|c| {
            if let CallLog::OpenWrite(p, _) = c {
                Some(p.clone())
            } else {
                None
            }
        })
        .collect()
}

// -----------------------------------------------------------------------
// Conflict resolution: Skip
// -----------------------------------------------------------------------
#[test]
fn test_cross_fs_copy_conflict_skip() {
    // When a same-named file exists at the copy destination and Skip is chosen, OpenWrite is not
    // called
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\src\\file.txt");
    src.set_read_data(file_path.clone(), b"hello".to_vec());

    let dest_inner = Arc::new(MockFileSystem::new(vec!["C:\\dest\\file.txt"]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

    let result = run_cross_fs_copy(
        vec![file_path],
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        OverwriteChoice::Skip,
    );
    assert!(result.is_ok());
    assert!(
        open_write_paths(&dest_inner.get_calls()).is_empty(),
        "Skip: OpenWrite should not be called"
    );
}

// -----------------------------------------------------------------------
// Conflict resolution: SkipAll
// -----------------------------------------------------------------------
#[test]
fn test_cross_fs_copy_conflict_skip_all() {
    // When both files exist at the copy destination and SkipAll is chosen at the first file,
    // the rest are skipped automatically and OpenWrite is never called
    let src = MockFileSystem::new(vec![]);
    let file1 = PathBuf::from("C:\\src\\file1.txt");
    let file2 = PathBuf::from("C:\\src\\file2.txt");
    src.set_read_data(file1.clone(), b"data1".to_vec());
    src.set_read_data(file2.clone(), b"data2".to_vec());

    let dest_inner = Arc::new(MockFileSystem::new(vec![
        "C:\\dest\\file1.txt",
        "C:\\dest\\file2.txt",
    ]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

    let result = run_cross_fs_copy(
        vec![file1, file2],
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        OverwriteChoice::SkipAll,
    );
    assert!(result.is_ok());
    assert!(
        open_write_paths(&dest_inner.get_calls()).is_empty(),
        "SkipAll: OpenWrite should not be called for any file"
    );
}

// -----------------------------------------------------------------------
// Conflict resolution: OverwriteAll
// -----------------------------------------------------------------------
#[test]
fn test_cross_fs_copy_conflict_overwrite_all() {
    // When both files exist at the copy destination and OverwriteAll is chosen at the first
    // file, both files are overwritten
    let src = MockFileSystem::new(vec![]);
    let file1 = PathBuf::from("C:\\src\\file1.txt");
    let file2 = PathBuf::from("C:\\src\\file2.txt");
    src.set_read_data(file1.clone(), b"data1".to_vec());
    src.set_read_data(file2.clone(), b"data2".to_vec());

    let dest_inner = Arc::new(MockFileSystem::new(vec![
        "C:\\dest\\file1.txt",
        "C:\\dest\\file2.txt",
    ]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

    let result = run_cross_fs_copy(
        vec![file1, file2],
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        OverwriteChoice::OverwriteAll,
    );
    assert!(result.is_ok());
    let writes = open_write_paths(&dest_inner.get_calls());
    assert_eq!(
        writes.len(),
        2,
        "OverwriteAll: both files should be written"
    );
}

// -----------------------------------------------------------------------
// Conflict resolution: KeepBoth (#801)
// -----------------------------------------------------------------------
#[test]
fn test_cross_fs_copy_conflict_keep_both_writes_a_new_name() {
    // The existing destination is left untouched, and it writes to `foo~1.txt` (the same naming
    // rule as duplication).
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\src\\file.txt");
    src.set_read_data(file_path.clone(), b"hello".to_vec());

    let dest_inner = Arc::new(MockFileSystem::new(vec!["C:\\dest\\file.txt"]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

    let result = run_cross_fs_copy(
        vec![file_path],
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        OverwriteChoice::KeepBoth,
    );
    assert!(result.is_ok());
    assert_eq!(
        open_write_paths(&dest_inner.get_calls()),
        vec![PathBuf::from("C:\\dest\\file~1.txt")],
        "KeepBoth: must write to another name that avoids the existing one"
    );
}

#[test]
fn test_cross_fs_copy_conflict_keep_both_all_applies_to_the_rest() {
    // "Apply to the rest" works for KeepBoth too (acceptance condition). The 2nd and later items
    // are also written under another name without asking.
    let src = MockFileSystem::new(vec![]);
    let file1 = PathBuf::from("C:\\src\\file1.txt");
    let file2 = PathBuf::from("C:\\src\\file2.txt");
    src.set_read_data(file1.clone(), b"data1".to_vec());
    src.set_read_data(file2.clone(), b"data2".to_vec());

    let dest_inner = Arc::new(MockFileSystem::new(vec![
        "C:\\dest\\file1.txt",
        "C:\\dest\\file2.txt",
    ]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

    let result = run_cross_fs_copy(
        vec![file1, file2],
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        OverwriteChoice::KeepBothAll,
    );
    assert!(result.is_ok());
    let mut writes = open_write_paths(&dest_inner.get_calls());
    writes.sort();
    assert_eq!(
        writes,
        vec![
            PathBuf::from("C:\\dest\\file1~1.txt"),
            PathBuf::from("C:\\dest\\file2~1.txt")
        ]
    );
}

/// A delegate that records the conflict information it was given and returns a fixed choice (for
/// verifying the comparison material of #801).
struct RecordingDelegate {
    choice: OverwriteChoice,
    seen: std::sync::Mutex<Vec<crate::domain::job_ui::ConflictInfo>>,
}

impl crate::domain::job_ui::JobUiDelegate for RecordingDelegate {
    fn ask_overwrite(
        &self,
        conflict: &crate::domain::job_ui::ConflictInfo,
        _multiple: bool,
    ) -> OverwriteChoice {
        self.seen.lock().unwrap().push(conflict.clone());
        self.choice
    }
}

#[test]
fn test_cross_fs_copy_conflict_passes_both_sides_to_the_dialog() {
    // The dialog is given the sizes of both sides, not only the name (acceptance condition of
    // #801).
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\src\\file.txt");
    src.set_read_data(file_path.clone(), b"12345".to_vec()); // 5 bytes

    let dest_inner = Arc::new(MockFileSystem::new(vec!["C:\\dest\\file.txt"]));
    dest_inner.set_read_data(PathBuf::from("C:\\dest\\file.txt"), b"12".to_vec()); // 2 bytes
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner));

    let ui = RecordingDelegate {
        choice: OverwriteChoice::Skip,
        seen: std::sync::Mutex::new(Vec::new()),
    };
    let mut conflict = ConflictResolver::new(&ui, false);
    let (_outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![file_path],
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
    assert!(result.is_ok());

    let seen = ui.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].name, "file.txt");
    assert_eq!(
        seen[0].source.size,
        Some(5),
        "the copy source's size is passed"
    );
    assert_eq!(
        seen[0].dest.size,
        Some(2),
        "the copy destination's size is passed"
    );
}

/// A destination FS that detects conflicts with case folded (the behavior of the Windows local
/// FS / OneDrive / Dropbox).
///
/// It snaps the queried path to the **real spelling** of the existing item before delegating.
/// `exists` returns true even for a different case, and `get_item` returns the real-spelling
/// name — the same as Windows' `FindFirstFileW` returning the stored name in `cFileName`.
/// `MockFileSystem` derives the name from the queried path, so without this snapping a "conflict
/// detected by folding" cannot be reproduced.
struct CaseFoldingDestFs {
    inner: Arc<MockFileSystem>,
    /// The real path of the item that actually exists at the destination.
    real: PathBuf,
}

impl CaseFoldingDestFs {
    fn canonical(&self, p: &std::path::Path) -> PathBuf {
        if p.to_string_lossy()
            .eq_ignore_ascii_case(&self.real.to_string_lossy())
        {
            self.real.clone()
        } else {
            p.to_path_buf()
        }
    }
}

impl FileSystem for CaseFoldingDestFs {
    fn list_directory(
        &self,
        p: &std::path::Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.inner.list_directory(&self.canonical(p), sink, cancel)
    }
    fn exists(&self, p: &std::path::Path) -> bool {
        self.inner.exists(&self.canonical(p))
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.inner.list_drives()
    }
    fn get_item(&self, p: &std::path::Path) -> Result<FileItem, AppError> {
        self.inner.get_item(&self.canonical(p))
    }
    fn open_read(&self, p: &std::path::Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.inner.open_read(&self.canonical(p))
    }
    fn as_writable(&self) -> Option<&dyn crate::domain::file_system::WritableFileSystem> {
        Some(self.inner.as_ref())
    }
}

#[test]
fn test_cross_fs_copy_folded_conflict_passes_the_real_dest_name() {
    // For a conflict detected by folding, the dialog must be passed the **real name at the
    // destination** (#1186). In the scene where writing `Report.txt` hits `report.txt`, the one
    // that disappears is the latter. If this stays the copy source's spelling, the user is shown
    // a name that does not exist at the destination and approves the overwrite.
    //
    // The dialog side's unit test only guards "show `dest_name` if it is set". So that a missing
    // real name on the **side that fills it in** (`conflict_info`) is noticed, it is observed
    // through the copy route.
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\src\\Report.txt");
    src.set_read_data(file_path.clone(), b"12345".to_vec()); // 5 bytes

    let real_dest = PathBuf::from("C:\\dest\\report.txt");
    let dest_inner = Arc::new(MockFileSystem::new(vec!["C:\\dest\\report.txt"]));
    dest_inner.set_read_data(real_dest.clone(), b"12".to_vec()); // 2 bytes
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(CaseFoldingDestFs {
        inner: dest_inner,
        real: real_dest,
    });

    let ui = RecordingDelegate {
        choice: OverwriteChoice::Skip,
        seen: std::sync::Mutex::new(Vec::new()),
    };
    let mut conflict = ConflictResolver::new(&ui, false);
    let (_outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![file_path],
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
    assert!(result.is_ok());

    let seen = ui.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].name, "Report.txt",
        "the copy source is the name being written"
    );
    assert_eq!(
        seen[0].dest_name(),
        "report.txt",
        "the copy destination is the name of the item that actually exists"
    );
    assert!(seen[0].names_differ());
    // The real name and the comparison material must come from the same single round trip (the
    // metadata of the folded target is reached).
    assert_eq!(seen[0].source.size, Some(5));
    assert_eq!(seen[0].dest.size, Some(2));
}

// -----------------------------------------------------------------------
// Conflict resolution: Cancel
// -----------------------------------------------------------------------
#[test]
fn test_cross_fs_copy_conflict_cancel() {
    // When a same-named file exists at the copy destination and Cancel is chosen,
    // OperationCancelled is returned
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\src\\file.txt");
    src.set_read_data(file_path.clone(), b"data".to_vec());

    let dest_inner = Arc::new(MockFileSystem::new(vec!["C:\\dest\\file.txt"]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

    let result = run_cross_fs_copy(
        vec![file_path],
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        OverwriteChoice::Cancel,
    );
    assert!(matches!(result, Err(AppError::OperationCancelled)));
}

// -----------------------------------------------------------------------
// Error propagation: source read failure
// -----------------------------------------------------------------------
#[test]
fn test_cross_fs_copy_src_read_failure() {
    // When open_read fails (read_data is not set), the error propagates
    let src = MockFileSystem::new(vec![]);
    // read_data is intentionally not set -> open_read returns Err
    let file_path = PathBuf::from("C:\\src\\missing.txt");

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

    let result = run_cross_fs_copy(
        vec![file_path],
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        OverwriteChoice::Overwrite,
    );
    assert!(result.is_err());
}

// -----------------------------------------------------------------------
// Error propagation: failure to open the write target
// -----------------------------------------------------------------------
#[test]
fn test_cross_fs_copy_dest_write_failure() {
    // When open_write fails (open_write_fail = true), the error propagates
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\src\\file.txt");
    src.set_read_data(file_path.clone(), b"data".to_vec());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    *dest_inner.open_write_fail.lock().unwrap() = true;

    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

    let result = run_cross_fs_copy(
        vec![file_path],
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        OverwriteChoice::Overwrite,
    );
    assert!(result.is_err());
}

// -----------------------------------------------------------------------
// Cross-FS move: copy succeeds, deletion fails
// -----------------------------------------------------------------------
#[test]
fn test_cross_fs_move_copy_ok_delete_fails() {
    // When a cross-FS move succeeds in copying but deleting the original file fails, Err is
    // notified to JobManager's completion
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\src\\file.txt");
    src.set_read_data(file_path.clone(), b"content".to_vec());
    // Make an error occur on deletion
    src.set_error(file_path.clone(), "delete denied".to_string());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner));

    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_move_items(
        TransferSource::all_from(vec![file_path], Vec::new(), &src_fs),
        PathBuf::from("C:\\dest"),
        dest_fs,
        None,
        Default::default(),
    );

    notifier.wait_for_completion(file_op::MOVE_ITEMS);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(
        completions[0].1.is_err(),
        "delete failure should propagate as Err"
    );
}

// -----------------------------------------------------------------------
// Read-only destination: request_copy_items
// -----------------------------------------------------------------------
#[test]
fn test_request_copy_readonly_dest() {
    // Trying to copy to an FS whose as_writable() returns None notifies Err
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\src\\file.txt");
    src.set_read_data(file_path.clone(), b"data".to_vec());

    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])));

    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_copy_items(
        TransferSource::all_from(vec![file_path], Vec::new(), &src_fs),
        PathBuf::from("C:\\dest"),
        dest_fs,
        None,
        Default::default(),
    );

    notifier.wait_for_completion(file_op::COPY_ITEMS);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(
        completions[0].1.is_err(),
        "copy to read-only FS should fail"
    );
}

// -----------------------------------------------------------------------
// Read-only destination: request_move_items
// -----------------------------------------------------------------------
#[test]
fn test_request_move_readonly_dest() {
    // Trying to move to an FS whose as_writable() returns None notifies Err
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\src\\file.txt");
    src.set_read_data(file_path.clone(), b"data".to_vec());

    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])));

    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_move_items(
        TransferSource::all_from(vec![file_path], Vec::new(), &src_fs),
        PathBuf::from("C:\\dest"),
        dest_fs,
        None,
        Default::default(),
    );

    notifier.wait_for_completion(file_op::MOVE_ITEMS);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(
        completions[0].1.is_err(),
        "move to read-only FS should fail"
    );
}

// -----------------------------------------------------------------------
// Unattended mode (#1448): the job passes the configured policy to the resolver
// -----------------------------------------------------------------------

/// A delegate that counts how many times it was asked. It returns a **choice that changes the
/// result if asked** (`Cancel`), so both "was not called" and "acted according to the policy"
/// fail at the same time.
struct CountingDelegate(std::sync::atomic::AtomicUsize);

impl crate::domain::job_ui::JobUiDelegate for CountingDelegate {
    fn ask_overwrite(
        &self,
        _conflict: &crate::domain::job_ui::ConflictInfo,
        _multiple: bool,
    ) -> OverwriteChoice {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        OverwriteChoice::Cancel
    }
}

/// Runs a job that carries one conflicting item across FSs, with the given policy.
///
/// It returns `(result, number of times asked, call history of the destination FS)`.
fn run_unattended_transfer(
    is_move: bool,
    policy: Option<crate::domain::job_ui::UnattendedPolicy>,
) -> (Result<(), AppError>, usize, Vec<CallLog>) {
    run_unattended_transfer_timed(is_move, policy, None)
}

/// The same as above, but able to be given the modification times of both sides (`(source,
/// destination)`). `None` means "an FS where neither has a time", the default of
/// `MockFileSystem`.
fn run_unattended_transfer_timed(
    is_move: bool,
    policy: Option<crate::domain::job_ui::UnattendedPolicy>,
    times: Option<(std::time::SystemTime, std::time::SystemTime)>,
) -> (Result<(), AppError>, usize, Vec<CallLog>) {
    use super::super::{CopyJob, FileJob, JobContext, MoveJob};
    use crate::domain::file_system::ProgressInfo;

    let mut src = MockFileSystem::new(vec![]);
    let mut dest = MockFileSystem::new(vec!["C:\\dest\\file.txt"]);
    if let Some((src_time, dest_time)) = times {
        src = src.item_last_modified(src_time);
        dest = dest.item_last_modified(dest_time);
    }
    let file_path = PathBuf::from("C:\\src\\file.txt");
    src.set_read_data(file_path.clone(), b"hello".to_vec());

    let dest_inner = Arc::new(dest);
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

    let items = TransferSource::all_from(vec![file_path], Vec::new(), &src_fs);
    let dest = PathBuf::from("C:\\dest");
    let job: Box<dyn FileJob> = if is_move {
        Box::new(MoveJob {
            probe_sources: Vec::new(),
            verify: false,
            items,
            dest,
            dest_fs,
            hwnd: None,
            acl: Default::default(),
            preserve_dir_timestamps: false,
            unattended: policy,
            timestamp_tolerance: Default::default(),
        })
    } else {
        Box::new(CopyJob {
            probe_sources: Vec::new(),
            items,
            dest,
            dest_fs,
            hwnd: None,
            acl: Default::default(),
            preserve_dir_timestamps: false,
            unattended: policy,
            timestamp_tolerance: Default::default(),
            verify: false,
        })
    };

    let progress = |_: ProgressInfo| {};
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let ui = CountingDelegate(std::sync::atomic::AtomicUsize::new(0));
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui as &dyn crate::domain::job_ui::JobUiDelegate,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let result = job.execute(&ctx);
    let asked = ui.0.load(std::sync::atomic::Ordering::Relaxed);
    let calls = dest_inner.get_calls();
    (result, asked, calls)
}

/// If a policy is configured, neither copy nor move **ever asks the delegate** (#1448).
///
/// Both `CopyJob` and `MoveJob` are checked because there are 2 lines that create the resolver —
/// even if only one is left as `ConflictResolver::new`, the other's test stays green.
#[test]
fn an_unattended_job_never_asks_the_delegate() {
    use crate::domain::job_ui::UnattendedPolicy;

    for is_move in [false, true] {
        for policy in [
            UnattendedPolicy::Overwrite,
            UnattendedPolicy::Skip,
            UnattendedPolicy::KeepBoth,
            UnattendedPolicy::KeepNewer,
        ] {
            let (result, asked, _) = run_unattended_transfer(is_move, Some(policy));
            assert_eq!(asked, 0, "is_move={is_move} {policy:?}: it is asking");
            assert!(result.is_ok(), "is_move={is_move} {policy:?}: {result:?}");
        }
    }
}

/// What happens at the destination differs per policy (#1448). "Does not ask" alone would miss
/// an implementation that folded every policy into the same single behavior.
#[test]
fn each_policy_reaches_the_destination_differently() {
    use crate::domain::job_ui::UnattendedPolicy;

    // Overwrite: writes the conflicting name as is.
    let (_, _, calls) = run_unattended_transfer(false, Some(UnattendedPolicy::Overwrite));
    assert_eq!(
        open_write_paths(&calls),
        vec![PathBuf::from("C:\\dest\\file.txt")]
    );

    // Skip: writes nothing.
    let (_, _, calls) = run_unattended_transfer(false, Some(UnattendedPolicy::Skip));
    assert!(open_write_paths(&calls).is_empty(), "wrote despite Skip");

    // Keep both: writes to a unique name (the `~1` of #801).
    let (_, _, calls) = run_unattended_transfer(false, Some(UnattendedPolicy::KeepBoth));
    assert_eq!(
        open_write_paths(&calls),
        vec![PathBuf::from("C:\\dest\\file~1.txt")]
    );

    // Keep the newer one: neither side of the mock has a modification time, so the side that does
    // not break the existing one = skip.
    let (_, _, calls) = run_unattended_transfer(false, Some(UnattendedPolicy::KeepNewer));
    assert!(
        open_write_paths(&calls).is_empty(),
        "overwrote although the times are unknown"
    );
}

/// "Keep the newer one" branches by **actually looking at both sides' modification times**
/// (#1448).
///
/// If `ConflictResolver::needs_conflict_info()` falls to `false` like the other policies, the FS
/// passes `ConflictInfo::named`, both sides' times become `None`, and the policy silently turns
/// into skipping everything. **A test that looks only at the predicate cannot catch this
/// consequence**, so it is measured by what happened at the destination.
#[test]
fn keep_newer_reads_the_timestamps_that_reach_the_resolver() {
    use crate::domain::job_ui::UnattendedPolicy;

    let day = std::time::Duration::from_secs(24 * 60 * 60);
    let now = std::time::SystemTime::now();

    // The source is newer -> overwrite (writes to the conflicting name as is).
    let (_, _, calls) = run_unattended_transfer_timed(
        false,
        Some(UnattendedPolicy::KeepNewer),
        Some((now, now - day)),
    );
    assert_eq!(
        open_write_paths(&calls),
        vec![PathBuf::from("C:\\dest\\file.txt")],
        "did not write although the source is newer"
    );

    // The destination is newer -> skip (does not write even under another name).
    let (_, _, calls) = run_unattended_transfer_timed(
        false,
        Some(UnattendedPolicy::KeepNewer),
        Some((now - day, now)),
    );
    assert!(
        open_write_paths(&calls).is_empty(),
        "wrote although the destination is newer"
    );
}

/// A job with no policy (the default) asks as before.
///
/// If this falls to the not-asking side, conflicts of users who have not touched the settings
/// would be silently handled.
#[test]
fn a_job_without_a_policy_still_asks() {
    let (result, asked, _) = run_unattended_transfer(false, None);
    assert_eq!(asked, 1, "the default should ask at the 1st item");
    // `CountingDelegate` returns `Cancel`, so the fact that it asked shows up in the result too.
    assert!(
        result.is_err(),
        "the cancellation did not propagate: {result:?}"
    );
}

/// The tolerance the job holds reaches the dialog (delegate) through the resolver (#1485).
///
/// `CopyJob` / `MoveJob` are just an intermediate layer that receives the value and passes it to
/// `for_policy`; even if the destination is rewritten to `Default::default()`, not a single
/// other test fails. **The arrived value itself** is checked because, if measured by how the
/// mark appears, "forgot to carry it" and "a tolerance setting of 2 seconds" cannot be told
/// apart.
#[test]
fn a_jobs_timestamp_tolerance_reaches_the_dialog() {
    use super::super::{CopyJob, FileJob, JobContext, MoveJob};
    use crate::domain::file_system::ProgressInfo;
    use crate::domain::timestamp_tolerance::TimestampTolerance;

    let tolerance = TimestampTolerance::from_secs(3600);
    for is_move in [false, true] {
        let src = MockFileSystem::new(vec![]);
        let file_path = PathBuf::from(r"C:\src\file.txt");
        src.set_read_data(file_path.clone(), b"hello".to_vec());
        let dest_inner = Arc::new(MockFileSystem::new(vec![r"C:\dest\file.txt"]));
        let src_fs: Arc<dyn FileSystem> = Arc::new(src);
        let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner));

        let items = TransferSource::all_from(vec![file_path], Vec::new(), &src_fs);
        let dest = PathBuf::from(r"C:\dest");
        let job: Box<dyn FileJob> = if is_move {
            Box::new(MoveJob {
                probe_sources: Vec::new(),
                verify: false,
                items,
                dest,
                dest_fs,
                hwnd: None,
                acl: Default::default(),
                preserve_dir_timestamps: false,
                unattended: None,
                timestamp_tolerance: tolerance,
            })
        } else {
            Box::new(CopyJob {
                probe_sources: Vec::new(),
                items,
                dest,
                dest_fs,
                hwnd: None,
                acl: Default::default(),
                preserve_dir_timestamps: false,
                unattended: None,
                timestamp_tolerance: tolerance,
                verify: false,
            })
        };

        let ui = RecordingDelegate {
            choice: OverwriteChoice::Skip,
            seen: std::sync::Mutex::new(Vec::new()),
        };
        let progress = |_: ProgressInfo| {};
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let ctx = JobContext {
            job_id: crate::application::job_manager::JobId::from_raw(0),
            progress: &progress,
            cancellation_token: &cancel,
            ui: &ui as &dyn crate::domain::job_ui::JobUiDelegate,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        let _ = job.execute(&ctx);

        let seen = ui.seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "is_move={is_move}: it did not ask");
        assert_eq!(
            seen[0].timestamp_tolerance, tolerance,
            "is_move={is_move}: the tolerance did not arrive"
        );
    }
}

/// #3375: a file the destination cannot hold is refused **before the source is read** and before
/// anything is created at the destination; it is listed as failed with the dedicated reason and
/// the rest of the transfer as not attempted.
///
/// Fails when: the `check_fits` call moves behind `open_read` (the source `OpenRead` appears for
/// the refused file), moves behind `create_file` / `open_write`, or is not called (the refused
/// file is written, so no `Failed` row appears).
#[test]
fn test_cross_fs_copy_refuses_too_large_file_before_reading_source() {
    let src = MockFileSystem::new(vec![]);
    let ok = PathBuf::from("C:\\src\\a.txt");
    let big = PathBuf::from("C:\\src\\big.bin");
    let rest = PathBuf::from("C:\\src\\c.txt");
    for p in [&ok, &big, &rest] {
        src.set_read_data(p.clone(), b"data".to_vec());
    }
    let src = Arc::new(src);
    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    dest_inner
        .too_large_names
        .lock()
        .unwrap()
        .push("big.bin".to_string());
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, true);
    let (_outcomes, unfinished, result) = cross_fs_copy_items(
        vec![ok.clone(), big.clone(), rest.clone()],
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

    assert!(
        result.is_err(),
        "the refusal stops the transfer (fail-fast)"
    );
    assert!(
        !src.get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::OpenRead(p) if *p == big)),
        "the refused file must not be opened on the source side"
    );
    let dest_calls = dest_inner.get_calls();
    assert_eq!(
        open_write_paths(&dest_calls),
        vec![PathBuf::from("C:\\dest\\a.txt")],
        "only the file before the refused one is written"
    );
    assert!(
        !dest_calls
            .iter()
            .any(|c| matches!(c, CallLog::CreateFile(_, n) if n == "big.bin")),
        "nothing is created for the refused file"
    );
    let failed: Vec<_> = unfinished
        .iter()
        .filter(|u| {
            matches!(
                &u.kind,
                crate::domain::file_system::UnfinishedKind::Failed {
                    detail: crate::domain::file_system::FailureDetail::Localized {
                        key: "error-file-too-large-for-fs",
                        ..
                    }
                }
            )
        })
        .map(|u| u.src.clone())
        .collect();
    assert_eq!(failed, vec![big]);
    assert!(unfinished.iter().any(|u| u.src == rest
        && matches!(
            u.kind,
            crate::domain::file_system::UnfinishedKind::NotAttempted
        )));
}
