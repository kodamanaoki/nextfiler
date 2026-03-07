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

    /// パス文字列を (drive_id, item_path) に分割
    fn parse_drive_path(path: &Path) -> (String, String) {
        let path_str = path.to_string_lossy();
        let mut parts = path_str.splitn(2, '/');
        (
            parts.next().unwrap_or("").to_string(),
            parts.next().unwrap_or("").to_string(),
        )
    }

    async fn exists_async(&self, path: &Path) -> Result<bool, AppError> {
        let (drive_id, item_path) = Self::parse_drive_path(path);
        if drive_id.is_empty() {
            return Ok(false);
        }

        let token = self.get_token()?;
        let url = if item_path.is_empty() {
            format!("https://graph.microsoft.com/v1.0/drives/{}/root", drive_id)
        } else {
            format!(
                "https://graph.microsoft.com/v1.0/drives/{}/root:/{}",
                drive_id, item_path
            )
        };

        let response = self
            .client
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| AppError::SharePointError(e.to_string()))?;

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(false);
        }

        if !response.status().is_success() {
            let err_body = response.text().await.unwrap_or_default();
            return Err(AppError::SharePointError(format!(
                "Graph API error: {}",
                err_body
            )));
        }

        Ok(true)
    }

    async fn get_item_async(&self, path: &Path) -> Result<FileItem, AppError> {
        let (drive_id, item_path) = Self::parse_drive_path(path);
        if drive_id.is_empty() {
            return Err(AppError::PathNotFound(path.display().to_string()));
        }

        let token = self.get_token()?;
        let url = if item_path.is_empty() {
            format!("https://graph.microsoft.com/v1.0/drives/{}/root", drive_id)
        } else {
            format!(
                "https://graph.microsoft.com/v1.0/drives/{}/root:/{}",
                drive_id, item_path
            )
        };

        let response = self
            .client
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| AppError::SharePointError(e.to_string()))?;

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(AppError::PathNotFound(path.display().to_string()));
        }

        if !response.status().is_success() {
            let err_body = response.text().await.unwrap_or_default();
            return Err(AppError::SharePointError(format!(
                "Graph API error: {}",
                err_body
            )));
        }

        let gi: GraphItem = response
            .json()
            .await
            .map_err(|e| AppError::SharePointError(e.to_string()))?;

        let file_type = if gi.folder.is_some() {
            FileType::Directory
        } else {
            FileType::File
        };

        let last_modified = chrono::DateTime::parse_from_rfc3339(&gi.last_modified)
            .ok()
            .map(SystemTime::from);

        Ok(FileItem::new(
            gi.name,
            path.join(&gi.id), // FIXME: path.join だと drive_id/item_path/id になる。Navigatorはそのままのパスを期待するか？ 既存の実装に合わせる。
            file_type,
            gi.size,
            last_modified,
            0,
        ))
    }

    async fn create_dir_async(&self, parent_path: &Path, name: &str) -> Result<(), AppError> {
        let (drive_id, item_path) = Self::parse_drive_path(parent_path);
        let token = self.get_token()?;

        let url = if item_path.is_empty() {
            format!(
                "https://graph.microsoft.com/v1.0/drives/{}/root/children",
                drive_id
            )
        } else {
            format!(
                "https://graph.microsoft.com/v1.0/drives/{}/root:/{}:/children",
                drive_id, item_path
            )
        };

        let body = serde_json::json!({
            "name": name,
            "folder": {},
            "@microsoft.graph.conflictBehavior": "fail"
        });

        let response = self
            .client
            .post(&url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::SharePointError(e.to_string()))?;

        if !response.status().is_success() {
            let err_body = response.text().await.unwrap_or_default();
            return Err(AppError::SharePointError(format!(
                "Failed to create directory: {}",
                err_body
            )));
        }

        Ok(())
    }

    async fn create_file_async(&self, parent_path: &Path, name: &str) -> Result<PathBuf, AppError> {
        let (drive_id, item_path) = Self::parse_drive_path(parent_path);
        let token = self.get_token()?;

        let url = if item_path.is_empty() {
            format!(
                "https://graph.microsoft.com/v1.0/drives/{}/root:/{}:/content",
                drive_id, name
            )
        } else {
            format!(
                "https://graph.microsoft.com/v1.0/drives/{}/root:/{}/{}:/content",
                drive_id, item_path, name
            )
        };

        let response = self
            .client
            .put(&url)
            .bearer_auth(token)
            .body(vec![]) // 空ファイル
            .send()
            .await
            .map_err(|e| AppError::SharePointError(e.to_string()))?;

        if !response.status().is_success() {
            let err_body = response.text().await.unwrap_or_default();
            return Err(AppError::SharePointError(format!(
                "Failed to create file: {}",
                err_body
            )));
        }

        Ok(parent_path.join(name))
    }

    async fn copy_item_async(
        &self,
        src: &Path,
        dest_parent: &Path,
        new_name: Option<&str>,
    ) -> Result<(), AppError> {
        let (src_drive_id, src_item_id) = Self::parse_drive_path(src);
        let (dest_drive_id, dest_item_id) = Self::parse_drive_path(dest_parent);

        if src_drive_id != dest_drive_id {
            return Err(AppError::SharePointError(
                "Cross-drive copy is not supported".to_string(),
            ));
        }

        let token = self.get_token()?;
        let url = format!(
            "https://graph.microsoft.com/v1.0/drives/{}/items/{}/copy",
            src_drive_id, src_item_id
        );

        let mut body = serde_json::json!({
            "parentReference": { "driveId": dest_drive_id, "id": dest_item_id }
        });
        if let Some(name) = new_name {
            body["name"] = serde_json::json!(name);
        }

        let response = self
            .client
            .post(&url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::SharePointError(e.to_string()))?;

        if !response.status().is_success() {
            let err_body = response.text().await.unwrap_or_default();
            return Err(AppError::SharePointError(format!(
                "Failed to copy item: {}",
                err_body
            )));
        }

        Ok(())
    }

    async fn move_item_async(&self, src: &Path, dest_parent: &Path) -> Result<(), AppError> {
        let (src_drive_id, src_item_id) = Self::parse_drive_path(src);
        let (dest_drive_id, dest_item_id) = Self::parse_drive_path(dest_parent);

        if src_drive_id != dest_drive_id {
            return Err(AppError::SharePointError(
                "Cross-drive move is not supported".to_string(),
            ));
        }

        let token = self.get_token()?;
        let url = format!(
            "https://graph.microsoft.com/v1.0/drives/{}/items/{}",
            src_drive_id, src_item_id
        );

        let body = serde_json::json!({
            "parentReference": { "id": dest_item_id }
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
                "Failed to move item: {}",
                err_body
            )));
        }

        Ok(())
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

    fn exists(&self, path: &Path) -> bool {
        let rt = tokio::runtime::Handle::current();
        rt.block_on(self.exists_async(path)).unwrap_or(false)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        // SP-004 で対応予定。本タスクでの site_id 対応見送りに伴い、引き続き空ベクタを返す
        Ok(vec![])
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        let rt = tokio::runtime::Handle::current();
        rt.block_on(self.get_item_async(path))
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }
}

impl WritableFileSystem for SharePointFileSystem {
    fn create_dir(&self, parent_path: &Path, _owner: Option<isize>) -> Result<(), AppError> {
        let rt = tokio::runtime::Handle::current();
        let name = parent_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let parent_dir = parent_path.parent().unwrap_or_else(|| Path::new(""));
        rt.block_on(self.create_dir_async(parent_dir, &name))
    }

    fn create_file(&self, parent_path: &Path, base_name: &str) -> Result<PathBuf, AppError> {
        let rt = tokio::runtime::Handle::current();
        rt.block_on(self.create_file_async(parent_path, base_name))
    }

    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        let rt = tokio::runtime::Handle::current();
        rt.block_on(async {
            let token = self.get_token()?;

            // target は "{drive_id}/{item_id}"
            let (drive_id, item_id) = Self::parse_drive_path(target);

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
                let (drive_id, item_id) = Self::parse_drive_path(path);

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
        srcs: &[PathBuf],
        dest: &Path,
        _owner: Option<isize>,
        _progress_callback: Option<
            &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync),
        >,
        _cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        let rt = tokio::runtime::Handle::current();
        rt.block_on(async {
            for src in srcs {
                self.copy_item_async(src, dest, None).await?;
            }
            Ok(())
        })
    }

    fn move_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        _owner: Option<isize>,
        _progress_callback: Option<
            &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync),
        >,
        _cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        let rt = tokio::runtime::Handle::current();
        rt.block_on(async {
            for src in srcs {
                self.move_item_async(src, dest).await?;
            }
            Ok(())
        })
    }

    fn duplicate_item(
        &self,
        src: &Path,
        new_name: &str,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        let rt = tokio::runtime::Handle::current();
        let dest_parent = src.parent().unwrap_or_else(|| Path::new(""));
        rt.block_on(self.copy_item_async(src, dest_parent, Some(new_name)))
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
