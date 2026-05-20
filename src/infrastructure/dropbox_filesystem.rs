use crate::application::auth_service::AuthService;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, ProgressInfo, WritableFileSystem};
use crate::infrastructure::async_utils::block_on_async;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

pub mod api;
pub mod models;
pub(crate) mod reader;
pub(crate) mod writer;

pub const API_BASE_URL: &str = "https://api.dropboxapi.com/2";
pub const CONTENT_BASE_URL: &str = "https://content.dropboxapi.com/2";

pub struct DropboxFileSystem {
    pub(super) auth_service: Arc<AuthService>,
    pub(super) client: reqwest::Client,
    pub(super) api_base_url: String,
    pub(super) content_base_url: String,
}

impl DropboxFileSystem {
    pub fn new(auth_service: Arc<AuthService>) -> Self {
        Self {
            auth_service,
            client: reqwest::Client::new(),
            api_base_url: API_BASE_URL.to_string(),
            content_base_url: CONTENT_BASE_URL.to_string(),
        }
    }

    pub(super) fn get_token(&self) -> Result<String, AppError> {
        self.auth_service.get_access_token()
    }
}

// ─── FileSystem トレイト実装 ───────────────────────────────────────────────

impl FileSystem for DropboxFileSystem {
    fn list_directory(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
        block_on_async(self.list_children_async(path))?
    }

    fn exists(&self, path: &Path) -> bool {
        block_on_async(self.get_metadata_async(path))
            .ok()
            .and_then(|r| r.ok())
            .is_some()
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        block_on_async(self.get_metadata_async(path))?
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        reader::open_read(self, path)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    fn fs_type_id(&self) -> std::any::TypeId {
        std::any::TypeId::of::<DropboxFileSystem>()
    }
}

// ─── WritableFileSystem トレイト実装 ──────────────────────────────────────

impl WritableFileSystem for DropboxFileSystem {
    fn create_dir(&self, parent_path: &Path, _owner: Option<isize>) -> Result<(), AppError> {
        block_on_async(self.create_dir_async(parent_path))?
    }

    fn create_file(&self, parent_path: &Path, base_name: &str) -> Result<PathBuf, AppError> {
        block_on_async(self.create_file_async(parent_path, base_name))?
    }

    fn rename(
        &self,
        target: &Path,
        new_name: &str,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        block_on_async(self.rename_async(target, new_name))?
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        block_on_async(self.delete_items_async(paths, progress_callback, cancellation_token))?
    }

    fn copy_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        block_on_async(self.copy_items_async(srcs, dest, progress_callback, cancellation_token))?
    }

    fn move_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        block_on_async(self.move_items_async(srcs, dest, progress_callback, cancellation_token))?
    }

    fn duplicate_item(
        &self,
        src: &Path,
        new_name: &str,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        let parent = src.parent().unwrap_or(src);
        block_on_async(self.copy_item_async(src, parent, Some(new_name)))?
    }

    fn update_timestamps(
        &self,
        path: &Path,
        _created: Option<SystemTime>,
        modified: Option<SystemTime>,
        _accessed: Option<SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        if let Some(mtime) = modified {
            block_on_async(self.update_modified_time_async(path, mtime))??;
        }
        Ok(())
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Ok(())
    }

    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        writer::open_write(self, path, size_hint, progress_callback, cancellation_token)
    }
}
