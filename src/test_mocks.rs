use crate::domain::archive_provider::{ArchiveEntry, ArchiveFileSystemFactory, ArchiveProvider};
use crate::domain::{FileItem, FileSystem, FileType};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct MockFileSystem {
    pub existing_paths: Vec<PathBuf>,
}

impl MockFileSystem {
    pub fn new(paths: Vec<&str>) -> Self {
        Self {
            existing_paths: paths.iter().map(|p| PathBuf::from(p)).collect(),
        }
    }
}

impl FileSystem for MockFileSystem {
    fn list_directory(&self, path: &Path) -> Result<Vec<FileItem>, Box<dyn std::error::Error>> {
        Ok(vec![FileItem::new(
            "dummy.txt".to_string(),
            path.join("dummy.txt"),
            FileType::File,
            100,
            None,
            0,
        )])
    }

    fn exists(&self, path: &Path) -> bool {
        self.existing_paths.contains(&path.to_path_buf())
    }

    fn list_drives(&self) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        Ok(vec!["C:\\".to_string()])
    }

    fn set_attributes(&self, _: &Path, _: u32) -> Result<(), Box<dyn std::error::Error>> {
        Ok(())
    }

    fn create_dir(&self, _: &Path, _: Option<isize>) -> Result<(), Box<dyn std::error::Error>> {
        Ok(())
    }

    fn create_file(&self, _: &Path, _: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
        Ok(PathBuf::from("dummy"))
    }

    fn rename(
        &self,
        _: &Path,
        _: &str,
        _: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        Ok(())
    }

    fn delete_items(
        &self,
        _: &[PathBuf],
        _: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        Ok(())
    }

    fn copy_items(
        &self,
        _: &[PathBuf],
        _: &Path,
        _: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        Ok(())
    }

    fn move_items(
        &self,
        _: &[PathBuf],
        _: &Path,
        _: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        Ok(())
    }

    fn duplicate_item(
        &self,
        _: &Path,
        _: &str,
        _: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        Ok(())
    }

    fn update_last_modified(
        &self,
        _: &Path,
        _: std::time::SystemTime,
    ) -> Result<(), Box<dyn std::error::Error>> {
        Ok(())
    }

    fn compress_items(
        &self,
        _: &[PathBuf],
        _: &Path,
        _: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        Ok(())
    }

    fn extract_items(
        &self,
        _: &Path,
        _: &Path,
        _: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        Ok(())
    }
}

pub struct MockArchiveProvider;

impl ArchiveProvider for MockArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["zip"]
    }
    fn list_entries(&self, _: &Path) -> Result<Vec<ArchiveEntry>, Box<dyn std::error::Error>> {
        Ok(vec![])
    }
    fn list_directory(
        &self,
        _: &Path,
        _: &Path,
    ) -> Result<Vec<ArchiveEntry>, Box<dyn std::error::Error>> {
        Ok(vec![])
    }
    fn exists(&self, _: &Path, _: &Path) -> bool {
        true
    }
    fn read_entry(&self, _: &Path, _: &Path) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        Ok(vec![])
    }
}

pub struct MockFactory;

impl ArchiveFileSystemFactory for MockFactory {
    fn create(&self, _: PathBuf, _: Arc<dyn ArchiveProvider>) -> Arc<dyn FileSystem> {
        Arc::new(MockFileSystem::new(vec![]))
    }

    fn clone_box(&self) -> Box<dyn ArchiveFileSystemFactory> {
        Box::new(MockFactory)
    }
}
