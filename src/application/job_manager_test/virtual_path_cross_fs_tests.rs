use super::super::cross_fs_copy_items;
use crate::domain::file_system::{FileItem, FileSystem, FileType};
use crate::domain::job_ui::ConflictResolver;
use crate::domain::job_ui::OverwriteChoice;
use crate::tests::mocks::{FixedChoiceDelegate, MockFileSystem, file_system_mock::CallLog};
use std::path::PathBuf;
use std::sync::Arc;

/// Thin wrapper that makes the destination a distinct instance from the source,
/// so `is_same_filesystem()` (instance identity via `Arc::ptr_eq`) returns false
/// and routes the copy through `cross_fs_copy_items`.
struct SpMockFs(Arc<MockFileSystem>);

impl FileSystem for SpMockFs {
    fn list_directory(
        &self,
        p: &std::path::Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), crate::domain::error::AppError> {
        self.0.list_directory(p, sink, cancel)
    }
    fn exists(&self, p: &std::path::Path) -> bool {
        self.0.exists(p)
    }
    fn list_drives(&self) -> Result<Vec<String>, crate::domain::error::AppError> {
        self.0.list_drives()
    }
    fn get_item(&self, p: &std::path::Path) -> Result<FileItem, crate::domain::error::AppError> {
        self.0.get_item(p)
    }
    fn as_writable(&self) -> Option<&dyn crate::domain::file_system::WritableFileSystem> {
        Some(self.0.as_ref())
    }
    fn open_read(
        &self,
        p: &std::path::Path,
    ) -> Result<Box<dyn std::io::Read + Send>, crate::domain::error::AppError> {
        self.0.open_read(p)
    }
}

fn create_dir_paths(calls: &[CallLog]) -> Vec<PathBuf> {
    calls
        .iter()
        .filter_map(|c| {
            if let CallLog::CreateDir(p, n) = c {
                Some(crate::domain::fs_boundary_path::join_child(p, n))
            } else {
                None
            }
        })
        .collect()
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

/// For tests: calls `cross_fs_copy_items` with no-op progress, no cancellation, and always
/// Overwrite.
fn run_copy(
    srcs: Vec<PathBuf>,
    src_fs: Arc<dyn FileSystem>,
    dest_dir: PathBuf,
    dest_fs: Arc<dyn FileSystem>,
) -> Result<(), crate::domain::error::AppError> {
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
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

// -------------------------------------------------------------------------
// Test 1: Local nested directory (2 levels) → SharePoint
// Verifies that join_dest_path() correctly builds pipe-format paths for
// each level of nesting when copying from local to SharePoint.
// -------------------------------------------------------------------------
#[test]
fn test_local_to_sharepoint_nested_dir_copy() {
    let src = MockFileSystem::new(vec![]);

    let parent_path = PathBuf::from("C:\\src\\parent");
    let child_path = PathBuf::from("C:\\src\\parent\\child");
    let file_path = PathBuf::from("C:\\src\\parent\\child\\file.txt");
    let content = b"test content".to_vec();

    src.mark_as_dir(parent_path.clone());
    src.mark_as_dir(child_path.clone());
    src.set_directory_listing(
        parent_path.clone(),
        vec![FileItem::new(
            "child".to_string(),
            child_path.clone(),
            FileType::Directory,
            0,
            None,
            0,
        )],
    );
    src.set_directory_listing(
        child_path.clone(),
        vec![FileItem::new(
            "file.txt".to_string(),
            file_path.clone(),
            FileType::File,
            content.len() as u64,
            None,
            0,
        )],
    );
    src.set_read_data(file_path.clone(), content.clone());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(SpMockFs(dest_inner.clone()));

    // SharePoint dest: "site|drive_id|item_path" — two pipes triggers pipe-path logic
    let dest_dir = PathBuf::from("sp.example.com|drive01|Docs");

    let result = run_copy(vec![parent_path], src_fs, dest_dir, dest_fs);
    assert!(result.is_ok(), "copy failed: {:?}", result);

    let calls = dest_inner.get_calls();
    let dirs = create_dir_paths(&calls);
    let writes = open_write_paths(&calls);

    assert!(
        dirs.contains(&PathBuf::from("sp.example.com|drive01|Docs/parent")),
        "missing create_dir for parent; got: {:?}",
        dirs
    );
    assert!(
        dirs.contains(&PathBuf::from("sp.example.com|drive01|Docs/parent/child")),
        "missing create_dir for child; got: {:?}",
        dirs
    );
    assert!(
        writes.contains(&PathBuf::from(
            "sp.example.com|drive01|Docs/parent/child/file.txt"
        )),
        "missing open_write for file; got: {:?}",
        writes
    );

    let written = dest_inner
        .get_write_data(&PathBuf::from(
            "sp.example.com|drive01|Docs/parent/child/file.txt",
        ))
        .expect("no write_data found for destination file");
    assert_eq!(written, content, "written bytes do not match source");
}

// -------------------------------------------------------------------------
// Test 2: SharePoint nested directory (2 levels) → Local
// Verifies that pipe-format source paths resolve to correct local dest paths.
// -------------------------------------------------------------------------
#[test]
fn test_sharepoint_to_local_nested_dir_copy() {
    let src = MockFileSystem::new(vec![]);

    // Source paths in pipe-format (as returned by a real SharePointFileSystem)
    let sp_parent = PathBuf::from("sp.example.com|drive01|Docs/parent");
    let sp_child = PathBuf::from("sp.example.com|drive01|Docs/parent/child");
    let sp_file = PathBuf::from("sp.example.com|drive01|Docs/parent/child/report.txt");
    let content = b"sharepoint data".to_vec();

    src.mark_as_dir(sp_parent.clone());
    src.mark_as_dir(sp_child.clone());
    src.set_directory_listing(
        sp_parent.clone(),
        vec![FileItem::new(
            "child".to_string(),
            sp_child.clone(),
            FileType::Directory,
            0,
            None,
            0,
        )],
    );
    src.set_directory_listing(
        sp_child.clone(),
        vec![FileItem::new(
            "report.txt".to_string(),
            sp_file.clone(),
            FileType::File,
            content.len() as u64,
            None,
            0,
        )],
    );
    src.set_read_data(sp_file.clone(), content.clone());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(SpMockFs(dest_inner.clone()));

    let dest_dir = PathBuf::from("C:\\dest");

    let result = run_copy(vec![sp_parent], src_fs, dest_dir, dest_fs);
    assert!(result.is_ok(), "copy failed: {:?}", result);

    let calls = dest_inner.get_calls();
    let dirs = create_dir_paths(&calls);
    let writes = open_write_paths(&calls);

    assert!(
        dirs.contains(&PathBuf::from("C:\\dest\\parent")),
        "missing create_dir for parent; got: {:?}",
        dirs
    );
    assert!(
        dirs.contains(&PathBuf::from("C:\\dest\\parent\\child")),
        "missing create_dir for child; got: {:?}",
        dirs
    );
    assert!(
        writes.contains(&PathBuf::from("C:\\dest\\parent\\child\\report.txt")),
        "missing open_write for file; got: {:?}",
        writes
    );

    let written = dest_inner
        .get_write_data(&PathBuf::from("C:\\dest\\parent\\child\\report.txt"))
        .expect("no write_data found for destination file");
    assert_eq!(written, content, "written bytes do not match source");
}

// -------------------------------------------------------------------------
// Test 3: Filename with spaces — Local → SharePoint
// -------------------------------------------------------------------------
#[test]
fn test_cross_fs_copy_filename_with_spaces() {
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\src\\My Document.txt");
    let content = b"content with spaces in name".to_vec();
    src.set_read_data(file_path.clone(), content.clone());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(SpMockFs(dest_inner.clone()));

    let dest_dir = PathBuf::from("sp.example.com|drive01|Docs");

    let result = run_copy(vec![file_path], src_fs, dest_dir, dest_fs);
    assert!(result.is_ok(), "copy failed: {:?}", result);

    let writes = open_write_paths(&dest_inner.get_calls());
    let expected = PathBuf::from("sp.example.com|drive01|Docs/My Document.txt");
    assert!(
        writes.contains(&expected),
        "missing open_write for spaced filename; got: {:?}",
        writes
    );

    let written = dest_inner
        .get_write_data(&expected)
        .expect("no write_data found");
    assert_eq!(written, content);
}

// -------------------------------------------------------------------------
// Test 4: Japanese filename — Local → SharePoint
// -------------------------------------------------------------------------
#[test]
fn test_cross_fs_copy_filename_japanese() {
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\src\\日本語ファイル.txt");
    let content = "日本語コンテンツ".as_bytes().to_vec();
    src.set_read_data(file_path.clone(), content.clone());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(SpMockFs(dest_inner.clone()));

    let dest_dir = PathBuf::from("sp.example.com|drive01|Docs");

    let result = run_copy(vec![file_path], src_fs, dest_dir, dest_fs);
    assert!(result.is_ok(), "copy failed: {:?}", result);

    let writes = open_write_paths(&dest_inner.get_calls());
    let expected = PathBuf::from("sp.example.com|drive01|Docs/日本語ファイル.txt");
    assert!(
        writes.contains(&expected),
        "missing open_write for Japanese filename; got: {:?}",
        writes
    );

    let written = dest_inner
        .get_write_data(&expected)
        .expect("no write_data found");
    assert_eq!(written, content);
}
