use crate::domain::error::AppError;
use crate::domain::file_system::{
    CompressibleFileSystem, FileItem, FileSystem, FileType, ProgressInfo, WritableFileSystem,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub struct MockFileSystem {
    pub existing_paths: Vec<PathBuf>,
    pub calls: Arc<Mutex<Vec<CallLog>>>,
    pub should_fail: Arc<Mutex<bool>>,
    pub errors: Arc<Mutex<HashMap<PathBuf, String>>>,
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
    UpdateTimestamps(PathBuf),
    CompressItems(Vec<PathBuf>, PathBuf),
    ExtractItems(PathBuf, PathBuf),
}

impl MockFileSystem {
    pub fn new(paths: Vec<&str>) -> Self {
        Self {
            existing_paths: paths.iter().map(PathBuf::from).collect(),
            calls: Arc::new(Mutex::new(Vec::new())),
            should_fail: Arc::new(Mutex::new(false)),
            errors: Arc::new(Mutex::new(HashMap::new())),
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
    fn list_directory(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::ListDirectory(path.to_path_buf()));

        if !self.exists(path) {
            return Err(AppError::PathNotFound(path.display().to_string()));
        }

        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone()));
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: list_directory".to_string()));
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
        let normalized_p = crate::domain::virtual_path::normalize_path_buf(&p);
        self.existing_paths.contains(&normalized_p)
            || p.as_os_str().is_empty()
            || p == Path::new(".")
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: list_drives".to_string()));
        }
        Ok(vec!["C:\\".to_string()])
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: get_item".to_string()));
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

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    fn as_compressible(&self) -> Option<&dyn CompressibleFileSystem> {
        Some(self)
    }

    fn fs_type_id(&self) -> std::any::TypeId {
        std::any::TypeId::of::<Self>()
    }
}

impl WritableFileSystem for MockFileSystem {
    fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::SetAttributes(path.to_path_buf(), attributes));

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: set_attributes".to_string()));
        }
        Ok(())
    }

    fn create_dir(&self, path: &Path, _: Option<isize>) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::CreateDir(path.to_path_buf()));

        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone()));
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: create_dir".to_string()));
        }
        Ok(())
    }

    fn create_file(&self, path: &Path, name: &str) -> Result<PathBuf, AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::CreateFile(path.to_path_buf(), name.to_string()));

        let target_path = path.join(name);
        if let Some(err) = self.errors.lock().unwrap().get(&target_path) {
            return Err(AppError::Unknown(err.clone()));
        }
        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone()));
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: create_file".to_string()));
        }
        Ok(target_path)
    }

    fn rename(&self, path: &Path, new_name: &str, _: Option<isize>) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::Rename(path.to_path_buf(), new_name.to_string()));

        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone()));
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: rename".to_string()));
        }
        Ok(())
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        _: Option<isize>,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        if _cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(AppError::OperationCancelled);
        }

        self.calls
            .lock()
            .unwrap()
            .push(CallLog::DeleteItems(paths.to_vec()));

        let errors = self.errors.lock().unwrap();
        for path in paths {
            if let Some(err) = errors.get(path) {
                return Err(AppError::Unknown(err.clone()));
            }
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: delete_items".to_string()));
        }
        Ok(())
    }

    fn copy_items(
        &self,
        driver_srcs: &[PathBuf],
        dest: &Path,
        _: Option<isize>,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        if _cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(AppError::OperationCancelled);
        }

        self.calls
            .lock()
            .unwrap()
            .push(CallLog::CopyItems(driver_srcs.to_vec(), dest.to_path_buf()));

        {
            let errors = self.errors.lock().unwrap();
            if let Some(err) = errors.get(dest) {
                return Err(AppError::Unknown(err.clone()));
            }
            for src in driver_srcs {
                if let Some(err) = errors.get(src) {
                    return Err(AppError::Unknown(err.clone()));
                }
            }
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: copy_items".to_string()));
        }
        Ok(())
    }

    fn move_items(
        &self,
        driver_srcs: &[PathBuf],
        dest: &Path,
        _: Option<isize>,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        if _cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(AppError::OperationCancelled);
        }

        self.calls
            .lock()
            .unwrap()
            .push(CallLog::MoveItems(driver_srcs.to_vec(), dest.to_path_buf()));

        {
            let errors = self.errors.lock().unwrap();
            if let Some(err) = errors.get(dest) {
                return Err(AppError::Unknown(err.clone()));
            }
            for src in driver_srcs {
                if let Some(err) = errors.get(src) {
                    return Err(AppError::Unknown(err.clone()));
                }
            }
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: move_items".to_string()));
        }
        Ok(())
    }

    fn duplicate_item(&self, src: &Path, new_name: &str, _: Option<isize>) -> Result<(), AppError> {
        self.calls.lock().unwrap().push(CallLog::DuplicateItem(
            src.to_path_buf(),
            new_name.to_string(),
        ));

        if let Some(err) = self.errors.lock().unwrap().get(src) {
            return Err(AppError::Unknown(err.clone()));
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: duplicate_item".to_string()));
        }
        Ok(())
    }

    fn update_timestamps(
        &self,
        path: &Path,
        _created: Option<std::time::SystemTime>,
        _modified: Option<std::time::SystemTime>,
        _accessed: Option<std::time::SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::UpdateTimestamps(path.to_path_buf()));

        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone()));
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown(
                "Mock error: update_timestamps".to_string(),
            ));
        }
        Ok(())
    }
}

impl CompressibleFileSystem for MockFileSystem {
    fn compress_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        _: Option<isize>,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::CompressItems(srcs.to_vec(), dest.to_path_buf()));

        {
            let errors = self.errors.lock().unwrap();
            if let Some(err) = errors.get(dest) {
                return Err(AppError::Unknown(err.clone()));
            }
            for src in srcs {
                if let Some(err) = errors.get(src) {
                    return Err(AppError::Unknown(err.clone()));
                }
            }
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: compress_items".to_string()));
        }
        Ok(())
    }

    fn extract_items(
        &self,
        src: &Path,
        dest: &Path,
        _: Option<isize>,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::ExtractItems(src.to_path_buf(), dest.to_path_buf()));

        {
            let errors = self.errors.lock().unwrap();
            if let Some(err) = errors.get(src) {
                return Err(AppError::Unknown(err.clone()));
            }
            if let Some(err) = errors.get(dest) {
                return Err(AppError::Unknown(err.clone()));
            }
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: extract_items".to_string()));
        }
        Ok(())
    }
}
