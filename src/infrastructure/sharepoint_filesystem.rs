use crate::application::auth_service::AuthService;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, FileType, WritableFileSystem};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

#[derive(Deserialize, Debug)]
struct GraphResponse<T> {
    value: Vec<T>,
}

#[derive(Deserialize, Debug)]
#[allow(dead_code)]
struct GraphDrive {
    id: String,
    name: String,
}

#[derive(Deserialize, Debug)]
struct GraphItem {
    id: String,
    name: String,
    size: u64,
    folder: Option<serde_json::Value>,
    #[serde(rename = "lastModifiedDateTime")]
    last_modified: String,
}

pub struct SharePointFileSystem {
    auth_service: Arc<AuthService>,
    client: reqwest::Client,
}

impl SharePointFileSystem {
    pub fn new(auth_service: Arc<AuthService>) -> Self {
        Self {
            auth_service,
            client: reqwest::Client::new(),
        }
    }

    fn get_token(&self) -> Result<String, AppError> {
        self.auth_service.get_access_token()
    }

    /// site_url (host/sites/name) から site_id を解決
    #[allow(dead_code)]
    async fn resolve_site_id(&self, site_url: &str) -> Result<String, AppError> {
        let token = self.get_token()?;
        let url = format!(
            "https://graph.microsoft.com/v1.0/sites/{}",
            site_url.replace('/', ":/")
        );

        let response = self
            .client
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| AppError::SharePointError(e.to_string()))?;

        if !response.status().is_success() {
            let err_body = response.text().await.unwrap_or_default();
            return Err(AppError::SharePointError(format!(
                "Failed to resolve site: {}",
                err_body
            )));
        }

        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AppError::SharePointError(e.to_string()))?;

        json["id"]
            .as_str()
            .map(|s| s.to_string())
            .ok_or_else(|| AppError::SharePointError("Site ID not found in response".to_string()))
    }

    /// site_id と library_name から drive_id を解決
    #[allow(dead_code)]
    async fn resolve_drive_id(
        &self,
        site_id: &str,
        library_name: &str,
    ) -> Result<String, AppError> {
        let token = self.get_token()?;
        let url = format!("https://graph.microsoft.com/v1.0/sites/{}/drives", site_id);

        let response = self
            .client
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| AppError::SharePointError(e.to_string()))?;

        let json: GraphResponse<GraphDrive> = response
            .json()
            .await
            .map_err(|e| AppError::SharePointError(e.to_string()))?;

        json.value
            .iter()
            .find(|d| d.name == library_name)
            .map(|d| d.id.clone())
            .ok_or_else(|| AppError::SharePointError(format!("Drive not found: {}", library_name)))
    }

    async fn list_directory_async(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
        // 現在の Navigator 実装では path は "{drive_id}/{item_path}" の形式で渡される想定
        // しかし VirtualPath::parse_sharepoint_url では drive_id = library_name としている
        // ここで暫定的にパースして処理する
        let path_str = path.to_string_lossy();
        let mut parts = path_str.splitn(2, '/');
        let drive_id_or_name = parts.next().unwrap_or("");
        let item_path = parts.next().unwrap_or("");

        let token = self.get_token()?;

        // drive_id が本物の ID かチェック (uuid的な形式か)
        // とりあえず drive_id をそのまま使ってみる
        let url = if item_path.is_empty() {
            format!(
                "https://graph.microsoft.com/v1.0/drives/{}/root/children",
                drive_id_or_name
            )
        } else {
            format!(
                "https://graph.microsoft.com/v1.0/drives/{}/root:/{}:/children",
                drive_id_or_name, item_path
            )
        };

        let response = self
            .client
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| AppError::SharePointError(e.to_string()))?;

        if !response.status().is_success() {
            let err_body = response.text().await.unwrap_or_default();
            return Err(AppError::SharePointError(format!(
                "Graph API error: {}",
                err_body
            )));
        }

        let json: GraphResponse<GraphItem> = response
            .json()
            .await
            .map_err(|e| AppError::SharePointError(e.to_string()))?;

        let mut items = Vec::new();
        for gi in json.value {
            let file_type = if gi.folder.is_some() {
                FileType::Directory
            } else {
                FileType::File
            };

            // last_modified のパース (ISO 8601)
            let last_modified = chrono::DateTime::parse_from_rfc3339(&gi.last_modified)
                .ok()
                .map(SystemTime::from);

            items.push(FileItem::new(
                gi.name,
                path.join(&gi.id), // IDをパスとして保持するか、名前を保持するかは要検討。Navigatorは名前を期待することが多い。
                file_type,
                gi.size,
                last_modified,
                0, // attributes
            ));
        }

        Ok(items)
    }
}

impl FileSystem for SharePointFileSystem {
    fn list_directory(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
        let rt = tokio::runtime::Handle::current();
        rt.block_on(self.list_directory_async(path))
    }

    fn exists(&self, _path: &Path) -> bool {
        // TODO
        true
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    fn get_item(&self, _path: &Path) -> Result<FileItem, AppError> {
        Err(AppError::Unsupported)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }
}

impl WritableFileSystem for SharePointFileSystem {
    fn create_dir(&self, _parent_path: &Path, _owner: Option<isize>) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    fn create_file(&self, _parent_path: &Path, _base_name: &str) -> Result<PathBuf, AppError> {
        Err(AppError::Unsupported)
    }

    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        let rt = tokio::runtime::Handle::current();
        rt.block_on(async {
            let token = self.get_token()?;

            // target は "{drive_id}/{item_id}"
            let path_str = target.to_string_lossy();
            let mut parts = path_str.splitn(2, '/');
            let drive_id = parts.next().unwrap_or("");
            let item_id = parts.next().unwrap_or("");

            let url = format!(
                "https://graph.microsoft.com/v1.0/drives/{}/items/{}",
                drive_id, item_id
            );
            let body = serde_json::json!({
                "name": new_name
            });

            let response = self
                .client
                .patch(&url)
                .bearer_auth(token)
                .json(&body)
                .send()
                .await
                .map_err(|e| AppError::SharePointError(e.to_string()))?;

            if !response.status().is_success() {
                let err_body = response.text().await.unwrap_or_default();
                return Err(AppError::SharePointError(format!(
                    "Failed to rename: {}",
                    err_body
                )));
            }

            Ok(())
        })
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        _owner: Option<isize>,
        _progress_callback: Option<
            &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync),
        >,
        _cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        let rt = tokio::runtime::Handle::current();
        rt.block_on(async {
            let token = self.get_token()?;

            for path in paths {
                let path_str = path.to_string_lossy();
                let mut parts = path_str.splitn(2, '/');
                let drive_id = parts.next().unwrap_or("");
                let item_id = parts.next().unwrap_or("");

                let url = format!(
                    "https://graph.microsoft.com/v1.0/drives/{}/items/{}",
                    drive_id, item_id
                );
                let response = self
                    .client
                    .delete(&url)
                    .bearer_auth(token.clone())
                    .send()
                    .await
                    .map_err(|e| AppError::SharePointError(e.to_string()))?;

                if !response.status().is_success() {
                    let err_body = response.text().await.unwrap_or_default();
                    log::error!("Failed to delete {}: {}", path.display(), err_body);
                }
            }
            Ok(())
        })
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
        Err(AppError::Unsupported)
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
        Err(AppError::Unsupported)
    }

    fn duplicate_item(
        &self,
        _src: &Path,
        _new_name: &str,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    fn update_timestamps(
        &self,
        _path: &Path,
        _created: Option<SystemTime>,
        _modified: Option<SystemTime>,
        _accessed: Option<SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }
}
