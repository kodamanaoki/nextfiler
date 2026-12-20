//! Verification of cross-FS copy to an ID-based destination FS (equivalent to Google Drive).
//!
//! On an FS that has no hierarchical paths and identifies items by an opaque file_id, a
//! synthesized path (`{parent}/{name}`) becomes an invalid id. Through the capabilities
//! `requires_create_before_write` / `resolve_existing` / the real-id return value of
//! `create_dir`, this confirms that `create_file` -> `open_write(real id)` and the propagation of
//! the parent through nesting work correctly.

use super::super::cross_fs_copy_items;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    FileItem, FileSystem, FileType, ProgressInfo, TransferDest, TrashedItem, WritableFileSystem,
};
use crate::domain::job_ui::ConflictResolver;
use crate::domain::job_ui::OverwriteChoice;
use crate::tests::mocks::file_system_mock::CallLog;
use crate::tests::mocks::{FixedChoiceDelegate, MockFileSystem};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// A mock imitating an ID-based destination FS equivalent to Google Drive.
///
/// - `requires_create_before_write()` = true (the entity is created before writing).
/// - `create_dir` / `create_file` return a **new real id** (`ID::{name}`) rather than the input
///   path.
/// - `resolve_existing` resolves an existing item with a name -> real id map.
/// - Logging and writing are delegated to the inner `MockFileSystem`.
pub(super) struct GdMockFs {
    inner: Arc<MockFileSystem>,
    /// Name -> real id of an existing item. `resolve_existing` looks this up.
    existing: Mutex<HashMap<String, PathBuf>>,
    /// Name -> real id of a file that `resolve_existing` does not answer with, because a folder of
    /// the same name comes first.
    file_behind_folder: Mutex<HashMap<String, PathBuf>>,
}

impl GdMockFs {
    pub(super) fn new(inner: Arc<MockFileSystem>) -> Self {
        Self {
            inner,
            existing: Mutex::new(HashMap::new()),
            file_behind_folder: Mutex::new(HashMap::new()),
        }
    }

    pub(super) fn with_file_behind_folder(self, name: &str, id: &str) -> Self {
        self.file_behind_folder
            .lock()
            .unwrap()
            .insert(name.to_string(), PathBuf::from(id));
        self
    }

    pub(super) fn with_existing(self, name: &str, id: &str) -> Self {
        self.existing
            .lock()
            .unwrap()
            .insert(name.to_string(), PathBuf::from(id));
        self
    }
}

impl FileSystem for GdMockFs {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.inner.list_directory(path, sink, cancel)
    }
    fn exists(&self, path: &Path) -> bool {
        self.inner.exists(path)
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.inner.list_drives()
    }
    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.inner.get_item(path)
    }
    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.inner.open_read(path)
    }
    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }
}

impl WritableFileSystem for GdMockFs {
    fn create_dir_impl(
        &self,
        path: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let _ = self.inner.create_dir(path, name, owner); // delegated for logging
        // The real id is built from the **name that was passed** (#1855). If it were split back
        // with `path.file_name()`, the mock could not reproduce the behavior of a flat-id kind
        // (Google Drive) whose names contain `/`.
        Ok(PathBuf::from(format!("ID::{name}")))
    }
    fn create_file(
        &self,
        dir: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let _ = self.inner.create_file(dir, name, owner); // delegated for logging
        Ok(PathBuf::from(format!("ID::{name}")))
    }
    fn requires_create_before_write(&self) -> bool {
        true
    }
    fn resolve_existing(&self, _dir: &Path, name: &str) -> Result<Option<PathBuf>, AppError> {
        Ok(self.existing.lock().unwrap().get(name).cloned())
    }
    fn resolve_existing_file(&self, _dir: &Path, name: &str) -> Result<Option<PathBuf>, AppError> {
        Ok(self.file_behind_folder.lock().unwrap().get(name).cloned())
    }
    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        self.inner
            .open_write(path, size_hint, progress_callback, cancellation_token)
    }

    // ─── The rest is unused by the tests. Delegate to the inner mock ───
    fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
        self.inner.set_attributes(path, attributes)
    }
    fn rename(&self, target: &Path, new_name: &str, owner: Option<isize>) -> Result<(), AppError> {
        self.inner.rename(target, new_name, owner)
    }
    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        self.inner
            .delete_items(paths, names, owner, progress, cancel)
    }
    fn copy_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        self.inner.copy_items(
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
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        self.inner.move_items(
            srcs, names, dest_names, dest, owner, conflict, progress, cancel,
        )
    }
    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        owner: Option<isize>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        self.inner
            .duplicate_item(src, dest_dir, new_name, owner, cancellation_token)
    }
    fn update_timestamps(
        &self,
        path: &Path,
        created: Option<std::time::SystemTime>,
        modified: Option<std::time::SystemTime>,
        accessed: Option<std::time::SystemTime>,
        owner: Option<isize>,
    ) -> Result<(), AppError> {
        self.inner
            .update_timestamps(path, created, modified, accessed, owner)
    }
    /// The capability declaration also passes through the inner mock's as is (Google Drive is
    /// `ModifiedOnly`, #939). If this were left at the default `None`, the restoration of folder
    /// modification times (#1486) would silently slip through as "the destination does not
    /// accept it", and nothing would be verified.
    fn timestamp_change_support(&self) -> crate::domain::file_system::TimestampSupport {
        self.inner.timestamp_change_support()
    }
}

fn no_op_progress(_: ProgressInfo) {}

/// For tests: always calls `cross_fs_copy_items` with Overwrite, discards the outcomes, and
/// returns the Result.
fn run_gd_copy(
    srcs: Vec<PathBuf>,
    src_fs: Arc<dyn FileSystem>,
    dest_dir: PathBuf,
    dest_fs: Arc<dyn FileSystem>,
) -> Result<(), AppError> {
    run_gd_copy_with(srcs, src_fs, dest_dir, dest_fs, false)
}

/// A version of [`run_gd_copy`] with folder modification time preservation (#1486).
fn run_gd_copy_preserving_dir_times(
    srcs: Vec<PathBuf>,
    src_fs: Arc<dyn FileSystem>,
    dest_dir: PathBuf,
    dest_fs: Arc<dyn FileSystem>,
) -> Result<(), AppError> {
    run_gd_copy_with(srcs, src_fs, dest_dir, dest_fs, true)
}

/// A version of [`run_gd_copy`] whose choice on a conflict can be swapped (#1878).
fn run_gd_copy_choosing(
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
        &no_op_progress,
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    result
}

fn run_gd_copy_with(
    srcs: Vec<PathBuf>,
    src_fs: Arc<dyn FileSystem>,
    dest_dir: PathBuf,
    dest_fs: Arc<dyn FileSystem>,
    preserve_dir_timestamps: bool,
) -> Result<(), AppError> {
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, srcs.len() > 1);
    let (_outcomes, _unfinished, result) = cross_fs_copy_items(
        srcs,
        None,
        None,
        src_fs,
        dest_dir,
        dest_fs,
        &no_op_progress,
        None,
        &mut conflict,
        preserve_dir_timestamps,
        None,
        None,
    );
    result
}

fn open_write_paths(calls: &[CallLog]) -> Vec<PathBuf> {
    calls
        .iter()
        .filter_map(|c| match c {
            CallLog::OpenWrite(p, _) => Some(p.clone()),
            _ => None,
        })
        .collect()
}

/// Where `create_dir` went to create (the spelling with `(parent, name)` joined).
fn create_dir_paths(calls: &[CallLog]) -> Vec<PathBuf> {
    calls
        .iter()
        .filter_map(|c| match c {
            CallLog::CreateDir(p, n) => Some(crate::domain::fs_boundary_path::join_child(p, n)),
            _ => None,
        })
        .collect()
}

/// The `(parent, name)` pairs themselves that were passed to `create_dir` (#1855). With the
/// joined spelling, how a name containing a separator got split cannot be seen.
fn create_dir_calls(calls: &[CallLog]) -> Vec<(PathBuf, String)> {
    calls
        .iter()
        .filter_map(|c| match c {
            CallLog::CreateDir(p, n) => Some((p.clone(), n.clone())),
            _ => None,
        })
        .collect()
}

fn create_file_calls(calls: &[CallLog]) -> Vec<(PathBuf, String)> {
    calls
        .iter()
        .filter_map(|c| match c {
            CallLog::CreateFile(dir, name) => Some((dir.clone(), name.clone())),
            _ => None,
        })
        .collect()
}

// -------------------------------------------------------------------------
// Test 1: Local → ID-based destination (a single file)
// Verifies that open_write(real id) happens after obtaining the real id with create_file.
// open_write must not be done to a synthesized path (the cause of the 404 in #447).
// -------------------------------------------------------------------------
#[test]
fn test_local_to_id_based_file_copy() {
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\local\\doc.txt");
    let content = b"id-based upload".to_vec();
    src.set_read_data(file_path.clone(), content.clone());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(GdMockFs::new(dest_inner.clone()));

    // The destination folder is an opaque file_id
    let dest_dir = PathBuf::from("FOLDER_ROOT");

    let result = run_gd_copy(vec![file_path], src_fs, dest_dir, dest_fs);
    assert!(result.is_ok(), "copy failed: {:?}", result);

    let calls = dest_inner.get_calls();

    // create_file is called directly under the destination folder id
    assert_eq!(
        create_file_calls(&calls),
        vec![(PathBuf::from("FOLDER_ROOT"), "doc.txt".to_string())],
        "create_file should be called with the destination folder id"
    );

    // open_write is done to the real id that create_file returned (not a synthesized path)
    let writes = open_write_paths(&calls);
    assert!(
        writes.contains(&PathBuf::from("ID::doc.txt")),
        "open_write should be done to the real id; got: {:?}",
        writes
    );
    assert!(
        !writes.contains(&PathBuf::from("FOLDER_ROOT\\doc.txt")),
        "open_write must not be done to a synthesized path; got: {:?}",
        writes
    );

    let written = dest_inner
        .get_write_data(&PathBuf::from("ID::doc.txt"))
        .expect("data should be written to the real id");
    assert_eq!(written, content);
}

// -------------------------------------------------------------------------
// Test 2: Local nested directories → ID-based destination
// Verifies that the real id returned by create_dir is propagated as the parent of the child.
// -------------------------------------------------------------------------
#[test]
fn test_local_to_id_based_nested_dir_copy() {
    let src = MockFileSystem::new(vec![]);

    let parent = PathBuf::from("C:\\src\\parent");
    let child = PathBuf::from("C:\\src\\parent\\child");
    let file = PathBuf::from("C:\\src\\parent\\child\\file.txt");
    let content = b"nested".to_vec();

    src.mark_as_dir(parent.clone());
    src.mark_as_dir(child.clone());
    src.set_directory_listing(
        parent.clone(),
        vec![FileItem::new(
            "child".to_string(),
            child.clone(),
            FileType::Directory,
            0,
            None,
            0,
        )],
    );
    src.set_directory_listing(
        child.clone(),
        vec![FileItem::new(
            "file.txt".to_string(),
            file.clone(),
            FileType::File,
            content.len() as u64,
            None,
            0,
        )],
    );
    src.set_read_data(file.clone(), content.clone());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(GdMockFs::new(dest_inner.clone()));

    let dest_dir = PathBuf::from("ROOT");

    let result = run_gd_copy(vec![parent], src_fs, dest_dir, dest_fs);
    assert!(result.is_ok(), "copy failed: {:?}", result);

    let calls = dest_inner.get_calls();
    let dirs = create_dir_paths(&calls);

    // parent is created directly under the destination folder id
    assert!(
        dirs.iter().any(|p| p.parent() == Some(Path::new("ROOT"))),
        "parent should be created directly under ROOT; got: {:?}",
        dirs
    );
    // child is created directly under parent's "real id" (ID::parent) (parent propagation)
    assert!(
        dirs.iter()
            .any(|p| p.parent() == Some(Path::new("ID::parent"))),
        "child should be created directly under parent's real id; got: {:?}",
        dirs
    );

    // file is create_file'd directly under child's "real id" (ID::child) (parent propagation)
    assert_eq!(
        create_file_calls(&calls),
        vec![(PathBuf::from("ID::child"), "file.txt".to_string())],
        "file should be create_file'd directly under child's real id"
    );

    // open_write is done to file's real id
    let writes = open_write_paths(&calls);
    assert!(
        writes.contains(&PathBuf::from("ID::file.txt")),
        "open_write should be done to file's real id; got: {:?}",
        writes
    );

    let written = dest_inner
        .get_write_data(&PathBuf::from("ID::file.txt"))
        .expect("data should be written to the real id");
    assert_eq!(written, content);
}

// -------------------------------------------------------------------------
// Test 2b: A folder whose name contains a separator → ID-based destination (#1855)
// The `(parent, name)` pair arrives as is, and what is below takes the container's real id as
// its parent.
// -------------------------------------------------------------------------

/// A cross-FS copy **passes `(parent, name)` to `create_dir` separately** (#1855).
///
/// When it was joined and then split back, a folder whose name contains `/` got split into
/// "name `b`, parent `FOLDER_ROOT/a`", which on a flat-id destination pointed at a parent id that
/// does not exist. The point is to look at `create_dir_calls` (the pairs before joining) here —
/// comparing joined ones, as `create_dir_paths` does, lets a mutation slip through, because
/// **even if it was split, joining it again gives back the same spelling**.
///
/// It also checks that the `create_file` below takes the container's real id (`ID::a/b`) as its
/// parent, because if the parent id breaks, what is below goes down with it.
#[test]
fn cross_fs_copy_passes_a_name_with_a_separator_unjoined() {
    let src = MockFileSystem::new(vec![]);

    let top = PathBuf::from("C:\\src");
    // A source path cannot hold a separator (Windows `Path`), so the separator is put in the
    // **name the listing returns**. The same shape as when an `a/b` created in Drive's Web UI is
    // enumerated.
    let dir = PathBuf::from("C:\\src\\a_b");
    let file = PathBuf::from("C:\\src\\a_b\\file.txt");
    let content = b"separator".to_vec();

    src.mark_as_dir(top.clone());
    src.mark_as_dir(dir.clone());
    src.set_item_name(dir.clone(), "a/b");
    src.set_directory_listing(
        top.clone(),
        vec![FileItem::new(
            "a/b".to_string(),
            dir.clone(),
            FileType::Directory,
            0,
            None,
            0,
        )],
    );
    src.set_directory_listing(
        dir.clone(),
        vec![FileItem::new(
            "file.txt".to_string(),
            file.clone(),
            FileType::File,
            content.len() as u64,
            None,
            0,
        )],
    );
    src.set_read_data(file.clone(), content.clone());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(GdMockFs::new(dest_inner.clone()));

    let result = run_gd_copy(vec![top], src_fs, PathBuf::from("FOLDER_ROOT"), dest_fs);
    assert!(result.is_ok(), "copy failed: {:?}", result);

    let calls = dest_inner.get_calls();
    assert_eq!(
        create_dir_calls(&calls),
        vec![
            (PathBuf::from("FOLDER_ROOT"), "src".to_string()),
            (PathBuf::from("ID::src"), "a/b".to_string()),
        ],
        "the `(parent id, name)` pair should arrive as is (not joined and split back)"
    );
    assert_eq!(
        create_file_calls(&calls),
        vec![(PathBuf::from("ID::a/b"), "file.txt".to_string())],
        "what is below should take the container's real id as its parent"
    );
}

// -------------------------------------------------------------------------
// Test 3: Overwriting a same-named existing item — resolve_existing does not create a duplicate
// open_write goes directly to the existing id, and create_file (a new id) is not called.
// -------------------------------------------------------------------------
#[test]
fn test_local_to_id_based_overwrite_no_duplicate() {
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\local\\dup.txt");
    let content = b"overwrite payload".to_vec();
    src.set_read_data(file_path.clone(), content.clone());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    // Existing file dup.txt → real id "EXISTING_ID"
    let dest_fs: Arc<dyn FileSystem> =
        Arc::new(GdMockFs::new(dest_inner.clone()).with_existing("dup.txt", "EXISTING_ID"));

    let dest_dir = PathBuf::from("ROOT");

    let result = run_gd_copy(vec![file_path], src_fs, dest_dir, dest_fs);
    assert!(result.is_ok(), "copy failed: {:?}", result);

    let calls = dest_inner.get_calls();

    // No new id is created (duplicate prevention)
    assert!(
        create_file_calls(&calls).is_empty(),
        "create_file must not be called on overwrite; got: {:?}",
        create_file_calls(&calls)
    );

    // Write directly to the existing id
    let writes = open_write_paths(&calls);
    assert_eq!(
        writes,
        vec![PathBuf::from("EXISTING_ID")],
        "open_write should be done exactly once to the existing id"
    );

    let written = dest_inner
        .get_write_data(&PathBuf::from("EXISTING_ID"))
        .expect("it should be overwritten at the existing id");
    assert_eq!(written, content);
}

/// Even on an ID-based destination, the modification times of the folders created can be
/// restored (#1486).
///
/// The write-back target must be the **real id that `create_dir` returned** (`ID::parent` /
/// `ID::child`). With the form that joins the relative segment list collected before the
/// transfer onto the destination (how the native route collects), it would become an **invalid
/// id** such as `ROOT/parent` here and would not reach the entity — which is why the streaming
/// route does the collection inside the loop.
#[test]
fn test_id_based_dest_restores_dir_times_on_real_ids() {
    let stamp = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    let src = MockFileSystem::new(vec![]).item_last_modified(stamp);

    let parent = PathBuf::from("C:\\src\\parent");
    let child = PathBuf::from("C:\\src\\parent\\child");

    src.mark_as_dir(parent.clone());
    src.mark_as_dir(child.clone());
    src.set_directory_listing(
        parent.clone(),
        vec![FileItem::new(
            "child".to_string(),
            child.clone(),
            FileType::Directory,
            0,
            Some(stamp),
            0,
        )],
    );
    src.set_directory_listing(child.clone(), vec![]);

    let dest_inner = Arc::new(
        MockFileSystem::new(vec![])
            .timestamp_support(crate::domain::file_system::TimestampSupport::ModifiedOnly),
    );
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(GdMockFs::new(dest_inner.clone()));

    let result =
        run_gd_copy_preserving_dir_times(vec![parent], src_fs, PathBuf::from("ROOT"), dest_fs);
    assert!(result.is_ok(), "copy failed: {:?}", result);

    let touched: Vec<PathBuf> = dest_inner
        .get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::UpdateTimestamps(p) => Some(p),
            _ => None,
        })
        .collect();
    // The deeper one comes first. Not a single synthesized path (`ROOT/parent`, etc.) may
    // appear.
    assert_eq!(
        touched,
        vec![PathBuf::from("ID::child"), PathBuf::from("ID::parent")],
        "should write back to the real ids, deeper one first; got: {:?}",
        touched
    );
}

/// On an ID-based destination, the **file's** modification time is also written to the real id
/// that `create_file` returned (#1827).
///
/// A synthesized path (`ROOT/a.txt`) is an invalid id on Google Drive, and writing to it does not
/// reach the entity — the same value as `open_write`'s destination must be used. If this splits,
/// the bytes land on the correct entity but only the time fails to arrive (and since it is best
/// effort, no error appears), which is the hardest form to notice.
///
/// The setting is off (preserving folders was not requested). This also checks at the same time
/// that the file side does not depend on the setting.
#[test]
fn test_id_based_dest_stamps_files_on_the_real_id() {
    let stamp = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    let src = MockFileSystem::new(vec![]).item_last_modified(stamp);

    let file = PathBuf::from("C:\\src\\a.txt");
    src.set_read_data(file.clone(), b"hello".to_vec());

    let dest_inner = Arc::new(
        MockFileSystem::new(vec![])
            .timestamp_support(crate::domain::file_system::TimestampSupport::ModifiedOnly),
    );
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(GdMockFs::new(dest_inner.clone()));

    let result = run_gd_copy(vec![file], src_fs, PathBuf::from("ROOT"), dest_fs);
    assert!(result.is_ok(), "copy failed: {:?}", result);

    let calls = dest_inner.get_calls();
    let touched: Vec<PathBuf> = calls
        .iter()
        .filter_map(|c| match c {
            CallLog::UpdateTimestamps(p) => Some(p.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        touched,
        vec![PathBuf::from("ID::a.txt")],
        "should write back to the real id; got: {:?}",
        touched
    );
    // It must be the same destination as the write. If they were separate values, the equality
    // above alone would not notice.
    let written_to: Vec<PathBuf> = calls
        .iter()
        .filter_map(|c| match c {
            CallLog::OpenWrite(p, _) => Some(p.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        written_to, touched,
        "the write target and the time's destination disagree"
    );
}

/// If the source cannot be opened, **no container is created** at the destination (#1878).
///
/// A flat-id kind (Box / Google Drive) needs a real id for `open_write`, so it creates the
/// write-target entity first. If that is placed before `open_read`, then when copying an **item
/// that has no body bytes**, such as Google Drive's native formats (#1868) or Box's `web_link`
/// (#1864), only a 0-byte file with the correct name remains at the destination — to the user it
/// looks like "the copy succeeded but the contents are empty", and the failure is not even
/// conveyed. #1864 stopped deferring `open_read` and made the failure come out before
/// `open_write`, but `create_file` is even earlier than that, so it was not reached (when the
/// destination is local, `open_write` is `File::create`, which comes after `open_read`, so
/// looking at that alone makes it appear fixed).
///
/// What is checked is that `create_file` is **never called**. "No write" (`open_write` called 0
/// times) is not enough — the container is completed by `create_file` alone.
#[test]
fn test_id_based_dest_creates_nothing_when_source_cannot_be_read() {
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\local\\native.gdoc");
    // An item with no body bytes. `read_data` is not set up.
    src.set_open_read_unsupported(file_path.clone());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(GdMockFs::new(dest_inner.clone()));

    let result = run_gd_copy(vec![file_path], src_fs, PathBuf::from("ROOT"), dest_fs);

    assert!(
        matches!(result, Err(AppError::Unsupported)),
        "the source's failure should propagate as is; got: {:?}",
        result
    );

    let calls = dest_inner.get_calls();
    assert!(
        create_file_calls(&calls).is_empty(),
        "a container must not be created for an unreadable item; got: {:?}",
        create_file_calls(&calls)
    );
    assert!(
        open_write_paths(&calls).is_empty(),
        "no write should happen either; got: {:?}",
        open_write_paths(&calls)
    );
}

/// No container is created on the route that takes another name with "Keep both" either
/// (#1878).
///
/// There are 2 call sites of `create_file` — the route with no conflict, and the route that
/// resolved a conflict with "Keep both" (#801) and numbered another name. **Branches that were
/// introduced as a pair are not necessarily tested as a pair**, so the numbered one is also
/// checked independently. Overwrite (`Overwrite`) uses the existing real id as is, so no new
/// container is added, and that contract is already pinned by
/// `test_local_to_id_based_overwrite_no_duplicate`.
#[test]
fn test_id_based_dest_creates_nothing_for_keep_both_when_source_cannot_be_read() {
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\local\\link.txt");
    src.set_open_read_unsupported(file_path.clone());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    // A same-named item exists at the destination = a conflict. The choice is "Keep both", so it
    // goes through the arm that creates a new one under the numbered other name.
    let dest_fs: Arc<dyn FileSystem> =
        Arc::new(GdMockFs::new(dest_inner.clone()).with_existing("link.txt", "EXISTING_ID"));

    let result = run_gd_copy_choosing(
        vec![file_path],
        src_fs,
        PathBuf::from("ROOT"),
        dest_fs,
        OverwriteChoice::KeepBoth,
    );

    assert!(
        matches!(result, Err(AppError::Unsupported)),
        "the source's failure should propagate as is; got: {:?}",
        result
    );

    let calls = dest_inner.get_calls();
    assert!(
        create_file_calls(&calls).is_empty(),
        "a container must not be created under another name either; got: {:?}",
        create_file_calls(&calls)
    );
    assert!(
        open_write_paths(&calls).is_empty(),
        "no write should happen either; got: {:?}",
        open_write_paths(&calls)
    );
}

/// A source tree holding `Top/a.txt` and `Top/S/b.txt` (#2531).
fn descendants_source_tree() -> MockFileSystem {
    let src = MockFileSystem::new(vec![]);
    let top = PathBuf::from("C:\\src\\Top");
    let sub = PathBuf::from("C:\\src\\Top\\S");
    let a = PathBuf::from("C:\\src\\Top\\a.txt");
    let b = PathBuf::from("C:\\src\\Top\\S\\b.txt");
    src.mark_as_dir(top.clone());
    src.mark_as_dir(sub.clone());
    src.set_directory_listing(
        top,
        vec![
            FileItem::new("a.txt".to_string(), a.clone(), FileType::File, 1, None, 0),
            FileItem::new(
                "S".to_string(),
                sub.clone(),
                FileType::Directory,
                0,
                None,
                0,
            ),
        ],
    );
    src.set_directory_listing(
        sub,
        vec![FileItem::new(
            "b.txt".to_string(),
            b.clone(),
            FileType::File,
            1,
            None,
            0,
        )],
    );
    src.set_read_data(a, b"a".to_vec());
    src.set_read_data(b, b"b".to_vec());
    src
}

fn copy_descendants_tree(
    src_fs: Arc<dyn FileSystem>,
    dest_fs: Arc<dyn FileSystem>,
) -> Vec<super::super::ItemOutcome> {
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let (outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![PathBuf::from("C:\\src\\Top")],
        None,
        None,
        src_fs,
        PathBuf::from("ROOT"),
        dest_fs,
        &no_op_progress,
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    assert!(result.is_ok(), "copy failed: {:?}", result);
    outcomes
}

fn landing(src: &str, dest: &str, rel: &[&str]) -> super::super::DescendantLanding {
    super::super::DescendantLanding {
        whole: false,
        src: PathBuf::from(src),
        dest: PathBuf::from(dest),
        rel_dir: rel.iter().map(|s| s.to_string()).collect(),
    }
}

fn sorted_by_src(
    mut v: Vec<super::super::DescendantLanding>,
) -> Vec<super::super::DescendantLanding> {
    v.sort_by(|x, y| x.src.cmp(&y.src));
    v
}

/// When carried to an ID-based destination, the source, the actual landing (real id) and the
/// `rel_dir` of each item below are recorded in the results (#2531). With flat IDs a child's
/// boundary path does not fall under its parent's and cannot be derived from the path.
/// Fails when: the items below are not recorded, a synthesized path is put in the landing, or
/// `rel_dir` is off.
#[test]
fn cross_fs_copy_records_descendants_when_an_end_is_id_based() {
    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(descendants_source_tree());
    let dest_fs: Arc<dyn FileSystem> = Arc::new(GdMockFs::new(dest_inner));

    let outcomes = copy_descendants_tree(src_fs, dest_fs);
    assert_eq!(outcomes.len(), 1);
    assert_eq!(
        sorted_by_src(outcomes[0].descendants.clone()),
        sorted_by_src(vec![
            landing("C:\\src\\Top\\S", "ID::S", &["Top"]),
            landing("C:\\src\\Top\\a.txt", "ID::a.txt", &["Top"]),
            landing("C:\\src\\Top\\S\\b.txt", "ID::b.txt", &["Top", "S"]),
        ]),
        "S / a.txt / b.txt should be recorded with their real-id landing and rel_dir"
    );
}

/// It records even when the source is ID-based and the destination is path-based (#2531). Either
/// end is enough for the decision.
#[test]
fn cross_fs_copy_records_descendants_when_only_the_source_is_id_based() {
    let src_fs: Arc<dyn FileSystem> = Arc::new(GdMockFs::new(Arc::new(descendants_source_tree())));
    let dest_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    let outcomes = copy_descendants_tree(src_fs, dest_fs);
    assert_eq!(
        outcomes[0].descendants.len(),
        3,
        "should record the 3 items below even when only the source is ID-based: {:?}",
        outcomes[0].descendants
    );
}

/// If both ends are path-based, the items below are not recorded (#2531). A child's key falls
/// under its parent's key and can be picked up by prefix, so unused pairs are not accumulated in
/// a transfer of tens of thousands of items. Fails when: it always records without the
/// decision.
#[test]
fn cross_fs_copy_does_not_record_descendants_between_path_based_fs() {
    let src_fs: Arc<dyn FileSystem> = Arc::new(descendants_source_tree());
    let dest_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    let outcomes = copy_descendants_tree(src_fs, dest_fs);
    assert_eq!(outcomes.len(), 1);
    assert!(
        matches!(
            outcomes[0].kind,
            super::super::ItemOutcomeKind::Copied { .. }
        ),
        "{:?}",
        outcomes[0].kind
    );
    assert!(
        outcomes[0].descendants.is_empty(),
        "should be empty between path-based ends: {:?}",
        outcomes[0].descendants
    );
}

/// `add_streaming` copies only the items below a `Copied` / `Converted` into `descendant_items`
/// (#2531). `CopiedPartial` leaves the source in place on Move, so it does not move the tags
/// either. Fails when: it copies without looking at the kind, or does not copy.
#[test]
fn add_streaming_carries_descendants_only_for_complete_transfers() {
    use super::super::{ItemOutcome, ItemOutcomeKind};
    let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
    let one = |src: &str| vec![landing(&format!("{src}/c"), "ID::c", &["Top"])];
    let outcomes = vec![
        ItemOutcome {
            src: PathBuf::from("gdrive://COPIED"),
            kind: ItemOutcomeKind::Copied {
                dest: PathBuf::from("C:\\d\\1"),
            },
            descendants: one("gdrive://COPIED"),
        },
        ItemOutcome {
            src: PathBuf::from("gdrive://CONVERTED"),
            kind: ItemOutcomeKind::Converted {
                dest: PathBuf::from("C:\\d\\2"),
            },
            descendants: one("gdrive://CONVERTED"),
        },
        ItemOutcome {
            src: PathBuf::from("gdrive://PARTIAL"),
            kind: ItemOutcomeKind::CopiedPartial {
                dest: PathBuf::from("C:\\d\\3"),
                merged: false,
                paired: true,
            },
            descendants: one("gdrive://PARTIAL"),
        },
        ItemOutcome {
            src: PathBuf::from("gdrive://EMPTY"),
            kind: ItemOutcomeKind::Copied {
                dest: PathBuf::from("C:\\d\\4"),
            },
            descendants: Vec::new(),
        },
    ];
    let map = super::super::jobs::descendant_items_for_test(&src_fs, &outcomes);
    let mut keys: Vec<_> = map.keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        vec![
            PathBuf::from("gdrive://CONVERTED"),
            PathBuf::from("gdrive://COPIED")
        ]
    );
    assert_eq!(
        map[&PathBuf::from("gdrive://COPIED")],
        one("gdrive://COPIED")
    );
    assert_eq!(
        map[&PathBuf::from("gdrive://CONVERTED")],
        one("gdrive://CONVERTED")
    );
}

/// `mark_sources_retained` puts only the sources passed into the set and sets the whole-job mark
/// (#2543). Fails when: it also includes items that were not passed, it drops a source that is
/// not in `descendant_items` (the source of an item whose top has nothing below can also remain),
/// it does not set the mark, or it sets the mark although an empty list was passed.
#[test]
fn mark_sources_retained_flags_only_the_given_tops() {
    use super::super::{ItemOutcome, ItemOutcomeKind};
    let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
    let outcome = |src: &str| ItemOutcome {
        src: PathBuf::from(src),
        kind: ItemOutcomeKind::Copied {
            dest: PathBuf::from("C:\\d\\x"),
        },
        descendants: vec![landing(&format!("{src}/c"), "ID::c", &["Top"])],
    };
    let outcomes = vec![outcome("gdrive://A"), outcome("gdrive://B")];
    let (set, flag) = super::super::jobs::retained_after_marking_for_test(
        &src_fs,
        &outcomes,
        &[PathBuf::from("gdrive://B"), PathBuf::from("gdrive://NONE")],
    );
    assert_eq!(
        set.iter()
            .map(|(_, p)| p.clone())
            .collect::<std::collections::HashSet<_>>(),
        std::collections::HashSet::from([
            PathBuf::from("gdrive://B"),
            PathBuf::from("gdrive://NONE")
        ])
    );
    assert!(
        set.iter().all(|(fs, _)| {
            crate::domain::file_system::is_same_filesystem(fs.0.as_ref(), src_fs.as_ref())
        }),
        "the key carries the source FS"
    );
    assert!(flag);

    // If nothing is passed, the set is empty and the whole-job mark is not set either.
    let (set, flag) = super::super::jobs::retained_after_marking_for_test(&src_fs, &outcomes, &[]);
    assert!(set.is_empty());
    assert!(!flag);
}

// ─── A destination whose boundary-path segment is the identity (MEGA equivalent, #2763) ───

/// A destination equivalent to MEGA: it does not create the entity before writing
/// (`requires_create_before_write = false`), `create_dir` returns a handle (`H::{name}`), and
/// the landing of a written file is re-resolved with `landed_identity` to
/// `{write target}#landed`. A folder with the name `fail_dir` cannot be created.
struct HandleMockFs {
    inner: Arc<MockFileSystem>,
    fail_dir: Option<&'static str>,
}

impl FileSystem for HandleMockFs {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.inner.list_directory(path, sink, cancel)
    }
    fn exists(&self, path: &Path) -> bool {
        self.inner.exists(path)
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.inner.list_drives()
    }
    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.inner.get_item(path)
    }
    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.inner.open_read(path)
    }
    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }
}

impl WritableFileSystem for HandleMockFs {
    fn create_dir_impl(
        &self,
        path: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        if self.fail_dir == Some(name) {
            return Err(AppError::Unsupported);
        }
        let _ = self.inner.create_dir(path, name, owner);
        Ok(PathBuf::from(format!("H::{name}")))
    }
    fn reports_landed_identity(&self) -> bool {
        true
    }
    fn landed_identity(&self, written: &Path) -> Option<PathBuf> {
        Some(PathBuf::from(format!("{}#landed", written.display())))
    }
    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        self.inner
            .open_write(path, size_hint, progress_callback, cancellation_token)
    }

    // ─── The rest is unused by the tests. Delegate to the inner mock ───
    fn create_file(
        &self,
        dir: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.inner.create_file(dir, name, owner)
    }
    fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
        self.inner.set_attributes(path, attributes)
    }
    fn rename(&self, target: &Path, new_name: &str, owner: Option<isize>) -> Result<(), AppError> {
        self.inner.rename(target, new_name, owner)
    }
    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        self.inner
            .delete_items(paths, names, owner, progress, cancel)
    }
    fn copy_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        self.inner.copy_items(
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
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        self.inner.move_items(
            srcs, names, dest_names, dest, owner, conflict, progress, cancel,
        )
    }
    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        owner: Option<isize>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        self.inner
            .duplicate_item(src, dest_dir, new_name, owner, cancellation_token)
    }
    fn update_timestamps(
        &self,
        path: &Path,
        created: Option<std::time::SystemTime>,
        modified: Option<std::time::SystemTime>,
        accessed: Option<std::time::SystemTime>,
        owner: Option<isize>,
    ) -> Result<(), AppError> {
        self.inner
            .update_timestamps(path, created, modified, accessed, owner)
    }
}

fn handle_dest(fail_dir: Option<&'static str>) -> Arc<dyn FileSystem> {
    Arc::new(HandleMockFs {
        inner: Arc::new(MockFileSystem::new(vec![])),
        fail_dir,
    })
}

/// Re-resolves the landing of a written file with `landed_identity`.
fn landed(dir: &str, name: &str) -> String {
    let written = crate::domain::fs_boundary_path::join_child(Path::new(dir), name);
    format!("{}#landed", written.display())
}

/// When a folder is carried to an identity-based destination, the top is recorded in the results
/// with the return value of `create_dir`, and what is below is recorded with the return value of
/// `create_dir` for a folder, or the landing re-resolved with `landed_identity` for a file
/// (#2763). Fails when: the items below are not recorded (treated like path-based), or a
/// synthesized path is put in a file's landing.
#[test]
fn cross_fs_copy_into_a_handle_fs_records_landed_identities() {
    let src_fs: Arc<dyn FileSystem> = Arc::new(descendants_source_tree());

    let outcomes = copy_descendants_tree(src_fs, handle_dest(None));
    assert_eq!(outcomes.len(), 1);
    assert!(
        matches!(
            &outcomes[0].kind,
            super::super::ItemOutcomeKind::Copied { dest } if dest == Path::new("H::Top")
        ),
        "{:?}",
        outcomes[0].kind
    );
    assert_eq!(
        sorted_by_src(outcomes[0].descendants.clone()),
        sorted_by_src(vec![
            landing("C:\\src\\Top\\S", "H::S", &["Top"]),
            landing("C:\\src\\Top\\a.txt", &landed("H::Top", "a.txt"), &["Top"]),
            landing(
                "C:\\src\\Top\\S\\b.txt",
                &landed("H::S", "b.txt"),
                &["Top", "S"]
            ),
        ])
    );
}

/// A top-level file also has its landing re-resolved (#2763). Fails when: the results stay a
/// synthesized path.
#[test]
fn cross_fs_copy_of_a_file_into_a_handle_fs_reports_the_landed_identity() {
    let src_fs: Arc<dyn FileSystem> = Arc::new(descendants_source_tree());
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let (outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![PathBuf::from("C:\\src\\Top\\a.txt")],
        None,
        None,
        src_fs,
        PathBuf::from("ROOT"),
        handle_dest(None),
        &no_op_progress,
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    assert!(result.is_ok(), "{result:?}");
    assert!(
        matches!(
            &outcomes[0].kind,
            super::super::ItemOutcomeKind::Copied { dest }
                if dest.as_path() == Path::new(&landed("ROOT", "a.txt"))
        ),
        "{:?}",
        outcomes[0].kind
    );
}

/// On an identity-based destination, the failure of `create_dir` is propagated (#2763). A
/// synthesized-path parent cannot be resolved when writing a child, and for a folder with no
/// contents it becomes `Copied` although nothing was created.
/// Fails when: the failure is ignored and it continues with a synthesized path, as with
/// path-based.
#[test]
fn cross_fs_copy_into_a_handle_fs_propagates_a_create_dir_failure() {
    let src_fs: Arc<dyn FileSystem> = Arc::new(descendants_source_tree());
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let (outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![PathBuf::from("C:\\src\\Top")],
        None,
        None,
        src_fs,
        PathBuf::from("ROOT"),
        handle_dest(Some("S")),
        &no_op_progress,
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    assert!(matches!(result, Err(AppError::Unsupported)), "{result:?}");
    assert!(
        !matches!(
            outcomes[0].kind,
            super::super::ItemOutcomeKind::Copied { .. }
        ),
        "{:?}",
        outcomes[0].kind
    );
}

/// The items below are recorded even when the source is an identity-based FS (MEGA equivalent)
/// (#2764). The segment of a source child's key is a handle, and cannot be swapped by prefix for
/// the destination's name segment — tag following is built per child from the noted landing.
/// Fails when: the source side looks only at `requires_create_before_write` and does not record
/// the items below.
#[test]
fn cross_fs_copy_from_a_handle_fs_records_descendants() {
    let src_fs: Arc<dyn FileSystem> = Arc::new(HandleMockFs {
        inner: Arc::new(descendants_source_tree()),
        fail_dir: None,
    });
    let dest_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    let outcomes = copy_descendants_tree(src_fs, dest_fs);
    assert_eq!(outcomes.len(), 1);
    assert_eq!(
        sorted_by_src(outcomes[0].descendants.clone()),
        sorted_by_src(vec![
            landing(r"C:\src\Top\S", r"ROOT\Top\S", &["Top"]),
            landing(r"C:\src\Top\a.txt", r"ROOT\Top\a.txt", &["Top"]),
            landing(r"C:\src\Top\S\b.txt", r"ROOT\Top\S\b.txt", &["Top", "S"]),
        ])
    );
}
