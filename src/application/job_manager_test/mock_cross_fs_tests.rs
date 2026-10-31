use super::super::cross_fs_copy_items;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileSystem, ProgressInfo};
use crate::domain::job_ui::ConflictResolver;
use crate::domain::job_ui::OverwriteChoice;
use crate::tests::mocks::{FixedChoiceDelegate, MockFileSystem};
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

/// For tests: calls `cross_fs_copy_items` with no-op progress, no cancellation, and always
/// Overwrite.
fn run_mock_copy(
    srcs: Vec<PathBuf>,
    src_fs: Arc<dyn FileSystem>,
    dest_dir: PathBuf,
    dest_fs: Arc<dyn FileSystem>,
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
        &|_| {},
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    result
}

/// Helper: a thin newtype wrapper for the destination so src and dest are
/// distinct instances. `is_same_filesystem` is instance identity (`Arc::ptr_eq`),
/// so a separate instance routes the copy through `cross_fs_copy_items`.
struct DestMockFs(MockFileSystem);

impl crate::domain::file_system::FileSystem for DestMockFs {
    fn list_directory(
        &self,
        path: &std::path::Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.0.list_directory(path, sink, cancel)
    }
    fn exists(&self, path: &std::path::Path) -> bool {
        self.0.exists(path)
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.0.list_drives()
    }
    fn get_item(
        &self,
        path: &std::path::Path,
    ) -> Result<crate::domain::file_system::FileItem, AppError> {
        self.0.get_item(path)
    }
    fn as_writable(&self) -> Option<&dyn crate::domain::file_system::WritableFileSystem> {
        Some(&self.0)
    }
    fn open_read(&self, path: &std::path::Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.0.open_read(path)
    }
}

#[test]
fn test_cross_fs_copy_with_mock_filesystems() {
    let src = MockFileSystem::new(vec![]);
    let dest_inner = MockFileSystem::new(vec![]);

    let file_path = PathBuf::from("C:\\src\\hello.txt");
    let content = b"hello, world!".to_vec();
    src.set_read_data(file_path.clone(), content.clone());

    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner));

    let dest_dir = PathBuf::from("C:\\dest");

    let result = run_mock_copy(vec![file_path], src_fs, dest_dir.clone(), dest_fs.clone());

    // Success means data flowed from src through cross_fs_copy_items to dest.
    assert!(result.is_ok(), "cross_fs_copy_items failed: {:?}", result);
}

#[test]
fn test_cross_fs_copy_with_mock_filesystems_data_integrity() {
    let src_inner = MockFileSystem::new(vec![]);
    let dest_inner = MockFileSystem::new(vec![]);

    let file_path = PathBuf::from("C:\\src\\data.bin");
    let content: Vec<u8> = (0u8..=255).cycle().take(1024).collect();
    src_inner.set_read_data(file_path.clone(), content.clone());

    // Share dest_inner so we can inspect write_data after the copy.
    let dest_inner_arc = Arc::new(dest_inner);

    struct DestFs(Arc<MockFileSystem>);
    impl FileSystem for DestFs {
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
        fn get_item(
            &self,
            p: &std::path::Path,
        ) -> Result<crate::domain::file_system::FileItem, AppError> {
            self.0.get_item(p)
        }
        fn as_writable(&self) -> Option<&dyn crate::domain::file_system::WritableFileSystem> {
            Some(self.0.as_ref())
        }
        fn open_read(
            &self,
            p: &std::path::Path,
        ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            self.0.open_read(p)
        }
    }

    let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestFs(dest_inner_arc.clone()));

    let dest_dir = PathBuf::from("C:\\dest");

    let result = run_mock_copy(vec![file_path.clone()], src_fs, dest_dir.clone(), dest_fs);

    assert!(result.is_ok(), "copy failed: {:?}", result);

    let dest_path = dest_dir.join("data.bin");
    let written = dest_inner_arc
        .get_write_data(&dest_path)
        .expect("no write_data for dest path");
    assert_eq!(
        written, content,
        "written bytes do not match source content"
    );
}

#[test]
fn test_cross_fs_copy_cancellation_with_mock() {
    let src_inner = MockFileSystem::new(vec![]);
    let dest_inner = MockFileSystem::new(vec![]);

    let file_path = PathBuf::from("C:\\src\\file.txt");
    src_inner.set_read_data(file_path.clone(), b"should not copy".to_vec());

    struct DestFs(MockFileSystem);
    impl FileSystem for DestFs {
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
        fn get_item(
            &self,
            p: &std::path::Path,
        ) -> Result<crate::domain::file_system::FileItem, AppError> {
            self.0.get_item(p)
        }
        fn as_writable(&self) -> Option<&dyn crate::domain::file_system::WritableFileSystem> {
            Some(&self.0)
        }
        fn open_read(
            &self,
            p: &std::path::Path,
        ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            self.0.open_read(p)
        }
    }

    let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestFs(dest_inner));

    // Pre-set cancellation token to true.
    let token = AtomicBool::new(true);

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let (_outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![file_path],
        None,
        None,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &|_| {},
        Some(&token),
        &mut conflict,
        false,
        None,
        None,
    );

    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "expected OperationCancelled, got {:?}",
        result
    );

    token.store(false, Ordering::Relaxed);
}

// ---- Test: per-file progress (PB-001) ----

#[test]
fn test_cross_fs_copy_per_file_progress() {
    let src = MockFileSystem::new(vec![]);
    let dest_inner = MockFileSystem::new(vec![]);

    let file_a = PathBuf::from("C:\\src\\small.bin");
    let file_b = PathBuf::from("C:\\src\\large.bin");
    src.set_read_data(file_a.clone(), vec![0u8; 50]);
    src.set_read_data(file_b.clone(), vec![1u8; 150]);

    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner));

    let log: Arc<Mutex<Vec<ProgressInfo>>> = Arc::new(Mutex::new(Vec::new()));
    let log_clone = log.clone();
    let callback = move |info: ProgressInfo| {
        log_clone.lock().unwrap().push(info);
    };

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, true);
    let (_outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![file_a, file_b],
        None,
        None,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &callback,
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    assert!(result.is_ok(), "copy failed: {:?}", result);

    let logs = log.lock().unwrap();
    assert!(!logs.is_empty(), "no progress callbacks fired");

    // Every callback must satisfy processed_bytes <= total_bytes (no cross-file accumulation).
    for info in logs.iter() {
        assert!(
            info.processed_bytes <= info.total_bytes,
            "processed_bytes ({}) > total_bytes ({}) for file '{}'",
            info.processed_bytes,
            info.total_bytes,
            info.current_item_name,
        );
    }

    // total_bytes must be one of the two file sizes (50 or 150), never the sum (200).
    for info in logs.iter() {
        assert!(
            info.total_bytes == 50 || info.total_bytes == 150,
            "total_bytes ({}) is not a per-file size for file '{}'",
            info.total_bytes,
            info.current_item_name,
        );
    }

    // The first callback for each file must have processed_bytes == 0.
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for info in logs.iter() {
        if seen.insert(info.current_item_name.clone()) {
            assert_eq!(
                info.processed_bytes, 0,
                "first callback for '{}' should have processed_bytes=0",
                info.current_item_name,
            );
        }
    }
}
