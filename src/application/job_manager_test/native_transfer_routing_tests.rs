//! Routing tests for native transfer / streaming (Issue #456).
//!
//! `CopyJob` uses the native `copy_items` only when "the same instance and
//! `supports_native_transfer()`", and otherwise falls back to `cross_fs_copy_items` (streaming).
//! Here we verify, with the `MockFileSystem` call log, that even for the same instance, when
//! `supports_native_transfer()` is false it flows to streaming (and that with the default true the
//! native route is kept = no regression).

use super::super::{CopyJob, FileJob, JobContext};
use crate::domain::error::AppError;
use crate::domain::file_system::{
    FileItem, FileSystem, ProgressInfo, TransferDest, TransferSource, TrashedItem,
    WritableFileSystem,
};
use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, MockDelegatingFs, MockFileSystem};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

/// An FS that delegates everything to `MockFileSystem` while overriding only
/// `supports_native_transfer()` to false.
struct NoNativeFs(MockFileSystem);

impl FileSystem for NoNativeFs {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.0.list_directory(path, sink, cancel)
    }
    fn exists(&self, path: &Path) -> bool {
        self.0.exists(path)
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.0.list_drives()
    }
    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.0.get_item(path)
    }
    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.0.open_read(path)
    }
    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }
}

impl WritableFileSystem for NoNativeFs {
    fn supports_native_transfer(&self) -> bool {
        false
    }
    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.0.create_dir(parent_path, name, owner)
    }
    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.0.create_file(parent_path, base_name, owner)
    }
    fn rename(&self, target: &Path, new_name: &str, owner: Option<isize>) -> Result<(), AppError> {
        self.0.rename(target, new_name, owner)
    }
    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        self.0.delete_items(paths, names, owner, progress, cancel)
    }
    fn copy_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut ConflictResolver,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        self.0.copy_items(
            srcs, names, dest_names, dest, owner, conflict, progress, cancel,
        )
    }
    fn move_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut ConflictResolver,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        self.0.move_items(
            srcs, names, dest_names, dest, owner, conflict, progress, cancel,
        )
    }
    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        owner: Option<isize>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        self.0
            .duplicate_item(src, dest_dir, new_name, owner, cancellation_token)
    }
    fn update_timestamps(
        &self,
        path: &Path,
        created: Option<SystemTime>,
        modified: Option<SystemTime>,
        accessed: Option<SystemTime>,
        owner: Option<isize>,
    ) -> Result<(), AppError> {
        self.0
            .update_timestamps(path, created, modified, accessed, owner)
    }
    fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
        self.0.set_attributes(path, attributes)
    }
    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        self.0
            .open_write(path, size_hint, progress_callback, cancellation_token)
    }
}

/// Assembles and runs one `CopyJob`.
fn run_copy(
    src_fs: Arc<dyn FileSystem>,
    dest_fs: Arc<dyn FileSystem>,
    src: PathBuf,
    dest_dir: PathBuf,
) -> Result<(), AppError> {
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
    let job = CopyJob {
        probe_sources: Vec::new(),
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: TransferSource::all_from(vec![src], Vec::new(), &src_fs),
        dest: dest_dir,
        dest_fs,
        hwnd: None,
        verify: false,
    };
    job.execute(&ctx)
}

#[test]
fn same_instance_without_native_transfer_uses_streaming() {
    let inner = MockFileSystem::new(vec![]);
    let src = PathBuf::from("C:\\src\\hello.txt");
    inner.set_read_data(src.clone(), b"hello".to_vec());

    let calls = inner.calls.clone();
    let fs: Arc<dyn FileSystem> = Arc::new(NoNativeFs(inner));

    // src and dest are the same instance, but supports_native_transfer() == false.
    let res = run_copy(fs.clone(), fs.clone(), src, PathBuf::from("C:\\dest"));
    assert!(res.is_ok(), "streaming copy failed: {:?}", res);

    let log = calls.lock().unwrap();
    assert!(
        log.iter().any(|c| matches!(c, CallLog::OpenWrite(..))),
        "on the streaming route open_write should be called: {:?}",
        *log
    );
    assert!(
        !log.iter().any(|c| matches!(c, CallLog::CopyItems(_, _))),
        "native copy_items should not be called: {:?}",
        *log
    );
}

/// A transfer whose source is search results (`search://`) is also routed to the native transfer if
/// the base is the same as the destination (#1763).
///
/// The `SearchFileSystem` held by a pane is a wrapper that delegates capabilities to the base FS,
/// and what actually runs `copy_items` is the base itself. Nevertheless, identity was answered by
/// the wrapper's address, so **even local → local went through the streaming route**. As a result,
/// the app's own overwrite confirmation appeared instead of "the standard Windows conflict dialog
/// when the OS shell transfer completes the work" that `docs/dev/specs/operations/commands.md`
/// prescribes — a discrepancy.
#[test]
fn a_search_sourced_transfer_onto_its_own_base_uses_native() {
    let inner = MockFileSystem::new(vec![]);
    let calls = inner.calls.clone();
    let base: Arc<dyn FileSystem> = Arc::new(inner);
    let search: Arc<dyn FileSystem> = Arc::new(MockDelegatingFs::new(base.clone()));

    let src = PathBuf::from("C:\\src\\hello.txt");
    let res = run_copy(search, base, src, PathBuf::from("C:\\dest"));
    assert!(res.is_ok(), "native copy failed: {:?}", res);

    let log = calls.lock().unwrap();
    assert!(
        log.iter().any(|c| matches!(c, CallLog::CopyItems(_, _))),
        "if the search base is the same as the destination copy_items should be called: {:?}",
        *log
    );
    assert!(
        !log.iter().any(|c| matches!(c, CallLog::OpenWrite(..))),
        "on the native route open_write should not be called: {:?}",
        *log
    );
}

/// Only the delegation layer is peeled off — **if the base differs, it is streaming as before**
/// (#1763).
///
/// Carrying from a search rooted at the Recycle Bin or at the cloud to another FS falls under this.
/// If this loosens, a server-side copy would be attempted between different accounts (an accident
/// that `is_same_filesystem` prevents).
#[test]
fn a_search_over_another_base_still_streams() {
    let src_inner = MockFileSystem::new(vec![]);
    let src = PathBuf::from("C:\\src\\hello.txt");
    src_inner.set_read_data(src.clone(), b"hello".to_vec());
    let src_calls = src_inner.calls.clone();
    let other_base: Arc<dyn FileSystem> = Arc::new(src_inner);
    let search: Arc<dyn FileSystem> = Arc::new(MockDelegatingFs::new(other_base));

    let dest_inner = MockFileSystem::new(vec![]);
    let dest_calls = dest_inner.calls.clone();
    let dest: Arc<dyn FileSystem> = Arc::new(dest_inner);

    let res = run_copy(search, dest, src, PathBuf::from("C:\\dest"));
    assert!(res.is_ok(), "streaming copy failed: {:?}", res);

    assert!(
        dest_calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| matches!(c, CallLog::OpenWrite(..))),
        "if the base differs it should be the streaming route: {:?}",
        *dest_calls.lock().unwrap()
    );
    assert!(
        !src_calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| matches!(c, CallLog::CopyItems(_, _))),
        "native copy_items should not be called: {:?}",
        *src_calls.lock().unwrap()
    );
}

/// The default implementation of `WritableFileSystem::remove_empty_dir` (#2029) returns "not
/// supported" = `Ok(Unsupported)` unless overridden. `NoNativeFs` is used as an example of an FS
/// that does not override this method.
///
/// Fails when: the default returns `Err` (merely being unsupported is treated as a failure) /
/// returns `Ok(Removed)` (claims to have "deleted" although it did nothing).
#[test]
fn the_default_remove_empty_dir_does_nothing() {
    let fs = NoNativeFs(MockFileSystem::new(vec![]));
    let result = fs.remove_empty_dir(Path::new("C:\\proj\\img"));
    assert_eq!(
        result.expect("the default implementation does not return Err"),
        crate::domain::file_system::EmptyDirRemoval::Unsupported
    );
}

#[test]
fn same_instance_with_native_transfer_uses_native() {
    // The same instance with the default (supports_native_transfer() == true) keeps native transfer
    // (regression guard).
    let inner = MockFileSystem::new(vec![]);
    let calls = inner.calls.clone();
    let fs: Arc<dyn FileSystem> = Arc::new(inner);

    let src = PathBuf::from("C:\\src\\hello.txt");
    let res = run_copy(fs.clone(), fs.clone(), src, PathBuf::from("C:\\dest"));
    assert!(res.is_ok(), "native copy failed: {:?}", res);

    let log = calls.lock().unwrap();
    assert!(
        log.iter().any(|c| matches!(c, CallLog::CopyItems(_, _))),
        "for the same instance with native support copy_items should be called: {:?}",
        *log
    );
    assert!(
        !log.iter().any(|c| matches!(c, CallLog::OpenWrite(..))),
        "on the native route open_write should not be called: {:?}",
        *log
    );
}
