use crate::domain::FileSystem;
use crate::domain::archive_provider::{ArchiveEntry, ArchiveFileSystemFactory, ArchiveProvider};
use crate::domain::error::AppError;
use crate::tests::mocks::file_system_mock::MockFileSystem;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

pub struct MockArchiveProvider;

impl ArchiveProvider for MockArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["zip"]
    }
    fn list_entries(
        &self,
        _: &Path,
        _: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        Ok(vec![])
    }
    fn list_directory(
        &self,
        _: &Path,
        _: &Path,
        _: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        Ok(vec![])
    }
    fn exists(&self, _: &Path, _: &Path, _: Option<&AtomicBool>) -> Result<bool, AppError> {
        Ok(true)
    }
    fn read_entry(&self, _: &Path, _: &Path, _: Option<&AtomicBool>) -> Result<Vec<u8>, AppError> {
        Ok(vec![])
    }
}

pub struct MockFactory;

impl ArchiveFileSystemFactory for MockFactory {
    fn create(
        &self,
        _: PathBuf,
        _: Arc<dyn ArchiveProvider>,
        _: Vec<tempfile::TempDir>,
        _: Option<crate::domain::archive_identity::ArchiveIdentity>,
    ) -> Arc<dyn FileSystem> {
        Arc::new(MockFileSystem::new(vec![]))
    }

    fn clone_box(&self) -> Box<dyn ArchiveFileSystemFactory> {
        Box::new(MockFactory)
    }
}
