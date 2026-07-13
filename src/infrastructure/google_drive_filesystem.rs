use crate::application::auth_service::AuthService;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    FileItem, FileSystem, ListingSink, ProgressInfo, TransferDest, TrashedItem, WritableFileSystem,
};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::async_utils::block_on_async;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

pub mod api;
pub mod models;
pub(crate) mod reader;
pub(crate) mod writer;

#[cfg(test)]
#[path = "google_drive_filesystem/tests.rs"]
mod tests;

/// Google Drive REST API v3 のベース URL
pub const BASE_URL: &str = "https://www.googleapis.com/drive/v3";

pub struct GoogleDriveFileSystem {
    pub(super) auth_service: Arc<AuthService>,
    pub(super) client: reqwest::Client,
    pub(super) base_url: String,
}

impl GoogleDriveFileSystem {
    pub fn new(auth_service: Arc<AuthService>) -> Self {
        Self {
            auth_service,
            client: crate::infrastructure::http_client::new_client(),
            base_url: BASE_URL.to_string(),
        }
    }

    /// テスト用にベース URL を差し替える
    pub fn with_base_url(mut self, url: &str) -> Self {
        self.base_url = url.to_string();
        self
    }

    pub(super) fn get_token(&self) -> Result<String, AppError> {
        self.auth_service.get_access_token()
    }
}

// ─── FileSystem トレイト実装 ───────────────────────────────────────────────

impl FileSystem for GoogleDriveFileSystem {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        _cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let items = block_on_async(self.list_children_async(path))??;
        sink.push_batch(items);
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        block_on_async(self.get_file_async(path))
            .ok()
            .and_then(|r| r.ok())
            .is_some()
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        block_on_async(self.get_file_async(path))?
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        reader::open_read(self, path)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    fn resolve_virtual_path(&self, path: VirtualPath) -> VirtualPath {
        let VirtualPath::GoogleDrive { ref segments } = path else {
            return path;
        };
        if segments.len() != 1 {
            return path;
        }
        let (folder_id, _) = &segments[0];
        if folder_id == "root" {
            return path;
        }
        let folder_id = folder_id.clone();

        let file = match block_on_async(self.get_drive_file_async(&folder_id))
            .ok()
            .and_then(|r| r.ok())
        {
            Some(f) => f,
            None => return path,
        };

        let current_name = file.name.clone();
        let parent_id = match file.parents.into_iter().next() {
            Some(id) => id,
            None => {
                return VirtualPath::GoogleDrive {
                    segments: vec![(folder_id, current_name)],
                };
            }
        };

        let parent_name = if parent_id == "root" {
            "Google Drive".to_string()
        } else {
            block_on_async(self.get_drive_file_async(&parent_id))
                .ok()
                .and_then(|r| r.ok())
                .map(|f| f.name)
                .unwrap_or_default()
        };

        VirtualPath::GoogleDrive {
            segments: vec![(parent_id, parent_name), (folder_id, current_name)],
        }
    }
}

// ─── WritableFileSystem トレイト実装 ──────────────────────────────────────

impl WritableFileSystem for GoogleDriveFileSystem {
    fn create_dir(&self, parent_path: &Path, _owner: Option<isize>) -> Result<PathBuf, AppError> {
        block_on_async(self.create_dir_async(parent_path))?
    }

    fn create_file(&self, parent_path: &Path, base_name: &str) -> Result<PathBuf, AppError> {
        block_on_async(self.create_file_async(parent_path, base_name))?
    }

    /// Google Drive はファイル本体への書き込み前に、`create_file` で実 id を取得する必要がある。
    fn requires_create_before_write(&self) -> bool {
        true
    }

    fn resolve_existing(&self, dir: &Path, name: &str) -> Result<Option<PathBuf>, AppError> {
        block_on_async(self.resolve_existing_async(dir, name))?
    }

    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        block_on_async(self.rename_async(target, new_name))?
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        // クラウドはごみ箱内パスを捕捉できないため空 Vec を返す（Undo 対象外）。
        block_on_async(self.delete_items_async(
            paths,
            names,
            progress_callback,
            cancellation_token,
        ))??;
        Ok(Vec::new())
    }

    fn copy_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest: &Path,
        _owner: Option<isize>,
        _conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        // クラウドは実宛先を捕捉できないため空 Vec を返す（Undo 対象外）。
        block_on_async(self.copy_items_async(
            srcs,
            names,
            dest,
            progress_callback,
            cancellation_token,
        ))??;
        Ok(Vec::new())
    }

    fn move_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest: &Path,
        _owner: Option<isize>,
        _conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        // クラウドは実宛先を捕捉できないため空 Vec を返す（Undo 対象外）。
        block_on_async(self.move_items_async(
            srcs,
            names,
            dest,
            progress_callback,
            cancellation_token,
        ))??;
        Ok(Vec::new())
    }

    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        // フラット ID パスでは `src.parent()` が複製先を導けないため、呼び出し元が渡す
        // 複製先フォルダー (`dest_dir`) をそのまま親 ID として使う。
        block_on_async(self.copy_item_async(src, dest_dir, Some(new_name)))?
    }

    fn update_timestamps(
        &self,
        path: &Path,
        _created: Option<SystemTime>,
        modified: Option<SystemTime>,
        _accessed: Option<SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        let Some(mtime) = modified else {
            return Ok(());
        };
        block_on_async(self.update_modified_time_async(path, mtime))?
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Err(AppError::Unsupported)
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
