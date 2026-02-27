use crate::domain::archive_provider::{ArchiveFileSystemFactory, ArchiveProvider};
use crate::domain::error::AppError;
use crate::domain::{FileItem, FileSystem, FileType};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

pub struct ArchiveFileSystem {
    archive_path: PathBuf,
    provider: Arc<dyn ArchiveProvider>,
}

impl ArchiveFileSystem {
    pub fn new(archive_path: PathBuf, provider: Arc<dyn ArchiveProvider>) -> Self {
        Self {
            archive_path,
            provider,
        }
    }
}

impl FileSystem for ArchiveFileSystem {
    fn list_directory(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
        let entries = self.provider.list_directory(&self.archive_path, path)?;

        let mut items = Vec::new();

        // 親ディレクトリ ".." の追加
        // ルートかどうかの判定 (空文字列 or .)
        let is_root = path.as_os_str().is_empty() || path == Path::new(".");

        items.push(FileItem::new(
            "..".to_string(),
            if is_root {
                PathBuf::from("..")
            } else {
                path.parent().unwrap_or(Path::new("")).to_path_buf()
            },
            FileType::ParentDir,
            0,
            None,
            0,
        ));

        for entry in entries {
            let file_type = if entry.is_dir {
                FileType::Directory
            } else {
                FileType::File
            };

            items.push(FileItem::new(
                entry.name,
                PathBuf::from(&entry.path),
                file_type,
                entry.size,
                entry.last_modified,
                0,
            ));
        }

        Ok(items)
    }

    fn exists(&self, path: &Path) -> bool {
        self.provider.exists(&self.archive_path, path)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(Vec::new())
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Err(AppError::ArchiveError("Read-only archive".to_string()))
    }

    fn create_dir(&self, _parent_path: &Path, _owner: Option<isize>) -> Result<(), AppError> {
        Err(AppError::ArchiveError("Read-only archive".to_string()))
    }

    fn create_file(&self, _parent_path: &Path, _base_name: &str) -> Result<PathBuf, AppError> {
        Err(AppError::ArchiveError("Read-only archive".to_string()))
    }

    fn rename(
        &self,
        _target: &Path,
        _new_name: &str,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        Err(AppError::ArchiveError("Read-only archive".to_string()))
    }

    fn delete_items(
        &self,
        _paths: &[PathBuf],
        _owner: Option<isize>,
        _progress_callback: Option<
            &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync),
        >,
        _cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        Err(AppError::ArchiveError("Read-only archive".to_string()))
    }

    fn copy_items(
        &self,
        _srcs: &[PathBuf],
        _dest: &Path,
        _owner: Option<isize>,
        _progress_callback: Option<
            &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync),
        >,
        _cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        Err(AppError::ArchiveError(
            "Read-only archive (copy not implemented yet)".to_string(),
        ))
    }

    fn move_items(
        &self,
        _srcs: &[PathBuf],
        _dest: &Path,
        _owner: Option<isize>,
        _progress_callback: Option<
            &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync),
        >,
        _cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        Err(AppError::ArchiveError("Read-only archive".to_string()))
    }

    fn duplicate_item(
        &self,
        _src: &Path,
        _new_name: &str,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        Err(AppError::ArchiveError("Read-only archive".to_string()))
    }

    fn update_last_modified(&self, _path: &Path, _time: SystemTime) -> Result<(), AppError> {
        Err(AppError::ArchiveError("Read-only archive".to_string()))
    }

    fn compress_items(
        &self,
        _srcs: &[PathBuf],
        _dest: &Path,
        _owner: Option<isize>,
        _progress_callback: Option<
            &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync),
        >,
        _cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        Err(AppError::ArchiveError("Read-only archive".to_string()))
    }

    fn extract_items(
        &self,
        _src: &Path,
        _dest: &Path,
        _owner: Option<isize>,
        _progress_callback: Option<
            &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync),
        >,
        _cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        Err(AppError::ArchiveError("Read-only archive".to_string()))
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        // アーカイブ内での ".." は特殊な ParentDir として扱う必要はない（親の物理パスやアーカイブ内フォルダになる）
        // ただし、list_directory で ".." を作っているのと整合性を取る
        if path == Path::new("..") {
            let _is_root = true; // 仮定：親を取得しようとしている
            return Ok(FileItem::new(
                "..".to_string(),
                PathBuf::from(".."),
                FileType::ParentDir,
                0,
                None,
                0,
            ));
        }

        let _entries = self.provider.list_directory(&self.archive_path, path)?;
        // list_directory はディレクトリの中身を返すが、自分自身の情報は provider から直接は取りにくい場合がある。
        // ArchiveProvider に get_entry メソッドがないため、親ディレクトリを list して自分を探すか、
        // 簡易的に exists チェックの上で FileItem を構成する。
        if !self.provider.exists(&self.archive_path, path) {
            return Err(AppError::ArchiveError(format!(
                "Path not found in archive: {}",
                path.display()
            )));
        }

        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let is_dir =
            path.to_string_lossy().ends_with('/') || path.to_string_lossy().ends_with('\\'); // 簡易判定

        Ok(FileItem::new(
            name,
            path.to_path_buf(),
            if is_dir {
                FileType::Directory
            } else {
                FileType::File
            },
            0,
            None,
            0,
        ))
    }

    fn get_display_name(&self, path: &Path) -> Option<String> {
        path.file_name().map(|n| n.to_string_lossy().to_string())
    }
}

pub struct ArchiveFileSystemFactoryImpl;

impl ArchiveFileSystemFactory for ArchiveFileSystemFactoryImpl {
    fn create(
        &self,
        archive_path: PathBuf,
        provider: Arc<dyn ArchiveProvider>,
    ) -> Arc<dyn FileSystem> {
        Arc::new(ArchiveFileSystem::new(archive_path, provider))
    }

    fn clone_box(&self) -> Box<dyn ArchiveFileSystemFactory> {
        Box::new(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::mocks::MockArchiveProvider;

    #[test]
    fn test_list_directory_includes_parent_entry() {
        let provider = Arc::new(MockArchiveProvider);
        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

        // MockArchiveProvider returns empty entries, but ArchiveFileSystem adds ".."
        let items = fs
            .list_directory(Path::new("folder"))
            .expect("Failed to list");

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "..");
        assert_eq!(items[0].file_type, FileType::ParentDir);
    }

    #[test]
    fn test_list_directory_at_root() {
        let provider = Arc::new(MockArchiveProvider);
        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

        let items = fs.list_directory(Path::new("")).expect("Failed to list");

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "..");
        assert_eq!(items[0].path, PathBuf::from(".."));
    }

    #[test]
    fn test_exists_delegates_to_provider() {
        let provider = Arc::new(MockArchiveProvider);
        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

        // MockArchiveProvider::exists always returns true
        assert!(fs.exists(Path::new("any/path")));
    }

    #[test]
    fn test_read_only_operations_return_error() {
        let provider = Arc::new(MockArchiveProvider);
        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

        assert!(fs.create_dir(Path::new("foo"), None).is_err());
        assert!(fs.create_file(Path::new("foo"), "bar").is_err());
        assert!(fs.rename(Path::new("foo"), "bar", None).is_err());
        assert!(fs.delete_items(&[], None, None, None).is_err());
    }

    #[test]
    fn test_get_item_directory_distinction() {
        let provider = Arc::new(MockArchiveProvider);
        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

        // Directory (with trailing slash)
        let item_dir = fs
            .get_item(Path::new("folder/"))
            .expect("Failed to get item");
        assert_eq!(item_dir.file_type, FileType::Directory);
        assert_eq!(item_dir.name, "folder");

        // File (without trailing slash)
        let item_file = fs
            .get_item(Path::new("folder/file.txt"))
            .expect("Failed to get item");
        assert_eq!(item_file.file_type, FileType::File);
        assert_eq!(item_file.name, "file.txt");
    }

    #[test]
    fn test_factory_creates_archive_filesystem() {
        let factory = ArchiveFileSystemFactoryImpl;
        let provider = Arc::new(MockArchiveProvider);
        let fs = factory.create(PathBuf::from("test.zip"), provider);
        assert!(fs.list_drives().is_ok());
    }
}
