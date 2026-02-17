use crate::application::file_service::FileOperationNotifier;
use crate::domain::archive_provider::{ArchiveEntry, ArchiveFileSystemFactory, ArchiveProvider};
use crate::domain::{FileItem, FileSystem, FileType, ProgressInfo};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub struct MockFileSystem {
    pub existing_paths: Vec<PathBuf>,
    pub calls: Arc<std::sync::Mutex<Vec<CallLog>>>,
    pub should_fail: Arc<std::sync::Mutex<bool>>,
    pub errors: Arc<std::sync::Mutex<HashMap<PathBuf, String>>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CallLog {
    ListDirectory(PathBuf),
    Exists(PathBuf),
    SetAttributes(PathBuf, u32),
    CreateDir(PathBuf),
    CreateFile(PathBuf, String),
    Rename(PathBuf, String),
    DeleteItems(Vec<PathBuf>),
    CopyItems(Vec<PathBuf>, PathBuf),
    MoveItems(Vec<PathBuf>, PathBuf),
    DuplicateItem(PathBuf, String),
    UpdateLastModified(PathBuf),
    CompressItems(Vec<PathBuf>, PathBuf),
    ExtractItems(PathBuf, PathBuf),
}

impl MockFileSystem {
    pub fn new(paths: Vec<&str>) -> Self {
        Self {
            existing_paths: paths.iter().map(PathBuf::from).collect(),
            calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            should_fail: Arc::new(std::sync::Mutex::new(false)),
            errors: Arc::new(std::sync::Mutex::new(HashMap::new())),
        }
    }

    pub fn get_calls(&self) -> Vec<CallLog> {
        self.calls.lock().unwrap().clone()
    }

    pub fn set_should_fail(&self, fail: bool) {
        *self.should_fail.lock().unwrap() = fail;
    }

    pub fn set_error(&self, path: PathBuf, error: String) {
        self.errors.lock().unwrap().insert(path, error);
    }
}

impl FileSystem for MockFileSystem {
    fn list_directory(&self, path: &Path) -> Result<Vec<FileItem>, Box<dyn std::error::Error>> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::ListDirectory(path.to_path_buf()));

        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(err.clone().into());
        }

        if *self.should_fail.lock().unwrap() {
            return Err("Mock error: list_directory".into());
        }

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
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::Exists(path.to_path_buf()));
        let p = path.to_path_buf();
        self.existing_paths.contains(&p) || p.as_os_str().is_empty() || p == Path::new(".")
    }

    fn list_drives(&self) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        if *self.should_fail.lock().unwrap() {
            return Err("Mock error: list_drives".into());
        }
        Ok(vec!["C:\\".to_string()])
    }

    fn set_attributes(
        &self,
        path: &Path,
        attributes: u32,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::SetAttributes(path.to_path_buf(), attributes));

        if *self.should_fail.lock().unwrap() {
            return Err("Mock error: set_attributes".into());
        }
        Ok(())
    }

    fn create_dir(&self, path: &Path, _: Option<isize>) -> Result<(), Box<dyn std::error::Error>> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::CreateDir(path.to_path_buf()));

        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(err.clone().into());
        }

        if *self.should_fail.lock().unwrap() {
            return Err("Mock error: create_dir".into());
        }
        Ok(())
    }

    fn create_file(&self, path: &Path, name: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::CreateFile(path.to_path_buf(), name.to_string()));

        let target_path = path.join(name);
        if let Some(err) = self.errors.lock().unwrap().get(&target_path) {
            return Err(err.clone().into());
        }
        // Also check parent path failure? Maybe.
        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(err.clone().into());
        }

        if *self.should_fail.lock().unwrap() {
            return Err("Mock error: create_file".into());
        }
        Ok(target_path)
    }

    fn rename(
        &self,
        path: &Path,
        new_name: &str,
        _: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::Rename(path.to_path_buf(), new_name.to_string()));

        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(err.clone().into());
        }

        if *self.should_fail.lock().unwrap() {
            return Err("Mock error: rename".into());
        }
        Ok(())
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        _: Option<isize>,
        _progress: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::DeleteItems(paths.to_vec()));

        let errors = self.errors.lock().unwrap();
        for path in paths {
            if let Some(err) = errors.get(path) {
                return Err(err.clone().into());
            }
        }

        if *self.should_fail.lock().unwrap() {
            return Err("Mock error: delete_items".into());
        }
        Ok(())
    }

    fn copy_items(
        &self,
        driver_srcs: &[PathBuf],
        dest: &Path,
        _: Option<isize>,
        _progress: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::CopyItems(driver_srcs.to_vec(), dest.to_path_buf()));

        {
            let errors = self.errors.lock().unwrap();
            if let Some(err) = errors.get(dest) {
                return Err(err.clone().into());
            }
            for src in driver_srcs {
                if let Some(err) = errors.get(src) {
                    return Err(err.clone().into());
                }
            }
        }

        if *self.should_fail.lock().unwrap() {
            return Err("Mock error: copy_items".into());
        }
        Ok(())
    }

    fn move_items(
        &self,
        driver_srcs: &[PathBuf],
        dest: &Path,
        _: Option<isize>,
        _progress: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::MoveItems(driver_srcs.to_vec(), dest.to_path_buf()));

        {
            let errors = self.errors.lock().unwrap();
            if let Some(err) = errors.get(dest) {
                return Err(err.clone().into());
            }
            for src in driver_srcs {
                if let Some(err) = errors.get(src) {
                    return Err(err.clone().into());
                }
            }
        }

        if *self.should_fail.lock().unwrap() {
            return Err("Mock error: move_items".into());
        }
        Ok(())
    }

    fn duplicate_item(
        &self,
        src: &Path,
        new_name: &str,
        _: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.calls.lock().unwrap().push(CallLog::DuplicateItem(
            src.to_path_buf(),
            new_name.to_string(),
        ));

        if let Some(err) = self.errors.lock().unwrap().get(src) {
            return Err(err.clone().into());
        }

        if *self.should_fail.lock().unwrap() {
            return Err("Mock error: duplicate_item".into());
        }
        Ok(())
    }

    fn update_last_modified(
        &self,
        path: &Path,
        _: std::time::SystemTime,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::UpdateLastModified(path.to_path_buf()));

        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(err.clone().into());
        }

        if *self.should_fail.lock().unwrap() {
            return Err("Mock error: update_last_modified".into());
        }
        Ok(())
    }

    fn compress_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        _: Option<isize>,
        _progress: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::CompressItems(srcs.to_vec(), dest.to_path_buf()));

        {
            let errors = self.errors.lock().unwrap();
            if let Some(err) = errors.get(dest) {
                return Err(err.clone().into());
            }
            for src in srcs {
                if let Some(err) = errors.get(src) {
                    return Err(err.clone().into());
                }
            }
        }

        if *self.should_fail.lock().unwrap() {
            return Err("Mock error: compress_items".into());
        }
        Ok(())
    }

    fn extract_items(
        &self,
        src: &Path,
        dest: &Path,
        _: Option<isize>,
        _progress: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::ExtractItems(src.to_path_buf(), dest.to_path_buf()));

        {
            let errors = self.errors.lock().unwrap();
            if let Some(err) = errors.get(src) {
                return Err(err.clone().into());
            }
            if let Some(err) = errors.get(dest) {
                return Err(err.clone().into());
            }
        }

        if *self.should_fail.lock().unwrap() {
            return Err("Mock error: extract_items".into());
        }
        Ok(())
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, Box<dyn std::error::Error>> {
        if *self.should_fail.lock().unwrap() {
            return Err("Mock error: get_item".into());
        }

        Ok(FileItem::new(
            path.file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "mock".to_string()),
            path.to_path_buf(),
            FileType::File,
            0,
            None,
            0,
        ))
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

pub type CompletionLog = (usize, Result<(), String>);

pub struct CapturingFileOperationNotifier {
    pub progress: Arc<Mutex<Vec<ProgressInfo>>>,
    pub completions: Arc<Mutex<Vec<CompletionLog>>>,
}

impl Default for CapturingFileOperationNotifier {
    fn default() -> Self {
        Self::new()
    }
}

impl CapturingFileOperationNotifier {
    pub fn new() -> Self {
        Self {
            progress: Arc::new(Mutex::new(Vec::new())),
            completions: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

unsafe impl Send for CapturingFileOperationNotifier {}
unsafe impl Sync for CapturingFileOperationNotifier {}

impl FileOperationNotifier for CapturingFileOperationNotifier {
    fn notify_progress(&self, info: ProgressInfo) {
        self.progress.lock().unwrap().push(info);
    }

    fn notify_complete(
        &self,
        op_type: usize,
        result: Result<(), Box<dyn std::error::Error + Send + Sync>>,
    ) {
        let res = result.map_err(|e| e.to_string());
        self.completions.lock().unwrap().push((op_type, res));
    }
}
