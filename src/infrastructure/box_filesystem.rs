use crate::application::auth_service::AuthService;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, ListingSink};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::async_utils::block_on_async;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

pub mod api;
pub mod models;
pub(crate) mod reader;

#[cfg(test)]
#[path = "box_filesystem/tests.rs"]
mod tests;

/// Box Content API v2 のベース URL
pub const BASE_URL: &str = "https://api.box.com/2.0";

pub struct BoxFileSystem {
    pub(super) auth_service: Arc<AuthService>,
    pub(super) client: reqwest::Client,
    pub(super) base_url: String,
}

impl BoxFileSystem {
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

// ─── FileSystem トレイト実装（読み取り） ──────────────────────────────────────

impl FileSystem for BoxFileSystem {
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
        block_on_async(self.get_entry_async(path))
            .ok()
            .and_then(|r| r.ok())
            .is_some()
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        block_on_async(self.get_entry_async(path))?
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        reader::open_read(self, path)
    }

    /// 単一セグメントの Box パス（アドレスバー直接入力等）に親フォルダー情報を
    /// API で補完し、go_up() が機能するようにする。Google Drive と同方針。
    fn resolve_virtual_path(&self, path: VirtualPath) -> VirtualPath {
        let VirtualPath::Box { ref segments } = path else {
            return path;
        };
        if segments.len() != 1 {
            return path;
        }
        let (folder_id, _) = &segments[0];
        if folder_id == models::ROOT_ID {
            return path;
        }
        let folder_id = folder_id.clone();

        let file = match block_on_async(self.get_box_folder_async(&folder_id))
            .ok()
            .and_then(|r| r.ok())
        {
            Some(f) => f,
            None => return path,
        };

        let current_name = file.name.clone();
        let parent = match file.parent {
            Some(p) => p,
            None => {
                return VirtualPath::Box {
                    segments: vec![(folder_id, current_name)],
                };
            }
        };

        let parent_name = if parent.id == models::ROOT_ID {
            "Box".to_string()
        } else {
            parent.name
        };

        VirtualPath::Box {
            segments: vec![(parent.id, parent_name), (folder_id, current_name)],
        }
    }
}
