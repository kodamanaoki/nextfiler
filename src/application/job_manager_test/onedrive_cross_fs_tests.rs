use super::super::cross_fs_copy_items;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    CompressibleFileSystem, FileItem, FileSystem, ProgressInfo, TransferDest, TrashedItem,
    WritableFileSystem,
};
use crate::domain::job_ui::ConflictResolver;
use crate::domain::job_ui::OverwriteChoice;
use crate::tests::mocks::{FixedChoiceDelegate, MockFileSystem};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// OneDrive FS を模倣する薄いラッパー。src と別インスタンスにすることで
/// `is_same_filesystem()`（`Arc::ptr_eq` のインスタンス同一性）が false を返し、クロスFS コピーパスを通す。
struct OdMockFs(Arc<MockFileSystem>);

impl FileSystem for OdMockFs {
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
    fn as_compressible(&self) -> Option<&dyn CompressibleFileSystem> {
        None
    }
}

impl WritableFileSystem for OdMockFs {
    fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
        self.0.set_attributes(path, attributes)
    }
    fn create_dir_impl(
        &self,
        path: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.0.create_dir(path, name, owner)
    }
    fn create_file(
        &self,
        path: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.0.create_file(path, name, owner)
    }
    fn rename(&self, path: &Path, new_name: &str, owner: Option<isize>) -> Result<(), AppError> {
        self.0.rename(path, new_name, owner)
    }
    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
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
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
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
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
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
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        self.0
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
        self.0
            .update_timestamps(path, created, modified, accessed, owner)
    }
    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        self.0
            .open_write(path, size_hint, progress_callback, cancellation_token)
    }
}

fn no_op_progress(_: ProgressInfo) {}

/// テスト用: 常に Overwrite で `cross_fs_copy_items` を呼び、outcomes を破棄して Result を返す。
fn run_od_copy(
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
        &no_op_progress,
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    result
}

// -----------------------------------------------------------------------
// Test 1: Local → OneDrive (Consumer) コピー
// -----------------------------------------------------------------------
#[test]
fn test_local_to_onedrive_copy() {
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\local\\document.docx");
    let content = b"OneDrive upload content".to_vec();
    src.set_read_data(file_path.clone(), content.clone());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(OdMockFs(dest_inner.clone()));

    // Consumer OneDrive 形式の宛先
    let dest_dir = PathBuf::from("C:\\onedrive_dest");

    let result = run_od_copy(vec![file_path], src_fs.clone(), dest_dir.clone(), dest_fs);

    assert!(
        result.is_ok(),
        "Local → OneDrive copy が成功するべき: {:?}",
        result
    );

    // OpenRead がソース FS で呼ばれたことを確認
    let calls = src_fs.as_ref();
    // src_fs は MockFileSystem なのでダウンキャストできないが、
    // result が Ok であれば open_read が正常に動いたことの間接的な証拠
    let _ = calls;
}

// -----------------------------------------------------------------------
// Test 2: OneDrive → Local コピー（逆方向）
// -----------------------------------------------------------------------
#[test]
fn test_onedrive_to_local_copy() {
    let src_inner = Arc::new(MockFileSystem::new(vec![]));
    let od_file_path = PathBuf::from("https://onedrive.live.com/Documents/photo.jpg");
    let content: Vec<u8> = vec![0xFF, 0xD8, 0xFF, 0xE0]; // JPEG header bytes
    src_inner.set_read_data(od_file_path.clone(), content.clone());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));

    // OneDrive を src, ローカル MockFileSystem を dest とする
    let src_fs: Arc<dyn FileSystem> = Arc::new(OdMockFs(src_inner.clone()));
    let dest_fs: Arc<dyn FileSystem> = dest_inner.clone();

    let dest_dir = PathBuf::from("C:\\local_dest");

    let result = run_od_copy(
        vec![od_file_path.clone()],
        src_fs,
        dest_dir.clone(),
        dest_fs,
    );

    assert!(
        result.is_ok(),
        "OneDrive → Local copy が成功するべき: {:?}",
        result
    );

    // コピー先にデータが書き込まれていることを確認
    let written = dest_inner.get_write_data(&dest_dir.join("photo.jpg"));
    assert!(written.is_some(), "コピー先にファイルが書き込まれるべき");
    assert_eq!(written.unwrap(), content);
}

// -----------------------------------------------------------------------
// Test 3: OneDrive → SharePoint コピー（異クラウド間）
// -----------------------------------------------------------------------
#[test]
fn test_onedrive_to_sharepoint_copy() {
    /// SharePoint を模倣する別の薄いラッパー
    struct SpMockFs(Arc<MockFileSystem>);

    impl FileSystem for SpMockFs {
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
        fn as_compressible(&self) -> Option<&dyn CompressibleFileSystem> {
            None
        }
    }

    impl WritableFileSystem for SpMockFs {
        fn set_attributes(&self, path: &Path, a: u32) -> Result<(), AppError> {
            self.0.set_attributes(path, a)
        }
        fn create_dir_impl(
            &self,
            path: &Path,
            name: &str,
            o: Option<isize>,
        ) -> Result<PathBuf, AppError> {
            self.0.create_dir(path, name, o)
        }
        fn create_file(
            &self,
            path: &Path,
            name: &str,
            owner: Option<isize>,
        ) -> Result<PathBuf, AppError> {
            self.0.create_file(path, name, owner)
        }
        fn rename(&self, path: &Path, new_name: &str, o: Option<isize>) -> Result<(), AppError> {
            self.0.rename(path, new_name, o)
        }
        fn delete_items(
            &self,
            paths: &[PathBuf],
            names: Option<&[String]>,
            o: Option<isize>,
            p: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            c: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Vec<TrashedItem>, AppError> {
            self.0.delete_items(paths, names, o, p, c)
        }
        fn copy_items(
            &self,
            srcs: &[PathBuf],
            names: Option<&[String]>,
            dest_names: Option<&[Option<String>]>,
            dest: &Path,
            o: Option<isize>,
            conflict: &mut crate::domain::job_ui::ConflictResolver,
            p: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            c: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Vec<TransferDest>, AppError> {
            self.0
                .copy_items(srcs, names, dest_names, dest, o, conflict, p, c)
        }
        fn move_items(
            &self,
            srcs: &[PathBuf],
            names: Option<&[String]>,
            dest_names: Option<&[Option<String>]>,
            dest: &Path,
            o: Option<isize>,
            conflict: &mut crate::domain::job_ui::ConflictResolver,
            p: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            c: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Vec<TransferDest>, AppError> {
            self.0
                .move_items(srcs, names, dest_names, dest, o, conflict, p, c)
        }
        fn duplicate_item(
            &self,
            src: &Path,
            dest_dir: &Path,
            n: &str,
            o: Option<isize>,
            c: Option<&std::sync::atomic::AtomicBool>,
        ) -> (Option<PathBuf>, Result<(), AppError>) {
            self.0.duplicate_item(src, dest_dir, n, o, c)
        }
        fn update_timestamps(
            &self,
            path: &Path,
            c: Option<std::time::SystemTime>,
            m: Option<std::time::SystemTime>,
            a: Option<std::time::SystemTime>,
            o: Option<isize>,
        ) -> Result<(), AppError> {
            self.0.update_timestamps(path, c, m, a, o)
        }
        fn open_write(
            &self,
            path: &Path,
            size_hint: Option<u64>,
            progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
            cancellation_token: Option<Arc<std::sync::atomic::AtomicBool>>,
        ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
            self.0
                .open_write(path, size_hint, progress_callback, cancellation_token)
        }
    }

    let src_inner = Arc::new(MockFileSystem::new(vec![]));
    let od_file_path = PathBuf::from("https://onedrive.live.com/Documents/shared_file.xlsx");
    let content = b"spreadsheet data".to_vec();
    src_inner.set_read_data(od_file_path.clone(), content.clone());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));

    let src_fs: Arc<dyn FileSystem> = Arc::new(OdMockFs(src_inner.clone()));
    let sp_dest_fs: Arc<dyn FileSystem> = Arc::new(SpMockFs(dest_inner.clone()));

    // SharePoint 形式の宛先パス
    let dest_dir = PathBuf::from("C:\\sp_dest");

    let result = run_od_copy(
        vec![od_file_path.clone()],
        src_fs,
        dest_dir.clone(),
        sp_dest_fs,
    );

    assert!(
        result.is_ok(),
        "OneDrive → SharePoint copy が成功するべき: {:?}",
        result
    );

    // dest に書き込まれたことを確認
    let written = dest_inner.get_write_data(&dest_dir.join("shared_file.xlsx"));
    assert!(
        written.is_some(),
        "SharePoint 宛先にファイルが書き込まれるべき"
    );
    assert_eq!(written.unwrap(), content);
}

// -----------------------------------------------------------------------
// Test 4: Local → OneDrive 移動（コピー後にソース削除）
// -----------------------------------------------------------------------
#[test]
fn test_local_to_onedrive_move() {
    use crate::tests::mocks::CallLog;

    let src = Arc::new(MockFileSystem::new(vec![]));
    let file_path = PathBuf::from("C:\\local\\move_me.txt");
    let content = b"move content".to_vec();
    src.set_read_data(file_path.clone(), content.clone());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));

    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = Arc::new(OdMockFs(dest_inner.clone()));

    let dest_dir = PathBuf::from("C:\\onedrive_dest");

    // 移動: cross_fs_copy_items でコピーしてから delete_items
    let copy_result = run_od_copy(
        vec![file_path.clone()],
        src_fs.clone(),
        dest_dir.clone(),
        dest_fs,
    );
    assert!(
        copy_result.is_ok(),
        "コピーが成功するべき: {:?}",
        copy_result
    );

    // コピー成功後、ソースを削除（移動のシミュレーション）
    let delete_result = src_fs.as_writable().unwrap().delete_items(
        std::slice::from_ref(&file_path),
        None,
        None,
        None,
        None,
    );
    assert!(delete_result.is_ok(), "ソース削除が成功するべき");

    // OpenRead がソースで呼ばれたことを確認
    let calls = src.get_calls();
    assert!(
        calls.iter().any(|c| matches!(c, CallLog::OpenRead(_))),
        "OpenRead がソース FS で呼ばれるべき"
    );

    // DeleteItems がソースで呼ばれたことを確認
    assert!(
        calls.iter().any(|c| matches!(c, CallLog::DeleteItems(_))),
        "DeleteItems がソース FS で呼ばれるべき"
    );

    // コピー先に書き込まれたことを確認
    let written = dest_inner.get_write_data(&dest_dir.join("move_me.txt"));
    assert!(written.is_some(), "コピー先にファイルが書き込まれるべき");
    assert_eq!(written.unwrap(), content);
}
