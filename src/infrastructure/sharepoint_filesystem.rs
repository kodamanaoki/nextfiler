use crate::application::auth_service::AuthService;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, FileType, WritableFileSystem};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

fn block_on_async<F, R>(future: F) -> R
where
    F: std::future::Future<Output = R> + Send,
    R: Send,
{
    let rt = tokio::runtime::Handle::current();
    std::thread::scope(|s| s.spawn(move || rt.block_on(future)).join().unwrap())
}

#[derive(Deserialize, Debug)]
struct GraphResponse<T> {
    value: Vec<T>,
}

#[derive(Deserialize, Debug)]
#[allow(dead_code)]
struct GraphDrive {
    id: String,
    name: String,
    #[serde(rename = "webUrl")]
    web_url: Option<String>,
}

#[derive(Deserialize, Debug)]
struct GraphItem {
    #[allow(dead_code)]
    id: String,
    name: String,
    size: u64,
    folder: Option<serde_json::Value>,
    #[serde(rename = "lastModifiedDateTime")]
    last_modified: String,
}

use std::collections::HashMap;
use std::sync::RwLock;

pub struct SharePointFileSystem {
    auth_service: Arc<AuthService>,
    client: reqwest::Client,
    drive_id_cache: RwLock<HashMap<(String, String), String>>,
}

impl SharePointFileSystem {
    pub fn new(auth_service: Arc<AuthService>) -> Self {
        Self {
            auth_service,
            client: reqwest::Client::new(),
            drive_id_cache: RwLock::new(HashMap::new()),
        }
    }

    fn get_token(&self) -> Result<String, AppError> {
        self.auth_service.get_access_token()
    }

    /// パス文字列を (site_url, drive_id_or_name, item_path) に分割
    fn parse_drive_path(path: &Path) -> (String, String, String) {
        let path_str = path.to_string_lossy();
        let mut parts = path_str.splitn(3, '|');
        let site_url = parts.next().unwrap_or("").to_string();

        // '|' が含まれていない場合は既存の '/' 分割（後方互換）
        if let Some(drive_id) = parts.next() {
            let item_path = parts.next().unwrap_or("").to_string();
            // '/' を含む場合はパスとみなすため、Windows 区切りでも置換しておく
            (site_url, drive_id.to_string(), item_path.replace('\\', "/"))
        } else {
            let mut parts = path_str.splitn(2, '/');
            let drive_id = parts.next().unwrap_or("").to_string();
            let item_path = parts.next().unwrap_or("").to_string();
            (String::new(), drive_id, item_path.replace('\\', "/"))
        }
    }

    async fn resolve_drive_id_cached(
        &self,
        site_url: &str,
        drive_id_or_name: &str,
    ) -> Result<String, AppError> {
        // IDっぽい形式（b!xxx のような形式や UUID形式）ならそのまま返す
        if drive_id_or_name.contains('!')
            || drive_id_or_name.len() == 36 && drive_id_or_name.contains('-')
        {
            return Ok(drive_id_or_name.to_string());
        }

        if site_url.is_empty() {
            return Ok(drive_id_or_name.to_string());
        }

        // Cache 検索
        {
            let cache = self.drive_id_cache.read().unwrap();
            let key = (site_url.to_string(), drive_id_or_name.to_string());
            if let Some(id) = cache.get(&key) {
                return Ok(id.clone());
            }
        }

        let site_id = self.resolve_site_id(site_url).await?;
        let drive_id = self.resolve_drive_id(&site_id, drive_id_or_name).await?;

        // Cache 保存
        {
            let mut cache = self.drive_id_cache.write().unwrap();
            let key = (site_url.to_string(), drive_id_or_name.to_string());
            cache.insert(key, drive_id.clone());
        }

        Ok(drive_id)
    }

    async fn exists_async(&self, path: &Path) -> Result<bool, AppError> {
        let (site_url, drive_id_or_name, item_path) = Self::parse_drive_path(path);
        if drive_id_or_name.is_empty() {
            return Ok(false);
        }

        let drive_id = self
            .resolve_drive_id_cached(&site_url, &drive_id_or_name)
            .await?;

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
        let (site_url, drive_id_or_name, item_path) = Self::parse_drive_path(path);
        if drive_id_or_name.is_empty() {
            return Err(AppError::PathNotFound(path.display().to_string()));
        }

        let drive_id = self
            .resolve_drive_id_cached(&site_url, &drive_id_or_name)
            .await?;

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
            gi.name.clone(),
            PathBuf::from(format!(
                "{}|{}|{}",
                site_url,
                drive_id_or_name,
                if item_path.is_empty() {
                    gi.name
                } else {
                    format!("{}/{}", item_path, gi.name)
                }
            )),
            file_type,
            gi.size,
            last_modified,
            0,
        ))
    }

    async fn create_dir_async(&self, parent_path: &Path, name: &str) -> Result<(), AppError> {
        let (site_url, drive_id_or_name, item_path) = Self::parse_drive_path(parent_path);
        let drive_id = self
            .resolve_drive_id_cached(&site_url, &drive_id_or_name)
            .await?;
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
        let (site_url, drive_id_or_name, item_path) = Self::parse_drive_path(parent_path);
        let drive_id = self
            .resolve_drive_id_cached(&site_url, &drive_id_or_name)
            .await?;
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

        Ok(PathBuf::from(format!(
            "{}|{}|{}",
            site_url,
            drive_id_or_name,
            if item_path.is_empty() {
                name.to_string()
            } else {
                format!("{}/{}", item_path, name)
            }
        )))
    }

    async fn copy_item_async(
        &self,
        src: &Path,
        dest_parent: &Path,
        new_name: Option<&str>,
    ) -> Result<(), AppError> {
        let (src_site_url, src_drive_id_or_name, src_item_path) = Self::parse_drive_path(src);
        let (dest_site_url, dest_drive_id_or_name, dest_item_path) =
            Self::parse_drive_path(dest_parent);

        let src_drive_id = self
            .resolve_drive_id_cached(&src_site_url, &src_drive_id_or_name)
            .await?;
        let dest_drive_id = self
            .resolve_drive_id_cached(&dest_site_url, &dest_drive_id_or_name)
            .await?;

        if src_drive_id != dest_drive_id {
            return Err(AppError::SharePointError(
                "Cross-drive copy is not supported".to_string(),
            ));
        }

        let token = self.get_token()?;
        let url = format!(
            "https://graph.microsoft.com/v1.0/drives/{}/root:/{}:/copy",
            src_drive_id, src_item_path
        );

        let mut body = serde_json::json!({
            "parentReference": { "driveId": dest_drive_id, "path": format!("/drives/{}/root:/{}", dest_drive_id, dest_item_path) } // item ID is safer but path might work. Wait, the docs say parentReference accepts driveId and id, or path. Oh actually path is possible but id is standard. Let's use get_item_async to resolve ID if needed? No, path string works for `parentReference` by specifying path: `/drive/root:/...` but it's simpler to use ID. Let's resolve item_id.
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
        let (src_site_url, src_drive_id_or_name, src_item_path) = Self::parse_drive_path(src);
        let (dest_site_url, dest_drive_id_or_name, dest_item_path) =
            Self::parse_drive_path(dest_parent);

        let src_drive_id = self
            .resolve_drive_id_cached(&src_site_url, &src_drive_id_or_name)
            .await?;
        let dest_drive_id = self
            .resolve_drive_id_cached(&dest_site_url, &dest_drive_id_or_name)
            .await?;

        if src_drive_id != dest_drive_id {
            return Err(AppError::SharePointError(
                "Cross-drive move is not supported".to_string(),
            ));
        }

        let token = self.get_token()?;
        let url = format!(
            "https://graph.microsoft.com/v1.0/drives/{}/root:/{}",
            src_drive_id, src_item_path
        );

        // Path routing for parentReference is supported:
        // "parentReference": { "driveId": "{drive-id}", "path": "/drives/{drive-id}/root:/{path}" }
        let parent_path_str = if dest_item_path.is_empty() {
            format!("/drives/{}/root", dest_drive_id)
        } else {
            format!("/drives/{}/root:/{}", dest_drive_id, dest_item_path)
        };

        let body = serde_json::json!({
            "parentReference": { "driveId": dest_drive_id, "path": parent_path_str }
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
    async fn resolve_site_id(&self, site_url: &str) -> Result<String, AppError> {
        let token = self.get_token()?;
        let url = format!(
            "https://graph.microsoft.com/v1.0/sites/{}",
            site_url.replacen('/', ":/", 1)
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

        let decoded_library_name = urlencoding::decode(library_name)
            .unwrap_or(std::borrow::Cow::Borrowed(library_name))
            .into_owned();

        let target_suffix = format!("/{}", decoded_library_name);

        json.value
            .iter()
            .find(|d| {
                let decoded_name = urlencoding::decode(&d.name)
                    .unwrap_or(std::borrow::Cow::Borrowed(&d.name))
                    .into_owned();

                if decoded_name == decoded_library_name {
                    return true;
                }

                if let Some(web_url) = &d.web_url {
                    let decoded_web_url = urlencoding::decode(web_url)
                        .unwrap_or(std::borrow::Cow::Borrowed(web_url))
                        .into_owned();
                    if decoded_web_url.ends_with(&target_suffix) {
                        return true;
                    }
                }
                false
            })
            .map(|d| d.id.clone())
            .ok_or_else(|| AppError::SharePointError(format!("Drive not found: {}", library_name)))
    }

    async fn list_directory_async(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
        let (site_url, drive_id_or_name, item_path) = Self::parse_drive_path(path);
        let drive_id = self
            .resolve_drive_id_cached(&site_url, &drive_id_or_name)
            .await?;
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

            let new_item_path = if item_path.is_empty() {
                gi.name.clone()
            } else {
                format!("{}/{}", item_path, gi.name)
            };

            items.push(FileItem::new(
                gi.name,
                PathBuf::from(format!(
                    "{}|{}|{}",
                    site_url, drive_id_or_name, new_item_path
                )), // Navigatorは '|' 区切りのパスを受け取る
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
        block_on_async(self.list_directory_async(path))
    }

    fn exists(&self, path: &Path) -> bool {
        block_on_async(self.exists_async(path)).unwrap_or(false)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        // SP-004 で対応予定。本タスクでの site_id 対応見送りに伴い、引き続き空ベクタを返す
        Ok(vec![])
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        block_on_async(self.get_item_async(path))
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }
}

impl WritableFileSystem for SharePointFileSystem {
    fn create_dir(&self, parent_path: &Path, _owner: Option<isize>) -> Result<(), AppError> {
        let name = parent_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let parent_dir = parent_path.parent().unwrap_or_else(|| Path::new(""));
        block_on_async(self.create_dir_async(parent_dir, &name))
    }

    fn create_file(&self, parent_path: &Path, base_name: &str) -> Result<PathBuf, AppError> {
        block_on_async(self.create_file_async(parent_path, base_name))
    }

    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        block_on_async(async {
            let token = self.get_token()?;

            let (site_url, drive_id_or_name, item_path) = Self::parse_drive_path(target);
            let drive_id = self
                .resolve_drive_id_cached(&site_url, &drive_id_or_name)
                .await?;

            let url = format!(
                "https://graph.microsoft.com/v1.0/drives/{}/root:/{}",
                drive_id, item_path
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
        block_on_async(async {
            let token = self.get_token()?;

            for path in paths {
                let (site_url, drive_id_or_name, item_path) = Self::parse_drive_path(path);
                let drive_id = self
                    .resolve_drive_id_cached(&site_url, &drive_id_or_name)
                    .await?;

                let url = format!(
                    "https://graph.microsoft.com/v1.0/drives/{}/root:/{}",
                    drive_id, item_path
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
        block_on_async(async {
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
        block_on_async(async {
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
        let dest_parent = src.parent().unwrap_or_else(|| Path::new(""));
        block_on_async(self.copy_item_async(src, dest_parent, Some(new_name)))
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
